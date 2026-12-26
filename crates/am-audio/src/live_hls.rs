//! Blocking, forward-only AVIO input. All network waits run on the decoder
//! worker, never on the PipeWire process thread or the GTK main loop.
use std::collections::VecDeque;
use std::io::{self, Cursor, Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use am_core::PlaybackError;
use am_core::radio::{LiveHlsSegment, LiveHlsWindow, LiveSegmentTracker};
use tokio::runtime::Handle;

use crate::LiveMetadata;

/// The application supplies its existing HTTP client without coupling the
/// audio crate to AMP, authentication or the on-demand DRM implementation.
pub trait LiveHlsSource: Send {
    fn refresh(&mut self) -> impl Future<Output = Result<LiveHlsWindow, PlaybackError>> + Send;
    fn download(
        &mut self,
        uri: &str,
    ) -> impl Future<Output = Result<Vec<u8>, PlaybackError>> + Send;
}

/// Reserved for an authorized live provider. No live decryptor is installed.
pub trait LiveSegmentDecryptor: Send {
    fn decrypt(&mut self, segment: &LiveHlsSegment, data: &mut [u8]) -> Result<(), PlaybackError>;
}

pub struct LiveHlsReader<S> {
    source: S,
    runtime: Handle,
    cancel: Arc<AtomicBool>,
    tracker: LiveSegmentTracker,
    queue: VecDeque<LiveHlsSegment>,
    refresh_at: Instant,
    ended: bool,
    last_map: Option<String>,
    buffer: Cursor<Vec<u8>>,
    on_change: Box<dyn FnMut(LiveMetadata) + Send>,
    last_metadata: Option<LiveMetadata>,
    last_range: Arc<[(String, String)]>,
    decryptor: Option<Box<dyn LiveSegmentDecryptor>>,
    has_drm: bool,
    // FFmpeg can translate AVIO errors to EOF or a generic format error.
    failure: Arc<OnceLock<PlaybackError>>,
}

impl<S: LiveHlsSource> LiveHlsReader<S> {
    pub fn new(
        source: S,
        has_drm: bool,
        decryptor: Option<Box<dyn LiveSegmentDecryptor>>,
        cancel: Arc<AtomicBool>,
        on_change: impl FnMut(LiveMetadata) + Send + 'static,
    ) -> Result<Self, PlaybackError> {
        if has_drm && decryptor.is_none() {
            return Err(PlaybackError::UnsupportedLiveDrm);
        }
        Ok(Self {
            source,
            runtime: Handle::current(),
            cancel,
            tracker: LiveSegmentTracker::default(),
            queue: VecDeque::new(),
            refresh_at: Instant::now(),
            ended: false,
            last_map: None,
            buffer: Cursor::default(),
            on_change: Box::new(on_change),
            last_metadata: None,
            last_range: Arc::default(),
            decryptor,
            has_drm,
            failure: Arc::default(),
        })
    }

    pub(crate) fn failure(&self) -> Arc<OnceLock<PlaybackError>> {
        Arc::clone(&self.failure)
    }

    async fn refresh(&mut self) -> Result<(), PlaybackError> {
        let started = Instant::now();
        let window = self.source.refresh().await?;
        // A stalled download may outlive its signed URI or the entire window.
        // Replace pending entries by sequence and discard those that expired.
        self.queue.retain_mut(|old| {
            if old.media_sequence < window.media_sequence {
                return false;
            }
            if let Some(new) = window
                .segments
                .get((old.media_sequence - window.media_sequence) as usize)
                && new.media_sequence == old.media_sequence
            {
                old.uri.clone_from(&new.uri);
                old.encrypted = new.encrypted;
                old.init_segment_uri.clone_from(&new.init_segment_uri);
                old.extinf_title.clone_from(&new.extinf_title);
                old.date_range.clone_from(&new.date_range);
            }
            true
        });
        let (fresh, delay) = self.tracker.ingest_window(&window);
        self.refresh_at = started + delay;
        self.ended = !window.is_live;
        self.queue.extend(fresh);
        Ok(())
    }

    async fn next_chunk(&mut self) -> Result<Option<Vec<u8>>, PlaybackError> {
        while self.queue.is_empty() {
            if self.ended {
                return Ok(None);
            }
            tokio::time::sleep_until(self.refresh_at.into()).await;
            self.refresh().await?;
        }
        let segment = self.queue.front().expect("non-empty live window");
        if (self.has_drm || segment.encrypted) && self.decryptor.is_none() {
            return Err(PlaybackError::UnsupportedLiveDrm);
        }
        if let Some(uri) = &segment.init_segment_uri
            && (self.last_map.as_ref() != Some(uri) || segment.discontinuity)
        {
            let init = self.source.download(uri).await?;
            self.last_map = Some(uri.clone());
            // The same segment is still at the front until its media arrives.
            self.queue.front_mut().unwrap().discontinuity = false;
            return Ok(Some(init));
        }
        let mut data = self.source.download(&segment.uri).await?;
        if (self.has_drm || segment.encrypted)
            && let Some(decryptor) = &mut self.decryptor
        {
            decryptor.decrypt(segment, &mut data)?;
        }
        // An HLS range can span many segments and reappear in overlapping
        // windows. Do not let an old range undo a more recent ID3 update.
        let range = if self.last_range != segment.date_range {
            self.last_range.clone_from(&segment.date_range);
            LiveMetadata::from_daterange(&segment.date_range)
        } else {
            None
        };
        if let Some(metadata) = LiveMetadata::from_segment(&data).or(range).or_else(|| {
            segment
                .extinf_title
                .as_deref()
                .and_then(LiveMetadata::from_extinf)
        }) && self.last_metadata.as_ref() != Some(&metadata)
        {
            self.last_metadata = Some(metadata.clone());
            (self.on_change)(metadata);
        }
        self.queue.pop_front();
        Ok(Some(data))
    }

    async fn refill(&mut self) -> Result<Option<Vec<u8>>, PlaybackError> {
        for attempt in 0..=3 {
            let result = async {
                if attempt >= 2 && !self.queue.is_empty() && !self.ended {
                    self.refresh().await?;
                }
                self.next_chunk().await
            }
            .await;
            match result {
                Err(PlaybackError::AudioFailure(_)) if attempt < 3 => {
                    // Keep the failed segment at the front across retries.
                    tokio::time::sleep(Duration::from_millis(250 << attempt)).await;
                }
                result => return result,
            }
        }
        unreachable!()
    }
}

impl<S: LiveHlsSource> Read for LiveHlsReader<S> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.cancel.load(Ordering::Acquire) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        if self.buffer.position() == self.buffer.get_ref().len() as u64 {
            let cancel = Arc::clone(&self.cancel);
            let next = self.runtime.clone().block_on(async {
                tokio::select! {
                    result = self.refill() => result,
                    () = async {
                        while !cancel.load(Ordering::Acquire) {
                            tokio::time::sleep(Duration::from_millis(50)).await;
                        }
                    } => return Err(io::ErrorKind::Interrupted.into()),
                }
                .map_err(|err| {
                    let _ = self.failure.set(err.clone());
                    io::Error::other(err)
                })
            })?;
            let Some(bytes) = next else { return Ok(0) };
            self.buffer = Cursor::new(bytes);
        }
        self.buffer.read(buf)
    }
}

