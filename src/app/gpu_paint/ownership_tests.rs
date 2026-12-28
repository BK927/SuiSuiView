use super::*;
use crate::core::source::PageId;
use crate::core::worker::DecodeOptions;
use std::num::NonZeroUsize;

#[test]
fn rgba_upload_borrows_canonical_pixels() {
    let pixels = PagePixels::Rgba(vec![17, 29, 53, 127, 255, 0, 91, 0].into());
    let mut bands = 0;
    pools::for_each_upload_band(&pixels, 2, |first_row, upload| {
        assert_eq!(first_row, 0);
        assert_eq!(upload.as_ptr(), pixels.as_slice().as_ptr());
        assert_eq!(upload, pixels.as_slice());
        bands += 1;
    });
    assert_eq!(bands, 1);
}

#[test]
fn luma_upload_expands_without_retaining_rgba() {
    let pixels = PagePixels::Luma(vec![0, 127, 255].into());
    pools::for_each_upload_band(&pixels, 3, |first_row, upload| {
        assert_eq!(first_row, 0);
        assert_eq!(
            upload,
            &[0, 0, 0, 255, 127, 127, 127, 255, 255, 255, 255, 255]
        );
    });
    assert_eq!(pixels.byte_len(), 3);
}

#[test]
fn the_bands_of_a_tall_gray_page_make_the_whole_page() {
    let (width, height) = (3, pools::GRAY_UPLOAD_ROWS * 2 + 7);
    let gray: Vec<u8> = (0..width * height)
        .map(|pixel| (pixel % 251) as u8)
        .collect();
    let pixels = PagePixels::Luma(gray.into());
    let mut page = Vec::new();
    let mut starts = Vec::new();
    pools::for_each_upload_band(&pixels, width, |first_row, upload| {
        assert_eq!(page.len(), first_row * width * 4);
        starts.push(first_row);
        page.extend_from_slice(upload);
    });
    let band = pools::GRAY_UPLOAD_ROWS;
    assert_eq!(starts, [0, band, band * 2]);
    assert_eq!(page, pixels.to_rgba_vec(width, height));
}

#[test]
#[ignore = "local allocation probe with generated pixels; not a page-turn benchmark"]
fn rgba_upload_preparation_probe() {
    use std::hint::black_box;
    use std::time::Instant;

    for size in [[2048, 3072], [4096, 4096]] {
        let pixels = PagePixels::Rgba(vec![127; size[0] * size[1] * 4].into());
        let mut copy_ns = Vec::new();
        let mut borrow_ns = Vec::new();
        for iteration in 0..33 {
            let start = Instant::now();
            let copy = black_box(pixels.to_rgba_vec(size[0], size[1]));
            let copied_in = start.elapsed().as_nanos();
            assert_eq!(copy.len(), pixels.byte_len());
            drop(copy);
            let start = Instant::now();
            pools::for_each_upload_band(black_box(&pixels), size[0], |_, upload| {
                black_box(upload);
            });
            let borrowed_in = start.elapsed().as_nanos();
            if iteration > 0 {
                copy_ns.push(copied_in);
                borrow_ns.push(borrowed_in);
            }
        }
        copy_ns.sort_unstable();
        borrow_ns.sort_unstable();
        println!(
            "{{\"event\":\"rgba_upload_preparation\",\"width\":{},\"height\":{},\"samples\":32,\"avoided_copy_bytes\":{},\"copy_p50_ns\":{},\"copy_p95_ns\":{},\"copy_max_ns\":{},\"borrow_p50_ns\":{},\"borrow_p95_ns\":{},\"borrow_max_ns\":{}}}",
            size[0], size[1], pixels.byte_len(), copy_ns[15], copy_ns[30], copy_ns[31],
            borrow_ns[15], borrow_ns[30], borrow_ns[31],
        );
    }
}

fn source_key(page: u32) -> GpuPaintSourceKey {
    GpuPaintSourceKey {
        book: 1,
        page: PageCacheKey {
            page_id: PageId(page),
            target_long_edge: 64,
            decode: DecodeOptions::default(),
        },
    }
}

