vban-mini
=====
vban-mini is a command-line utility for transmitting and receiving audio using the vban protocol utilized by tools like [VoiceMeeter](https://vb-audio.com/Voicemeeter/index.htm). 
If you are comfortable with command line interfaces and generally know how to use VoiceMeeter this tool should be fairly intuitive to use. Use the ```--help``` option for reference.

`--transmit-ip` Allows you to set the IP to transmit to. If unset, the tool will receive a signal instead.

`--bind-ip` Allows you to set the IP you bind the socket to. If you're not sure what it does, don't touch it. If you want to change the port but don't know what IP to use, use `0.0.0.0:<your-port>`.

`--stream-name` Allows you to filter the signal of the stream you want to actually use. By default it is `Stream1`.

The audio device used is the one set by default in your system.

On Windows, receive mode automatically follows changes to the normal default playback device (not the communications default). It checks every 500 ms and reopens playback on the new output, with a brief audio gap during the switch. If the output is temporarily unavailable, it retries automatically and discards old audio so playback can resume near the live stream. The new output must support the incoming stream's sample rate and channel count.

## Windows tray mode

To run without a console or VBScript, create a Windows shortcut with a **Target** like:

```text
"C:\Tools\vban-mini.exe" --tray --stream-name Stream1
```

Use the path to your executable. Hover over the notification-area icon to see the mode and stream name, even when no audio is arriving. If Windows hides the icon, look under the taskbar’s **Show hidden icons** arrow. Right-click the icon and choose **Exit vban-mini** to stop that instance.

Without `--tray`, the app uses the console and shows no icon. Interactive shells can return to the prompt immediately for Windows GUI executables; to wait in Command Prompt, use `start "" /b /wait vban-mini.exe` followed by your usual options.

## Packet-loss recovery

Receive mode plays in-order packets immediately. When a later packet exposes a
missing sequence number, it allows 5 ms for reordering, then continues with the
nearest available packet instead of waiting for 32 packets to accumulate. The
deadline is checked by the receive loop, so scheduling or a device check can make
the actual wait slightly longer. There is no added startup/prebuffering delay.

For matching audio formats, missing audio is estimated from the previous packet's
frame count and filled with silence, capped at 20 ms per gap. Larger losses resume
near the available audio rather than queuing a long stretch of silence. Packets
arriving after their sequence has been skipped, and duplicates, are discarded.

## Diagnosing audio dropouts

Add `--diagnostics` in receive mode to print a summary to stderr every five seconds.
This only adds measurements and logging; it does not change buffering, packet
selection, audio settings, or retry behavior. Without the flag, diagnostics are off.

To save the summaries, pass a file path after `--diagnostics`. The receiver creates
the file or appends to it if it already exists. This also works without a console
in Windows tray mode. For example, in PowerShell:

```powershell
.\vban-mini.exe --tray --stream-name Stream1 --diagnostics "$env:LOCALAPPDATA\vban-diagnostics.log"
```

Use your usual stream name and other receive options. Note the approximate time of
any audible cuts and keep running for at least another five seconds afterward so
the next summary includes them. Stop with Ctrl+C or the tray icon’s **Exit vban-mini**
and share the log.

Each `[diag]` block includes elapsed time, Unix time, and the actual reporting
window length. Counts and maximum durations cover that window, except where noted:

- `underflows`: PortAudio reported that output ran out of audio. The first/last
  occurrence times are seconds since diagnostics started.
- `concealment_ms`: estimated missing audio submitted as silence, including write
  attempts while output is unavailable. `writes` includes actual PortAudio write
  calls for both received audio and concealment.
- `forward_jumps` / `jumped_slots`: sequence gaps observed on receipt;
  `late_or_duplicate`: packets at or behind the highest observed sequence. These
  are **not proof of network loss**: packets can arrive out of order, and a sender
  restart can also change the sequence.
- `selected_skipped_slots`: sequence positions skipped by the receiver when it
  selects packets for playback. Selection does not guarantee audio was played:
  truncated packets and unavailable output are counted separately.
- `pending`, `pending_audio_ms`: current application queue size and nominal audio
  duration; `peak_packets`: largest queue
  size in the window. This does not measure the UDP socket or audio device buffers.
- `order_wait_ms`: total time spent waiting for the expected sequence while other
  packets are queued. An ongoing wait is split across reporting windows.
- `max_receive_gap_ms`, `receive_idle_ms`: longest gap between matching packet
  reads, and time since the latest read. These are **application read times**, not
  network arrival timestamps; a blocked playback thread also makes them grow.
- `max_loop_gap_ms`, `max_idle_sleep_ms`, `max_device_poll_ms`, `max_pa_write_ms`,
  `max_playback_call_ms`: longest receive-loop interval, actual duration of the
  existing 1 ms sleep, device poll, PortAudio write, and full playback call
  (including opening/reconnecting). Blocking writes normally take some time;
  a nonzero duration alone is not an error.
- `audio_ms`, `format`, `packet_frames_min_max`: nominal incoming audio duration,
  latest sample rate/channel count, and smallest/largest packet frame counts.
- Output errors, open attempts/successes, packets skipped while output is
  unavailable, device changes, queue resets, discarded queued packets, drained UDP
  datagrams, socket errors, and invalid payload lengths are counted separately.
  Intentional drains reset sequence tracking so they are not reported as loss.
- `reported_latency_ms` and `reported_rate` are PortAudio's values from the latest
  successful open, not measured end-to-end latency or clock drift. `last_error`
  fields retain the latest error across windows; `None` means none observed.

Reports run on the receive thread, so a stalled operation can delay a report.
Logging and clock reads add some overhead; there is no per-packet logging.

## Installing on Windows

With the x64 MSVC Rust toolchain and the Visual Studio C++ build tools installed,
run `cargo install --path .` from the repository root. Cargo links the bundled
`portaudio.lib` and installs `vban-mini.exe` in your Cargo bin directory.

## Building from Linux

Both Make targets produce x86-64 release binaries. Install Rust/Cargo and Make first.

For Linux, install `pkg-config` and the PortAudio development package (`portaudio19-dev` on Debian/Ubuntu), then run:

```sh
make linux
```

The binary is `target/x86_64-unknown-linux-gnu/release/vban-mini`. Running `make` also builds Linux.

For Windows cross-compilation, install Clang and LLD (including `clang-cl` and `lld-link`), then set up the Rust target and `cargo-xwin`:

```sh
rustup target add x86_64-pc-windows-msvc
cargo install --locked cargo-xwin
make windows
```

The binary is `target/x86_64-pc-windows-msvc/release/vban-mini.exe`. This uses the bundled `portaudio.lib` and a static MSVC runtime. On its first run, `cargo-xwin` downloads the Windows SDK and CRT libraries and requires accepting Microsoft's license terms; see the [cargo-xwin documentation](https://github.com/rust-cross/cargo-xwin).
