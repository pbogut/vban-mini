vban-mini
=====
vban-mini is a command-line utility for transmitting and receiving audio using the vban protocol utilized by tools like [VoiceMeeter](https://vb-audio.com/Voicemeeter/index.htm). 
If you are comfortable with command line interfaces and generally know how to use VoiceMeeter this tool should be fairly intuitive to use. Use the ```--help``` option for reference.

`--transmit-ip` Allows you to set the IP to transmit to. If unset, the tool will receive a signal instead.

`--bind-ip` Allows you to set the IP you bind the socket to. If you're not sure what it does, don't touch it. If you want to change the port but don't know what IP to use, use `0.0.0.0:<your-port>`.

`--stream-name` Allows you to filter the signal of the stream you want to actually use. By default it is `Stream1`.

The audio device used is the one set by default in your system.

On Windows, receive mode automatically follows changes to the normal default playback device (not the communications default). It checks every 500 ms and reopens playback on the new output, with a brief audio gap during the switch. If the output is temporarily unavailable, it retries automatically and discards old audio so playback can resume near the live stream. The new output must support the incoming stream's sample rate and channel count.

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