impl<S> Seek for LiveHlsReader<S> {
    fn seek(&mut self, _: SeekFrom) -> io::Result<u64> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A finite set of manifest and media responses. Decoding tests use the
    /// real AVIO and libavcodec path with locally generated CMAF.
    struct Windows {
        manifests: VecDeque<LiveHlsWindow>,
        downloads: VecDeque<(&'static str, Result<Vec<u8>, PlaybackError>)>,
    }
    impl LiveHlsSource for Windows {
        async fn refresh(&mut self) -> Result<LiveHlsWindow, PlaybackError> {
            Ok(self.manifests.pop_front().expect("unexpected refresh"))
        }
        async fn download(&mut self, uri: &str) -> Result<Vec<u8>, PlaybackError> {
            let (expected, result) = self.downloads.pop_front().expect("unexpected download");
            assert_eq!(uri, expected);
            result
        }
    }

    fn window(first: u64, names: &[&str], is_live: bool) -> LiveHlsWindow {
        LiveHlsWindow {
            media_sequence: first,
            target_duration_secs: 1,
            is_live,
            init_segment_uri: None,
            segments: names
                .iter()
                .enumerate()
                .map(|(i, name)| LiveHlsSegment {
                    media_sequence: first + i as u64,
                    uri: name.to_string(),
                    duration_secs: 1.0,
                    discontinuity: false,
                    program_date_time: None,
                    init_segment_uri: None,
                    encrypted: false,
                    extinf_title: Some("DJ - Show".into()),
                    date_range: Arc::default(),
                })
                .collect(),
        }
    }

