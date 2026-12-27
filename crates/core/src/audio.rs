//! The host's sound on its way to the viewer's player: the UDP thread pushes packets, the player
//! pulls what its device needs next. Shared by every viewer.
//!
//! What makes a click is a jump in the waveform, so there is none:
//!
//! - A lost packet is asked for again ([`AudioQueue::missing`]) and waited for until the player
//!   needs it; only then the sound before it carries on, fading, into what follows.
//! - The queue holds as much as the network's jitter needs. The least that was left after a pull in
//!   the last half minute is kept at [`SPARE_MS`]: more after a delay that came close, less (and so
//!   less latency) once there were none for a while. It is got there by playing up to 0.4 % faster
//!   or slower, which nobody hears. That also makes up for the two sound cards' clocks, which never
//!   quite agree.
//! - When it does run dry, the sound fades out, and in again once there is enough for delays like
//!   this one.

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

/// Left in the queue after the tightest pull.
const SPARE_MS: f64 = 8.0;
/// The queue waits for at most this much before it plays (again): sound later than the picture by
/// more than that shows.
const MAX_START_MS: f64 = 120.0;
/// This much more than usual at once (what a stalled network held back): skipped.
const SURPLUS_MS: f64 = 60.0;
/// Never more than this, with no player pulling.
const MAX_MS: f64 = 400.0;
/// Fastest change of speed, and how much of it a millisecond too much or too little asks for.
const MAX_BEND: f64 = 0.004;
const BEND_PER_MS: f64 = 0.0004;
/// The tightest pull is remembered for this many periods of 5 s.
const PERIODS: usize = 6;
const PERIOD_MS: f64 = 5000.0;
/// A source silent for longer than this stopped playing; it isn't the network.
const PAUSE_US: u64 = 50_000;
/// A sequence number this far off is another stream.
const FAR: i32 = 1000;
/// A lost packet is asked for this often.
const ASKS: u8 = 4;

/// PCM from the host, waiting to be played.
#[derive(Default)]
pub struct AudioQueue {
    inner: Mutex<Inner>,
    pub packets: AtomicU64,
    /// Packets that never came, or too late: covered up.
    pub lost: AtomicU64,
    /// Times the queue ran dry in the middle of the sound.
    pub dropouts: AtomicU64,
    /// Packets are missing (so that `missing` costs nothing while none are).
    holes: AtomicBool,
}

struct Packet {
    capture_us: u64,
    pcm: Vec<i16>,
}

#[derive(Default)]
struct Inner {
    rate: u32,
    channels: usize,
    /// Interleaved sound in sequence; the last 20 ms before `read` are kept (`carry_on`).
    buf: Vec<i16>,
    read: usize,
    /// Position between two frames, 0..1.
    frac: f64,
    /// The sequence number `buf` goes on with, and the capture time that has.
    next: Option<u32>,
    next_us: u64,
    /// Packets after a hole.
    ahead: BTreeMap<u32, Packet>,
    /// When a missing packet was last asked for, and how often.
    asked: BTreeMap<u32, (u64, u8)>,
    playing: bool,
    /// Frames played since playback began, for the fade-in.
    since_start: usize,
    /// How late a packet came that found the queue dry (ms), or that the source had paused.
    dry: Option<Dry>,
    last_arrival_us: u64,
    /// Wait for this much before playing (ms): what the queue usually holds, more after a dropout.
    start_ms: f64,
    /// Frames consumed for each one played.
    speed: f64,
    /// Frames the queue gained (+) by playing slower.
    gained: f64,
    /// The least left after a pull, less `gained`, in each of the last periods; the current first.
    least: VecDeque<f64>,
    period_frames: usize,
}

#[derive(Clone, Copy)]
enum Dry {
    Waiting,
    Late(f64),
    Paused,
}

impl AudioQueue {
    /// (sample rate, channels) of the stream, once the first packet arrived.
    pub fn format(&self) -> Option<(u32, u16)> {
        let i = self.inner.lock().unwrap();
        (i.rate != 0).then_some((i.rate, i.channels as u16))
    }

