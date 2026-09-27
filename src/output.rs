use crate::diagnostics::Diagnostics;
use byteorder::{LittleEndian, ReadBytesExt};
use portaudio::stream::Buffer;
use portaudio::{Blocking, Output, PortAudio, Stream};
use std::io::Cursor;
use std::time::{Duration, Instant};

const RETRY_INTERVAL: Duration = Duration::from_millis(500);

type BlockingStream = Stream<Blocking<Buffer>, Output<i16>>;

// Keep retry timing independent of packet arrival rate. Endpoint changes can
// bypass the delay, but a failed attempt must not retry for every audio packet.
struct Reconnect {
    next_attempt: Instant,
    refresh: bool,
}

impl Reconnect {
    fn new(now: Instant) -> Self {
        Self {
            next_attempt: now,
            refresh: false,
        }
    }

    fn changed(&mut self, now: Instant) {
        self.next_attempt = now;
        self.refresh = true;
    }

    fn failed(&mut self, now: Instant) {
        self.next_attempt = now + RETRY_INTERVAL;
        self.refresh = true;
    }

    fn ready(&self, now: Instant) -> bool {
        now >= self.next_attempt
    }
}

#[cfg(any(windows, test))]
#[derive(Default)]
struct DefaultDevice {
    // The outer Option distinguishes an unsuccessful initial query from an
    // observed absence of an output device.
    endpoint: Option<Option<String>>,
}

#[cfg(any(windows, test))]
impl DefaultDevice {
    fn observe(&mut self, endpoint: Option<String>) -> bool {
        let changed = self.endpoint.as_ref() != Some(&endpoint);
        self.endpoint = Some(endpoint);
        changed
    }
}

#[cfg(windows)]
struct DeviceWatch {
    device: DefaultDevice,
    next_check: Instant,
    last_error: Option<String>,
}

#[cfg(windows)]
impl DeviceWatch {
    fn new() -> Self {
        Self {
            device: DefaultDevice::default(),
            next_check: Instant::now(),
            last_error: None,
        }
    }

    fn poll(&mut self) -> bool {
        let now = Instant::now();
        if now < self.next_check {
            return false;
        }
        self.next_check = now + RETRY_INTERVAL;
        match crate::windows_output::default_endpoint() {
            Ok(endpoint) => {
                self.last_error = None;
                self.device.observe(endpoint)
            }
            Err(error) => {
                let message = error.to_string();
                if self.last_error.as_ref() != Some(&message) {
                    eprintln!("couldn't check Windows default output: {message}");
                    self.last_error = Some(message);
                }
                false
            }
        }
    }
}

pub struct Playback {
    // Streams must be dropped before PortAudio so its cached devices can be
    // refreshed. This receiver owns the process's only PortAudio instance.
    stream: Option<BlockingStream>,
    pa: Option<PortAudio>,
    format: Option<(u32, u8)>,
    reconnect: Reconnect,
    last_error: Option<String>,
    #[cfg(windows)]
    devices: DeviceWatch,
}

impl Playback {
    pub fn new() -> Self {
        #[cfg(windows)]
        let devices = {
            let mut devices = DeviceWatch::new();
            devices.poll();
            devices
        };
        Self {
            stream: None,
            pa: None,
            format: None,
            reconnect: Reconnect::new(Instant::now()),
            last_error: None,
            #[cfg(windows)]
            devices,
        }
    }

    fn close_stream(&mut self) {
        if let Some(mut stream) = self.stream.take() {
            // Don't drain audio intended for the previous output.
            let _ = stream.abort();
        }
        self.format = None;
    }

    // Called even during network silence. Returns true when queued audio
    // should be discarded following an endpoint change.
    pub fn poll(&mut self) -> bool {
        #[cfg(windows)]
        if self.devices.poll() {
            println!("default audio output changed; reconnecting playback");
            self.close_stream();
            self.pa = None;
            self.reconnect.changed(Instant::now());
            return true;
        }
        false
    }

    fn open(&mut self, sample_rate: u32, channels: u8) -> Result<(), portaudio::Error> {
        if self.reconnect.refresh {
            self.pa = None;
        }
        if self.pa.is_none() {
            self.pa = Some(PortAudio::new()?);
        }
        let pa = self.pa.as_ref().unwrap();
        let settings =
            pa.default_output_stream_settings::<i16>(channels as i32, sample_rate as f64, 1024)?;
        let mut stream = pa.open_blocking_stream(settings)?;
        stream.start()?;
        if let Ok(device) = pa.default_output_device().and_then(|id| pa.device_info(id)) {
            println!("playing on default output: {}", device.name);
        }
        self.stream = Some(stream);
        self.format = Some((sample_rate, channels));
        self.reconnect.refresh = false;
        self.last_error = None;
        Ok(())
    }

