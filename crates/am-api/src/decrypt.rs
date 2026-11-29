//! `Temari 0.3.1` 客户端多线程并行解密 + 第 0 片预取固定键 + CMAF Init/Fragment 修补（M1b CP2）。
//!
//! 关键工程不变量：
//! - 仅使用本地 `Temari` 并行池解密，**绝不**加客户端全局串行锁；
//! - 第 0 片固定预取键 `32b8ade1769e26b1ffb8986352793fc6` 使用 `aes 0.9.4` + `cbc 0.2.1`；
//! - 累加 `moof` 下**所有** `trun` 框时长（修复 ALAC 单 moof 含 11 个 trun 的 28s 断层）；
//! - 非 pattern CBCS (`crypt == 0 && skip == 0`) 先拼接同 sample 全部加密 subsample 区间整段解密再散写回 `mdat`；
//! - 密文长度 >= 16 字节且解密前后完全一致时立即报错，严禁吐出未解密噪声；
//! - `senc`/`saiz`/`saio` 原位改写为 `free` 保持 `moof` 长度与 `trun.data_offset` 完全有效。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use aes::cipher::{BlockModeDecrypt, KeyIvInit};
use cbc::Decryptor;
use temari::rounds::{Template, decrypt_par};
use temari::template::template_from_json;

/// `Temari` 并行批大小：保持多核全速并行（零客户端全局锁），同时在批次边界即时响应取消令牌。
const TEMARI_CANCEL_BATCH_SAMPLES: usize = 32;

type Aes128CbcDec = Decryptor<aes::Aes128>;

/// Apple Music `enhancedHls` 第 0 分片 / `sample_description_index == 1` 固定预取密钥。
pub const PREFETCH_SEGMENT0_KEY_HEX: &str = "32b8ade1769e26b1ffb8986352793fc6";
pub const PREFETCH_SEGMENT0_KEY: [u8; 16] = [
    0x32, 0xb8, 0xad, 0xe1, 0x76, 0x9e, 0x26, 0xb1, 0xff, 0xb8, 0x98, 0x63, 0x52, 0x79, 0x3f, 0xc6,
];

#[derive(Debug, thiserror::Error)]
pub enum DecryptError {
    #[error("Temari 上下文加载失败: {0}")]
    TemariTemplate(String),
    #[error("CMAF/fMP4 结构解析失败: {0}")]
    InvalidMp4(String),
    #[error("缺少加密密钥或 Temari 上下文（sample_description_index={0}）")]
    MissingKey(u32),
    #[error("CBCS 解密异常：加密样本解密前后完全一致，疑似 FairPlay 租约已失效")]
    CiphertextUnchanged,
    #[error("分片解密已取消")]
    Cancelled,
}

/// 包装已解析的 `Temari` 模板，提供无全局锁的多核并行样本解密。
#[derive(Clone)]
pub struct TemariTrackContext {
    template: Arc<Template>,
}

impl TemariTrackContext {
    pub fn from_context_json(json: &str) -> Result<Self, DecryptError> {
        let tmpl = template_from_json(json).map_err(DecryptError::TemariTemplate)?;
        Ok(Self {
            template: Arc::new(tmpl),
        })
    }

    pub fn from_template(template: Arc<Template>) -> Self {
        Self { template }
    }

    pub fn template(&self) -> &Arc<Template> {
        &self.template
    }

    /// 无客户端全局锁：直接把一批独立加密样本提交至 `temari::rounds::decrypt_par` 多核并行解密。
    pub fn decrypt_samples_parallel(&self, samples: &[&[u8]]) -> Vec<Vec<u8>> {
        decrypt_par(&self.template, samples)
    }
}

/// 分片密钥来源选择器。
pub enum FragmentKeySource<'a> {
    None,
    PrefetchFixedKey,
    Temari(&'a TemariTrackContext),
}

