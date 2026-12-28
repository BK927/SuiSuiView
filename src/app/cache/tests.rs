use super::{
    best_page_key_excluding_preview_fallback_in_cache, best_page_key_in_cache,
    final_quality_page_key_in_cache, lower_resolution_page_keys, page_cache_state_from_hit,
    prepared_target_intent_for_view, should_allow_cpu_display_upscale,
    texture_cache_budget_bytes_for, touch_normal_navigation_page_keys, PageCacheKey,
    TextureCacheKey, TextureSampling,
};
use crate::app::perf::PageCacheState;
use crate::app::test_app::{dummy_page, strip_test_app, temp_test_dir};
use crate::app::ViewMode;
use crate::core::effects::{ImageFilter, ViewEffects};
use crate::core::source::PageId;
use crate::core::state::{
    AppSettings, CacheMemoryMode, CpuScaleFilter, FitMode, RendererMode, AMPLE_TOTAL_BUDGET_BYTES,
    MANUAL_CACHE_MB_MAX, MANUAL_CACHE_MB_MIN, SAVER_TOTAL_BUDGET_BYTES,
    STANDARD_TOTAL_BUDGET_BYTES,
};
use crate::core::worker::{
    preview_prefetch_indices, DecodeOptions, DecodeStrategy, NavigationDirection,
    MAX_TARGET_LONG_EDGE, PREVIEW_TARGET_LONG_EDGE,
};
use lru::LruCache;
use std::fs;
use std::num::NonZeroUsize;

#[test]
fn best_page_key_uses_preview_until_exact_target_arrives() {
    let mut cache = LruCache::new(NonZeroUsize::new(4).unwrap());
    let preview_key = PageCacheKey {
        page_id: PageId(7),
        target_long_edge: PREVIEW_TARGET_LONG_EDGE,
        decode: DecodeOptions::default(),
    };
    let exact_key = PageCacheKey {
        page_id: PageId(7),
        target_long_edge: 4096,
        decode: DecodeOptions::default(),
    };

    cache.put(preview_key, dummy_page(PREVIEW_TARGET_LONG_EDGE));
    assert_eq!(best_page_key_in_cache(&cache, exact_key), Some(preview_key));

    cache.put(exact_key, dummy_page(4096));
    assert_eq!(best_page_key_in_cache(&cache, exact_key), Some(exact_key));
}

#[test]
fn best_page_key_keeps_original_targets_out_of_navigation_fallback() {
    let mut cache = LruCache::new(NonZeroUsize::new(4).unwrap());
    let requested = PageCacheKey {
        page_id: PageId(7),
        target_long_edge: MAX_TARGET_LONG_EDGE,
        decode: DecodeOptions::default(),
    };
    let original = PageCacheKey {
        target_long_edge: MAX_TARGET_LONG_EDGE + 1,
        ..requested
    };

    cache.put(original, dummy_page(MAX_TARGET_LONG_EDGE + 1));

    assert_eq!(best_page_key_in_cache(&cache, requested), None);
    assert_eq!(best_page_key_in_cache(&cache, original), Some(original));
}

#[test]
fn best_page_key_without_preview_uses_smaller_navigation_target_for_resize_recovery() {
    let mut cache = LruCache::new(NonZeroUsize::new(4).unwrap());
    let cached = PageCacheKey {
        page_id: PageId(7),
        target_long_edge: 1536,
        decode: DecodeOptions::default(),
    };
    let requested = PageCacheKey {
        target_long_edge: 2304,
        ..cached
    };

    cache.put(cached, dummy_page(cached.target_long_edge));

    assert_eq!(
        best_page_key_excluding_preview_fallback_in_cache(&cache, requested),
        Some(cached)
    );
}

#[test]
fn best_page_key_without_preview_uses_larger_navigation_target_for_dpi_downshift() {
    let mut cache = LruCache::new(NonZeroUsize::new(4).unwrap());
    let requested = PageCacheKey {
        page_id: PageId(7),
        target_long_edge: 1536,
        decode: DecodeOptions::default(),
    };
    let cached = PageCacheKey {
        target_long_edge: 2304,
        ..requested
    };

    cache.put(cached, dummy_page(cached.target_long_edge));

    assert_eq!(
        best_page_key_excluding_preview_fallback_in_cache(&cache, requested),
        Some(cached)
    );
}