    /// A U_AUDIO packet after its UDP header; false if it isn't one.
    pub fn packet(&self, body: &[u8], now_us: u64) -> bool {
        let mut r = crate::proto::Reader::new(body);
        let (Some(seq), Some(cap), Some(rate), Some(ch), Some(frames)) = (r.u32(), r.u64(), r.u32(), r.u8(), r.u16()) else {
            return false;
        };
        let pcm = r.rest();
        if ch == 0 || pcm.len() != frames as usize * ch as usize * 2 {
            return false;
        }
        self.push(seq, cap, rate, ch as u16, pcm, now_us);
        true
    }

    /// `pcm`: interleaved s16le, whole frames.
    pub(crate) fn push(&self, seq: u32, capture_us: u64, rate: u32, channels: u16, pcm: &[u8], now_us: u64) {
        let pcm: Vec<i16> = pcm.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
        if rate < 1000 || channels == 0 || pcm.is_empty() {
            return;
        }
        let mut i = self.inner.lock().unwrap();
        if i.rate != rate || i.channels != channels as usize {
            *i = Inner { rate, channels: channels as usize, speed: 1.0, ..Default::default() };
        }
        self.packets.fetch_add(1, Relaxed);
        i.arrived(capture_us, now_us);
        let packet = Packet { capture_us, pcm };
        match i.next.map(|n| seq.wrapping_sub(n) as i32) {
            Some(d) if (-FAR..0).contains(&d) => return, // a copy, or covered up by now
            Some(d) if (1..FAR).contains(&d) => {
                i.ahead.insert(seq, packet);
            }
            Some(0) => i.append(packet),
            Some(_) => {
                i.ahead.clear();
                i.join(packet, 0);
                i.next = Some(seq);
            }
            None => {
                i.next = Some(seq);
                i.append(packet);
            }
        }
        i.append_ahead();
        self.holes.store(!i.ahead.is_empty(), Relaxed);
        if i.level_ms() > MAX_MS {
            let surplus = i.frames(i.level_ms() - i.start_ms.max(SPARE_MS));
            i.skip(surplus);
        }
    }

    /// Packets to ask the host for (again).
    pub fn missing(&self, now_us: u64, rtt_us: u64) -> Vec<u32> {
        if !self.holes.load(Relaxed) {
            return Vec::new();
        }
        let mut i = self.inner.lock().unwrap();
        let i = &mut *i;
        let (Some(next), Some(&last)) = (i.next, i.ahead.keys().next_back()) else { return Vec::new() };
        i.asked.retain(|s, _| s.wrapping_sub(next) as i32 >= 0);
        let retry = (rtt_us * 3 / 2).max(8_000);
        let mut out = Vec::new();
        // (A wrapped sequence number is 2 years of sound away.)
        for s in (next..last).filter(|s| !i.ahead.contains_key(s)).take(64) {
            let (at, n) = i.asked.entry(s).or_insert((0, 0));
            if *n < ASKS && (*n == 0 || now_us.saturating_sub(*at) >= retry) {
                (*at, *n) = (now_us, *n + 1);
                out.push(s);
            }
        }
        out
    }

    /// Fills `out` (interleaved); returns how many samples are sound, 0 = silence, none is to play.
    /// Playback begins with at least `prebuffer_ms` queued.
    pub fn pop(&self, out: &mut [i16], prebuffer_ms: u32) -> usize {
        let n = self.pull(out, out.len(), prebuffer_ms);
        if n == 0 {
            out.fill(0);
        }
        n
    }

