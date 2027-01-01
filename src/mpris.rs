//! MPRIS2 (`org.mpris.MediaPlayer2` / `org.mpris.MediaPlayer2.Player`) D-Bus 服务。
//!
//! 对接 `PlaybackController`、`AudioClockReader` 与本地磁盘封面缓存，支持系统媒体键、`playerctl` 与 Waybar 同步。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use am_core::{
    AudioClockReader, PlaybackCommand, PlaybackControlState, PlaybackController, PlaybackEvent,
    PlaybackSnapshot, PlaybackState, RepeatMode, TrackMetadata,
};
use tracing::{debug, info, warn};
use zbus::fdo;
use zbus::interface;
use zbus::object_server::SignalEmitter;
use zbus::{ObjectPath, OwnedObjectPath, OwnedVariant, Str, Variant};

pub const MPRIS_BUS_NAME: &str = "org.mpris.MediaPlayer2.hesper";
pub const MPRIS_OBJECT_PATH: &str = "/org/mpris/MediaPlayer2";

#[derive(Debug, Clone, Default)]
pub struct MprisSharedData {
    pub snapshot: PlaybackSnapshot,
    pub track: Option<TrackMetadata>,
    pub artwork_uri: Option<String>,
    pending_artwork: Option<(String, Option<String>)>,
    pub controls: PlaybackControlState,
    pub can_go_next: bool,
    pub can_go_previous: bool,
    pub can_seek: bool,
    clock_generation: u64,
    continuing_playback: bool,
}

#[derive(Debug, Clone)]
pub enum MprisUiControl {
    RaiseWindow,
    QuitApp,
    ResumeOrStartQueue,
    SetRepeatMode(RepeatMode),
    SetShuffle(bool),
}

#[derive(Debug, Clone)]
pub enum MprisUpdate {
    #[cfg_attr(not(feature = "online"), allow(dead_code))]
    TrackArtwork {
        track_id: String,
        local_path: Option<PathBuf>,
        remote_url: Option<String>,
    },
    QueueCapabilities {
        can_go_next: bool,
        can_go_previous: bool,
        can_seek: bool,
    },
    PlaybackControls(PlaybackControlState),
}

struct MprisRoot {
    ui_ctrl_tx: async_channel::Sender<MprisUiControl>,
}

#[interface(name = "org.mpris.MediaPlayer2")]
impl MprisRoot {
    async fn raise(&self) -> fdo::Result<()> {
        let _ = self.ui_ctrl_tx.try_send(MprisUiControl::RaiseWindow);
        Ok(())
    }

    async fn quit(&self) -> fdo::Result<()> {
        let _ = self.ui_ctrl_tx.try_send(MprisUiControl::QuitApp);
        Ok(())
    }

    #[zbus(property)]
    async fn can_quit(&self) -> bool {
        true
    }

    #[zbus(property)]
    async fn can_raise(&self) -> bool {
        true
    }

    #[zbus(property)]
    async fn has_track_list(&self) -> bool {
        false
    }

    #[zbus(property)]
    async fn identity(&self) -> String {
        "Hesper".to_string()
    }

    #[zbus(property)]
    async fn desktop_entry(&self) -> String {
        "io.github.scsfu.Hesper".to_string()
    }

    #[zbus(property)]
    async fn supported_uri_schemes(&self) -> Vec<String> {
        Vec::new()
    }

    #[zbus(property)]
    async fn supported_mime_types(&self) -> Vec<String> {
        vec![
            "audio/mp4".to_string(),
            "audio/flac".to_string(),
            "audio/aac".to_string(),
        ]
    }
}

struct MprisPlayer {
    controller: PlaybackController,
    clock_reader: Arc<dyn AudioClockReader>,
    shared: Arc<RwLock<MprisSharedData>>,
    ui_ctrl_tx: async_channel::Sender<MprisUiControl>,
}

#[interface(name = "org.mpris.MediaPlayer2.Player")]
impl MprisPlayer {
    async fn next(&self) -> fdo::Result<()> {
        self.controller
            .try_send(PlaybackCommand::Next)
            .map_err(|e| fdo::Error::Failed(e.to_string()))
    }

    async fn previous(&self) -> fdo::Result<()> {
        self.controller
            .try_send(PlaybackCommand::Previous)
            .map_err(|e| fdo::Error::Failed(e.to_string()))
    }

    async fn pause(&self) -> fdo::Result<()> {
        self.controller
            .try_send(PlaybackCommand::Pause)
            .map_err(|e| fdo::Error::Failed(e.to_string()))
    }

    async fn play_pause(&self) -> fdo::Result<()> {
        if self.playback_status().await == "Playing" {
            self.pause().await
        } else {
            self.play().await
        }
    }

    async fn stop(&self) -> fdo::Result<()> {
        self.controller
            .try_send(PlaybackCommand::Stop)
            .map_err(|e| fdo::Error::Failed(e.to_string()))
    }

