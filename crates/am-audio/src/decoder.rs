//! 统一基于 `ffmpeg-next 9.1.0` 的 `AudioDecoder` 实现。
//!
//! 强制约束：
//! - 统一使用 `input_from_stream_with_interrupt` 挂载 `Arc<AtomicBool>` 取消令牌；
//! - 自定义 `Read + Seek` 必须严格阻塞，绝不返回 `WouldBlock` / `TimedOut`。

use std::fs::File;
use std::io::{self, BufReader, ErrorKind, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use ffmpeg_next::codec::context::Context as CodecContext;
use ffmpeg_next::format::{self, context::StreamIo};
use ffmpeg_next::util::format::sample::{Sample, Type as SampleType};
use ffmpeg_next::{Packet, frame, media};

/// 音轨解码元数据。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioStreamInfo {
    pub codec_name: String,
    pub sample_rate_hz: u32,
    pub channels: u16,
    pub bit_depth: u8,
    pub duration_ms: u64,
    pub sample_format_name: String,
}

/// 解码输出的交错 `S32LE` PCM 块（低 16 位由 16-bit 左移扩位，24/32-bit 原位无损直传）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedPcmChunk {
    pub samples_s32: Vec<i32>,
    pub frames: usize,
    pub pts_ms: u64,
}

#[derive(Debug, thiserror::Error)]
pub enum DecoderError {
    #[error("文件或流 I/O 错误: {0}")]
    Io(#[from] io::Error),
    #[error("FFmpeg 解码/解复用错误: {0}")]
    Ffmpeg(#[from] ffmpeg_next::Error),
    #[error("未找到有效音频流")]
    NoAudioStream,
    #[error("不支持的采样格式: {0}")]
    UnsupportedSampleFormat(String),
    #[error("解码已被取消")]
    Cancelled,
}

/// 常规音频解码统一抽象（保留 Trait 边界，便于隔离测试与后续扩展）。
pub trait AudioDecoder: Send {
    fn info(&self) -> &AudioStreamInfo;
    fn read_next_chunk(&mut self) -> Result<Option<DecodedPcmChunk>, DecoderError>;
    fn seek_ms(&mut self, position_ms: u64) -> Result<(), DecoderError>;
}

/// 严格阻塞型读封装：绝不返回 `WouldBlock` / `TimedOut`（防止 `AVIOContext` 状态永久中毒）。
pub struct BlockingStreamAdapter<R: Read + Seek + Send + 'static> {
    inner: R,
    cancel: Arc<AtomicBool>,
}

impl<R: Read + Seek + Send + 'static> BlockingStreamAdapter<R> {
    pub fn new(inner: R, cancel: Arc<AtomicBool>) -> Self {
        Self { inner, cancel }
    }
}

impl<R: Read + Seek + Send + 'static> Read for BlockingStreamAdapter<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            if self.cancel.load(Ordering::Acquire) {
                return Err(io::Error::new(
                    ErrorKind::Interrupted,
                    "audio decoder cancelled",
                ));
            }
            match self.inner.read(buf) {
                Err(err) if err.kind() == ErrorKind::Interrupted => {
                    if self.cancel.load(Ordering::Acquire) {
                        return Err(err);
                    }
                    continue;
                }
                Err(err)
                    if err.kind() == ErrorKind::WouldBlock || err.kind() == ErrorKind::TimedOut =>
                {
                    // 防御性把底层误报的 WouldBlock/TimedOut 转为重试等待，绝不向 AVIOContext 暴露。
                    std::thread::yield_now();
                    continue;
                }
                other => return other,
            }
        }
    }
}

impl<R: Read + Seek + Send + 'static> Seek for BlockingStreamAdapter<R> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        if self.cancel.load(Ordering::Acquire) {
            return Err(io::Error::new(
                ErrorKind::Interrupted,
                "audio decoder cancelled",
            ));
        }
        self.inner.seek(pos)
    }
}

/// 基于 `ffmpeg-next 9.1.0` 的 `AudioDecoder` 实现。
pub struct FfmpegDecoder {
    input: format::context::Input,
    stream_index: usize,
    time_base_num: i64,
    time_base_den: i64,
    decoder: ffmpeg_next::codec::decoder::Audio,
    info: AudioStreamInfo,
    cancel: Arc<AtomicBool>,
    eof_sent: bool,
    last_pts_ms: u64,
}

