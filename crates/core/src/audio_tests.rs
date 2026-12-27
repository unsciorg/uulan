use super::*;

const RATE: usize = 48_000;
const TONE: f64 = 440.0;
const LOUD: f64 = 12_000.0;

/// A network and two sound cards: what the player gets of a tone.
struct Run {
    /// How much faster the host's clock is, in millionths.
    drift_ppm: f64,
    /// Delay of the packets captured at this time (s), in ms.
    delay: fn(f64, &mut Dice) -> f64,
    /// One packet in this many is lost (0 = none is).
    loss: u64,
    /// What comes back when a lost packet is asked for, ms (None: an old host, nothing).
    rtt: Option<f64>,
    secs: usize,
    prebuffer: u32,
}

impl Default for Run {
    fn default() -> Self {
        Run { drift_ppm: 0.0, delay: |_, d| 2.0 + d.up_to(1.0), loss: 0, rtt: Some(3.0), secs: 60, prebuffer: 30 }
    }
}

struct Dice(u64);

impl Dice {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn up_to(&mut self, max: f64) -> f64 {
        (self.next() % 10_000) as f64 / 10_000.0 * max
    }
}

struct Played {
    /// Jumps in the waveform, 5 ms or more apart.
    clicks: usize,
    /// Milliseconds without sound after it began.
    silent_ms: usize,
    /// What was queued before each pull, ms, over the last 10 s: the average.
    level_ms: f64,
    lost: u64,
    dropouts: u64,
}

fn tone(frame: usize) -> i16 {
    ((frame as f64 * TONE * std::f64::consts::TAU / RATE as f64).sin() * LOUD) as i16
}

/// A tone is told by x[n] = 2cos(w)·x[n-1] - x[n-2]: what breaks that is a click.
fn clicks(pcm: &[i16]) -> usize {
    let k = 2.0 * (TONE * std::f64::consts::TAU / RATE as f64).cos();
    let mut last = None::<usize>;
    let mut n = 0;
    for i in 2..pcm.len() {
        let off = (pcm[i] as f64 - k * pcm[i - 1] as f64 + pcm[i - 2] as f64).abs();
        if off > LOUD / 10.0 {
            if last.is_none_or(|l| i - l > RATE / 200) {
                n += 1;
            }
            last = Some(i);
        }
    }
    n
}

fn run(r: Run) -> Played {
    let q = AudioQueue::default();
    let mut dice = Dice(0x9E37_79B9_7F4A_7C15);
    // Arrivals: (when, seq, capture time, first frame, frames). The Mac's sound card hands over 512
    // frames at a time, sent as two packets.
    let mut arrivals = BTreeMap::new();
    let (mut seq, mut last) = (0u32, 0u64);
    let mut sent = BTreeMap::new();
    for block in 0..r.secs * RATE / 512 {
        let t = (block + 1) as f64 * 512.0 / RATE as f64 / (1.0 + r.drift_ppm / 1e6);
        // In order: a delayed packet holds up the ones behind it.
        let at = (((t * 1000.0 + (r.delay)(t, &mut dice)) * 1000.0) as u64).max(last);
        last = at;
        for half in 0..2 {
            seq += 1;
            let frame = block * 512 + half * 256;
            let packet = (seq, (frame * 1_000_000 / RATE) as u64, frame);
            sent.insert(seq, packet);
            if r.loss == 0 || dice.next() % r.loss != 0 {
                arrivals.insert((at + half as u64, seq), packet);
            }
        }
    }
    let mut out = Vec::new();
    let mut levels = Vec::new();
    let mut now = 0u64;
    let mut next_pop = 0u64;
    while out.len() < (r.secs - 1) * RATE {
        // 1 ms ticks, the player every 10 ms.
        while let Some((&key, _)) = arrivals.first_key_value().filter(|((at, _), _)| *at <= now) {
            let (seq, cap, frame) = arrivals.remove(&key).unwrap();
            let pcm: Vec<u8> = (frame..frame + 256).flat_map(|f| [tone(f), tone(f)]).flat_map(i16::to_le_bytes).collect();
            q.push(seq, cap, RATE as u32, 2, &pcm, now);
        }
        for s in q.missing(now, r.rtt.unwrap_or(3.0) as u64 * 1000) {
            if let Some(rtt) = r.rtt {
                if r.loss == 0 || dice.next() % r.loss != 0 {
                    arrivals.insert((now + (rtt * 1000.0) as u64, s), sent[&s]);
                }
            }
        }
        if now >= next_pop {
            next_pop += 10_000;
            levels.push(q.queued_ms() as f64);
            let mut pcm = [0i16; 960];
            q.pop(&mut pcm, r.prebuffer);
            out.extend(pcm.chunks_exact(2).map(|f| f[0]));
        }
        now += 1000;
    }
    let began = out.iter().position(|&s| s != 0).unwrap();
    let heard = &out[began..];
    let silent = heard.chunks(48).filter(|c| c.iter().all(|&s| s == 0)).count();
    let tail = &levels[levels.len() - 1000..];
    Played {
        clicks: clicks(heard),
        silent_ms: silent,
        level_ms: tail.iter().sum::<f64>() / tail.len() as f64,
        lost: q.lost.load(Relaxed),
        dropouts: q.dropouts.load(Relaxed),
    }
}

