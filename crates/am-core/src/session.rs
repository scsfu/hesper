//! Persisted playback metadata. Playback URLs and authentication belong to the active session.

use std::fs;
use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::config::save_private_atomically;
use crate::queue::{MAX_PLAYBACK_HISTORY, QueueEntryOrigin, QueueSource};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionTrack {
    pub id: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_ms: u64,
    pub artwork_url: Option<String>,
    pub audio_traits: Vec<String>,
    #[serde(default)]
    pub origin: QueueEntryOrigin,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaybackSession {
    pub tracks: Vec<SessionTrack>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub history: Vec<SessionTrack>,
    pub source: QueueSource,
    pub current_index: Option<usize>,
    pub position_ms: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shuffle_order: Vec<usize>,
}

impl PlaybackSession {
    pub const FILE_NAME: &'static str = "playback_session.toml";

    pub fn load_at(path: &Path) -> Result<Self, PlaybackSessionError> {
        let body = match fs::read_to_string(path) {
            Ok(body) => body,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(err) => return Err(err.into()),
        };
        let mut session: Self = toml::from_str(&body)?;
        let mut seen = std::collections::HashSet::new();
        session.history.retain(|item| seen.insert(item.id.clone()));
        session.history.truncate(MAX_PLAYBACK_HISTORY);
        session.current_index = session
            .current_index
            .filter(|&index| index < session.tracks.len());
        session.position_ms = session.current_index.map_or(0, |index| {
            let duration_ms = session.tracks[index].duration_ms;
            if duration_ms == 0 {
                session.position_ms
            } else {
                session.position_ms.min(duration_ms.saturating_sub(1))
            }
        });
        Ok(session)
    }

    pub fn save_at(&self, path: &Path) -> Result<(), PlaybackSessionError> {
        let body = toml::to_string(self)?;
        save_private_atomically(path, body.as_bytes())?;
        Ok(())
    }
}

#[derive(Debug, thiserror::Error)]
pub enum PlaybackSessionError {
    #[error("playback session I/O: {0}")]
    Io(#[from] io::Error),
    #[error("invalid playback session")]
    Decode(#[from] toml::de::Error),
    #[error("could not serialize playback session")]
    Encode(#[from] toml::ser::Error),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_roundtrip_and_replacement_keep_private_queue_and_playhead() {
        let directory = std::env::temp_dir().join(format!(
            "hesper-session-{}-{}",
            std::process::id(),
            crate::config::generate_random_device_id()
        ));
        let path = directory.join(PlaybackSession::FILE_NAME);
        assert_eq!(
            PlaybackSession::load_at(&path).unwrap(),
            PlaybackSession::default()
        );
        let track = SessionTrack {
            id: "123456".into(),
            title: "Song".into(),
            artist: "Artist".into(),
            album: "Album".into(),
            duration_ms: 60_000,
            artwork_url: Some("https://is1-ssl.mzstatic.com/image.jpg".into()),
            audio_traits: vec!["lossless".into()],
            origin: QueueEntryOrigin::Manual,
        };
        let mut session = PlaybackSession {
            tracks: vec![track.clone(), track],
            history: Vec::new(),
            source: QueueSource::Playlist("Playlist".into()),
            current_index: Some(1),
            position_ms: 21_300,
            shuffle_order: vec![1, 0],
        };
        session.save_at(&path).unwrap();
        assert!(!fs::read_to_string(&path).unwrap().contains("history"));
        assert_eq!(PlaybackSession::load_at(&path).unwrap(), session);

        session.position_ms = 44_100;
        session.history = (0..MAX_PLAYBACK_HISTORY)
            .map(|index| SessionTrack {
                id: index.to_string(),
                ..session.tracks[0].clone()
            })
            .collect();
        session.save_at(&path).unwrap();
        assert_eq!(PlaybackSession::load_at(&path).unwrap(), session);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        assert_eq!(fs::read_dir(&directory).unwrap().count(), 1);

        session.current_index = Some(2);
        session.save_at(&path).unwrap();
        let reloaded = PlaybackSession::load_at(&path).unwrap();
        assert_eq!(reloaded.current_index, None);
        assert_eq!(reloaded.position_ms, 0);
        assert_eq!(reloaded.tracks, session.tracks);

        let history = session.history.clone();
        session.history.insert(1, history[0].clone());
        session.history.push(session.tracks[0].clone());
        session.save_at(&path).unwrap();
        assert_eq!(PlaybackSession::load_at(&path).unwrap().history, history);

        session.history.clear();
        session.save_at(&path).unwrap();
        assert!(PlaybackSession::load_at(&path).unwrap().history.is_empty());
        fs::remove_dir_all(&directory).unwrap();
    }
}