impl FfmpegDecoder {
    /// 打开本地音频文件（经 `BlockingStreamAdapter` + `input_from_stream_with_interrupt` 统一管线）。
    pub fn open_file(path: &Path, cancel: Arc<AtomicBool>) -> Result<Self, DecoderError> {
        let file = File::open(path)?;
        let hint = path.file_name().and_then(|s| s.to_str());
        Self::open_reader(BufReader::with_capacity(64 * 1024, file), hint, cancel)
    }

    /// 打开任意 `Read + Seek` 阻塞流（M1a 本地文件与 M1b 解密内存流共用同一入口）。
    pub fn open_reader<R: Read + Seek + Send + 'static>(
        reader: R,
        filename_hint: Option<&str>,
        cancel: Arc<AtomicBool>,
    ) -> Result<Self, DecoderError> {
        ffmpeg_next::init()?;

        let adapter = BlockingStreamAdapter::new(reader, Arc::clone(&cancel));
        let stream_io = StreamIo::from_read_seek(adapter)?;
        let cancel_cb = Arc::clone(&cancel);
        let input =
            format::input_from_stream_with_interrupt(stream_io, filename_hint, None, move || {
                cancel_cb.load(Ordering::Acquire)
            })
            .map_err(|e| map_ffmpeg_err(e, &cancel))?;
        if cancel.load(Ordering::Acquire) {
            return Err(DecoderError::Cancelled);
        }

        let stream = input
            .streams()
            .best(media::Type::Audio)
            .ok_or(DecoderError::NoAudioStream)?;
        let stream_index = stream.index();
        let time_base = stream.time_base();
        let raw_duration = stream.duration();
        let codec_ctx = CodecContext::from_parameters(stream.parameters())
            .map_err(|e| map_ffmpeg_err(e, &cancel))?;
        let decoder = codec_ctx
            .decoder()
            .audio()
            .map_err(|e| map_ffmpeg_err(e, &cancel))?;

        let sample_rate_hz = decoder.rate();
        let channels = decoder.channels();
        let sample_format = decoder.format();
        let bit_depth = infer_bit_depth(&decoder, sample_format);
        let codec_name = decoder
            .codec()
            .map(|c| c.name().to_string())
            .unwrap_or_else(|| "unknown".to_string());

        let duration_ms = if raw_duration > 0 && time_base.denominator() > 0 {
            ((raw_duration as i128) * (time_base.numerator() as i128) * 1_000
                / (time_base.denominator() as i128))
                .max(0) as u64
        } else if input.duration() > 0 {
            (input.duration() as u64) / 1_000
        } else {
            0
        };

        let info = AudioStreamInfo {
            codec_name,
            sample_rate_hz,
            channels,
            bit_depth,
            duration_ms,
            sample_format_name: sample_format.name().to_string(),
        };

        Ok(Self {
            input,
            stream_index,
            time_base_num: time_base.numerator() as i64,
            time_base_den: time_base.denominator() as i64,
            decoder,
            info,
            cancel,
            eof_sent: false,
            last_pts_ms: 0,
        })
    }

    fn receive_decoded_frame(&mut self) -> Result<Option<DecodedPcmChunk>, DecoderError> {
        let mut audio_frame = frame::Audio::empty();
        match self.decoder.receive_frame(&mut audio_frame) {
            Ok(()) => {
                let pts_ms = audio_frame
                    .pts()
                    .and_then(|pts| {
                        if self.time_base_den > 0 && pts >= 0 {
                            Some(
                                ((pts as i128) * self.time_base_num as i128 * 1_000
                                    / self.time_base_den as i128)
                                    .max(0) as u64,
                            )
                        } else {
                            None
                        }
                    })
                    .unwrap_or(self.last_pts_ms);

                let frames = audio_frame.samples();
                let frame_dur_ms = if self.info.sample_rate_hz > 0 {
                    (frames as u64) * 1_000 / (self.info.sample_rate_hz as u64)
                } else {
                    0
                };
                self.last_pts_ms = pts_ms.saturating_add(frame_dur_ms);

                let samples_s32 = convert_frame_to_interleaved_s32(&audio_frame)?;
                Ok(Some(DecodedPcmChunk {
                    samples_s32,
                    frames,
                    pts_ms,
                }))
            }
            Err(ffmpeg_next::Error::Other { errno })
                if errno == ffmpeg_next::util::error::EAGAIN =>
            {
                Ok(None)
            }
            Err(ffmpeg_next::Error::Eof) => Ok(None),
            Err(err) => Err(map_ffmpeg_err(err, &self.cancel)),
        }
    }
}

