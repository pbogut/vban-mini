use std::collections::HashSet;
use std::{io, thread};
use std::io::Write;
use std::net::UdpSocket;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use crate::diagnostics::Diagnostics;
use crate::output::Playback;
use crate::receive_order::{concealment_frames, PacketOrder};
use crate::vban;
use crate::vban::VBAN_MAX_PACKET_SIZE;

pub struct ReceiveStream {
    stream_name: String,
    pending_frames: Vec<(vban::VBanPacket, Vec<u8>)>,
    seen_stream_names: HashSet<String>,
    order: PacketOrder,
    previous_audio: Option<(u32, u8, u16)>,
    socket: UdpSocket,
    diagnostics: Option<Diagnostics>,
}

impl ReceiveStream {
    pub fn new(
        stream_name: String,
        bind_ip: String,
        diagnostics: Option<Option<PathBuf>>,
    ) -> Result<ReceiveStream, io::Error> {
        let socket = UdpSocket::bind(bind_ip)?;
        socket.set_nonblocking(true)?;
        Ok(ReceiveStream {
            stream_name,
            pending_frames: Vec::new(),
            seen_stream_names: HashSet::<String>::new(),
            order: PacketOrder::default(),
            previous_audio: None,
            socket,
            diagnostics: diagnostics.map(|path| Diagnostics::start(path.as_deref())).transpose()?,
        })
    }

    fn get_network_data(&mut self) {
        let mut buffer = [0u8; VBAN_MAX_PACKET_SIZE];
        let (byte_cnt, _) = match self.socket.recv_from(&mut buffer) {
            Ok((b, f)) => (b, f),
            Err(ref error) => {
                if error.kind() != io::ErrorKind::WouldBlock {
                    if let Some(d) = &mut self.diagnostics {
                        d.counts.socket_errors += 1;
                        d.last_socket_error = Some(error.to_string());
                    }
                }
                /* rest for a bit before pushing new data */
                let sleep_started = self.diagnostics.as_ref().map(|_| Instant::now());
                thread::sleep(Duration::from_millis(1));
                if let (Some(d), Some(started)) = (&mut self.diagnostics, sleep_started) {
                    d.counts.idle_sleep_time = d.counts.idle_sleep_time.max(started.elapsed());
                }

                return
            }
        };

        /* packet is not vban -- too small */
        if byte_cnt < vban::HEADER_SIZE {
            return
        }

        let (bytes_header, bytes_data) = (&buffer[..byte_cnt]).split_at(vban::HEADER_SIZE);
        let header = vban::VBanPacket::from_bytes(&bytes_header.try_into().unwrap());

        // skip this not vban package
        if !header.is_vban() || !header.is_pcm() || !header.is_audio() {
            return
        }

        // skip if it's not a stream we expect
        let packet_stream_name = header.get_stream_name();
        if self.stream_name != packet_stream_name {
            if !self.seen_stream_names.contains(&packet_stream_name) {
                eprintln!("received data from stream with different name from ours: '{packet_stream_name}' != '{0}'", self.stream_name);
                self.seen_stream_names.insert(packet_stream_name);
            }
            return
        }

        /* is it the right format? */
        assert_eq!(header.get_bit_format(), vban::VBanBitFormat::I16, "non 16 bit signed audio NOT SUPPORTED");

        /* do the frame ordering bookkeeping */
        let this_seq = header.get_seq_num();

        if let Some(d) = &mut self.diagnostics {
            // Avoid asking get_sr() to index an invalid sample-rate entry.
            let rate = if bytes_header[4] & 0x1f < 21 {
                header.get_sr().ok().map(|rate| rate as u32)
            } else {
                None
            };
            d.received(
                this_seq,
                header.get_frame_count(),
                rate,
                header.get_channels(),
                Instant::now(),
            );
        }

        // Late or duplicate packets must not accumulate while waiting for a hole.
        if !self.order.is_future(this_seq)
            || self.pending_frames.iter()
                .any(|(header, _)| header.get_seq_num() == this_seq)
        {
            return;
        }
        self.pending_frames.push((header, bytes_data.to_vec()));
        if let Some(d) = &mut self.diagnostics {
            d.counts.pending_peak = d.counts.pending_peak.max(self.pending_frames.len());
        }
    }

