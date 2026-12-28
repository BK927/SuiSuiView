//! Slideshow: turns pages on a timer, the same way a page-turn key does.
//!
//! Each page gets the full interval from the moment it is on screen: the
//! clock waits while a turn is still decoding or animating and while a
//! dialog, popover, menu or the overview is open, and starts over when the
//! page changes for any reason. It ends at the last page, unless the book's
//! page-edge setting moves on to the next book, in which case the slideshow
//! continues there. It is app state, so it carries on into the next book.

use super::commands::AppCommand;
use super::{platform, KeyboardLayer, SuiSuiViewApp, ViewMode};
use crate::core::state::{
    CommandId, EdgePageAction, SLIDESHOW_INTERVAL_SECS_MAX, SLIDESHOW_INTERVAL_SECS_MIN,
};
use crate::core::worker::NavigationDirection;
use std::time::{Duration, Instant};

/// Turning pages does not count as use of the PC, so the screen would go dark
/// in the middle of a slideshow. The shortest time-out Windows offers is one
/// minute, and a page can stay longer than that.
const KEEP_SCREEN_ON_INTERVAL: Duration = Duration::from_secs(30);

/// What the reader is showing, as the clock sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ShownPage {
    book_id: String,
    page: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::app) struct SlideshowClock {
    interval: Duration,
    due: Instant,
    shown: Option<ShownPage>,
    was_held: bool,
    /// The next book was asked for at the end of this one.
    opening_next_book: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SlideshowTick {
    /// Turn the page now.
    Advance,
    /// Check again after this long.
    Wait(Duration),
    /// Paused; the next input or event repaints anyway.
    Hold,
}

impl SlideshowClock {
    fn new(interval: Duration, now: Instant) -> Self {
        Self {
            interval,
            due: now + interval,
            shown: None,
            was_held: false,
            opening_next_book: false,
        }
    }

    /// `held` is true while a dialog is open or a turn is still in flight:
    /// the page on screen gets a fresh full interval from the moment it
    /// becomes free again, regardless of how many frames painted while held.
    fn poll(&mut self, now: Instant, shown: Option<ShownPage>, held: bool) -> SlideshowTick {
        if held {
            self.shown = shown;
            self.was_held = true;
            return SlideshowTick::Hold;
        }
        if self.was_held || shown != self.shown {
            self.was_held = false;
            self.shown = shown;
            self.due = now + self.interval;
            return SlideshowTick::Wait(self.interval);
        }
        if now >= self.due {
            self.due = now + self.interval;
            SlideshowTick::Advance
        } else {
            SlideshowTick::Wait(self.due - now)
        }
    }
}

pub(in crate::app) fn slideshow_interval(secs: u32) -> Duration {
    Duration::from_secs(u64::from(
        secs.clamp(SLIDESHOW_INTERVAL_SECS_MIN, SLIDESHOW_INTERVAL_SECS_MAX),
    ))
}

impl SuiSuiViewApp {
    pub(in crate::app) fn toggle_slideshow(&mut self) {
        if self.slideshow.is_some() {
            self.stop_slideshow(self.i18n().text("status.slideshow.stopped"));
            return;
        }
        if self.session.source.is_none() {
            self.notify(self.i18n().text("status.no_current_book"));
            return;
        }
        let secs = self.settings.slideshow_interval_secs;
        self.slideshow = Some(SlideshowClock::new(
            slideshow_interval(secs),
            Instant::now(),
        ));
        // Every key can be changed, so name the ones bound now.
        let keys = [CommandId::ToggleSlideshow, CommandId::QuitFromEsc]
            .into_iter()
            .filter_map(|command| self.shortcut_hint_for_command(command))
            .collect::<Vec<_>>()
            .join(" / ");
        let message = if keys.is_empty() {
            "status.slideshow.started.no_key"
        } else {
            "status.slideshow.started"
        };
        let seconds = slideshow_interval(secs).as_secs().to_string();
        self.notify(
            self.i18n()
                .with_vars(message, &[("seconds", seconds), ("keys", keys)]),
        );
        self.egui_ctx.request_repaint();
    }

    pub(in crate::app) fn slideshow_running(&self) -> bool {
        self.slideshow.is_some()
    }

    pub(in crate::app) fn stop_slideshow(&mut self, status: String) {
        if self.slideshow.take().is_some() {
            self.notify(status);
        }
    }

    /// The folder has no further book. Returns whether that ended a slideshow
    /// that was going to it.
    pub(in crate::app) fn slideshow_found_no_next_book(&mut self) -> bool {
        let waiting = self
            .slideshow
            .as_ref()
            .is_some_and(|clock| clock.opening_next_book);
        if waiting {
            self.stop_slideshow(self.i18n().text("status.slideshow.finished"));
        }
        waiting
    }

    /// A dialog, popover, menu or the overview owns the screen.
    fn slideshow_paused(&self, ctx: &egui::Context) -> bool {
        self.keyboard_layer() != KeyboardLayer::Viewer
            || self.catalog_open()
            || self.print_dialog_open()
            || egui::Popup::is_any_open(ctx)
    }

    /// A turn is still being prepared or animated.
    fn slideshow_turn_in_flight(&self) -> bool {
        self.loader_pending
            || self.session.pending_page_turn.is_some()
            || self.session.queued_page_turns.is_some()
            || self.session.page_turn_paint_hold
            || self.session.transition.is_some()
            || self.session.strip_scroll_pending_px != 0.0
            || self.sibling_book_turn_reserved()
            || self.sibling_book_visual_pending
    }

    pub(in crate::app) fn drive_slideshow(&mut self, ctx: &egui::Context) {
        if self.slideshow.is_none() {
            return;
        }
        let Some(book_id) = self.session.book_id.clone() else {
            // Whatever closed the book has said so; there is room for one notice.
            if !self.loader_pending {
                self.slideshow = None;
            }
            return;
        };
        let shown = ShownPage {
            book_id,
            page: self.session.current_page,
        };
        let held = self.slideshow_paused(ctx) || self.slideshow_turn_in_flight();
        let interval = slideshow_interval(self.settings.slideshow_interval_secs);
        let Some(clock) = self.slideshow.as_mut() else {
            return;
        };
        if clock.interval != interval {
            *clock = SlideshowClock::new(interval, Instant::now());
        }
        match clock.poll(Instant::now(), Some(shown), held) {
            SlideshowTick::Advance => {
                platform::restart_idle_timers();
                self.advance_slideshow(ctx);
            }
            SlideshowTick::Wait(wait) => {
                platform::restart_idle_timers();
                ctx.request_repaint_after(wait.min(KEEP_SCREEN_ON_INTERVAL));
            }
            SlideshowTick::Hold => {}
        }
    }

    pub(in crate::app) fn advance_slideshow(&mut self, ctx: &egui::Context) {
        if self.session.source.is_none() {
            return;
        }
        let more = if self.view_mode == ViewMode::VerticalStrip {
            // The next-page key scrolls the strip by a screen or a panel, so a
            // page taller than the window is shown in full.
            !self.strip_at_book_end()
        } else {
            self.page_turn_target_from(self.session.current_page, NavigationDirection::Forward)
                .is_some()
        };
        if let Some(clock) = self.slideshow.as_mut() {
            clock.opening_next_book = !more;
        }
        if more {
            self.apply_command(ctx, AppCommand::NextPage);
            return;
        }
        // "Wrap" is for paging by hand; a slideshow ends with the book.
        match self.edge_page_action_for_current_book() {
            EdgePageAction::NextBook => self.open_sibling_book(1),
            EdgePageAction::Stop | EdgePageAction::Ask | EdgePageAction::Wrap => {
                self.stop_slideshow(self.i18n().text("status.slideshow.finished"));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{slideshow_interval, ShownPage, SlideshowClock, SlideshowTick};
    use crate::app::test_app::{strip_test_app, temp_test_dir};
    use crate::app::PageMetrics;
    use crate::core::source::PageId;
    use crate::core::state::{KeyCode, KeyShortcut};
    use std::fs;
    use std::time::{Duration, Instant};

    fn page(page: usize) -> Option<ShownPage> {
        Some(ShownPage {
            book_id: "book".to_owned(),
            page,
        })
    }

    #[test]
    fn a_page_advances_after_one_full_interval_on_screen() {
        let start = Instant::now();
        let second = Duration::from_secs(1);
        let mut clock = SlideshowClock::new(5 * second, start);
        // The first poll sees the page and starts its interval.
        assert_eq!(
            clock.poll(start, page(0), false),
            SlideshowTick::Wait(5 * second)
        );
        assert_eq!(
            clock.poll(start + 2 * second, page(0), false),
            SlideshowTick::Wait(3 * second)
        );
        assert_eq!(
            clock.poll(start + 5 * second, page(0), false),
            SlideshowTick::Advance
        );
    }

    #[test]
    fn a_turn_in_flight_or_a_dialog_restarts_the_interval() {
        let start = Instant::now();
        let second = Duration::from_secs(1);
        let mut clock = SlideshowClock::new(5 * second, start);
        clock.poll(start, page(0), false);
        assert_eq!(
            clock.poll(start + 4 * second, page(0), true),
            SlideshowTick::Hold
        );
        assert_eq!(
            clock.poll(start + 20 * second, page(0), true),
            SlideshowTick::Hold
        );
        // Free again at 21 s: the page gets a full five seconds from the resume instant.
        assert_eq!(
            clock.poll(start + 21 * second, page(0), false),
            SlideshowTick::Wait(5 * second)
        );
        assert_eq!(
            clock.poll(start + 26 * second, page(0), false),
            SlideshowTick::Advance
        );
    }

    #[test]
    fn resuming_after_an_idle_pause_without_repaints_gives_a_full_interval() {
        let start = Instant::now();
        let second = Duration::from_secs(1);
        let interval = 5 * second;
        let mut clock = SlideshowClock::new(interval, start);
        assert_eq!(clock.poll(start, page(0), false), SlideshowTick::Wait(interval));
        // Dialog opens at 3 s; app sleeps idle until dialog closes at 30 s.
        assert_eq!(
            clock.poll(start + 3 * second, page(0), true),
            SlideshowTick::Hold
        );
        assert_eq!(
            clock.poll(start + 30 * second, page(0), false),
            SlideshowTick::Wait(interval)
        );
        assert_eq!(
            clock.poll(start + 34 * second, page(0), false),
            SlideshowTick::Wait(second)
        );
        assert_eq!(
            clock.poll(start + 35 * second, page(0), false),
            SlideshowTick::Advance
        );
    }

    #[test]
    fn a_page_change_from_anywhere_starts_a_new_interval() {
        let start = Instant::now();
        let second = Duration::from_secs(1);
        let mut clock = SlideshowClock::new(5 * second, start);
        clock.poll(start, page(0), false);
        // The reader turned a page by hand at 4 s.
        assert_eq!(
            clock.poll(start + 4 * second, page(1), false),
            SlideshowTick::Wait(5 * second)
        );
        assert_eq!(
            clock.poll(start + 8 * second, page(1), false),
            SlideshowTick::Wait(second)
        );
        let other_book = Some(ShownPage {
            book_id: "next".to_owned(),
            page: 1,
        });
        assert_eq!(
            clock.poll(start + 9 * second, other_book, false),
            SlideshowTick::Wait(5 * second)
        );
    }

    #[test]
    fn a_slideshow_ends_after_the_last_book_of_the_folder() {
        use crate::app::runtime::{AppRuntime, StartupReveal};
        use crate::core::state::StateStore;
        let profile = std::env::temp_dir().join(format!(
            "suisuiview-slideshow-end-{}",
            std::process::id()
        ));
        let mut app = crate::app::SuiSuiViewApp::new(
            AppRuntime::new(egui::Context::default(), StartupReveal::HostManaged),
            StateStore::open_in(&profile),
            None,
            None,
            None,
        );
        app.slideshow = Some(SlideshowClock::new(Duration::from_secs(5), Instant::now()));
        // The reader looked for a book by hand: the slideshow goes on.
        assert!(!app.slideshow_found_no_next_book());
        assert!(app.slideshow_running());
        app.slideshow.as_mut().unwrap().opening_next_book = true;
        assert!(app.slideshow_found_no_next_book());
        assert!(!app.slideshow_running());
        drop(app);
        let _ = std::fs::remove_dir_all(&profile);
    }

    #[test]
    fn a_strip_slideshow_shows_all_of_a_tall_page() {
        let dir = temp_test_dir("strip-slideshow");
        let (mut app, ctx, _) = strip_test_app(&dir, "strip-show", 2, false);
        app.settings.strip_panel_snap = false;
        for page in 0..2 {
            app.session.page_metrics.insert(
                PageId(page),
                PageMetrics {
                    width: 1000.0,
                    height: 4000.0,
                },
            );
        }
        app.strip_jump_to_page(0);
        assert!(!app.strip_at_book_end());
        app.toggle_slideshow();
        let mut steps = 0;
        while !app.strip_at_book_end() {
            app.advance_slideshow(&ctx);
            let step = app.session.strip_scroll_pending_px;
            assert!(step > 0.0 && step <= 800.0, "{step}");
            app.session.strip_scroll_pending_px = 0.0;
            app.strip_scroll_by(step);
            steps += 1;
            assert!(steps < 50);
        }
        // Two pages of five screens each, with a little overlap.
        assert!(steps >= 10, "{steps}");
        assert!(app.slideshow_running());
        app.settings.archive_edge_page_action = crate::core::state::EdgePageAction::Wrap;
        app.advance_slideshow(&ctx);
        assert!(!app.slideshow_running());
        drop(app);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_slideshow_message_names_the_keys_bound_now() {
        use crate::core::state::{CommandId, Language};

        let dir = temp_test_dir("slideshow-keys");
        let (mut app, _ctx, _) = strip_test_app(&dir, "slideshow-keys", 2, false);
        app.settings.language = Language::EnUs;
        for binding in &mut app.settings.key_bindings {
            if binding.command == CommandId::ToggleSlideshow {
                binding.shortcut = KeyShortcut::new(KeyCode::F3);
            }
        }
        app.toggle_slideshow();
        assert!(app.toast.ends_with("To stop: F3 / Esc"), "{}", app.toast);

        app.toggle_slideshow();
        app.settings.key_bindings.clear();
        app.toggle_slideshow();
        assert!(!app.toast.contains("To stop"), "{}", app.toast);
        drop(app);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_interval_setting_is_clamped() {
        assert_eq!(slideshow_interval(0), Duration::from_secs(1));
        assert_eq!(slideshow_interval(7), Duration::from_secs(7));
        assert_eq!(slideshow_interval(100_000), Duration::from_secs(600));
    }
}