    fn failed(&mut self, error: portaudio::Error) {
        self.close_stream();
        self.reconnect.failed(Instant::now());
        let message = error.to_string();
        if self.last_error.as_ref() != Some(&message) {
            eprintln!("audio output unavailable: {message}; retrying automatically");
            self.last_error = Some(message);
        }
    }

    // A successful reopen asks the receiver to discard stale network audio
    // before writing anything to the new stream.
    pub fn write(
        &mut self,
        data: &[u8],
        sample_rate: u32,
        channels: u8,
        frames: u16,
        mut diagnostics: Option<&mut Diagnostics>,
    ) -> bool {
        if self.stream.is_some() && self.format != Some((sample_rate, channels)) {
            self.close_stream();
            self.reconnect.changed(Instant::now());
        }
        if self.stream.is_none() {
            if !self.reconnect.ready(Instant::now()) {
                if let Some(d) = diagnostics.as_deref_mut() {
                    d.counts.unavailable_packets += 1;
                }
                return false;
            }
            #[cfg(windows)]
            if self.devices.device.endpoint == Some(None) {
                if let Some(d) = diagnostics.as_deref_mut() {
                    d.counts.unavailable_packets += 1;
                }
                self.reconnect.failed(Instant::now());
                return false;
            }
            if let Some(d) = diagnostics.as_deref_mut() {
                d.counts.open_attempts += 1;
            }
            match self.open(sample_rate, channels) {
                Ok(()) => {
                    if let Some(d) = diagnostics.as_deref_mut() {
                        d.counts.opens += 1;
                        let info = self.stream.as_ref().unwrap().info();
                        d.output_latency_ms = Some(info.output_latency * 1000.0);
                        d.output_sample_rate = Some(info.sample_rate);
                    }
                    return true;
                }
                Err(error) => {
                    if let Some(d) = diagnostics.as_deref_mut() {
                        d.counts.output_errors += 1;
                        d.counts.unavailable_packets += 1;
                        d.last_output_error = Some(error.to_string());
                    }
                    self.failed(error);
                    return false;
                }
            }
        }

        let stream = self.stream.as_mut().unwrap();
        let write_started = diagnostics.as_ref().map(|_| Instant::now());
        let result = stream.write(frames as u32, |out| {
            let mut cursor = Cursor::new(data);
            for sample in out {
                *sample = cursor.read_i16::<LittleEndian>().unwrap();
            }
        });
        if let (Some(d), Some(started)) = (diagnostics.as_deref_mut(), write_started) {
            d.counts.writes += 1;
            d.counts.write_time = d.counts.write_time.max(started.elapsed());
            if let Err(error) = result {
                if error == portaudio::Error::OutputUnderflowed {
                    d.underflow(Instant::now());
                } else {
                    d.counts.output_errors += 1;
                    d.last_output_error = Some(error.to_string());
                }
            }
        }
        if let Err(error) = result {
            // Underflow reports a timing gap, not a broken device.
            if error != portaudio::Error::OutputUnderflowed {
                self.failed(error);
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_reopen_waits_before_retrying() {
        let now = Instant::now();
        let mut reconnect = Reconnect::new(now);
        assert!(reconnect.ready(now));
        reconnect.failed(now);
        assert!(reconnect.refresh);
        assert!(!reconnect.ready(now + RETRY_INTERVAL - Duration::from_millis(1)));
        assert!(reconnect.ready(now + RETRY_INTERVAL));
    }

    #[test]
    fn new_endpoint_bypasses_failed_attempt_delay() {
        let now = Instant::now();
        let mut reconnect = Reconnect::new(now);
        reconnect.failed(now);
        reconnect.changed(now + Duration::from_millis(10));
        assert!(reconnect.ready(now + Duration::from_millis(10)));
        assert!(reconnect.refresh);
    }

    #[test]
    fn unchanged_default_does_not_interrupt_playback() {
        let mut device = DefaultDevice::default();
        assert!(device.observe(Some("speakers".into())));
        for _ in 0..10 {
            assert!(!device.observe(Some("speakers".into())));
        }
        assert!(device.observe(Some("headphones".into())));
        assert!(!device.observe(Some("headphones".into())));
        assert!(device.observe(Some("speakers".into())));
    }

    #[test]
    fn unplugging_and_restoring_same_endpoint_requests_reconnect() {
        let mut device = DefaultDevice::default();
        device.observe(Some("headphones".into()));
        assert!(device.observe(None));
        assert!(!device.observe(None));
        assert!(device.observe(Some("headphones".into())));
    }

    #[test]
    fn output_appearing_after_startup_without_devices_requests_reconnect() {
        let mut device = DefaultDevice::default();
        assert!(device.observe(None));
        assert!(!device.observe(None));
        assert!(device.observe(Some("speakers".into())));
    }
}