    pub fn do_receive(&mut self, stop: &AtomicBool) {
        let mut playback = Playback::new();
        'receive: while !stop.load(Ordering::Relaxed) {
            if let Some(d) = &mut self.diagnostics {
                let now = Instant::now();
                if d.tick(now) {
                    let pending_audio_ms = self.pending_frames.iter()
                        .map(|(header, _)| {
                            let bytes = header.to_bytes();
                            if bytes[4] & 0x1f < 21 {
                                header.get_frame_count() as f64 * 1000.0
                                    / header.get_sr().unwrap() as f64
                            } else {
                                0.0
                            }
                        })
                        .sum();
                    if let Err(error) = d.report(now, self.pending_frames.len(), pending_audio_ms) {
                        let _ = writeln!(io::stderr(), "could not write diagnostics: {error}; disabling diagnostics");
                        self.diagnostics = None;
                    }
                }
            }
            let poll_started = self.diagnostics.as_ref().map(|_| Instant::now());
            let changed = playback.poll();
            if let (Some(d), Some(started)) = (&mut self.diagnostics, poll_started) {
                d.counts.poll_time = d.counts.poll_time.max(started.elapsed());
                d.counts.device_changes += u64::from(changed);
            }
            if changed {
                self.discard_buffered_audio();
            }
            self.get_network_data();

            let now = Instant::now();
            let next = self.order.next(
                self.pending_frames.iter().map(|(header, _)| header.get_seq_num()),
                now,
            );
            let Some(index) = next else {
                if self.order.waiting() {
                    if let Some(d) = &mut self.diagnostics {
                        d.waiting(now);
                    }
                }
                continue;
            };

            let (uheader, aud) = self.pending_frames.remove(index);
            if let Some(d) = &mut self.diagnostics {
                d.selected(uheader.get_seq_num(), now);
            }
            let missing = self.order.selected(uheader.get_seq_num());
            self.drop_old_packets();

            /* push the data */
            let sr = uheader.get_sr().unwrap() as u32;
            let frames = uheader.get_frame_count();
            let channels = uheader.get_channels();
            let max_smp = frames as usize * channels as usize;
            let max_bytes = max_smp * std::mem::size_of::<i16>();

            let recv_len = aud.len();
            if max_bytes < recv_len {
                if let Some(d) = &mut self.diagnostics {
                    d.counts.oversized += 1;
                }
                eprintln!("received bytes ({recv_len}) greater than number of samples specified by header ({max_bytes})")
            }

            if recv_len < max_bytes {
                if let Some(d) = &mut self.diagnostics {
                    d.counts.truncated += 1;
                }
                eprintln!("received truncated audio packet; skipping");
                self.previous_audio = None;
                continue;
            }

            if let Some((previous_rate, previous_channels, previous_frames)) = self.previous_audio {
                if (previous_rate, previous_channels) == (sr, channels) {
                    let mut remaining = concealment_frames(missing, previous_frames, sr);
                    // Keep writes within the normal VBAN packet size. Never
                    // allocate or replay silence proportional to a large gap.
                    if remaining > 0 {
                        let silence = vec![0u8; previous_frames as usize * channels as usize * 2];
                        while remaining > 0 {
                            let fill_frames = remaining.min(previous_frames as u32) as u16;
                            let fill_bytes = fill_frames as usize * channels as usize * 2;
                            if let Some(d) = &mut self.diagnostics {
                                d.counts.concealment_ms += fill_frames as f64 * 1000.0 / sr as f64;
                            }
                            if self.write_audio(
                                &mut playback, &silence[..fill_bytes], sr, channels, fill_frames,
                            ) {
                                self.discard_buffered_audio();
                                continue 'receive;
                            }
                            remaining -= fill_frames as u32;
                        }
                    }
                }
            }
            self.previous_audio = Some((sr, channels, frames));
            if self.write_audio(&mut playback, &aud[..max_bytes], sr, channels, frames) {
                self.discard_buffered_audio();
                continue;
            }
        };
    }

    fn write_audio(
        &mut self,
        playback: &mut Playback,
        data: &[u8],
        rate: u32,
        channels: u8,
        frames: u16,
    ) -> bool {
        let started = self.diagnostics.as_ref().map(|_| Instant::now());
        let reopened = playback.write(data, rate, channels, frames, self.diagnostics.as_mut());
        if let (Some(d), Some(started)) = (&mut self.diagnostics, started) {
            d.counts.playback_call_time = d.counts.playback_call_time.max(started.elapsed());
        }
        reopened
    }

    fn drop_old_packets(&mut self) {
        self.pending_frames
            .retain(|(header, _)| self.order.is_future(header.get_seq_num()));
    }

    fn discard_buffered_audio(&mut self) {
        if let Some(d) = &mut self.diagnostics {
            d.reset(self.pending_frames.len(), Instant::now());
        }
        self.pending_frames.clear();
        self.order = PacketOrder::default();
        self.previous_audio = None;
        // Bound the drain so a continuously sending peer cannot starve output
        // checks. These packets may have queued while PortAudio reopened.
        let mut buffer = [0u8; VBAN_MAX_PACKET_SIZE];
        for _ in 0..256 {
            if self.socket.recv_from(&mut buffer).is_err() {
                break;
            }
            if let Some(d) = &mut self.diagnostics {
                d.counts.drained_datagrams += 1;
            }
        }
    }
}
