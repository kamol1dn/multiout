# MultiOut

Play audio on several outputs at once (for example two pairs of Bluetooth
earbuds), with a volume, mute and delay control for each output.

<img src="assets/multiout.svg" width="96" alt="MultiOut logo">

[![CI](https://github.com/kamol1dn/multiout/actions/workflows/ci.yml/badge.svg)](https://github.com/kamol1dn/multiout/actions/workflows/ci.yml)

## Install (Linux)

Download the latest `multiout-…-linux-x86_64.tar.gz` from the
[releases page](https://github.com/kamol1dn/multiout/releases), extract
it, and run the installer inside:

```bash
./install.sh
```

It installs for your user only: the program in `~/.local/bin`, plus an
app-menu entry and icon. Afterwards MultiOut shows up in your application
launcher. `./install.sh --uninstall` removes it again.

From a source checkout the same `./install.sh` builds the program first
(needs Rust). To run without installing: `cargo run --release`.

`multiout --list` prints the outputs it can see and changes nothing.

Linux needs PipeWire with `pactl` and `pw-loopback` (packages
`pipewire-pulse` and `pipewire` on Arch/CachyOS).

## How it works

Turning it on creates one virtual output, "MultiOut". Whatever plays into
it is copied to every output you tick. Each copy can be held back by a
delay so a fast device lines up with a slow one. Closing the window removes
the virtual output and gives the system default back.

Settings are saved in `~/.config/multiout/config.json`.

## Known issues

- The delay slider is not accurate on Bluetooth outputs yet: a 300 ms
  setting measured as about 68 ms. Small values may have no effect.
- Only Linux (PipeWire) works. Windows and macOS build but report
  "not supported yet".

## Layout

| Layer | File | OS-specific? |
|---|---|---|
| Window | `src/ui.rs` | no |
| Controller: keeps the system matching the settings | `src/controller.rs` | no |
| Saved settings | `src/config.rs` | no |
| Backend interface (`AudioBackend`) | `src/backend/mod.rs` | no |
| Linux backend (PipeWire) | `src/backend/linux.rs` | yes |
| Placeholder for Windows/macOS | `src/backend/stub.rs` | yes |

## Adding a platform

1. Implement `AudioBackend` in a new file under `src/backend/`.
2. Select it in `default_backend()` in `src/backend/mod.rs`.

Nothing else changes. `src/backend/stub.rs` sketches the intended approach
for Windows (WASAPI loopback) and macOS (CoreAudio multi-output device).

## Releasing

Set the new version in `Cargo.toml`, commit, then push a matching tag:

```bash
git tag v0.1.0 && git push origin v0.1.0
```

The Release workflow tests, builds and packages the Linux binary and
publishes it as a GitHub release. Running that workflow by hand from the
Actions tab does a dry run: it builds the package but publishes nothing.

## License

MIT — see `LICENSE`.
