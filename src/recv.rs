use std::collections::HashSet;
use std::{io, thread};
use std::net::UdpSocket;
use std::time::{Duration, Instant};
use crate::diagnostics::Diagnostics;
use crate::output::Playback;
use crate::vban;
use crate::vban::VBAN_MAX_PACKET_SIZE;

const MAX_CACHED_PACKETS: usize = 32;

pub struct ReceiveStream {
    stream_name: String,
    pending_frames: Vec<(vban::VBanPacket, Vec<u8>)>,
    seen_stream_names: HashSet<String>,
    sequential_last_received_seq: u32,
    last_played_seq: u32,
    socket: UdpSocket,
    diagnostics: Option<Diagnostics>,
}

impl ReceiveStream {
    pub fn new(
        stream_name: String,
        bind_ip: String,
        diagnostics: bool,
    ) -> Result<ReceiveStream, io::Error> {
        let new = ReceiveStream {
            stream_name,
            pending_frames: Vec::with_capacity(MAX_CACHED_PACKETS),
            seen_stream_names: HashSet::<String>::new(),
            sequential_last_received_seq: 0,
            last_played_seq: 0,
            socket:  UdpSocket::bind(bind_ip)?,
            diagnostics: diagnostics.then(|| Diagnostics::new(Instant::now())),
        };

        new.socket.set_nonblocking(true)?;
        Ok(new)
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
            d.counts.pending_peak = d.counts.pending_peak.max(self.pending_frames.len() + 1);
        }

        self.sequential_last_received_seq = this_seq.max(self.sequential_last_received_seq);
        self.pending_frames.push((header, bytes_data.to_vec()));
    }

    pub fn do_receive(&mut self) {
        if self.diagnostics.is_some() {
            eprintln!("diagnostics enabled: 5-second summaries on stderr; counters are per window, times are milliseconds unless labeled otherwise");
        }
        let mut playback = Playback::new();
        loop {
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
                    d.report(now, self.pending_frames.len(), pending_audio_ms);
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

            /* make the packet sequentially consistent... */
            let mut next_frame_found = false;
            let mut audio_data: Option<&Vec<u8>> = None;
            let mut header: Option<&vban::VBanPacket> = None;
            for (head, data) in self.pending_frames.iter() {
                let delta = head.get_seq_num() as i32 - self.last_played_seq as i32;
                if delta == 1 || self.last_played_seq == 0 {
                    header = Some(head);
                    audio_data = Some(data);
                    next_frame_found = true;
                    break;
                }
            }

            if !next_frame_found {
                if !self.pending_frames.is_empty() {
                    if let Some(d) = &mut self.diagnostics {
                        d.waiting(Instant::now());
                    }
                }
                /* dropped packet heruistic */
                let mut delta_min = i32::MAX;
                if self.pending_frames.len() >= MAX_CACHED_PACKETS {
                    /* use packet closest to last played */

                    for (head, data) in self.pending_frames.iter() {
                        let delta = head.get_seq_num() as i32 - self.last_played_seq as i32;
                        if delta > 0 && /* packet comes afterwards and */
                            delta < delta_min /* is the closest to the last played */ {
                            header = Some(head);
                            audio_data = Some(data);
                            delta_min = delta
                        }
                    }
                } else {
                    /* we can still wait for a little longer */
                    continue;
                }
            }

            if header.is_none() || audio_data.is_none() {
                /* should never happen */
                continue;
            }

            let uheader = header.unwrap();
            if let Some(d) = &mut self.diagnostics {
                d.selected(uheader.get_seq_num(), Instant::now());
            }
            self.last_played_seq = uheader.get_seq_num();

            /* push the data */
            let sr = uheader.get_sr().unwrap() as u32;
            let frames = uheader.get_frame_count();
            let max_smp = frames as usize * uheader.get_channels() as usize;
            let max_bytes = max_smp * std::mem::size_of::<i16>();
            let aud = audio_data.unwrap();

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
                self.drop_old_packets();
                continue;
            }
            let write_started = self.diagnostics.as_ref().map(|_| Instant::now());
            let reopened = playback.write(
                &aud[..max_bytes],
                sr,
                uheader.get_channels(),
                frames,
                self.diagnostics.as_mut(),
            );
            if let (Some(d), Some(started)) = (&mut self.diagnostics, write_started) {
                d.counts.playback_call_time = d.counts.playback_call_time.max(started.elapsed());
            }
            if reopened {
                self.discard_buffered_audio();
                continue;
            }

            /* discard all that came before */
            self.drop_old_packets();
        };
    }

    fn drop_old_packets(&mut self) {
        let new_pending_frames: Vec<(vban::VBanPacket, Vec<u8>)> = self.pending_frames
            .iter()
            .filter(|p| p.0.get_seq_num() > self.last_played_seq)
            .cloned()
            .collect();

        self.pending_frames = new_pending_frames;
    }

    fn discard_buffered_audio(&mut self) {
        if let Some(d) = &mut self.diagnostics {
            d.reset(self.pending_frames.len(), Instant::now());
        }
        self.pending_frames.clear();
        self.last_played_seq = 0;
        self.sequential_last_received_seq = 0;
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
