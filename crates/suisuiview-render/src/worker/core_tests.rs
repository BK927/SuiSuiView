use super::{
    clamp_navigation_target_long_edge, clamp_target_long_edge, display_dimensions,
    display_dimensions_with_upscale, prepare_image, prepare_image_with_options,
    prepare_image_with_strategy, prepare_unavailable_or_image_fallback, run_worker, CachedPageKey,
    DecodeBackend, DecodeOptions, DecodeStrategy, NavigationDirection, WorkerCommand, WorkerEvent,
    WorkerOptions, MAX_ORIGINAL_TARGET_LONG_EDGE, MAX_TARGET_LONG_EDGE,
};
use crossbeam_channel::unbounded;
use image::{DynamicImage, ImageFormat, Rgb, RgbImage};
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::thread;
use std::time::Duration;
use suisuiview_source::source::{BookSource, PageId, SharedSource, SourceError};
use suisuiview_state::state::{
    CpuScaleFilter, DecoderPreference, DecoderPreferences, FastPrepareOverride,
    FastPrepareOverrides,
};

#[test]
fn damaged_image_returns_error_instead_of_panicking() {
    assert!(prepare_image(b"not-an-image", 2048).is_err());
}

#[test]
fn supported_formats_decode_to_prepared_pages() {
    for format in [
        ImageFormat::Jpeg,
        ImageFormat::Png,
        ImageFormat::WebP,
        ImageFormat::Bmp,
        ImageFormat::Gif,
    ] {
        let bytes = encoded_test_image(format);
        let page = prepare_image(&bytes, 1024).unwrap();
        assert_eq!(page.original_width, 48);
        assert_eq!(page.original_height, 32);
        assert_eq!(page.display_width, 48);
        assert_eq!(page.display_height, 32);
    }
}

#[test]
fn decode_options_select_scale_filter_by_direction() {
    let options = DecodeOptions {
        cpu_upscale_filter: CpuScaleFilter::Lanczos3,
        cpu_downscale_filter: CpuScaleFilter::Hamming,
        ..DecodeOptions::default()
    };

    assert_eq!(
        options.scale_filter_for(800, 600, 400, 300),
        CpuScaleFilter::Hamming
    );
    assert_eq!(
        options.scale_filter_for(800, 600, 1200, 900),
        CpuScaleFilter::Lanczos3
    );
}

#[test]
fn decode_cache_token_tracks_cpu_upscale_filter_only_when_allowed() {
    let normal = DecodeOptions::default().cache_token();
    let changed_upscaler = DecodeOptions {
        cpu_upscale_filter: CpuScaleFilter::Lanczos3,
        ..DecodeOptions::default()
    }
    .cache_token();
    let allowed_upscaler = DecodeOptions {
        cpu_upscale_filter: CpuScaleFilter::Lanczos3,
        allow_display_upscale: true,
        ..DecodeOptions::default()
    }
    .cache_token();
    let conservative_prepare = DecodeOptions {
        fast_sampled_scaled_decode: false,
        ..DecodeOptions::default()
    }
    .cache_token();

    assert_eq!(normal, changed_upscaler);
    assert_ne!(normal, allowed_upscaler);
    assert_ne!(normal, conservative_prepare);
}

#[test]
fn prepared_page_retains_single_rgba_buffer_budget() {
    let bytes = encoded_test_image(ImageFormat::Png);
    let page = prepare_image(&bytes, 1024).unwrap();

    assert_eq!(page.image_size(), [48, 32]);
    assert_eq!(page.pixels.byte_len(), 48 * 32 * 4);
    assert_eq!(page.byte_size, page.pixels.byte_len());
    assert_eq!(page.color_image().size, [48, 32]);
}

#[test]
fn auto_strategy_uses_scaled_decode_for_large_jpegs() {
    let bytes = encoded_sized_test_image(ImageFormat::Jpeg, 2304, 1536);
    let page = prepare_image_with_strategy(&bytes, 1024, DecodeStrategy::Auto).unwrap();

    assert_eq!(page.decode_backend, DecodeBackend::JpegScaled);
    assert_eq!(page.original_width, 2304);
    assert_eq!(page.original_height, 1536);
    assert_eq!(page.display_width, 1024);
    assert_eq!(page.display_height, 683);
}

