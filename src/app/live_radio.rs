//! Live assets are resolved afresh on the blocking playback worker. Neither
//! the persisted queue nor the on-demand plan cache sees the signed URL.
use super::*;
use am_api::amp::{HttpClient, RadioStream};
use am_api::radio_http::LiveHlsClient;
use am_audio::{LiveHlsReader, LiveHlsSource, LiveMetadata};
use am_core::radio::LiveHlsWindow;

struct RadioSource(LiveHlsClient);

impl LiveHlsSource for RadioSource {
    async fn refresh(&mut self) -> Result<LiveHlsWindow, PlaybackError> {
        self.0.refresh().await
    }

    async fn download(&mut self, uri: &str) -> Result<Vec<u8>, PlaybackError> {
        self.0.download(uri).await
    }
}

pub(super) fn live_source(
    track: &QueueTrack,
    station: &str,
    amp: Arc<AmpClient<KeyringStore>>,
    http: HttpClient,
    storefront: String,
    snapshot: tokio::sync::watch::Sender<am_core::PlaybackSnapshot>,
    helper: Option<Arc<am_api::amhelper::AmhelperBackend>>,
) -> DecoderTrackSource {
    let station = station.to_owned();
    let track_id = track.id.clone();
    DecoderTrackSource {
        track_id: track_id.clone(),
        title: track.title.clone(),
        artist: track.artist.clone(),
        album: track.album.clone(),
        start_pts_ms: 0,
        post_open_seek_ms: None,
        open_decoder: Box::new(move |cancel| {
            let stream = tokio::runtime::Handle::current()
                .block_on(async {
                    tokio::select! {
                        response = amp.resolve_radio_stream(&storefront, &station) => response,
                        () = async {
                            while !cancel.load(std::sync::atomic::Ordering::Acquire) {
                                tokio::time::sleep(Duration::from_millis(50)).await;
                            }
                        } => Ok(None),
                    }
                })
                .map_err(|err| {
                    if matches!(err, am_api::amp::AmpError::UnsupportedLiveDrm) {
                        PlaybackError::UnsupportedLiveDrm
                    } else if err.is_auth_expired() {
                        PlaybackError::AuthExpired(err.user_toast_message())
                    } else {
                        PlaybackError::AudioFailure(err.user_toast_message())
                    }
                })?
                .ok_or_else(|| PlaybackError::AudioFailure("该电台未提供可播放的音频流".into()))?;
            let open_helper = || -> Result<Box<dyn AudioDecoder>, PlaybackError> {
                let Some(helper) = helper else {
                    return Err(PlaybackError::AudioFailure(
                        "电台播放服务 amhelper 不可用".into(),
                    ));
                };
                let reader = helper.open_radio_reader(&station, &storefront, cancel.clone())?;
                Ok(Box::new(FfmpegDecoder::open_live_reader(
                    reader,
                    cancel.clone(),
                )?))
            };
            let RadioStream::ClearHls(url) = stream else {
                return open_helper();
            };
            let active = cancel.clone();
            let reader = LiveHlsReader::new(
                RadioSource(LiveHlsClient::new(http, url)),
                false,
                None,
                cancel.clone(),
                move |metadata| {
                    // Check cancellation under the snapshot write lock. Even a
                    // rapid restart of the same station has a new token.
                    snapshot.send_if_modified(|s| {
                        !active.load(std::sync::atomic::Ordering::Acquire)
                            && apply_metadata(s, &track_id, metadata)
                    });
                },
            )?;
            // Some stations only declare protection in the HLS manifest.
            match FfmpegDecoder::open_live(reader, cancel.clone()) {
                Err(PlaybackError::UnsupportedLiveDrm)
                    if !cancel.load(std::sync::atomic::Ordering::Acquire) =>
                {
                    open_helper()
                }
                result => Ok(Box::new(result?)),
            }
        }),
    }
}

fn apply_metadata(s: &mut am_core::PlaybackSnapshot, id: &str, metadata: LiveMetadata) -> bool {
    let Some(track) = s
        .current_track
        .as_mut()
        .filter(|t| t.is_live() && t.track_id == id)
    else {
        return false;
    };
    let artist = metadata.artist.unwrap_or_default();
    if track.title == metadata.title && track.artist == artist {
        return false;
    }
    track.title = metadata.title;
    track.artist = artist;
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_session_restores_station_identity_without_a_seek_offset() {
        let track = QueueTrack::live(am_core::live_track_id("ra.1"), "Radio".into(), None);
        let clock = am_core::AtomicClockStore::new();
        clock.publish(am_core::AudioClockSnapshot {
            logical_base_pts_ns: 60_000_000_000,
            generation: 1,
            pw_rate_denom: 44100,
            sample_rate_hz: 44100,
            ..Default::default()
        });
        let snapshot = am_core::PlaybackSnapshot {
            current_track: Some(track.to_metadata()),
            state: PlaybackState::Playing,
            ..Default::default()
        };
        let mut queue = PlaybackQueueEngine::default();
        queue.replace_single_track(track, QueueSource::SearchSingle);
        let session = capture_playback_session(&queue, &clock, &snapshot);
        assert_eq!(session.position_ms, 0);
        let restored = QueueTrack::from_session(session.tracks[0].clone());
        assert_eq!(am_core::live_station_id(&restored.id), Some("ra.1"));
        assert!(restored.to_metadata().is_live());
    }

    #[test]
    fn live_updates_replace_artist_and_cannot_overwrite_on_demand_metadata() {
        let track = QueueTrack::live(am_core::live_track_id("ra.1"), "Radio".into(), None);
        let mut snapshot = am_core::PlaybackSnapshot {
            current_track: Some(track.to_metadata()),
            ..Default::default()
        };
        let update = |title: &str| LiveMetadata::from_extinf(title).unwrap();
        assert!(apply_metadata(&mut snapshot, &track.id, update("A - Song")));
        assert_eq!(snapshot.current_track.as_ref().unwrap().artist, "A");
        assert!(!apply_metadata(
            &mut snapshot,
            &track.id,
            update("A - Song")
        ));
        assert!(apply_metadata(&mut snapshot, &track.id, update("Show")));
        assert_eq!(snapshot.current_track.as_ref().unwrap().artist, "");
        assert!(!apply_metadata(&mut snapshot, "live:ra.2", update("stale")));
        snapshot.current_track.as_mut().unwrap().track_id = "123".into();
        assert!(!apply_metadata(&mut snapshot, &track.id, update("old")));
        assert_eq!(snapshot.current_track.unwrap().title, "Show");
    }
}