    /// Like `pop`, for a player that can take up to `out.len()` samples now but has to have only
    /// `need`: with less than all queued it gets what there is, and the rest has time to arrive.
    /// Returns how many were written, 0 = nothing is to play.
    pub fn pull(&self, out: &mut [i16], need: usize, prebuffer_ms: u32) -> usize {
        let mut i = self.inner.lock().unwrap();
        let ch = i.channels;
        if ch == 0 || (!i.playing && !i.ready(prebuffer_ms as f64)) {
            return 0;
        }
        let want = out.len() / ch;
        let need = (need / ch).min(want);
        let level = i.level();
        i.steer(level, want);
        let mut dry = false;
        let n = loop {
            let have = i.playable();
            if have >= want {
                break want;
            }
            if have >= need {
                break have;
            }
            // Out of sequence: what is missing is needed now.
            if let Some(lost) = i.give_up() {
                self.lost.fetch_add(lost as u64, Relaxed);
                self.holes.store(!i.ahead.is_empty(), Relaxed);
                continue;
            }
            let short = i.input_for(need) - i.left();
            let tail = i.carry_on(short);
            i.buf.extend(tail);
            dry = true;
            break need;
        };
        let out = &mut out[..n * ch];
        i.resample(out);
        let fade = i.frames(5.0);
        for (f, frame) in out.chunks_exact_mut(ch).enumerate() {
            let at = i.since_start + f;
            if at < fade {
                frame.iter_mut().for_each(|s| *s = (*s as i32 * at as i32 / fade as i32) as i16);
            }
        }
        i.since_start = i.since_start.saturating_add(n);
        if dry {
            let fade = fade.min(n);
            for (f, frame) in out.chunks_exact_mut(ch).rev().take(fade).enumerate() {
                frame.iter_mut().for_each(|s| *s = (*s as i32 * f as i32 / fade as i32) as i16);
            }
            i.buf.clear();
            (i.read, i.frac) = (0, 0.0);
            i.playing = false;
            i.dry = Some(Dry::Waiting);
            self.dropouts.fetch_add(1, Relaxed);
        }
        out.len()
    }

    pub fn queued_ms(&self) -> u32 {
        let i = self.inner.lock().unwrap();
        if i.rate == 0 { 0 } else { i.level_ms() as u32 }
    }
}

impl Inner {
    fn frames(&self, ms: f64) -> usize {
        (ms.max(0.0) * self.rate as f64 / 1000.0) as usize
    }

    fn ms(&self, frames: f64) -> f64 {
        frames * 1000.0 / self.rate as f64
    }

    /// Frames in sequence not played yet.
    fn left(&self) -> usize {
        self.buf.len() / self.channels - self.read
    }

    /// All of the sound here, with the holes in it.
    fn level(&self) -> f64 {
        let ahead = self.ahead.values().next_back().map_or(0, |p| {
            p.capture_us.saturating_sub(self.next_us).min(1_000_000) as usize * self.rate as usize / 1_000_000
                + p.pcm.len() / self.channels
        });
        (self.left() + ahead) as f64
    }

    fn level_ms(&self) -> f64 {
        self.ms(self.level())
    }

    /// The first packet after the queue ran dry: was it late, or did the source pause?
    fn arrived(&mut self, capture_us: u64, now_us: u64) {
        if matches!(self.dry, Some(Dry::Waiting)) {
            let source = capture_us.saturating_sub(self.next_us);
            let waited = now_us.saturating_sub(self.last_arrival_us);
            self.dry = Some(if source > PAUSE_US { Dry::Paused } else { Dry::Late(waited as f64 / 1000.0) });
        }
        self.last_arrival_us = now_us;
    }

    fn append(&mut self, p: Packet) {
        self.next_us = p.capture_us + (p.pcm.len() / self.channels) as u64 * 1_000_000 / self.rate as u64;
        self.next = self.next.map(|n| n.wrapping_add(1));
        self.buf.extend(p.pcm);
    }

    fn append_ahead(&mut self) {
        while let Some(p) = self.next.and_then(|n| self.ahead.remove(&n)) {
            self.append(p);
        }
    }

    /// Covers the hole up to the first packet after it; how many packets were in it.
    fn give_up(&mut self) -> Option<u32> {
        let (&seq, _) = self.ahead.first_key_value()?;
        let p = self.ahead.remove(&seq)?;
        let lost = seq.wrapping_sub(self.next.unwrap_or(seq));
        // As long as the capture times say, at most 5.3 ms a packet.
        let hole = (p.capture_us.saturating_sub(self.next_us) * self.rate as u64 / 1_000_000) as usize;
        self.join(p, hole.min(lost as usize * self.frames(16.0 / 3.0)));
        self.next = Some(seq.wrapping_add(1));
        self.append_ahead();
        Some(lost)
    }

    /// Appends a packet that doesn't go on where the last one ended, `hole` frames later.
    fn join(&mut self, mut p: Packet, hole: usize) {
        let ch = self.channels;
        let fade = self.frames(2.5).min(p.pcm.len() / ch).max(1);
        let cover = self.carry_on(hole + fade);
        self.buf.extend(&cover[..hole * ch]);
        for (f, (new, old)) in p.pcm.chunks_exact_mut(ch).zip(cover[hole * ch..].chunks_exact(ch)).enumerate() {
            for (n, o) in new.iter_mut().zip(old) {
                *n = (*o as i32 + (*n as i32 - *o as i32) * f as i32 / fade as i32) as i16;
            }
        }
        self.next = None;
        self.append(p);
    }

