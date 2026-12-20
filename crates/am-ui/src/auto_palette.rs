//! Isolation 的 AutoPalette（AMLL 4d8e027，dominant 模式）。
//! 仅在封面解码线程运行。聚类使用 RGB，候选比较使用上游的 D65 Lab 距离。

use std::collections::HashMap;

use am_core::RgbaColor;
use image::{DynamicImage, imageops::FilterType};

type Color = [f64; 3];
type Palette = [Color; 4];

#[derive(Clone, Copy, Default)]
struct Bucket {
    sum: Color,
    count: u32,
}

impl Bucket {
    fn add(&mut self, other: Self) {
        for (sum, value) in self.sum.iter_mut().zip(other.sum) {
            *sum += value;
        }
        self.count += other.count;
    }

    fn mean(self) -> Color {
        self.sum.map(|x| x / f64::from(self.count))
    }
}

pub(super) fn dominant(image: &DynamicImage) -> [RgbaColor; 4] {
    let pixels = if image.width().max(image.height()) > 64 {
        image.resize(64, 64, FilterType::Triangle).to_rgba8()
    } else {
        image.to_rgba8()
    };
    // Preserve raster insertion order for the histogram seed and octree ties.
    let mut entries = Vec::new();
    let mut index = HashMap::new();
    for &image::Rgba([r, g, b, a]) in pixels.pixels() {
        if a == 0 {
            continue;
        }
        let rgb = [r, g, b];
        let i = *index.entry(rgb).or_insert_with(|| {
            entries.push((rgb, 0u32));
            entries.len() - 1
        });
        entries[i].1 += 1;
    }
    choose(&entries).map(|rgb| {
        let [r, g, b] = rgb.map(|x| (x / 255.0) as f32);
        RgbaColor::rgb(r, g, b)
    })
}

fn choose(entries: &[([u8; 3], u32)]) -> Palette {
    if entries.is_empty() {
        return [[0.0; 3]; 4];
    }
    let km = kmeans(entries);
    let tree = octree(entries);
    let score = |colors: Palette| {
        let unique = (0..4)
            .filter(|&i| !colors[..i].contains(&colors[i]))
            .count();
        let lab = colors.map(to_lab);
        let mean = std::array::from_fn(|i| lab.iter().map(|v| v[i]).sum::<f64>() / 4.0);
        (unique, lab.iter().map(|&v| distance(v, mean)).sum::<f64>())
    };
    if score(tree) > score(km) { tree } else { km }
}

fn to_lab(rgb: Color) -> Color {
    let [r, g, b] = rgb.map(|v| v / 255.0);
    let f = |v: f64| {
        if v > 0.008856 {
            v.cbrt()
        } else {
            7.787 * v + 16.0 / 116.0
        }
    };
    let x = f((0.4124 * r + 0.3576 * g + 0.1805 * b) / 0.95047);
    let y = f(0.2126 * r + 0.7152 * g + 0.0722 * b);
    let z = f((0.0193 * r + 0.1192 * g + 0.9505 * b) / 1.0883);
    [116.0 * y - 16.0, 500.0 * (x - y), 200.0 * (y - z)]
}

