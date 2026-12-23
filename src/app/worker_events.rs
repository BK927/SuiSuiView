use super::{
    refresh, should_allow_cpu_display_upscale, PageCacheKey, PageMetrics, SuiSuiViewApp, ViewMode,
    TEXTURE_PRESENT_REPAINT_DELAY,
};
use crate::core::formats::{SystemCodec, UnsupportedContent};
use crate::core::i18n::I18n;
use crate::core::source::{BookSource, PageId};
use crate::core::state::{AppSettings, DecodeMode, DecoderPreferences, FitMode, WgpuUpscaleMethod};
use crate::core::worker::{
    page_error_megabytes, DecodeOptions, DecodeStrategy, PageError, PageNotice, WorkerEvent,
    WorkerOptions, PREVIEW_TARGET_LONG_EDGE,
};
use std::time::{Duration, Instant};

const WORKER_EVENT_DRAIN_BUDGET: Duration = Duration::from_millis(4);
const MAX_WORKER_EVENTS_RECEIVED_PER_FRAME: usize = 128;
const MAX_DEFERRED_WORKER_EVENTS_PER_FRAME: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WorkerEventRoute {
    DropStale,
    PaintCritical,
    Background,
}

pub(in crate::app) fn page_notice_text(notice: &PageNotice, i18n: I18n) -> String {
    match notice {
        PageNotice::IccProfileUnreadable { error } => i18n.with_vars(
            "status.page_notice.icc_unreadable",
            &[("error", error.clone())],
        ),
        PageNotice::IccProfileNotApplied { error } => i18n.with_vars(
            "status.page_notice.icc_not_applied",
            &[("error", error.clone())],
        ),
        PageNotice::DecoderFallback { backend, reason } => i18n.with_vars(
            "status.page_notice.decoder_fallback",
            &[
                ("backend", backend.as_str().to_owned()),
                ("reason", reason.clone()),
            ],
        ),
    }
}

/// The detail line of the "Page N failed" placeholder in the UI language.
/// Decoder and page-reader texts inside it stay as the library wrote them.
pub(in crate::app) fn page_error_text(error: &PageError, i18n: I18n) -> String {
    match error {
        PageError::DimensionsExceedLimit { width, height } => i18n.with_vars(
            "viewer.page_error.dimensions",
            &[("width", width.to_string()), ("height", height.to_string())],
        ),
        PageError::DecodedTooLarge { bytes } => i18n.with_vars(
            "viewer.page_error.decoded_too_large",
            &[("size", page_error_megabytes(*bytes))],
        ),
        PageError::PreparedTooLarge { bytes } => i18n.with_vars(
            "viewer.page_error.prepared_too_large",
            &[("size", page_error_megabytes(*bytes))],
        ),
        PageError::DecoderPanicked => i18n.text("viewer.page_error.decoder_panicked"),
        PageError::Unsupported(content) => i18n.text(match content {
            UnsupportedContent::Heif => "viewer.page_error.unsupported_heif",
            UnsupportedContent::Bpg => "viewer.page_error.unsupported_bpg",
            UnsupportedContent::PostScript => "viewer.page_error.unsupported_postscript",
        }),
        PageError::MissingSystemCodec(codec) => i18n.text(match codec {
            SystemCodec::Heif => "viewer.page_error.missing_codec_heif",
            SystemCodec::Hevc => "viewer.page_error.missing_codec_hevc",
            SystemCodec::Avif => "viewer.page_error.missing_codec_avif",
            SystemCodec::JpegXr => "viewer.page_error.missing_codec_jpeg_xr",
            SystemCodec::CameraRaw => "viewer.page_error.missing_codec_camera_raw",
        }),
        PageError::FallbackFailed(failure) => i18n.with_vars(
            "viewer.page_error.fallback_failed",
            &[
                ("backend", failure.backend.as_str().to_owned()),
                ("reason", failure.reason.clone()),
                ("error", page_error_text(&failure.fallback, i18n)),
            ],
        ),
        PageError::Detail(detail) => detail.clone(),
    }
}