fn insert_draw(
    resources: &mut GpuPaintResources,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    id: u64,
    binding: Arc<wgpu::BindGroup>,
    intermediates: Vec<Arc<GpuIntermediateTexture>>,
) {
    let params = crate::core::gpu_effect::params_for_effects(
        [64, 64],
        [64, 64],
        ViewEffects::default(),
        WgpuUpscaleMethod::None,
        WgpuDownscaleMethod::Bilinear,
        [0, 0],
        [64, 64],
        1.0,
    );
    let (buffer, params_binding) = resources.recycle_params_pair(device, queue, id, params);
    resources.insert_draw_state(
        id,
        GpuDrawState::new(binding, buffer, params_binding, intermediates),
    );
}

#[test]
#[ignore = "requires a local WGPU adapter; no app, user profile, or media files"]
fn evicted_sources_release_retired_direct_draws() {
    pollster::block_on(async {
        let (device, queue) = tests::smoke_device().await.expect("GPU adapter required");
        let pixels = PagePixels::Rgba(vec![128; 64 * 64 * 4].into());
        let mut resources = GpuPaintResources::new(&device, wgpu::TextureFormat::Rgba8Unorm);
        for capacity_eviction in [false, true] {
            resources.source_textures.clear();
            resources.source_texture_bytes = 0;
            resources.draw_bind_groups.clear();
            resources.draw_state_intermediate_bytes = 0;
            resources
                .source_textures
                .resize(NonZeroUsize::new(if capacity_eviction { 1 } else { 32 }).unwrap());
            resources.source_texture_budget_bytes = 64 * 64 * 4;
            resources.current_pass = 1;
            resources.ensure_source_texture(&device, &queue, source_key(1), [64, 64], &pixels);
            let binding = resources
                .source_textures
                .peek(&source_key(1))
                .unwrap()
                .bind_group
                .clone();
            let lifetime = Arc::downgrade(&binding);
            insert_draw(
                &mut resources,
                &device,
                &queue,
                1,
                binding.clone(),
                Vec::new(),
            );
            insert_draw(&mut resources, &device, &queue, 2, binding, Vec::new());
            // Cached quality output has independent storage and remains reusable.
            resources.ensure_intermediate_texture(&device, 9, [32, 32]);
            let intermediate = resources.intermediate_textures.peek(&9).unwrap().clone();
            let quality_bytes = intermediate.byte_size;
            insert_draw(
                &mut resources,
                &device,
                &queue,
                9,
                intermediate.bind_group.clone(),
                vec![intermediate],
            );
            resources.current_pass = 2;
            resources.ensure_source_texture(&device, &queue, source_key(2), [64, 64], &pixels);
            assert!(resources.source_textures.peek(&source_key(1)).is_none());
            assert!(lifetime.upgrade().is_none(), "a retired draw still owns the evicted source binding; capacity={capacity_eviction}");
            assert_eq!(resources.draw_bind_groups.len(), 1);
            assert!(resources.draw_bind_groups.peek(&9).is_some());
            assert_eq!(resources.draw_state_intermediate_bytes, quality_bytes);
            assert_eq!(resources.source_texture_bytes, 64 * 64 * 4);
        }
        device.poll(wgpu::PollType::Wait).unwrap();
    });
}

#[test]
#[ignore = "requires a local WGPU adapter; no app, user profile, or media files"]
fn current_pass_draw_survives_source_capacity_eviction() {
    pollster::block_on(async {
        let (device, queue) = tests::smoke_device().await.expect("GPU adapter required");
        let pixels = PagePixels::Rgba(vec![128; 64 * 64 * 4].into());
        let mut resources = GpuPaintResources::new(&device, wgpu::TextureFormat::Rgba8Unorm);
        resources
            .source_textures
            .resize(NonZeroUsize::new(1).unwrap());
        resources.current_pass = 1;
        resources.ensure_source_texture(&device, &queue, source_key(1), [64, 64], &pixels);
        let binding = resources
            .source_textures
            .peek(&source_key(1))
            .unwrap()
            .bind_group
            .clone();
        let lifetime = Arc::downgrade(&binding);
        insert_draw(&mut resources, &device, &queue, 1, binding, Vec::new());
        resources.ensure_source_texture(&device, &queue, source_key(2), [64, 64], &pixels);
        assert!(resources.source_textures.peek(&source_key(1)).is_none());
        assert!(resources.draw_bind_groups.peek(&1).is_some());
        assert!(
            lifetime.upgrade().is_some(),
            "current frame must still be able to paint"
        );
        device.poll(wgpu::PollType::Wait).unwrap();
    });
}

