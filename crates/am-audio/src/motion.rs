//! 只从内存中的完整 MP4 / fMP4 软解动态封面。与音频时钟、输出设备无关。

use std::io::Cursor;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use ffmpeg::{Error, Packet, Rational, Rescale, codec, format, frame, media, software};
use ffmpeg_next as ffmpeg;

/// 本机 FFmpeg 可用于动态封面的软件解码器。选档和实际打开流共用同一白名单。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MotionDecoders {
    pub av1: bool,
    pub vp9: bool,
    pub hevc: bool,
    pub h264: bool,
}

// FFmpeg 的原生 "av1" 需要硬件加速，不能直接输出给 RGBA 软件转换器。
const SOFTWARE_DECODERS: &[(codec::Id, &str)] = &[
    (codec::Id::AV1, "libdav1d"),
    (codec::Id::AV1, "libaom-av1"),
    (codec::Id::VP9, "vp9"),
    (codec::Id::VP9, "libvpx-vp9"),
    (codec::Id::HEVC, "hevc"),
    (codec::Id::H264, "h264"),
];

fn motion_decoder(id: codec::Id) -> Option<ffmpeg::Codec> {
    SOFTWARE_DECODERS
        .iter()
        .filter(|(codec, _)| *codec == id)
        .find_map(|(_, name)| ffmpeg::decoder::find_by_name(name))
}

pub fn motion_decoders() -> MotionDecoders {
    if crate::FFMPEG_INIT.is_err() {
        return MotionDecoders::default();
    }
    MotionDecoders {
        av1: motion_decoder(codec::Id::AV1).is_some(),
        vp9: motion_decoder(codec::Id::VP9).is_some(),
        hevc: motion_decoder(codec::Id::HEVC).is_some(),
        h264: motion_decoder(codec::Id::H264).is_some(),
    }
}

// Cursor 需要 AsRef<[u8]>。只克隆共享句柄，预热、播放和循环都不复制压缩数据。
struct MotionBytes(Arc<Vec<u8>>);

impl AsRef<[u8]> for MotionBytes {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

/// GTK 直接接收 RGBA8（行尾可能有对齐填充），按跨循环的单调时间展示。
pub struct MotionFrame {
    pub rgba: Vec<u8>,
    pub width: i32,
    pub height: i32,
    pub stride: usize,
    pub pts: Duration,
}

struct Timeline {
    time_base: Rational,
    first_pts: Option<i64>,
    last: Option<Duration>,
    step: Duration,
}

impl Timeline {
    fn new(time_base: Rational, fps: Rational) -> Self {
        let step = if fps.0 > 0 && fps.1 > 0 {
            Duration::from_secs_f64(f64::from(fps.invert()))
        } else {
            Duration::from_millis(40)
        };
        Self {
            time_base,
            first_pts: None,
            last: None,
            step,
        }
    }

    fn next(&mut self, pts: Option<i64>, duration: i64) -> Duration {
        // Apple fMP4 的 tfdt 可能在 10.04s 左右。只取解码后按展示顺序的
        // 首帧为原点；包 DTS、容器 duration 都可能包含偏移或 B 帧重排。
        let relative = pts.map(|pts| {
            let first = *self.first_pts.get_or_insert(pts);
            self.duration(pts.saturating_sub(first))
        });
        let current = match (self.last, relative) {
            (None, _) => Duration::ZERO,
            (Some(last), Some(t)) if t > last => t,
            (Some(last), _) => last + self.step,
        };
        if duration > 0 {
            self.step = self.duration(duration);
        } else if let Some(last) = self.last {
            self.step = current - last;
        }
        self.last = Some(current);
        current
    }

    fn duration(&self, ticks: i64) -> Duration {
        Duration::from_nanos(ticks.rescale(self.time_base, (1, 1_000_000_000)).max(0) as u64)
    }

