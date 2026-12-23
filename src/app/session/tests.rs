use super::{OpenedBook, ReaderSession};
use crate::app::{
    EdgePrompt, OpenOrigin, PageCacheKey, PageMetrics, PageTurnKind, PendingPageTurn,
    QueuedPageTurns, RefreshTicket, StripAnchor,
};
use crate::core::effects::ViewTransform;
use crate::core::source::{BookSource, PageId, SharedSource, SourceError};
use crate::core::state::{AppSettings, FitMode, WgpuUpscaleMethod};
use crate::core::worker::{
    DecodeBackend, DecodeOptions, NavigationDirection, PageError, PagePixels, PreparedPage,
    DEFAULT_TARGET_LONG_EDGE,
};
use egui::Vec2;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

struct TestBook {
    id: &'static str,
    path: PathBuf,
    pages: usize,
}

impl BookSource for TestBook {
    fn title(&self) -> &str {
        self.id
    }

    fn source_path(&self) -> &Path {
        &self.path
    }

    fn book_id(&self) -> &str {
        self.id
    }

    fn page_count(&self) -> usize {
        self.pages
    }

    fn page_name(&self, _index: usize) -> Option<&str> {
        None
    }

    fn read_page(&self, _index: usize) -> Result<Vec<u8>, SourceError> {
        Ok(Vec::new())
    }
}

fn book(id: &'static str, pages: usize) -> SharedSource {
    Arc::new(TestBook {
        id,
        path: PathBuf::from(format!("{id}.zip")),
        pages,
    })
}

fn opened(source: SharedSource, current_page: usize) -> OpenedBook {
    OpenedBook {
        opened_path: source.source_path().to_path_buf(),
        source,
        origin: OpenOrigin::ZipCbz,
        current_page,
        manual_zoom: 1.5,
        smart_spread_phase: 1,
        last_nav_direction: NavigationDirection::Backward,
        target_long_edge: 2048,
        strip_anchor: None,
        position_unknown: false,
    }
}

fn prepared(target_long_edge: u32) -> Arc<PreparedPage> {
    Arc::new(PreparedPage {
        pixels: PagePixels::Rgba(Arc::new(vec![255, 255, 255, 255])),
        original_width: 1,
        original_height: 1,
        display_width: 1,
        display_height: 1,
        byte_size: 4,
        target_long_edge,
        decode_backend: DecodeBackend::ImageCrate,
        notice: None,
        is_animated: false,
    })
}

/// Give every per-book field a value, as reading a book for a while would.
fn read_for_a_while(session: &mut ReaderSession) {
    let key = PageCacheKey {
        page_id: PageId(2),
        target_long_edge: 2048,
        decode: DecodeOptions::default(),
    };
    session.current_page = 2;
    session.manual_zoom = 2.0;
    session.smart_spread_phase = 1;
    session.effects.transform.rotation_quadrants = 1;
    session.pan = Vec2::new(30.0, -12.0);
    session.target_long_edge = 3072;
    session.decoded_pages.put(key, prepared(2048));
    session.decoded_bytes = 4;
    session.page_metrics.insert(
        PageId(2),
        PageMetrics {
            width: 900.0,
            height: 1400.0,
        },
    );
    session.strip_dims_revision = 7;
    session.strip_median_cache.set(Some((7, Some([900, 1400]))));
    session
        .strip_aspect_ratio_cache
        .set(Some((7, Some(1400.0 / 900.0))));
    session.page_errors.insert(key, PageError::DecoderPanicked);
    session.debug_compare_inflight.insert(key);
    session.strip_dim_hints.insert(PageId(3), [900, 1400]);
    session.strip_anchor = Some(StripAnchor {
        page_id: PageId(2),
        offset_frac: 0.25,
    });
    session.strip_visible_indices = vec![1, 2, 3];
    session.strip_edge_overscroll_px = 40.0;
    session.strip_edge_overscroll_at = Some(Instant::now());
    session.strip_scroll_pending_px = 120.0;
    session.strip_flick_pending_px = 30.0;
    session.paged_fit_mode_before_strip = Some(FitMode::FitPage);
    session
        .strip_panel_gutters
        .insert(PageId(2), Arc::from(vec![(0.1, 0.2)]));
    session.probed_page_ids.insert(PageId(2));
    session.upscale_probe_in_flight = 2;
    session.upscale_probe_failures = 1;
    session.book_upscale_decision = Some(WgpuUpscaleMethod::WgslFsr1EasuRcas);
    session.pending_page_turn = Some(PendingPageTurn {
        target: 3,
        direction: NavigationDirection::Forward,
        kind: PageTurnKind::Relative,
    });
    session.smart_page_reached_by = PageTurnKind::Relative;
    session.position_unknown = true;
    session.queued_page_turns = Some(QueuedPageTurns {
        direction: NavigationDirection::Forward,
        remaining: 2,
    });
    session.page_turn_paint_hold = true;
    session.edge_prompt = Some(EdgePrompt::new(NavigationDirection::Forward, 0));
    session.refresh_inflight = Some(RefreshTicket {
        book_id: "a".to_owned(),
        opened_path: PathBuf::from("a.zip"),
        source_instance_id: 1,
    });
}

