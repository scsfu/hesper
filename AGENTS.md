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

### Verified Crate & FFI Pitfalls (M1a)
- **`ffmpeg-next 9.1.0` `StreamIo` & Cancel Race**: `StreamIo::from_read_seek` returns a `Result` (must propagate with `?`). When `cancel_token` fires during `avformat_find_stream_info`, `input_from_stream_with_interrupt` can still return `Ok(input)` with partial codec params—always re-check `cancel.load(Ordering::Acquire)` immediately after open and map subsequent codec/packet errors through the cancel token. Match `Error::Other { errno }` against `ffmpeg_next::util::error::EAGAIN` rather than adding `libc`.
- **`pipewire 0.10.1` Dynamic Stream Ownership**: Use `MainLoopRc` + `ContextRc` + `CoreRc` + `StreamRc` (not lifetime-bound `StreamBox<'c>`) whenever streams are opened, drained, or recreated dynamically inside `'static` `pw::channel::Receiver::attach` callbacks.
- **PipeWire Registry Retention**: Store both bound `Metadata`/`Node` proxies and their `Listener` handles in `RegistryState` (dropping either silently unregisters callbacks), and pass separate `Rc::clone` handles into `Node::add_listener_local()`'s `.info()` and `.param()` closures.
- **PipeWire `v0_3_50` Safe vs `unsafe` Boundary**: Use `pipewire 0.10.1`'s safe `Stream::time()` (`pw_stream_get_time_n`), `Stream::flush(drain)`, and `Stream::set_control(libspa_sys::SPA_PROP_channelVolumes, ...)`. Confine narrow `unsafe` FFI to `am-audio/src/ffi_pw.rs` (currently `pw_stream_get_nsec`, plus M3 `spa_audio_info_iec958`), and import `libspa_sys` (not `spa_sys`).
- **RT Gapless Re-anchoring**: Bridge stream-level track transitions (`GaplessAnchor`) and clock snapshots (`AtomicClockStore`) across `StreamListener` callbacks via lock-free atomics/SeqLock—never store mutexes in RT `process` closures.