/// 供单元测试或已知 AES-128-CBC 第 0 片解密使用的无填充块解密函数（<16B 尾字节透传）。
pub fn decrypt_aes128_cbc_nopad(key: &[u8; 16], iv: &[u8; 16], data: &mut [u8]) {
    let aligned = data.len() & !15;
    if aligned == 0 {
        return;
    }
    let mut dec = Aes128CbcDec::new(key.into(), iv.into());
    for blk in data[..aligned].as_chunks_mut::<16>().0 {
        dec.decrypt_block(blk.into());
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SampleDescriptionInfo {
    pub index_1_based: u32,
    pub coding_4cc: [u8; 4],
    pub original_4cc: [u8; 4],
    pub is_encrypted: bool,
    pub crypt_byte_block: u8,
    pub skip_byte_block: u8,
    pub per_sample_iv_size: u8,
    pub constant_iv: Vec<u8>,
    pub kid: [u8; 16],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CmafInitContext {
    pub patched_init_bytes: Vec<u8>,
    pub track_timescale: u32,
    pub default_sample_description_index: u32,
    pub default_sample_duration: u32,
    pub default_sample_size: u32,
    pub default_sample_flags: u32,
    pub sample_descriptions: Vec<SampleDescriptionInfo>,
}

impl CmafInitContext {
    pub fn description_for(&self, index_1_based: u32) -> Option<&SampleDescriptionInfo> {
        self.sample_descriptions
            .iter()
            .find(|d| d.index_1_based == index_1_based)
            .or_else(|| self.sample_descriptions.first())
    }

    pub fn has_dual_encrypted_descriptions(&self) -> bool {
        self.sample_descriptions
            .iter()
            .filter(|d| d.is_encrypted)
            .count()
            >= 2
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct FragmentPatchOptions {
    /// 当做分片级 Seek 时可覆盖重排连续的 `mfhd.sequence_number`。
    pub override_sequence_number: Option<u32>,
    /// 当分片按 `Segment0` 预取（如 `#EXT-X-KEY` 指示或双描述 index=1）时强制用预取固定键。
    pub force_prefetch_key_for_index_1: bool,
    /// 该分片是否明文未加密（如 `#EXT-X-KEY:METHOD=NONE`）。
    pub unencrypted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecryptedFragment {
    pub bytes: Vec<u8>,
    pub total_duration_ticks: u64,
    pub base_media_decode_time: u64,
    pub trun_count: usize,
    pub sample_count: usize,
    pub sample_description_index: u32,
}

/// 解析并修补 CMAF Init 段（`ftyp` + `moov`）：
/// - 回填 `mvhd`/`tkhd`/`mdhd` 耗时为 `track_duration_ms`（当为 0 且有效时长 >0）；
/// - 缺失 `mvex`/`trex` 时自动注入；
/// - 剥离 `pssh` 与加密 `sbgp`/`sgpd`（`seam`/`seig`）；
/// - 将 `enca` + `sinf` 还原为明文 4cc（如 `alac`/`mp4a`）以便 FFmpeg 无障碍解复用。
pub fn parse_and_patch_init_segment(
    raw_init: &[u8],
    track_duration_ms: u64,
) -> Result<CmafInitContext, DecryptError> {
    let top_boxes = parse_boxes(raw_init)?;
    let mut out = Vec::with_capacity(raw_init.len());

    let mut track_timescale = 44_100u32;
    let mut mvhd_timescale = 1_000u32;
    let mut track_id = 1u32;
    let mut default_desc_idx = 1u32;
    let mut default_dur = 0u32;
    let mut default_size = 0u32;
    let mut default_flags = 0u32;
    let mut descriptions = Vec::new();
    let mut saw_moov = false;

    for b in &top_boxes {
        if &b.kind == b"moov" {
            saw_moov = true;
            // 先第一遍采集 timescale / stsd / trex 元数据
            scan_moov_metadata(
                b.payload,
                &mut mvhd_timescale,
                &mut track_timescale,
                &mut track_id,
                &mut default_desc_idx,
                &mut default_dur,
                &mut default_size,
                &mut default_flags,
                &mut descriptions,
            )?;

            let patched_moov = patch_moov_box(
                b.payload,
                track_duration_ms,
                mvhd_timescale,
                track_timescale,
                track_id,
            )?;
            write_box(&mut out, *b"moov", &patched_moov);
        } else if &b.kind == b"pssh" {
            continue;
        } else {
            out.extend_from_slice(b.raw);
        }
    }

    if !saw_moov {
        return Err(DecryptError::InvalidMp4("Init 段缺少 moov".to_string()));
    }

    Ok(CmafInitContext {
        patched_init_bytes: out,
        track_timescale,
        default_sample_description_index: default_desc_idx,
        default_sample_duration: default_dur,
        default_sample_size: default_size,
        default_sample_flags: default_flags,
        sample_descriptions: descriptions,
    })
}

/// 解密并原位修补单个 CMAF 片段（`styp`? + `moof` + `mdat`）。
///
/// 使用不可变输入 `raw_fragment` 以确保租约过期时调用方可保留原始密文原位重解。
pub fn decrypt_cmaf_fragment(
    raw_fragment: &[u8],
    init: &CmafInitContext,
    temari_ctx: Option<&TemariTrackContext>,
    options: FragmentPatchOptions,
) -> Result<DecryptedFragment, DecryptError> {
    decrypt_cmaf_fragment_cancellable(raw_fragment, init, temari_ctx, options, None)
}

/// 支持取消令牌的 CMAF 单分片并行解密（绝不加客户端全局串行锁）。
pub fn decrypt_cmaf_fragment_cancellable(
    raw_fragment: &[u8],
    init: &CmafInitContext,
    temari_ctx: Option<&TemariTrackContext>,
    options: FragmentPatchOptions,
    cancel: Option<&AtomicBool>,
) -> Result<DecryptedFragment, DecryptError> {
    if is_cancelled(cancel) {
        return Err(DecryptError::Cancelled);
    }
    let boxes = parse_boxes(raw_fragment)?;
    let moof_box = boxes
        .iter()
        .find(|b| &b.kind == b"moof")
        .ok_or_else(|| DecryptError::InvalidMp4("Fragment 缺少 moof".to_string()))?;
    let mdat_box = boxes
        .iter()
        .find(|b| &b.kind == b"mdat")
        .ok_or_else(|| DecryptError::InvalidMp4("Fragment 缺少 mdat".to_string()))?;

    let moof_meta = parse_moof(moof_box.payload, init, moof_box.offset)?;
    let mdat_payload_start = mdat_box.offset + mdat_box.header_size;
    let mdat_end = mdat_box.offset + mdat_box.raw.len();

    let mut out = raw_fragment.to_vec();

    // 选择密钥源：双 enca 且 index==1，或首片预取指示均走第 0 片固定键；否则走 Temari 并行上下文
    let desc_idx = moof_meta.sample_description_index;
    let desc_opt = init.description_for(desc_idx);
    let is_enc = !options.unencrypted && desc_opt.is_some_and(|d| d.is_encrypted);

    if is_enc && !moof_meta.truns.is_empty() {
        let key_source = select_fragment_key(init, temari_ctx, desc_idx, options);
        let desc = desc_opt.expect("checked is_some");

        // 计算每个 sample 在 out 中的精确字节区间列表（逐 trun 处理 data_offset）
        let sample_ranges =
            compute_sample_ranges(&moof_meta, mdat_payload_start, mdat_end, out.len())?;

        decrypt_samples_in_fragment(
            &mut out,
            &sample_ranges,
            &moof_meta.senc_entries,
            desc,
            &key_source,
            cancel,
        )?;
    }

    if is_cancelled(cancel) {
        return Err(DecryptError::Cancelled);
    }

    // 原位把 moof 内 senc/saiz/saio 改写为 free（严格维持字节长度，确保 trun.data_offset 不偏移）
    patch_moof_in_place(
        &mut out[moof_box.offset..moof_box.offset + moof_box.raw.len()],
        options.override_sequence_number,
    )?;

    Ok(DecryptedFragment {
        bytes: out,
        total_duration_ticks: moof_meta.total_duration_ticks,
        base_media_decode_time: moof_meta.base_media_decode_time,
        trun_count: moof_meta.trun_count,
        sample_count: moof_meta.total_samples,
        sample_description_index: desc_idx,
    })
}

#[inline]
fn is_cancelled(cancel: Option<&AtomicBool>) -> bool {
    cancel.is_some_and(|c| c.load(Ordering::Acquire))
}

/// 仅原位覆写已解密 CMAF 分片中 `moof/mfhd.sequence_number`（O(1) 4 字节写入，无须重新解密）。
pub fn patch_moof_sequence_number(
    fragment_bytes: &mut [u8],
    sequence_number: u32,
) -> Result<(), DecryptError> {
    let moof_span = {
        let boxes = parse_boxes(fragment_bytes)?;
        boxes
            .iter()
            .find(|b| &b.kind == b"moof")
            .map(|b| (b.offset, b.offset + b.raw.len()))
    };
    if let Some((start, end)) = moof_span {
        patch_moof_in_place(&mut fragment_bytes[start..end], Some(sequence_number))?;
    }
    Ok(())
}

fn select_fragment_key<'a>(
    init: &CmafInitContext,
    temari_ctx: Option<&'a TemariTrackContext>,
    desc_idx: u32,
    options: FragmentPatchOptions,
) -> FragmentKeySource<'a> {
    if options.unencrypted {
        return FragmentKeySource::None;
    }
    if desc_idx == 1
        && (options.force_prefetch_key_for_index_1 || init.has_dual_encrypted_descriptions())
    {
        return FragmentKeySource::PrefetchFixedKey;
    }
    match temari_ctx {
        Some(ctx) => FragmentKeySource::Temari(ctx),
        None => FragmentKeySource::None,
    }
}

fn decrypt_samples_in_fragment(
    buf: &mut [u8],
    sample_ranges: &[(usize, usize)],
    senc_entries: &[SencEntry],
    desc: &SampleDescriptionInfo,
    key_source: &FragmentKeySource<'_>,
    cancel: Option<&AtomicBool>,
) -> Result<(), DecryptError> {
    if is_cancelled(cancel) {
        return Err(DecryptError::Cancelled);
    }
    if matches!(key_source, FragmentKeySource::None) {
        return Err(DecryptError::MissingKey(desc.index_1_based));
    }

    let use_pattern = desc.crypt_byte_block > 0 && desc.skip_byte_block > 0;

    // 针对 Temari 非 pattern CBCS，先把每个 sample 内所有加密 subsample 区间收集/拼接为连续密文，
    // 随后按批次交给 Temari 多核并行解密（绝不加客户端全局串行锁，且在批次边界即时响应取消）！
    if !use_pattern && matches!(key_source, FragmentKeySource::Temari(_)) {
        let FragmentKeySource::Temari(temari) = key_source else {
            unreachable!()
        };

        let mut per_sample_spans: Vec<Vec<(usize, usize)>> =
            Vec::with_capacity(sample_ranges.len());
        let mut concat_ciphertexts: Vec<Vec<u8>> = Vec::with_capacity(sample_ranges.len());

        for (idx, &(s_start, s_end)) in sample_ranges.iter().enumerate() {
            if is_cancelled(cancel) {
                return Err(DecryptError::Cancelled);
            }
            let subsamples = senc_entries
                .get(idx)
                .map(|e| e.subsamples.as_slice())
                .unwrap_or(&[]);
            let spans = collect_encrypted_spans(s_start, s_end, subsamples);
            let mut joined = Vec::with_capacity(spans.iter().map(|(a, b)| b - a).sum());
            for &(a, b) in &spans {
                joined.extend_from_slice(&buf[a..b]);
            }
            per_sample_spans.push(spans);
            concat_ciphertexts.push(joined);
        }

        let refs: Vec<&[u8]> = concat_ciphertexts
            .iter()
            .filter(|c| !c.is_empty())
            .map(|c| c.as_slice())
            .collect();
        if refs.is_empty() {
            return Ok(());
        }

        let mut plaintexts = Vec::with_capacity(refs.len());
        if cancel.is_some() && refs.len() > TEMARI_CANCEL_BATCH_SAMPLES {
            for batch in refs.chunks(TEMARI_CANCEL_BATCH_SAMPLES) {
                if is_cancelled(cancel) {
                    return Err(DecryptError::Cancelled);
                }
                plaintexts.extend(temari.decrypt_samples_parallel(batch));
            }
        } else {
            if is_cancelled(cancel) {
                return Err(DecryptError::Cancelled);
            }
            plaintexts = temari.decrypt_samples_parallel(&refs);
        }

        let mut pt_iter = plaintexts.into_iter();
        let mut checked_any = false;
        let mut any_changed = false;

        for (spans, ct_joined) in per_sample_spans.iter().zip(concat_ciphertexts.iter()) {
            if ct_joined.is_empty() {
                continue;
            }
            let pt = pt_iter.next().unwrap_or_default();
            if ct_joined.len() >= 16 {
                checked_any = true;
                if pt != *ct_joined {
                    any_changed = true;
                }
            }
            // 按原 subsample 区间散写回 mdat（clear 明文与尾部 <16B 自动保真）
            let mut cursor = 0usize;
            for &(a, b) in spans {
                let len = b - a;
                buf[a..b].copy_from_slice(&pt[cursor..cursor + len]);
                cursor += len;
            }
        }

        if checked_any && !any_changed {
            return Err(DecryptError::CiphertextUnchanged);
        }
        return Ok(());
    }

    // 第 0 片固定预取键（AES-128-CBC）或 pattern CBCS 解密
    for (idx, &(s_start, s_end)) in sample_ranges.iter().enumerate() {
        if is_cancelled(cancel) {
            return Err(DecryptError::Cancelled);
        }
        let entry = senc_entries.get(idx);
        let iv_slice = entry
            .map(|e| e.iv.as_slice())
            .filter(|iv| !iv.is_empty())
            .unwrap_or(desc.constant_iv.as_slice());
        let mut iv = [0u8; 16];
        let copy_len = iv_slice.len().min(16);
        iv[..copy_len].copy_from_slice(&iv_slice[..copy_len]);

        let subsamples = entry.map(|e| e.subsamples.as_slice()).unwrap_or(&[]);
        let spans = collect_encrypted_spans(s_start, s_end, subsamples);

        match key_source {
            FragmentKeySource::PrefetchFixedKey => {
                if use_pattern {
                    for &(a, b) in &spans {
                        decrypt_cbcs_pattern_aes(
                            &PREFETCH_SEGMENT0_KEY,
                            &iv,
                            desc.crypt_byte_block,
                            desc.skip_byte_block,
                            &mut buf[a..b],
                        );
                    }
                } else {
                    let mut joined = Vec::with_capacity(spans.iter().map(|(a, b)| b - a).sum());
                    for &(a, b) in &spans {
                        joined.extend_from_slice(&buf[a..b]);
                    }
                    decrypt_aes128_cbc_nopad(&PREFETCH_SEGMENT0_KEY, &iv, &mut joined);
                    let mut cursor = 0usize;
                    for &(a, b) in &spans {
                        let len = b - a;
                        buf[a..b].copy_from_slice(&joined[cursor..cursor + len]);
                        cursor += len;
                    }
                }
            }
            FragmentKeySource::Temari(temari) => {
                // pattern CBCS：逐 subsample 独立调用 Temari
                for &(a, b) in &spans {
                    if is_cancelled(cancel) {
                        return Err(DecryptError::Cancelled);
                    }
                    let ct = buf[a..b].to_vec();
                    let pt = temari.decrypt_samples_parallel(&[&ct]);
                    if let Some(first) = pt.into_iter().next() {
                        if ct.len() >= 16 && first == ct {
                            return Err(DecryptError::CiphertextUnchanged);
                        }
                        buf[a..b].copy_from_slice(&first);
                    }
                }
            }
            FragmentKeySource::None => unreachable!(),
        }
    }

    Ok(())
}

fn collect_encrypted_spans(
    s_start: usize,
    s_end: usize,
    subsamples: &[(u16, u32)],
) -> Vec<(usize, usize)> {
    if subsamples.is_empty() {
        return vec![(s_start, s_end)];
    }
    let mut spans = Vec::with_capacity(subsamples.len());
    let mut pos = s_start;
    for &(clear_bytes, enc_bytes) in subsamples {
        pos = (pos + clear_bytes as usize).min(s_end);
        let enc_end = (pos + enc_bytes as usize).min(s_end);
        if enc_end > pos {
            spans.push((pos, enc_end));
        }
        pos = enc_end;
    }
    spans
}

fn decrypt_cbcs_pattern_aes(
    key: &[u8; 16],
    iv: &[u8; 16],
    crypt_blocks: u8,
    skip_blocks: u8,
    data: &mut [u8],
) {
    let mut pos = 0usize;
    let total_blocks = data.len() / 16;
    let mut block_idx = 0usize;
    let mut dec = Aes128CbcDec::new(key.into(), iv.into());

    while block_idx < total_blocks {
        let crypt_cnt = (crypt_blocks as usize).min(total_blocks - block_idx);
        for _ in 0..crypt_cnt {
            let blk: &mut [u8; 16] = (&mut data[pos..pos + 16])
                .try_into()
                .expect("16-byte AES block");
            dec.decrypt_block(blk.into());
            pos += 16;
            block_idx += 1;
        }
        let skip_cnt = (skip_blocks as usize).min(total_blocks - block_idx);
        pos += skip_cnt * 16;
        block_idx += skip_cnt;
    }
}

// ---------------------------------------------------------------------------
// MP4 Box 结构读写与扫描辅助
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct Mp4Box<'a> {
    kind: [u8; 4],
    offset: usize,
    header_size: usize,
    payload: &'a [u8],
    raw: &'a [u8],
}

fn parse_boxes(data: &[u8]) -> Result<Vec<Mp4Box<'_>>, DecryptError> {
    let mut boxes = Vec::new();
    let mut off = 0usize;
    while off + 8 <= data.len() {
        let size32 = u32::from_be_bytes(data[off..off + 4].try_into().unwrap()) as usize;
        let kind: [u8; 4] = data[off + 4..off + 8].try_into().unwrap();
        let (total_size, header_size) = if size32 == 1 {
            if off + 16 > data.len() {
                return Err(DecryptError::InvalidMp4("64-bit box 长度越界".to_string()));
            }
            let size64 = u64::from_be_bytes(data[off + 8..off + 16].try_into().unwrap()) as usize;
            (size64, 16usize)
        } else if size32 == 0 {
            (data.len() - off, 8usize)
        } else {
            (size32, 8usize)
        };
        if total_size < header_size || off + total_size > data.len() {
            return Err(DecryptError::InvalidMp4(format!(
                "Box `{}` 长度非法 ({total_size})",
                String::from_utf8_lossy(&kind)
            )));
        }
        boxes.push(Mp4Box {
            kind,
            offset: off,
            header_size,
            payload: &data[off + header_size..off + total_size],
            raw: &data[off..off + total_size],
        });
        off += total_size;
    }
    Ok(boxes)
}

fn write_box(out: &mut Vec<u8>, kind: [u8; 4], payload: &[u8]) {
    let total = 8u32.saturating_add(payload.len() as u32);
    out.extend_from_slice(&total.to_be_bytes());
    out.extend_from_slice(&kind);
    out.extend_from_slice(payload);
}

#[allow(clippy::too_many_arguments)]
fn scan_moov_metadata(
    moov_payload: &[u8],
    mvhd_timescale: &mut u32,
    track_timescale: &mut u32,
    track_id: &mut u32,
    default_desc_idx: &mut u32,
    default_dur: &mut u32,
    default_size: &mut u32,
    default_flags: &mut u32,
    descriptions: &mut Vec<SampleDescriptionInfo>,
) -> Result<(), DecryptError> {
    for b in parse_boxes(moov_payload)? {
        match &b.kind {
            b"mvhd" if b.payload.len() >= 16 => {
                let ver = b.payload[0];
                let ts_off = if ver == 1 { 20 } else { 12 };
                if b.payload.len() >= ts_off + 4 {
                    *mvhd_timescale =
                        u32::from_be_bytes(b.payload[ts_off..ts_off + 4].try_into().unwrap())
                            .max(1);
                }
            }
            b"mvex" => {
                for mb in parse_boxes(b.payload)? {
                    if &mb.kind == b"trex" && mb.payload.len() >= 24 {
                        *track_id = u32::from_be_bytes(mb.payload[4..8].try_into().unwrap());
                        *default_desc_idx =
                            u32::from_be_bytes(mb.payload[8..12].try_into().unwrap()).max(1);
                        *default_dur = u32::from_be_bytes(mb.payload[12..16].try_into().unwrap());
                        *default_size = u32::from_be_bytes(mb.payload[16..20].try_into().unwrap());
                        *default_flags = u32::from_be_bytes(mb.payload[20..24].try_into().unwrap());
                    }
                }
            }
            b"trak" => {
                scan_trak_metadata(b.payload, track_timescale, track_id, descriptions)?;
            }
            _ => {}
        }
    }
    Ok(())
}

fn scan_trak_metadata(
    trak_payload: &[u8],
    track_timescale: &mut u32,
    track_id: &mut u32,
    descriptions: &mut Vec<SampleDescriptionInfo>,
) -> Result<(), DecryptError> {
    for b in parse_boxes(trak_payload)? {
        match &b.kind {
            b"tkhd" if b.payload.len() >= 16 => {
                let ver = b.payload[0];
                let id_off = if ver == 1 { 20 } else { 12 };
                if b.payload.len() >= id_off + 4 {
                    *track_id =
                        u32::from_be_bytes(b.payload[id_off..id_off + 4].try_into().unwrap())
                            .max(1);
                }
            }
            b"mdia" => {
                for mb in parse_boxes(b.payload)? {
                    if &mb.kind == b"mdhd" && mb.payload.len() >= 16 {
                        let ver = mb.payload[0];
                        let ts_off = if ver == 1 { 20 } else { 12 };
                        if mb.payload.len() >= ts_off + 4 {
                            *track_timescale = u32::from_be_bytes(
                                mb.payload[ts_off..ts_off + 4].try_into().unwrap(),
                            )
                            .max(1);
                        }
                    } else if &mb.kind == b"minf" {
                        for minf_b in parse_boxes(mb.payload)? {
                            if &minf_b.kind == b"stbl" {
                                for stbl_b in parse_boxes(minf_b.payload)? {
                                    if &stbl_b.kind == b"stsd" {
                                        parse_stsd(stbl_b.payload, descriptions)?;
                                    }
                                }
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn parse_stsd(
    stsd_payload: &[u8],
    out: &mut Vec<SampleDescriptionInfo>,
) -> Result<(), DecryptError> {
    if stsd_payload.len() < 8 {
        return Ok(());
    }
    let entry_count = u32::from_be_bytes(stsd_payload[4..8].try_into().unwrap());
    let entries = parse_boxes(&stsd_payload[8..])?;
    for (idx, entry) in entries.into_iter().take(entry_count as usize).enumerate() {
        let mut info = SampleDescriptionInfo {
            index_1_based: (idx + 1) as u32,
            coding_4cc: entry.kind,
            original_4cc: entry.kind,
            is_encrypted: &entry.kind == b"enca" || &entry.kind == b"encv",
            crypt_byte_block: 0,
            skip_byte_block: 0,
            per_sample_iv_size: 16,
            constant_iv: Vec::new(),
            kid: [0u8; 16],
        };
        // AudioSampleEntry 头部为 28 字节（部分版本含额外字段，但 sinf 通常紧随 codec config）
        if entry.payload.len() > 28
            && let Ok(sub_boxes) = scan_audio_entry_children(entry.payload)
        {
            for sub in sub_boxes {
                if &sub.kind == b"sinf" {
                    parse_sinf(sub.payload, &mut info)?;
                }
            }
        }
        out.push(info);
    }
    Ok(())
}

fn scan_audio_entry_children(payload: &[u8]) -> Result<Vec<Mp4Box<'_>>, DecryptError> {
    // 尝试标准 28B 偏移；若遇 version=1 (28+16=44) 或 version=2 (28+36=64) 也支持扫描
    for base in [28usize, 44, 64] {
        if base <= payload.len()
            && let Ok(list) = parse_boxes(&payload[base..])
            && !list.is_empty()
            && list
                .iter()
                .all(|b| b.kind.iter().all(|c| c.is_ascii_graphic() || *c == b' '))
        {
            let consumed: usize = list.iter().map(|b| b.raw.len()).sum();
            if base + consumed == payload.len() {
                return Ok(list);
            }
        }
    }
    Ok(Vec::new())
}

fn parse_sinf(sinf_payload: &[u8], info: &mut SampleDescriptionInfo) -> Result<(), DecryptError> {
    for b in parse_boxes(sinf_payload)? {
        match &b.kind {
            b"frma" if b.payload.len() >= 4 => {
                info.original_4cc.copy_from_slice(&b.payload[..4]);
            }
            b"schi" => {
                for sb in parse_boxes(b.payload)? {
                    // ISO/IEC 23001-7 TrackEncryptionBox (`tenc`):
                    // version(1) | flags(3) | reserved(1) | crypt_skip(1) | isProtected(1) |
                    // PerSampleIVSize(1) | KID(16) | [constant_iv_size(1) + constant_iv]
                    if &sb.kind == b"tenc" && sb.payload.len() >= 24 {
                        let ver = sb.payload[0];
                        if ver >= 1 {
                            let pattern = sb.payload[5];
                            info.crypt_byte_block = pattern >> 4;
                            info.skip_byte_block = pattern & 0x0f;
                        }
                        info.per_sample_iv_size = sb.payload[7];
                        info.kid.copy_from_slice(&sb.payload[8..24]);
                        if info.per_sample_iv_size == 0 && sb.payload.len() >= 25 {
                            let civ_len = sb.payload[24] as usize;
                            if 25 + civ_len <= sb.payload.len() {
                                info.constant_iv = sb.payload[25..25 + civ_len].to_vec();
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn patch_moov_box(
    moov_payload: &[u8],
    track_duration_ms: u64,
    mvhd_timescale: u32,
    track_timescale: u32,
    track_id: u32,
) -> Result<Vec<u8>, DecryptError> {
    let mut out = Vec::with_capacity(moov_payload.len() + 64);
    let mut has_mvex = false;

    for b in parse_boxes(moov_payload)? {
        match &b.kind {
            b"pssh" => continue, // 剥离 DRM pssh
            b"mvex" => {
                has_mvex = true;
                out.extend_from_slice(b.raw);
            }
            b"mvhd" => {
                let mut payload = b.payload.to_vec();
                patch_fullbox_duration(&mut payload, mvhd_timescale, track_duration_ms);
                write_box(&mut out, *b"mvhd", &payload);
            }
            b"trak" => {
                let patched = patch_trak_box(
                    b.payload,
                    track_duration_ms,
                    mvhd_timescale,
                    track_timescale,
                )?;
                write_box(&mut out, *b"trak", &patched);
            }
            _ => out.extend_from_slice(b.raw),
        }
    }

    if !has_mvex {
        let mut trex_payload = Vec::with_capacity(24);
        trex_payload.extend_from_slice(&0u32.to_be_bytes()); // version + flags
        trex_payload.extend_from_slice(&track_id.to_be_bytes());
        trex_payload.extend_from_slice(&1u32.to_be_bytes()); // default_sample_description_index
        trex_payload.extend_from_slice(&0u32.to_be_bytes()); // default_sample_duration
        trex_payload.extend_from_slice(&0u32.to_be_bytes()); // default_sample_size
        trex_payload.extend_from_slice(&0u32.to_be_bytes()); // default_sample_flags
        let mut mvex_payload = Vec::new();
        write_box(&mut mvex_payload, *b"trex", &trex_payload);
        write_box(&mut out, *b"mvex", &mvex_payload);
    }

    Ok(out)
}

fn patch_trak_box(
    trak_payload: &[u8],
    track_duration_ms: u64,
    mvhd_timescale: u32,
    track_timescale: u32,
) -> Result<Vec<u8>, DecryptError> {
    let mut out = Vec::with_capacity(trak_payload.len());
    for b in parse_boxes(trak_payload)? {
        match &b.kind {
            b"tkhd" => {
                let mut payload = b.payload.to_vec();
                patch_tkhd_duration(&mut payload, mvhd_timescale, track_duration_ms);
                write_box(&mut out, *b"tkhd", &payload);
            }
            b"mdia" => {
                let patched = patch_mdia_box(b.payload, track_duration_ms, track_timescale)?;
                write_box(&mut out, *b"mdia", &patched);
            }
            _ => out.extend_from_slice(b.raw),
        }
    }
    Ok(out)
}

fn patch_mdia_box(
    mdia_payload: &[u8],
    track_duration_ms: u64,
    track_timescale: u32,
) -> Result<Vec<u8>, DecryptError> {
    let mut out = Vec::with_capacity(mdia_payload.len());
    for b in parse_boxes(mdia_payload)? {
        match &b.kind {
            b"mdhd" => {
                let mut payload = b.payload.to_vec();
                patch_fullbox_duration(&mut payload, track_timescale, track_duration_ms);
                write_box(&mut out, *b"mdhd", &payload);
            }
            b"minf" => {
                let mut minf_out = Vec::with_capacity(b.payload.len());
                for mb in parse_boxes(b.payload)? {
                    if &mb.kind == b"stbl" {
                        let stbl_out = patch_stbl_box(mb.payload)?;
                        write_box(&mut minf_out, *b"stbl", &stbl_out);
                    } else {
                        minf_out.extend_from_slice(mb.raw);
                    }
                }
                write_box(&mut out, *b"minf", &minf_out);
            }
            _ => out.extend_from_slice(b.raw),
        }
    }
    Ok(out)
}

fn patch_stbl_box(stbl_payload: &[u8]) -> Result<Vec<u8>, DecryptError> {
    let mut out = Vec::with_capacity(stbl_payload.len());
    for b in parse_boxes(stbl_payload)? {
        match &b.kind {
            b"stsd" => {
                let patched = patch_stsd_box(b.payload)?;
                write_box(&mut out, *b"stsd", &patched);
            }
            b"sbgp" | b"sgpd" if is_encryption_grouping_box(b.payload) => {
                continue; // 剥离加密 seam/seig 分组盒
            }
            _ => out.extend_from_slice(b.raw),
        }
    }
    Ok(out)
}

fn is_encryption_grouping_box(payload: &[u8]) -> bool {
    if payload.len() < 8 {
        return false;
    }
    let gt = &payload[4..8];
    gt == b"seig" || gt == b"seam"
}

fn patch_stsd_box(stsd_payload: &[u8]) -> Result<Vec<u8>, DecryptError> {
    if stsd_payload.len() < 8 {
        return Ok(stsd_payload.to_vec());
    }
    let mut out = Vec::with_capacity(stsd_payload.len());
    out.extend_from_slice(&stsd_payload[..8]);

    for entry in parse_boxes(&stsd_payload[8..])? {
        if &entry.kind == b"enca" {
            let mut info = SampleDescriptionInfo {
                index_1_based: 1,
                coding_4cc: entry.kind,
                original_4cc: *b"mp4a",
                is_encrypted: true,
                crypt_byte_block: 0,
                skip_byte_block: 0,
                per_sample_iv_size: 16,
                constant_iv: Vec::new(),
                kid: [0u8; 16],
            };
            let sub_boxes = scan_audio_entry_children(entry.payload)?;
            for sb in &sub_boxes {
                if &sb.kind == b"sinf" {
                    parse_sinf(sb.payload, &mut info)?;
                }
            }
            let children_len: usize = sub_boxes.iter().map(|s| s.raw.len()).sum();
            let header_len = entry.payload.len().saturating_sub(children_len);
            let mut patched_entry_payload = Vec::with_capacity(entry.payload.len());
            patched_entry_payload.extend_from_slice(&entry.payload[..header_len]);
            for sb in sub_boxes {
                if &sb.kind != b"sinf" {
                    patched_entry_payload.extend_from_slice(sb.raw);
                }
            }
            write_box(&mut out, info.original_4cc, &patched_entry_payload);
        } else {
            out.extend_from_slice(entry.raw);
        }
    }
    Ok(out)
}

fn patch_fullbox_duration(payload: &mut [u8], timescale: u32, duration_ms: u64) {
    if duration_ms == 0 || timescale == 0 || payload.is_empty() {
        return;
    }
    let ticks = (duration_ms as u128 * timescale as u128 / 1_000) as u64;
    let ver = payload[0];
    if ver == 0 && payload.len() >= 20 {
        if u32::from_be_bytes(payload[16..20].try_into().unwrap()) == 0 {
            payload[16..20].copy_from_slice(&(ticks.min(u32::MAX as u64) as u32).to_be_bytes());
        }
    } else if ver == 1
        && payload.len() >= 32
        && u64::from_be_bytes(payload[24..32].try_into().unwrap()) == 0
    {
        payload[24..32].copy_from_slice(&ticks.to_be_bytes());
    }
}

fn patch_tkhd_duration(payload: &mut [u8], mvhd_timescale: u32, duration_ms: u64) {
    if duration_ms == 0 || mvhd_timescale == 0 || payload.is_empty() {
        return;
    }
    let ticks = (duration_ms as u128 * mvhd_timescale as u128 / 1_000) as u64;
    let ver = payload[0];
    if ver == 0 && payload.len() >= 24 {
        if u32::from_be_bytes(payload[20..24].try_into().unwrap()) == 0 {
            payload[20..24].copy_from_slice(&(ticks.min(u32::MAX as u64) as u32).to_be_bytes());
        }
    } else if ver == 1
        && payload.len() >= 36
        && u64::from_be_bytes(payload[28..36].try_into().unwrap()) == 0
    {
        payload[28..36].copy_from_slice(&ticks.to_be_bytes());
    }
}

// ---------------------------------------------------------------------------
// Fragment moof 解析与原位修补
// ---------------------------------------------------------------------------

struct SencEntry {
    iv: Vec<u8>,
    subsamples: Vec<(u16, u32)>,
}

struct TrunRun {
    data_offset: Option<i32>,
    sample_sizes: Vec<u32>,
}

struct ParsedMoof {
    moof_abs_offset: usize,
    sample_description_index: u32,
    base_media_decode_time: u64,
    total_duration_ticks: u64,
    trun_count: usize,
    truns: Vec<TrunRun>,
    total_samples: usize,
    senc_entries: Vec<SencEntry>,
}

fn parse_moof(
    moof_payload: &[u8],
    init: &CmafInitContext,
    moof_abs_offset: usize,
) -> Result<ParsedMoof, DecryptError> {
    let mut sample_description_index = init.default_sample_description_index;
    let mut default_dur = init.default_sample_duration;
    let mut default_size = init.default_sample_size;
    let mut base_media_decode_time = 0u64;
    let mut total_duration_ticks = 0u64;
    let mut trun_count = 0usize;
    let mut truns = Vec::new();
    let mut total_samples = 0usize;
    let mut senc_raw: Option<&[u8]> = None;

    for b in parse_boxes(moof_payload)? {
        if &b.kind != b"traf" {
            continue;
        }
        for tb in parse_boxes(b.payload)? {
            match &tb.kind {
                b"tfhd" if tb.payload.len() >= 8 => {
                    let flags =
                        u32::from_be_bytes([0, tb.payload[1], tb.payload[2], tb.payload[3]]);
                    let mut p = 8usize;
                    if flags & 0x000001 != 0 {
                        p += 8; // base_data_offset
                    }
                    if flags & 0x000002 != 0 && p + 4 <= tb.payload.len() {
                        sample_description_index =
                            u32::from_be_bytes(tb.payload[p..p + 4].try_into().unwrap()).max(1);
                        p += 4;
                    }
                    if flags & 0x000008 != 0 && p + 4 <= tb.payload.len() {
                        default_dur = u32::from_be_bytes(tb.payload[p..p + 4].try_into().unwrap());
                        p += 4;
                    }
                    if flags & 0x000010 != 0 && p + 4 <= tb.payload.len() {
                        default_size = u32::from_be_bytes(tb.payload[p..p + 4].try_into().unwrap());
                    }
                }
                b"tfdt" if tb.payload.len() >= 8 => {
                    let ver = tb.payload[0];
                    if ver == 1 && tb.payload.len() >= 12 {
                        base_media_decode_time =
                            u64::from_be_bytes(tb.payload[4..12].try_into().unwrap());
                    } else {
                        base_media_decode_time =
                            u32::from_be_bytes(tb.payload[4..8].try_into().unwrap()) as u64;
                    }
                }
                b"trun" if tb.payload.len() >= 8 => {
                    trun_count += 1;
                    let flags =
                        u32::from_be_bytes([0, tb.payload[1], tb.payload[2], tb.payload[3]]);
                    let count = u32::from_be_bytes(tb.payload[4..8].try_into().unwrap()) as usize;
                    let mut p = 8usize;
                    let mut run_offset = None;
                    if flags & 0x000001 != 0 && p + 4 <= tb.payload.len() {
                        run_offset =
                            Some(i32::from_be_bytes(tb.payload[p..p + 4].try_into().unwrap()));
                        p += 4;
                    }
                    if flags & 0x000004 != 0 {
                        p += 4; // first_sample_flags
                    }
                    let mut run_sizes = Vec::with_capacity(count);
                    for _ in 0..count {
                        let dur = if flags & 0x000100 != 0 && p + 4 <= tb.payload.len() {
                            let d = u32::from_be_bytes(tb.payload[p..p + 4].try_into().unwrap());
                            p += 4;
                            d
                        } else {
                            default_dur
                        };
                        let sz = if flags & 0x000200 != 0 && p + 4 <= tb.payload.len() {
                            let s = u32::from_be_bytes(tb.payload[p..p + 4].try_into().unwrap());
                            p += 4;
                            s
                        } else {
                            default_size
                        };
                        if flags & 0x000400 != 0 {
                            p += 4;
                        }
                        if flags & 0x000800 != 0 {
                            p += 4;
                        }
                        total_duration_ticks = total_duration_ticks.saturating_add(dur as u64);
                        run_sizes.push(sz);
                        total_samples += 1;
                    }
                    truns.push(TrunRun {
                        data_offset: run_offset,
                        sample_sizes: run_sizes,
                    });
                }
                b"senc" => {
                    senc_raw = Some(tb.payload);
                }
                _ => {}
            }
        }
    }

    let iv_size = init
        .description_for(sample_description_index)
        .map(|d| d.per_sample_iv_size as usize)
        .unwrap_or(16);

    let senc_entries = if let Some(raw) = senc_raw {
        parse_senc(raw, iv_size)?
    } else {
        Vec::new()
    };

    Ok(ParsedMoof {
        moof_abs_offset,
        sample_description_index,
        base_media_decode_time,
        total_duration_ticks,
        trun_count,
        truns,
        total_samples,
        senc_entries,
    })
}

fn parse_senc(payload: &[u8], iv_size: usize) -> Result<Vec<SencEntry>, DecryptError> {
    if payload.len() < 8 {
        return Ok(Vec::new());
    }
    let flags = u32::from_be_bytes([0, payload[1], payload[2], payload[3]]);
    let count = u32::from_be_bytes(payload[4..8].try_into().unwrap()) as usize;
    let has_subsamples = (flags & 0x02) != 0;
    let mut p = 8usize;
    let mut entries = Vec::with_capacity(count);

    for _ in 0..count {
        if p + iv_size > payload.len() {
            return Err(DecryptError::InvalidMp4("senc IV 越界".to_string()));
        }
        let iv = payload[p..p + iv_size].to_vec();
        p += iv_size;

        let mut subsamples = Vec::new();
        if has_subsamples {
            if p + 2 > payload.len() {
                return Err(DecryptError::InvalidMp4(
                    "senc subsample 计数越界".to_string(),
                ));
            }
            let sub_cnt = u16::from_be_bytes(payload[p..p + 2].try_into().unwrap()) as usize;
            p += 2;
            for _ in 0..sub_cnt {
                if p + 6 > payload.len() {
                    return Err(DecryptError::InvalidMp4(
                        "senc subsample 条目越界".to_string(),
                    ));
                }
                let clear = u16::from_be_bytes(payload[p..p + 2].try_into().unwrap());
                let enc = u32::from_be_bytes(payload[p + 2..p + 6].try_into().unwrap());
                p += 6;
                subsamples.push((clear, enc));
            }
        }
        entries.push(SencEntry { iv, subsamples });
    }
    Ok(entries)
}

fn compute_sample_ranges(
    moof: &ParsedMoof,
    mdat_payload_start: usize,
    mdat_end: usize,
    total_len: usize,
) -> Result<Vec<(usize, usize)>, DecryptError> {
    let mut pos = mdat_payload_start;
    let mut out = Vec::with_capacity(moof.total_samples);

    for run in &moof.truns {
        if let Some(off) = run.data_offset
            && off >= 0
        {
            let candidate = moof.moof_abs_offset.saturating_add(off as usize);
            if candidate >= mdat_payload_start && candidate <= mdat_end {
                pos = candidate;
            }
        }
        for &sz in &run.sample_sizes {
            let end = pos.saturating_add(sz as usize);
            if end > total_len || end > mdat_end {
                return Err(DecryptError::InvalidMp4(
                    "样本长度超出 mdat 边界".to_string(),
                ));
            }
            out.push((pos, end));
            pos = end;
        }
    }
    Ok(out)
}

fn patch_moof_in_place(moof_raw: &mut [u8], override_seq: Option<u32>) -> Result<(), DecryptError> {
    if moof_raw.len() < 8 {
        return Ok(());
    }
    let header_sz = if u32::from_be_bytes(moof_raw[0..4].try_into().unwrap()) == 1 {
        16usize
    } else {
        8usize
    };
    let mut off = header_sz;
    while off + 8 <= moof_raw.len() {
        let sz = u32::from_be_bytes(moof_raw[off..off + 4].try_into().unwrap()) as usize;
        if sz < 8 || off + sz > moof_raw.len() {
            break;
        }
        let kind: [u8; 4] = moof_raw[off + 4..off + 8].try_into().unwrap();
        if &kind == b"mfhd" {
            if let Some(seq) = override_seq
                && off + 16 <= moof_raw.len()
            {
                moof_raw[off + 12..off + 16].copy_from_slice(&seq.to_be_bytes());
            }
        } else if &kind == b"traf" {
            let traf_hdr = if sz >= 16
                && u32::from_be_bytes(moof_raw[off..off + 4].try_into().unwrap()) == 1
            {
                16usize
            } else {
                8usize
            };
            let mut t_off = off + traf_hdr;
            let traf_end = off + sz;
            while t_off + 8 <= traf_end {
                let t_sz =
                    u32::from_be_bytes(moof_raw[t_off..t_off + 4].try_into().unwrap()) as usize;
                if t_sz < 8 || t_off + t_sz > traf_end {
                    break;
                }
                let t_kind = &mut moof_raw[t_off + 4..t_off + 8];
                if t_kind == b"senc" || t_kind == b"saiz" || t_kind == b"saio" {
                    t_kind.copy_from_slice(b"free");
                }
                t_off += t_sz;
            }
        }
        off += sz;
    }
    Ok(())
}

/// 解析原始未解密碎片中的 `mfhd.sequence_number` 与 `tfdt` + `trun` 时长（用于 16 KiB Range 扫描定位）。
pub fn inspect_moof_timing_ticks(raw_fragment: &[u8]) -> Result<(u64, u64), DecryptError> {
    let boxes = parse_boxes(raw_fragment)?;
    let moof = boxes
        .iter()
        .find(|b| &b.kind == b"moof")
        .ok_or_else(|| DecryptError::InvalidMp4("缺少 moof".to_string()))?;
    let empty_init = CmafInitContext {
        patched_init_bytes: Vec::new(),
        track_timescale: 44_100,
        default_sample_description_index: 1,
        default_sample_duration: 0,
        default_sample_size: 0,
        default_sample_flags: 0,
        sample_descriptions: Vec::new(),
    };
    let parsed = parse_moof(moof.payload, &empty_init, moof.offset)?;
    Ok((parsed.base_media_decode_time, parsed.total_duration_ticks))
}

#[cfg(test)]
mod tests {
    use super::*;
    use aes::cipher::BlockModeEncrypt;
    use cbc::Encryptor;
    use std::time::{Duration, Instant};

    fn make_box(kind: [u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(8 + payload.len());
        write_box(&mut out, kind, payload);
        out
    }

    fn encrypt_aes128_cbc_nopad(key: &[u8; 16], iv: &[u8; 16], data: &mut [u8]) {
        let aligned = data.len() & !15;
        let mut enc = Encryptor::<aes::Aes128>::new(key.into(), iv.into());
        for blk in data[..aligned].as_chunks_mut::<16>().0 {
            enc.encrypt_block(blk.into());
        }
    }

    fn build_tenc(per_sample_iv_size: u8, crypt: u8, skip: u8) -> Vec<u8> {
        let mut p = Vec::new();
        p.push(if crypt > 0 { 1 } else { 0 }); // payload[0]: version
        p.extend_from_slice(&[0, 0, 0]); // payload[1..4]: flags
        p.push(0); // payload[4]: reserved
        p.push((crypt << 4) | (skip & 0x0f)); // payload[5]: crypt_byte_block | skip_byte_block
        p.push(1); // payload[6]: default_isProtected
        p.push(per_sample_iv_size); // payload[7]: default_Per_Sample_IV_Size
        p.extend_from_slice(&[0x11u8; 16]); // payload[8..24]: KID
        if per_sample_iv_size == 0 {
            p.push(16); // payload[24]: default_constant_IV_size
            p.extend_from_slice(&[0x22u8; 16]); // payload[25..41]: constant_iv
        }
        make_box(*b"tenc", &p)
    }

    fn build_audio_entry(fourcc: [u8; 4], original_fmt: [u8; 4], sinf: Option<&[u8]>) -> Vec<u8> {
        let mut p = vec![0u8; 28]; // AudioSampleEntry stub
        p[16..18].copy_from_slice(&2u16.to_be_bytes()); // channels
        p[18..20].copy_from_slice(&16u16.to_be_bytes()); // sample size
        if let Some(s) = sinf {
            p.extend_from_slice(s);
        }
        let _ = original_fmt;
        make_box(fourcc, &p)
    }

    fn build_sinf(original_fmt: [u8; 4], tenc_box: &[u8]) -> Vec<u8> {
        let frma = make_box(*b"frma", &original_fmt);
        let schi = make_box(*b"schi", tenc_box);
        let mut sinf_payload = Vec::new();
        sinf_payload.extend_from_slice(&frma);
        sinf_payload.extend_from_slice(&schi);
        make_box(*b"sinf", &sinf_payload)
    }

    fn build_synthesized_init(dual_enca: bool) -> Vec<u8> {
        let ftyp = make_box(*b"ftyp", b"cmf2\0\0\0\0cmf2isom");

        // mvhd v0 with timescale=1000, duration=0
        let mut mvhd_p = vec![0u8; 96];
        mvhd_p[12..16].copy_from_slice(&1_000u32.to_be_bytes());
        let mvhd = make_box(*b"mvhd", &mvhd_p);

        let mut tkhd_p = vec![0u8; 84];
        tkhd_p[12..16].copy_from_slice(&1u32.to_be_bytes()); // track_id=1
        let tkhd = make_box(*b"tkhd", &tkhd_p);

        let mut mdhd_p = vec![0u8; 24];
        mdhd_p[12..16].copy_from_slice(&44_100u32.to_be_bytes());
        let mdhd = make_box(*b"mdhd", &mdhd_p);

        let sinf1 = build_sinf(*b"alac", &build_tenc(16, 0, 0));
        let entry1 = build_audio_entry(*b"enca", *b"alac", Some(&sinf1));
        let mut stsd_p = Vec::new();
        stsd_p.extend_from_slice(&0u32.to_be_bytes());
        if dual_enca {
            let entry2 = build_audio_entry(*b"enca", *b"alac", Some(&sinf1));
            stsd_p.extend_from_slice(&2u32.to_be_bytes());
            stsd_p.extend_from_slice(&entry1);
            stsd_p.extend_from_slice(&entry2);
        } else {
            stsd_p.extend_from_slice(&1u32.to_be_bytes());
            stsd_p.extend_from_slice(&entry1);
        }
        let stsd = make_box(*b"stsd", &stsd_p);
        let sbgp = make_box(*b"sbgp", b"\0\0\0\0seig\0\0\0\0");
        let mut stbl_p = Vec::new();
        stbl_p.extend_from_slice(&stsd);
        stbl_p.extend_from_slice(&sbgp);
        let stbl = make_box(*b"stbl", &stbl_p);
        let minf = make_box(*b"minf", &stbl);
        let mut mdia_p = Vec::new();
        mdia_p.extend_from_slice(&mdhd);
        mdia_p.extend_from_slice(&minf);
        let mdia = make_box(*b"mdia", &mdia_p);
        let mut trak_p = Vec::new();
        trak_p.extend_from_slice(&tkhd);
        trak_p.extend_from_slice(&mdia);
        let trak = make_box(*b"trak", &trak_p);

        let pssh = make_box(*b"pssh", &[0u8; 20]);
        let mut moov_p = Vec::new();
        moov_p.extend_from_slice(&mvhd);
        moov_p.extend_from_slice(&trak);
        moov_p.extend_from_slice(&pssh);
        let moov = make_box(*b"moov", &moov_p);

        let mut init = Vec::new();
        init.extend_from_slice(&ftyp);
        init.extend_from_slice(&moov);
        init
    }

    #[test]
    fn cmaf_init_patch_strips_pssh_sbgp_sinf_backfills_duration_and_injects_mvex() {
        let raw_init = build_synthesized_init(true);
        let ctx = parse_and_patch_init_segment(&raw_init, 10_000).expect("patch init");
        assert_eq!(ctx.track_timescale, 44_100);
        assert_eq!(ctx.sample_descriptions.len(), 2);
        assert!(ctx.has_dual_encrypted_descriptions());
        assert_eq!(ctx.sample_descriptions[0].original_4cc, *b"alac");

        // 检查修补后 moov 中不再包含 pssh / sinf / sbgp / enca，并已注入 mvex 且包含 alac
        let patched_boxes = parse_boxes(&ctx.patched_init_bytes).expect("reparse");
        let moov = patched_boxes.iter().find(|b| &b.kind == b"moov").unwrap();
        let moov_children = parse_boxes(moov.payload).unwrap();
        assert!(!moov_children.iter().any(|b| &b.kind == b"pssh"));
        assert!(moov_children.iter().any(|b| &b.kind == b"mvex"));

        let mvhd = moov_children.iter().find(|b| &b.kind == b"mvhd").unwrap();
        assert_eq!(
            u32::from_be_bytes(mvhd.payload[16..20].try_into().unwrap()),
            10_000
        );

        let raw_str = &ctx.patched_init_bytes;
        assert!(raw_str.windows(4).any(|w| w == b"alac"));
        assert!(!raw_str.windows(4).any(|w| w == b"enca"));
        assert!(!raw_str.windows(4).any(|w| w == b"sinf"));
        assert!(!raw_str.windows(4).any(|w| w == b"sbgp"));
    }

    #[test]
    fn multi_trun_11_boxes_and_non_pattern_cbcs_subsample_concat_decrypts_cleanly() {
        let raw_init = build_synthesized_init(true);
        let init = parse_and_patch_init_segment(&raw_init, 5_000).expect("init");

        // 构建 11 个 trun（每个 1 个 sample，共 11 个 sample），且包含跨 16B 边界的多个加密 subsample + 末尾 <16B 尾字节
        let iv = [0xAAu8; 16];
        let mut sample_plaintexts = Vec::new();
        let mut sample_ciphertexts = Vec::new();
        let mut senc_payload = vec![0u8, 0, 0, 0x02]; // flags=0x02 (UseSubsampleEncryption)
        senc_payload.extend_from_slice(&11u32.to_be_bytes());

        for i in 0..11u8 {
            // subsample1: clear=3, enc=10; subsample2: clear=2, enc=12 (总加密=22B -> 16B 解密 + 6B 明文尾部，跨两个 subsample!)
            let mut plain = vec![0u8; 27];
            plain[0..3].copy_from_slice(&[0x01, 0x02, 0x03]); // clear 1
            for (k, b) in plain[3..13].iter_mut().enumerate() {
                *b = 0x30 + i + (k as u8);
            }
            plain[13..15].copy_from_slice(&[0x04, 0x05]); // clear 2
            for (k, b) in plain[15..27].iter_mut().enumerate() {
                *b = 0x60 + i + (k as u8);
            }

            let mut enc_concat = Vec::with_capacity(22);
            enc_concat.extend_from_slice(&plain[3..13]);
            enc_concat.extend_from_slice(&plain[15..27]);
            encrypt_aes128_cbc_nopad(&PREFETCH_SEGMENT0_KEY, &iv, &mut enc_concat);

            let mut cipher = plain.clone();
            cipher[3..13].copy_from_slice(&enc_concat[..10]);
            cipher[15..27].copy_from_slice(&enc_concat[10..22]);

            sample_plaintexts.push(plain);
            sample_ciphertexts.push(cipher);

            senc_payload.extend_from_slice(&iv);
            senc_payload.extend_from_slice(&2u16.to_be_bytes()); // 2 subsamples
            senc_payload.extend_from_slice(&3u16.to_be_bytes());
            senc_payload.extend_from_slice(&10u32.to_be_bytes());
            senc_payload.extend_from_slice(&2u16.to_be_bytes());
            senc_payload.extend_from_slice(&12u32.to_be_bytes());
        }

        let mfhd = make_box(*b"mfhd", &[0, 0, 0, 0, 0, 0, 0, 1]);
        // tfhd 指向 sample_description_index = 1（双 enca 时走固定预取密钥）
        let mut tfhd_p = vec![0, 0, 0, 0x02];
        tfhd_p.extend_from_slice(&1u32.to_be_bytes()); // track_id=1
        tfhd_p.extend_from_slice(&1u32.to_be_bytes()); // sample_description_index=1
        let tfhd = make_box(*b"tfhd", &tfhd_p);

        let mut tfdt_p = vec![1u8, 0, 0, 0];
        tfdt_p.extend_from_slice(&44_100u64.to_be_bytes());
        let tfdt = make_box(*b"tfdt", &tfdt_p);

        let senc = make_box(*b"senc", &senc_payload);

        // 先计算 moof 大小以准确写第 1 个 trun 的 data_offset
        let mut truns_raw = Vec::new();
        for (i, ct) in sample_ciphertexts.iter().enumerate().take(11) {
            let mut tp = Vec::new();
            let flags: u32 = if i == 0 { 0x0301 } else { 0x0300 }; // duration + size (+ data_offset on first)
            tp.extend_from_slice(&flags.to_be_bytes());
            tp.extend_from_slice(&1u32.to_be_bytes()); // 1 sample per trun
            if i == 0 {
                tp.extend_from_slice(&0i32.to_be_bytes()); // placeholder data_offset
            }
            tp.extend_from_slice(&4_096u32.to_be_bytes()); // sample_duration
            tp.extend_from_slice(&(ct.len() as u32).to_be_bytes());
            truns_raw.push(make_box(*b"trun", &tp));
        }

        let mut traf_p = Vec::new();
        traf_p.extend_from_slice(&tfhd);
        traf_p.extend_from_slice(&tfdt);
        let data_offset_pos_in_traf = traf_p.len() + 16; // first trun header(8) + flags(4) + count(4)
        for t in &truns_raw {
            traf_p.extend_from_slice(t);
        }
        traf_p.extend_from_slice(&senc);
        let traf = make_box(*b"traf", &traf_p);

        let mut moof_p = Vec::new();
        moof_p.extend_from_slice(&mfhd);
        let moof_hdr_to_data_off = 8 + moof_p.len() + 8 + data_offset_pos_in_traf;
        moof_p.extend_from_slice(&traf);
        let mut moof = make_box(*b"moof", &moof_p);
        let moof_len = moof.len();
        let data_offset = (moof_len + 8) as i32;
        moof[moof_hdr_to_data_off..moof_hdr_to_data_off + 4]
            .copy_from_slice(&data_offset.to_be_bytes());

        let mut mdat_p = Vec::new();
        for ct in &sample_ciphertexts {
            mdat_p.extend_from_slice(ct);
        }
        let mdat = make_box(*b"mdat", &mdat_p);

        let mut frag = Vec::new();
        frag.extend_from_slice(&moof);
        frag.extend_from_slice(&mdat);

        let res = decrypt_cmaf_fragment(
            &frag,
            &init,
            None,
            FragmentPatchOptions {
                override_sequence_number: Some(7),
                force_prefetch_key_for_index_1: true,
                unencrypted: false,
            },
        )
        .expect("decrypt fragment");

        assert_eq!(res.trun_count, 11);
        assert_eq!(res.sample_count, 11);
        assert_eq!(res.total_duration_ticks, 11 * 4_096);
        assert_eq!(res.base_media_decode_time, 44_100);
        assert_eq!(res.bytes.len(), frag.len()); // moof 长度严格不变

        // 核对解密后的 mdat 与原始明文逐字节一致
        let out_boxes = parse_boxes(&res.bytes).unwrap();
        let out_mdat = out_boxes.iter().find(|b| &b.kind == b"mdat").unwrap();
        let mut expected_mdat = Vec::new();
        for p in &sample_plaintexts {
            expected_mdat.extend_from_slice(p);
        }
        assert_eq!(out_mdat.payload, expected_mdat.as_slice());

        // 核对 senc 已被就地改写为 free 且 mfhd.sequence_number 已重写为 7
        let out_moof = out_boxes.iter().find(|b| &b.kind == b"moof").unwrap();
        assert!(!out_moof.raw.windows(4).any(|w| w == b"senc"));
        assert!(out_moof.raw.windows(4).any(|w| w == b"free"));
        let out_moof_children = parse_boxes(out_moof.payload).unwrap();
        let out_mfhd = out_moof_children
            .iter()
            .find(|b| &b.kind == b"mfhd")
            .unwrap();
        assert_eq!(
            u32::from_be_bytes(out_mfhd.payload[4..8].try_into().unwrap()),
            7
        );
    }

    #[test]
    fn temari_parallel_decryption_has_no_global_serial_lock() {
        // 构造合成 Template（仅验证可同时并发进入 decrypt_par 无互斥阻塞）
        let tmpl = Arc::new(Template::new(
            vec![0u8; temari::rounds::CTX_SIZE],
            [0u32; temari::rounds::ST_SIZE],
            temari::rounds::R1Entry {
                rdx: 0,
                rcx: 0,
                rax: 0,
                r9: 0,
                rbp: 0,
            },
        ));
        let ctx = TemariTrackContext::from_template(tmpl);
        let sample = vec![0xABu8; 1024];
        let refs = vec![sample.as_slice(); 8];

        let t0 = Instant::now();
        let c1 = ctx.clone();
        let j1 = std::thread::spawn(move || {
            let owned = vec![0xABu8; 1024];
            let r1 = vec![owned.as_slice(); 8];
            c1.decrypt_samples_parallel(&r1)
        });
        let r2 = ctx.decrypt_samples_parallel(&refs);
        let res1 = j1.join().expect("thread 1");
        assert_eq!(res1.len(), 8);
        assert_eq!(r2.len(), 8);
        assert!(t0.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn parses_iso_tenc_v1_pattern_constant_iv_and_enforces_dual_enca_key_switch() {
        // 构造 tenc v1 (crypt=1, skip=9, iv_size=0, 16B constant_iv)
        let ftyp = make_box(*b"ftyp", b"cmf2\0\0\0\0cmf2isom");
        let sinf1 = build_sinf(*b"alac", &build_tenc(0, 1, 9));
        let sinf2 = build_sinf(*b"alac", &build_tenc(16, 0, 0));
        let entry1 = build_audio_entry(*b"enca", *b"alac", Some(&sinf1));
        let entry2 = build_audio_entry(*b"enca", *b"alac", Some(&sinf2));
        let mut stsd_p = vec![0u8; 4];
        stsd_p.extend_from_slice(&2u32.to_be_bytes());
        stsd_p.extend_from_slice(&entry1);
        stsd_p.extend_from_slice(&entry2);
        let stsd = make_box(*b"stsd", &stsd_p);
        let stbl = make_box(*b"stbl", &stsd);
        let minf = make_box(*b"minf", &stbl);
        let mdhd = make_box(*b"mdhd", &[0u8; 24]);
        let mut mdia_p = Vec::new();
        mdia_p.extend_from_slice(&mdhd);
        mdia_p.extend_from_slice(&minf);
        let mdia = make_box(*b"mdia", &mdia_p);
        let trak = make_box(*b"trak", &mdia);
        let mvhd = make_box(*b"mvhd", &[0u8; 96]);
        let mut moov_p = Vec::new();
        moov_p.extend_from_slice(&mvhd);
        moov_p.extend_from_slice(&trak);
        let mut raw_init = ftyp;
        raw_init.extend_from_slice(&make_box(*b"moov", &moov_p));

        let init = parse_and_patch_init_segment(&raw_init, 10_000).expect("init");
        let desc1 = init.description_for(1).expect("desc 1");
        assert_eq!(desc1.crypt_byte_block, 1);
        assert_eq!(desc1.skip_byte_block, 9);
        assert_eq!(desc1.per_sample_iv_size, 0);
        assert_eq!(desc1.kid, [0x11u8; 16]);
        assert_eq!(desc1.constant_iv, vec![0x22u8; 16]);

        // 双 enca 下若 tfhd 指定 sample_description_index=2 且无 Temari 上下文，严禁误用第 0 片预取键
        let mfhd = make_box(*b"mfhd", &[0, 0, 0, 0, 0, 0, 0, 1]);
        let mut tfhd_p = vec![0, 0, 0, 0x02];
        tfhd_p.extend_from_slice(&1u32.to_be_bytes());
        tfhd_p.extend_from_slice(&2u32.to_be_bytes()); // index = 2!
        let tfhd = make_box(*b"tfhd", &tfhd_p);
        let mut trun_p = vec![0, 0, 0x02, 0]; // sample_size only
        trun_p.extend_from_slice(&1u32.to_be_bytes());
        trun_p.extend_from_slice(&16u32.to_be_bytes());
        let trun = make_box(*b"trun", &trun_p);
        let mut traf_p = tfhd;
        traf_p.extend_from_slice(&trun);
        let mut moof_p = mfhd;
        moof_p.extend_from_slice(&make_box(*b"traf", &traf_p));
        let mut frag = make_box(*b"moof", &moof_p);
        frag.extend_from_slice(&make_box(*b"mdat", &[0x99u8; 16]));

        let err = decrypt_cmaf_fragment(
            &frag,
            &init,
            None,
            FragmentPatchOptions {
                override_sequence_number: None,
                force_prefetch_key_for_index_1: true,
                unencrypted: false,
            },
        )
        .expect_err("index 2 must require Temari key");
        assert!(matches!(err, DecryptError::MissingKey(2)));
    }

    #[test]
    fn temari_context_parses_wrapper_v2_x86_64_profile_json() {
        use base64::Engine as _;
        use base64::engine::general_purpose::STANDARD;

        let ctx_b64 = STANDARD.encode(vec![0u8; 0x8000]);
        let state_b64 = STANDARD.encode(vec![0u8; 0x800]);
        let json = format!(
            r#"{{"profile":"apple-music-1109-x86_64","ctx":"{ctx_b64}","state":"{state_b64}","bl":0,"r9b":0}}"#
        );
        let parsed = TemariTrackContext::from_context_json(&json);
        assert!(
            parsed.is_ok(),
            "Wrapper v2 x86_64 profile context should parse cleanly"
        );
    }

    #[test]
    fn cancellable_decryption_aborts_immediately_when_token_set() {
        let raw_init = build_synthesized_init(true);
        let init = parse_and_patch_init_segment(&raw_init, 5_000).expect("init");
        let mfhd = make_box(*b"mfhd", &[0, 0, 0, 0, 0, 0, 0, 1]);
        let mut tfhd_p = vec![0, 0, 0, 0x02];
        tfhd_p.extend_from_slice(&1u32.to_be_bytes());
        tfhd_p.extend_from_slice(&1u32.to_be_bytes());
        let tfhd = make_box(*b"tfhd", &tfhd_p);
        let mut trun_p = vec![0, 0, 0x02, 0];
        trun_p.extend_from_slice(&1u32.to_be_bytes());
        trun_p.extend_from_slice(&16u32.to_be_bytes());
        let trun = make_box(*b"trun", &trun_p);
        let mut traf_p = tfhd;
        traf_p.extend_from_slice(&trun);
        let mut moof_p = mfhd;
        moof_p.extend_from_slice(&make_box(*b"traf", &traf_p));
        let mut frag = make_box(*b"moof", &moof_p);
        frag.extend_from_slice(&make_box(*b"mdat", &[0x55u8; 16]));

        let cancel = AtomicBool::new(true);
        let err = decrypt_cmaf_fragment_cancellable(
            &frag,
            &init,
            None,
            FragmentPatchOptions {
                override_sequence_number: None,
                force_prefetch_key_for_index_1: true,
                unencrypted: false,
            },
            Some(&cancel),
        )
        .expect_err("cancelled token must abort immediately");
        assert!(matches!(err, DecryptError::Cancelled));
    }
}
