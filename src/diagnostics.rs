use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::Path;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const REPORT_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Default)]
pub struct Counters {
    pub packets: u64,
    pub audio_ms: f64,
    pub forward_jumps: u64,
    pub jumped_slots: u64,
    pub late_or_duplicate: u64,
    pub playback_skipped_slots: u64,
    pub socket_errors: u64,
    pub truncated: u64,
    pub oversized: u64,
    pub pending_peak: usize,
    pub receive_gap: Duration,
    pub loop_gap: Duration,
    pub idle_sleep_time: Duration,
    pub order_wait: Duration,
    pub poll_time: Duration,
    pub write_time: Duration,
    pub playback_call_time: Duration,
    pub writes: u64,
    pub concealment_ms: f64,
    pub underflows: u64,
    pub first_underflow_s: Option<f64>,
    pub last_underflow_s: Option<f64>,
    pub output_errors: u64,
    pub open_attempts: u64,
    pub opens: u64,
    pub unavailable_packets: u64,
    pub device_changes: u64,
    pub resets: u64,
    pub discarded_pending: u64,
    pub drained_datagrams: u64,
}

// Observations only: nothing here decides whether to receive, queue, or play audio.
pub struct Diagnostics {
    pub counts: Counters,
    output: Box<dyn Write>,
    started: Instant,
    reported: Instant,
    last_loop: Instant,
    last_received: Option<Instant>,
    highest_sequence: Option<u32>,
    last_selected: Option<u32>,
    waiting_since: Option<Instant>,
    format: Option<(u32, u8)>,
    packet_frames: Option<(u16, u16)>,
    pub output_latency_ms: Option<f64>,
    pub output_sample_rate: Option<f64>,
    pub last_output_error: Option<String>,
    pub last_socket_error: Option<String>,
}

