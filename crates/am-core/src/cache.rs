//! `$XDG_CACHE_HOME/hesper/` 封面图与 TTML 歌词磁盘缓存及体积统计/清理。

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use directories::ProjectDirs;

/// `$XDG_CACHE_HOME/hesper/` 媒体缓存统计信息（不含认证 `developer_token.json`）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CacheStats {
    pub artwork_files: u64,
    pub artwork_bytes: u64,
    pub lyrics_files: u64,
    pub lyrics_bytes: u64,
}

impl CacheStats {
    pub fn total_files(&self) -> u64 {
        self.artwork_files.saturating_add(self.lyrics_files)
    }

    pub fn total_bytes(&self) -> u64 {
        self.artwork_bytes.saturating_add(self.lyrics_bytes)
    }
}

/// 将字节数格式化为人类可读的缓存体积文本（如 `12.4 MiB` / `380 KiB` / `0 B`）。
pub fn format_human_size(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

    if bytes < 1024 {
        format!("{bytes} B")
    } else if (bytes as f64) < MIB {
        format!("{:.1} KiB", (bytes as f64) / KIB)
    } else if (bytes as f64) < GIB {
        format!("{:.2} MiB", (bytes as f64) / MIB)
    } else {
        format!("{:.2} GiB", (bytes as f64) / GIB)
    }
}

/// XDG 磁盘媒体缓存管理器（`artwork/` + `lyrics/`）。
#[derive(Debug, Clone)]
pub struct XdgCacheStore {
    root: PathBuf,
}

impl XdgCacheStore {
    /// 解析标准 `$XDG_CACHE_HOME/hesper/` 路径。
    pub fn default_xdg() -> std::io::Result<Self> {
        let dirs = ProjectDirs::from("io", "hesper", "hesper").ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::NotFound, "无法解析 XDG 缓存目录")
        })?;
        Ok(Self {
            root: dirs.cache_dir().to_path_buf(),
        })
    }

    /// 在指定根目录创建缓存实例（主要供隔离单元测试使用）。
    pub fn at(root: PathBuf) -> Self {
        Self { root }
    }

    pub fn root_dir(&self) -> &Path {
        &self.root
    }

    pub fn artwork_dir(&self) -> PathBuf {
        self.root.join("artwork")
    }

    pub fn lyrics_dir(&self) -> PathBuf {
        self.root.join("lyrics")
    }

    /// 读取已缓存的专辑封面字节及其本地路径（用于 GUI 纹理与 MPRIS2 `file://` 封面）。
    pub fn read_artwork(&self, url: &str) -> Option<(Vec<u8>, PathBuf)> {
        let stem = hash_artwork_url(url);
        let dir = self.artwork_dir();
        for ext in ["jpg", "png", "webp", "img"] {
            let candidate = dir.join(format!("{stem}.{ext}"));
            if let Ok(bytes) = fs::read(&candidate)
                && !bytes.is_empty()
            {
                return Some((bytes, candidate));
            }
        }
        None
    }

    /// 原子写入封面图片至 `$XDG_CACHE_HOME/hesper/artwork/`，并按魔数赋予扩展名。
    pub fn write_artwork(&self, url: &str, bytes: &[u8]) -> std::io::Result<PathBuf> {
        let dir = self.artwork_dir();
        fs::create_dir_all(&dir)?;
        let stem = hash_artwork_url(url);
        let ext = detect_image_extension(bytes);
        let target = dir.join(format!("{stem}.{ext}"));
        atomic_write_file(&target, bytes)?;
        Ok(target)
    }

    /// 读取已缓存的 Apple Music TTML 歌词全文。
    pub fn read_lyrics_ttml(&self, storefront: &str, song_id: &str) -> Option<String> {
        let path = self.lyrics_path(storefront, song_id);
        let raw = fs::read_to_string(path).ok()?;
        let trimmed = raw.trim();
        if trimmed.is_empty() { None } else { Some(raw) }
    }

    /// 原子写入 Apple Music TTML 歌词至 `$XDG_CACHE_HOME/hesper/lyrics/`。
    pub fn write_lyrics_ttml(
        &self,
        storefront: &str,
        song_id: &str,
        ttml: &str,
    ) -> std::io::Result<PathBuf> {
        let dir = self.lyrics_dir();
        fs::create_dir_all(&dir)?;
        let target = self.lyrics_path(storefront, song_id);
        atomic_write_file(&target, ttml.as_bytes())?;
        Ok(target)
    }

    /// 统计封面与歌词缓存的文件数及总字节数（不计入 `developer_token.json`）。
    pub fn stats(&self) -> CacheStats {
        let (artwork_files, artwork_bytes) = scan_dir_stats(&self.artwork_dir());
        let (lyrics_files, lyrics_bytes) = scan_dir_stats(&self.lyrics_dir());
        CacheStats {
            artwork_files,
            artwork_bytes,
            lyrics_files,
            lyrics_bytes,
        }
    }

    /// 清空 `artwork/` 与 `lyrics/` 磁盘缓存，并保留根目录下认证相关的 `developer_token.json`。
    pub fn clear_media_cache(&self) -> std::io::Result<CacheStats> {
        let cleared = self.stats();
        for dir in [self.artwork_dir(), self.lyrics_dir()] {
            if dir.exists() {
                fs::remove_dir_all(&dir)?;
            }
        }
        Ok(cleared)
    }

    fn lyrics_path(&self, storefront: &str, song_id: &str) -> PathBuf {
        let sf = sanitize_key_component(storefront);
        let id = sanitize_key_component(song_id);
        let sf_part = if sf.is_empty() { "us".to_string() } else { sf };
        let id_part = if id.is_empty() {
            "unknown".to_string()
        } else {
            id
        };
        self.lyrics_dir().join(format!("{sf_part}__{id_part}.ttml"))
    }
}

