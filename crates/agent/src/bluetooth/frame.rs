//! Message framing over GATT writes and notifications.
//!
//! Every write or notification carries one frame:
//!
//! ```text
//! byte 0      flags: bit 0 FIRST, bit 1 LAST, other bits must be zero
//! bytes 1..3  message id (u16 LE)
//! FIRST only: total message length (u32 LE), CRC-32/IEEE of the message (u32 LE)
//! rest        payload chunk
//! ```
//!
//! A message completes with its LAST frame; its length and checksum must
//! match the FIRST frame's header.

use std::collections::HashMap;
use std::time::{Duration, Instant};

pub(super) const FLAG_FIRST: u8 = 0b01;
pub(super) const FLAG_LAST: u8 = 0b10;
/// Flags and message id.
const HEADER: usize = 3;
/// Flags, message id, total length and CRC-32.
const FIRST_HEADER: usize = HEADER + 8;
/// Smallest frame the agent sends: the default ATT MTU (23) minus 3.
pub(super) const MIN_FRAME: usize = 20;
/// Largest attribute value ATT allows.
pub(super) const MAX_FRAME: usize = 512;

/// The frames of one message, produced lazily so a large response never
/// exists as thousands of small allocations at once.
#[derive(Debug)]
pub(super) struct Frames {
    id: u16,
    payload: Vec<u8>,
    crc: u32,
    frame_size: usize,
    offset: usize,
    started: bool,
    done: bool,
}

impl Frames {
    /// `frame_size` is the largest notification the peer accepts (ATT MTU
    /// − 3); it is clamped to `MIN_FRAME..=MAX_FRAME`.
    pub(super) fn new(id: u16, payload: Vec<u8>, frame_size: usize) -> Self {
        Self {
            id,
            crc: crc32fast::hash(&payload),
            payload,
            frame_size: frame_size.clamp(MIN_FRAME, MAX_FRAME),
            offset: 0,
            started: false,
            done: false,
        }
    }
}

impl Iterator for Frames {
    type Item = Vec<u8>;

    fn next(&mut self) -> Option<Vec<u8>> {
        if self.done {
            return None;
        }
        let first = !self.started;
        let header = if first { FIRST_HEADER } else { HEADER };
        let end = self
            .payload
            .len()
            .min(self.offset + (self.frame_size - header));
        let last = end == self.payload.len();
        let mut flags = 0;
        if first {
            flags |= FLAG_FIRST;
        }
        if last {
            flags |= FLAG_LAST;
        }
        let mut frame = Vec::with_capacity(header + end - self.offset);
        frame.push(flags);
        frame.extend_from_slice(&self.id.to_le_bytes());
        if first {
            // Messages are far below 4 GiB (responses are capped at 1 MiB).
            let total = u32::try_from(self.payload.len()).unwrap_or(u32::MAX);
            frame.extend_from_slice(&total.to_le_bytes());
            frame.extend_from_slice(&self.crc.to_le_bytes());
        }
        frame.extend_from_slice(&self.payload[self.offset..end]);
        self.offset = end;
        self.started = true;
        self.done = last;
        Some(frame)
    }
}

/// What one incoming frame did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Push {
    /// Accepted; the message is not complete yet.
    Pending,
    /// Dropped without a reply: too short to carry a message id, or the
    /// rest of a message that was already rejected.
    Ignored,
    /// A complete, verified message. It stays in flight until
    /// [`Reassembler::finish`].
    Complete { id: u16, message: Vec<u8> },
    /// The message `id` is broken; answer it with `invalid_frame`.
    Rejected { id: u16, reason: String },
}

#[derive(Debug)]
enum Message {
    Receiving {
        total: usize,
        crc: u32,
        data: Vec<u8>,
        deadline: Instant,
    },
    /// Complete and handed to the dispatcher; the response is pending.
    Dispatching,
}

/// Reassembles the messages of one connection.
#[derive(Debug)]
pub(super) struct Reassembler {
    max_message: usize,
    max_in_flight: usize,
    idle_timeout: Duration,
    messages: HashMap<u16, Message>,
    /// Rejected message ids whose remaining frames are dropped silently
    /// until their LAST frame, a new FIRST frame or the idle timeout.
    discarding: HashMap<u16, Instant>,
}