#[test]
fn best_page_key_without_preview_does_not_promote_preview_target() {
    let mut cache = LruCache::new(NonZeroUsize::new(4).unwrap());
    let preview = PageCacheKey {
        page_id: PageId(7),
        target_long_edge: PREVIEW_TARGET_LONG_EDGE,
        decode: DecodeOptions::default(),
    };
    let requested = PageCacheKey {
        target_long_edge: 2048,
        ..preview
    };

    cache.put(preview, dummy_page(preview.target_long_edge));

    assert_eq!(
        best_page_key_excluding_preview_fallback_in_cache(&cache, requested),
        None
    );
}

#[test]
fn best_page_key_without_preview_keeps_original_targets_out_of_navigation_fallback() {
    let mut cache = LruCache::new(NonZeroUsize::new(4).unwrap());
    let requested = PageCacheKey {
        page_id: PageId(7),
        target_long_edge: MAX_TARGET_LONG_EDGE,
        decode: DecodeOptions::default(),
    };
    let original = PageCacheKey {
        target_long_edge: MAX_TARGET_LONG_EDGE + 1,
        ..requested
    };

    cache.put(original, dummy_page(original.target_long_edge));

    assert_eq!(
        best_page_key_excluding_preview_fallback_in_cache(&cache, requested),
        None
    );
}

#[test]
fn final_quality_page_key_rejects_previews_for_navigation_commit() {
    let mut cache = LruCache::new(NonZeroUsize::new(4).unwrap());
    let requested = PageCacheKey {
        page_id: PageId(7),
        target_long_edge: 2048,
        decode: DecodeOptions::default(),
    };
    let preview = PageCacheKey {
        target_long_edge: PREVIEW_TARGET_LONG_EDGE,
        ..requested
    };
    let exact_or_better = PageCacheKey {
        target_long_edge: 4096,
        ..requested
    };

    cache.put(preview, dummy_page(PREVIEW_TARGET_LONG_EDGE));
    assert_eq!(final_quality_page_key_in_cache(&cache, requested), None);

    cache.put(exact_or_better, dummy_page(4096));
    assert_eq!(
        final_quality_page_key_in_cache(&cache, requested),
        Some(exact_or_better)
    );
    assert_eq!(
        best_page_key_in_cache(&cache, requested),
        Some(exact_or_better)
    );
}

#[test]
fn final_quality_page_key_rejects_original_for_navigation_commit() {
    let mut cache = LruCache::new(NonZeroUsize::new(4).unwrap());
    let requested = PageCacheKey {
        page_id: PageId(7),
        target_long_edge: MAX_TARGET_LONG_EDGE,
        decode: DecodeOptions::default(),
    };
    let original = PageCacheKey {
        target_long_edge: MAX_TARGET_LONG_EDGE + 1,
        ..requested
    };

    cache.put(original, dummy_page(MAX_TARGET_LONG_EDGE + 1));

    assert_eq!(final_quality_page_key_in_cache(&cache, requested), None);
    assert_eq!(
        final_quality_page_key_in_cache(&cache, original),
        Some(original)
    );
}

#[test]
fn lower_resolution_page_keys_only_matches_same_page_and_decode() {
    let mut cache = LruCache::new(NonZeroUsize::new(4).unwrap());
    let decode = DecodeOptions::default();
    let inserted = PageCacheKey {
        page_id: PageId(7),
        target_long_edge: 4096,
        decode,
    };
    let preview = PageCacheKey {
        target_long_edge: PREVIEW_TARGET_LONG_EDGE,
        ..inserted
    };
    let other_page = PageCacheKey {
        page_id: PageId(8),
        ..preview
    };
    let other_decode = PageCacheKey {
        decode: DecodeOptions {
            apply_embedded_icc: true,
            ..decode
        },
        ..preview
    };
    let larger = PageCacheKey {
        target_long_edge: 8192,
        ..inserted
    };

    cache.put(preview, dummy_page(PREVIEW_TARGET_LONG_EDGE));
    cache.put(other_page, dummy_page(PREVIEW_TARGET_LONG_EDGE));
    cache.put(other_decode, dummy_page(PREVIEW_TARGET_LONG_EDGE));
    cache.put(larger, dummy_page(8192));

    assert_eq!(lower_resolution_page_keys(&cache, inserted), vec![preview]);
}

