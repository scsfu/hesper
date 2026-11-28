## Agent skills

### Issue tracker

Issues and specs are tracked as local markdown files under `.scratch/`. See `docs/agents/issue-tracker.md`.

### Triage labels

Canonical default triage roles (`needs-triage`, `needs-info`, `ready-for-agent`, `ready-for-human`, `wontfix`). See `docs/agents/triage-labels.md`.

### Domain docs

Single-context layout (`GLOSSARY.md` and `docs/adr/` at the repo root). See `docs/agents/domain.md`.

## Hesper Project Rules

### Tech Stack & Rendering
- **Pure Rust + GTK4**: Target `gtk4` (`v4_16`) + `libadwaita` (`v1_6`) with Blueprint `.blp` compiled via `am-ui/build.rs` (`blueprint-compiler` + `glib-build-tools`). Do **not** enable the `gtk4` `blueprint` proc-macro feature.
- **Forbidden UI Tech**: Never use Electron, WebView, or `GskGLShader` (deprecated since GTK 4.16).
- **Blur Boundaries (GTK 4.24 / Hyprland 0.57)**: Window-level `ext-background-effect-v1` may only declare region via `backdrop-filter`; never override or alter compositor blur intensity/config. Floating bars default to M3 Tonal surfaces; `GtkSnapshot::push_blur` is restricted to small-radius clipped lyrics depth with auto-downgrade on frame-budget overrun.
- **240Hz Lyrics (`4.167 ms` budget)**: `am-lyrics` manages its own scrolling (never wrap `LyricsView` in `GtkScrolledWindow`). Zero CSS lookup/parsing on the render hot path (sync `.hesper-dark`/`.hesper-light` at top-level and push `DynamicPalette` via `set_palette`). Drive animation strictly via `GdkFrameClock` + lock-free `AudioClockReader` (`generation`, `pw_base_ticks`, `i128` extrapolation, freeze when paused); never hardcode 60Hz timers.

### Audio & Anti-Silent-Degradation
- **Decoder**: Use in-process `ffmpeg-next 9.1.0` behind `AudioDecoder` trait via `input_from_stream_with_interrupt` with an `Arc<AtomicBool>` cancel token. Custom `Read + Seek` must strictly block and never return `WouldBlock` or `TimedOut`.
- **Stream Routing & Isolation**: ALAC/FLAC/AAC must never enter spatial renderers. M3 `orender` / `harletty-bridge` must stay isolated in a separate subprocess over IPC.
- **Bit-Perfect Truth**: Green badge requires real Driver `clock.rate == track_rate`, zero resampling, and 100% software volume. Never treat `pw_buffered_frames == 0` as a Bit-Perfect prerequisite.
- **Rate Switching & Strict Mode**: Verify real Driver hardware clock asynchronously after stream enters `Streaming`; cross-rate transitions must go through `DrainingForRateSwitch`. Strict failures or busy clocks immediately stop and return `ClockMismatch`; non-Strict mode visibly warns with a yellow badge. Never silently resample or output silence.

### Security & DRM
- **Wrapper v2 & Temari**: Connect to `Wrapper v2` strictly over loopback (`127.0.0.1` / `::1` / `localhost`). Because the server serializes its C++ worker, `Temari` parallel decryption must **not** add a client-side global serial lock.
- **Auth & Escape Hatches**: On `media-user-token` 401/403 (after one `developer-token` refresh), explicitly prompt the user to re-import credentials; always keep `HESPER_DEV_TOKEN` env and TOML override escape hatches. Persist an independent random `device_id` (`0600`) on first launch.
- **Secret & Binary Hygiene**: Never commit or log credentials, tokens, cookies, keys, APKs, `.so`, `.wvd`, or restricted binaries; preserve the stage-0 `.gitignore`.

### Engineering & Parallel Discipline
- **Quality Gates**: Every crate must pass `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, and `cargo test`.
- **No Fake Audio Paths**: Never substitute mocks for real decoding, decryption, or playback; synthesize offline audio test fixtures in code where possible.
- **Contract Governance**: Sync `PLAN.md` before modifying any frozen `am-core` contract.
- **M2a Parallelism**: Run parallel `am-lyrics` / `am-ui` workers strictly with `--locked` and isolated `CARGO_TARGET_DIR`. If a dependency is missing or lock conflicts arise, abort and report immediately—never hand-roll substitutes or silently mutate `Cargo.lock`.
- **Clean Checkpoints**: Make a clean, scoped `git commit` at every accepted milestone (including `M1b CP1`, `M1b CP2`, and `M2 skeleton lock`).