pub(super) fn worker_event_receive_allowed(received: usize, elapsed: Duration) -> bool {
    received < MAX_WORKER_EVENTS_RECEIVED_PER_FRAME
        && (received == 0 || elapsed < WORKER_EVENT_DRAIN_BUDGET)
}

pub(super) fn deferred_worker_event_allowed(processed: usize, elapsed: Duration) -> bool {
    processed < MAX_DEFERRED_WORKER_EVENTS_PER_FRAME
        && (processed == 0 || elapsed < WORKER_EVENT_DRAIN_BUDGET)
}

pub(super) fn worker_event_route_for(
    source_is_current: bool,
    decode_matches: bool,
    target_is_relevant: bool,
    page_index: Option<usize>,
    paint_critical: bool,
) -> WorkerEventRoute {
    if !source_is_current || !decode_matches || !target_is_relevant || page_index.is_none() {
        WorkerEventRoute::DropStale
    } else if paint_critical {
        WorkerEventRoute::PaintCritical
    } else {
        WorkerEventRoute::Background
    }
}

pub(super) fn worker_event_page_is_paint_critical_for(
    index: usize,
    current_page: usize,
    visible_indices: &[usize],
    pending_indices: &[usize],
    transition_indices: &[usize],
) -> bool {
    index == current_page
        || visible_indices.contains(&index)
        || pending_indices.contains(&index)
        || transition_indices.contains(&index)
}

impl SuiSuiViewApp {
    pub(in crate::app) fn drain_worker_events(&mut self) {
        let started = Instant::now();
        let mut decoded_cache_changed = false;
        let mut received = 0;
        let receive_limit_hit = loop {
            if !worker_event_receive_allowed(received, started.elapsed()) {
                break true;
            }
            let Some(event) = self.worker.try_recv_pending() else {
                break false;
            };
            received += 1;
            match self.worker_event_route(event.event()) {
                WorkerEventRoute::DropStale => {}
                WorkerEventRoute::PaintCritical => {
                    decoded_cache_changed |= self.handle_worker_event(event.into_event());
                }
                WorkerEventRoute::Background => {
                    self.session.deferred_worker_events.push_back(event)
                }
            }
        };

        let mut deferred_processed = 0;
        while deferred_worker_event_allowed(deferred_processed, started.elapsed()) {
            let Some(event) = self.session.deferred_worker_events.pop_front() else {
                break;
            };
            deferred_processed += 1;
            match self.worker_event_route(event.event()) {
                WorkerEventRoute::DropStale => {}
                WorkerEventRoute::PaintCritical | WorkerEventRoute::Background => {
                    decoded_cache_changed |= self.handle_worker_event(event.into_event());
                }
            }
        }

        if receive_limit_hit || !self.session.deferred_worker_events.is_empty() {
            self.egui_ctx
                .request_repaint_after(TEXTURE_PRESENT_REPAINT_DELAY);
        }

        if decoded_cache_changed && !self.original_inspection_cache_cleanup_pending() {
            self.prune_decoded_cache();
        }
    }

    fn worker_event_route(&self, event: &WorkerEvent) -> WorkerEventRoute {
        let (book_id, source_instance_id, page_id, target_long_edge, decode) = match event {
            WorkerEvent::PageReady {
                book_id,
                source_instance_id,
                page_id,
                decode,
                page,
            } => (
                book_id,
                *source_instance_id,
                *page_id,
                page.target_long_edge,
                *decode,
            ),
            WorkerEvent::PageFailed {
                book_id,
                source_instance_id,
                page_id,
                target_long_edge,
                decode,
                ..
            } => (
                book_id,
                *source_instance_id,
                *page_id,
                *target_long_edge,
                *decode,
            ),
        };
        let source_is_current = worker_event_source_is_current(
            self.session.book_id.as_deref(),
            self.session.source.as_deref(),
            book_id,
            source_instance_id,
        );
        if !source_is_current
            || decode != self.decode_options()
            || !self.target_is_relevant(target_long_edge)
        {
            return WorkerEventRoute::DropStale;
        }
        let Some(page_index) = resolve_worker_event_index(self.session.source.as_deref(), page_id)
        else {
            return WorkerEventRoute::DropStale;
        };
        worker_event_route_for(
            true,
            true,
            true,
            Some(page_index),
            self.worker_event_page_is_paint_critical(page_index),
        )
    }