#[test]
fn lower_resolution_page_keys_keeps_navigation_keys_for_original_insert() {
    let mut cache = LruCache::new(NonZeroUsize::new(4).unwrap());
    let inserted = PageCacheKey {
        page_id: PageId(7),
        target_long_edge: MAX_TARGET_LONG_EDGE + 2,
        decode: DecodeOptions::default(),
    };
    let preview = PageCacheKey {
        target_long_edge: PREVIEW_TARGET_LONG_EDGE,
        ..inserted
    };
    let navigation = PageCacheKey {
        target_long_edge: MAX_TARGET_LONG_EDGE,
        ..inserted
    };
    let smaller_original = PageCacheKey {
        target_long_edge: MAX_TARGET_LONG_EDGE + 1,
        ..inserted
    };

    cache.put(preview, dummy_page(PREVIEW_TARGET_LONG_EDGE));
    cache.put(navigation, dummy_page(MAX_TARGET_LONG_EDGE));
    cache.put(smaller_original, dummy_page(MAX_TARGET_LONG_EDGE + 1));

    assert_eq!(
        lower_resolution_page_keys(&cache, inserted),
        vec![smaller_original]
    );
}

#[test]
fn original_insert_touches_visible_navigation_key_before_lru_push() {
    let mut cache = LruCache::new(NonZeroUsize::new(4).unwrap());
    let decode = DecodeOptions::default();
    let navigation = PageCacheKey {
        page_id: PageId(7),
        target_long_edge: MAX_TARGET_LONG_EDGE,
        decode,
    };
    let filler_a = PageCacheKey {
        page_id: PageId(8),
        ..navigation
    };
    let filler_b = PageCacheKey {
        page_id: PageId(9),
        ..navigation
    };
    let filler_c = PageCacheKey {
        page_id: PageId(10),
        ..navigation
    };
    let original = PageCacheKey {
        target_long_edge: MAX_TARGET_LONG_EDGE + 1,
        ..navigation
    };

    cache.put(navigation, dummy_page(MAX_TARGET_LONG_EDGE));
    cache.put(filler_a, dummy_page(MAX_TARGET_LONG_EDGE));
    cache.put(filler_b, dummy_page(MAX_TARGET_LONG_EDGE));
    cache.put(filler_c, dummy_page(MAX_TARGET_LONG_EDGE));

    touch_normal_navigation_page_keys(&mut cache, &[navigation.page_id], decode);
    let evicted = cache.push(original, dummy_page(MAX_TARGET_LONG_EDGE + 1));

    assert_eq!(evicted.map(|(key, _page)| key), Some(filler_a));
    assert!(cache.peek(&navigation).is_some());
    assert!(cache.peek(&original).is_some());
}

#[test]
fn page_cache_state_tracks_exact_preview_and_fallback() {
    let requested = PageCacheKey {
        page_id: PageId(3),
        target_long_edge: 2048,
        decode: DecodeOptions::default(),
    };
    let preview = PageCacheKey {
        target_long_edge: PREVIEW_TARGET_LONG_EDGE,
        ..requested
    };
    let fallback = PageCacheKey {
        target_long_edge: 4096,
        ..requested
    };

    assert_eq!(
        page_cache_state_from_hit(Some(requested), requested),
        PageCacheState::DecodedExact
    );
    assert_eq!(
        page_cache_state_from_hit(Some(preview), requested),
        PageCacheState::DecodedPreview
    );
    assert_eq!(
        page_cache_state_from_hit(Some(fallback), requested),
        PageCacheState::DecodedFallback
    );
    assert_eq!(
        page_cache_state_from_hit(None, requested),
        PageCacheState::Miss
    );
}

#[test]
fn texture_cache_key_tracks_effects_without_changing_page_key() {
    let page = PageCacheKey {
        page_id: PageId(1),
        target_long_edge: 2048,
        decode: DecodeOptions::default(),
    };
    let normal = TextureCacheKey {
        picture: None,
        page,
        effects: ViewEffects::default(),
        sampling: TextureSampling::Linear,
    };
    let inverted = TextureCacheKey {
        picture: None,
        page,
        effects: ViewEffects {
            invert_colors: true,
            ..ViewEffects::default()
        },
        sampling: TextureSampling::Linear,
    };

    assert_ne!(normal, inverted);
    assert_eq!(normal.page, inverted.page);
}