    /// `n` frames that go on from the end of what is here: its last wave again and again, fading out
    /// between 5 and 20 ms.
    fn carry_on(&self, n: usize) -> Vec<i16> {
        let ch = self.channels;
        let end = self.buf.len() / ch;
        let (hold, gone, ease) = (self.frames(5.0), self.frames(20.0), self.frames(2.5));
        let mut out = vec![0; n * ch];
        let Some(wave) = self.wave() else { return out };
        for (f, frame) in out.chunks_exact_mut(ch).enumerate().take(gone) {
            let at = f % wave;
            let gain = (gone - f).min(gone - hold) as f32 / (gone - hold) as f32;
            for (c, s) in frame.iter_mut().enumerate() {
                let x = |frame: usize| self.buf[frame * ch + c] as f32;
                // Where it starts over it doesn't quite meet its end: eased in.
                let off = 2.0 * x(end - 1) - x(end - 2) - x(end - wave);
                let ease = 1.0 - (at as f32 / ease as f32).min(1.0);
                *s = ((x(end - wave + at) + off * ease) * gain) as i16; // saturates
            }
        }
        out
    }

    /// The length of the sound's wave (2.5 to 15 ms): how far back its last 5 ms are most alike.
    fn wave(&self) -> Option<usize> {
        let ch = self.channels;
        let end = self.buf.len() / ch;
        let (shortest, like) = (self.frames(2.5), self.frames(5.0));
        let longest = self.frames(15.0).min(end.checked_sub(like)?);
        let x = |frame: usize| self.buf[frame * ch] as f32;
        let alike = |back: usize, step: usize| {
            let (mut both, mut then) = (0.0, 1.0);
            for f in (end - like..end).step_by(step) {
                both += x(f) * x(f - back);
                then += x(f - back) * x(f - back);
            }
            both / then.sqrt()
        };
        let best = |r: std::ops::RangeInclusive<usize>, by: usize, step: usize| {
            r.step_by(by).max_by(|a, b| alike(*a, step).total_cmp(&alike(*b, step)))
        };
        let near = best(shortest..=longest, 4, 4)?;
        best(near.saturating_sub(3).max(shortest)..=(near + 3).min(longest), 1, 1)
    }

    /// Starts playing once enough is queued.
    fn ready(&mut self, prebuffer_ms: f64) -> bool {
        if let Some(Dry::Late(ms)) = self.dry {
            // Next time a delay like this finds enough.
            self.start_ms = (self.start_ms + 5.0).max(ms + SPARE_MS);
            self.dry = Some(Dry::Paused);
        }
        self.start_ms = self.start_ms.clamp(prebuffer_ms, MAX_START_MS.max(prebuffer_ms));
        let level = self.level_ms();
        if level < self.start_ms || level == 0.0 {
            return false;
        }
        self.dry = None;
        self.playing = true;
        self.since_start = 0;
        self.speed = 1.0;
        self.gained = 0.0;
        self.period_frames = 0;
        self.least = VecDeque::from([self.frames(SPARE_MS) as f64]);
        true
    }

    /// How fast to play, from what this pull of up to `want` frames leaves.
    fn steer(&mut self, mut level: f64, want: usize) {
        let usual = self.ms(level);
        if usual > self.start_ms + SURPLUS_MS {
            let surplus = self.frames(usual - self.start_ms);
            level -= self.skip(surplus) as f64;
        }
        let t = self.ms(want as f64);
        self.start_ms += (self.ms(level) - self.start_ms) * (t / 2000.0).min(1.0);
        self.period_frames += want;
        if self.period_frames >= self.frames(PERIOD_MS) {
            self.period_frames = 0;
            self.least.push_front(f64::INFINITY);
            self.least.truncate(PERIODS);
        }
        let left = level - want as f64 - self.gained;
        self.least[0] = self.least[0].min(left);
        let least = self.least.iter().copied().fold(f64::INFINITY, f64::min) + self.gained;
        let bend = ((self.ms(least) - SPARE_MS) * BEND_PER_MS).clamp(-MAX_BEND, MAX_BEND);
        // From nothing to the most in 200 ms.
        let step = MAX_BEND * t / 200.0;
        self.speed += (1.0 + bend - self.speed).clamp(-step, step);
    }