    async fn play(&self) -> fdo::Result<()> {
        match self.controller.snapshot().state {
            PlaybackState::Playing => Ok(()),
            PlaybackState::Idle | PlaybackState::Error(_) => self
                .ui_ctrl_tx
                .try_send(MprisUiControl::ResumeOrStartQueue)
                .map_err(|e| fdo::Error::Failed(e.to_string())),
            _ => self
                .controller
                .try_send(PlaybackCommand::Resume)
                .map_err(|e| fdo::Error::Failed(e.to_string())),
        }
    }

    async fn seek(&self, offset: i64) -> fdo::Result<()> {
        let guard = self.shared.read().unwrap_or_else(|e| e.into_inner());
        if !guard.seekable() {
            return Ok(());
        }
        let target = guard
            .position_us(self.clock_reader.as_ref())
            .saturating_add(offset)
            .max(0);
        let command = if guard.length_us().is_some_and(|length| target > length) {
            PlaybackCommand::Next
        } else {
            PlaybackCommand::SeekMs(target as u64 / 1_000)
        };
        self.controller
            .try_send(command)
            .map_err(|e| fdo::Error::Failed(e.to_string()))
    }

    async fn set_position(&self, track_id: ObjectPath<'_>, position: i64) -> fdo::Result<()> {
        let guard = self.shared.read().unwrap_or_else(|e| e.into_inner());
        if !guard.seekable()
            || position < 0
            || guard.length_us().is_some_and(|len| position > len)
            || !guard
                .track
                .as_ref()
                .is_some_and(|t| sanitize_mpris_track_path(&t.track_id) == track_id.as_str())
        {
            return Ok(());
        }
        self.controller
            .try_send(PlaybackCommand::SeekMs(position as u64 / 1_000))
            .map_err(|e| fdo::Error::Failed(e.to_string()))
    }

    async fn open_uri(&self, _uri: String) -> fdo::Result<()> {
        Ok(())
    }