    fn worker_event_page_is_paint_critical(&self, index: usize) -> bool {
        let paged_visible;
        let visible_indices = if self.view_mode == ViewMode::VerticalStrip {
            self.session.strip_visible_indices.as_slice()
        } else {
            paged_visible = self.spread_indices();
            paged_visible.as_slice()
        };
        let pending_indices = self
            .session
            .pending_page_turn
            .map(|pending| self.spread_indices_for(pending.target))
            .unwrap_or_default();
        let transition_indices = self
            .session
            .transition
            .as_ref()
            .map(|transition| transition.from_indices.as_slice())
            .unwrap_or_default();
        worker_event_page_is_paint_critical_for(
            index,
            self.session.current_page,
            visible_indices,
            &pending_indices,
            transition_indices,
        )
    }

    fn handle_worker_event(&mut self, event: WorkerEvent) -> bool {
        let mut decoded_cache_changed = false;
        match event {
            WorkerEvent::PageReady {
                book_id,
                source_instance_id,
                page_id,
                decode,
                page,
            } if worker_event_source_is_current(
                self.session.book_id.as_deref(),
                self.session.source.as_deref(),
                &book_id,
                source_instance_id,
            ) && decode == self.decode_options()
                && self.target_is_relevant(page.target_long_edge) =>
            {
                // Drop events for pages that vanished from the current snapshot
                // mid-flight so orphaned ids never enter the cache.
                let Some(index) =
                    resolve_worker_event_index(self.session.source.as_deref(), page_id)
                else {
                    return false;
                };
                let key = PageCacheKey {
                    page_id,
                    target_long_edge: page.target_long_edge,
                    decode,
                };
                self.session.page_errors.remove(&key);
                if let Some(notice) = page.notice.as_ref() {
                    self.set_status(page_notice_text(notice, self.i18n()));
                }
                self.session
                    .page_metrics
                    .insert(page_id, PageMetrics::from_page(&page));
                self.note_strip_dims_changed();
                self.settle_turned_spread_page();
                self.insert_prepared_page(key, page.clone());
                decoded_cache_changed = true;
                if !self.debug_compare.enabled {
                    self.maybe_enqueue_upscale_probe(index, key, page);
                }
                self.commit_pending_page_turn_if_ready();
                if self.spread_indices().contains(&index) {
                    self.egui_ctx
                        .request_repaint_after(TEXTURE_PRESENT_REPAINT_DELAY);
                }
                #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
                self.record_cache_snapshot("page_ready");
            }
            WorkerEvent::PageFailed {
                book_id,
                source_instance_id,
                page_id,
                target_long_edge,
                decode,
                error,
            } if worker_event_source_is_current(
                self.session.book_id.as_deref(),
                self.session.source.as_deref(),
                &book_id,
                source_instance_id,
            ) && decode == self.decode_options()
                && self.target_is_relevant(target_long_edge) =>
            {
                let Some(index) =
                    resolve_worker_event_index(self.session.source.as_deref(), page_id)
                else {
                    return false;
                };
                self.session.page_errors.insert(
                    PageCacheKey {
                        page_id,
                        target_long_edge,
                        decode,
                    },
                    error,
                );
                // A folder page that failed because its file vanished (not a
                // corrupt decode) means the snapshot is stale; rebuild it.
                if refresh::book_tracks_folder_files(self.session.open_origin)
                    && self
                        .session
                        .source
                        .as_deref()
                        .is_some_and(|source| refresh::folder_page_file_vanished(source, index))
                {
                    self.request_folder_refresh();
                }
                self.commit_pending_page_turn_if_ready();
            }
            _ => {}
        }
        decoded_cache_changed
    }