#[test]
fn a_steady_network_is_played_as_it_is_with_little_delay() {
    let p = run(Run { secs: 120, ..Default::default() });
    assert_eq!((p.clicks, p.silent_ms, p.lost, p.dropouts), (0, 0, 0, 0));
    assert!(p.level_ms < 30.0, "{} ms queued", p.level_ms);
}

#[test]
fn lost_packets_are_asked_for_again() {
    let p = run(Run { loss: 100, ..Default::default() });
    assert_eq!((p.clicks, p.silent_ms, p.dropouts), (0, 0, 0));
    assert!(p.lost <= 2, "{} lost for good", p.lost);
}

#[test]
fn what_an_old_host_does_not_send_again_is_covered_up() {
    let p = run(Run { loss: 100, rtt: None, ..Default::default() });
    assert!(p.lost > 50, "{}", p.lost);
    assert_eq!((p.clicks, p.silent_ms, p.dropouts), (0, 0, 0));
}

#[test]
fn clocks_that_do_not_agree_are_made_up_for() {
    for drift_ppm in [-300.0, 300.0] {
        let p = run(Run { drift_ppm, secs: 600, ..Default::default() });
        assert_eq!((p.clicks, p.silent_ms, p.dropouts), (0, 0, 0), "{drift_ppm} ppm");
        assert!(p.level_ms < 40.0, "{drift_ppm} ppm: {} ms queued", p.level_ms);
    }
}

#[test]
fn delays_are_learned_from_and_forgotten() {
    // 40 ms every 3 s: the first one may be heard, as silence, the others not.
    let p = run(Run { delay: |t, d| 2.0 + d.up_to(2.0) + if t % 3.0 < 0.012 { 40.0 } else { 0.0 }, ..Default::default() });
    assert_eq!(p.clicks, 0);
    assert!(p.dropouts <= 1 && p.silent_ms <= 60, "{} dropouts, {} ms", p.dropouts, p.silent_ms);
    // None after the first half minute: back to a short delay.
    let p = run(Run {
        delay: |t, d| 2.0 + d.up_to(1.0) + if t < 30.0 && t % 3.0 < 0.012 { 40.0 } else { 0.0 },
        secs: 100,
        ..Default::default()
    });
    assert!(p.level_ms < 30.0, "{} ms queued", p.level_ms);
}

#[test]
fn a_stall_ends_with_the_sound_that_is_due_not_all_of_the_past() {
    let p = run(Run { delay: |t, _| if (20.0..20.3).contains(&t) { 2.0 + (20.3 - t) * 1000.0 } else { 2.0 }, ..Default::default() });
    assert_eq!((p.clicks, p.dropouts), (0, 1));
    assert!(p.level_ms < 130.0, "{} ms queued", p.level_ms);
}

#[test]
fn a_player_gets_what_there_is_when_it_can_wait_for_the_rest() {
    let q = AudioQueue::default();
    let packet = |seq: u32| {
        let first = (seq as usize - 1) * 240;
        let pcm: Vec<u8> = (first..first + 240).flat_map(|f| [tone(f), tone(f)]).flat_map(i16::to_le_bytes).collect();
        q.push(seq, first as u64 * 1_000_000 / RATE as u64, RATE as u32, 2, &pcm, 0);
    };
    let mut out = [0i16; 2000];
    assert_eq!(q.pull(&mut out, 2000, 10), 0, "nothing yet");
    (1..=3).for_each(packet);
    let n = q.pull(&mut out, 400, 10);
    assert!((1380..=1440).contains(&n), "{n} of 1440 samples");
    assert_eq!(q.dropouts.load(Relaxed), 0);
    assert_eq!(q.pull(&mut out, 0, 10), 0, "none left, none needed");
    assert_eq!(q.dropouts.load(Relaxed), 0);
    packet(4);
    assert!(q.pull(&mut out, 400, 10) >= 400);
}

#[test]
fn a_new_stream_or_format_starts_over() {
    let q = AudioQueue::default();
    let pcm = [1u8; 960];
    q.push(5, 0, 48_000, 2, &pcm, 0);
    q.push(900_000, 5_000, 48_000, 2, &pcm, 0);
    q.push(900_001, 10_000, 48_000, 2, &pcm, 0);
    assert_eq!(q.queued_ms(), 15);
    q.push(900_002, 10_000, 44_100, 1, &pcm, 0);
    assert_eq!(q.format(), Some((44_100, 1)));
    assert_eq!(q.queued_ms(), 10);
    // Nobody plays it: bounded all the same.
    for s in 0..1000 {
        q.push(900_003 + s, 0, 44_100, 1, &pcm, 0);
    }
    assert!(q.queued_ms() <= 420, "{}", q.queued_ms());
}