### Verified Crate & Protocol Pitfalls (M1b)
- **`oo7 0.7.3` Keyring Locking & Zero-Plaintext Boundary**: `Keyring::new().await` auto-selects host D-Bus Secret Service vs sandboxed file backend, and `Item::secret().await` returns `Secret::Text` or `Secret::Blob`. Map `oo7::Error::DBus(ServiceError::IsLocked | Dismissed)` and `oo7::Error::File(Locked)` to an explicit unlock prompt—never fall back to plaintext files.
- **`temari 0.3.1` Batch Parallel API & Sanity Check**: Parse Wrapper v2 JSON via `temari::template::template_from_json` (`ctx >= 0x8000`, `state >= 0x2000` decoded bytes) and submit fragment sample slices directly to `temari::rounds::decrypt_par(&template, &slices)` (which runs on Temari's worker pool and passes `< 16B` tails through untouched). Reject `>= 16B` encrypted samples whose decrypted output equals ciphertext (`CiphertextUnchanged`) and trigger `POST /session/restore` + in-place fragment re-decryption.
- **`aes 0.9.4` + `cbc 0.2.1` (`cipher 0.5`) No-Pad Blocks**: `BlockModeDecrypt::decrypt_block` takes `&mut Array<u8, U16>` (from `&mut [u8; 16]`, not `&mut [u8]`). Iterate aligned prefixes with `data[..len & !15].as_chunks_mut::<16>().0` (also satisfies Rust 1.100 Clippy `chunks_exact_to_as_chunks`) and leave `< 16B` tails untouched.
- **CMAF `tenc`, Multi-`trun`, CBCS Subsamples & Key Switching**: ISO/IEC 23001-7 `tenc` payload offsets (after 8B header) are `ver` `[0]`, `crypt<<4|skip` `[5]` (`ver >= 1`), `is_protected` `[6]`, `per_sample_iv_size` `[7]`, 16B `KID` `[8..24]`, and when `iv_size == 0`, `constant_iv_size` `[24]` + IV `[25..]`. Accumulate **all** `trun` boxes in a `moof` (honoring per-`trun` `data_offset`), concatenate non-pattern CBCS encrypted subsamples per sample before decrypting and scatter-write back, rewrite `senc`/`saiz`/`saio` 4cc tags in-place to `free` to preserve `trun.data_offset`, and restrict the segment-0 fixed key (`32b8ade1769e26b1ffb8986352793fc6`) strictly to `tfhd.sample_description_index == 1` (`index >= 2` must require `Temari` and fail with `MissingKey` if absent).
- **Async Scheduler `Drop` Safety**: Guard `WrapperPriorityScheduler` queue state with `parking_lot::Mutex` (never held across `.await`, avoiding `tokio::sync::Mutex::try_lock` drops that leak `in_flight`), and wrap `pending_p0` increments in an RAII drop guard so cancelled tasks never deadlock the IPC gate.

### Verified GTK4/UI & Interactive Playback Pitfalls (M2a)
- **`GtkCssProvider` Priority & GTK4 CSS Syntax**: Register base `style.css` at `STYLE_PROVIDER_PRIORITY_USER + 1` and dynamic `DynamicCssManager` at `STYLE_PROVIDER_PRIORITY_USER + 2` so scoped `.hesper-*` rules override host `~/.config/gtk-4.0/gtk.css` (`STYLE_PROVIDER_PRIORITY_USER` = 800). Always use physical `margin-left`/`margin-right` in GTK4 CSS (logical `margin-start`/`margin-end` trigger theme parser warnings), and style `GtkSearchEntry` via `entry` (not `searchentry`).
- **`GtkSearchEntry` Caret Clipping & Default Opaque Window**: Never put `border-radius` on `entry > text` (keep explicit `border-radius: 0px; padding: 0px 2px;` so GTK4 does not clip the caret at `x=0`; apply pill radius only to the outer `entry`). Start the window opaque (`.hesper-opaque`, `backdrop-filter: none`) by default, keeping Wayland/Hyprland compositor translucency opt-in (off by default in Settings).
- **Docked Responsive Tiling & Symbolic Icons**: Dock the bottom player bar via outer `AdwToolbarView [bottom]` (never floating overlays that cover sidebar/content), and pair `AdwBreakpoint` (`split_view.collapsed = true`, `show-content: true`) with `AdwClamp` + a narrow compact toggle so horizontal `measure().0 <= 500px` fits Hyprland 1/2-screen tiles without clipping. Verify symbolic icon names exist in `Adwaita` (e.g., `folder-music-symbolic`, not `library-music-symbolic`), and apply optical right shift (`margin-left: 2px`) to the play triangle only while paused/stopped.
- **`GtkSnapshot` Clipped Lyrics Blur & Mask Order**: Always wrap `snapshot.push_blur(radius)` inside a padded `snapshot.push_clip(&bounds)` (popping both in reverse order) to bound blur offscreen work within the 240Hz budget. For `snapshot.push_mask(gsk::MaskMode::Alpha)` word sweep highlights, push the gradient source first, `pop()`, then draw the white glyph mask, then `pop()`.
- **`am-audio` `DiscardAndClose` Seek & `Paused` Clock Re-anchoring**: Interactive seeks must discard queued audio via `PwCmd::DiscardAndClose` (`stream.flush(false)`, never drain) and reopen with an incremented `generation` and reset `logical_base_pts_ns` (`SeekRestartRequired` for non-in-place HLS). On `StreamState::Paused`, latch the extrapolated `paused_pts_ns` and disable extrapolation; on resume to `Streaming`, increment `generation` and re-anchor `logical_base_pts_ns = paused_pts_ns` with fresh `pw_base_ticks`.

