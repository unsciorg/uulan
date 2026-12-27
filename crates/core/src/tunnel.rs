//! How a web viewer's session travels between the page and the gateway in the host
//! (PROTOCOL.md "Web viewer"). A page can open neither TCP connections nor UDP sockets, so the
//! gateway opens them for it and passes the bytes on unchanged. What is added on the way is only
//! what tells streams and packets apart, here for both ends.

/// The first byte of a WebTransport stream the page opens: what it is joined to.
pub const STREAM_CONTROL: u8 = 1;
/// A file connection (FILE_HELLO onwards).
pub const STREAM_FILES: u8 = 2;
/// Packets ([`push_packet`]) for the UDP port that don't fit a datagram.
pub const STREAM_PACKETS: u8 = 3;

/// The first byte of a datagram.
const WHOLE: u8 = 0;
const FIRST_HALF: u8 = 1;
const SECOND_HALF: u8 = 2;

/// Datagrams for one packet: until the path is known to carry a full one, `room` (what a
/// datagram may hold) can be smaller than the packet.
#[derive(Default)]
pub struct Splitter {
    id: u8,
    buf: Vec<u8>,
}

impl Splitter {
    pub fn split(&mut self, packet: &[u8], room: usize, mut send: impl FnMut(&[u8])) {
        if packet.len() < room {
            return self.send(&[WHOLE], packet, &mut send);
        }
        // The first as large as it goes, so that the second is a small one.
        let first = room.saturating_sub(2).min(packet.len());
        if packet.len() - first + 2 > room {
            return;
        }
        self.id = self.id.wrapping_add(1);
        let id = self.id;
        self.send(&[FIRST_HALF, id], &packet[..first], &mut send);
        self.send(&[SECOND_HALF, id], &packet[first..], &mut send);
    }

    fn send(&mut self, head: &[u8], body: &[u8], send: &mut impl FnMut(&[u8])) {
        self.buf.clear();
        self.buf.extend_from_slice(head);
        self.buf.extend_from_slice(body);
        send(&self.buf);
    }
}

/// Puts packets sent with [`Splitter`] together again, in whatever order the halves arrive.
#[derive(Default)]
pub struct Joiner {
    /// Halves whose other one hasn't come: (id, which, bytes), oldest first.
    halves: Vec<(u8, u8, Vec<u8>)>,
    joined: Vec<u8>,
}

/// Halves kept: enough for the reordering of a local network, few enough that an id doesn't
/// come round again meanwhile.
const HALVES: usize = 64;

impl Joiner {
    /// The packet that is complete with this datagram.
    pub fn datagram<'a>(&'a mut self, d: &'a [u8]) -> Option<&'a [u8]> {
        match d {
            [WHOLE, packet @ ..] => Some(packet),
            [which @ (FIRST_HALF | SECOND_HALF), id, half @ ..] => {
                let Some(i) = self.halves.iter().position(|(i, w, _)| i == id && w != which) else {
                    if self.halves.len() == HALVES {
                        self.halves.remove(0);
                    }
                    self.halves.push((*id, *which, half.to_vec()));
                    return None;
                };
                let (_, _, other) = self.halves.remove(i);
                let (a, b) = if *which == FIRST_HALF { (half, &other[..]) } else { (&other[..], half) };
                self.joined.clear();
                self.joined.extend_from_slice(a);
                self.joined.extend_from_slice(b);
                Some(&self.joined)
            }
            _ => None,
        }
    }
}

/// Adds a packet to a message or stream that carries several.
pub fn push_packet(to: &mut Vec<u8>, packet: &[u8]) {
    to.extend_from_slice(&(packet.len() as u16).to_le_bytes());
    to.extend_from_slice(packet);
}

/// Takes the next packet off `from`. None: no whole one is left.
pub fn next_packet<'a>(from: &mut &'a [u8]) -> Option<&'a [u8]> {
    let (head, rest) = from.split_first_chunk::<2>()?;
    let (packet, rest) = rest.split_at_checked(u16::from_le_bytes(*head) as usize)?;
    *from = rest;
    Some(packet)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packets_survive_small_datagrams_out_of_order() {
        let packets: Vec<Vec<u8>> = (0..5u8).map(|i| vec![i; 900 + 120 * i as usize]).collect();
        let (mut s, mut sent) = (Splitter::default(), Vec::new());
        for p in &packets {
            s.split(p, 1162, |d| {
                assert!(d.len() <= 1162);
                sent.push(d.to_vec())
            });
        }
        assert_eq!(sent.len(), 7, "the last two in halves");
        sent.reverse();
        let mut j = Joiner::default();
        let mut got: Vec<Vec<u8>> = sent.iter().filter_map(|d| j.datagram(d).map(<[u8]>::to_vec)).collect();
        got.reverse();
        assert_eq!(got, packets);
        assert!(j.halves.is_empty());
    }

    #[test]
    fn halves_that_stay_alone_are_dropped() {
        let (mut s, mut j) = (Splitter::default(), Joiner::default());
        for _ in 0..300 {
            let mut first = true;
            s.split(&[1; 1200], 1100, |d| {
                if std::mem::take(&mut first) {
                    assert!(j.datagram(d).is_none());
                }
            });
        }
        assert_eq!(j.halves.len(), HALVES);
        assert!(j.datagram(&[]).is_none() && j.datagram(&[9, 1, 2]).is_none() && j.datagram(&[FIRST_HALF]).is_none());
        s.split(&[1; 3000], 1100, |_| panic!("can't be sent in two"));
    }

    #[test]
    fn several_packets_in_one_message() {
        let mut m = Vec::new();
        push_packet(&mut m, &[1, 2, 3]);
        push_packet(&mut m, &[]);
        push_packet(&mut m, &[4]);
        m.extend([9, 0, 1]);
        let mut left = &m[..];
        let got: Vec<&[u8]> = std::iter::from_fn(|| next_packet(&mut left)).collect();
        assert_eq!(got, [&[1u8, 2, 3][..], &[], &[4]]);
        assert_eq!(left, [9, 0, 1]);
    }
}