/// Nothing a book leaves behind while it is read survives into `session`.
fn assert_fresh(session: &ReaderSession) {
    assert_eq!(session.pan, Vec2::ZERO);
    assert_eq!(session.effects.transform, ViewTransform::default());
    assert!(session.current_view_state.is_none());
    assert!(session.decoded_pages.is_empty());
    assert_eq!(session.decoded_bytes, 0);
    assert!(session.page_metrics.is_empty());
    assert_eq!(session.strip_dims_revision, 0);
    assert!(session.strip_median_cache.get().is_none());
    assert!(session.strip_aspect_ratio_cache.get().is_none());
    assert!(session.page_errors.is_empty());
    assert!(session.textures.is_empty());
    assert!(session.deferred_worker_events.is_empty());
    assert!(session.debug_compare_inflight.is_empty());
    assert!(session.strip_dim_hints.is_empty());
    assert_eq!(session.strip_edge_overscroll_px, 0.0);
    assert!(session.strip_edge_overscroll_at.is_none());
    assert_eq!(session.strip_scroll_pending_px, 0.0);
    assert_eq!(session.strip_flick_pending_px, 0.0);
    assert!(session.paged_fit_mode_before_strip.is_none());
    assert!(session.strip_panel_gutters.is_empty());
    assert!(session.probe_page_results.is_empty());
    assert!(session.probed_page_ids.is_empty());
    assert_eq!(session.upscale_probe_in_flight, 0);
    assert_eq!(session.smart_page_reached_by, PageTurnKind::Jump);
    assert!(!session.position_unknown);
    assert_eq!(session.upscale_probe_failures, 0);
    assert!(session.book_upscale_decision.is_none());
    assert!(session.transition.is_none());
    assert!(session.pending_page_turn.is_none());
    assert!(session.queued_page_turns.is_none());
    assert!(!session.page_turn_paint_hold);
    assert!(session.edge_prompt.is_none());
    assert!(session.pending_delete_dialog.is_none());
    assert!(session.refresh_inflight.is_none());
}

#[test]
fn installing_a_book_starts_a_fresh_session() {
    let settings = AppSettings::default();
    let mut first = ReaderSession::closed(&settings, DEFAULT_TARGET_LONG_EDGE)
        .successor(&settings, Some(opened(book("a", 6), 0)));
    read_for_a_while(&mut first);

    let mut anchored = opened(book("b", 8), 4);
    anchored.strip_anchor = Some(StripAnchor {
        page_id: PageId(4),
        offset_frac: 0.5,
    });
    let second = first.successor(&settings, Some(anchored));

    assert_eq!(second.book_id.as_deref(), Some("b"));
    assert_eq!(
        second.source.as_ref().map(|source| source.page_count()),
        Some(8)
    );
    assert_eq!(second.open_origin, Some(OpenOrigin::ZipCbz));
    assert_eq!(second.opened_path.as_deref(), Some(Path::new("b.zip")));
    assert_eq!(second.current_page, 4);
    assert_eq!(second.manual_zoom, 1.5);
    assert_eq!(second.smart_spread_phase, 1);
    assert_eq!(second.last_nav_direction, NavigationDirection::Backward);
    // The new book's seed target, not the outgoing book's display target.
    assert_eq!(second.target_long_edge, 2048);
    assert_eq!(
        second.strip_anchor,
        Some(StripAnchor {
            page_id: PageId(4),
            offset_frac: 0.5,
        })
    );
    assert_fresh(&second);
}

#[test]
fn installing_a_book_hands_over_the_strip_window_hint() {
    let settings = AppSettings::default();
    let mut first = ReaderSession::closed(&settings, DEFAULT_TARGET_LONG_EDGE)
        .successor(&settings, Some(opened(book("a", 6), 0)));
    read_for_a_while(&mut first);

    let second = first.successor(&settings, Some(opened(book("b", 8), 0)));

    assert_eq!(second.strip_visible_indices, vec![1, 2, 3]);
    assert!(first.strip_visible_indices.is_empty());
}

#[test]
fn closing_a_book_keeps_only_the_display_target() {
    let settings = AppSettings::default();
    let mut open = ReaderSession::closed(&settings, DEFAULT_TARGET_LONG_EDGE)
        .successor(&settings, Some(opened(book("a", 6), 0)));
    read_for_a_while(&mut open);

    let closed = open.successor(&settings, None);

    assert!(closed.source.is_none());
    assert!(closed.book_id.is_none());
    assert!(closed.open_origin.is_none());
    assert!(closed.opened_path.is_none());
    assert_eq!(closed.current_page, 0);
    assert_eq!(closed.manual_zoom, 1.0);
    assert_eq!(closed.smart_spread_phase, 0);
    assert_eq!(closed.last_nav_direction, NavigationDirection::Forward);
    assert!(closed.strip_anchor.is_none());
    assert!(closed.strip_visible_indices.is_empty());
    assert_eq!(closed.target_long_edge, 3072);
    assert_fresh(&closed);
}

#[test]
fn a_new_session_keeps_global_adjustments_but_not_the_books_orientation() {
    let mut settings = AppSettings::default();
    let mut adjusted = settings.view_adjustments.effects(ViewTransform::default());
    adjusted.gamma = true;
    adjusted.invert_colors = true;
    settings.view_adjustments = adjusted.saved();
    let mut first = ReaderSession::closed(&settings, DEFAULT_TARGET_LONG_EDGE)
        .successor(&settings, Some(opened(book("a", 6), 0)));
    read_for_a_while(&mut first);

    let second = first.successor(&settings, Some(opened(book("b", 8), 0)));

    assert!(second.effects.gamma);
    assert!(second.effects.invert_colors);
    assert_eq!(second.effects.transform, ViewTransform::default());
}
