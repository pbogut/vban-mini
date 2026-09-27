.DEFAULT_GOAL := linux

CARGO ?= cargo

.PHONY: linux windows

linux:
	@pkg-config --atleast-version=19 portaudio-2.0 || { echo "Install pkg-config and the PortAudio development package (portaudio19-dev on Debian/Ubuntu)." >&2; exit 1; }
	$(CARGO) build --locked --release --target x86_64-unknown-linux-gnu

# Override PortAudio's host-based build script with the bundled Windows library.
# It was built with the static MSVC runtime, so Rust must use that runtime too.
windows:
	@$(CARGO) xwin --version >/dev/null 2>&1 || { echo "Install cargo-xwin: cargo install --locked cargo-xwin" >&2; exit 1; }
	@test -f portaudio.lib || { echo "Missing bundled Windows library: portaudio.lib" >&2; exit 1; }
	$(CARGO) xwin build --locked --release --target x86_64-pc-windows-msvc \
		--config 'target.x86_64-pc-windows-msvc.portaudio.rustc-link-search=["$(CURDIR)"]' \
		--config 'target.x86_64-pc-windows-msvc.portaudio.rustc-link-lib=["static=portaudio", "winmm", "ole32", "uuid", "setupapi", "dsound"]' \
		--config 'target.x86_64-pc-windows-msvc.rustflags=["-C", "target-feature=+crt-static"]'
