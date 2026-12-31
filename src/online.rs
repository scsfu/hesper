//! Shared boundary between online plans and the blocking audio worker.
use std::sync::{Arc, atomic::AtomicBool};

use am_audio::{AudioDecoder, DecoderTrackSource, FfmpegDecoder};
use am_core::{PlaybackError, backend::PlaybackInput};

pub fn open(
    input: PlaybackInput,
    cancel: Arc<AtomicBool>,
) -> Result<Box<dyn AudioDecoder>, PlaybackError> {
    let reader = (input.open)(cancel.clone())?;
    Ok(Box::new(FfmpegDecoder::open_reader(
        reader,
        Some("stream.m4a"),
        cancel,
    )?))
}

pub fn source(
    track_id: String,
    title: String,
    artist: String,
    album: String,
    input: PlaybackInput,
) -> DecoderTrackSource {
    DecoderTrackSource {
        track_id,
        title,
        artist,
        album,
        start_pts_ms: input.start_pts_ms,
        post_open_seek_ms: input.post_open_seek_ms,
        open_decoder: Box::new(move |cancel| open(input, cancel)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn opens_real_pcm_with_original_cancel_token_and_absolute_timing() {
        // One millisecond of mono 48 kHz, signed 16-bit little-endian.
        let mut wav = b"RIFF\x84\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x80\xbb\0\0\0\x77\x01\0\x02\0\x10\0data\x60\0\0\0".to_vec();
        for sample in 1_i16..=48 {
            wav.extend_from_slice(&sample.to_le_bytes());
        }
        let token = Arc::new(AtomicBool::new(false));
        let expected = token.clone();
        let input = PlaybackInput::new(
            4000,
            4500,
            Box::new(move |cancel| {
                assert!(Arc::ptr_eq(&cancel, &expected));
                Ok(Box::new(Cursor::new(wav)))
            }),
        );
        let source = source(
            "local".into(),
            "test".into(),
            String::new(),
            String::new(),
            input,
        );
        assert_eq!(source.start_pts_ms, 4000);
        assert_eq!(source.post_open_seek_ms, Some(4500));
        let mut decoder = (source.open_decoder)(token.clone()).unwrap();
        assert_eq!(decoder.info().sample_rate_hz, 48_000);
        assert!(!decoder.info().is_eac3_codec());
        let chunk = decoder.read_next_chunk().unwrap().unwrap();
        assert_eq!(
            chunk.samples_s32,
            (1..=48).map(|v| v << 16).collect::<Vec<_>>()
        );
        token.store(true, std::sync::atomic::Ordering::Release);
        assert!(matches!(
            decoder.read_next_chunk(),
            Err(am_audio::DecoderError::Cancelled)
        ));
    }
}