    #[tokio::test]
    async fn overlapping_windows_retry_expired_uri_emit_changes_and_end_only_on_endlist() {
        let mut final_window = window(2, &["new", "next"], false);
        final_window.segments[1].date_range = [("X-TITLE".into(), "Encore".into())].into();
        let source = Windows {
            manifests: [window(1, &["first", "expired"], true), final_window].into(),
            downloads: [
                ("first", Ok(vec![1, 2])),
                (
                    "expired",
                    Err(PlaybackError::AudioFailure("HTTP 404".into())),
                ),
                (
                    "expired",
                    Err(PlaybackError::AudioFailure("HTTP 404".into())),
                ),
                ("new", Ok(vec![3])),
                ("next", Ok(vec![4])),
            ]
            .into(),
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let mut reader = LiveHlsReader::new(source, false, None, Arc::default(), move |m| {
            tx.send(m.title).unwrap()
        })
        .unwrap();
        tokio::task::spawn_blocking(move || {
            assert_eq!(
                reader.seek(SeekFrom::Start(0)).unwrap_err().kind(),
                io::ErrorKind::Unsupported
            );
            let mut bytes = vec![];
            reader.read_to_end(&mut bytes).unwrap();
            assert_eq!(bytes, [1, 2, 3, 4]);
        })
        .await
        .unwrap();
        assert_eq!(rx.into_iter().collect::<Vec<_>>(), ["Show", "Encore"]);
    }

    #[tokio::test]
    async fn protected_asset_and_encrypted_media_fail_before_download() {
        let mut media = window(1, &["protected"], true);
        media.segments[0].encrypted = true;
        let source = || Windows {
            manifests: [media.clone()].into(),
            downloads: VecDeque::new(),
        };
        assert!(matches!(
            LiveHlsReader::new(source(), true, None, Arc::default(), |_| {}),
            Err(PlaybackError::UnsupportedLiveDrm)
        ));
        let mut reader = LiveHlsReader::new(source(), false, None, Arc::default(), |_| {}).unwrap();
        tokio::task::spawn_blocking(move || {
            assert!(reader.read(&mut [0]).is_err());
            assert_eq!(
                reader.failure().get(),
                Some(&PlaybackError::UnsupportedLiveDrm)
            );
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn drm_while_probing_survives_ffmpeg_error_translation() {
        let mut media = window(12, &["protected"], true);
        media.segments[0].encrypted = true;
        let source = Windows {
            manifests: [media].into(),
            downloads: VecDeque::new(),
        };
        let cancel = Arc::default();
        let reader = LiveHlsReader::new(source, false, None, Arc::clone(&cancel), |_| {}).unwrap();
        tokio::task::spawn_blocking(move || {
            assert!(matches!(
                crate::FfmpegDecoder::open_live(reader, cancel),
                Err(PlaybackError::UnsupportedLiveDrm)
            ));
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn unchanged_range_cannot_replace_a_newer_title() {
        let mut media = window(10, &["first", "second", "third"], false);
        for segment in &mut media.segments {
            segment.date_range = [("X-TITLE".into(), "Show".into())].into();
            segment.extinf_title = None;
        }
        media.segments[1].extinf_title = Some("Artist - Song".into());
        let source = Windows {
            manifests: [media].into(),
            downloads: [
                ("first", Ok(vec![1])),
                ("second", Ok(vec![2])),
                ("third", Ok(vec![3])),
            ]
            .into(),
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let mut reader = LiveHlsReader::new(source, false, None, Arc::default(), move |m| {
            tx.send(m.title).unwrap()
        })
        .unwrap();
        tokio::task::spawn_blocking(move || reader.read_to_end(&mut vec![]))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(rx.into_iter().collect::<Vec<_>>(), ["Show", "Song"]);
    }

    #[tokio::test]
    async fn cancellation_interrupts_an_unchanged_window_wait() {
        let mut empty = window(0, &[], true);
        empty.target_duration_secs = 60;
        let source = Windows {
            manifests: [empty].into(),
            downloads: VecDeque::new(),
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let mut reader = LiveHlsReader::new(source, false, None, cancel.clone(), |_| {}).unwrap();
        let task = tokio::task::spawn_blocking(move || reader.read(&mut [0]));
        tokio::time::sleep(Duration::from_millis(80)).await;
        cancel.store(true, Ordering::Release);
        let err = tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Interrupted);
    }

    #[tokio::test]
    async fn cmaf_init_once_then_real_ffmpeg_decode_across_refresh() {
        use crate::{AudioDecoder, FfmpegDecoder};
        let (init, mut fragments) = crate::decoder::tests::synthesize_alac_cmaf_fragments(2, 12);
        let mut windows = [
            window(30, &["first"], true),
            window(30, &["first", "second"], false),
        ];
        for w in &mut windows {
            for seg in &mut w.segments {
                seg.init_segment_uri = Some("init".into());
            }
        }
        let source = Windows {
            manifests: windows.into(),
            downloads: [
                ("init", Ok(init)),
                ("first", Ok(fragments.remove(0))),
                ("second", Ok(fragments.remove(0))),
            ]
            .into(),
        };
        let cancel = Arc::default();
        let reader = LiveHlsReader::new(source, false, None, Arc::clone(&cancel), |_| {}).unwrap();
        tokio::task::spawn_blocking(move || {
            let mut decoder = FfmpegDecoder::open_live(reader, cancel).unwrap();
            assert_eq!(decoder.info().duration_ms, 0);
            assert_eq!(decoder.info().sample_rate_hz, 44100);
            let mut frames = 0;
            while let Some(chunk) = decoder.read_next_chunk().unwrap() {
                assert!(chunk.samples_s32.iter().any(|s| *s != 0));
                frames += chunk.frames;
            }
            assert_eq!(frames, 2 * 12 * 4096);
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn leading_id3_and_adts_decode_through_non_seekable_avio() {
        use crate::{AudioDecoder, FfmpegDecoder};
        use ffmpeg_next::{
            ChannelLayout, Packet, codec, encoder, format::Sample, format::sample::Type, frame,
        };

        (*crate::FFMPEG_INIT).unwrap();
        let codec = encoder::find(codec::Id::AAC).unwrap();
        let mut encoder = codec::context::Context::new_with_codec(codec)
            .encoder()
            .audio()
            .unwrap();
        encoder.set_channel_layout(ChannelLayout::MONO);
        encoder.set_rate(44100);
        encoder.set_time_base((1, 44100));
        encoder.set_format(Sample::F32(Type::Planar));
        encoder.set_bit_rate(64000);
        let mut encoder = encoder.open_as(codec).unwrap();
        let size = encoder.frame_size() as usize;
        let mut segment = b"ID3\x04\0\0\0\0\0\x0eTIT2\0\0\0\x04\0\0\x03Air".to_vec();
        let mut packets = 0;
        for i in 0..=32 {
            if i == 32 {
                encoder.send_eof().unwrap();
            } else {
                let mut frame = frame::Audio::new(encoder.format(), size, encoder.channel_layout());
                frame.set_rate(44100);
                frame.set_pts(Some((i * size) as i64));
                for (j, sample) in frame.plane_mut::<f32>(0).iter_mut().enumerate() {
                    *sample = ((i * size + j) as f32 * 0.05).sin() * 0.1;
                }
                encoder.send_frame(&frame).unwrap();
            }
            let mut packet = Packet::empty();
            while encoder.receive_packet(&mut packet).is_ok() {
                // ADTS, AAC-LC, 44.1 kHz mono, no CRC.
                let len = packet.size() + 7;
                segment.extend_from_slice(&[
                    0xff,
                    0xf1,
                    0x50,
                    0x40 | (len >> 11) as u8,
                    (len >> 3) as u8,
                    ((len & 7) << 5) as u8 | 0x1f,
                    0xfc,
                ]);
                segment.extend_from_slice(packet.data().unwrap());
                packets += 1;
            }
        }
        assert!(packets >= 32);
        let source = Windows {
            manifests: [window(1, &["radio.aac"], false)].into(),
            downloads: [("radio.aac", Ok(segment))].into(),
        };
        let cancel = Arc::default();
        let (tx, rx) = std::sync::mpsc::channel();
        let reader = LiveHlsReader::new(source, false, None, Arc::clone(&cancel), move |m| {
            tx.send(m.title).unwrap()
        })
        .unwrap();
        tokio::task::spawn_blocking(move || {
            let mut decoder = FfmpegDecoder::open_live(reader, cancel).unwrap();
            assert_eq!(decoder.info().duration_ms, 0);
            assert_eq!(decoder.info().sample_rate_hz, 44100);
            let mut frames = 0;
            let mut audible = false;
            while let Some(chunk) = decoder.read_next_chunk().unwrap() {
                frames += chunk.frames;
                audible |= chunk.samples_s32.iter().any(|s| *s != 0);
            }
            assert_eq!(frames, packets * size);
            assert!(audible);
        })
        .await
        .unwrap();
        assert_eq!(rx.into_iter().collect::<Vec<_>>(), ["Air"]);
    }
}