impl Reassembler {
    pub(super) fn new(max_message: usize, max_in_flight: usize, idle_timeout: Duration) -> Self {
        Self {
            max_message,
            max_in_flight,
            idle_timeout,
            messages: HashMap::new(),
            discarding: HashMap::new(),
        }
    }

    pub(super) fn push(&mut self, frame: &[u8], now: Instant) -> Push {
        let [flags, id_lo, id_hi, rest @ ..] = frame else {
            return Push::Ignored;
        };
        let id = u16::from_le_bytes([*id_lo, *id_hi]);
        let first = flags & FLAG_FIRST != 0;
        let last = flags & FLAG_LAST != 0;
        if flags & !(FLAG_FIRST | FLAG_LAST) != 0 {
            return self.reject(id, last, now, "reserved flag bits are set");
        }
        if first {
            self.discarding.remove(&id);
            self.push_first(id, last, rest, now)
        } else {
            self.push_next(id, last, rest, now)
        }
    }

    fn push_first(&mut self, id: u16, last: bool, rest: &[u8], now: Instant) -> Push {
        if self.messages.contains_key(&id) {
            return self.reject(id, last, now, "the message id is already in use");
        }
        if self.messages.len() >= self.max_in_flight {
            let reason = format!("more than {} messages in flight", self.max_in_flight);
            return self.reject(id, last, now, reason);
        }
        let Some((header, chunk)) = rest.split_first_chunk::<8>() else {
            return self.reject(id, last, now, "the first frame is shorter than its header");
        };
        let [l0, l1, l2, l3, c0, c1, c2, c3] = *header;
        let total = usize::try_from(u32::from_le_bytes([l0, l1, l2, l3])).unwrap_or(usize::MAX);
        let crc = u32::from_le_bytes([c0, c1, c2, c3]);
        if total > self.max_message {
            let reason = format!("the message exceeds {} bytes", self.max_message);
            return self.reject(id, last, now, reason);
        }
        if chunk.len() > total {
            return self.reject(id, last, now, "the frame exceeds the message length");
        }
        // Grow with the data instead of trusting the declared length.
        let mut data = Vec::with_capacity(total.min(64 * 1024));
        data.extend_from_slice(chunk);
        self.messages.insert(
            id,
            Message::Receiving {
                total,
                crc,
                data,
                deadline: now + self.idle_timeout,
            },
        );
        if last {
            self.complete(id, now)
        } else {
            Push::Pending
        }
    }

    fn push_next(&mut self, id: u16, last: bool, chunk: &[u8], now: Instant) -> Push {
        match self.messages.get_mut(&id) {
            Some(Message::Receiving {
                total,
                data,
                deadline,
                ..
            }) => {
                if data.len() + chunk.len() > *total {
                    return self.reject(id, last, now, "the frame exceeds the message length");
                }
                data.extend_from_slice(chunk);
                *deadline = now + self.idle_timeout;
                if last {
                    self.complete(id, now)
                } else {
                    Push::Pending
                }
            }
            Some(Message::Dispatching) | None => {
                if let Some(deadline) = self.discarding.get_mut(&id) {
                    if last {
                        self.discarding.remove(&id);
                    } else {
                        *deadline = now + self.idle_timeout;
                    }
                    return Push::Ignored;
                }
                self.reject(id, last, now, "no message with this id is in progress")
            }
        }
    }

    fn complete(&mut self, id: u16, now: Instant) -> Push {
        let Some(Message::Receiving {
            total, crc, data, ..
        }) = self.messages.remove(&id)
        else {
            return Push::Ignored;
        };
        if data.len() != total {
            return self.reject(
                id,
                true,
                now,
                "the message ended before its declared length",
            );
        }
        if crc32fast::hash(&data) != crc {
            return self.reject(id, true, now, "the message checksum does not match");
        }
        self.messages.insert(id, Message::Dispatching);
        Push::Complete { id, message: data }
    }