    #[zbus(signal)]
    async fn seeked(emitter: &SignalEmitter<'_>, position: i64) -> zbus::Result<()>;

    #[zbus(property)]
    async fn playback_status(&self) -> String {
        let guard = self.shared.read().unwrap_or_else(|e| e.into_inner());
        guard.status().to_string()
    }

    #[zbus(property)]
    async fn loop_status(&self) -> String {
        self.shared
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .controls
            .repeat
            .mpris_loop_status()
            .to_string()
    }

    #[zbus(property)]
    async fn set_loop_status(&self, status: String) -> fdo::Result<()> {
        let current = self
            .shared
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .controls
            .repeat;
        if let Some(next) = RepeatMode::from_mpris_loop_status(status.trim())
            && next != current
        {
            self.ui_ctrl_tx
                .try_send(MprisUiControl::SetRepeatMode(next))
                .map_err(|e| fdo::Error::Failed(e.to_string()))?;
            // zbus calls the getter immediately when this setter returns.
            self.shared
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .controls
                .repeat = next;
        }
        Ok(())
    }

    #[zbus(property)]
    async fn rate(&self) -> f64 {
        1.0
    }

    #[zbus(property)]
    async fn shuffle(&self) -> bool {
        self.shared
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .controls
            .shuffle
    }

    #[zbus(property)]
    async fn set_shuffle(&self, shuffle: bool) -> fdo::Result<()> {
        let current = self
            .shared
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .controls
            .shuffle;
        if shuffle != current {
            self.ui_ctrl_tx
                .try_send(MprisUiControl::SetShuffle(shuffle))
                .map_err(|e| fdo::Error::Failed(e.to_string()))?;
            self.shared
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .controls
                .shuffle = shuffle;
        }
        Ok(())
    }

    #[zbus(property)]
    async fn metadata(&self) -> HashMap<String, OwnedVariant> {
        let guard = self.shared.read().unwrap_or_else(|e| e.into_inner());
        build_mpris_metadata(guard.track.as_ref(), guard.artwork_uri.as_deref())
    }

    #[zbus(property)]
    async fn volume(&self) -> f64 {
        f64::from(
            self.shared
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .snapshot
                .volume
                .clamp(0.0, 1.0),
        )
    }

    #[zbus(property)]
    async fn set_volume(&self, vol: f64) -> fdo::Result<()> {
        let snap = self.controller.snapshot();
        if snap.strict_bit_perfect || !vol.is_finite() {
            return Ok(());
        }
        let clamped = (vol as f32).clamp(0.0, 1.0);
        self.controller
            .try_send(PlaybackCommand::SetVolume(clamped))
            .map_err(|e| fdo::Error::Failed(e.to_string()))?;
        self.shared
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .snapshot
            .volume = clamped;
        Ok(())
    }

    #[zbus(property(emits_changed_signal = "false"))]
    async fn position(&self) -> i64 {
        let guard = self.shared.read().unwrap_or_else(|e| e.into_inner());
        guard.position_us(self.clock_reader.as_ref())
    }

    #[zbus(property)]
    async fn minimum_rate(&self) -> f64 {
        1.0
    }

    #[zbus(property)]
    async fn maximum_rate(&self) -> f64 {
        1.0
    }

    #[zbus(property)]
    async fn can_go_next(&self) -> bool {
        self.shared
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .can_go_next
    }

    #[zbus(property)]
    async fn can_go_previous(&self) -> bool {
        self.shared
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .can_go_previous
    }

    #[zbus(property)]
    async fn can_play(&self) -> bool {
        let guard = self.shared.read().unwrap_or_else(|e| e.into_inner());
        guard.playable()
    }

    #[zbus(property)]
    async fn can_pause(&self) -> bool {
        self.shared
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .pausable()
    }

    #[zbus(property)]
    async fn can_seek(&self) -> bool {
        let guard = self.shared.read().unwrap_or_else(|e| e.into_inner());
        guard.seekable()
    }

    #[zbus(property)]
    async fn can_control(&self) -> bool {
        true
    }
}

/// 在 Tokio 运行时后台运行 MPRIS2 D-Bus 服务，若会话总线不可用则显式记录警告并降级。
pub async fn run_mpris_service(
    controller: PlaybackController,
    clock_reader: Arc<dyn AudioClockReader>,
    ui_ctrl_tx: async_channel::Sender<MprisUiControl>,
    update_rx: async_channel::Receiver<MprisUpdate>,
) {
    let mut event_rx = controller.subscribe_events();
    let mut snapshots = controller.subscribe_snapshots();
    let initial = snapshots.borrow_and_update().clone();
    let shared = Arc::new(RwLock::new(MprisSharedData {
        track: initial.current_track.clone(),
        snapshot: initial,
        ..MprisSharedData::default()
    }));

    let root_iface = MprisRoot {
        ui_ctrl_tx: ui_ctrl_tx.clone(),
    };
    let player_iface = MprisPlayer {
        controller: controller.clone(),
        clock_reader: Arc::clone(&clock_reader),
        shared: Arc::clone(&shared),
        ui_ctrl_tx,
    };

    let conn = match zbus::connection::Builder::session()
        .name(MPRIS_BUS_NAME)
        .serve_at(MPRIS_OBJECT_PATH, root_iface)
        .serve_at(MPRIS_OBJECT_PATH, player_iface)
        .build()
        .await
    {
        Ok(c) => {
            info!(bus_name = MPRIS_BUS_NAME, "MPRIS2 D-Bus service online");
            c
        }
        Err(e) => {
            warn!(error = %e, "启动 MPRIS2 D-Bus 服务失败（将不提供媒体键同步）");
            return;
        }
    };

    let Ok(iface) = conn
        .object_server()
        .interface::<_, MprisPlayer>(MPRIS_OBJECT_PATH)
        .await
    else {
        return;
    };
    let emitter = iface.signal_emitter();
    let mut waiting_for_clock = false;
    loop {
        // Broadcast events are wakeups. Only watch owns track identity, so a
        // delayed TrackChanged or Seeked cannot restore an earlier session.
        let update = tokio::select! {
            upd = update_rx.recv() => match upd {
                Ok(update) => Some(update),
                Err(_) => break,
            },
            changed = snapshots.changed() => {
                if changed.is_err() { break; }
                None
            }
            ev = event_rx.recv() => match ev {
                Ok(PlaybackEvent::BadgeChanged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                _ => None,
            },
            // PipeWire re-anchors after the resume/track notification,
            // particularly when the previous gapless tail is still audible.
            _ = tokio::time::sleep(std::time::Duration::from_millis(40)), if waiting_for_clock => None,
        };
        let snapshot = snapshots.borrow_and_update().clone();
        let (changes, seeked) = {
            let mut data = shared.write().unwrap_or_else(|e| e.into_inner());
            let before = data.clone();
            data.update(snapshot, update);
            let clock = clock_reader.read_snapshot();
            let was_waiting = waiting_for_clock;
            waiting_for_clock = match data.snapshot.state {
                PlaybackState::Playing => !clock.is_playing,
                PlaybackState::Paused => clock.is_playing,
                _ => false,
            };
            // A paused stream can latch its final position without changing
            // generation. Correct the desktop once PipeWire acknowledges it.
            let latched = was_waiting
                && !waiting_for_clock
                && data.snapshot.state == before.snapshot.state
                && data.track.as_ref().is_some_and(|t| !t.is_live());
            let resync = latched || data.needs_resync(&before, clock.generation);
            data.clock_generation = clock.generation;
            let position = resync.then(|| data.position_us(clock_reader.as_ref()));
            (data.changed_properties(&before), position)
        };
        if !changes.is_empty()
            && let Err(err) = fdo::Properties::properties_changed(
                emitter,
                zbus::names::InterfaceName::from_static_str_unchecked(
                    "org.mpris.MediaPlayer2.Player",
                ),
                changes,
                std::borrow::Cow::Borrowed(&[]),
            )
            .await
        {
            warn!(error = %err, "MPRIS PropertiesChanged failed");
        }
        if let Some(position) = seeked
            && let Err(err) = MprisPlayer::seeked(emitter, position).await
        {
            warn!(error = %err, "MPRIS Seeked failed");
        }
    }
    debug!("MPRIS2 D-Bus service stopped");
}

fn micros(ms: u64) -> i64 {
    i64::try_from(ms.saturating_mul(1_000)).unwrap_or(i64::MAX)
}

impl MprisSharedData {
    fn status(&self) -> &'static str {
        match self.snapshot.state {
            PlaybackState::Playing => "Playing",
            PlaybackState::Idle | PlaybackState::Error(_) => "Stopped",
            PlaybackState::Paused => "Paused",
            _ if self.continuing_playback => "Playing",
            _ => "Paused",
        }
    }

    fn playable(&self) -> bool {
        self.track.is_some() || self.can_go_next || self.can_go_previous
    }

    fn pausable(&self) -> bool {
        self.track.is_some()
            && !matches!(
                self.snapshot.state,
                PlaybackState::Idle | PlaybackState::Error(_)
            )
    }

    fn seekable(&self) -> bool {
        self.can_seek && self.pausable() && self.track.as_ref().is_some_and(|t| !t.is_live())
    }

    fn length_us(&self) -> Option<i64> {
        self.track
            .as_ref()
            .filter(|t| !t.is_live() && t.duration_ms > 0)
            .map(|t| micros(t.duration_ms))
    }

    fn position_us(&self, clock: &dyn AudioClockReader) -> i64 {
        if self.track.as_ref().is_none_or(TrackMetadata::is_live) {
            return 0;
        }
        let position = match self.snapshot.state {
            PlaybackState::Seeking { target_ms } => target_ms,
            _ => crate::app::clock_position_ms(clock),
        };
        micros(position).min(self.length_us().unwrap_or(i64::MAX))
    }

    fn needs_resync(&self, before: &Self, generation: u64) -> bool {
        self.track.as_ref().is_some_and(|track| {
            !track.is_live()
                && (before
                    .track
                    .as_ref()
                    .is_none_or(|old| old.track_id != track.track_id)
                    || generation != before.clock_generation
                    || (before.snapshot.state != self.snapshot.state
                        && matches!(
                            self.snapshot.state,
                            PlaybackState::Playing
                                | PlaybackState::Paused
                                | PlaybackState::Idle
                                | PlaybackState::Seeking { .. }
                        )))
        })
    }

    fn update(&mut self, next: PlaybackSnapshot, update: Option<MprisUpdate>) {
        if let Some(track) = &next.current_track {
            if self
                .track
                .as_ref()
                .is_none_or(|prev| prev.track_id != track.track_id)
            {
                self.artwork_uri = None;
            }
            self.track = Some(track.clone());
            apply_pending_artwork(self, track);
        } else if next.state == PlaybackState::Idle {
            // EOF retains current_track. Clearing the queue removes it.
            self.track = None;
            self.artwork_uri = None;
        }
        // A seek, buffer refill or DAC renegotiation is transparent to the
        // desktop. Only carry a running transport across these transitions.
        self.continuing_playback = self.status() == "Playing"
            && matches!(
                next.state,
                PlaybackState::Seeking { .. }
                    | PlaybackState::PreBuffering { .. }
                    | PlaybackState::DrainingForRateSwitch { .. }
            );
        self.snapshot = next;
        match update {
            Some(MprisUpdate::TrackArtwork {
                track_id,
                local_path,
                remote_url,
            }) => {
                let uri = local_path
                    .as_deref()
                    .and_then(file_path_to_uri)
                    .or(remote_url);
                if self
                    .track
                    .as_ref()
                    .is_some_and(|track| track.track_id == track_id)
                {
                    self.artwork_uri = uri;
                } else {
                    self.pending_artwork = Some((track_id, uri));
                }
            }
            Some(MprisUpdate::QueueCapabilities {
                can_go_next,
                can_go_previous,
                can_seek,
            }) => {
                self.can_go_next = can_go_next;
                self.can_go_previous = can_go_previous;
                self.can_seek = can_seek;
            }
            Some(MprisUpdate::PlaybackControls(controls)) => self.controls = controls,
            None => {}
        }
    }

    fn changed_properties(&self, before: &Self) -> HashMap<&'static str, Variant<'static>> {
        let mut changes = HashMap::new();
        let status = self.status();
        // watch can coalesce Seeking -> Playing. Reannounce the complete
        // card on re-entry or a clock discontinuity, before emitting Seeked.
        let refresh = self.snapshot.state == PlaybackState::Playing
            && (before.snapshot.state != PlaybackState::Playing
                || self.clock_generation != before.clock_generation
                || self.track.as_ref().map(|t| &t.track_id)
                    != before.track.as_ref().map(|t| &t.track_id));
        if refresh || status != before.status() {
            changes.insert("PlaybackStatus", Variant::from(status));
        }
        if refresh || self.track != before.track || self.artwork_uri != before.artwork_uri {
            changes.insert(
                "Metadata",
                Variant::from(build_mpris_metadata(
                    self.track.as_ref(),
                    self.artwork_uri.as_deref(),
                )),
            );
        }
        if self.snapshot.volume != before.snapshot.volume {
            changes.insert(
                "Volume",
                Variant::from(f64::from(self.snapshot.volume.clamp(0.0, 1.0))),
            );
        }
        if self.controls.repeat != before.controls.repeat {
            changes.insert(
                "LoopStatus",
                Variant::from(self.controls.repeat.mpris_loop_status()),
            );
        }
        for (name, value, old) in [
            ("Shuffle", self.controls.shuffle, before.controls.shuffle),
            ("CanGoNext", self.can_go_next, before.can_go_next),
            (
                "CanGoPrevious",
                self.can_go_previous,
                before.can_go_previous,
            ),
            ("CanPlay", self.playable(), before.playable()),
            ("CanPause", self.pausable(), before.pausable()),
            ("CanSeek", self.seekable(), before.seekable()),
        ] {
            if value != old || (refresh && matches!(name, "CanPlay" | "CanPause" | "CanSeek")) {
                changes.insert(name, Variant::from(value));
            }
        }
        changes
    }
}

fn apply_pending_artwork(shared: &mut MprisSharedData, track: &TrackMetadata) {
    if shared
        .pending_artwork
        .as_ref()
        .is_some_and(|(track_id, _)| track_id == &track.track_id)
        && let Some((_, artwork_uri)) = shared.pending_artwork.take()
    {
        shared.artwork_uri = artwork_uri;
    }
}

/// 生成合法的 D-Bus ObjectPath 作为 `mpris:trackid`。
pub fn sanitize_mpris_track_path(track_id: &str) -> String {
    let mut suffix: String = track_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if suffix.is_empty() {
        suffix = "none".to_string();
    }
    format!("/io/github/scsfu/Hesper/track/{suffix}")
}

fn file_path_to_uri(path: &Path) -> Option<String> {
    let s = path.to_str()?;
    if !s.starts_with('/') {
        return None;
    }
    let mut out = String::from("file://");
    for b in s.as_bytes() {
        match *b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                out.push(*b as char);
            }
            other => {
                out.push('%');
                out.push_str(&format!("{other:02X}"));
            }
        }
    }
    Some(out)
}

