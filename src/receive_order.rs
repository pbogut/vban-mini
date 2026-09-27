use std::time::{Duration, Instant};

// Only wait when a later packet exposes a hole. In-order audio and startup
// never wait, and receiving more future packets cannot extend this deadline.
const REORDER_GRACE: Duration = Duration::from_millis(5);
const MAX_CONCEALMENT_MS: u64 = 20;

#[derive(Default)]
pub struct PacketOrder {
    last: Option<u32>,
    gap_since: Option<Instant>,
}

impl PacketOrder {
    pub fn is_future(&self, sequence: u32) -> bool {
        self.last
            .map(|last| sequence.wrapping_sub(last) as i32 > 0)
            .unwrap_or(true)
    }

    pub fn next(&mut self, sequences: impl Iterator<Item = u32>, now: Instant) -> Option<usize> {
        let Some(last) = self.last else {
            return sequences.enumerate().next().map(|(index, _)| index);
        };
        let nearest = sequences
            .enumerate()
            .filter_map(|(index, sequence)| {
                let delta = sequence.wrapping_sub(last) as i32;
                (delta > 0).then_some((index, delta))
            })
            .min_by_key(|&(_, delta)| delta);
        match nearest {
            Some((index, 1)) => Some(index),
            Some((index, _)) => {
                let started = *self.gap_since.get_or_insert(now);
                (now - started >= REORDER_GRACE).then_some(index)
            }
            None => {
                self.gap_since = None;
                None
            }
        }
    }

    pub fn waiting(&self) -> bool {
        self.gap_since.is_some()
    }

    // Return the number of missing packet positions, not a sample count:
    // VBAN does not encode the duration of a packet we never received.
    pub fn selected(&mut self, sequence: u32) -> u32 {
        let missing = self
            .last
            .map(|last| sequence.wrapping_sub(last).saturating_sub(1))
            .unwrap_or(0);
        self.last = Some(sequence);
        self.gap_since = None;
        missing
    }
}

// Estimate short losses using the previous packet's frame count. Bound the
// total, even for a huge sequence jump, to avoid queuing seconds of silence.
pub fn concealment_frames(missing: u32, previous_frames: u16, sample_rate: u32) -> u32 {
    (u64::from(missing) * u64::from(previous_frames))
        .min(u64::from(sample_rate) * MAX_CONCEALMENT_MS / 1000) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn next(order: &mut PacketOrder, sequences: &[u32], now: Instant) -> Option<usize> {
        order.next(sequences.iter().copied(), now)
    }

    #[test]
    fn startup_and_in_order_packets_have_no_added_wait() {
        let now = Instant::now();
        let mut order = PacketOrder::default();
        assert_eq!(next(&mut order, &[0], now), Some(0));
        assert_eq!(order.selected(0), 0);
        assert_eq!(next(&mut order, &[1], now), Some(0));
        assert_eq!(order.selected(1), 0);
    }

    #[test]
    fn one_lost_packet_resumes_with_only_one_future_packet() {
        let now = Instant::now();
        let mut order = PacketOrder::default();
        order.selected(10);
        assert_eq!(next(&mut order, &[12], now), None);
        assert!(order.waiting());
        assert_eq!(
            next(&mut order, &[12], now + Duration::from_millis(4)),
            None
        );
        assert_eq!(next(&mut order, &[12], now + REORDER_GRACE), Some(0));
        assert_eq!(order.selected(12), 1);
        assert!(!order.waiting());
        assert_eq!(next(&mut order, &[13], now + REORDER_GRACE), Some(0));
    }

    #[test]
    fn reordered_packet_within_grace_is_played_before_future_packet() {
        let now = Instant::now();
        let mut order = PacketOrder::default();
        order.selected(10);
        assert_eq!(next(&mut order, &[12], now), None);
        let arrived = now + Duration::from_millis(2);
        assert_eq!(next(&mut order, &[12, 11], arrived), Some(1));
        assert_eq!(order.selected(11), 0);
        assert_eq!(next(&mut order, &[12], arrived), Some(0));
        assert_eq!(order.selected(12), 0);
    }

    #[test]
    fn future_arrivals_do_not_restart_deadline_and_nearest_wins() {
        let now = Instant::now();
        let mut order = PacketOrder::default();
        order.selected(10);
        assert_eq!(next(&mut order, &[15], now), None);
        assert_eq!(
            next(&mut order, &[15, 12], now + Duration::from_millis(4)),
            None
        );
        assert_eq!(
            next(&mut order, &[15, 12, 16], now + REORDER_GRACE),
            Some(1)
        );
        assert_eq!(order.selected(12), 1);
        assert!(!order.is_future(11));
        assert!(!order.is_future(12));
        assert!(order.is_future(13));
    }

    #[test]
    fn wraparound_and_signed_boundary_preserve_order() {
        let now = Instant::now();
        for last in [i32::MAX as u32, u32::MAX] {
            let mut order = PacketOrder::default();
            order.selected(last);
            let expected = last.wrapping_add(1);
            assert!(order.is_future(expected));
            assert_eq!(next(&mut order, &[last, expected], now), Some(1));
            assert_eq!(order.selected(expected), 0);
        }
    }

    #[test]
    fn stale_packets_cannot_hold_recovery_open() {
        let now = Instant::now();
        let mut order = PacketOrder::default();
        order.selected(10);
        assert_eq!(next(&mut order, &[9, 10], now), None);
        assert!(!order.waiting());
        assert_eq!(next(&mut order, &[12], now), None);
        order = PacketOrder::default();
        assert_eq!(next(&mut order, &[1], now), Some(0));
        assert_eq!(order.selected(1), 0);
    }

    #[test]
    fn concealment_matches_short_loss_and_caps_large_gaps() {
        assert_eq!(concealment_frames(0, 256, 48000), 0);
        assert_eq!(concealment_frames(1, 256, 48000), 256);
        assert_eq!(concealment_frames(3, 256, 48000), 768);
        assert_eq!(concealment_frames(100, 256, 48000), 960);
        assert_eq!(concealment_frames(u32::MAX, 256, 48000), 960);
        assert_eq!(concealment_frames(100, 128, 44100), 882);
    }
}
