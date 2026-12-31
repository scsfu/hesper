//! Adapter for the existing on-demand pipeline. Keep protocol types and
//! segment addressing out of queue management and the decoder.
use std::sync::Arc;

use am_core::AudioQualityPriority;
use am_core::backend::{
    BackendError, BackendFuture, PlaybackBackend, PlaybackInput, PlaybackPlan, ResolvePurpose,
    TrackRequest,
};
use tokio::runtime::Handle;

use crate::amp::{AmpClient, HttpClient};
use crate::auth::SecretStorage;
use crate::stream::{
    OnlineFragmentReader, PrefetchCoordinator, ResolvedOnlineTrackPlan, StreamError,
    locate_segment_for_ms, resolve_online_track_plan_with_priority, variant_tier,
};
use crate::wrapper::{WrapperClient, WrapperPriority};

pub struct WrapperBackend<S: SecretStorage> {
    http: HttpClient,
    amp: Arc<AmpClient<S>>,
    client: WrapperClient,
    cache: Arc<PrefetchCoordinator>,
    generation: u64,
}

impl<S: SecretStorage> WrapperBackend<S> {
    pub fn new(http: HttpClient, amp: Arc<AmpClient<S>>, client: WrapperClient) -> Self {
        Self {
            generation: amp.auth_generation(),
            http,
            amp,
            client,
            cache: Arc::default(),
        }
    }

    /// Clones of a single client share a scheduler. Reconnecting to even
    /// the same endpoint with a different client starts a fresh cache.
    pub fn matches_session(&self, client: &WrapperClient, amp: &Arc<AmpClient<S>>) -> bool {
        Arc::ptr_eq(self.client.scheduler(), client.scheduler())
            && Arc::ptr_eq(&self.amp, amp)
            && self.generation == amp.auth_generation()
    }

    #[cfg(test)]
    pub(crate) fn test_cache(&self) -> Arc<PrefetchCoordinator> {
        self.cache.clone()
    }

    fn plan(&self, plan: Arc<ResolvedOnlineTrackPlan>) -> Arc<PlaybackPlan> {
        let runtime = Handle::current();
        let http = self.http.clone();
        let client = self.client.clone();
        let cache = self.cache.clone();
        let song = plan.song.as_ref();
        Arc::new(PlaybackPlan {
            id: plan.adam_id.clone(),
            title: song.map(|s| s.name.clone()),
            artist: song.map(|s| s.artist_name.clone()),
            album: song.map(|s| s.album_name.clone()),
            quality_tier: plan.quality_tier,
            variants: AudioQualityPriority::ALL
                .into_iter()
                .filter_map(|tier| plan.best_variant_for_tier(tier))
                .filter_map(|v| variant_tier(v).ok())
                .collect(),
            input_at: Box::new(move |target_ms| {
                let target_ms = clamp_seek_target(target_ms, plan.playlist.total_duration_ms);
                let segments = &plan.playlist.segments;
                let index = locate_segment_for_ms(segments, target_ms);
                let start_ms = segments.get(index).map_or(0, |segment| segment.start_ms);
                let runtime = runtime.clone();
                let http = http.clone();
                let client = client.clone();
                let cache = cache.clone();
                let plan = plan.clone();
                PlaybackInput::new(
                    start_ms,
                    target_ms,
                    Box::new(move |cancel| {
                        let (reader, actual) = OnlineFragmentReader::open_at_ms(
                            runtime,
                            http,
                            client,
                            cache,
                            (*plan).clone(),
                            target_ms,
                            cancel,
                        );
                        debug_assert_eq!(start_ms, actual);
                        Ok(Box::new(reader))
                    }),
                )
            }),
        })
    }
}

fn classify(err: StreamError) -> BackendError {
    match &err {
        StreamError::Wrapper(e) if e.is_no_cached_session() => BackendError::SignedOut,
        StreamError::Wrapper(e) if e.is_recoverable_session_error() => BackendError::SessionExpired,
        _ => BackendError::Playback(err.into()),
    }
}

fn clamp_seek_target(target_ms: u64, total_duration_ms: u64) -> u64 {
    if total_duration_ms == 0 {
        target_ms
    } else {
        target_ms.min(total_duration_ms.saturating_sub(1))
    }
}

impl<S: SecretStorage> PlaybackBackend for WrapperBackend<S> {
    fn resolve<'a>(
        &'a self,
        request: TrackRequest<'a>,
        purpose: ResolvePurpose,
    ) -> BackendFuture<'a, Result<Arc<PlaybackPlan>, BackendError>> {
        Box::pin(async move {
            let TrackRequest {
                id,
                storefront,
                quality,
            } = request;
            if let Some(plan) = self.cache.cached_plan_for_priority(id, quality).await {
                return Ok(self.plan(plan));
            }
            let priority = match purpose {
                ResolvePurpose::Playback => WrapperPriority::P0Realtime,
                ResolvePurpose::Restore => WrapperPriority::P2BackgroundPrefetch,
            };
            let plan = Arc::new(
                resolve_online_track_plan_with_priority(
                    id,
                    storefront,
                    quality,
                    &self.http,
                    Some(&self.amp),
                    &self.client,
                    priority,
                )
                .await
                .map_err(classify)?,
            );
            self.cache
                .store_plan_for_priority(id, quality, plan.clone())
                .await;
            Ok(self.plan(plan))
        })
    }

    fn prefetch<'a>(
        &'a self,
        request: TrackRequest<'a>,
        remaining_ms: u64,
    ) -> BackendFuture<'a, Option<Arc<PlaybackPlan>>> {
        Box::pin(async move {
            if !self.amp.auth().is_prefetch_allowed().await {
                return None;
            }
            let plan = self
                .cache
                .prefetch_upcoming_track_with_priority(
                    self.amp.auth(),
                    &self.http,
                    Some(&self.amp),
                    &self.client,
                    request.id,
                    request.storefront,
                    request.quality,
                    remaining_ms,
                )
                .await?;
            Some(self.plan(Arc::new(plan)))
        })
    }

    fn invalidate<'a>(&'a self, id: &'a str) -> BackendFuture<'a, ()> {
        Box::pin(async move {
            self.cache.invalidate_plan(id).await;
            self.cache.invalidate_temari(id).await;
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wrapper::WrapperError;

    #[test]
    fn seek_targets_never_escape_the_known_duration() {
        assert_eq!(clamp_seek_target(0, 0), 0);
        assert_eq!(clamp_seek_target(9_000, 10_000), 9_000);
        assert_eq!(clamp_seek_target(10_000, 10_000), 9_999);
        assert_eq!(clamp_seek_target(u64::MAX, 10_000), 9_999);
    }

    #[test]
    fn session_errors_are_distinct_from_transient_failures() {
        let missing = WrapperError::ApiStatus {
            status: 404,
            body: "no_cached_session".into(),
        };
        assert!(matches!(classify(missing.into()), BackendError::SignedOut));
        assert!(matches!(
            classify(WrapperError::AuthFailed(String::new()).into()),
            BackendError::SessionExpired
        ));
        assert!(matches!(
            classify(WrapperError::WorkerBusy.into()),
            BackendError::Playback(_)
        ));
    }
}