impl AudioDecoder for FfmpegDecoder {
    fn info(&self) -> &AudioStreamInfo {
        &self.info
    }

    fn read_next_chunk(&mut self) -> Result<Option<DecodedPcmChunk>, DecoderError> {
        loop {
            if self.cancel.load(Ordering::Acquire) {
                return Err(DecoderError::Cancelled);
            }

            if let Some(chunk) = self.receive_decoded_frame()? {
                return Ok(Some(chunk));
            }

            if self.eof_sent {
                return Ok(None);
            }

            let mut packet = Packet::empty();
            match packet.read(&mut self.input) {
                Ok(()) => {
                    if packet.stream() != self.stream_index {
                        continue;
                    }
                    self.decoder
                        .send_packet(&packet)
                        .map_err(|e| map_ffmpeg_err(e, &self.cancel))?;
                }
                Err(ffmpeg_next::Error::Eof) => {
                    self.decoder
                        .send_eof()
                        .map_err(|e| map_ffmpeg_err(e, &self.cancel))?;
                    self.eof_sent = true;
                }
                Err(err) => return Err(map_ffmpeg_err(err, &self.cancel)),
            }
        }
    }

    fn seek_ms(&mut self, position_ms: u64) -> Result<(), DecoderError> {
        if self.cancel.load(Ordering::Acquire) {
            return Err(DecoderError::Cancelled);
        }
        let target_ts = if self.time_base_num > 0 && self.time_base_den > 0 {
            ((position_ms as i128) * (self.time_base_den as i128)
                / (1_000 * self.time_base_num as i128)) as i64
        } else {
            (position_ms as i64).saturating_mul(1_000)
        };
        let stream_idx = self.stream_index as i32;
        // 统一使用 avformat_seek_file 精准定位到目标流时间戳前最近关键帧。
        let rc = unsafe {
            ffmpeg_next::ffi::avformat_seek_file(
                self.input.as_mut_ptr(),
                stream_idx,
                i64::MIN,
                target_ts,
                target_ts,
                0,
            )
        };
        if rc < 0 {
            return Err(map_ffmpeg_err(ffmpeg_next::Error::from(rc), &self.cancel));
        }
        self.decoder.flush();
        self.eof_sent = false;
        self.last_pts_ms = position_ms;
        Ok(())
    }
}

fn map_ffmpeg_err(err: ffmpeg_next::Error, cancel: &AtomicBool) -> DecoderError {
    if cancel.load(Ordering::Acquire) || matches!(err, ffmpeg_next::Error::Exit) {
        DecoderError::Cancelled
    } else {
        DecoderError::Ffmpeg(err)
    }
}

fn infer_bit_depth(decoder: &ffmpeg_next::codec::decoder::Audio, sample: Sample) -> u8 {
    let raw_bits = unsafe { (*decoder.as_ptr()).bits_per_raw_sample };
    if raw_bits > 0 && raw_bits <= 32 {
        return raw_bits as u8;
    }
    match sample {
        Sample::U8(_) => 8,
        Sample::I16(_) => 16,
        Sample::I32(_) | Sample::F32(_) => 24,
        Sample::I64(_) | Sample::F64(_) => 32,
        _ => 16,
    }
}