    /// Drops the partial message `id` (a dispatching one stays in flight)
    /// and, unless this was its last frame, ignores the rest of it.
    fn reject(&mut self, id: u16, last: bool, now: Instant, reason: impl Into<String>) -> Push {
        if matches!(self.messages.get(&id), Some(Message::Receiving { .. })) {
            self.messages.remove(&id);
        }
        if last {
            self.discarding.remove(&id);
        } else {
            self.discarding.insert(id, now + self.idle_timeout);
        }
        Push::Rejected {
            id,
            reason: reason.into(),
        }
    }

    /// The response to `id` has been queued; it no longer counts as in flight.
    pub(super) fn finish(&mut self, id: u16) {
        if matches!(self.messages.get(&id), Some(Message::Dispatching)) {
            self.messages.remove(&id);
        }
    }

    /// Removes messages that received no frame for the idle timeout and
    /// returns their ids, which get an `invalid_frame` response.
    pub(super) fn expire(&mut self, now: Instant) -> Vec<u16> {
        self.discarding.retain(|_, deadline| *deadline > now);
        let expired: Vec<u16> = self
            .messages
            .iter()
            .filter_map(|(id, message)| match message {
                Message::Receiving { deadline, .. } if *deadline <= now => Some(*id),
                _ => None,
            })
            .collect();
        for id in &expired {
            self.messages.remove(id);
            self.discarding.insert(*id, now + self.idle_timeout);
        }
        expired
    }