#[test]
fn texture_cache_key_tracks_sampling_without_changing_page_key() {
    let page = PageCacheKey {
        page_id: PageId(1),
        target_long_edge: 4096,
        decode: DecodeOptions::default(),
    };
    let linear = TextureCacheKey {
        picture: None,
        page,
        effects: ViewEffects::default(),
        sampling: TextureSampling::Linear,
    };
    let nearest = TextureCacheKey {
        picture: None,
        page,
        effects: ViewEffects::default(),
        sampling: TextureSampling::Nearest,
    };

    assert_ne!(linear, nearest);
    assert_eq!(linear.page, nearest.page);
}

#[test]
fn effects_filter_is_part_of_texture_key() {
    let page = PageCacheKey {
        page_id: PageId(0),
        target_long_edge: 1024,
        decode: DecodeOptions::default(),
    };
    let none = TextureCacheKey {
        picture: None,
        page,
        effects: ViewEffects::default(),
        sampling: TextureSampling::Linear,
    };
    let filtered = TextureCacheKey {
        picture: None,
        page,
        effects: ViewEffects {
            filter: ImageFilter::SmoothSharpen,
            ..ViewEffects::default()
        },
        sampling: TextureSampling::Linear,
    };

    assert_ne!(none, filtered);
}

#[test]
fn page_cache_key_tracks_decode_options() {
    let normal = PageCacheKey {
        page_id: PageId(0),
        target_long_edge: 2048,
        decode: DecodeOptions::default(),
    };
    let icc = PageCacheKey {
        decode: DecodeOptions {
            strategy: DecodeStrategy::Auto,
            apply_exif_orientation: true,
            apply_embedded_icc: true,
            ..DecodeOptions::default()
        },
        ..normal
    };

    assert_ne!(normal, icc);
}

#[test]
fn prepared_target_intent_splits_large_fit_from_original_inspection() {
    use crate::core::worker::PreparedTargetIntent;

    assert_eq!(
        prepared_target_intent_for_view(FitMode::FitPage, 1.0, 3840),
        PreparedTargetIntent::NormalNavigation
    );
    assert_eq!(
        prepared_target_intent_for_view(FitMode::FitWidth, 1.0, 5120),
        PreparedTargetIntent::LargeFitDisplay
    );
    assert_eq!(
        prepared_target_intent_for_view(FitMode::Manual, 1.0, 3840),
        PreparedTargetIntent::OriginalInspection
    );
    assert_eq!(
        prepared_target_intent_for_view(FitMode::Original, 1.0, 3840),
        PreparedTargetIntent::OriginalInspection
    );
}

#[test]
fn preview_prefetch_indices_cover_forward_window() {
    let pages = preview_prefetch_indices(0, 20, NavigationDirection::Forward, 1);

    assert_eq!(pages.first(), Some(&0));
    assert!(pages.contains(&19));
}

#[test]
fn texture_cache_budget_keeps_visible_and_transition_pages_bounded() {
    // A generous cap lets the content-derived goal (and its MIN floor) decide.
    let cap = 512 * 1024 * 1024;
    assert_eq!(
        texture_cache_budget_bytes_for(1024, 1, false, cap),
        64 * 1024 * 1024
    );
    assert_eq!(
        texture_cache_budget_bytes_for(4096, 1, false, cap),
        128 * 1024 * 1024
    );
    // Transition doubles the visible-page goal (1 + 1 transition + 1 = 3 pages at 64 MB each).
    assert_eq!(
        texture_cache_budget_bytes_for(4096, 1, true, cap),
        192 * 1024 * 1024
    );
    // A tight total-budget cap dominates the larger content goal.
    assert_eq!(
        texture_cache_budget_bytes_for(8192, 2, true, 80 * 1024 * 1024),
        80 * 1024 * 1024
    );
    // The MIN texture floor always wins, even below a sub-minimum cap.
    assert_eq!(
        texture_cache_budget_bytes_for(1024, 1, false, 16 * 1024 * 1024),
        64 * 1024 * 1024
    );
}

#[test]
fn manual_total_budget_is_clamped() {
    let mut settings = AppSettings {
        cache_memory_mode: CacheMemoryMode::Manual,
        manual_cache_mb: MANUAL_CACHE_MB_MIN - 1,
        ..AppSettings::default()
    };

    assert_eq!(
        super::total_memory_budget_bytes(&settings),
        MANUAL_CACHE_MB_MIN as usize * 1024 * 1024
    );
    settings.manual_cache_mb = MANUAL_CACHE_MB_MAX + 1;
    assert_eq!(
        super::total_memory_budget_bytes(&settings),
        MANUAL_CACHE_MB_MAX as usize * 1024 * 1024
    );
}

