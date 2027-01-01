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
use std::time::Instant;

use ffmpeg_next::codec::context::Context as CodecContext;
use ffmpeg_next::format::{self, context::StreamIo};
use ffmpeg_next::util::format::sample::{Sample, Type as SampleType};
use ffmpeg_next::{Dictionary, Packet, frame, media};

/// MP4/CMAF 在线流首帧低延迟探测预算（避免默认 5 MB / 5s 过度探测拖慢切歌与 Seek）。
const MP4_PROBE_SIZE_BYTES: &str = "262144";
const MP4_ANALYZE_DURATION_US: &str = "250000";
/// 本地 FLAC/WAV/通用容器探测预算（保留足够余量兼容内嵌封面图，同时较默认 5 MB / 5s 大幅收敛）。
const GENERIC_PROBE_SIZE_BYTES: &str = "1048576";
const GENERIC_ANALYZE_DURATION_US: &str = "500000";
/// 流式 fMP4 片段内按包快进的最大安全包数上限（防止异常时间戳导致跨多片扫描）。
const MAX_INTRA_FRAGMENT_SKIP_PACKETS: usize = 2_048;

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

impl AudioStreamInfo {
    /// 判断当前音频流是否为 E-AC-3 / Dolby Atmos 码流（严格区分于 ALAC/FLAC/AAC）。
    pub fn is_eac3_codec(&self) -> bool {
        let lower = self.codec_name.to_ascii_lowercase();
        lower == "eac3" || lower.contains("ec-3") || lower.contains("eac3")
    }
}

/// M3：未经过 FFmpeg 软解的原始解复用音频包（用于 E-AC-3 JOC 喂入 `orender` 或 HDMI IEC 61937 直通封装）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncodedAudioPacket {
    pub data: Vec<u8>,
    pub pts_ms: u64,
    pub duration_ms: u64,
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
    #[error(transparent)]
    Live(am_core::PlaybackError),
    #[error("解码已被取消")]
    Cancelled,
}

impl From<DecoderError> for am_core::PlaybackError {
    fn from(err: DecoderError) -> Self {
        match err {
            DecoderError::Live(cause) => cause,
            other => Self::AudioFailure(other.to_string()),
        }
    }
}

/// 常规音频解码统一抽象（保留 Trait 边界，便于隔离测试与后续扩展）。
pub trait AudioDecoder: Send {
    fn info(&self) -> &AudioStreamInfo;
    fn read_next_chunk(&mut self) -> Result<Option<DecodedPcmChunk>, DecoderError>;
    fn seek_ms(&mut self, position_ms: u64) -> Result<(), DecoderError>;
    /// M3 可选能力：按包零软解读取原始音频帧（默认返回 `Ok(None)`，兼容常规测试桩）。
    fn read_next_encoded_packet(&mut self) -> Result<Option<EncodedAudioPacket>, DecoderError> {
        Ok(None)
    }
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
    is_random_access: bool,
    live_failure: Option<Arc<std::sync::OnceLock<am_core::PlaybackError>>>,
    eof_sent: bool,
    last_pts_ms: u64,
    pending_packet: Option<Packet>,
}

fn build_probe_options(filename_hint: Option<&str>) -> Dictionary<'static> {
    let is_mp4_family = filename_hint.is_some_and(|name| {
        let lower = name.to_ascii_lowercase();
        lower.ends_with(".m4a")
            || lower.ends_with(".mp4")
            || lower.ends_with(".m4v")
            || lower.ends_with(".mov")
            || lower.ends_with(".aac")
    });
    let mut opts = Dictionary::new();
    if is_mp4_family {
        opts.set("probesize", MP4_PROBE_SIZE_BYTES);
        opts.set("analyzeduration", MP4_ANALYZE_DURATION_US);
    } else {
        opts.set("probesize", GENERIC_PROBE_SIZE_BYTES);
        opts.set("analyzeduration", GENERIC_ANALYZE_DURATION_US);
    }
    opts.set("fpsprobesize", "0");
    opts
}

impl FfmpegDecoder {
    /// 打开本地音频文件（经 `BlockingStreamAdapter` + `input_from_stream_with_interrupt` 统一管线）。
    pub fn open_file(path: &Path, cancel: Arc<AtomicBool>) -> Result<Self, DecoderError> {
        let file = File::open(path)?;
        let hint = path.file_name().and_then(|s| s.to_str());
        Self::open_reader(BufReader::with_capacity(64 * 1024, file), hint, cancel)
    }