#[test]
fn image_crate_strategy_keeps_baseline_decode_for_large_jpegs() {
    let bytes = encoded_sized_test_image(ImageFormat::Jpeg, 2304, 1536);
    let page = prepare_image_with_strategy(&bytes, 1024, DecodeStrategy::ImageCrate).unwrap();

    assert_eq!(page.decode_backend, DecodeBackend::ImageCrate);
    assert_eq!(page.display_width, 1024);
    assert_eq!(page.display_height, 683);
}

#[test]
fn fast_sampled_scaled_toggle_disables_large_jpeg_scaled_decode() {
    let bytes = encoded_sized_test_image(ImageFormat::Jpeg, 2304, 1536);
    let page = prepare_image_with_options(
        &bytes,
        1024,
        DecodeOptions {
            fast_sampled_scaled_decode: false,
            ..DecodeOptions::default()
        },
    )
    .unwrap();

    assert_ne!(page.decode_backend, DecodeBackend::JpegScaled);
    assert_eq!(page.display_width, 1024);
    assert_eq!(page.display_height, 683);
}

#[test]
fn auto_strategy_default_preferences_resolve_to_benchmark_winners() {
    let jpeg = encoded_test_image(ImageFormat::Jpeg);
    let jpeg_page = prepare_image_with_options(&jpeg, 1024, DecodeOptions::default()).unwrap();
    assert_eq!(jpeg_page.decode_backend, DecodeBackend::ZuneJpeg);

    let png = encoded_test_image(ImageFormat::Png);
    let png_page = prepare_image_with_options(&png, 1024, DecodeOptions::default()).unwrap();
    assert_eq!(png_page.decode_backend, DecodeBackend::PngCrate);

    let gif = encoded_test_image(ImageFormat::Gif);
    let gif_page = prepare_image_with_options(&gif, 1024, DecodeOptions::default()).unwrap();
    assert_eq!(gif_page.decode_backend, DecodeBackend::GifCrate);

    let bmp = encoded_test_image(ImageFormat::Bmp);
    let bmp_page = prepare_image_with_options(&bmp, 1024, DecodeOptions::default()).unwrap();
    assert_eq!(bmp_page.decode_backend, DecodeBackend::BmpFastPath);
}

#[test]
fn image_crate_strategy_ignores_format_preferences() {
    let bytes = encoded_test_image(ImageFormat::Jpeg);
    let page = prepare_image_with_options(
        &bytes,
        1024,
        DecodeOptions {
            strategy: DecodeStrategy::ImageCrate,
            decoder_preferences: DecoderPreferences {
                jpeg: DecoderPreference::ZuneJpeg,
                ..DecoderPreferences::default()
            },
            ..DecodeOptions::default()
        },
    )
    .unwrap();

    assert_eq!(page.decode_backend, DecodeBackend::ImageCrate);
}

#[test]
fn unavailable_selected_backend_falls_back_with_notice() {
    let bytes = encoded_test_image(ImageFormat::Png);
    let page = prepare_unavailable_or_image_fallback(
        &bytes,
        1024,
        DecodeOptions::default(),
        DecodeBackend::LibWebp,
        "backend not enabled",
    )
    .unwrap();

    assert_eq!(page.decode_backend, DecodeBackend::ImageCrate);
    assert_eq!(
        page.notice,
        Some(super::PageNotice::DecoderFallback {
            backend: DecodeBackend::LibWebp,
            reason: "backend not enabled".to_owned(),
        })
    );
}

#[test]
fn failed_fallback_keeps_both_decoder_errors() {
    let error = prepare_unavailable_or_image_fallback(
        b"not-an-image",
        1024,
        DecodeOptions::default(),
        DecodeBackend::LibWebp,
        "backend not enabled",
    )
    .err()
    .unwrap();

    let super::PageError::FallbackFailed(failure) = &error else {
        panic!("unexpected page error: {error}");
    };
    assert_eq!(failure.backend, DecodeBackend::LibWebp);
    assert_eq!(failure.reason, "backend not enabled");
    assert!(matches!(failure.fallback, super::PageError::Detail(_)));
    // Worker events carry a page error where they used to carry a String.
    assert!(std::mem::size_of::<super::PageError>() <= std::mem::size_of::<String>());
}

