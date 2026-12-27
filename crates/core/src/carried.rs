//! A viewer's session without sockets: whatever connects to the host (in a browser, uulan's web
//! gateway in the host itself: PROTOCOL.md "Web viewer") hands in what arrives and takes what is
//! to be sent. The session is the one `net::connect` runs on its threads: same Hello, reassembly,
//! NACK, clock sync, telemetry and input.
//!
//! [`Carried::tick`] has to be called every few ms (every 1 ms is best) and after each batch of
//! packets; [`Carried::take_control`] after anything that may have sent something.

use super::*;
use crate::session::connection_broke;

pub struct Carried {
    params: Params,
    host: SocketAddr,
    /// Bytes of the control connection that aren't a whole message yet.
    unread: Vec<u8>,
    out: PacketOut,
    control_tx: Sender<Vec<u8>>,
    control_rx: Receiver<Vec<u8>>,
    early: Vec<Event>,
    skipped: usize,
    session: Option<Running>,
}

/// The session once the host has let the viewer in.
pub struct Running {
    pub info: SessionInfo,
    pub input: Arc<InputSender>,
    pub stats: Arc<Stats>,
    rx: UdpRx,
    control: ControlIn,
    events: Receiver<Event>,
}

/// What a sound packet's bytes go to ([`Carried::set_audio_out`]).
pub type AudioOut = Box<dyn FnMut(&[u8]) + Send>;

impl Carried {
    /// `host`: the host's control address, for its name in messages. The Hello is ready to be
    /// taken with `take_control`; `out` gets the packets for the host's UDP port.
    pub fn new(params: Params, host: SocketAddr, out: PacketOut) -> Carried {
        let (control_tx, control_rx) = channel();
        let _ = control_tx.send(frame_msg(T_HELLO, &hello(&params)));
        Carried { params, host, unread: Vec::new(), out, control_tx, control_rx, early: Vec::new(), skipped: 0, session: None }
    }

    pub fn session(&self) -> Option<&Running> {
        self.session.as_ref()
    }

    /// Messages for the host's control port, oldest first.
    pub fn take_control(&mut self) -> Option<Vec<u8>> {
        self.control_rx.try_recv().ok()
    }

    /// Tells the host that the viewer ends this session only to make the next one
    /// (`Params::resume_privacy`). To be taken with `take_control` before the connection closes.
    pub fn coming_back(&self) {
        if self.session.is_some() {
            let _ = self.control_tx.send(frame_msg(T_BYE, &[BYE_COMING_BACK]));
        }
    }

    /// Bytes from the control connection, cut anywhere. The first call that returns with
    /// `session()` set is the one the host let the viewer in with. Err: the session can't go on;
    /// for the user.
    pub fn control(&mut self, bytes: &[u8]) -> Result<Vec<Event>> {
        self.unread.extend_from_slice(bytes);
        let mut events = Vec::new();
        let mut at = 0;
        let r = loop {
            let left = &self.unread[at..];
            let Some(head) = left.first_chunk::<4>() else { break Ok(()) };
            let len = u32::from_le_bytes(*head) as usize;
            if len == 0 || len > 1 << 20 {
                let e = io::Error::new(io::ErrorKind::InvalidData, "bad message length");
                break Err(if self.session.is_some() { anyhow!(connection_broke(&e)) } else { anyhow!(SHORT_HELLO_ACK) });
            }
            let Some(msg) = left.get(4..4 + len) else { break Ok(()) };
            let (ty, body) = (msg[0], &msg[1..]);
            at += 4 + len;
            if let Some(s) = &mut self.session {
                events.extend(s.control.message(ty, body));
            } else if ty == T_HELLO_ACK {
                match SessionInfo::from_ack(body, self.host, &self.params) {
                    Ok(info) => {
                        self.session = Some(Running::new(info, &self.params, self.control_tx.clone(), self.out.clone()));
                        events.append(&mut self.early);
                    }
                    Err(e) => break Err(e),
                }
            } else if let Err(e) = before_hello_ack(ty, body, &mut self.skipped, &mut self.early) {
                break Err(e);
            }
        };
        self.unread.drain(..at);
        r.map(|()| events)
    }

    /// The control connection closed: what to tell the user.
    pub fn closed(&self) -> String {
        if self.session.is_some() {
            connection_broke(&io::ErrorKind::UnexpectedEof.into())
        } else {
            HELLO_ACK_CLOSED.into()
        }
    }

    /// A packet from the host's UDP port.
    pub fn packet(&mut self, p: &[u8]) {
        if let Some(s) = &mut self.session {
            s.rx.handle(p);
        }
    }

    /// Runs the timers that are due; what happened meanwhile.
    pub fn tick(&mut self) -> Vec<Event> {
        let Some(s) = &mut self.session else { return Vec::new() };
        s.rx.pulse(now_us());
        s.events.try_iter().collect()
    }

    /// Whole frames go here. To be set before `start_video`.
    pub fn set_frame_sink(&mut self, sink: FrameSink) {
        if let Some(s) = &mut self.session {
            s.rx.set_frame_sink(sink);
        }
    }

    /// The sound packets go here instead of into a queue of the session's
    /// (`AudioQueue::packet`); what that queue misses is asked for with `ask_for_sound`.
    pub fn set_audio_out(&mut self, out: AudioOut) {
        if let Some(s) = &mut self.session {
            s.rx.audio_out = Some(out);
        }
    }

    pub fn ask_for_sound(&self, missing: &[u32]) {
        if let Some(s) = &self.session {
            s.rx.ask_for_sound(missing);
        }
    }