    pub(in crate::app) fn target_is_relevant(&self, target_long_edge: u32) -> bool {
        (self.settings.progressive_preview_enabled && target_long_edge == PREVIEW_TARGET_LONG_EDGE)
            || target_long_edge == self.session.target_long_edge
            || self
                .session
                .transition
                .as_ref()
                .is_some_and(|transition| target_long_edge == transition.target_long_edge)
    }

    pub(in crate::app) fn decode_options(&self) -> DecodeOptions {
        self.decode_options_for_fit(self.fit_mode)
    }

    pub(in crate::app) fn decode_options_for_fit(&self, fit_mode: FitMode) -> DecodeOptions {
        let allow_display_upscale = should_allow_cpu_display_upscale(
            fit_mode,
            self.session.manual_zoom,
            self.configured_wgpu_upscale_method_for_fit(fit_mode) != WgpuUpscaleMethod::None,
            self.glow_upscale_kernel_for_fit(fit_mode).is_some(),
            self.settings.cpu_upscale_filter,
        );
        decode_options_from_settings(&self.settings, allow_display_upscale)
    }

    pub(in crate::app) fn worker_options(&self) -> WorkerOptions {
        WorkerOptions {
            decode: self.decode_options(),
            target_intent: self.current_prepared_target_intent(),
            prefetch_enabled: self.settings.prefetch_enabled
                && !self.loader_pending
                && !self.sibling_book_turn_reserved(),
            prefetch_forward_pages: self.prefetch_pages_worth_decoding(),
            progressive_preview_enabled: self.settings.progressive_preview_enabled,
            cache_bytes: self.worker_cache_budget_bytes(),
            app_cached_pages: self.app_cached_page_refs(),
        }
    }
}

/// Startup and live preparation must differ only in who owns display enlargement.
pub(in crate::app) fn decode_options_from_settings(
    settings: &AppSettings,
    allow_display_upscale: bool,
) -> DecodeOptions {
    DecodeOptions {
        strategy: match settings.decode_mode {
            DecodeMode::Compatibility => DecodeStrategy::ImageCrate,
            DecodeMode::AutoFast | DecodeMode::Custom => DecodeStrategy::Auto,
        },
        decoder_preferences: if settings.decode_mode == DecodeMode::Custom {
            settings.decoder_preferences
        } else {
            DecoderPreferences::default()
        },
        fast_sampled_scaled_decode: settings.fast_sampled_scaled_decode,
        fast_prepare_overrides: settings.fast_prepare_overrides,
        cpu_upscale_filter: settings.cpu_upscale_filter,
        cpu_downscale_filter: settings.expert_downscale.cpu.filter(),
        allow_display_upscale,
        apply_exif_orientation: settings.apply_exif_orientation,
        apply_embedded_icc: settings.apply_embedded_icc,
        auto_crop_margins: settings.auto_crop_margins,
    }
}

/// Current index of a worker event's page in `source`, or None when the page
/// vanished from the snapshot mid-flight (the event must then be dropped so an
/// orphaned id never enters the cache).
pub(super) fn resolve_worker_event_index(
    source: Option<&dyn BookSource>,
    page_id: PageId,
) -> Option<usize> {
    source?.page_index_for_id(page_id)
}