/// 构造 MPRIS2 `Metadata` 字典。
pub fn build_mpris_metadata(
    track: Option<&TrackMetadata>,
    artwork_uri: Option<&str>,
) -> HashMap<String, OwnedVariant> {
    let mut map: HashMap<String, OwnedVariant> = HashMap::new();
    let Some(t) = track else {
        return map;
    };

    let path_str = sanitize_mpris_track_path(&t.track_id);
    if let Ok(obj_path) = OwnedObjectPath::try_from(path_str)
        && let Ok(v) = OwnedVariant::try_from(Variant::from(obj_path.into_inner()))
    {
        map.insert("mpris:trackid".to_string(), v);
    }

    let length_us = micros(t.duration_ms);
    if !t.is_live()
        && length_us > 0
        && let Ok(v) = OwnedVariant::try_from(Variant::I64(length_us))
    {
        map.insert("mpris:length".to_string(), v);
    }

    map.insert(
        "xesam:title".to_string(),
        OwnedVariant::from(Str::from(t.title.clone())),
    );
    map.insert(
        "xesam:album".to_string(),
        OwnedVariant::from(Str::from(t.album.clone())),
    );

    let artists = vec![t.artist.clone()];
    if let Ok(v) = OwnedVariant::try_from(Variant::from(artists)) {
        map.insert("xesam:artist".to_string(), v);
    }

    if let Some(uri) = artwork_uri.filter(|u| !u.trim().is_empty()) {
        map.insert(
            "mpris:artUrl".to_string(),
            OwnedVariant::from(Str::from(uri.to_string())),
        );
    }

    map
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_track_id_to_valid_dbus_object_path_and_builds_metadata() {
        let path = sanitize_mpris_track_path("pl.u-123/abc?x=1");
        assert!(OwnedObjectPath::try_from(path.clone()).is_ok());
        assert_eq!(path, "/io/github/scsfu/Hesper/track/pl_u_123_abc_x_1");

        let empty_path = sanitize_mpris_track_path("");
        assert!(OwnedObjectPath::try_from(empty_path).is_ok());

        let track = TrackMetadata {
            track_id: "1440857781".to_string(),
            title: "Lossless Track".to_string(),
            artist: "Hesper Artist".to_string(),
            album: "Studio Master".to_string(),
            codec: "alac".to_string(),
            sample_rate_hz: 96_000,
            bit_depth: 24,
            channels: 2,
            duration_ms: 215_000,
        };
        let meta = build_mpris_metadata(Some(&track), Some("file:///tmp/cover.jpg"));
        assert!(meta.contains_key("mpris:trackid"));
        assert!(meta.contains_key("mpris:length"));
        assert!(meta.contains_key("xesam:title"));
        assert!(meta.contains_key("xesam:artist"));
        assert!(meta.contains_key("xesam:album"));
        assert!(meta.contains_key("mpris:artUrl"));
        let live = TrackMetadata {
            track_id: am_core::live_track_id("ra.1"),
            ..track
        };
        assert!(!build_mpris_metadata(Some(&live), None).contains_key("mpris:length"));

        assert_eq!(RepeatMode::Off.mpris_loop_status(), "None");
        assert_eq!(RepeatMode::All.mpris_loop_status(), "Playlist");
        assert_eq!(RepeatMode::One.mpris_loop_status(), "Track");
        let ctrl = PlaybackControlState {
            shuffle: true,
            repeat: RepeatMode::All,
            autoplay: true,
        };
        assert_eq!(ctrl.repeat.mpris_loop_status(), "Playlist");
        assert!(ctrl.shuffle);
    }

    fn song(id: &str) -> TrackMetadata {
        TrackMetadata {
            track_id: id.to_owned(),
            title: id.to_owned(),
            artist: "Artist".into(),
            album: "Album".into(),
            codec: "aac".into(),
            sample_rate_hz: 48_000,
            bit_depth: 16,
            channels: 2,
            duration_ms: 171_000,
        }
    }

    #[test]
    fn resync_follows_identity_seek_resume_and_eof_without_clearing_metadata() {
        let mut data = MprisSharedData {
            can_seek: true,
            ..Default::default()
        };
        let mut snapshot = PlaybackSnapshot {
            current_track: Some(song("first")),
            state: PlaybackState::Playing,
            ..Default::default()
        };
        let mut step =
            |state, generation, expected_status, seeked, track: Option<TrackMetadata>| {
                let before = data.clone();
                snapshot.state = state;
                snapshot.current_track = track;
                data.update(snapshot.clone(), None);
                assert_eq!(data.needs_resync(&before, generation), seeked);
                data.clock_generation = generation;
                assert_eq!(data.status(), expected_status);
                let changed = data.changed_properties(&before);
                assert!(!changed.contains_key("Position"));
                if before.status() != expected_status {
                    assert!(changed.contains_key("PlaybackStatus"));
                }
                if data.continuing_playback {
                    assert!(data.playable() && data.pausable() && data.seekable());
                }
                changed
            };
        let started = step(
            PlaybackState::Playing,
            1,
            "Playing",
            true,
            Some(song("first")),
        );
        for key in ["Metadata", "CanSeek", "CanPlay", "CanPause"] {
            assert!(started.contains_key(key));
        }
        assert!(
            step(
                PlaybackState::Playing,
                1,
                "Playing",
                false,
                Some(song("first"))
            )
            .is_empty()
        );
        let mut edited = song("first");
        edited.title = "Updated".into();
        let corrected = step(
            PlaybackState::Playing,
            1,
            "Playing",
            false,
            Some(edited.clone()),
        );
        assert_eq!(corrected.len(), 1);
        assert!(corrected.contains_key("Metadata"));
        step(
            PlaybackState::Paused,
            1,
            "Paused",
            true,
            Some(edited.clone()),
        );
        step(
            PlaybackState::Seeking { target_ms: 2500 },
            1,
            "Paused",
            true,
            None,
        );
        step(
            PlaybackState::Playing,
            2,
            "Playing",
            true,
            Some(edited.clone()),
        );
        step(
            PlaybackState::Seeking { target_ms: 0 },
            3,
            "Playing",
            true,
            Some(edited.clone()),
        );
        step(
            PlaybackState::Playing,
            4,
            "Playing",
            true,
            Some(edited.clone()),
        );
        let coalesced = step(PlaybackState::Playing, 5, "Playing", true, Some(edited));
        for key in [
            "PlaybackStatus",
            "Metadata",
            "CanPlay",
            "CanPause",
            "CanSeek",
        ] {
            assert!(coalesced.contains_key(key));
        }
        let changed = step(
            PlaybackState::PreBuffering {
                track_id: "next".into(),
                buffered_bytes: 0,
                target_bytes: 1,
            },
            6,
            "Playing",
            true,
            Some(song("next")),
        );
        assert!(changed.contains_key("Metadata"));
        step(
            PlaybackState::DrainingForRateSwitch {
                from_hz: 44100,
                to_hz: 48000,
                next_track_id: "next".into(),
            },
            6,
            "Playing",
            false,
            Some(song("next")),
        );
        step(
            PlaybackState::Playing,
            7,
            "Playing",
            true,
            Some(song("next")),
        );
        let stopped = step(PlaybackState::Idle, 7, "Stopped", true, Some(song("next")));
        assert!(!stopped.contains_key("Metadata"));
        assert!(stopped.contains_key("CanSeek"));
        assert_eq!(data.track, Some(song("next")));
        assert!(data.playable());
        assert!(!data.seekable());
        data.update(PlaybackSnapshot::default(), None);
        assert!(data.track.is_none());
    }

    #[tokio::test]
    async fn position_and_transport_share_the_clamped_clock_and_ignore_stale_seeks() {
        let snapshot = PlaybackSnapshot {
            state: PlaybackState::Paused,
            current_track: Some(song("a")),
            ..Default::default()
        };
        let (controller, mut commands, _snap_tx, _events) =
            PlaybackController::channel(snapshot.clone());
        let clock = Arc::new(am_core::AtomicClockStore::new());
        let publish = |ms: u64| {
            clock.publish(am_core::AudioClockSnapshot {
                generation: 2,
                logical_base_pts_ns: ms * 1_000_000,
                pw_rate_denom: 48_000,
                sample_rate_hz: 48_000,
                ..Default::default()
            })
        };
        let mut data = MprisSharedData {
            can_seek: true,
            ..Default::default()
        };
        data.update(snapshot.clone(), None);
        let player = MprisPlayer {
            controller,
            clock_reader: clock.clone(),
            shared: Arc::new(RwLock::new(data)),
            ui_ctrl_tx: async_channel::unbounded().0,
        };
        publish(175_000);
        assert_eq!(player.position().await, 171_000_000);
        publish(12_340);
        assert_eq!(player.position().await, 12_340_000);
        player.seek(-2_340_000).await.unwrap();
        assert_eq!(
            commands.try_recv().unwrap(),
            PlaybackCommand::SeekMs(10_000)
        );
        let path = ObjectPath::try_from(sanitize_mpris_track_path("a")).unwrap();
        player
            .set_position(ObjectPath::try_from("/old").unwrap(), 1_000)
            .await
            .unwrap();
        player.set_position(path.clone(), -1).await.unwrap();
        player
            .set_position(path.clone(), 172_000_000)
            .await
            .unwrap();
        assert!(commands.try_recv().is_err());
        player.set_position(path.clone(), 0).await.unwrap();
        assert_eq!(commands.try_recv().unwrap(), PlaybackCommand::SeekMs(0));
        player.seek(i64::MAX).await.unwrap();
        assert_eq!(commands.try_recv().unwrap(), PlaybackCommand::Next);
        let mut live = snapshot;
        live.current_track = Some(song("live:ra.1"));
        player.shared.write().unwrap().update(live, None);
        assert!(!player.can_seek().await);
        assert_eq!(player.position().await, 0);
        player.seek(1_000).await.unwrap();
        assert!(commands.try_recv().is_err());
        assert_eq!(player.rate().await, 1.0);
        assert_eq!(player.minimum_rate().await, player.maximum_rate().await);
    }

    #[tokio::test]
    async fn session_bus_reports_properties_before_seeked_and_keeps_the_last_track() {
        use std::time::Duration;
        use zbus::export::futures_core::Stream;

        // Keep this test off the desktop bus even when Hesper is already running.
        if std::env::var_os("HESPER_TEST_PRIVATE_BUS").is_none() {
            let result = std::process::Command::new("dbus-run-session")
                .arg("--")
                .arg(std::env::current_exe().unwrap())
                .args(["--exact", std::thread::current().name().unwrap()])
                .env("HESPER_TEST_PRIVATE_BUS", "1")
                .output();
            match result {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
                other => {
                    let output = other.unwrap();
                    assert!(
                        output.status.success(),
                        "{}{}",
                        String::from_utf8_lossy(&output.stdout),
                        String::from_utf8_lossy(&output.stderr)
                    );
                    assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
                }
            }
            return;
        }
        async fn signal(stream: &mut zbus::MessageStream, name: &str) -> zbus::Message {
            let next = std::future::poll_fn(|cx| std::pin::Pin::new(&mut *stream).poll_next(cx));
            let msg = tokio::time::timeout(Duration::from_secs(3), next)
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            assert_eq!(msg.header().member().unwrap().as_str(), name);
            msg
        }

        let conn = zbus::connection::Builder::session().build().await.unwrap();
        let rule = zbus::MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .path(MPRIS_OBJECT_PATH)
            .build()
            .unwrap();
        let mut stream = zbus::MessageStream::for_match_rule(rule, &conn, None)
            .await
            .unwrap();
        let (controller, _commands, tx, _events) = PlaybackController::channel(Default::default());
        let clock = Arc::new(am_core::AtomicClockStore::new());
        let (updates, rx) = async_channel::unbounded();
        let service = tokio::spawn(run_mpris_service(
            controller,
            clock.clone(),
            async_channel::unbounded().0,
            rx,
        ));
        updates
            .send(MprisUpdate::QueueCapabilities {
                can_go_next: true,
                can_go_previous: false,
                can_seek: true,
            })
            .await
            .unwrap();
        signal(&mut stream, "PropertiesChanged").await;
        type Props = HashMap<String, OwnedVariant>;
        for (id, state, generation, ms, status, has_metadata) in [
            ("a", PlaybackState::Playing, 1, 0, "Playing", true),
            (
                "a",
                PlaybackState::Seeking { target_ms: 8000 },
                2,
                8000,
                "Playing",
                false,
            ),
            ("a", PlaybackState::Playing, 3, 8000, "Playing", true),
            ("a", PlaybackState::Paused, 3, 9100, "Paused", false),
            ("a", PlaybackState::Playing, 4, 9100, "Playing", true),
            (
                "b",
                PlaybackState::PreBuffering {
                    track_id: "b".into(),
                    buffered_bytes: 0,
                    target_bytes: 1024,
                },
                5,
                0,
                "Playing",
                true,
            ),
            ("b", PlaybackState::Playing, 5, 0, "Playing", true),
            ("b", PlaybackState::Idle, 5, 171000, "Stopped", false),
        ] {
            clock.publish(am_core::AudioClockSnapshot {
                generation,
                logical_base_pts_ns: ms * 1_000_000,
                pw_rate_denom: 48000,
                sample_rate_hz: 48000,
                ..Default::default()
            });
            tx.send_modify(|snap| {
                snap.state = state.clone();
                snap.current_track = Some(song(id));
            });
            if !matches!(state, PlaybackState::Seeking { .. }) {
                let changed = signal(&mut stream, "PropertiesChanged").await;
                let (iface, mut props, invalidated): (String, Props, Vec<String>) =
                    changed.body().deserialize().unwrap();
                assert_eq!(iface, "org.mpris.MediaPlayer2.Player");
                assert!(invalidated.is_empty());
                assert!(!props.contains_key("Position"));
                if state == PlaybackState::Playing {
                    assert_eq!(
                        <&str>::try_from(&props["PlaybackStatus"]).unwrap(),
                        "Playing"
                    );
                    for key in ["CanPlay", "CanPause", "CanSeek"] {
                        assert!(bool::try_from(&props[key]).unwrap());
                    }
                }
                assert_eq!(props.contains_key("Metadata"), has_metadata);
                if has_metadata {
                    let metadata = Props::try_from(props.remove("Metadata").unwrap()).unwrap();
                    assert_eq!(<&str>::try_from(&metadata["xesam:title"]).unwrap(), id);
                    assert_eq!(
                        i64::try_from(&metadata["mpris:length"]).unwrap(),
                        171_000_000
                    );
                }
            }
            let seeked = signal(&mut stream, "Seeked").await;
            assert_eq!(seeked.body().deserialize::<i64>().unwrap(), micros(ms));
            let reply = conn
                .call_method(
                    Some(MPRIS_BUS_NAME),
                    MPRIS_OBJECT_PATH,
                    Some("org.freedesktop.DBus.Properties"),
                    "GetAll",
                    &("org.mpris.MediaPlayer2.Player",),
                )
                .await
                .unwrap();
            let mut current_props: Props = reply.body().deserialize().unwrap();
            assert_eq!(
                i64::try_from(&current_props["Position"]).unwrap(),
                micros(ms)
            );
            assert_eq!(
                <&str>::try_from(&current_props["PlaybackStatus"]).unwrap(),
                status
            );
            assert!(bool::try_from(&current_props["CanPlay"]).unwrap());
            assert_eq!(
                bool::try_from(&current_props["CanPause"]).unwrap(),
                status != "Stopped"
            );
            let current = Props::try_from(current_props.remove("Metadata").unwrap()).unwrap();
            assert_eq!(<&str>::try_from(&current["xesam:title"]).unwrap(), id);
        }
        drop(updates);
        service.await.unwrap();
    }

    #[test]
    fn pending_artwork_survives_old_snapshots_until_its_track_arrives() {
        let artwork_track = TrackMetadata {
            track_id: "next-track".to_string(),
            title: "Next".to_string(),
            artist: "Artist".to_string(),
            album: "Album".to_string(),
            codec: "aac".to_string(),
            sample_rate_hz: 48_000,
            bit_depth: 16,
            channels: 2,
            duration_ms: 120_000,
        };
        let old_track = TrackMetadata {
            track_id: "current-track".to_string(),
            ..artwork_track.clone()
        };
        let mut shared = MprisSharedData {
            track: Some(old_track.clone()),
            pending_artwork: Some((
                "next-track".to_string(),
                Some("file:///tmp/next.jpg".into()),
            )),
            ..MprisSharedData::default()
        };

        apply_pending_artwork(&mut shared, &old_track);
        assert!(shared.artwork_uri.is_none());
        assert!(shared.pending_artwork.is_some());

        apply_pending_artwork(&mut shared, &artwork_track);
        assert_eq!(shared.artwork_uri.as_deref(), Some("file:///tmp/next.jpg"));
        assert!(shared.pending_artwork.is_none());
    }
}