fn distance(a: Color, b: Color) -> f64 {
    let [x, y, z] = [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
    x * x + y * y + z * z
}

fn kmeans(entries: &[([u8; 3], u32)]) -> Palette {
    let mut seed = 0x811c_9dc5u32;
    let samples: Vec<_> = entries
        .iter()
        .map(|&(rgb, count)| {
            for value in rgb.map(u32::from).into_iter().chain([count]) {
                seed = (seed ^ value).wrapping_mul(0x0100_0193);
            }
            let color = rgb.map(f64::from);
            (
                color,
                Bucket {
                    sum: color.map(|v| v * f64::from(count)),
                    count,
                },
            )
        })
        .collect();

    // Mulberry32. AMLL first shuffles for an unused one-cluster theme color.
    const STEP: u32 = 0x6d2b_79f5;
    seed = seed.wrapping_add(STEP.wrapping_mul((samples.len() - 1) as u32));
    let mut order: Vec<_> = (0..samples.len()).collect();
    for i in (1..order.len()).rev() {
        seed = seed.wrapping_add(STEP);
        let mut t = (seed ^ (seed >> 15)).wrapping_mul(seed | 1);
        t ^= t.wrapping_add((t ^ (t >> 7)).wrapping_mul(t | 61));
        let j = (u64::from(t ^ (t >> 14)) * (i + 1) as u64) >> 32;
        order.swap(i, j as usize);
    }
    let mut centers: Palette = std::array::from_fn(|i| samples[order[i % order.len()]].0);
    if samples.len() <= 4 {
        return centers;
    }
    for _ in 0..250 {
        let mut groups = [Bucket::default(); 4];
        for &(color, bucket) in &samples {
            let distances = centers.map(|c| distance(color, c));
            let nearest = (0..4)
                .min_by(|&a, &b| distances[a].total_cmp(&distances[b]))
                .unwrap();
            groups[nearest].add(bucket);
        }
        let old = centers;
        for (i, group) in groups.into_iter().enumerate() {
            if group.count > 0 {
                centers[i] = group.mean();
            } else {
                let nearest = |color| {
                    centers
                        .iter()
                        .map(|&c| distance(color, c))
                        .fold(f64::INFINITY, f64::min)
                };
                centers[i] = samples
                    .iter()
                    .rev()
                    .max_by(|a, b| nearest(a.0).total_cmp(&nearest(b.0)))
                    .unwrap()
                    .0;
            }
        }
        if old == centers {
            break;
        }
    }
    centers
}

// Morton prefixes encode octree nodes. Reduce contiguous runs from the
// deepest level up, in leaf count / population / first-seen order.
fn octree(entries: &[([u8; 3], u32)]) -> Palette {
    let mut leaves: Vec<_> = entries
        .iter()
        .enumerate()
        .map(|(order, &(rgb, count))| {
            let mut key = 0u32;
            for bit in (0..8).rev() {
                for channel in rgb {
                    key = (key << 1) | u32::from((channel >> bit) & 1);
                }
            }
            (
                key,
                order,
                Bucket {
                    sum: rgb.map(|v| f64::from(v) * f64::from(count)),
                    count,
                },
            )
        })
        .collect();
    leaves.sort_unstable_by_key(|leaf| leaf.0);
    let mut fallback = None;
    for shift in (3..=21).step_by(3) {
        if leaves.len() <= 4 {
            break;
        }
        let mut candidates = Vec::new();
        let mut start = 0;
        for group in leaves.chunk_by(|a, b| a.0 >> shift == b.0 >> shift) {
            if group.len() > 1 {
                let mut bucket = Bucket::default();
                let mut first = usize::MAX;
                for &(_, order, entry) in group {
                    bucket.add(entry);
                    first = first.min(order);
                }
                candidates.push((group.len(), first, start, bucket));
            }
            start += group.len();
        }
        candidates.sort_unstable_by_key(|&(len, order, _, bucket)| (len, bucket.count, order));
        let mut remaining = leaves.len() - 4;
        for (len, order, start, bucket) in candidates {
            if len - 1 > remaining {
                // Keep the smallest overshoot across depths. Such a subtree
                // cannot be merged by any ancestor without overshooting too.
                let rank = (len, bucket.count);
                if fallback.is_none_or(|(best, _, _, _)| rank < best) {
                    fallback = Some((rank, leaves[start].0, shift, bucket));
                }
                break;
            }
            remaining -= len - 1;
            leaves[start].1 = order;
            leaves[start].2 = bucket;
            for leaf in &mut leaves[start + 1..start + len] {
                leaf.2.count = 0;
            }
        }
        leaves.retain(|leaf| leaf.2.count > 0);
    }
    if leaves.len() > 4 {
        if let Some((_, key, shift, bucket)) = fallback {
            leaves.retain_mut(|leaf| {
                if leaf.0 == key {
                    leaf.2 = bucket;
                    true
                } else {
                    leaf.0 >> shift != key >> shift
                }
            });
        } else {
            // Different root octants cannot merge without collapsing to one.
            leaves.sort_by(|a, b| {
                b.2.count
                    .cmp(&a.2.count)
                    .then_with(|| a.2.mean().partial_cmp(&b.2.mean()).unwrap())
            });
        }
    }
    std::array::from_fn(|i| leaves[i % leaves.len()].2.mean())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_amll_dominant_reference_for_both_winners() {
        // Sample order and weights supplied to createAutoPalette at 4d8e027.
        for (k, expected) in [
            (
                1,
                [
                    [178.8, 79.4, 164.0],
                    [203.375, 209.375, 59.875],
                    [62.0, 1287.0 / 7.0, 709.0 / 7.0],
                    [445.0 / 7.0, 1066.0 / 7.0, 1632.0 / 7.0],
                ],
            ),
            (
                3,
                [
                    [808.0 / 13.0, 781.0 / 13.0, 1047.0 / 13.0],
                    [205.75, 36.75, 122.25],
                    [1091.0 / 15.0, 2482.0 / 15.0, 182.0],
                    [2193.0 / 11.0, 164.0, 1198.0 / 11.0],
                ],
            ),
        ] {
            let entries: Vec<_> = (0..22)
                .map(|i| {
                    (
                        [
                            (i * 53) as u8,
                            (i * 29 + k * 83) as u8,
                            (i * i * k + 99) as u8,
                        ],
                        i % 3 + 1,
                    )
                })
                .collect();
            assert_eq!(choose(&entries), expected);
            assert_eq!(expected == octree(&entries), k == 1);
        }
    }

    #[test]
    fn transparent_samples_are_skipped_and_single_color_repeats() {
        let mut image = image::RgbaImage::from_pixel(4, 2, image::Rgba([255, 0, 0, 0]));
        assert_eq!(
            dominant(&image.clone().into()),
            [RgbaColor::rgb(0.0, 0.0, 0.0); 4]
        );
        image.put_pixel(0, 0, image::Rgba([255, 255, 255, 1]));
        assert_eq!(dominant(&image.into()), [RgbaColor::rgb(1.0, 1.0, 1.0); 4]);
    }
}