pub(super) fn worker_event_source_is_current(
    current_book_id: Option<&str>,
    source: Option<&dyn BookSource>,
    event_book_id: &str,
    event_source_instance_id: u64,
) -> bool {
    current_book_id == Some(event_book_id)
        && source.is_some_and(|source| source.source_instance_id() == event_source_instance_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::source::SourceError;
    use std::path::Path;

    #[test]
    fn page_errors_are_localized_and_keep_decoder_text() {
        use crate::core::i18n::ResolvedLanguage;
        use crate::core::worker::{DecodeBackend, FallbackFailure};

        let en = I18n::resolved(ResolvedLanguage::EnUs);
        let ko = I18n::resolved(ResolvedLanguage::KoKr);
        let too_wide = PageError::DimensionsExceedLimit {
            width: 30_000,
            height: 2,
        };
        let typed = [
            too_wide.clone(),
            PageError::DecodedTooLarge {
                bytes: 300 * 1024 * 1024,
            },
            PageError::PreparedTooLarge {
                bytes: 300 * 1024 * 1024,
            },
            PageError::DecoderPanicked,
            PageError::Unsupported(UnsupportedContent::Heif),
            PageError::Unsupported(UnsupportedContent::Bpg),
            PageError::Unsupported(UnsupportedContent::PostScript),
            PageError::MissingSystemCodec(SystemCodec::Heif),
            PageError::MissingSystemCodec(SystemCodec::Hevc),
            PageError::MissingSystemCodec(SystemCodec::Avif),
            PageError::MissingSystemCodec(SystemCodec::JpegXr),
            PageError::MissingSystemCodec(SystemCodec::CameraRaw),
        ];
        for error in &typed {
            // English keeps the worker's own wording; Korean is translated.
            assert_eq!(page_error_text(error, en), error.to_string());
            let korean = page_error_text(error, ko);
            assert_ne!(korean, error.to_string());
            assert!(!korean.contains('{'), "{korean}");
        }

        let nested = PageError::FallbackFailed(Box::new(FallbackFailure {
            backend: DecodeBackend::ZuneJpeg,
            reason: "unexpected marker".to_owned(),
            fallback: too_wide.clone(),
        }));
        assert_eq!(page_error_text(&nested, en), nested.to_string());
        let korean = page_error_text(&nested, ko);
        assert!(korean.contains("zune-jpeg"), "{korean}");
        assert!(korean.contains("unexpected marker"), "{korean}");
        assert!(korean.contains(&page_error_text(&too_wide, ko)), "{korean}");

        let detail = PageError::Detail("bad Huffman table".to_owned());
        assert_eq!(page_error_text(&detail, ko), "bad Huffman table");
    }

    #[test]
    fn fast_prepare_settings_are_identical_for_startup_and_live_decode() {
        let mut settings = AppSettings::default();
        settings.fast_prepare_overrides.png = crate::core::state::FastPrepareOverride::Off;
        settings.fast_prepare_overrides.webp = crate::core::state::FastPrepareOverride::On;
        settings.expert_downscale.cpu = crate::core::state::CpuDownscaleChoice::Mitchell;
        let startup = decode_options_from_settings(&settings, false);
        let live = decode_options_from_settings(&settings, true);
        assert_eq!(
            startup.fast_prepare_overrides,
            settings.fast_prepare_overrides
        );
        assert_eq!(startup.fast_prepare_overrides, live.fast_prepare_overrides);
        assert_eq!(
            startup.cpu_downscale_filter,
            crate::core::state::CpuScaleFilter::Mitchell
        );
        assert_ne!(
            startup.cache_token(),
            DecodeOptions::default().cache_token()
        );
        assert_eq!(
            DecodeOptions {
                allow_display_upscale: true,
                ..startup
            },
            live
        );
    }

    #[test]
    fn unmappable_worker_event_index_is_dropped() {
        // A source whose only page is id 0: an event for a vanished id (5)
        // resolves to None so `handle_worker_event` drops it before caching.
        struct OnePageSource;
        impl BookSource for OnePageSource {
            fn title(&self) -> &str {
                "one"
            }
            fn source_path(&self) -> &Path {
                Path::new("one")
            }
            fn book_id(&self) -> &str {
                "one"
            }
            fn page_count(&self) -> usize {
                1
            }
            fn page_name(&self, _index: usize) -> Option<&str> {
                Some("page.png")
            }
            fn read_page(&self, _index: usize) -> Result<Vec<u8>, SourceError> {
                Ok(Vec::new())
            }
        }

        let source = OnePageSource;
        assert_eq!(
            resolve_worker_event_index(Some(&source), PageId(0)),
            Some(0)
        );
        assert_eq!(resolve_worker_event_index(Some(&source), PageId(5)), None);
        assert_eq!(resolve_worker_event_index(None, PageId(0)), None);
    }

    #[test]
    fn drain_limits_allow_one_event_but_bound_later_work() {
        assert!(worker_event_receive_allowed(0, Duration::from_secs(1)));
        assert!(worker_event_receive_allowed(127, Duration::ZERO));
        assert!(!worker_event_receive_allowed(128, Duration::ZERO));
        assert!(!worker_event_receive_allowed(1, Duration::from_millis(4)));

        assert!(deferred_worker_event_allowed(0, Duration::from_secs(1)));
        assert!(deferred_worker_event_allowed(127, Duration::ZERO));
        assert!(!deferred_worker_event_allowed(128, Duration::ZERO));
        assert!(!deferred_worker_event_allowed(1, Duration::from_millis(4)));
    }

    #[test]
    fn routing_drops_stale_and_prioritizes_paint_dependencies() {
        for stale in [
            (false, true, true, Some(0)),
            (true, false, true, Some(0)),
            (true, true, false, Some(0)),
            (true, true, true, None),
        ] {
            assert_eq!(
                worker_event_route_for(stale.0, stale.1, stale.2, stale.3, true),
                WorkerEventRoute::DropStale
            );
        }
        assert_eq!(
            worker_event_route_for(true, true, true, Some(0), true),
            WorkerEventRoute::PaintCritical
        );
        assert_eq!(
            worker_event_route_for(true, true, true, Some(4), false),
            WorkerEventRoute::Background
        );

        assert!(worker_event_page_is_paint_critical_for(2, 2, &[], &[], &[]));
        assert!(worker_event_page_is_paint_critical_for(
            5,
            2,
            &[4, 5, 6],
            &[],
            &[]
        ));
        assert!(worker_event_page_is_paint_critical_for(
            8,
            2,
            &[2, 3],
            &[7, 8],
            &[]
        ));
        assert!(worker_event_page_is_paint_critical_for(
            1,
            2,
            &[2, 3],
            &[],
            &[0, 1]
        ));
        assert!(!worker_event_page_is_paint_critical_for(
            9,
            2,
            &[2, 3],
            &[7, 8],
            &[0, 1]
        ));
    }

    #[test]
    fn event_must_match_the_current_source_instance() {
        struct InstanceSource;
        impl BookSource for InstanceSource {
            fn title(&self) -> &str {
                "current"
            }
            fn source_path(&self) -> &Path {
                Path::new("current")
            }
            fn book_id(&self) -> &str {
                "colliding-book"
            }
            fn page_count(&self) -> usize {
                1
            }
            fn page_name(&self, _index: usize) -> Option<&str> {
                Some("page.png")
            }
            fn read_page(&self, _index: usize) -> Result<Vec<u8>, SourceError> {
                Ok(Vec::new())
            }
            fn source_instance_id(&self) -> u64 {
                22
            }
        }

        let source = InstanceSource;
        assert!(worker_event_source_is_current(
            Some("colliding-book"),
            Some(&source),
            "colliding-book",
            22,
        ));
        assert!(!worker_event_source_is_current(
            Some("colliding-book"),
            Some(&source),
            "colliding-book",
            21,
        ));
        assert!(!worker_event_source_is_current(
            Some("different-book"),
            Some(&source),
            "colliding-book",
            22,
        ));
    }
}
