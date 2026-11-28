# MultiOut

Play audio on several outputs at once (for example two pairs of Bluetooth
earbuds), with a volume, mute and delay control for each output.

<img src="assets/multiout.svg" width="96" alt="MultiOut logo">

## Install (Linux)

```bash
./install.sh
```

This builds a release binary and installs it for your user only: the
program in `~/.local/bin`, plus an app-menu entry and icon. Afterwards
MultiOut shows up in your application launcher. `./install.sh --uninstall`
removes it again.

To run without installing: `cargo run --release`.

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

## License

MIT — see `LICENSE`.