    fn loop_length(&self) -> Result<Duration, Error> {
        Ok(self.last.ok_or(Error::InvalidData)? + self.step)
    }
}

/// 阻塞解码。调用方通过有界队列施加背压，取消时关闭接收端使 emit 返回 false。
pub fn decode_motion(
    bytes: impl Into<Arc<Vec<u8>>>,
    cancel: Arc<AtomicBool>,
    mut emit: impl FnMut(MotionFrame) -> bool,
) -> Result<(), Error> {
    (*crate::FFMPEG_INIT)?;
    let bytes = bytes.into();
    let mut base = Duration::ZERO;
    while !cancel.load(Ordering::Acquire) {
        // 复用压缩数据，每轮从头解析，不依赖 fMP4 的索引或对 0 秒 seek 的支持。
        let result = decode_once(bytes.clone(), &cancel, base, &mut emit);
        if cancel.load(Ordering::Acquire) {
            break;
        }
        match result? {
            Some(length) => base += length,
            None => break,
        }
    }
    Ok(())
}

fn decode_once(
    bytes: Arc<Vec<u8>>,
    cancel: &Arc<AtomicBool>,
    base: Duration,
    emit: &mut impl FnMut(MotionFrame) -> bool,
) -> Result<Option<Duration>, Error> {
    static WHITELIST: LazyLock<String> = LazyLock::new(|| {
        SOFTWARE_DECODERS
            .iter()
            .map(|(_, name)| *name)
            .collect::<Vec<_>>()
            .join(",")
    });
    let io = format::context::StreamIo::from_read_seek(Cursor::new(MotionBytes(bytes)))?;
    let interrupt = cancel.clone();
    let mut options = ffmpeg::Dictionary::new();
    options.set("format_whitelist", "mov");
    options.set("codec_whitelist", &WHITELIST);
    let mut input = format::input_from_stream_with_interrupt(
        io,
        Some("artwork.mp4"),
        Some(options),
        move || interrupt.load(Ordering::Acquire),
    )?;
    if cancel.load(Ordering::Acquire) {
        return Ok(None);
    }
    let stream = input
        .streams()
        .best(media::Type::Video)
        .ok_or(Error::StreamNotFound)?;
    let index = stream.index();
    let time_base = stream.time_base();
    if time_base.0 <= 0 || time_base.1 <= 0 {
        return Err(Error::InvalidData);
    }
    let codec = motion_decoder(stream.parameters().id()).ok_or(Error::DecoderNotFound)?;
    let mut timeline = Timeline::new(time_base, stream.avg_frame_rate());
    let mut context = codec::Context::from_parameters(stream.parameters())?.decoder();
    context.set_packet_time_base(time_base);
    context.set_threading(ffmpeg::threading::Config::count(1));
    let mut decoder = context.open_as(codec)?.video()?;
    let (width, height) = (decoder.width(), decoder.height());
    if width == 0 || height == 0 || u64::from(width) * u64::from(height) > 4096 * 2160 {
        return Err(Error::InvalidData);
    }
    let mut scaler = software::scaling::Context::get(
        decoder.format(),
        width,
        height,
        format::Pixel::RGBA,
        width,
        height,
        software::scaling::Flags::BILINEAR,
    )?;
    let mut decoded = frame::Video::empty();
    let mut rgba = frame::Video::empty();
    while !cancel.load(Ordering::Acquire) {
        match decoder.receive_frame(&mut decoded) {
            Ok(()) => {
                if decoded.is_corrupt() || decoded.has_decode_errors() {
                    return Err(Error::InvalidData);
                }
                let pts = timeline.next(decoded.timestamp().or(decoded.pts()), decoded.duration());
                scaler.run(&decoded, &mut rgba)?;
                if !emit(MotionFrame {
                    rgba: rgba.data(0).to_vec(),
                    width: width as i32,
                    height: height as i32,
                    stride: rgba.stride(0),
                    pts: base + pts,
                }) {
                    return Ok(None);
                }
            }
            Err(Error::Other {
                errno: ffmpeg::error::EAGAIN,
            }) => {
                let mut packet = Packet::empty();
                match packet.read(&mut input) {
                    Ok(()) if packet.stream() == index => decoder.send_packet(&packet)?,
                    Ok(()) => continue,
                    // 冲出所有重排中的 B 帧后再进入下一轮。
                    Err(Error::Eof) => decoder.send_eof()?,
                    Err(err) => return Err(err),
                }
            }
            Err(Error::Eof) => return timeline.loop_length().map(Some),
            Err(err) => return Err(err),
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_decoded_pts_removes_tfdt_offset_and_preserves_variable_frame_rate() {
        let mut clock = Timeline::new(Rational(1, 90_000), Rational(25, 1));
        assert_eq!(clock.next(Some(903_600), 3600), Duration::ZERO);
        assert_eq!(clock.next(Some(907_200), 7200), Duration::from_millis(40));
        assert_eq!(clock.next(Some(914_400), 3600), Duration::from_millis(120));
        assert_eq!(clock.loop_length().unwrap(), Duration::from_millis(160));
    }

    #[test]
    fn missing_or_duplicate_pts_advances_by_frame_duration() {
        let mut clock = Timeline::new(Rational(1, 1000), Rational(25, 1));
        assert_eq!(clock.next(Some(10040), 0), Duration::ZERO);
        assert_eq!(clock.next(None, 45), Duration::from_millis(40));
        assert_eq!(clock.next(Some(10040), 0), Duration::from_millis(85));
        assert_eq!(clock.loop_length().unwrap(), Duration::from_millis(130));
    }

    fn synthesize_fmp4(encoder: &str) -> Vec<u8> {
        // 仅测试时用本机 FFmpeg 合成 5 帧，无网络、无外部视频素材。
        let output = std::process::Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=s=32x32:r=25",
                "-frames:v",
                "5",
                "-c:v",
                encoder,
                "-bf",
                "2",
                "-threads",
                "1",
                "-video_track_timescale",
                "1000",
                "-movflags",
                "+frag_keyframe+empty_moov+default_base_moof",
                "-f",
                "mp4",
                "pipe:1",
            ])
            .output()
            .expect("ffmpeg");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        output.stdout
    }

    fn synthesize_offset_fmp4() -> Vec<u8> {
        let mut bytes = synthesize_fmp4("libx264");
        let tfdt = bytes.windows(4).position(|tag| tag == b"tfdt").unwrap();
        assert_eq!(bytes[tfdt + 4], 1);
        // tfdt = 9.96s，叠加两帧的 composition offset 后首帧 PTS = 10.04s。
        bytes[tfdt + 8..tfdt + 16].copy_from_slice(&9960_u64.to_be_bytes());
        bytes
    }

    #[test]
    fn available_motion_decoders_play_shared_fragmented_mp4() {
        let supported = motion_decoders();
        assert!(supported.h264);
        assert!(motion_decoder(codec::Id::MPEG4).is_none());
        for (enabled, encoder) in [
            (supported.hevc, "libx265"),
            (supported.vp9, "libvpx-vp9"),
            (supported.av1, "libaom-av1"),
        ] {
            // FFmpeg 可以只编译解码器，缺编码器时无法在本机合成该格式的夹具。
            if !enabled || ffmpeg::encoder::find_by_name(encoder).is_none() {
                continue;
            }
            let bytes = Arc::new(synthesize_fmp4(encoder));
            let mut frames = 0;
            decode_motion(bytes, Arc::new(AtomicBool::new(false)), |frame| {
                assert_eq!((frame.width, frame.height), (32, 32));
                assert_eq!(frame.rgba.len(), frame.stride * 32);
                frames += 1;
                frames < 5
            })
            .unwrap_or_else(|err| panic!("{encoder}: {err}"));
            assert_eq!(frames, 5, "{encoder}");
        }
    }

    #[test]
    fn fragmented_h264_flushes_b_frames_and_loops_without_a_gap() {
        let bytes = synthesize_offset_fmp4();
        let mut timestamps = Vec::new();
        decode_motion(bytes, Arc::new(AtomicBool::new(false)), |frame| {
            assert_eq!((frame.width, frame.height), (32, 32));
            assert_eq!(frame.rgba.len(), frame.stride * 32);
            timestamps.push(frame.pts.as_millis());
            timestamps.len() < 7
        })
        .unwrap();
        assert_eq!(timestamps, [0, 40, 80, 120, 160, 200, 240]);
    }

    #[test]
    fn cancellation_stops_before_the_next_decoded_frame() {
        let cancel = Arc::new(AtomicBool::new(false));
        let mut frames = 0;
        decode_motion(synthesize_offset_fmp4(), cancel.clone(), |_| {
            frames += 1;
            cancel.store(true, Ordering::Release);
            frames < 2
        })
        .unwrap();
        assert_eq!(frames, 1);
    }
}
