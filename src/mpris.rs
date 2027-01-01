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
    Snapshot(PlaybackSnapshot),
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
        let _ = self.controller.try_send(PlaybackCommand::Next);
        Ok(())
    }

    async fn previous(&self) -> fdo::Result<()> {
        let _ = self.controller.try_send(PlaybackCommand::Previous);
        Ok(())
    }

    async fn pause(&self) -> fdo::Result<()> {
        let _ = self.controller.try_send(PlaybackCommand::Pause);
        Ok(())
    }

    async fn play_pause(&self) -> fdo::Result<()> {
        let state = self.controller.snapshot().state;
        match state {
            PlaybackState::Playing => {
                let _ = self.controller.try_send(PlaybackCommand::Pause);
            }
            PlaybackState::Paused => {
                let _ = self.controller.try_send(PlaybackCommand::Resume);
            }
            _ => {
                let _ = self.ui_ctrl_tx.try_send(MprisUiControl::ResumeOrStartQueue);
            }
        }
        Ok(())
    }

    async fn stop(&self) -> fdo::Result<()> {
        let _ = self.controller.try_send(PlaybackCommand::Stop);
        Ok(())
    }

    async fn play(&self) -> fdo::Result<()> {
        let state = self.controller.snapshot().state;
        match state {
            PlaybackState::Paused => {
                let _ = self.controller.try_send(PlaybackCommand::Resume);
            }
            PlaybackState::Playing => {}
            _ => {
                let _ = self.ui_ctrl_tx.try_send(MprisUiControl::ResumeOrStartQueue);
            }
        }
        Ok(())
    }

    async fn seek(&self, offset: i64) -> fdo::Result<()> {
        let now_pw_ns = (glib::monotonic_time().max(0) as u64).saturating_mul(1_000);
        let cur_ms = self
            .clock_reader
            .extrapolated_position_ms(now_pw_ns, 0)
            .map(|r| r.position_ms as i128)
            .unwrap_or(0);
        let max_ms = self
            .shared
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .track
            .as_ref()
            .map(|t| t.duration_ms as i128)
            .unwrap_or(i64::MAX as i128);
        let delta_ms = i128::from(offset) / 1_000;
        let target_ms = (cur_ms + delta_ms).clamp(0, max_ms) as u64;
        let _ = self.controller.try_send(PlaybackCommand::SeekMs(target_ms));
        Ok(())
    }

    async fn set_position(&self, track_id: ObjectPath<'_>, position: i64) -> fdo::Result<()> {
        let expected_path = self
            .shared
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .track
            .as_ref()
            .map(|t| sanitize_mpris_track_path(&t.track_id));
        if let Some(exp) = expected_path
            && track_id.as_str() != exp
        {
            return Ok(());
        }
        let target_ms = (position.max(0) as u64) / 1_000;
        let _ = self.controller.try_send(PlaybackCommand::SeekMs(target_ms));
        Ok(())
    }

    async fn open_uri(&self, _uri: String) -> fdo::Result<()> {
        Ok(())
    }

    #[zbus(signal)]
    async fn seeked(emitter: &SignalEmitter<'_>, position: i64) -> zbus::Result<()>;

    #[zbus(property)]
    async fn playback_status(&self) -> String {
        let guard = self.shared.read().unwrap_or_else(|e| e.into_inner());
        playback_status_str(&guard.snapshot.state).to_string()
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
            let _ = self
                .ui_ctrl_tx
                .try_send(MprisUiControl::SetRepeatMode(next));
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
            let _ = self
                .ui_ctrl_tx
                .try_send(MprisUiControl::SetShuffle(shuffle));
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
        if snap.strict_bit_perfect {
            return Ok(());
        }
        let clamped = (vol as f32).clamp(0.0, 1.0);
        let _ = self
            .controller
            .try_send(PlaybackCommand::SetVolume(clamped));
        Ok(())
    }

    #[zbus(property(emits_changed_signal = "false"))]
    async fn position(&self) -> i64 {
        let now_pw_ns = (glib::monotonic_time().max(0) as u64).saturating_mul(1_000);
        let ms = self
            .clock_reader
            .extrapolated_position_ms(now_pw_ns, 0)
            .map(|r| r.position_ms)
            .unwrap_or(0);
        (ms.saturating_mul(1_000)).min(i64::MAX as u64) as i64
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
        guard.track.is_some() || guard.can_go_next || guard.can_go_previous
    }

    #[zbus(property)]
    async fn can_pause(&self) -> bool {
        self.shared
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .track
            .is_some()
    }

    #[zbus(property)]
    async fn can_seek(&self) -> bool {
        let guard = self.shared.read().unwrap_or_else(|e| e.into_inner());
        guard.can_seek && guard.track.as_ref().is_some_and(|t| !t.is_live())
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
    let shared = Arc::new(RwLock::new(MprisSharedData {
        snapshot: controller.snapshot(),
        track: controller.snapshot().current_track,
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

    let mut event_rx = controller.subscribe_events();

    loop {
        tokio::select! {
            upd = update_rx.recv() => {
                let Ok(upd) = upd else { break; };
                handle_mpris_update(&conn, &shared, upd).await;
            }
            ev = event_rx.recv() => {
                match ev {
                    Ok(PlaybackEvent::Seeked { position_ms }) => {
                        emit_seeked_signal(&conn, position_ms).await;
                    }
                    Ok(PlaybackEvent::TrackChanged(track)) => {
                        {
                            let mut guard = shared.write().unwrap_or_else(|e| e.into_inner());
                            if guard.track.as_ref().map(|t| &t.track_id) != track.as_ref().map(|t| &t.track_id) {
                                guard.artwork_uri = None;
                            }
                            guard.track = track;
                            if let Some(current) = guard.track.clone() {
                                apply_pending_artwork(&mut guard, &current);
                            }
                        }
                        emit_metadata_changed(&conn).await;
                    }
                    Ok(_) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        }
    }
    debug!("MPRIS2 D-Bus service stopped");
}

async fn handle_mpris_update(
    conn: &zbus::Connection,
    shared: &Arc<RwLock<MprisSharedData>>,
    upd: MprisUpdate,
) {
    let Ok(iface_ref) = conn
        .object_server()
        .interface::<_, MprisPlayer>(MPRIS_OBJECT_PATH)
        .await
    else {
        return;
    };
    let emitter = iface_ref.signal_emitter();

    match upd {
        MprisUpdate::Snapshot(next) => {
            let (status_changed, vol_changed, track_changed) = {
                let mut guard = shared.write().unwrap_or_else(|e| e.into_inner());
                let prev_status = playback_status_str(&guard.snapshot.state);
                let next_status = playback_status_str(&next.state);
                let vol_diff = (guard.snapshot.volume - next.volume).abs() > 1e-3;
                let prev_track = guard.track.clone();
                if let Some(ref t) = next.current_track {
                    if prev_track.as_ref().map(|p| &p.track_id) != Some(&t.track_id) {
                        guard.artwork_uri = None;
                    }
                    guard.track = Some(t.clone());
                    apply_pending_artwork(&mut guard, t);
                } else if matches!(next.state, PlaybackState::Idle) && guard.track.is_none() {
                    guard.artwork_uri = None;
                }
                let t_changed = guard.track != prev_track;
                guard.snapshot = next;
                (prev_status != next_status, vol_diff, t_changed)
            };

            let iface = iface_ref.get().await;
            if status_changed {
                let _ = iface.playback_status_changed(emitter).await;
                let _ = iface.can_play_changed(emitter).await;
                let _ = iface.can_pause_changed(emitter).await;
            }
            if vol_changed {
                let _ = iface.volume_changed(emitter).await;
            }
            if track_changed {
                let _ = iface.metadata_changed(emitter).await;
                let _ = iface.can_play_changed(emitter).await;
                let _ = iface.can_pause_changed(emitter).await;
                let _ = iface.can_seek_changed(emitter).await;
            }
        }
        MprisUpdate::TrackArtwork {
            track_id,
            local_path,
            remote_url,
        } => {
            let should_emit = {
                let mut guard = shared.write().unwrap_or_else(|e| e.into_inner());
                let uri = local_path
                    .as_deref()
                    .and_then(file_path_to_uri)
                    .or(remote_url);
                if guard.track.as_ref().map(|t| t.track_id.as_str()) == Some(track_id.as_str()) {
                    if guard.artwork_uri != uri {
                        guard.artwork_uri = uri;
                        true
                    } else {
                        false
                    }
                } else {
                    guard.pending_artwork = Some((track_id, uri));
                    false
                }
            };
            if should_emit {
                let iface = iface_ref.get().await;
                let _ = iface.metadata_changed(emitter).await;
            }
        }
        MprisUpdate::QueueCapabilities {
            can_go_next,
            can_go_previous,
            can_seek,
        } => {
            let (next_ch, prev_ch, seek_ch) = {
                let mut guard = shared.write().unwrap_or_else(|e| e.into_inner());
                let nc = guard.can_go_next != can_go_next;
                let pc = guard.can_go_previous != can_go_previous;
                let sc = guard.can_seek != can_seek;
                guard.can_go_next = can_go_next;
                guard.can_go_previous = can_go_previous;
                guard.can_seek = can_seek;
                (nc, pc, sc)
            };
            let iface = iface_ref.get().await;
            if next_ch {
                let _ = iface.can_go_next_changed(emitter).await;
                let _ = iface.can_play_changed(emitter).await;
            }
            if prev_ch {
                let _ = iface.can_go_previous_changed(emitter).await;
                let _ = iface.can_play_changed(emitter).await;
            }
            if seek_ch {
                let _ = iface.can_seek_changed(emitter).await;
            }
        }
        MprisUpdate::PlaybackControls(controls) => {
            let (loop_ch, shuf_ch) = {
                let mut guard = shared.write().unwrap_or_else(|e| e.into_inner());
                let prev = guard.controls;
                guard.controls = controls;
                (
                    prev.repeat.mpris_loop_status() != controls.repeat.mpris_loop_status(),
                    prev.shuffle != controls.shuffle,
                )
            };
            let iface = iface_ref.get().await;
            if loop_ch {
                let _ = iface.loop_status_changed(emitter).await;
            }
            if shuf_ch {
                let _ = iface.shuffle_changed(emitter).await;
            }
        }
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

async fn emit_seeked_signal(conn: &zbus::Connection, pos_ms: u64) {
    if let Ok(iface_ref) = conn
        .object_server()
        .interface::<_, MprisPlayer>(MPRIS_OBJECT_PATH)
        .await
    {
        let pos_us = (pos_ms.saturating_mul(1_000)).min(i64::MAX as u64) as i64;
        let _ = MprisPlayer::seeked(iface_ref.signal_emitter(), pos_us).await;
    }
}

async fn emit_metadata_changed(conn: &zbus::Connection) {
    if let Ok(iface_ref) = conn
        .object_server()
        .interface::<_, MprisPlayer>(MPRIS_OBJECT_PATH)
        .await
    {
        let iface = iface_ref.get().await;
        let _ = iface.metadata_changed(iface_ref.signal_emitter()).await;
    }
}

fn playback_status_str(state: &PlaybackState) -> &'static str {
    match state {
        PlaybackState::Playing
        | PlaybackState::PreBuffering { .. }
        | PlaybackState::DrainingForRateSwitch { .. }
        | PlaybackState::Seeking { .. } => "Playing",
        PlaybackState::Paused => "Paused",
        PlaybackState::Idle | PlaybackState::Error(_) => "Stopped",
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

    let length_us = (t.duration_ms.saturating_mul(1_000)).min(i64::MAX as u64) as i64;
    if !t.is_live()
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