#[test]
#[ignore = "requires a local WGPU adapter; no app, user profile, or media files"]
fn nothing_of_a_closed_book_stays_in_the_pools() {
    pollster::block_on(async {
        let (device, queue) = tests::smoke_device().await.expect("GPU adapter required");
        let pixels = PagePixels::Rgba(vec![128; 64 * 64 * 4].into());
        let mut resources = GpuPaintResources::new(&device, wgpu::TextureFormat::Rgba8Unorm);
        resources.current_pass = 1;
        resources.ensure_source_texture(&device, &queue, source_key(1), [64, 64], &pixels);
        let source = resources.source_textures.peek(&source_key(1)).unwrap();
        let lifetime = Arc::downgrade(&source.bind_group);
        let binding = source.bind_group.clone();
        insert_draw(&mut resources, &device, &queue, 1, binding, Vec::new());
        resources.ensure_intermediate_texture(&device, 9, [32, 32]);
        let intermediate = resources.intermediate_textures.peek(&9).unwrap().clone();
        insert_draw(
            &mut resources,
            &device,
            &queue,
            9,
            intermediate.bind_group.clone(),
            vec![intermediate],
        );
        assert!(resources.draw_state_intermediate_bytes > 0);

        resources.drop_all_textures();

        assert!(resources.source_textures.is_empty());
        assert!(resources.draw_bind_groups.is_empty());
        assert!(resources.intermediate_textures.is_empty());
        assert!(lifetime.upgrade().is_none());
        assert_eq!(resources.source_texture_bytes, 0);
        assert_eq!(resources.draw_state_intermediate_bytes, 0);
        assert_eq!(resources.intermediate_texture_bytes, 0);
        device.poll(wgpu::PollType::Wait).unwrap();
    });
}

#[test]
#[ignore = "requires a local WGPU adapter; no app, user profile, or media files"]
fn source_above_the_texture_limit_is_skipped_not_allocated() {
    pollster::block_on(async {
        let (device, queue) = tests::smoke_device().await.expect("GPU adapter required");
        let too_wide = device.limits().max_texture_dimension_2d as usize + 1;
        let pixels = PagePixels::Rgba(vec![0; too_wide * 4].into());
        let mut resources = GpuPaintResources::new(&device, wgpu::TextureFormat::Rgba8Unorm);
        resources.current_pass = 1;

        let uploaded =
            resources.ensure_source_texture(&device, &queue, source_key(1), [too_wide, 1], &pixels);

        assert!(!uploaded);
        assert!(resources.source_textures.peek(&source_key(1)).is_none());
    });
}

