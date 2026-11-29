# Hesper

A native Linux Apple Music client written in pure Rust, GTK4, and libadwaita (`GPL-3.0-or-later`).

## Features

- **Bit-Perfect Hi-Res Audio (PipeWire + FFmpeg)**: Native sample-rate output (`44.1`–`192+ kHz`) with `DrainingForRateSwitch` cross-rate transitions, same-rate gapless stream reuse, post-`Streaming` PipeWire Driver clock verification, and Strict Bit-Perfect enforcement.
- **240 Hz Native Word-Synced Lyrics (`am-lyrics`)**: Custom `GtkWidget` driven by `GdkFrameClock` and lock-free `AudioClockReader`, supporting Apple Music TTML syllable timing, duets (`ttm:agent`), background vocals (`ttm:role="x-bg"`), translations/transliterations, Material 3 dynamic palettes (`material-colors`), and an offscreen fluid background (`GskTextureScaleNode`).
- **DRM & Keyring Integration**:
  - `developer-token` extraction with `HESPER_DEV_TOKEN` / TOML overrides and `401/403` recovery.
  - `media-user-token` stored exclusively in the system Secret Service (`org.freedesktop.secrets`) via `oo7` (no plaintext fallback), supporting Netscape `cookies.txt` or manual token import.
  - Lossless/Hi-Res FairPlay CBCS decryption via parallel `Temari` and an external loopback-only `Wrapper v2` instance (`127.0.0.1` / `::1` / `localhost`, with redirects and proxies disabled).
- **Desktop Integration**: MPRIS2 media controls (`org.mpris.MediaPlayer2.hesper`), XDG artwork/lyrics disk cache, per-device/per-route lyrics offset calibration, and opt-in Wayland idle inhibition (`zwp_idle_inhibit_manager_v1`).

## Workspace Structure

| Crate | Responsibility |
| --- | --- |
| `hesper` (`src/`) | CLI smoke subcommands, GTK4/Tokio/PipeWire runtime wiring, MPRIS2, Wayland idle-inhibit |
| `crates/am-core` | Shared playback contracts, lock-free clock snapshot, XDG `0600` config, cache, queue, and theme types |
| `crates/am-audio` | `AudioDecoder` (`ffmpeg-next`), PipeWire dynamic rate-switching engine, and narrow FFI |
| `crates/am-api` | Apple Music API client, `oo7` keyring auth, loopback `Wrapper v2` client, `Temari` CBCS decryptor, and segment prefetch/seek |
| `crates/am-lyrics` | TTML parser (`roxmltree`), spring-physics layout, 64×64 fluid background, and `LyricsView` widget |
| `crates/am-ui` | Blueprint `.blp` templates, `GResource` CSS/icons, Material 3 palette extraction, and window/page views |

## Requirements

- **Rust toolchain**: `rustc >= 1.97` (edition `2024`)
- **UI**: `gtk4 >= 4.16`, `libadwaita >= 1.6`, `blueprint-compiler`, `glib-compile-resources`
- **Audio & Media**: `libpipewire-0.3 >= 0.3.50`, `ffmpeg` (`libavcodec`, `libavformat`, `libavutil`, `libswresample`)
- **Keyring (runtime)**: an active `org.freedesktop.secrets` provider (e.g., `gnome-keyring-daemon` or KWallet)

## Build, Test, and Run

```bash
# Build release binary
cargo build --release --locked

# Launch GTK4 desktop client
cargo run --locked

# Run offline quality gates
cargo fmt --check
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo test --locked --workspace --all-features

# Headless CLI smoke subcommands
cargo run --locked -- smoke --help
```

### PipeWire Multi-Rate Setup (Bit-Perfect)

By default, PipeWire often restricts `clock.allowed-rates` to `[ 48000 ]`, forcing resampling of `44.1` / `88.2` / `96` / `176.4` / `192 kHz` streams. To enable native rate switching, add `~/.config/pipewire/pipewire.conf.d/99-hesper-hires.conf`:

```ini
context.properties = {
    default.clock.allowed-rates = [ 44100 48000 88200 96000 176400 192000 ]
}
```

Then restart PipeWire and WirePlumber (`systemctl --user restart pipewire wireplumber`).

## Security & DRM Notice

- `Wrapper v2` is an external user-managed service and Hesper enforces loopback-only connections (`127.0.0.1`, `::1`, `localhost`) with HTTP redirects and proxies disabled. Never expose a `Wrapper v2` instance on a LAN or public interface.
- This repository contains **no** proprietary binaries, APKs, shared libraries, Widevine `.wvd` files, credentials, tokens, or copyrighted media assets.

## Documentation

- [Architecture Overview](ARCHITECTURE.md)
- [Testing & Verification Guide](TESTING.md)
- [License (GNU GPL v3)](LICENSE)