fn convert_frame_to_interleaved_s32(frame: &frame::Audio) -> Result<Vec<i32>, DecoderError> {
    let channels = frame.channels() as usize;
    let frames = frame.samples();
    if channels == 0 || frames == 0 {
        return Ok(Vec::new());
    }

    let total = frames * channels;
    let mut out = vec![0i32; total];

    match frame.format() {
        Sample::I16(SampleType::Packed) => {
            let src = frame.plane::<i16>(0);
            for (dst, &s) in out.iter_mut().zip(src.iter().take(total)) {
                *dst = (s as i32) << 16;
            }
        }
        Sample::I16(SampleType::Planar) => {
            for ch in 0..channels {
                let plane = frame.plane::<i16>(ch);
                for (i, &s) in plane.iter().take(frames).enumerate() {
                    out[i * channels + ch] = (s as i32) << 16;
                }
            }
        }
        Sample::I32(SampleType::Packed) => {
            let src = frame.plane::<i32>(0);
            out.copy_from_slice(&src[..total.min(src.len())]);
        }
        Sample::I32(SampleType::Planar) => {
            for ch in 0..channels {
                let plane = frame.plane::<i32>(ch);
                for (i, &s) in plane.iter().take(frames).enumerate() {
                    out[i * channels + ch] = s;
                }
            }
        }
        Sample::F32(SampleType::Packed) => {
            let src = frame.plane::<f32>(0);
            for (dst, &s) in out.iter_mut().zip(src.iter().take(total)) {
                *dst = f32_to_i32(s);
            }
        }
        Sample::F32(SampleType::Planar) => {
            for ch in 0..channels {
                let plane = frame.plane::<f32>(ch);
                for (i, &s) in plane.iter().take(frames).enumerate() {
                    out[i * channels + ch] = f32_to_i32(s);
                }
            }
        }
        Sample::U8(SampleType::Packed) => {
            let src = frame.plane::<u8>(0);
            for (dst, &s) in out.iter_mut().zip(src.iter().take(total)) {
                *dst = ((s as i32) - 128) << 24;
            }
        }
        Sample::U8(SampleType::Planar) => {
            for ch in 0..channels {
                let plane = frame.plane::<u8>(ch);
                for (i, &s) in plane.iter().take(frames).enumerate() {
                    out[i * channels + ch] = ((s as i32) - 128) << 24;
                }
            }
        }
        other => {
            return Err(DecoderError::UnsupportedSampleFormat(
                other.name().to_string(),
            ));
        }
    }

    Ok(out)
}