#[test]
fn preset_total_budgets_are_fixed_regardless_of_renderer() {
    for renderer_mode in RendererMode::ALL {
        let settings = |mode| AppSettings {
            cache_memory_mode: mode,
            renderer_mode,
            ..AppSettings::default()
        };
        assert_eq!(
            super::total_memory_budget_bytes(&settings(CacheMemoryMode::Saver)),
            SAVER_TOTAL_BUDGET_BYTES
        );
        assert_eq!(
            super::total_memory_budget_bytes(&settings(CacheMemoryMode::Standard)),
            STANDARD_TOTAL_BUDGET_BYTES
        );
        assert_eq!(
            super::total_memory_budget_bytes(&settings(CacheMemoryMode::Ample)),
            AMPLE_TOTAL_BUDGET_BYTES
        );
    }
}

#[test]
fn automatic_total_budget_is_mode_aware_and_bounded() {
    // Glow: 2% of RAM, clamped to [128, 256] MB.
    assert_eq!(
        super::automatic_total_budget_bytes_for(
            RendererMode::LowMemoryGlow,
            8 * 1024 * 1024 * 1024
        ),
        (8 * 1024 * 1024 * 1024) / 50
    );
    assert_eq!(
        super::automatic_total_budget_bytes_for(
            RendererMode::LowMemoryGlow,
            2 * 1024 * 1024 * 1024
        ),
        128 * 1024 * 1024
    );
    assert_eq!(
        super::automatic_total_budget_bytes_for(
            RendererMode::LowMemoryGlow,
            64 * 1024 * 1024 * 1024
        ),
        256 * 1024 * 1024
    );
    // Wgpu: 4% of RAM, clamped to [256, 768] MB.
    assert_eq!(
        super::automatic_total_budget_bytes_for(RendererMode::Wgpu, 8 * 1024 * 1024 * 1024),
        (8 * 1024 * 1024 * 1024) / 25
    );
    assert_eq!(
        super::automatic_total_budget_bytes_for(RendererMode::Wgpu, 2 * 1024 * 1024 * 1024),
        256 * 1024 * 1024
    );
    assert_eq!(
        super::automatic_total_budget_bytes_for(RendererMode::Wgpu, 64 * 1024 * 1024 * 1024),
        768 * 1024 * 1024
    );
}

#[test]
fn pool_derivations_split_total_by_renderer_mode() {
    let base = |renderer_mode| AppSettings {
        cache_memory_mode: CacheMemoryMode::Ample,
        renderer_mode,
        ..AppSettings::default()
    };
    // Ample = 768 MB total, divides by 100 cleanly at the MB scale.
    let total = AMPLE_TOTAL_BUDGET_BYTES;
    let share = |numer: usize| total / 100 * numer;

    let wgpu = base(RendererMode::Wgpu);
    assert_eq!(super::cache_budget_bytes(&wgpu), share(35));
    assert_eq!(super::texture_cache_budget_cap_bytes(&wgpu), share(25));
    assert_eq!(super::gpu_source_texture_budget_bytes(&wgpu), share(25));
    // V12: the fp16 intermediate floor (192 MB) now exceeds the 15% Ample share
    // (~115 MB), so the floor dominates the intermediate pool here rather than
    // the raw split. The three pools above still follow their shares.
    assert_eq!(
        super::gpu_intermediate_texture_budget_bytes(&wgpu),
        192 * 1024 * 1024
    );

    // Glow redistributes the unused 40% GPU share into decode + texture.
    let glow = base(RendererMode::LowMemoryGlow);
    assert_eq!(super::cache_budget_bytes(&glow), share(55));
    assert_eq!(super::texture_cache_budget_cap_bytes(&glow), share(45));
}

