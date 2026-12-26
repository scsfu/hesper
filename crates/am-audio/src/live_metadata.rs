//! In-band radio metadata. Inspect segment boundaries without consuming or
//! modifying the bytes handed to FFmpeg.

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveMetadata {
    pub title: String,
    pub artist: Option<String>,
}

impl LiveMetadata {
    /// The optional text following the first comma of an EXTINF tag.
    pub fn from_extinf(title: &str) -> Option<Self> {
        let title = clean(title)?;
        let (artist, title) = title
            .split_once(" - ")
            .map_or((None, title), |(artist, track)| (clean(artist), track));
        Some(Self {
            title: clean(title)?.to_owned(),
            artist: artist.map(str::to_owned),
        })
    }

    /// DATERANGE uses publisher-defined X- attributes. Avoid interpreting
    /// structural fields (ID, CLASS, timestamps) as song information.
    pub fn from_daterange(attrs: &[(String, String)]) -> Option<Self> {
        let field = |names: &[&str]| {
            attrs.iter().find_map(|(key, val)| {
                names
                    .iter()
                    .any(|name| key.eq_ignore_ascii_case(name))
                    .then(|| clean(val))
                    .flatten()
            })
        };
        let title = field(&[
            "X-TITLE",
            "X-TRACK-TITLE",
            "X-TRACK-NAME",
            "X-SONG-TITLE",
            "X-COM-APPLE-TITLE",
        ])?;
        let artist = field(&[
            "X-ARTIST",
            "X-ARTIST-NAME",
            "X-TRACK-ARTIST",
            "X-SONG-ARTIST",
            "X-COM-APPLE-ARTIST",
        ]);
        match artist {
            Some(artist) => Some(Self {
                title: title.to_owned(),
                artist: Some(artist.to_owned()),
            }),
            None => Self::from_extinf(title),
        }
    }

    /// Packed audio places ID3 before ADTS. CMAF wraps ID3 in a top-level
    /// emsg box. Never search compressed audio (mdat) for apparent ID3 tags.
    pub fn from_segment(mut bytes: &[u8]) -> Option<Self> {
        if bytes.starts_with(b"ID3") {
            return leading_id3(bytes);
        }
        let mut latest = None;
        while let Some((kind, payload, rest)) = next_box(bytes) {
            if kind == b"emsg" && payload.first() == Some(&1) {
                // v1 FullBox, timescale, presentation_time, duration, id,
                // then two NUL-terminated strings (scheme_id_uri and value).
                if let Some(fields) = payload.get(24..)
                    && let Some(message) = fields.splitn(3, |&b| b == 0).nth(2)
                    && let Some(info) = leading_id3(message)
                {
                    latest = Some(info);
                }
            }
            bytes = rest;
        }
        latest
    }
}

fn clean(input: &str) -> Option<&str> {
    let value = input.split('\0').next()?.trim();
    (!value.is_empty() && value.len() <= 4096).then_some(value)
}

fn next_box(bytes: &[u8]) -> Option<(&[u8], &[u8], &[u8])> {
    let size = u32::from_be_bytes(bytes.get(..4)?.try_into().ok()?);
    let kind = bytes.get(4..8)?;
    let (header, len) = match size {
        0 => (8, bytes.len()),
        1 => (
            16,
            usize::try_from(u64::from_be_bytes(bytes.get(8..16)?.try_into().ok()?)).ok()?,
        ),
        _ => (8, size as usize),
    };
    Some((kind, bytes.get(header..len)?, &bytes[len..]))
}

fn synchsafe(bytes: &[u8]) -> Option<usize> {
    bytes.get(..4)?.iter().try_fold(0usize, |n, &b| {
        (b < 128).then_some((n << 7) | usize::from(b))
    })
}

fn leading_id3(mut bytes: &[u8]) -> Option<LiveMetadata> {
    let mut title = None;
    let mut artist = None;
    // A timestamp-only PRIV tag can precede the song tag.
    while bytes.starts_with(b"ID3\x04") {
        let header = bytes.get(..10)?;
        let flags = header[5];
        let size = synchsafe(&header[6..])?;
        let mut frames = bytes.get(10..10 + size)?;
        let footer = if flags & 0x10 != 0 { 10 } else { 0 };
        bytes = bytes.get(10 + size + footer..)?;
        if flags & 0x40 != 0 {
            frames = frames.get(synchsafe(frames)?..)?;
        }
        while let Some(header) = frames.get(..10) {
            if header[0] == 0 {
                break; // Padding.
            }
            let size = synchsafe(&header[4..])?;
            let (frame, rest) = frames[10..].split_at_checked(size)?;
            frames = rest;
            let field = match &header[..4] {
                b"TIT2" => &mut title,
                b"TPE1" => &mut artist,
                _ => continue,
            };
            let format = header[9];
            // Skip compressed or encrypted text. Strip optional group ID
            // and data length indicator before reading the encoding byte.
            if size > 8192 || format & 0x0c != 0 {
                continue;
            }
            let prefix = usize::from(format & 0x40 != 0) + 4 * usize::from(format & 1 != 0);
            let frame = frame.get(prefix..)?;
            let mut decoded = Vec::new();
            let frame = if flags & 0x80 != 0 || format & 2 != 0 {
                let mut prev = None;
                for &b in frame {
                    if !(prev == Some(0xff) && b == 0) {
                        decoded.push(b);
                    }
                    prev = Some(b);
                }
                &decoded
            } else {
                frame
            };
            if let Some(value) = text_frame(frame) {
                *field = Some(value);
            }
        }
    }
    Some(LiveMetadata {
        title: title?,
        artist,
    })
}