#[inline]
fn f32_to_i32(sample: f32) -> i32 {
    let clamped = sample.clamp(-1.0, 1.0);
    (clamped * (i32::MAX as f32)) as i32
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    /// 在代码中离线合成标准 PCM WAV 测试夹具（无需外部二进制资源文件）。
    fn synthesize_wav_pcm(
        sample_rate: u32,
        channels: u16,
        bits_per_sample: u16,
        frames: usize,
    ) -> Vec<u8> {
        let block_align = channels * (bits_per_sample / 8);
        let byte_rate = sample_rate * (block_align as u32);
        let data_bytes = (frames as u32) * (block_align as u32);
        let riff_size = 36 + data_bytes;

        let mut buf = Vec::with_capacity((44 + data_bytes) as usize);
        buf.extend_from_slice(b"RIFF");
        buf.extend_from_slice(&riff_size.to_le_bytes());
        buf.extend_from_slice(b"WAVE");
        buf.extend_from_slice(b"fmt ");
        buf.extend_from_slice(&16u32.to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes()); // PCM
        buf.extend_from_slice(&channels.to_le_bytes());
        buf.extend_from_slice(&sample_rate.to_le_bytes());
        buf.extend_from_slice(&byte_rate.to_le_bytes());
        buf.extend_from_slice(&block_align.to_le_bytes());
        buf.extend_from_slice(&bits_per_sample.to_le_bytes());
        buf.extend_from_slice(b"data");
        buf.extend_from_slice(&data_bytes.to_le_bytes());

        for i in 0..frames {
            let phase = (2.0 * std::f64::consts::PI * 440.0 * (i as f64)) / (sample_rate as f64);
            let s = phase.sin();
            for _ in 0..channels {
                match bits_per_sample {
                    16 => {
                        let v = (s * 16_000.0) as i16;
                        buf.extend_from_slice(&v.to_le_bytes());
                    }
                    24 => {
                        let v = (s * 4_000_000.0) as i32;
                        let bytes = v.to_le_bytes();
                        buf.extend_from_slice(&bytes[..3]);
                    }
                    _ => unreachable!(),
                }
            }
        }
        buf
    }

    #[test]
    fn ffmpeg_decoder_decodes_synthesized_96khz_24bit_and_seeks() {
        let wav = synthesize_wav_pcm(96_000, 2, 24, 96_000); // 1.0 s
        let cancel = Arc::new(AtomicBool::new(false));
        let mut dec = FfmpegDecoder::open_reader(Cursor::new(wav), Some("test_96k.wav"), cancel)
            .expect("open synthesized 96k wav");

        assert_eq!(dec.info().sample_rate_hz, 96_000);
        assert_eq!(dec.info().channels, 2);
        assert_eq!(dec.info().bit_depth, 24);

        let mut total_frames = 0usize;
        while let Some(chunk) = dec.read_next_chunk().expect("decode chunk") {
            assert_eq!(chunk.samples_s32.len(), chunk.frames * 2);
            total_frames += chunk.frames;
        }
        assert_eq!(total_frames, 96_000);

        dec.seek_ms(500).expect("seek to 500ms");
        let after_seek = dec
            .read_next_chunk()
            .expect("chunk after seek")
            .expect("some chunk");
        assert!(after_seek.pts_ms >= 450);
    }

    #[test]
    fn cancel_token_interrupts_blocking_reader_immediately() {
        struct SlowBlockingReader {
            header: Vec<u8>,
            pos: usize,
        }
        impl Read for SlowBlockingReader {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                if self.pos < self.header.len() {
                    let n = (self.header.len() - self.pos).min(buf.len());
                    buf[..n].copy_from_slice(&self.header[self.pos..self.pos + n]);
                    self.pos += n;
                    return Ok(n);
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
                Err(io::Error::from(ErrorKind::Interrupted))
            }
        }
        impl Seek for SlowBlockingReader {
            fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
                match pos {
                    SeekFrom::Start(p) => {
                        self.pos = p as usize;
                        Ok(self.pos as u64)
                    }
                    _ => Err(io::Error::from(ErrorKind::Unsupported)),
                }
            }
        }

        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_trigger = Arc::clone(&cancel);
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(40));
            cancel_trigger.store(true, Ordering::Release);
        });

        let wav_partial = synthesize_wav_pcm(48_000, 2, 16, 48_000)[..44].to_vec();
        let res = FfmpegDecoder::open_reader(
            SlowBlockingReader {
                header: wav_partial,
                pos: 0,
            },
            Some("slow.wav"),
            cancel,
        );
        assert!(matches!(res, Err(DecoderError::Cancelled)));
    }

    #[test]
    fn cancel_token_interrupts_mid_stream_read_chunk() {
        struct MidStreamStallReader {
            data: Vec<u8>,
            pos: usize,
            stall_after: usize,
            stall_enabled: Arc<AtomicBool>,
        }
        impl Read for MidStreamStallReader {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                if self.stall_enabled.load(Ordering::Acquire) && self.pos >= self.stall_after {
                    std::thread::sleep(std::time::Duration::from_millis(15));
                    return Err(io::Error::from(ErrorKind::Interrupted));
                }
                if self.pos >= self.data.len() {
                    return Ok(0);
                }
                let limit = if self.stall_enabled.load(Ordering::Acquire) {
                    self.stall_after.min(self.data.len())
                } else {
                    self.data.len()
                };
                if self.pos >= limit {
                    std::thread::sleep(std::time::Duration::from_millis(15));
                    return Err(io::Error::from(ErrorKind::Interrupted));
                }
                let n = (limit - self.pos).min(buf.len());
                buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
                self.pos += n;
                Ok(n)
            }
        }
        impl Seek for MidStreamStallReader {
            fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
                match pos {
                    SeekFrom::Start(p) => {
                        self.pos = p as usize;
                        Ok(self.pos as u64)
                    }
                    SeekFrom::End(offset) => {
                        let next = (self.data.len() as i64 + offset).max(0) as usize;
                        self.pos = next;
                        Ok(self.pos as u64)
                    }
                    SeekFrom::Current(offset) => {
                        let next = (self.pos as i64 + offset).max(0) as usize;
                        self.pos = next;
                        Ok(self.pos as u64)
                    }
                }
            }
        }

        let wav = synthesize_wav_pcm(48_000, 2, 16, 48_000);
        let cancel = Arc::new(AtomicBool::new(false));
        let stall_enabled = Arc::new(AtomicBool::new(false));
        let mut dec = FfmpegDecoder::open_reader(
            MidStreamStallReader {
                data: wav,
                pos: 0,
                stall_after: 64 * 1024,
                stall_enabled: Arc::clone(&stall_enabled),
            },
            Some("mid_stall.wav"),
            Arc::clone(&cancel),
        )
        .expect("open wav");

        // 寻址到 500ms（约 96KB 位置）并开启阻塞，模拟在线流拖拽等待
        dec.seek_ms(500).expect("seek");
        stall_enabled.store(true, Ordering::Release);

        let cancel_trigger = Arc::clone(&cancel);
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(45));
            cancel_trigger.store(true, Ordering::Release);
        });

        let mut hit_cancelled = false;
        for _ in 0..64 {
            match dec.read_next_chunk() {
                Ok(Some(_)) => continue,
                Ok(None) => break,
                Err(DecoderError::Cancelled) => {
                    hit_cancelled = true;
                    break;
                }
                Err(e) => panic!("unexpected error: {e}"),
            }
        }
        assert!(hit_cancelled);
    }
}
