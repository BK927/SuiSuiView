//! Content-key hashing and hybrid EASU cache planning for WGPU intermediate
//! textures. Pure functions with no device ownership.

use super::pools::texture_byte_size;
use super::{GpuDisplayRect, GpuPaintSourceKey};
use crate::core::deband::ResolvedDeband;
use crate::core::effects::ViewEffects;
use crate::core::state::{WgpuDownscaleMethod, WgpuUpscaleMethod};
use std::hash::{Hash, Hasher};

/// Upper bound on fp16 intermediate bytes for caching a full-page EASU pass.
/// Covers a 4K display target (~63 MiB) so panning/scrolling a zoomed or
/// strip-clipped page hits the cached EASU output with zero re-renders;
/// larger pages fall back to a slot-reused viewport texture (zero allocations).
const EASU_FULL_CACHE_MAX_BYTES: usize = 96 * 1024 * 1024;

pub(super) struct EasuCachePlan {
    pub(super) texture_key: u64,
    pub(super) content_signature: u64,
    pub(super) texture_size: [u32; 2],
    pub(super) easu_sample_offset: [u32; 2],
    pub(super) rcas_sample_offset: [u32; 2],
    pub(super) rcas_full_size: [u32; 2],
}

#[allow(clippy::too_many_arguments)]
pub(super) fn easu_cache_plan(
    max_texture_dimension_2d: u32,
    slot_id: u64,
    source_key: GpuPaintSourceKey,
    source_size: [usize; 2],
    output_size: [usize; 2],
    effects: ViewEffects,
    wgpu_upscale_method: WgpuUpscaleMethod,
    display_rect: GpuDisplayRect,
    deband: ResolvedDeband,
) -> EasuCachePlan {
    let full = display_rect.full_size;
    let full_fits_limit = full[0] > 0
        && full[1] > 0
        && full[0] <= max_texture_dimension_2d
        && full[1] <= max_texture_dimension_2d;
    let full_bytes = texture_byte_size(full, 1);
    if full_fits_limit && full_bytes <= EASU_FULL_CACHE_MAX_BYTES {
        let full_rect = GpuDisplayRect {
            origin: [0, 0],
            visible_size: full,
            sample_offset: [0, 0],
            full_size: full,
        };
        let key = intermediate_texture_key(
            source_key,
            source_size,
            output_size,
            effects,
            wgpu_upscale_method,
            full_rect,
            deband,
        );
        return EasuCachePlan {
            texture_key: key,
            content_signature: key,
            texture_size: full,
            easu_sample_offset: [0, 0],
            rcas_sample_offset: display_rect.sample_offset,
            rcas_full_size: full,
        };
    }

    let content_signature = intermediate_texture_key(
        source_key,
        source_size,
        output_size,
        effects,
        wgpu_upscale_method,
        display_rect,
        deband,
    );
    EasuCachePlan {
        texture_key: easu_viewport_slot_key(slot_id, display_rect.visible_size),
        content_signature,
        texture_size: display_rect.visible_size,
        easu_sample_offset: display_rect.sample_offset,
        rcas_sample_offset: [0, 0],
        rcas_full_size: display_rect.visible_size,
    }
}

fn easu_viewport_slot_key(slot_id: u64, visible_size: [u32; 2]) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    "easu_viewport_slot".hash(&mut hasher);
    slot_id.hash(&mut hasher);
    visible_size.hash(&mut hasher);
    hasher.finish()
}

pub(super) fn intermediate_texture_key(
    source_key: GpuPaintSourceKey,
    source_size: [usize; 2],
    output_size: [usize; 2],
    effects: ViewEffects,
    wgpu_upscale_method: WgpuUpscaleMethod,
    display_rect: GpuDisplayRect,
    deband: ResolvedDeband,
) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    // EASU renders from the (possibly debanded) source bind group; key on it.
    deband.hash(&mut hasher);
    source_key.hash(&mut hasher);
    source_size.hash(&mut hasher);
    output_size.hash(&mut hasher);
    effects.hash(&mut hasher);
    wgpu_upscale_method.token().hash(&mut hasher);
    display_rect.visible_size.hash(&mut hasher);
    display_rect.sample_offset.hash(&mut hasher);
    display_rect.full_size.hash(&mut hasher);
    hasher.finish()
}

pub(super) fn source_texture_content_key(
    source_key: GpuPaintSourceKey,
    source_size: [usize; 2],
    output_size: [usize; 2],
    effects: ViewEffects,
    deband: ResolvedDeband,
) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    "source_texture_content".hash(&mut hasher);
    source_key.hash(&mut hasher);
    source_size.hash(&mut hasher);
    output_size.hash(&mut hasher);
    effects.hash(&mut hasher);
    // The debanded pre-pass changes the pixels every downstream stage renders
    // from, so the content roots must separate per strength — otherwise a
    // strength change keeps serving stale rendered=true chain intermediates
    // until LRU eviction.
    deband.hash(&mut hasher);
    hasher.finish()
}

// established key surface; the linear flag pushed it to 8 args
#[allow(clippy::too_many_arguments)]
pub(super) fn downscale_intermediate_texture_key(
    namespace: &'static str,
    content_key: u64,
    downscaler: WgpuDownscaleMethod,
    effects: ViewEffects,
    linear_downscale: bool,
    stage_size: [u32; 2],
    current_size: [usize; 2],
    stage_index: u32,
) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    namespace.hash(&mut hasher);
    content_key.hash(&mut hasher);
    downscaler.token().hash(&mut hasher);
    // The first pyramid stage bakes `effects` into its output, and every later stage inherits that
    // through its input. `content_key` only carries `effects` on the direct-from-source path; on the
    // post-realtime-SR path it does not, so hash `effects` here to keep the key content-complete
    // (harmless redundancy on the source path — it only splits cache entries).
    effects.hash(&mut hasher);
    // Linear-light changes every downscale stage's pixels; keying on it lets a
    // live settings toggle re-render instead of serving the other mode's
    // rendered=true intermediates until LRU eviction (the V10 stale-key lesson).
    linear_downscale.hash(&mut hasher);
    stage_size.hash(&mut hasher);
    current_size.hash(&mut hasher);
    stage_index.hash(&mut hasher);
    hasher.finish()
}

// NOTE: deliberately NOT keyed on linear-downscale — the hardware-mipmap chain
// blends in hardware trilinear sampling and stays gamma regardless of the flag
// (see the V13 deviation note in gpu_effect.wgsl), so its pixels are flag-free.
pub(super) fn mipmap_intermediate_texture_key(content_key: u64, effects: ViewEffects) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    "hardware_mipmap_linear".hash(&mut hasher);
    content_key.hash(&mut hasher);
    // Mip 0 bakes `effects` into the chain; `content_key` omits `effects` on the post-realtime-SR
    // path, so hash it here to keep the key content-complete.
    effects.hash(&mut hasher);
    hasher.finish()
}