#[test]
fn auto_strategy_samples_large_uncompressed_bmps() {
    let bytes = encoded_sized_test_image(ImageFormat::Bmp, 2048, 16);
    let page = prepare_image_with_strategy(&bytes, 1024, DecodeStrategy::Auto).unwrap();

    assert_eq!(page.decode_backend, DecodeBackend::BmpSampled);
    assert_eq!(page.original_width, 2048);
    assert_eq!(page.original_height, 16);
    assert_eq!(page.display_width, 1024);
    assert_eq!(page.display_height, 8);
}

#[test]
fn image_crate_strategy_keeps_baseline_decode_for_large_bmps() {
    let bytes = encoded_sized_test_image(ImageFormat::Bmp, 2048, 16);
    let page = prepare_image_with_strategy(&bytes, 1024, DecodeStrategy::ImageCrate).unwrap();

    assert_eq!(page.decode_backend, DecodeBackend::ImageCrate);
    assert_eq!(page.display_width, 1024);
    assert_eq!(page.display_height, 8);
}

#[test]
fn fast_sampled_scaled_toggle_disables_large_bmp_sampling() {
    let bytes = encoded_sized_test_image(ImageFormat::Bmp, 2048, 16);
    let page = prepare_image_with_options(
        &bytes,
        1024,
        DecodeOptions {
            fast_sampled_scaled_decode: false,
            ..DecodeOptions::default()
        },
    )
    .unwrap();

    assert_ne!(page.decode_backend, DecodeBackend::BmpSampled);
    assert_eq!(page.display_width, 1024);
    assert_eq!(page.display_height, 8);
}

#[test]
fn auto_strategy_samples_large_static_gifs() {
    let bytes = encoded_sized_test_image(ImageFormat::Gif, 2048, 16);
    let page = prepare_image_with_strategy(&bytes, 1024, DecodeStrategy::Auto).unwrap();

    assert_eq!(page.decode_backend, DecodeBackend::GifSampled);
    assert_eq!(page.original_width, 2048);
    assert_eq!(page.original_height, 16);
    assert_eq!(page.display_width, 1024);
    assert_eq!(page.display_height, 8);
}

#[test]
fn image_crate_strategy_keeps_baseline_decode_for_large_gifs() {
    let bytes = encoded_sized_test_image(ImageFormat::Gif, 2048, 16);
    let page = prepare_image_with_strategy(&bytes, 1024, DecodeStrategy::ImageCrate).unwrap();

    assert_eq!(page.decode_backend, DecodeBackend::ImageCrate);
    assert_eq!(page.display_width, 1024);
    assert_eq!(page.display_height, 8);
}

#[test]
fn fast_sampled_scaled_toggle_disables_large_gif_sampling() {
    let bytes = encoded_sized_test_image(ImageFormat::Gif, 2048, 16);
    let page = prepare_image_with_options(
        &bytes,
        1024,
        DecodeOptions {
            fast_sampled_scaled_decode: false,
            ..DecodeOptions::default()
        },
    )
    .unwrap();

    assert_ne!(page.decode_backend, DecodeBackend::GifSampled);
    assert_eq!(page.display_width, 1024);
    assert_eq!(page.display_height, 8);
}

#[test]
fn auto_strategy_samples_large_pngs() {
    let bytes = encoded_sized_test_image(ImageFormat::Png, 2048, 16);
    let page = prepare_image_with_strategy(&bytes, 1024, DecodeStrategy::Auto).unwrap();

    assert_eq!(page.decode_backend, DecodeBackend::PngSampled);
    assert_eq!(page.original_width, 2048);
    assert_eq!(page.original_height, 16);
    assert_eq!(page.display_width, 1024);
    assert_eq!(page.display_height, 8);
}

#[test]
fn image_crate_strategy_keeps_baseline_decode_for_large_pngs() {
    let bytes = encoded_sized_test_image(ImageFormat::Png, 2048, 16);
    let page = prepare_image_with_strategy(&bytes, 1024, DecodeStrategy::ImageCrate).unwrap();

    assert_eq!(page.decode_backend, DecodeBackend::ImageCrate);
    assert_eq!(page.display_width, 1024);
    assert_eq!(page.display_height, 8);
}

#[test]
fn fast_sampled_scaled_toggle_disables_large_png_sampling() {
    let bytes = encoded_sized_test_image(ImageFormat::Png, 2048, 16);
    let page = prepare_image_with_options(
        &bytes,
        1024,
        DecodeOptions {
            fast_sampled_scaled_decode: false,
            ..DecodeOptions::default()
        },
    )
    .unwrap();

    assert_ne!(page.decode_backend, DecodeBackend::PngSampled);
    assert_eq!(page.display_width, 1024);
    assert_eq!(page.display_height, 8);
}