fn ms(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

impl Diagnostics {
    pub fn start(path: Option<&Path>) -> io::Result<Self> {
        let mut output: Box<dyn Write> = match path {
            Some(path) => {
                let file = OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(path)
                    .map_err(|error| {
                        io::Error::new(error.kind(), format!(
                            "could not open diagnostics log '{}': {error}", path.display()
                        ))
                    })?;
                Box::new(file)
            }
            None => Box::new(io::stderr()),
        };
        writeln!(output, "diagnostics enabled: 5-second summaries; counters are per window, times are milliseconds unless labeled otherwise")?;
        Ok(Self::new(Instant::now(), output))
    }

    fn new(now: Instant, output: Box<dyn Write>) -> Self {
        Self {
            counts: Counters::default(),
            output,
            started: now,
            reported: now,
            last_loop: now,
            last_received: None,
            highest_sequence: None,
            last_selected: None,
            waiting_since: None,
            format: None,
            packet_frames: None,
            output_latency_ms: None,
            output_sample_rate: None,
            last_output_error: None,
            last_socket_error: None,
        }
    }

    pub fn received(
        &mut self,
        sequence: u32,
        frames: u16,
        rate: Option<u32>,
        channels: u8,
        now: Instant,
    ) {
        self.counts.packets += 1;
        if let Some(last) = self.last_received {
            self.counts.receive_gap = self.counts.receive_gap.max(now - last);
        }
        self.last_received = Some(now);
        if let Some(previous) = self.highest_sequence {
            let delta = sequence.wrapping_sub(previous) as i32;
            if delta > 0 {
                if delta > 1 {
                    self.counts.forward_jumps += 1;
                    self.counts.jumped_slots += (delta - 1) as u64;
                }
                self.highest_sequence = Some(sequence);
            } else {
                self.counts.late_or_duplicate += 1;
            }
        } else {
            self.highest_sequence = Some(sequence);
        }
        if let Some(rate) = rate {
            self.counts.audio_ms += frames as f64 * 1000.0 / rate as f64;
            self.format = Some((rate, channels));
        }
        self.packet_frames = Some(match self.packet_frames {
            Some((min, max)) => (min.min(frames), max.max(frames)),
            None => (frames, frames),
        });
    }

    pub fn waiting(&mut self, now: Instant) {
        self.waiting_since.get_or_insert(now);
    }

    fn finish_wait(&mut self, now: Instant) {
        if let Some(started) = self.waiting_since.take() {
            self.counts.order_wait += now - started;
        }
    }

    pub fn selected(&mut self, sequence: u32, now: Instant) {
        self.finish_wait(now);
        if let Some(previous) = self.last_selected {
            let delta = sequence.wrapping_sub(previous) as i32;
            if delta > 1 {
                self.counts.playback_skipped_slots += (delta - 1) as u64;
            }
        }
        self.last_selected = Some(sequence);
    }

    pub fn reset(&mut self, pending: usize, now: Instant) {
        self.finish_wait(now);
        self.counts.resets += 1;
        self.counts.discarded_pending += pending as u64;
        // Intentional drains must not be misreported as network sequence gaps.
        self.highest_sequence = None;
        self.last_selected = None;
        self.last_received = None;
    }

    pub fn underflow(&mut self, now: Instant) {
        self.counts.underflows += 1;
        let elapsed = (now - self.started).as_secs_f64();
        self.counts.first_underflow_s.get_or_insert(elapsed);
        self.counts.last_underflow_s = Some(elapsed);
    }

    pub fn tick(&mut self, now: Instant) -> bool {
        self.counts.loop_gap = self.counts.loop_gap.max(now - self.last_loop);
        self.last_loop = now;
        now - self.reported >= REPORT_INTERVAL
    }

    pub fn report(&mut self, now: Instant, pending: usize, pending_audio_ms: f64) -> io::Result<()> {
        if let Some(started) = self.waiting_since.as_mut() {
            self.counts.order_wait += now - *started;
            *started = now;
        }
        let c = &self.counts;
        let interval = (now - self.reported).as_secs_f64();
        let unix_s = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let report = format!(
            "[diag +{:.1}s unix={unix_s} window={interval:.2}s]\n\
             rx: packets={} audio_ms={:.1} format={:?} packet_frames_min_max={:?} forward_jumps={} jumped_slots={} late_or_duplicate={} selected_skipped_slots={}\n\
             queue: pending={} pending_audio_ms={pending_audio_ms:.1} peak_packets={} order_wait_ms={:.1} resets={} discarded_pending={} drained_datagrams={}\n\
             timing: max_receive_gap_ms={:.1} receive_idle_ms={:.1} max_loop_gap_ms={:.1} max_idle_sleep_ms={:.1} max_device_poll_ms={:.1} max_pa_write_ms={:.1} max_playback_call_ms={:.1}\n\
             output: writes={} concealment_ms={:.1} underflows={} underflow_first_last_s={:?}/{:?} errors={} open_attempts={} opens={} unavailable_packets={} device_changes={} reported_latency_ms={:?} reported_rate={:?} last_error={:?}\n\
             input: socket_errors={} last_socket_error={:?} truncated={} oversized={}\n",
            (now - self.started).as_secs_f64(),
            c.packets, c.audio_ms, self.format, self.packet_frames, c.forward_jumps,
            c.jumped_slots, c.late_or_duplicate, c.playback_skipped_slots,
            pending, c.pending_peak, ms(c.order_wait), c.resets, c.discarded_pending, c.drained_datagrams,
            ms(c.receive_gap), self.last_received.map(|last| ms(now - last)).unwrap_or(0.0),
            ms(c.loop_gap), ms(c.idle_sleep_time), ms(c.poll_time), ms(c.write_time), ms(c.playback_call_time),
            c.writes, c.concealment_ms, c.underflows, c.first_underflow_s, c.last_underflow_s, c.output_errors,
            c.open_attempts, c.opens, c.unavailable_packets, c.device_changes,
            self.output_latency_ms, self.output_sample_rate, self.last_output_error,
            c.socket_errors, self.last_socket_error, c.truncated, c.oversized,
        );
        self.output.write_all(report.as_bytes())?;
        self.counts = Counters::default();
        self.counts.pending_peak = pending;
        self.packet_frames = None;
        self.reported = now;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reordered_packets_are_not_counted_as_playback_loss() {
        let now = Instant::now();
        let mut d = Diagnostics::new(now, Box::new(io::sink()));
        for seq in [10, 12, 11, 12, 13] {
            d.received(seq, 256, Some(48000), 2, now);
        }
        for seq in [10, 11, 12, 13] {
            d.selected(seq, now);
        }
        assert_eq!(d.counts.forward_jumps, 1);
        assert_eq!(d.counts.jumped_slots, 1);
        assert_eq!(d.counts.late_or_duplicate, 2);
        assert_eq!(d.counts.playback_skipped_slots, 0);
    }

    #[test]
    fn sequence_wrap_and_intentional_drain_do_not_look_like_loss() {
        let now = Instant::now();
        let mut d = Diagnostics::new(now, Box::new(io::sink()));
        for seq in [u32::MAX - 1, u32::MAX, 0, 1] {
            d.received(seq, 256, Some(48000), 2, now);
            d.selected(seq, now);
        }
        d.reset(3, now);
        d.received(100, 256, Some(48000), 2, now);
        d.selected(100, now);
        assert_eq!(d.counts.jumped_slots, 0);
        assert_eq!(d.counts.late_or_duplicate, 0);
        assert_eq!(d.counts.playback_skipped_slots, 0);
        assert_eq!(d.counts.discarded_pending, 3);
    }

    #[test]
    fn measures_wait_and_actual_selected_gap() {
        let now = Instant::now();
        let mut d = Diagnostics::new(now, Box::new(io::sink()));
        d.selected(1, now);
        d.waiting(now);
        d.waiting(now + Duration::from_millis(10));
        d.selected(4, now + Duration::from_millis(170));
        d.underflow(now + Duration::from_millis(171));
        assert_eq!(d.counts.order_wait, Duration::from_millis(170));
        assert_eq!(d.counts.playback_skipped_slots, 2);
        assert_eq!(d.counts.underflows, 1);
        assert_eq!(d.counts.first_underflow_s, Some(0.171));
        assert!(!d.tick(now + Duration::from_secs(4)));
        assert!(d.tick(now + Duration::from_secs(5)));
    }

    #[test]
    fn reporting_preserves_sequence_tracking_and_splits_ongoing_wait() {
        let now = Instant::now();
        let mut d = Diagnostics::new(now, Box::new(io::sink()));
        d.received(1, 256, Some(48000), 2, now);
        d.selected(1, now);
        d.waiting(now + Duration::from_secs(4));
        d.report(now + Duration::from_secs(5), 1, 256.0 / 48.0).unwrap();
        assert_eq!(d.counts.packets, 0);
        assert_eq!(d.counts.order_wait, Duration::ZERO);
        assert_eq!(d.counts.pending_peak, 1);
        d.received(3, 128, Some(48000), 2, now + Duration::from_secs(6));
        d.selected(3, now + Duration::from_secs(6));
        assert_eq!(d.counts.jumped_slots, 1);
        assert_eq!(d.counts.playback_skipped_slots, 1);
        assert_eq!(d.counts.order_wait, Duration::from_secs(1));
        assert_eq!(d.packet_frames, Some((128, 128)));
        assert!((d.counts.audio_ms - 128.0 / 48.0).abs() < 0.001);
    }
}