fn sanitize_key_component(raw: &str) -> String {
    raw.trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn hash_artwork_url(url: &str) -> String {
    // 双种子 64-bit FNV-1a 拼接为 128-bit 十六进制摘要（确定性、零额外依赖）。
    let h1 = fnv1a_64(url.as_bytes(), 0xcbf2_9ce4_8422_2325);
    let h2 = fnv1a_64(
        url.as_bytes(),
        0x8422_2325_cbf2_9ce4 ^ 0x9e37_79b9_7f4a_7c15,
    );
    format!("{h1:016x}{h2:016x}")
}

fn fnv1a_64(bytes: &[u8], init: u64) -> u64 {
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut hash = init;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(PRIME);
    }
    hash
}

fn detect_image_extension(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]) {
        "png"
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        "jpg"
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        "webp"
    } else {
        "img"
    }
}

fn scan_dir_stats(dir: &Path) -> (u64, u64) {
    let Ok(entries) = fs::read_dir(dir) else {
        return (0, 0);
    };
    let mut files = 0u64;
    let mut bytes = 0u64;
    for entry in entries.flatten() {
        let path = entry.path();
        if let Ok(meta) = entry.metadata() {
            if meta.is_file() {
                // 跳过未完成的临时文件统计
                if path.extension().and_then(|e| e.to_str()) == Some("tmp") {
                    continue;
                }
                files = files.saturating_add(1);
                bytes = bytes.saturating_add(meta.len());
            } else if meta.is_dir() {
                let (sub_f, sub_b) = scan_dir_stats(&path);
                files = files.saturating_add(sub_f);
                bytes = bytes.saturating_add(sub_b);
            }
        }
    }
    (files, bytes)
}

fn atomic_write_file(target: &Path, data: &[u8]) -> std::io::Result<()> {
    let tmp = target.with_extension(format!("tmp.{}", std::process::id()));
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(&tmp)?;
    file.write_all(data)?;
    file.sync_all()?;
    fs::rename(&tmp, target)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::generate_random_device_id;

    fn temp_cache() -> XdgCacheStore {
        let dir = std::env::temp_dir().join(format!(
            "hesper-cache-test-{}-{}",
            std::process::id(),
            generate_random_device_id()
        ));
        XdgCacheStore::at(dir)
    }

    #[test]
    fn artwork_and_lyrics_roundtrip_stats_and_clear_preserves_dev_token() {
        let store = temp_cache();
        fs::create_dir_all(store.root_dir()).expect("create root");
        let token_path = store.root_dir().join("developer_token.json");
        fs::write(&token_path, r#"{"token":"keep-me"}"#).expect("write token");

        let jpg = vec![0xff, 0xd8, 0xff, 0xe0, 1, 2, 3, 4];
        let png = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 9, 8];
        let art_path = store
            .write_artwork("https://example.com/a.jpg", &jpg)
            .expect("write jpg");
        assert_eq!(art_path.extension().and_then(|e| e.to_str()), Some("jpg"));
        let png_path = store
            .write_artwork("https://example.com/b.png", &png)
            .expect("write png");
        assert_eq!(png_path.extension().and_then(|e| e.to_str()), Some("png"));

        let (read_jpg, read_path) = store
            .read_artwork("https://example.com/a.jpg")
            .expect("read cached jpg");
        assert_eq!(read_jpg, jpg);
        assert_eq!(read_path, art_path);

        let ttml =
            "<tt><body><div><p begin=\"00:01.000\" end=\"00:02.000\">Hi</p></div></body></tt>";
        let lyric_path = store
            .write_lyrics_ttml("jp", "../weird/id?1", ttml)
            .expect("write ttml");
        assert!(
            lyric_path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| !n.contains(".."))
        );
        assert_eq!(
            store.read_lyrics_ttml("jp", "../weird/id?1").as_deref(),
            Some(ttml)
        );

        let st = store.stats();
        assert_eq!(st.artwork_files, 2);
        assert_eq!(st.artwork_bytes, (jpg.len() + png.len()) as u64);
        assert_eq!(st.lyrics_files, 1);
        assert_eq!(st.lyrics_bytes, ttml.len() as u64);
        assert_eq!(st.total_files(), 3);

        let cleared = store.clear_media_cache().expect("clear");
        assert_eq!(cleared, st);
        assert_eq!(store.stats(), CacheStats::default());
        assert!(token_path.exists(), "developer_token.json must remain");

        let _ = fs::remove_dir_all(store.root_dir());
    }

    #[test]
    fn formats_human_sizes() {
        assert_eq!(format_human_size(0), "0 B");
        assert_eq!(format_human_size(512), "512 B");
        assert_eq!(format_human_size(2048), "2.0 KiB");
        assert_eq!(format_human_size(3 * 1024 * 1024), "3.00 MiB");
    }
}