    /// Leaves out up to `n` frames, from one part of the sound into the other; how many.
    fn skip(&mut self, n: usize) -> usize {
        let ch = self.channels;
        let fade = self.frames(5.0);
        let n = n.min(self.left().saturating_sub(fade + HALF));
        if n == 0 {
            return 0;
        }
        let (old, new) = (self.read * ch, (self.read + n) * ch);
        for f in 0..fade {
            for c in 0..ch {
                let (o, k) = (self.buf[old + f * ch + c] as i32, self.buf[new + f * ch + c] as i32);
                self.buf[new + f * ch + c] = (o + (k - o) * f as i32 / fade as i32) as i16;
            }
        }
        // What the filter looks back on.
        let back = HALF.min(self.read) * ch;
        self.buf.copy_within(old - back..old, new - back);
        self.read += n;
        n
    }

    /// Input frames it takes to play `n`.
    fn input_for(&self, n: usize) -> usize {
        (self.frac + n as f64 * self.speed) as usize + HALF + 1
    }

    /// Frames that can be played with what is in sequence.
    fn playable(&self) -> usize {
        let spare = self.left() as f64 - (HALF + 1) as f64 - self.frac;
        if spare <= 0.0 { 0 } else { (spare / self.speed) as usize }
    }

    fn resample(&mut self, out: &mut [i16]) {
        let ch = self.channels;
        let filter = filter();
        let frames = self.buf.len() / ch;
        for frame in out.chunks_exact_mut(ch) {
            let phase = self.frac * PHASES as f64;
            let (p, t) = (phase as usize, phase.fract() as f32);
            let (a, b) = (&filter[p], &filter[p + 1]);
            for (c, s) in frame.iter_mut().enumerate() {
                let mut v = 0.0;
                for k in 0..TAPS {
                    // Taps HALF-1 before to HALF after; silence where there is nothing.
                    let at = self.read + k + 1;
                    if at >= HALF && at - HALF < frames {
                        v += self.buf[(at - HALF) * ch + c] as f32 * (a[k] + (b[k] - a[k]) * t);
                    }
                }
                *s = v.round() as i16; // saturates
            }
            self.frac += self.speed;
            self.read += self.frac as usize;
            self.frac = self.frac.fract();
        }
        let played = out.len() / ch;
        self.gained += played as f64 * (1.0 - self.speed);
        // A tenth of a second at a time, so that this moves little.
        let keep = self.frames(20.0) + HALF;
        if self.read > keep + self.frames(100.0) {
            self.buf.drain(..(self.read - keep) * ch);
            self.read = keep;
        }
    }
}

const HALF: usize = 8;
const TAPS: usize = 2 * HALF;
const PHASES: usize = 128;

/// Windowed sinc for positions between two frames; on a frame (the first) it changes nothing.
fn filter() -> &'static [[f32; TAPS]; PHASES + 1] {
    static FILTER: OnceLock<Box<[[f32; TAPS]; PHASES + 1]>> = OnceLock::new();
    FILTER.get_or_init(|| {
        let mut f = Box::new([[0f32; TAPS]; PHASES + 1]);
        for (p, taps) in f.iter_mut().enumerate() {
            let w: Vec<f64> = (0..TAPS)
                .map(|k| {
                    let x = k as f64 + 1.0 - HALF as f64 - p as f64 / PHASES as f64;
                    let px = std::f64::consts::PI * x;
                    let sinc = if x.abs() < 1e-9 { 1.0 } else { px.sin() / px };
                    let u = (x / HALF as f64).clamp(-1.0, 1.0) * std::f64::consts::PI;
                    sinc * (0.42 + 0.5 * u.cos() + 0.08 * (2.0 * u).cos())
                })
                .collect();
            let sum: f64 = w.iter().sum();
            for (t, w) in taps.iter_mut().zip(w) {
                *t = (w / sum) as f32;
            }
        }
        f
    })
}

#[cfg(test)]
#[path = "audio_tests.rs"]
mod tests;