    /// Preserve the original AVIO error even if probing reports a generic
    /// format error or succeeds with a partial stream.
    pub fn open_live<S: crate::LiveHlsSource + 'static>(
        reader: crate::LiveHlsReader<S>,
        cancel: Arc<AtomicBool>,
    ) -> Result<Self, am_core::PlaybackError> {
        let failure = reader.failure();
        let opened = Self::open_reader(reader, None, cancel);
        if let Some(err) = failure.get() {
            return Err(err.clone());
        }
        let mut decoder = opened?;
        decoder.info.duration_ms = 0;
        decoder.live_failure = Some(failure);
        Ok(decoder)
    }

    /// 打开由外部提供的直播 Read + Seek 流，并将其时长标记为未知。
    pub fn open_live_reader<R: Read + Seek + Send + 'static>(
        reader: R,
        cancel: Arc<AtomicBool>,
    ) -> Result<Self, DecoderError> {
        let mut decoder = Self::open_reader(reader, None, cancel)?;
        decoder.info.duration_ms = 0;
        Ok(decoder)
    }

    /// 打开任意 `Read + Seek` 阻塞流（M1a 本地文件与 M1b 解密内存流共用同一入口）。
    pub fn open_reader<R: Read + Seek + Send + 'static>(
        mut reader: R,
        filename_hint: Option<&str>,
        cancel: Arc<AtomicBool>,
    ) -> Result<Self, DecoderError> {
        let t_open = Instant::now();
        if cancel.load(Ordering::Acquire) {
            return Err(DecoderError::Cancelled);
        }
        (*crate::FFMPEG_INIT)?;

        // 探测底层流是否支持已知总长随机寻址：
        // - 本地文件 / 内存试听流支持 `SeekFrom::End(0)` -> 走 `StreamIo::from_read_seek`（O(1) 全文件寻址）；
        // - 在线分片流（如 `OnlineFragmentReader`）返回 `Unsupported` -> 必须走 `StreamIo::from_read`，
        //   使 FFmpeg `mov` demuxer 看到 `pb->seekable == 0`，避免 `mov_read_header` 在打开时循环扫到 EOF 拉光整首剩余分片！
        let is_random_access = match reader.stream_position() {
            Ok(cur) => match reader.seek(SeekFrom::End(0)) {
                Ok(_) => {
                    let _ = reader.seek(SeekFrom::Start(cur));
                    true
                }
                Err(e) if e.kind() == ErrorKind::Unsupported => false,
                Err(_) => {
                    let _ = reader.seek(SeekFrom::Start(cur));
                    true
                }
            },
            Err(_) => false,
        };
        if cancel.load(Ordering::Acquire) {
            return Err(DecoderError::Cancelled);
        }

        let adapter = BlockingStreamAdapter::new(reader, Arc::clone(&cancel));
        let stream_io = if is_random_access {
            StreamIo::from_read_seek(adapter)?
        } else {
            StreamIo::from_read(adapter)?
        };
        let cancel_cb = Arc::clone(&cancel);
        let probe_opts = build_probe_options(filename_hint);
        let input = format::input_from_stream_with_interrupt(
            stream_io,
            filename_hint,
            Some(probe_opts),
            move || cancel_cb.load(Ordering::Acquire),
        )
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

        tracing::debug!(
            codec = %info.codec_name,
            sample_rate_hz = info.sample_rate_hz,
            bit_depth = info.bit_depth,
            channels = info.channels,
            t5_ffmpeg_open_ms = t_open.elapsed().as_millis() as u64,
            "[timing] FfmpegDecoder::open_reader ready"
        );

        Ok(Self {
            input,
            stream_index,
            time_base_num: time_base.numerator() as i64,
            time_base_den: time_base.denominator() as i64,
            decoder,
            info,
            cancel,
            is_random_access,
            live_failure: None,
            eof_sent: false,
            last_pts_ms: 0,
            pending_packet: None,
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

    /// AVIO may translate a live segment failure into EOF or a generic I/O
    /// error. Check the reader's original cause before interpreting either.
    fn read_packet(&mut self) -> Result<Option<Packet>, DecoderError> {
        if let Some(packet) = self.pending_packet.take() {
            return Ok(Some(packet));
        }
        let mut packet = Packet::empty();
        let result = packet.read(&mut self.input);
        if let Some(err) = self.live_failure.as_ref().and_then(|failure| failure.get()) {
            return Err(DecoderError::Live(err.clone()));
        }
        match result {
            Ok(()) => Ok(Some(packet)),
            Err(ffmpeg_next::Error::Eof) => Ok(None),
            Err(err) => Err(map_ffmpeg_err(err, &self.cancel)),
        }
    }

    /// M3：按包零软解读取原始解复用音频帧（保留 `pending_packet` 与取消令牌语义）。
    pub fn read_next_encoded_packet(&mut self) -> Result<Option<EncodedAudioPacket>, DecoderError> {
        loop {
            if self.cancel.load(Ordering::Acquire) {
                return Err(DecoderError::Cancelled);
            }

            let Some(packet) = self.read_packet()? else {
                return Ok(None);
            };

            if packet.stream() != self.stream_index {
                continue;
            }
            let Some(raw) = packet.data() else {
                continue;
            };
            if raw.is_empty() {
                continue;
            }

            let pts_ms = packet
                .pts()
                .or_else(|| packet.dts())
                .and_then(|ts| {
                    if self.time_base_num > 0 && self.time_base_den > 0 {
                        let ms = (ts as i128) * (self.time_base_num as i128) * 1_000
                            / (self.time_base_den as i128);
                        u64::try_from(ms.max(0)).ok()
                    } else {
                        None
                    }
                })
                .unwrap_or(self.last_pts_ms);
            let duration_ms = if self.time_base_num > 0 && self.time_base_den > 0 {
                let dur = packet.duration().max(0) as i128;
                let ms = dur * (self.time_base_num as i128) * 1_000 / (self.time_base_den as i128);
                u64::try_from(ms.max(0)).unwrap_or(0)
            } else {
                0
            };
            self.last_pts_ms = pts_ms.saturating_add(duration_ms);

            return Ok(Some(EncodedAudioPacket {
                data: raw.to_vec(),
                pts_ms,
                duration_ms,
            }));
        }
    }
}

impl AudioDecoder for FfmpegDecoder {
    fn info(&self) -> &AudioStreamInfo {
        &self.info
    }

    fn read_next_encoded_packet(&mut self) -> Result<Option<EncodedAudioPacket>, DecoderError> {
        FfmpegDecoder::read_next_encoded_packet(self)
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

            match self.read_packet()? {
                Some(packet) => {
                    if packet.stream() != self.stream_index {
                        continue;
                    }
                    self.decoder
                        .send_packet(&packet)
                        .map_err(|e| map_ffmpeg_err(e, &self.cancel))?;
                }
                None => {
                    self.decoder
                        .send_eof()
                        .map_err(|e| map_ffmpeg_err(e, &self.cancel))?;
                    self.eof_sent = true;
                }
            }
        }
    }

    fn seek_ms(&mut self, position_ms: u64) -> Result<(), DecoderError> {
        if self.cancel.load(Ordering::Acquire) {
            return Err(DecoderError::Cancelled);
        }
        self.pending_packet = None;
        let target_ts = if self.time_base_num > 0 && self.time_base_den > 0 {
            ((position_ms as i128) * (self.time_base_den as i128)
                / (1_000 * self.time_base_num as i128)) as i64
        } else {
            (position_ms as i64).saturating_mul(1_000)
        };
        let stream_idx = self.stream_index as i32;

        // 流式 fMP4（StreamIo::from_read，pb->seekable == 0）绝不调用 avformat_seek_file：
        // 避免冲刷 avformat_find_stream_info 探测包缓冲或将 mov 索引回退到 AVIO 32KiB 窗口之前。
        // 直接在当前已定位的分片内做零解码包级前跳即可稳定命中目标包。
        if !self.is_random_access {
            self.decoder.flush();
            self.eof_sent = false;
            self.last_pts_ms = position_ms;
            let mut skipped_packets = 0usize;
            while skipped_packets < MAX_INTRA_FRAGMENT_SKIP_PACKETS {
                if self.cancel.load(Ordering::Acquire) {
                    return Err(DecoderError::Cancelled);
                }
                let mut packet = Packet::empty();
                match packet.read(&mut self.input) {
                    Ok(()) => {
                        if packet.stream() != self.stream_index {
                            continue;
                        }
                        let pkt_ts = packet.pts().or_else(|| packet.dts());
                        let pkt_end = pkt_ts.map(|t| t.saturating_add(packet.duration().max(0)));
                        if let Some(end_ts) = pkt_end
                            && end_ts <= target_ts
                        {
                            skipped_packets += 1;
                            continue;
                        }
                        self.pending_packet = Some(packet);
                        return Ok(());
                    }
                    Err(ffmpeg_next::Error::Eof) => {
                        self.eof_sent = true;
                        return Ok(());
                    }
                    Err(err) => return Err(map_ffmpeg_err(err, &self.cancel)),
                }
            }
            return Ok(());
        }

        // 随机寻址流（本地文件 / 试听内存流）：
        // 1. 优先使用 avformat_seek_file + AVSEEK_FLAG_BACKWARD 精准定位到目标时间戳前最近关键帧。
        let mut rc = unsafe {
            ffmpeg_next::ffi::avformat_seek_file(
                self.input.as_mut_ptr(),
                stream_idx,
                i64::MIN,
                target_ts,
                target_ts,
                ffmpeg_next::ffi::AVSEEK_FLAG_BACKWARD,
            )
        };
        // 2. 若目标时间戳略早于首包 start_time（如 0ms / #EXTINF 舍入误差），放宽 max_ts 接受首包。
        if rc < 0 && !self.cancel.load(Ordering::Acquire) {
            rc = unsafe {
                ffmpeg_next::ffi::avformat_seek_file(
                    self.input.as_mut_ptr(),
                    stream_idx,
                    i64::MIN,
                    target_ts,
                    i64::MAX,
                    0,
                )
            };
        }
        // 3. 兼容仅实现旧 read_seek 的解复用器：回退 av_seek_frame + AVSEEK_FLAG_BACKWARD。
        if rc < 0 && !self.cancel.load(Ordering::Acquire) {
            rc = unsafe {
                ffmpeg_next::ffi::av_seek_frame(
                    self.input.as_mut_ptr(),
                    stream_idx,
                    target_ts,
                    ffmpeg_next::ffi::AVSEEK_FLAG_BACKWARD,
                )
            };
        }
        if rc < 0 {
            if self.cancel.load(Ordering::Acquire) {
                return Err(DecoderError::Cancelled);
            }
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
pub(crate) mod tests {
    use super::*;
    use std::io::Cursor;

    /// 在代码中离线合成标准 PCM WAV 测试夹具（无需外部二进制资源文件）。
    pub(crate) fn synthesize_wav_pcm(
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

    /// 离线纯 Rust 合成真实的 ALAC 16bit/44.1kHz CMAF 分片 MP4（`init` + 多段 `moof/mdat`），
    /// 用于端到端验证流式 fMP4（`SeekFrom::End -> Unsupported`）打开与片段内精细 Seek 绝不拉取多余分片。
    pub(crate) fn synthesize_alac_cmaf_fragments(
        num_fragments: usize,
        packets_per_fragment: usize,
    ) -> (Vec<u8>, Vec<Vec<u8>>) {
        fn mk_box(kind: [u8; 4], payload: &[u8]) -> Vec<u8> {
            let mut out = Vec::with_capacity(8 + payload.len());
            out.extend_from_slice(&((8 + payload.len()) as u32).to_be_bytes());
            out.extend_from_slice(&kind);
            out.extend_from_slice(payload);
            out
        }

        // 构造一个合法的 ALAC 无压缩立体声帧（4096 samples, 16-bit, 44.1kHz）
        fn mk_alac_verbatim_packet(freq_hz: f64, base_sample: usize) -> Vec<u8> {
            const FRAME_SAMPLES: usize = 4_096;
            struct BitWriter {
                buf: Vec<u8>,
                acc: u64,
                bits: u32,
            }
            impl BitWriter {
                fn push(&mut self, val: u64, nbits: u32) {
                    self.acc = (self.acc << nbits) | (val & ((1u64 << nbits) - 1));
                    self.bits += nbits;
                    while self.bits >= 8 {
                        self.bits -= 8;
                        self.buf.push((self.acc >> self.bits) as u8);
                    }
                }
                fn finish(mut self) -> Vec<u8> {
                    if self.bits > 0 {
                        self.buf.push((self.acc << (8 - self.bits)) as u8);
                    }
                    self.buf
                }
            }
            let mut bw = BitWriter {
                buf: Vec::with_capacity(FRAME_SAMPLES * 4 + 8),
                acc: 0,
                bits: 0,
            };
            bw.push(1, 3); // ID_CPE (stereo)
            bw.push(0, 4); // element_instance_tag
            bw.push(0, 12); // unused
            bw.push(0, 1); // has_size = 0 -> frameLength (4096)
            bw.push(0, 2); // unused_extra_bits = 0
            bw.push(1, 1); // uncompressed = 1
            for i in 0..FRAME_SAMPLES {
                let t = (base_sample + i) as f64 / 44_100.0;
                let s = (2.0 * std::f64::consts::PI * freq_hz * t).sin();
                let v = (s * 12_000.0) as i16 as u16;
                bw.push(v as u64, 16); // L
                bw.push(v as u64, 16); // R
            }
            bw.push(7, 3); // ID_END
            bw.finish()
        }

        let total_samples = (num_fragments * packets_per_fragment * 4_096) as u64;
        let total_ms = total_samples * 1_000 / 44_100;

        let ftyp = mk_box(*b"ftyp", b"isom\0\0\x02\0isomiso5cmfcmp41");

        // mvhd v0 (timescale=1000, fullbox payload = 100 bytes)
        let mut mvhd_p = vec![0u8; 100];
        mvhd_p[12..16].copy_from_slice(&1_000u32.to_be_bytes());
        mvhd_p[16..20].copy_from_slice(&(total_ms as u32).to_be_bytes());
        mvhd_p[20..24].copy_from_slice(&0x0001_0000u32.to_be_bytes()); // rate 1.0
        mvhd_p[24..26].copy_from_slice(&0x0100u16.to_be_bytes()); // volume 1.0
        mvhd_p[36..40].copy_from_slice(&0x0001_0000u32.to_be_bytes()); // identity matrix
        mvhd_p[52..56].copy_from_slice(&0x0001_0000u32.to_be_bytes());
        mvhd_p[68..72].copy_from_slice(&0x4000_0000u32.to_be_bytes());
        mvhd_p[96..100].copy_from_slice(&2u32.to_be_bytes()); // next_track_id
        let mvhd = mk_box(*b"mvhd", &mvhd_p);

        // tkhd v0
        let mut tkhd_p = vec![0u8; 84];
        tkhd_p[3] = 0x03; // enabled + in_movie
        tkhd_p[12..16].copy_from_slice(&1u32.to_be_bytes()); // track_id=1
        tkhd_p[20..24].copy_from_slice(&(total_ms as u32).to_be_bytes());
        tkhd_p[36..38].copy_from_slice(&0x0100u16.to_be_bytes()); // volume
        tkhd_p[40..44].copy_from_slice(&0x0001_0000u32.to_be_bytes());
        tkhd_p[56..60].copy_from_slice(&0x0001_0000u32.to_be_bytes());
        tkhd_p[72..76].copy_from_slice(&0x4000_0000u32.to_be_bytes());
        let tkhd = mk_box(*b"tkhd", &tkhd_p);

        // mdhd v0 (timescale=44100)
        let mut mdhd_p = vec![0u8; 24];
        mdhd_p[12..16].copy_from_slice(&44_100u32.to_be_bytes());
        mdhd_p[16..20].copy_from_slice(&(total_samples as u32).to_be_bytes());
        let mdhd = mk_box(*b"mdhd", &mdhd_p);

        let mut hdlr_p = vec![0u8; 25];
        hdlr_p[8..12].copy_from_slice(b"soun");
        let hdlr = mk_box(*b"hdlr", &hdlr_p);

        let smhd = mk_box(*b"smhd", &[0u8; 8]);
        let url_box = mk_box(*b"url ", &[0, 0, 0, 1]);
        let mut dref_p = vec![0u8; 8];
        dref_p[4..8].copy_from_slice(&1u32.to_be_bytes());
        dref_p.extend_from_slice(&url_box);
        let dinf = mk_box(*b"dinf", &mk_box(*b"dref", &dref_p));

        // ALAC magic cookie box inside AudioSampleEntry
        let mut alac_cookie = vec![0u8; 28]; // 4B version/flags + 24B ALACSpecificConfig
        alac_cookie[4..8].copy_from_slice(&4_096u32.to_be_bytes()); // frameLength
        alac_cookie[8] = 0; // compatibleVersion
        alac_cookie[9] = 16; // bitDepth
        alac_cookie[10] = 40; // pb
        alac_cookie[11] = 10; // mb
        alac_cookie[12] = 14; // kb
        alac_cookie[13] = 2; // numChannels
        alac_cookie[14..16].copy_from_slice(&255u16.to_be_bytes()); // maxRun
        alac_cookie[24..28].copy_from_slice(&44_100u32.to_be_bytes()); // sampleRate
        let alac_cfg_box = mk_box(*b"alac", &alac_cookie);

        let mut ase_p = vec![0u8; 28];
        ase_p[6..8].copy_from_slice(&1u16.to_be_bytes()); // data_reference_index=1
        ase_p[16..18].copy_from_slice(&2u16.to_be_bytes()); // channelcount=2
        ase_p[18..20].copy_from_slice(&16u16.to_be_bytes()); // samplesize=16
        ase_p[24..28].copy_from_slice(&(44_100u32 << 16).to_be_bytes()); // samplerate 16.16 fixed
        ase_p.extend_from_slice(&alac_cfg_box);
        let alac_entry = mk_box(*b"alac", &ase_p);

        let mut stsd_p = vec![0u8; 8];
        stsd_p[4..8].copy_from_slice(&1u32.to_be_bytes());
        stsd_p.extend_from_slice(&alac_entry);
        let stsd = mk_box(*b"stsd", &stsd_p);
        let stts = mk_box(*b"stts", &[0u8; 8]);
        let stsc = mk_box(*b"stsc", &[0u8; 8]);
        let stsz = mk_box(*b"stsz", &[0u8; 12]);
        let stco = mk_box(*b"stco", &[0u8; 8]);
        let stbl = mk_box(*b"stbl", &[stsd, stts, stsc, stsz, stco].concat());
        let minf = mk_box(*b"minf", &[smhd, dinf, stbl].concat());
        let mdia = mk_box(*b"mdia", &[mdhd, hdlr, minf].concat());
        let trak = mk_box(*b"trak", &[tkhd, mdia].concat());

        let mut trex_p = vec![0u8; 24];
        trex_p[4..8].copy_from_slice(&1u32.to_be_bytes()); // track_id=1
        trex_p[8..12].copy_from_slice(&1u32.to_be_bytes()); // default_sample_description_index=1
        trex_p[12..16].copy_from_slice(&4_096u32.to_be_bytes()); // default_sample_duration
        let mvex = mk_box(*b"mvex", &mk_box(*b"trex", &trex_p));

        let moov = mk_box(*b"moov", &[mvhd, trak, mvex].concat());
        let init = [ftyp, moov].concat();

        let mut fragments = Vec::with_capacity(num_fragments);
        for f_idx in 0..num_fragments {
            let base_sample = f_idx * packets_per_fragment * 4_096;
            let mut pkts = Vec::with_capacity(packets_per_fragment);
            for p_idx in 0..packets_per_fragment {
                pkts.push(mk_alac_verbatim_packet(440.0, base_sample + p_idx * 4_096));
            }

            let mut mfhd_p = vec![0u8; 8];
            mfhd_p[4..8].copy_from_slice(&((f_idx as u32) + 1).to_be_bytes());
            let mfhd = mk_box(*b"mfhd", &mfhd_p);

            // tfhd: default-base-is-moof (0x020000) + default-sample-duration (0x000008)
            let mut tfhd_p = Vec::new();
            tfhd_p.extend_from_slice(&0x0002_0008u32.to_be_bytes());
            tfhd_p.extend_from_slice(&1u32.to_be_bytes()); // track_id=1
            tfhd_p.extend_from_slice(&4_096u32.to_be_bytes()); // default_sample_duration
            let tfhd = mk_box(*b"tfhd", &tfhd_p);

            // tfdt v1
            let mut tfdt_p = vec![1, 0, 0, 0];
            tfdt_p.extend_from_slice(&(base_sample as u64).to_be_bytes());
            let tfdt = mk_box(*b"tfdt", &tfdt_p);

            // trun: data-offset-present (0x000001) + sample-size-present (0x000200)
            let mut trun_p = Vec::new();
            trun_p.extend_from_slice(&0x0000_0201u32.to_be_bytes());
            trun_p.extend_from_slice(&(pkts.len() as u32).to_be_bytes());
            trun_p.extend_from_slice(&0i32.to_be_bytes()); // placeholder data_offset
            for pkt in &pkts {
                trun_p.extend_from_slice(&(pkt.len() as u32).to_be_bytes());
            }
            let trun = mk_box(*b"trun", &trun_p);

            let traf_p = [tfhd, tfdt, trun].concat();
            let traf = mk_box(*b"traf", &traf_p);
            let mut moof = mk_box(*b"moof", &[mfhd, traf].concat());

            // 回填 trun.data_offset = moof.len() + 8（指向紧随其后的 mdat payload 起点）
            let data_off = (moof.len() + 8) as i32;
            let trun_pos = moof.windows(4).position(|w| w == b"trun").unwrap();
            moof[trun_pos + 12..trun_pos + 16].copy_from_slice(&data_off.to_be_bytes());

            let mut mdat_p = Vec::new();
            for pkt in &pkts {
                mdat_p.extend_from_slice(pkt);
            }
            let mdat = mk_box(*b"mdat", &mdat_p);
            fragments.push([moof, mdat].concat());
        }

        (init, fragments)
    }

    #[test]
    fn ffmpeg_decoder_opens_and_seeks_streaming_fmp4_with_unknown_size_fetches_single_fragment_only()
     {
        use std::sync::atomic::AtomicUsize;

        // 5 个分片，每片 54 包 ALAC (54 * 4096 / 44100 ≈ 5.015s)，总计 ~25s
        let (init, fragments) = synthesize_alac_cmaf_fragments(5, 54);

        struct UnknownSizeFragmentedReader {
            chunks: Vec<Vec<u8>>,
            offsets: Vec<u64>,
            total_len: u64,
            remaining: std::collections::VecDeque<Vec<u8>>,
            pos: u64,
            fetched_fragments: Arc<AtomicUsize>,
        }

        impl UnknownSizeFragmentedReader {
            fn new(
                init: Vec<u8>,
                starting_fragments: Vec<Vec<u8>>,
                fetched_fragments: Arc<AtomicUsize>,
            ) -> Self {
                let len = init.len() as u64;
                Self {
                    chunks: vec![init],
                    offsets: vec![0],
                    total_len: len,
                    remaining: starting_fragments.into(),
                    pos: 0,
                    fetched_fragments,
                }
            }

            fn fetch_next(&mut self) -> bool {
                let Some(next) = self.remaining.pop_front() else {
                    return false;
                };
                self.fetched_fragments.fetch_add(1, Ordering::AcqRel);
                self.offsets.push(self.total_len);
                self.total_len += next.len() as u64;
                self.chunks.push(next);
                true
            }
        }

        impl Read for UnknownSizeFragmentedReader {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                loop {
                    if self.pos < self.total_len {
                        let idx = match self.offsets.binary_search(&self.pos) {
                            Ok(i) => i,
                            Err(i) => i.saturating_sub(1),
                        };
                        let off = (self.pos - self.offsets[idx]) as usize;
                        let chunk = &self.chunks[idx];
                        let n = (chunk.len() - off).min(buf.len());
                        buf[..n].copy_from_slice(&chunk[off..off + n]);
                        self.pos += n as u64;
                        return Ok(n);
                    }
                    if !self.fetch_next() {
                        return Ok(0);
                    }
                }
            }
        }

        impl Seek for UnknownSizeFragmentedReader {
            fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
                match pos {
                    SeekFrom::Start(p) => {
                        while p > self.total_len && self.fetch_next() {}
                        self.pos = p.min(self.total_len);
                        Ok(self.pos)
                    }
                    SeekFrom::Current(d) => {
                        let next = (self.pos as i64).saturating_add(d);
                        if next < 0 {
                            return Err(io::Error::new(ErrorKind::InvalidInput, "negative seek"));
                        }
                        let next_u = next as u64;
                        while next_u > self.total_len && self.fetch_next() {}
                        self.pos = next_u.min(self.total_len);
                        Ok(self.pos)
                    }
                    SeekFrom::End(_) => Err(io::Error::new(
                        ErrorKind::Unsupported,
                        "unknown streaming fmp4 size",
                    )),
                }
            }
        }

        // 模拟 OnlineFragmentReader::open_at_ms(12_000ms) 从第 2 号分片 (~10.03s..15.05s) 起播
        let fetched = Arc::new(AtomicUsize::new(0));
        let reader =
            UnknownSizeFragmentedReader::new(init, fragments[2..].to_vec(), Arc::clone(&fetched));
        let cancel = Arc::new(AtomicBool::new(false));
        let mut dec = FfmpegDecoder::open_reader(reader, Some("stream.m4a"), cancel)
            .expect("open streaming ALAC fMP4");

        assert_eq!(dec.info().codec_name, "alac");
        assert_eq!(dec.info().sample_rate_hz, 44_100);
        assert_eq!(dec.info().channels, 2);
        assert_eq!(dec.info().bit_depth, 16);

        // 核心验收 1：打开流时 FFmpeg 严禁把第 3、4 号分片拉下来，最多只拉取目标单片（<= 1）！
        assert_eq!(
            fetched.load(Ordering::Acquire),
            1,
            "FFmpeg open_reader must fetch ONLY the single target fragment"
        );

        // 核心验收 2：片段内精细 Seek 到 12_000ms（位于第 2 号分片 10.03s..15.05s 中段），仍只消费目标单片！
        dec.seek_ms(12_000)
            .expect("intra-fragment seek to 12_000ms");
        let chunk = dec
            .read_next_chunk()
            .expect("decode after seek")
            .expect("pcm chunk");
        assert_eq!(
            fetched.load(Ordering::Acquire),
            1,
            "intra-fragment seek must NOT fetch trailing fragments"
        );
        assert!(
            (11_800..=12_300).contains(&chunk.pts_ms),
            "expected decoded PTS near 12_000ms, got {}ms",
            chunk.pts_ms
        );
        assert_eq!(chunk.frames, 4_096);

        // 核心验收 3：继续顺序解码穿过第 2 片尾（~15.05s）时无缝按需拉取第 3 片且 PTS 连续递增
        let mut last_pts_ms = chunk.pts_ms;
        let mut crossed_into_seg3 = false;
        while let Some(next) = dec.read_next_chunk().expect("decode continuation") {
            assert!(next.pts_ms >= last_pts_ms);
            last_pts_ms = next.pts_ms;
            if next.pts_ms >= 15_200 {
                crossed_into_seg3 = true;
                break;
            }
        }
        assert!(crossed_into_seg3, "must seamlessly decode into segment #3");
        assert_eq!(
            fetched.load(Ordering::Acquire),
            2,
            "crossing into segment #3 should have fetched only segments #2 and #3"
        );
    }

    #[test]
    fn streaming_fmp4_seek_near_zero_and_segment_start_within_probe_window_succeeds() {
        use std::sync::atomic::AtomicUsize;

        // 3 个分片，每片 54 包 ALAC (~5.015s, ~885 KB/片；前 3 包约 49 KB > 32 KB AVIO 缓冲)
        let (init, fragments) = synthesize_alac_cmaf_fragments(3, 54);

        struct UnknownSizeReader {
            chunks: Vec<Vec<u8>>,
            offsets: Vec<u64>,
            total_len: u64,
            remaining: std::collections::VecDeque<Vec<u8>>,
            pos: u64,
            fetched: Arc<AtomicUsize>,
        }
        impl UnknownSizeReader {
            fn new(init: Vec<u8>, frags: Vec<Vec<u8>>, fetched: Arc<AtomicUsize>) -> Self {
                let len = init.len() as u64;
                Self {
                    chunks: vec![init],
                    offsets: vec![0],
                    total_len: len,
                    remaining: frags.into(),
                    pos: 0,
                    fetched,
                }
            }
            fn fetch_next(&mut self) -> bool {
                let Some(next) = self.remaining.pop_front() else {
                    return false;
                };
                self.fetched.fetch_add(1, Ordering::AcqRel);
                self.offsets.push(self.total_len);
                self.total_len += next.len() as u64;
                self.chunks.push(next);
                true
            }
        }
        impl Read for UnknownSizeReader {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                loop {
                    if self.pos < self.total_len {
                        let idx = match self.offsets.binary_search(&self.pos) {
                            Ok(i) => i,
                            Err(i) => i.saturating_sub(1),
                        };
                        let off = (self.pos - self.offsets[idx]) as usize;
                        let chunk = &self.chunks[idx];
                        let n = (chunk.len() - off).min(buf.len());
                        buf[..n].copy_from_slice(&chunk[off..off + n]);
                        self.pos += n as u64;
                        return Ok(n);
                    }
                    if !self.fetch_next() {
                        return Ok(0);
                    }
                }
            }
        }
        impl Seek for UnknownSizeReader {
            fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
                match pos {
                    SeekFrom::Start(p) => {
                        while p > self.total_len && self.fetch_next() {}
                        self.pos = p.min(self.total_len);
                        Ok(self.pos)
                    }
                    SeekFrom::Current(d) => {
                        let next = (self.pos as i64).saturating_add(d);
                        if next < 0 {
                            return Err(io::Error::new(ErrorKind::InvalidInput, "negative seek"));
                        }
                        let next_u = next as u64;
                        while next_u > self.total_len && self.fetch_next() {}
                        self.pos = next_u.min(self.total_len);
                        Ok(self.pos)
                    }
                    SeekFrom::End(_) => Err(io::Error::new(ErrorKind::Unsupported, "unknown size")),
                }
            }
        }

        // 测试从 0:00 附近（含探测窗口内 0ms / 50ms / 100ms / 200ms / 500ms）精确 Seek 后能连续解码，绝不报 EPIPE 或提前 EOF
        for target_ms in [0u64, 50, 100, 200, 500] {
            let fetched = Arc::new(AtomicUsize::new(0));
            let reader =
                UnknownSizeReader::new(init.clone(), fragments.clone(), Arc::clone(&fetched));
            let cancel = Arc::new(AtomicBool::new(false));
            let mut dec = FfmpegDecoder::open_reader(reader, Some("stream.m4a"), cancel)
                .expect("open streaming ALAC fMP4 at seg0");
            dec.seek_ms(target_ms)
                .unwrap_or_else(|e| panic!("seek_ms({target_ms}) failed: {e}"));

            let first = dec
                .read_next_chunk()
                .unwrap_or_else(|e| {
                    panic!("read_next_chunk after seek_ms({target_ms}) failed: {e}")
                })
                .unwrap_or_else(|| panic!("premature EOF after seek_ms({target_ms})"));
            assert_eq!(first.frames, 4_096);
            assert!(
                first.pts_ms <= target_ms + 100,
                "target_ms={target_ms}, got first pts_ms={}",
                first.pts_ms
            );

            // 继续解出至少 10 帧，确认不会中途断裂
            let mut prev_pts = first.pts_ms;
            for step in 0..10 {
                let next = dec
                    .read_next_chunk()
                    .unwrap_or_else(|e| {
                        panic!("step {step} after seek_ms({target_ms}) failed: {e}")
                    })
                    .unwrap_or_else(|| {
                        panic!("premature EOF at step {step} after seek_ms({target_ms})")
                    });
                assert!(next.pts_ms >= prev_pts);
                prev_pts = next.pts_ms;
            }
            assert_eq!(
                fetched.load(Ordering::Acquire),
                1,
                "seek_ms({target_ms}) inside seg0 must only fetch seg0"
            );
        }
    }

    #[test]
    fn random_access_repeated_back_and_forth_seeks_including_zero_and_post_eof() {
        let (init, fragments) = synthesize_alac_cmaf_fragments(3, 24);
        let mut full_fmp4 = init;
        for frag in fragments {
            full_fmp4.extend_from_slice(&frag);
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let mut dec = FfmpegDecoder::open_reader(Cursor::new(full_fmp4), Some("full.m4a"), cancel)
            .expect("open random-access ALAC fMP4");

        // 读到完整 EOF 后回退到 0ms，再连续前后多次 Seek（含 0ms / 首个分片内部 / 后段）
        while dec.read_next_chunk().expect("drain to eof").is_some() {}

        for target_ms in [0u64, 4_500, 120, 6_000, 0, 50, 2_200, 0] {
            dec.seek_ms(target_ms)
                .unwrap_or_else(|e| panic!("random-access seek_ms({target_ms}) failed: {e}"));
            let chunk = dec
                .read_next_chunk()
                .unwrap_or_else(|e| panic!("read after seek_ms({target_ms}) failed: {e}"))
                .unwrap_or_else(|| panic!("unexpected EOF after seek_ms({target_ms})"));
            assert_eq!(chunk.frames, 4_096);
            assert!(
                chunk.pts_ms <= target_ms + 150,
                "target={target_ms}ms got pts={}ms",
                chunk.pts_ms
            );
            // 再多解一帧确保解码器状态未损坏
            let second = dec
                .read_next_chunk()
                .expect("second chunk after seek")
                .expect("second chunk present");
            assert!(second.pts_ms >= chunk.pts_ms);
        }
    }

    #[test]
    fn live_reader_marks_duration_unknown() {
        let (init, fragments) = synthesize_alac_cmaf_fragments(1, 24);
        let mut full_fmp4 = init;
        for fragment in fragments {
            full_fmp4.extend_from_slice(&fragment);
        }
        let decoder = FfmpegDecoder::open_live_reader(
            Cursor::new(full_fmp4),
            Arc::new(AtomicBool::new(false)),
        )
        .expect("open live reader");
        assert_eq!(decoder.info.duration_ms, 0);
        assert!(decoder.live_failure.is_none());
    }
}