#[test]
#[ignore = "requires a local WGPU adapter; no app, user profile, or media files"]
fn current_pass_intermediates_and_draws_survive_entry_count_limit() {
    pollster::block_on(async {
        let (device, queue) = tests::smoke_device().await.expect("GPU adapter required");
        let mut resources = GpuPaintResources::new(&device, wgpu::TextureFormat::Rgba8Unorm);
        resources.current_pass = 1;
        let total = super::GPU_INTERMEDIATE_TEXTURE_CACHE_LIMIT + 4;
        for id in 0..total as u64 {
            resources.ensure_intermediate_texture(&device, id, [16, 16]);
            let intermediate = resources.intermediate_textures.peek(&id).unwrap().clone();
            insert_draw(
                &mut resources,
                &device,
                &queue,
                id,
                intermediate.bind_group.clone(),
                vec![intermediate],
            );
        }
        assert_eq!(resources.intermediate_textures.len(), total);
        assert_eq!(resources.draw_bind_groups.len(), total);

        resources.current_pass = 2;
        let next_id = total as u64;
        resources.ensure_intermediate_texture(&device, next_id, [16, 16]);
        let intermediate = resources
            .intermediate_textures
            .peek(&next_id)
            .unwrap()
            .clone();
        insert_draw(
            &mut resources,
            &device,
            &queue,
            next_id,
            intermediate.bind_group.clone(),
            vec![intermediate],
        );
        assert_eq!(
            resources.intermediate_textures.len(),
            super::GPU_INTERMEDIATE_TEXTURE_CACHE_LIMIT
        );
        assert_eq!(
            resources.draw_bind_groups.len(),
            super::GPU_DRAW_BIND_GROUP_CACHE_LIMIT
        );
        device.poll(wgpu::PollType::Wait).unwrap();
    });
}

#[test]
fn hybrid_easu_caches_full_page_within_budget_and_reuses_slot_when_oversized() {
    use super::pools::easu_cache_plan;
    use super::GpuDisplayRect;
    use crate::core::deband::ResolvedDeband;

    let rect_top = GpuDisplayRect {
        origin: [0, 0],
        visible_size: [1920, 1080],
        sample_offset: [0, 0],
        full_size: [1920, 2700],
    };
    let rect_scrolled = GpuDisplayRect {
        sample_offset: [0, 420],
        ..rect_top
    };
    let plan_a = easu_cache_plan(
        16384,
        7,
        source_key(1),
        [960, 1350],
        [960, 1350],
        ViewEffects::default(),
        WgpuUpscaleMethod::WgslFsr1EasuRcas,
        rect_top,
        ResolvedDeband::Off,
    );
    let plan_b = easu_cache_plan(
        16384,
        7,
        source_key(1),
        [960, 1350],
        [960, 1350],
        ViewEffects::default(),
        WgpuUpscaleMethod::WgslFsr1EasuRcas,
        rect_scrolled,
        ResolvedDeband::Off,
    );
    // Within budget: scrolling keeps the exact same texture_key and content_signature,
    // forwarding only the scroll offset to the RCAS final composite.
    assert_eq!(plan_a.texture_key, plan_b.texture_key);
    assert_eq!(plan_a.content_signature, plan_b.content_signature);
    assert_eq!(plan_a.texture_size, [1920, 2700]);
    assert_eq!(plan_b.easu_sample_offset, [0, 0]);
    assert_eq!(plan_b.rcas_sample_offset, [0, 420]);

    // Over 96 MiB fp16 budget (e.g. deep zoom 6000x8000 = 384 MiB):
    // reuse the same viewport-sized slot texture while changing content_signature on scroll.
    let huge_top = GpuDisplayRect {
        origin: [0, 0],
        visible_size: [1920, 1080],
        sample_offset: [0, 0],
        full_size: [6000, 8000],
    };
    let huge_scrolled = GpuDisplayRect {
        sample_offset: [200, 300],
        ..huge_top
    };
    let huge_a = easu_cache_plan(
        16384,
        7,
        source_key(1),
        [1500, 2000],
        [1500, 2000],
        ViewEffects::default(),
        WgpuUpscaleMethod::WgslFsr1EasuRcas,
        huge_top,
        ResolvedDeband::Off,
    );
    let huge_b = easu_cache_plan(
        16384,
        7,
        source_key(1),
        [1500, 2000],
        [1500, 2000],
        ViewEffects::default(),
        WgpuUpscaleMethod::WgslFsr1EasuRcas,
        huge_scrolled,
        ResolvedDeband::Off,
    );
    assert_eq!(huge_a.texture_key, huge_b.texture_key);
    assert_ne!(huge_a.content_signature, huge_b.content_signature);
    assert_eq!(huge_a.texture_size, [1920, 1080]);
    assert_eq!(huge_b.easu_sample_offset, [200, 300]);
    assert_eq!(huge_b.rcas_sample_offset, [0, 0]);
}