#[test]
fn pool_derivations_respect_minimum_floors_at_smallest_budget() {
    // 64 MB total (Manual floor) is below every pool's MIN, so the floors dominate.
    let settings = AppSettings {
        cache_memory_mode: CacheMemoryMode::Manual,
        manual_cache_mb: MANUAL_CACHE_MB_MIN,
        renderer_mode: RendererMode::Wgpu,
        ..AppSettings::default()
    };
    assert_eq!(
        super::total_memory_budget_bytes(&settings),
        64 * 1024 * 1024
    );
    // Decode + texture floors are both 64 MB.
    assert_eq!(super::cache_budget_bytes(&settings), 64 * 1024 * 1024);
    assert_eq!(
        super::texture_cache_budget_cap_bytes(&settings),
        64 * 1024 * 1024
    );
    // GPU floors keep the current page + SR round-trip viable. The intermediate
    // floor is 192 MB post-V12 (fp16 intermediates are 8 bytes/px, so one page's
    // full chain costs ~2x what it did at 8-bit).
    assert_eq!(
        super::gpu_source_texture_budget_bytes(&settings),
        64 * 1024 * 1024
    );
    assert_eq!(
        super::gpu_intermediate_texture_budget_bytes(&settings),
        192 * 1024 * 1024
    );
}

#[test]
fn gpu_display_upscale_disables_cpu_prepare_upscale() {
    // WGPU mode with a GPU display upscaler owns the enlargement, so the CPU
    // prepare step must not also upscale, regardless of the CPU filter.
    assert!(!should_allow_cpu_display_upscale(
        FitMode::FitPage,
        true,
        false,
        CpuScaleFilter::Lanczos3,
    ));
    assert!(!should_allow_cpu_display_upscale(
        FitMode::Manual,
        true,
        false,
        CpuScaleFilter::Lanczos3,
    ));
}

#[test]
fn glow_kernel_disables_cpu_prepare_upscale() {
    // Glow with the kernel shader healthy owns the draw-time enlargement, so
    // the page stays native regardless of the (kernel) CPU filter.
    for fit_mode in [FitMode::FitPage, FitMode::FitWidth, FitMode::FitHeight] {
        assert!(!should_allow_cpu_display_upscale(
            fit_mode,
            false,
            true,
            CpuScaleFilter::Lanczos3,
        ));
    }
}

#[test]
fn cpu_prepare_upscale_enabled_for_fit_modes_without_gpu_upscaler() {
    // Glow mode, no kernel routed (e.g. shader failed, or a non-kernel filter):
    // the user's CPU upscale filter enlarges fit-mode pages during preparation.
    for fit_mode in [FitMode::FitPage, FitMode::FitWidth, FitMode::FitHeight] {
        assert!(should_allow_cpu_display_upscale(
            fit_mode,
            false,
            false,
            CpuScaleFilter::Lanczos3,
        ));
    }
    // Bilinear equals the free hardware sampler, so stay native and let the
    // sampler enlarge instead of caching a large upscaled page.
    assert!(!should_allow_cpu_display_upscale(
        FitMode::FitPage,
        false,
        false,
        CpuScaleFilter::Bilinear,
    ));
    // Manual zoom and original size never CPU-upscale.
    assert!(!should_allow_cpu_display_upscale(
        FitMode::Manual,
        false,
        false,
        CpuScaleFilter::Lanczos3,
    ));
    assert!(!should_allow_cpu_display_upscale(
        FitMode::Original,
        false,
        false,
        CpuScaleFilter::Lanczos3,
    ));
}

#[test]
fn an_oversized_decode_stands_in_until_the_normal_one_arrives() {
    let dir = temp_test_dir("oversized-stand-in");
    let (mut app, ctx, _) = strip_test_app(&dir, "tall-book", 2, false);
    app.view_mode = ViewMode::Single;
    app.fit_mode = FitMode::FitPage;
    app.session.target_long_edge = 2048;
    let normal = app.page_key_at(0, 2048).unwrap();
    let oversized = PageCacheKey {
        target_long_edge: MAX_TARGET_LONG_EDGE + 2000,
        ..normal
    };
    app.session
        .decoded_pages
        .put(oversized, dummy_page(oversized.target_long_edge));

    // Painted, but not a finished page turn.
    assert_eq!(app.oversized_page_key(normal), Some(oversized));
    assert!(app.final_quality_page_key(normal).is_none());
    app.schedule_original_inspection_cache_cleanup(&ctx);
    std::thread::sleep(std::time::Duration::from_millis(40));
    app.drain_pending_original_inspection_cache_cleanup(&ctx);
    assert!(app.session.decoded_pages.peek(&oversized).is_some());

    app.session.decoded_pages.put(normal, dummy_page(2048));
    app.drain_pending_original_inspection_cache_cleanup(&ctx);
    assert!(app.session.decoded_pages.peek(&oversized).is_none());
    assert!(!app.original_inspection_cache_cleanup_pending());
    drop(app);
    let _ = fs::remove_dir_all(&dir);
}
