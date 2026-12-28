#[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
use super::perf;
use super::{KeyboardLayer, SuiSuiViewApp};
use std::time::Duration;
#[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
use std::time::Instant;

impl SuiSuiViewApp {
    pub(in crate::app) fn update_frame(&mut self, ctx: &egui::Context) {
        if self.background_refine_active() {
            super::gpu_paint::refine::note_input(ctx);
        }
        let _stall_scope =
            crate::core::stall_trace::scope(crate::core::stall_trace::Stage::UpdateFrame);
        #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
        let update_started = Instant::now();
        #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
        let mut phase_started = update_started;
        #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
        macro_rules! record_update_phase {
            ($phase:literal) => {{
                perf::record_app_update_phase(phase_started, $phase);
                phase_started = Instant::now();
            }};
        }

        self.recover_from_lost_device(ctx);
        // First, so the opens and refreshes a running delete held back can
        // follow its result in the same frame.
        self.poll_delete_job();
        self.drain_ipc_open_requests(ctx);
        #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
        record_update_phase!("drain_ipc_open_requests");
        self.drain_source_task();
        self.drain_loader_events();
        #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
        record_update_phase!("drain_loader_events");
        self.drain_refresh_outcomes();
        #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
        record_update_phase!("drain_refresh_outcomes");
        self.drain_worker_events();
        #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
        record_update_phase!("drain_worker_events");
        self.drain_strip_dim_scan_events();
        #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
        record_update_phase!("drain_strip_dim_scan_events");
        self.drain_debug_compare_events();
        #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
        record_update_phase!("drain_debug_compare_events");
        self.run_pending_adjacent_seed_prefetch();
        #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
        record_update_phase!("run_pending_adjacent_seed_prefetch");
        self.drain_adjacent_seed_events();
        #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
        record_update_phase!("drain_adjacent_seed_events");
        self.drain_pending_original_inspection_cache_cleanup(ctx);
        if let Some(thumbnails) = self.bookmark_thumbnails.as_mut() {
            thumbnails.drain(ctx);
        }
        self.drain_overview_events(ctx);
        self.poll_external_open();
        self.page_tools.refresh();
        self.collect_tool_run();
        self.poll_print_job();
        crate::core::plugin::runtime::maybe_stop_idle_hosts(Duration::from_secs(300));
        if self.loader_pending {
            ctx.request_repaint_after(Duration::from_millis(25));
        }
        #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
        record_update_phase!("background_maintenance");
        self.handle_dropped_files(ctx);
        #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
        record_update_phase!("handle_dropped_files");
        // Focused editors keep text input, while an app overlay always gets a
        // chance to block viewer shortcuts (and handle Escape) even if a search
        // field underneath still owns focus from the previous frame.
        let overlay_owns_keyboard = self.keyboard_layer() != KeyboardLayer::Viewer;
        if !overlay_owns_keyboard {
            self.return_focus_for_viewer_key(ctx);
        }
        if overlay_owns_keyboard
            || (!self.settings_is_capturing_keyboard() && !ctx.wants_keyboard_input())
        {
            self.handle_keyboard(ctx);
        }
        #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
        record_update_phase!("handle_keyboard");
        self.drive_queued_sibling_book_turn(ctx);
        self.drive_slideshow(ctx);
        self.drive_animations(ctx);
        #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
        record_update_phase!("drive_queued_sibling_book_before_viewer");
        self.maintain_native_window_state(ctx);
        #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
        record_update_phase!("maintain_native_window_state");
        self.update_window_title(ctx);
        #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
        record_update_phase!("update_window_title");
        self.flush_deferred_state_save_if_due();
        #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
        record_update_phase!("flush_deferred_state_save");
        #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
        self.drive_auto_page_turn_diagnostics(ctx);
        #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
        record_update_phase!("drive_auto_page_turn_diagnostics");

        self.show_top_bar(ctx);
        self.show_adjustment_window(ctx);
        self.show_compare_panel(ctx);
        self.show_status_surfaces(ctx);
        #[cfg(target_os = "windows")]
        self.show_default_app_hint(ctx);
        self.show_settings_window(ctx);
        self.show_plugin_window(ctx);
        self.show_about_window(ctx);
        self.show_fast_start_failure_dialog(ctx);
        #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
        record_update_phase!("status_surfaces");

        self.drain_cpu_adjustments(ctx);
        // A turn may have been waiting for a correction, or for one that was
        // just turned off.
        self.commit_pending_page_turn_if_ready();
        self.expire_sibling_book_hold_if_due();
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show(ctx, |ui| {
                // A book list or the overview replaces the viewer, which is
                // not painted while one is open.
                if self.viewer_is_replaced() {
                    // Nothing would draw it to its end, only repaint for it.
                    self.session.transition = None;
                }
                if self.catalog_open() {
                    self.show_catalog(ui, ctx);
                } else if self.session.overview.is_open() {
                    self.show_overview(ui, ctx);
                } else {
                    self.show_viewer(ui, ctx);
                }
                self.paint_refine_frame_finish(ui.painter(), ui.max_rect());
            });
        #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
        record_update_phase!("show_viewer");

        self.prune_cpu_adjustments();
        self.show_bookmark_popover(ctx);
        self.show_edge_prompt(ctx);
        self.show_delete_confirmation_dialog(ctx);
        self.block_pointer_while_deleting(ctx);
        self.drive_queued_page_turn_after_paint(ctx);
        self.drive_queued_sibling_book_turn(ctx);
        #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
        record_update_phase!("post_viewer");
        self.request_upcoming_cpu_adjustments();
        self.drive_external_tool(ctx);
        self.prewarm_neighbor_textures(ctx);
        #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
        perf::record_app_update_phase(phase_started, "prewarm_neighbor_textures");

        if self.session.transition.is_some() {
            ctx.request_repaint_after(Duration::from_millis(16));
        }
        // While a zoom gesture is in motion the cheap trilinear-mipmap downscale is
        // used; schedule a repaint for when the settle window expires so the exact
        // quality path re-renders automatically once input stops.
        if let Some(remaining) = self.zoom_settle_repaint_delay() {
            ctx.request_repaint_after(remaining);
        }
        // If a rapid sibling-book burst ended during a Bilinear fallback hold,
        // schedule one repaint when the hold expires so WGSL restores final
        // quality automatically even without further input.
        if let Some(remaining) = self.sibling_book_hold_repaint_delay() {
            ctx.request_repaint_after(remaining);
        }
        self.was_typing = ctx.wants_keyboard_input();
        self.reveal_startup_window_after_first_frame(ctx);
        #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
        perf::record_ui_update(
            update_started,
            self.session.source.is_some(),
            self.session.transition.is_some(),
        );
    }
}