    /// When [`Reassembler::expire`] next has work.
    pub(super) fn next_deadline(&self) -> Option<Instant> {
        let receiving = self.messages.values().filter_map(|message| match message {
            Message::Receiving { deadline, .. } => Some(*deadline),
            Message::Dispatching => None,
        });
        receiving.chain(self.discarding.values().copied()).min()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TIMEOUT: Duration = Duration::from_secs(30);

    fn reassembler() -> Reassembler {
        Reassembler::new(1024, 4, TIMEOUT)
    }

    fn first(id: u16, flags: u8, total: u32, crc: u32, chunk: &[u8]) -> Vec<u8> {
        let mut frame = vec![flags | FLAG_FIRST];
        frame.extend_from_slice(&id.to_le_bytes());
        frame.extend_from_slice(&total.to_le_bytes());
        frame.extend_from_slice(&crc.to_le_bytes());
        frame.extend_from_slice(chunk);
        frame
    }

    fn next(id: u16, last: bool, chunk: &[u8]) -> Vec<u8> {
        let mut frame = vec![if last { FLAG_LAST } else { 0 }];
        frame.extend_from_slice(&id.to_le_bytes());
        frame.extend_from_slice(chunk);
        frame
    }

    fn feed(r: &mut Reassembler, frames: impl IntoIterator<Item = Vec<u8>>) -> Vec<Push> {
        let now = Instant::now();
        frames.into_iter().map(|f| r.push(&f, now)).collect()
    }

    fn rejected(push: &Push) -> bool {
        matches!(push, Push::Rejected { .. })
    }

    #[test]
    fn crc32_is_ieee() {
        assert_eq!(crc32fast::hash(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn encodes_single_frame_message_bit_exact() {
        // The example in docs/bluetooth.md.
        let frames: Vec<_> = Frames::new(0x0102, b"{}".to_vec(), 185).collect();
        assert_eq!(
            frames,
            vec![vec![
                0x03, 0x02, 0x01, 0x02, 0x00, 0x00, 0x00, 0x43, 0xBF, 0xA6, 0xA3, 0x7B, 0x7D
            ]]
        );
    }

    #[test]
    fn empty_message_is_one_frame() {
        let frames: Vec<_> = Frames::new(7, Vec::new(), 20).collect();
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0][0], FLAG_FIRST | FLAG_LAST);
        assert_eq!(frames[0].len(), FIRST_HEADER);
    }

    #[test]
    fn chunks_respect_the_frame_size() {
        let payload: Vec<u8> = (0..=255).cycle().take(1000).collect();
        let frames: Vec<_> = Frames::new(9, payload.clone(), 50).collect();
        assert!(frames.iter().all(|f| f.len() <= 50));
        // 39 payload bytes in the first frame, 47 in each following one.
        assert_eq!(frames.len(), 1 + (1000 - 39usize).div_ceil(47));
        assert_eq!(frames[0][0], FLAG_FIRST);
        assert!(frames[1..frames.len() - 1].iter().all(|f| f[0] == 0));
        assert_eq!(frames[frames.len() - 1][0], FLAG_LAST);
        let mut r = reassembler();
        r.max_message = 4096;
        let pushes = feed(&mut r, frames);
        assert_eq!(
            pushes.last(),
            Some(&Push::Complete {
                id: 9,
                message: payload
            })
        );
    }

    #[test]
    fn frame_size_is_clamped() {
        let payload = vec![1u8; 2000];
        assert!(Frames::new(1, payload.clone(), 3).all(|f| f.len() <= MIN_FRAME));
        assert_eq!(
            Frames::new(1, payload.clone(), 3).next().map(|f| f.len()),
            Some(20)
        );
        assert!(Frames::new(1, payload, 4096).all(|f| f.len() <= MAX_FRAME));
    }

    #[test]
    fn round_trips_at_minimum_frame_size() {
        let payload = br#"{"method":"GET","path":"/api/v1/health"}"#.to_vec();
        let mut r = reassembler();
        let pushes = feed(&mut r, Frames::new(42, payload.clone(), 20));
        assert!(
            pushes[..pushes.len() - 1]
                .iter()
                .all(|p| *p == Push::Pending)
        );
        assert_eq!(
            pushes.last(),
            Some(&Push::Complete {
                id: 42,
                message: payload
            })
        );
    }

    #[test]
    fn interleaved_messages_reassemble_independently() {
        let a: Vec<_> = Frames::new(1, vec![b'a'; 60], 20).collect();
        let b: Vec<_> = Frames::new(2, vec![b'b'; 60], 20).collect();
        let mut r = reassembler();
        let mut done = Vec::new();
        for (fa, fb) in a.iter().zip(&b) {
            for frame in [fa, fb] {
                if let Push::Complete { id, message } = r.push(frame, Instant::now()) {
                    done.push((id, message));
                }
            }
        }
        assert_eq!(done, vec![(1, vec![b'a'; 60]), (2, vec![b'b'; 60])]);
    }

    #[test]
    fn out_of_order_chunks_fail_the_checksum() {
        let mut frames: Vec<_> = Frames::new(3, (0..100).collect(), 20).collect();
        let len = frames.len();
        frames.swap(1, 2);
        // Keep the LAST flag on the final frame.
        assert_eq!(frames[len - 1][0], FLAG_LAST);
        let mut r = reassembler();
        let pushes = feed(&mut r, frames);
        assert!(matches!(
            pushes.last(),
            Some(Push::Rejected { id: 3, reason }) if reason.contains("checksum")
        ));
    }

    #[test]
    fn corrupted_byte_fails_the_checksum() {
        let mut frames: Vec<_> = Frames::new(4, vec![7; 30], 185).collect();
        let last = frames[0].len() - 1;
        frames[0][last] ^= 0xff;
        let mut r = reassembler();
        assert!(rejected(&feed(&mut r, frames)[0]));
    }

    #[test]
    fn duplicate_chunk_overflows_the_declared_length() {
        let frames: Vec<_> = Frames::new(5, vec![1; 40], 20).collect();
        let mut r = reassembler();
        let mut sent = vec![frames[0].clone(), frames[1].clone(), frames[1].clone()];
        sent.extend(frames[2..].iter().cloned());
        let pushes = feed(&mut r, sent);
        let rejections: Vec<_> = pushes.iter().filter(|p| rejected(p)).collect();
        // One answer for the broken message; its remaining frames are dropped.
        assert_eq!(rejections.len(), 1, "{pushes:?}");
        assert!(pushes.iter().all(|p| !matches!(p, Push::Complete { .. })));
    }

    #[test]
    fn duplicate_first_frame_rejects_the_message() {
        let frames: Vec<_> = Frames::new(6, vec![1; 40], 20).collect();
        let mut r = reassembler();
        let pushes = feed(&mut r, [frames[0].clone(), frames[0].clone()]);
        assert_eq!(pushes[0], Push::Pending);
        assert!(rejected(&pushes[1]));
        // The rest of the message is ignored, not answered frame by frame.
        assert_eq!(
            feed(&mut r, frames[1..].iter().cloned()),
            vec![Push::Ignored; frames.len() - 1]
        );
        // The id is usable again afterwards.
        let pushes = feed(&mut r, Frames::new(6, b"ok".to_vec(), 20));
        assert!(matches!(pushes[0], Push::Complete { id: 6, .. }));
    }

    #[test]
    fn ends_before_declared_length() {
        let mut r = reassembler();
        let crc = crc32fast::hash(b"abcd");
        let pushes = feed(&mut r, [first(8, 0, 4, crc, b"ab"), next(8, true, b"c")]);
        assert!(matches!(&pushes[1], Push::Rejected { id: 8, reason } if reason.contains("ended")));
    }

    #[test]
    fn oversized_message_is_rejected_from_its_header() {
        let mut r = reassembler();
        let pushes = feed(
            &mut r,
            [
                first(9, 0, 1025, 0, b"x"),
                next(9, false, b"y"),
                next(9, true, b"z"),
            ],
        );
        assert!(rejected(&pushes[0]));
        assert_eq!(pushes[1..], [Push::Ignored, Push::Ignored]);
    }

    #[test]
    fn continuation_without_first_is_rejected_once() {
        let mut r = reassembler();
        let pushes = feed(
            &mut r,
            [
                next(10, false, b"a"),
                next(10, false, b"b"),
                next(10, true, b"c"),
            ],
        );
        assert!(rejected(&pushes[0]));
        assert_eq!(pushes[1..], [Push::Ignored, Push::Ignored]);
        // A lone LAST frame is answered, with nothing left to discard.
        assert!(rejected(&r.push(&next(10, true, b""), Instant::now())));
        assert_eq!(r.next_deadline(), None);
    }

    #[test]
    fn short_and_reserved_frames() {
        let mut r = reassembler();
        assert_eq!(r.push(&[FLAG_FIRST, 1], Instant::now()), Push::Ignored);
        assert!(rejected(&r.push(&[0x07, 1, 0], Instant::now())));
        assert!(rejected(
            &r.push(&[FLAG_FIRST | FLAG_LAST, 2, 0, 1], Instant::now())
        ));
    }

    #[test]
    fn in_flight_limit_counts_partial_and_dispatching_messages() {
        let mut r = reassembler();
        let now = Instant::now();
        assert!(matches!(
            r.push(&first(1, FLAG_LAST, 0, 0, b""), now),
            Push::Complete { .. }
        ));
        for id in 2..=4 {
            assert_eq!(r.push(&first(id, 0, 10, 0, b"x"), now), Push::Pending);
        }
        assert!(rejected(&r.push(&first(5, FLAG_LAST, 0, 0, b""), now)));
        // A response going out frees a slot.
        r.finish(1);
        assert!(matches!(
            r.push(&first(5, FLAG_LAST, 0, 0, b""), now),
            Push::Complete { id: 5, .. }
        ));
        // A dispatching id cannot be reused until its response is queued.
        assert!(rejected(&r.push(&first(5, FLAG_LAST, 0, 0, b""), now)));
    }

    #[test]
    fn idle_messages_expire() {
        let mut r = reassembler();
        let start = Instant::now();
        assert_eq!(r.push(&first(1, 0, 10, 0, b"ab"), start), Push::Pending);
        assert_eq!(r.push(&first(2, 0, 10, 0, b"ab"), start), Push::Pending);
        // Progress on message 2 extends its deadline.
        let later = start + Duration::from_secs(20);
        assert_eq!(r.push(&next(2, false, b"cd"), later), Push::Pending);
        assert_eq!(r.next_deadline(), Some(start + TIMEOUT));
        assert!(r.expire(start + Duration::from_secs(29)).is_empty());
        assert_eq!(r.expire(start + TIMEOUT), vec![1]);
        // Late frames of the expired message are dropped silently.
        assert_eq!(
            r.push(&next(1, false, b"cd"), start + TIMEOUT),
            Push::Ignored
        );
        assert_eq!(r.expire(later + TIMEOUT), vec![2]);
        assert!(r.expire(later + TIMEOUT * 3).is_empty());
        assert_eq!(r.next_deadline(), None);
    }
}
