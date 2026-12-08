//! Pure tile selection, local 8x8 block SSIM, and composite scoring for the
//! per-book AUTO upscaler round-trip probe.

use crate::core::worker::PagePixels;
use egui::ColorImage;

/// Preferred square tile side; smaller books fall back to the largest even square that fits.
pub(super) const TILE_SIZE: usize = 256;
const MIN_TILE_SIZE: usize = 64;
/// Luma standard deviation (0..1) below which a tile is treated as blank and skipped.
const BLANK_LUMA_STD: f64 = 0.02;
/// Maximum number of tiles measured per page after edge-guided selection.
pub(super) const MAX_TILES_PER_PAGE: usize = 3;
/// Minimum pages in a book before page 0 (often a cover/title page) is skipped
/// in favor of prefetched interior pages.
const COVER_SKIP_MIN_BOOK_PAGES: usize = 6;
/// Weights converting normalized edge MAE and ringing (0..1) onto the SSIM scale.
const EDGE_MAE_PENALTY_WEIGHT: f64 = 0.5;
const RINGING_PENALTY_WEIGHT: f64 = 2.0;
const LOCAL_SSIM_BLOCK: usize = 8;

pub(super) struct TilePlan {
    pub(super) size: usize,
    pub(super) origins: Vec<(usize, usize)>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct TileStats {
    pub(super) luma_std: f64,
    pub(super) edge_energy: f64,
}

/// Skip page 0 (frequently a cover illustration that differs from interior manga
/// pages) when prefetch is active on a multi-page book so interior pages arrive
/// right behind it.
pub(super) fn should_skip_cover_page(
    index: usize,
    page_count: usize,
    prefetch_enabled: bool,
) -> bool {
    index == 0 && page_count >= COVER_SKIP_MIN_BOOK_PAGES && prefetch_enabled
}

/// Combine 8x8 local-window SSIM with normalized edge MAE and ringing penalties.
/// Higher is better.
pub(super) fn composite_probe_score(local_ssim: f64, edge_mae: f64, ringing_score: f64) -> f64 {
    local_ssim
        - EDGE_MAE_PENALTY_WEIGHT * (edge_mae / 255.0)
        - RINGING_PENALTY_WEIGHT * (ringing_score / 255.0)
}

/// Mean luminance SSIM over non-overlapping 8x8 blocks (Rec.709 luma, Wang et al.
/// constants). Unlike whole-tile global SSIM, local blocks respond directly to
/// sharp line restoration, halftone preservation, and local ringing/blur.
pub(super) fn local_ssim(baseline: &ColorImage, candidate: &ColorImage) -> f64 {
    if baseline.size != candidate.size || baseline.pixels.is_empty() {
        return 0.0;
    }
    let [width, height] = baseline.size;
    let blocks_x = width / LOCAL_SSIM_BLOCK;
    let blocks_y = height / LOCAL_SSIM_BLOCK;
    if blocks_x == 0 || blocks_y == 0 {
        return block_ssim(baseline, candidate, 0, 0, width, height);
    }

    let mut total = 0.0;
    let count = (blocks_x * blocks_y) as f64;
    for by in 0..blocks_y {
        let y0 = by * LOCAL_SSIM_BLOCK;
        for bx in 0..blocks_x {
            let x0 = bx * LOCAL_SSIM_BLOCK;
            total += block_ssim(
                baseline,
                candidate,
                x0,
                y0,
                LOCAL_SSIM_BLOCK,
                LOCAL_SSIM_BLOCK,
            );
        }
    }
    total / count
}

fn block_ssim(
    baseline: &ColorImage,
    candidate: &ColorImage,
    x0: usize,
    y0: usize,
    bw: usize,
    bh: usize,
) -> f64 {
    let width = baseline.size[0];
    let mut sum_x = 0.0;
    let mut sum_y = 0.0;
    let mut sum_x2 = 0.0;
    let mut sum_y2 = 0.0;
    let mut sum_xy = 0.0;

    for dy in 0..bh {
        let row = (y0 + dy) * width + x0;
        for dx in 0..bw {
            let idx = row + dx;
            let x = rec709_luma(baseline.pixels[idx].to_array());
            let y = rec709_luma(candidate.pixels[idx].to_array());
            sum_x += x;
            sum_y += y;
            sum_x2 += x * x;
            sum_y2 += y * y;
            sum_xy += x * y;
        }
    }

    let n = (bw * bh) as f64;
    let mean_x = sum_x / n;
    let mean_y = sum_y / n;
    let var_x = ((sum_x2 / n) - mean_x * mean_x).max(0.0);
    let var_y = ((sum_y2 / n) - mean_y * mean_y).max(0.0);
    let cov_xy = (sum_xy / n) - mean_x * mean_y;
    let c1 = 6.5025;
    let c2 = 58.5225;
    let denom = (mean_x * mean_x + mean_y * mean_y + c1) * (var_x + var_y + c2);
    if denom == 0.0 {
        1.0
    } else {
        (((2.0 * mean_x * mean_y + c1) * (2.0 * cov_xy + c2)) / denom).clamp(-1.0, 1.0)
    }
}

/// Plan a deduplicated 3x3 grid of candidate square tiles spanning the full page
/// so off-center artwork is sampled and center gutters/speech bubbles are avoided.
pub(super) fn plan_candidate_tiles(width: usize, height: usize) -> Option<TilePlan> {
    let size = tile_size(width, height)?;
    let xs = band_origins(width, size);
    let ys = band_origins(height, size);
    let mut origins = Vec::with_capacity(xs.len() * ys.len());
    for &y in &ys {
        for &x in &xs {
            if !origins.contains(&(x, y)) {
                origins.push((x, y));
            }
        }
    }
    Some(TilePlan { size, origins })
}

fn band_origins(extent: usize, size: usize) -> Vec<usize> {
    let max_origin = extent.saturating_sub(size);
    let mut origins = Vec::with_capacity(3);
    for band in 0..3usize {
        let center = extent * (2 * band + 1) / 6;
        let origin = center.saturating_sub(size / 2).min(max_origin);
        if !origins.contains(&origin) {
            origins.push(origin);
        }
    }
    origins
}

/// The square tile side to use: `TILE_SIZE` when both axes allow it, otherwise the largest even
/// square that fits, or `None` when that would be below `MIN_TILE_SIZE`.
pub(super) fn tile_size(width: usize, height: usize) -> Option<usize> {
    let min_axis = width.min(height);
    if min_axis >= TILE_SIZE {
        return Some(TILE_SIZE);
    }
    let even = min_axis & !1;
    (even >= MIN_TILE_SIZE).then_some(even)
}

/// Compute luma standard deviation and mean finite-difference edge energy directly
/// from borrowed `PagePixels` (stride-2 subsampled, zero whole-page allocation).
pub(super) fn tile_stats_in_pixels(
    pixels: &PagePixels,
    image_width: usize,
    x: usize,
    y: usize,
    size: usize,
) -> TileStats {
    if size < 2 {
        return TileStats {
            luma_std: 0.0,
            edge_energy: 0.0,
        };
    }
    let stride = if size >= 128 { 2 } else { 1 };
    let mut sum = 0.0;
    let mut sum_sq = 0.0;
    let mut edge_sum = 0.0;
    let mut count = 0.0;

    let mut dy = 0;
    while dy + 1 < size {
        let row0 = (y + dy) * image_width + x;
        let row1 = (y + dy + 1) * image_width + x;
        let mut dx = 0;
        while dx + 1 < size {
            let p0 = luma_unit_at_pixels(pixels, row0 + dx);
            let px = luma_unit_at_pixels(pixels, row0 + dx + 1);
            let py = luma_unit_at_pixels(pixels, row1 + dx);
            sum += p0;
            sum_sq += p0 * p0;
            edge_sum += (px - p0).abs() + (py - p0).abs();
            count += 1.0;
            dx += stride;
        }
        dy += stride;
    }
    if count == 0.0 {
        return TileStats {
            luma_std: 0.0,
            edge_energy: 0.0,
        };
    }
    let mean = sum / count;
    let luma_std = ((sum_sq / count) - mean * mean).max(0.0).sqrt();
    TileStats {
        luma_std,
        edge_energy: edge_sum / count,
    }
}

/// Choose up to `max_tiles` non-blank tiles ranked by edge energy so the probe
/// focuses on line art and fine texture rather than blank margins or flat fills.
/// If every candidate tile is blank, falls back to the middle candidate tile.
pub(super) fn select_probe_tile_indices(stats: &[TileStats], max_tiles: usize) -> Vec<usize> {
    if stats.is_empty() || max_tiles == 0 {
        return Vec::new();
    }
    let mut non_blank: Vec<usize> = stats
        .iter()
        .enumerate()
        .filter(|&(_, s)| s.luma_std >= BLANK_LUMA_STD)
        .map(|(index, _)| index)
        .collect();
    if non_blank.is_empty() {
        return vec![stats.len() / 2];
    }
    non_blank.sort_by(|&a, &b| {
        stats[b]
            .edge_energy
            .total_cmp(&stats[a].edge_energy)
            .then_with(|| stats[b].luma_std.total_cmp(&stats[a].luma_std))
            .then_with(|| a.cmp(&b))
    });
    non_blank.truncate(max_tiles);
    non_blank
}

fn luma_unit_at_pixels(pixels: &PagePixels, pixel_index: usize) -> f64 {
    match pixels {
        PagePixels::Rgba(rgba) => {
            let o = pixel_index * 4;
            rec709_luma([rgba[o], rgba[o + 1], rgba[o + 2], rgba[o + 3]]) / 255.0
        }
        PagePixels::Luma(luma) => f64::from(luma[pixel_index]) / 255.0,
    }
}

fn rec709_luma(rgba: [u8; 4]) -> f64 {
    0.2126 * f64::from(rgba[0]) + 0.7152 * f64::from(rgba[1]) + 0.0722 * f64::from(rgba[2])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::upscale_quality::compare_images;
    use egui::Color32;

    #[test]
    fn tile_size_uses_full_tile_for_large_images() {
        assert_eq!(tile_size(2000, 3000), Some(256));
        assert_eq!(tile_size(256, 256), Some(256));
    }

    #[test]
    fn tile_size_shrinks_to_largest_even_square() {
        assert_eq!(tile_size(255, 4000), Some(254));
        assert_eq!(tile_size(64, 100), Some(64));
    }

    #[test]
    fn tile_size_rejects_squares_below_minimum() {
        assert_eq!(tile_size(63, 100), None);
        assert_eq!(tile_size(50, 4000), None);
    }

    #[test]
    fn plan_candidate_tiles_covers_3x3_grid_on_large_pages() {
        let plan = plan_candidate_tiles(2000, 3000).expect("large image plans grid");
        assert_eq!(plan.size, 256);
        assert_eq!(plan.origins.len(), 9);
        // Three distinct columns (left, center, right) and three distinct rows.
        let mut xs: Vec<usize> = plan.origins.iter().map(|&(x, _)| x).collect();
        xs.sort_unstable();
        xs.dedup();
        assert_eq!(xs.len(), 3);
        let mut ys: Vec<usize> = plan.origins.iter().map(|&(_, y)| y).collect();
        ys.sort_unstable();
        ys.dedup();
        assert_eq!(ys.len(), 3);
    }

    #[test]
    fn plan_candidate_tiles_clamps_and_dedupes_on_small_images() {
        let exact = plan_candidate_tiles(256, 256).expect("exact-size image plans one tile");
        assert_eq!(exact.origins, vec![(0, 0)]);

        let small = plan_candidate_tiles(300, 300).expect("small image plans tiles");
        assert_eq!(small.size, 256);
        assert!(small.origins.iter().all(|&(x, y)| x <= 44 && y <= 44));
    }

    #[test]
    fn select_probe_tiles_ranks_by_edge_energy_and_skips_blank() {
        let stats = vec![
            TileStats { luma_std: 0.25, edge_energy: 0.01 }, // smooth gradient
            TileStats { luma_std: 0.005, edge_energy: 0.9 }, // blank (filtered out)
            TileStats { luma_std: 0.20, edge_energy: 0.30 }, // sharp line art
            TileStats { luma_std: 0.18, edge_energy: 0.12 }, // moderate detail
            TileStats { luma_std: 0.22, edge_energy: 0.25 }, // second sharpest
        ];
        assert_eq!(select_probe_tile_indices(&stats, 3), vec![2, 4, 3]);
    }

    #[test]
    fn select_probe_tiles_falls_back_to_middle_when_all_blank() {
        let blank = vec![
            TileStats { luma_std: 0.001, edge_energy: 0.0 },
            TileStats { luma_std: 0.0, edge_energy: 0.0 },
            TileStats { luma_std: 0.01, edge_energy: 0.0 },
        ];
        assert_eq!(select_probe_tile_indices(&blank, 3), vec![1]);
        assert!(select_probe_tile_indices(&[], 3).is_empty());
    }

    #[test]
    fn cover_page_skip_applies_only_to_prefetched_multi_page_books() {
        assert!(should_skip_cover_page(0, 20, true));
        assert!(!should_skip_cover_page(1, 20, true));
        assert!(!should_skip_cover_page(0, 5, true));
        assert!(!should_skip_cover_page(0, 20, false));
    }

    #[test]
    fn local_ssim_is_one_for_identical_and_penalizes_local_blur() {
        // Macro black/white panel contrast (dominates global variance) plus a
        // mid-gray halftone/line-art band whose fine 1px stripes get erased to
        // their local mean in the blurred candidate.
        let mut orig_pixels = Vec::with_capacity(32 * 32);
        let mut blur_pixels = Vec::with_capacity(32 * 32);
        for y in 0..32 {
            for x in 0..32 {
                let (orig_v, blur_v) = if y < 8 {
                    (16, 16)
                } else if y < 16 {
                    (240, 240)
                } else {
                    let stripe = if (x + y) % 2 == 0 { 96 } else { 160 };
                    (stripe, 128)
                };
                orig_pixels.push(Color32::from_gray(orig_v));
                blur_pixels.push(Color32::from_gray(blur_v));
            }
        }
        let orig = ColorImage::new([32, 32], orig_pixels);
        let blurred = ColorImage::new([32, 32], blur_pixels);

        assert!((local_ssim(&orig, &orig) - 1.0).abs() < 1e-12);
        let global = compare_images(&orig, &blurred).unwrap().ssim;
        let local = local_ssim(&orig, &blurred);
        assert!(
            local < global - 0.30,
            "local 8x8 SSIM ({local:.4}) should penalize erased local detail much more than global SSIM ({global:.4})"
        );
    }

    #[test]
    fn composite_probe_score_penalizes_edge_error_and_ringing() {
        let clean = composite_probe_score(0.95, 2.0, 0.02);
        let soft = composite_probe_score(0.95, 8.0, 0.02);
        let ringing = composite_probe_score(0.95, 2.0, 1.5);
        assert!(clean > soft);
        assert!(clean > ringing);
    }

    #[test]
    fn tile_stats_in_pixels_matches_for_luma_and_rgba() {
        let mut luma = Vec::with_capacity(16 * 16);
        let mut rgba = Vec::with_capacity(16 * 16 * 4);
        for y in 0..16 {
            for x in 0..16 {
                let v = if (x + y) % 2 == 0 { 40u8 } else { 210u8 };
                luma.push(v);
                rgba.extend_from_slice(&[v, v, v, 255]);
            }
        }
        let s_luma = tile_stats_in_pixels(&PagePixels::Luma(luma.into()), 16, 0, 0, 16);
        let s_rgba = tile_stats_in_pixels(&PagePixels::Rgba(rgba.into()), 16, 0, 0, 16);
        assert!((s_luma.luma_std - s_rgba.luma_std).abs() < 1e-9);
        assert!((s_luma.edge_energy - s_rgba.edge_energy).abs() < 1e-9);
        assert!(s_luma.edge_energy > 0.5);
    }
}