fn text_frame(frame: &[u8]) -> Option<String> {
    let (&encoding, data) = frame.split_first()?;
    let value = match encoding {
        0 => data.iter().copied().map(char::from).collect::<String>(),
        1 | 2 => {
            let (little_endian, data) = match (encoding, data) {
                (1, [0xff, 0xfe, data @ ..]) => (true, data),
                (1, [0xfe, 0xff, data @ ..]) | (2, data) => (false, data),
                _ => return None,
            };
            let (pairs, tail) = data.as_chunks::<2>();
            if !tail.is_empty() {
                return None;
            }
            let words = pairs.iter().map(|&pair| {
                if little_endian {
                    u16::from_le_bytes(pair)
                } else {
                    u16::from_be_bytes(pair)
                }
            });
            char::decode_utf16(words)
                .collect::<Result<String, _>>()
                .ok()?
        }
        3 => return clean(str::from_utf8(data).ok()?).map(str::to_owned),
        _ => return None,
    };
    clean(&value).map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synchsafe_size(len: usize) -> [u8; 4] {
        [21, 14, 7, 0].map(|shift| ((len >> shift) & 127) as u8)
    }

    fn frame(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
        [kind.as_slice(), &synchsafe_size(data.len()), &[0, 0], data].concat()
    }

    fn tag(frames: &[u8]) -> Vec<u8> {
        [
            b"ID3\x04\0\0".as_slice(),
            &synchsafe_size(frames.len()),
            frames,
        ]
        .concat()
    }

    fn mp4_box(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let size = (8 + data.len()) as u32;
        [size.to_be_bytes().as_slice(), kind, data].concat()
    }

    #[test]
    fn adts_id3_v24_skips_priv_and_decodes_synchsafe_sizes() {
        let timestamp = tag(&frame(
            b"PRIV",
            b"com.apple.streaming.transportStreamTimestamp\0\0\0\0\0\0\0\0\0",
        ));
        assert_eq!(LiveMetadata::from_segment(&timestamp), None);
        let title = "长标题".repeat(18);
        let track = tag(&[
            frame(b"TIT2", format!("\x03{title}\0").as_bytes()),
            frame(b"TPE1", b"\x00Ren\xe9"),
        ]
        .concat());
        let segment = [timestamp.as_slice(), &track, b"\xff\xf1"].concat();
        assert_eq!(
            LiveMetadata::from_segment(&segment),
            Some(LiveMetadata {
                title,
                artist: Some("René".into()),
            })
        );
    }

    #[test]
    fn cmaf_emsg_v1_finds_utf16_id3_only_in_message_data() {
        let track = tag(&[
            frame(b"TIT2", b"\x01\xff\xfeA\0B\0"),
            frame(b"TPE1", b"\x02\0X\0Y"),
        ]
        .concat());
        let media = mp4_box(b"mdat", &track);
        assert_eq!(LiveMetadata::from_segment(&media), None);
        let mut event = vec![0; 24];
        event[0] = 1;
        event[4..8].copy_from_slice(&1000u32.to_be_bytes());
        event.extend_from_slice(b"https://aomedia.org/emsg/ID3\0radio\0");
        event.extend_from_slice(&track);
        let segment = [
            mp4_box(b"styp", b"cmfs"),
            mp4_box(b"emsg", &event),
            mp4_box(b"moof", &[]),
            media,
        ]
        .concat();
        assert_eq!(
            LiveMetadata::from_segment(&segment),
            Some(LiveMetadata {
                title: "AB".into(),
                artist: Some("XY".into()),
            })
        );
    }

    #[test]
    fn malformed_id3_and_boxes_are_ignored() {
        let mut track = tag(&frame(b"TIT2", b"\x03abc"));
        for cut in 0..track.len() {
            assert_eq!(LiveMetadata::from_segment(&track[..cut]), None);
        }
        track[17] = 0xff;
        assert_eq!(LiveMetadata::from_segment(&track), None);
        for size in [1_u32, 3, u32::MAX] {
            let bad = [size.to_be_bytes().as_slice(), b"emsg", &[0; 20]].concat();
            assert_eq!(LiveMetadata::from_segment(&bad), None);
        }
    }

    #[test]
    fn extinf_preserves_commas_and_optional_artist() {
        assert_eq!(
            LiveMetadata::from_extinf("DJ - A, B - remix "),
            Some(LiveMetadata {
                title: "A, B - remix".into(),
                artist: Some("DJ".into()),
            })
        );
        assert_eq!(LiveMetadata::from_extinf("Show").unwrap().artist, None);
        assert_eq!(LiveMetadata::from_extinf(" "), None);
    }

    #[test]
    fn daterange_requires_track_fields() {
        let mut attrs = vec![("ID".into(), "ad".into()), ("CLASS".into(), "break".into())];
        assert_eq!(LiveMetadata::from_daterange(&attrs), None);
        attrs.push(("X-TITLE".into(), "Song - live".into()));
        attrs.push(("X-ARTIST".into(), "歌手".into()));
        assert_eq!(
            LiveMetadata::from_daterange(&attrs),
            Some(LiveMetadata {
                title: "Song - live".into(),
                artist: Some("歌手".into()),
            })
        );
    }
}