    /// The decoder and the canvas are ready: the host may send video.
    pub fn start_video(&self) {
        if let Some(s) = &self.session {
            s.stats.video_ready.store(true, Relaxed);
        }
    }
}

impl Running {
    fn new(info: SessionInfo, p: &Params, control: Sender<Vec<u8>>, out: PacketOut) -> Running {
        let stats = info.new_stats();
        let input = InputSender::new(control, Arc::default(), out.clone(), info.token, stats.clone(), info.keys(p), true);
        let (notices, events) = channel();
        let (mut rx, _) =
            UdpRx::new(out, info.addr.ip(), info.token, info.telemetry, input.clone(), Arc::default(), Arc::default(), notices);
        rx.regions = info.regions;
        rx.begin();
        Running { info, input, control: ControlIn::new(stats.clone()), stats, rx, events }
    }

    /// The smallest recent round trip (µs).
    pub fn rtt_us(&self) -> u64 {
        self.rx.rtt_us
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params() -> Params {
        crate::config::Settings::default().to_params("1234", 0, None, true)
    }

    fn ack(token: u32) -> Vec<u8> {
        let mut w = Writer::default();
        w.u8(0).u32(token).u16(47801).u16(1920).u16(1080).u16(60).u32(50_000).u8(1);
        w.u8(F_TELEMETRY | F_AUDIO).u32(1);
        write_displays(&mut w, &[DisplayInfo { id: 1, width: 1920, height: 1080, main: true, name: "D".into() }]);
        w.str8("host").u8(OS_MAC).u32(CAP_STREAM_RESIZE);
        if params().regions {
            w.u32(0);
        }
        w.str8("id");
        w.0
    }

    fn video(token: u32, fid: u32, idx: u16, count: u16, payload: &[u8]) -> Vec<u8> {
        let mut w = Writer::default();
        w.udp_header(U_VIDEO, VIDEO_F_KEY, token).u32(fid).u16(idx).u16(count).u64(0).bytes(payload);
        w.0
    }

    /// A whole session through bytes alone: Hello, HelloAck cut into pieces, a frame with a lost
    /// packet (NACKed), input.
    #[test]
    fn a_session_without_sockets() {
        let sent = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
        let to = sent.clone();
        let mut c = Carried::new(params(), "127.0.0.1:47800".parse().unwrap(), Arc::new(move |p| to.lock().unwrap().push(p.to_vec())));
        let hello = c.take_control().unwrap();
        assert_eq!((hello[4], hello.len()), (T_HELLO, 4 + u32::from_le_bytes(hello[..4].try_into().unwrap()) as usize));

        let mut bytes = frame_msg(T_CURSOR_SET, &3u32.to_le_bytes());
        bytes.extend(frame_msg(T_HELLO_ACK, &ack(9)));
        bytes.extend(frame_msg(T_PRIVACY, &[PRIVACY_OFF]));
        let mut events = Vec::new();
        for piece in bytes.chunks(7) {
            events.extend(c.control(piece).unwrap());
        }
        assert!(matches!(events[..], [Event::CursorSet(3), Event::Privacy(PRIVACY_OFF, _)]));
        let info = &c.session().unwrap().info;
        assert_eq!((info.width, info.host_name.as_str(), info.host_id.as_str()), (1920, "host", "id"));

        let frames = Arc::new(Mutex::new(Vec::new()));
        let got = frames.clone();
        c.set_frame_sink(Box::new(move |f| got.lock().unwrap().push((f.id, f.data))));
        c.start_video();
        let ty = |p: &Vec<u8>| p[2];
        assert_eq!(sent.lock().unwrap().iter().map(ty).collect::<Vec<_>>(), [U_PING]);
        c.session.as_mut().unwrap().rx.tick_now = true;
        c.tick();
        assert!(sent.lock().unwrap().iter().any(|p| ty(p) == U_HELLO));

        // Of three packets the second is lost; the heartbeat says all were sent.
        let full = vec![5u8; MAX_PAYLOAD];
        c.packet(&video(9, 1, 0, 3, &full));
        c.packet(&video(9, 1, 2, 3, &[7; 10]));
        let mut beat = Writer::default();
        beat.udp_header(U_HEARTBEAT, 0, 9).u32(1);
        c.packet(&beat.0);
        c.session.as_mut().unwrap().rx.tick_now = true;
        c.tick();
        let nack = sent.lock().unwrap().iter().find(|p| ty(p) == U_NACK).cloned().expect("a NACK");
        assert_eq!(nack[8..], [1, 0, 0, 0, 1, 0, 1, 0]);
        assert!(frames.lock().unwrap().is_empty());
        c.packet(&video(9, 1, 1, 3, &full));
        assert_eq!(frames.lock().unwrap()[0].1.len(), 2 * MAX_PAYLOAD + 10);

        c.session().unwrap().input.key(0x1E, true);
        assert_eq!(c.take_control().unwrap(), frame_msg(T_KEY, &[0x1E, 0, 1]));
        assert_eq!(c.closed(), connection_broke(&io::ErrorKind::UnexpectedEof.into()));
    }

    #[test]
    fn a_refusal_is_for_the_user() {
        let mut c = Carried::new(params(), "127.0.0.1:47800".parse().unwrap(), Arc::new(|_| {}));
        let why = c.control(&frame_msg(T_HELLO_ACK, &[1])).err().unwrap().to_string();
        assert_eq!(why, crate::session::hello_refused(1, &[]));
        let mut c = Carried::new(params(), "127.0.0.1:47800".parse().unwrap(), Arc::new(|_| {}));
        assert!(c.control(b"HTTP/1.1 400").is_err());
        assert_eq!(c.closed(), HELLO_ACK_CLOSED);
    }
}