#[test]
fn fast_prepare_overrides_disable_only_the_selected_format() {
    for (format, expected_backend, overrides, dimensions) in [
        (
            ImageFormat::Jpeg,
            DecodeBackend::JpegScaled,
            FastPrepareOverrides {
                jpeg: FastPrepareOverride::Off,
                ..Default::default()
            },
            (2304, 1536),
        ),
        (
            ImageFormat::Png,
            DecodeBackend::PngSampled,
            FastPrepareOverrides {
                png: FastPrepareOverride::Off,
                ..Default::default()
            },
            (2048, 16),
        ),
        (
            ImageFormat::Bmp,
            DecodeBackend::BmpSampled,
            FastPrepareOverrides {
                bmp: FastPrepareOverride::Off,
                ..Default::default()
            },
            (2048, 16),
        ),
        (
            ImageFormat::Gif,
            DecodeBackend::GifSampled,
            FastPrepareOverrides {
                gif: FastPrepareOverride::Off,
                ..Default::default()
            },
            (2048, 16),
        ),
        #[cfg(feature = "native-webp")]
        (
            ImageFormat::WebP,
            DecodeBackend::LibWebpScaled,
            FastPrepareOverrides {
                webp: FastPrepareOverride::Off,
                ..Default::default()
            },
            (2048, 16),
        ),
    ] {
        let bytes = encoded_sized_test_image(format, dimensions.0, dimensions.1);
        let enabled = prepare_image_with_options(&bytes, 1024, DecodeOptions::default()).unwrap();
        let disabled = prepare_image_with_options(
            &bytes,
            1024,
            DecodeOptions {
                fast_prepare_overrides: overrides,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(enabled.decode_backend, expected_backend, "{format:?}");
        assert_ne!(disabled.decode_backend, expected_backend, "{format:?}");
        assert_eq!(enabled.image_size(), disabled.image_size(), "{format:?}");
    }
    let png = encoded_sized_test_image(ImageFormat::Png, 2048, 16);
    let jpeg_only_off = prepare_image_with_options(
        &png,
        1024,
        DecodeOptions {
            fast_prepare_overrides: FastPrepareOverrides {
                jpeg: FastPrepareOverride::Off,
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(jpeg_only_off.decode_backend, DecodeBackend::PngSampled);
}

#[test]
fn fast_prepare_override_on_cannot_bypass_master_or_compatibility_mode() {
    let bytes = encoded_sized_test_image(ImageFormat::Png, 2048, 16);
    let overrides = FastPrepareOverrides {
        png: FastPrepareOverride::On,
        ..Default::default()
    };
    let master_off = prepare_image_with_options(
        &bytes,
        1024,
        DecodeOptions {
            fast_sampled_scaled_decode: false,
            fast_prepare_overrides: overrides,
            ..Default::default()
        },
    )
    .unwrap();
    assert_ne!(master_off.decode_backend, DecodeBackend::PngSampled);
    let compatibility = prepare_image_with_options(
        &bytes,
        1024,
        DecodeOptions {
            strategy: DecodeStrategy::ImageCrate,
            fast_prepare_overrides: overrides,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(compatibility.decode_backend, DecodeBackend::ImageCrate);
}

#[test]
fn fast_prepare_png_override_preserves_exact_original_pixels() {
    let bytes = encoded_sized_test_image(ImageFormat::Png, 2048, 16);
    let baseline = prepare_image_with_options(&bytes, 2048, DecodeOptions::default()).unwrap();
    for choice in FastPrepareOverride::ALL {
        let page = prepare_image_with_options(
            &bytes,
            2048,
            DecodeOptions {
                fast_prepare_overrides: FastPrepareOverrides {
                    png: choice,
                    ..Default::default()
                },
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(page.decode_backend, baseline.decode_backend);
        assert_eq!(page.image_size(), baseline.image_size());
        assert_eq!(page.color_image().pixels, baseline.color_image().pixels);
    }
}

#[test]
fn display_dimensions_preserve_ratio_and_do_not_upscale() {
    assert_eq!(display_dimensions(800, 600, 2048).unwrap(), (800, 600));
    assert_eq!(display_dimensions(8000, 4000, 2000).unwrap(), (2000, 1000));
    assert_eq!(
        display_dimensions(3000, 9000, MAX_TARGET_LONG_EDGE + 500).unwrap(),
        (1532, 4596)
    );
    assert_eq!(
        clamp_target_long_edge(MAX_ORIGINAL_TARGET_LONG_EDGE + 500),
        MAX_ORIGINAL_TARGET_LONG_EDGE
    );
}

#[test]
fn navigation_target_clamp_keeps_display_path_capped() {
    assert_eq!(
        clamp_navigation_target_long_edge(MAX_TARGET_LONG_EDGE + 500),
        MAX_TARGET_LONG_EDGE
    );
}

#[test]
fn display_dimensions_can_upscale_for_fit_modes() {
    assert_eq!(
        display_dimensions_with_upscale(640, 320, 2048, true).unwrap(),
        (2048, 1024)
    );
    assert_eq!(
        display_dimensions_with_upscale(640, 320, 2048, false).unwrap(),
        (640, 320)
    );
}

#[test]
fn worker_publishes_completed_page_before_handling_queued_command() {
    let (command_tx, command_rx) = unbounded();
    let (event_tx, event_rx) = super::delivery::event_channel();
    let shutdown_requested = Arc::new(AtomicBool::new(false));
    let worker_shutdown = shutdown_requested.clone();
    let source: SharedSource = Arc::new(CommandingSource {
        command_tx: command_tx.clone(),
        sent_command: AtomicBool::new(false),
        page_bytes: encoded_test_image(ImageFormat::Png),
        path: PathBuf::from("commanding-source"),
        command_on_page: 0,
        next_center: 1,
    });
    let handle = thread::spawn(move || {
        run_worker(
            command_rx,
            event_tx,
            egui::Context::default(),
            worker_shutdown,
        );
    });
    command_tx
        .send(WorkerCommand::LoadBook {
            source,
            center: 0,
            direction: NavigationDirection::Forward,
            target_long_edge: 2048,
            visible_pages: 1,
            options: WorkerOptions::default(),
        })
        .unwrap();
    let first_event = event_rx
        .recv_timeout(Duration::from_secs(2))
        .unwrap()
        .into_event();

    match first_event {
        WorkerEvent::PageReady { page_id, .. } => assert_eq!(page_id, PageId(0)),
        WorkerEvent::PageFailed { error, .. } => panic!("page failed: {error}"),
    }

    shutdown_requested.store(true, Ordering::Release);
    let _ = command_tx.send(WorkerCommand::Shutdown);
    handle.join().unwrap();
    #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
    assert!(suisuiview_foundation::perf_trace::flush_timeout(
        Duration::from_secs(1)
    ));
}

#[test]
fn worker_applies_new_schedule_after_reading_an_invisible_page_before_decode() {
    for next_center in [0, 2] {
        let (command_tx, command_rx) = unbounded();
        let (event_tx, event_rx) = super::delivery::event_channel();
        let shutdown = Arc::new(AtomicBool::new(false));
        let worker_shutdown = shutdown.clone();
        let source: SharedSource = Arc::new(CommandingSource {
            command_tx: command_tx.clone(),
            sent_command: AtomicBool::new(false),
            page_bytes: encoded_test_image(ImageFormat::Png),
            path: PathBuf::from("commanding-prefetch-source"),
            command_on_page: 1,
            next_center,
        });
        let handle = thread::spawn(move || {
            run_worker(
                command_rx,
                event_tx,
                egui::Context::default(),
                worker_shutdown,
            );
        });
        command_tx
            .send(WorkerCommand::LoadBook {
                source,
                center: 0,
                direction: NavigationDirection::Forward,
                target_long_edge: 2048,
                visible_pages: 1,
                options: WorkerOptions {
                    progressive_preview_enabled: false,
                    ..WorkerOptions::default()
                },
            })
            .unwrap();

        let events: Vec<_> = (0..2)
            .map(|_| {
                event_rx
                    .recv_timeout(Duration::from_secs(2))
                    .unwrap()
                    .into_event()
            })
            .collect();
        let pages: Vec<_> = events
            .into_iter()
            .map(|event| match event {
                WorkerEvent::PageReady { page_id, .. } => page_id,
                WorkerEvent::PageFailed { error, .. } => panic!("page failed: {error}"),
            })
            .collect();
        // Page 1's read enqueued a new schedule. The invisible page must not
        // spend a decode or publish an event before that schedule is applied.
        assert_eq!(pages, vec![PageId(0), PageId(next_center as u32)]);
        if next_center == 0 {
            // Opening failed or the reservation was cleared: restore prefetch on
            // the same book. Its visible page stays cached, and page 1 can run again.
            command_tx
                .send(WorkerCommand::SetPage {
                    center: 0,
                    direction: NavigationDirection::Forward,
                    target_long_edge: 2048,
                    visible_pages: 1,
                    options: WorkerOptions {
                        progressive_preview_enabled: false,
                        ..WorkerOptions::default()
                    },
                })
                .unwrap();
            let visible = event_rx
                .recv_timeout(Duration::from_secs(2))
                .unwrap()
                .into_event();
            assert!(matches!(
                visible,
                WorkerEvent::PageReady {
                    page_id: PageId(0),
                    ..
                }
            ));
            let resumed = event_rx
                .recv_timeout(Duration::from_secs(2))
                .unwrap()
                .into_event();
            assert!(matches!(
                resumed,
                WorkerEvent::PageReady {
                    page_id: PageId(1),
                    ..
                }
            ));
        }
        shutdown.store(true, Ordering::Release);
        let _ = command_tx.send(WorkerCommand::Shutdown);
        handle.join().unwrap();
    }
}

#[test]
fn cached_page_key_covers_same_page_decode_and_sufficient_size() {
    let decode = DecodeOptions::default();
    let key = CachedPageKey::new(PageId(3), 2048, decode);

    assert!(key.covers(PageId(3), 1024, decode));
    assert!(key.covers(PageId(3), 2048, decode));
    assert!(!key.covers(PageId(3), 4096, decode));
    assert!(!key.covers(PageId(4), 1024, decode));
    assert!(!key.covers(
        PageId(3),
        1024,
        DecodeOptions {
            apply_embedded_icc: true,
            ..decode
        }
    ));

    let original_key = CachedPageKey::new(PageId(3), MAX_TARGET_LONG_EDGE + 1, decode);
    assert!(original_key.covers(PageId(3), MAX_TARGET_LONG_EDGE + 1, decode));
    assert!(!original_key.covers(PageId(3), MAX_TARGET_LONG_EDGE, decode));
}

fn encoded_test_image(format: ImageFormat) -> Vec<u8> {
    encoded_sized_test_image(format, 48, 32)
}

fn encoded_sized_test_image(format: ImageFormat, width: u32, height: u32) -> Vec<u8> {
    let image = RgbImage::from_fn(width, height, |x, y| {
        Rgb([
            ((x * 3 + y) % 255) as u8,
            ((x + y * 5) % 255) as u8,
            ((x * 7 + y * 11) % 255) as u8,
        ])
    });
    let mut bytes = Vec::new();
    DynamicImage::ImageRgb8(image)
        .write_to(&mut Cursor::new(&mut bytes), format)
        .unwrap();
    bytes
}

struct CommandingSource {
    command_tx: crossbeam_channel::Sender<WorkerCommand>,
    sent_command: AtomicBool,
    page_bytes: Vec<u8>,
    path: PathBuf,
    command_on_page: usize,
    next_center: usize,
}

impl BookSource for CommandingSource {
    fn title(&self) -> &str {
        "commanding"
    }

    fn source_path(&self) -> &Path {
        &self.path
    }

    fn book_id(&self) -> &str {
        "commanding"
    }

    fn page_count(&self) -> usize {
        3
    }

    fn page_name(&self, index: usize) -> Option<&str> {
        match index {
            0 => Some("page-0000.png"),
            1 => Some("page-0001.png"),
            2 => Some("page-0002.png"),
            _ => None,
        }
    }

    fn read_page(&self, index: usize) -> Result<Vec<u8>, SourceError> {
        if index == self.command_on_page && !self.sent_command.swap(true, Ordering::AcqRel) {
            self.command_tx
                .send(WorkerCommand::SetPage {
                    center: self.next_center,
                    direction: NavigationDirection::Forward,
                    target_long_edge: 2048,
                    visible_pages: 1,
                    options: WorkerOptions {
                        prefetch_enabled: false,
                        progressive_preview_enabled: false,
                        ..WorkerOptions::default()
                    },
                })
                .unwrap();
        }
        Ok(self.page_bytes.clone())
    }

    fn supports_concurrent_page_reads(&self) -> bool {
        false
    }
}
