use std::collections::HashSet;
use std::{io, thread};
use std::net::UdpSocket;
use std::time::Duration;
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
}

impl ReceiveStream {
    pub fn new(stream_name: String, bind_ip: String) -> Result<ReceiveStream, io::Error> {
        let new = ReceiveStream {
            stream_name,
            pending_frames: Vec::with_capacity(MAX_CACHED_PACKETS),
            seen_stream_names: HashSet::<String>::new(),
            sequential_last_received_seq: 0,
            last_played_seq: 0,
            socket:  UdpSocket::bind(bind_ip)?,
        };

        new.socket.set_nonblocking(true)?;
        Ok(new)
    }

    fn get_network_data(&mut self) {
        let mut buffer = [0u8; VBAN_MAX_PACKET_SIZE];
        let (byte_cnt, _) = match self.socket.recv_from(&mut buffer) {
            Ok((b, f)) => (b, f),
            Err(ref _e) => {
                /* rest for a bit before pushing new data */
                thread::sleep(Duration::from_millis(1));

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

        self.sequential_last_received_seq = this_seq.max(self.sequential_last_received_seq);
        self.pending_frames.push((header, bytes_data.to_vec()));
    }

    pub fn do_receive(&mut self) {
        let mut playback = Playback::new();
        loop {
            if playback.poll() {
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
            self.last_played_seq = uheader.get_seq_num();

            /* push the data */
            let sr = uheader.get_sr().unwrap() as u32;
            let frames = uheader.get_frame_count();
            let max_smp = frames as usize * uheader.get_channels() as usize;
            let max_bytes = max_smp * std::mem::size_of::<i16>();
            let aud = audio_data.unwrap();

            let recv_len = aud.len();
            if max_bytes < recv_len {
                eprintln!("received bytes ({recv_len}) greater than number of samples specified by header ({max_bytes})")
            }

            if recv_len < max_bytes {
                eprintln!("received truncated audio packet; skipping");
                self.drop_old_packets();
                continue;
            }
            if playback.write(&aud[..max_bytes], sr, uheader.get_channels(), frames) {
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
        }
    }
}
