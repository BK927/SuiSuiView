use super::catalog::search_field_id;
use super::commands::{
    collect_keyboard_actions, shortcut_from_input_event, AppCommand, KeyboardAction,
    NavigationRelease,
};
use super::{platform, SuiSuiViewApp, ViewMode};
use crate::core::formats::OPENABLE_FILE_EXTENSIONS;
use crate::core::worker::NavigationDirection;
use egui::text_selection::LabelSelectionState;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::app) enum KeyboardLayer {
    FastStartFailure,
    FileDeleteConfirmation,
    GpuConfirmation,
    BookmarkDeleteConfirmation,
    /// Adding a plugin; Escape cancels it.
    AddPlugin,
    EdgePrompt,
    BookmarkPopover,
    AuxiliaryWindow,
    /// A plugin's book list handles its own keys; Escape closes it.
    Catalog,
    /// The thumbnail overview handles its own keys; Escape closes it.
    Overview,
    Viewer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum KeyboardRoute {
    Block,
    DelegateToOverlay,
    DismissOverlay,
    PassToBookmarkPopover,
    PassToViewer,
}

impl SuiSuiViewApp {
    pub(in crate::app) fn handle_keyboard(&mut self, ctx: &egui::Context) {
        let layer = self.keyboard_layer();
        if matches!(layer, KeyboardLayer::Overview | KeyboardLayer::Catalog) {
            // Enter activates the grid's selection, so no focused button
            // (Tab moves focus into the top bar) may take it as a click too.
            let focused = ctx.memory(|memory| memory.focused());
            if let Some(focused) = focused.filter(|id| *id != search_field_id()) {
                ctx.memory_mut(|memory| memory.surrender_focus(focused));
            }
        }
        // The shortcut editor owns Escape while recording a new binding.
        if layer == KeyboardLayer::AuxiliaryWindow && self.settings_is_capturing_keyboard() {
            return;
        }
        let escape_pressed = ctx.input(|input| input.key_pressed(egui::Key::Escape));
        let menu_open = egui::Popup::is_any_open(ctx);
        if escape_pressed && escape_closes_a_widget(layer, menu_open, self.was_typing) {
            return;
        }
        let enter_pressed = ctx.input(|input| input.key_pressed(egui::Key::Enter));
        let route = keyboard_route_for(
            layer,
            escape_pressed,
            enter_pressed,
            ctx.wants_keyboard_input(),
        );
        // Under a window or popover over a list or the overview is no book that
        // could be seen, so its shortcuts, Delete among them, must not reach it.
        let route = match route {
            KeyboardRoute::PassToViewer if self.viewer_is_replaced() => {
                KeyboardRoute::PassToBookmarkPopover
            }
            route => route,
        };
        match route {
            KeyboardRoute::Block | KeyboardRoute::DelegateToOverlay => (),
            KeyboardRoute::DismissOverlay => match layer {
                KeyboardLayer::FastStartFailure => {
                    self.dismiss_fast_start_failure_notice();
                }
                KeyboardLayer::GpuConfirmation => {
                    self.pending_gpu_acceleration = None;
                }
                KeyboardLayer::BookmarkDeleteConfirmation => {
                    self.bookmark_delete_dialog = None;
                }
                KeyboardLayer::AddPlugin => {
                    self.plugin_window = None;
                }
                KeyboardLayer::EdgePrompt => {
                    self.session.edge_prompt = None;
                }
                KeyboardLayer::BookmarkPopover => {
                    self.close_bookmark_popover();
                }
                KeyboardLayer::AuxiliaryWindow => {
                    if self.about_open {
                        self.about_open = false;
                    } else {
                        self.settings_open = false;
                        self.shortcut_capture = None;
                        self.shortcut_conflict = None;
                    }
                }
                KeyboardLayer::Catalog => self.close_catalog(),
                KeyboardLayer::Overview => self.close_overview(),
                KeyboardLayer::FileDeleteConfirmation | KeyboardLayer::Viewer => unreachable!(),
            },
            KeyboardRoute::PassToBookmarkPopover | KeyboardRoute::PassToViewer => {
                let actions = ctx.input(|input| collect_keyboard_actions(input, &self.settings));
                for action in actions {
                    if route == KeyboardRoute::PassToBookmarkPopover
                        && !focused_bookmark_popover_allows_action(action)
                    {
                        continue;
                    }
                    match action {
                        KeyboardAction::Command { command, repeat } => {
                            self.apply_keyboard_command(ctx, command, repeat)
                        }
                        KeyboardAction::Release(release) => {
                            self.apply_navigation_key_release(release)
                        }
                    }
                    // A command can open or close an overlay. Once keyboard
                    // ownership changes, later events from this frame belong to
                    // the new layer rather than the old one.
                    if self.keyboard_layer() != layer {
                        break;
                    }
                }
            }
        }
    }

    /// Tab moves the focus to a toolbar button, where Space and Enter press it.
    /// Any other key is meant for the book, so the button gives the focus up;
    /// kept, it would hold back every shortcut until Escape. An open menu and a
    /// text field, the page number among them, keep their keys.
    pub(in crate::app) fn return_focus_for_viewer_key(&self, ctx: &egui::Context) {
        let Some(focused) = ctx.memory(|memory| memory.focused()) else {
            return;
        };
        if egui::Popup::is_any_open(ctx) || egui::TextEdit::load_state(ctx, focused).is_some() {
            return;
        }
        // Arrow keys move the sliders in the windows beside the page.
        let in_window = ctx
            .read_response(focused)
            .is_some_and(|response| response.layer_id.order == egui::Order::Middle);
        if in_window {
            return;
        }
        let is_shortcut = |event: &egui::Event, modifiers: egui::Modifiers| {
            shortcut_from_input_event(event, modifiers).is_some_and(|shortcut| {
                self.settings
                    .key_bindings
                    .iter()
                    .any(|binding| binding.shortcut == shortcut)
            })
        };
        let for_viewer = ctx.input(|input| {
            input.events.iter().any(|event| match event {
                egui::Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } => match key {
                    egui::Key::Space | egui::Key::Enter | egui::Key::Escape => false,
                    // Walks on through the toolbar, unless the reader gave it
                    // to a command.
                    egui::Key::Tab => is_shortcut(event, *modifiers),
                    _ => true,
                },
                // The multiply key of the number pad sends only its text.
                egui::Event::Text(_) => is_shortcut(event, input.modifiers),
                _ => false,
            })
        });
        if for_viewer {
            ctx.memory_mut(|memory| memory.surrender_focus(focused));
        }
    }

    pub(in crate::app) fn keyboard_layer(&self) -> KeyboardLayer {
        let layer = keyboard_layer_for(
            self.fast_start_failure_notice
                .as_ref()
                .is_some_and(|notice| !notice.shown),
            // A running delete holds the keys like its confirmation dialog:
            // nothing may act on the book until the result is applied.
            self.session.pending_delete_dialog.is_some() || self.delete_in_progress(),
            self.pending_gpu_acceleration.is_some(),
            self.bookmark_delete_dialog.is_some(),
            self.session.edge_prompt.is_some(),
            self.bookmark_popover_open,
        );
        let dialog = matches!(
            layer,
            KeyboardLayer::FastStartFailure | KeyboardLayer::FileDeleteConfirmation
        );
        if self.plugin_window.is_some() && !dialog {
            KeyboardLayer::AddPlugin
        } else if layer == KeyboardLayer::Viewer && (self.settings_open || self.about_open) {
            KeyboardLayer::AuxiliaryWindow
        } else if layer == KeyboardLayer::Viewer && self.catalog_open() {
            KeyboardLayer::Catalog
        } else if layer == KeyboardLayer::Viewer && self.session.overview.is_open() {
            KeyboardLayer::Overview
        } else {
            layer
        }
    }

    fn apply_navigation_key_release(&mut self, release: NavigationRelease) {
        match release {
            NavigationRelease::PageTurn => self.clear_queued_page_turns(),
            NavigationRelease::SiblingBook => self.clear_queued_sibling_book_turns(),
        }
    }

    /// Key-event dispatch: sibling-book and page turns wait in line differently
    /// for discrete taps and auto-repeat (the key release cancels only the
    /// latter), so they keep the `repeat` flag. Every other command ignores it
    /// and shares the pointer-driven `apply_command` path.
    fn apply_keyboard_command(&mut self, ctx: &egui::Context, command: AppCommand, repeat: bool) {
        match command {
            // egui copies the text selected in a window on the same key; the
            // page would be ready later and replace it.
            AppCommand::CopyPageImage if LabelSelectionState::load(ctx).has_selection() => {}
            AppCommand::NextBook if repeat => self.open_sibling_book_repeat(1),
            AppCommand::PreviousBook if repeat => self.open_sibling_book_repeat(-1),
            AppCommand::NextPage | AppCommand::PreviousPage | AppCommand::ForceMovePages(_)
                if !repeat =>
            {
                self.apply_command(ctx, command);
                if let Some(queued) = self.session.queued_page_turns.as_mut() {
                    queued.tapped = true;
                }
            }
            _ => self.apply_command(ctx, command),
        }
    }

    pub(in crate::app) fn apply_command(&mut self, ctx: &egui::Context, command: AppCommand) {
        // Strip mode reinterprets navigation/zoom commands as scrolls/jumps before
        // the paged handlers; unhandled commands fall through unchanged.
        if self.view_mode == ViewMode::VerticalStrip && self.apply_strip_keyboard_override(command)
        {
            return;
        }
        match command {
            AppCommand::OpenFile => self.open_file_dialog(),
            AppCommand::OpenFolder => self.open_folder_dialog(),
            // Nothing to close, and the empty window may be saying why the last
            // file could not be opened.
            AppCommand::CloseBook if self.session.source.is_none() && !self.loader_pending => {}
            AppCommand::CloseBook => {
                self.close_book(self.i18n().text("status.book_closed"));
            }
            AppCommand::Quit => {
                self.close_requested = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            // Esc closes the panel beside the page, then ends a running
            // slideshow, then fullscreen, before it can quit.
            AppCommand::QuitFromEsc if self.adjustments.open => self.adjustments.open = false,
            AppCommand::QuitFromEsc if self.debug_compare.enabled => {
                self.set_debug_compare_enabled(false);
            }
            AppCommand::QuitFromEsc if self.slideshow_running() => {
                self.stop_slideshow(self.i18n().text("status.slideshow.stopped"));
            }
            AppCommand::QuitFromEsc if self.fullscreen => self.toggle_fullscreen(ctx),
            AppCommand::QuitFromEsc => {
                if self.settings.esc_to_quit {
                    self.close_requested = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                } else {
                    self.notify(self.i18n().text("status.esc_disabled"));
                }
            }
            AppCommand::ToggleFullscreen => self.toggle_fullscreen(ctx),
            // Restored in fullscreen, the window would only shrink and stay
            // without its frame. Leaving fullscreen is what brings it back.
            AppCommand::ToggleMaximized if self.fullscreen => self.toggle_fullscreen(ctx),
            AppCommand::ToggleMaximized => self.toggle_maximized(ctx),
            AppCommand::Minimize => ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true)),
            AppCommand::OpenSettings => {
                self.settings_open = true;
            }
            AppCommand::OpenAbout => self.open_about_window(),
            AppCommand::ToggleAlwaysOnTop => {
                let mut settings = self.settings.clone();
                settings.always_on_top = !settings.always_on_top;
                self.apply_settings(ctx, settings);
            }
            AppCommand::NextPage => self.next_page(),
            AppCommand::PreviousPage => self.previous_page(),
            AppCommand::MovePages(delta) => self.move_pages(delta),
            AppCommand::ForceMovePages(delta) => self.force_move_pages(delta),
            AppCommand::Home => self.jump_to_page(0, NavigationDirection::Backward),
            AppCommand::End => {
                if let Some(target) = self.last_page_target() {
                    self.jump_to_page(target, NavigationDirection::Forward);
                }
            }
            AppCommand::RandomForward => self.random_page(NavigationDirection::Forward),
            AppCommand::RandomBackward => self.random_page(NavigationDirection::Backward),
            AppCommand::NextBook => self.open_sibling_book(1),
            AppCommand::PreviousBook => self.open_sibling_book(-1),
            AppCommand::ToggleSlideshow => self.toggle_slideshow(),
            AppCommand::ToggleAnimationPlayback => self.toggle_animation_playback(),
            AppCommand::ToggleAutoCrop => {
                let mut settings = self.settings.clone();
                settings.auto_crop_margins = !settings.auto_crop_margins;
                let enabled = settings.auto_crop_margins;
                self.apply_settings(ctx, settings);
                let i18n = self.i18n();
                self.notify(i18n.text(if enabled {
                    "status.auto_crop_on"
                } else {
                    "status.auto_crop_off"
                }));
            }
            AppCommand::SetFitMode(mode) => self.set_fit_mode(mode),
            AppCommand::SetDouble(direction) => self.set_double_mode(direction),
            AppCommand::ToggleDouble => self.toggle_double_mode(),
            AppCommand::ToggleVerticalStrip => {
                let mode = if self.view_mode == ViewMode::VerticalStrip {
                    ViewMode::Single
                } else {
                    ViewMode::VerticalStrip
                };
                self.set_view_mode(mode);
            }
            AppCommand::ToggleOverview => self.toggle_overview(),
            AppCommand::Zoom(factor) => self.adjust_zoom(factor),
            AppCommand::ZoomFine(delta) => self.adjust_zoom_by_delta(delta),
            AppCommand::RotateClockwise => self.update_effects(|effects| {
                effects.transform = effects.transform.rotated_cw();
            }),
            AppCommand::RotateCounterClockwise => self.update_effects(|effects| {
                effects.transform = effects.transform.rotated_ccw();
            }),
            AppCommand::SetRotation(rotation) => self.update_effects(|effects| {
                effects.transform = effects.transform.with_rotation(rotation);
            }),
            AppCommand::ToggleFlipHorizontal => self.update_effects(|effects| {
                effects.transform.flip_horizontal = !effects.transform.flip_horizontal;
            }),
            AppCommand::ToggleFlipVertical => self.update_effects(|effects| {
                effects.transform.flip_vertical = !effects.transform.flip_vertical;
            }),
            AppCommand::ToggleInvert => self.update_effects(|effects| {
                effects.invert_colors = !effects.invert_colors;
            }),
            AppCommand::SetFilter(filter) => self.update_effects(|effects| {
                effects.filter = filter;
            }),
            AppCommand::ToggleGamma => self.update_effects(|effects| {
                effects.gamma = !effects.gamma;
            }),
            AppCommand::Delete(mode) => self.delete_current_file(mode),
            AppCommand::OpenExplorer => self.open_current_in_file_manager(),
            AppCommand::OpenInExternalEditor => self.open_current_page_externally(),
            AppCommand::Print => self.print_current_view(),
            AppCommand::CopyPageImage => self.copy_current_page_image(),
            AppCommand::CopyDisplayImage => self.copy_current_spread_image(),
            AppCommand::CopyPath => self.copy_current_path(),
            AppCommand::ToggleCurrentPageBookmark => self.toggle_current_page_bookmark(),
            AppCommand::ToggleBookmarkPopover => self.toggle_bookmark_popover(ctx),
            AppCommand::OpenCatalog => self.open_catalog(ctx),
        }
    }

    pub(in crate::app) fn open_file_dialog(&mut self) {
        let i18n = self.i18n();
        let mut extensions: Vec<String> = OPENABLE_FILE_EXTENSIONS
            .iter()
            .map(|ext| (*ext).to_owned())
            .collect();
        if let Some(runtime) = crate::core::plugin::runtime::current() {
            for ext in runtime.enabled_file_extensions() {
                if !extensions.iter().any(|existing| existing.eq_ignore_ascii_case(&ext)) {
                    extensions.push(ext);
                }
            }
        }
        if let Some(path) = platform::file_dialog()
            .add_filter(i18n.text("dialog.images_and_comics"), &extensions)
            .add_filter(i18n.text("dialog.all_files"), &["*"])
            .pick_file()
        {
            self.open_path(path);
        }
    }

    pub(in crate::app) fn open_folder_dialog(&mut self) {
        if let Some(path) = platform::file_dialog().pick_folder() {
            self.open_path(path);
        }
    }
}

pub(super) fn keyboard_layer_for(
    fast_start_failure: bool,
    file_delete_confirmation: bool,
    gpu_confirmation: bool,
    bookmark_delete_confirmation: bool,
    edge_prompt: bool,
    bookmark_popover: bool,
) -> KeyboardLayer {
    if fast_start_failure {
        KeyboardLayer::FastStartFailure
    } else if file_delete_confirmation {
        KeyboardLayer::FileDeleteConfirmation
    } else if gpu_confirmation {
        KeyboardLayer::GpuConfirmation
    } else if bookmark_delete_confirmation {
        KeyboardLayer::BookmarkDeleteConfirmation
    } else if edge_prompt {
        KeyboardLayer::EdgePrompt
    } else if bookmark_popover {
        KeyboardLayer::BookmarkPopover
    } else {
        KeyboardLayer::Viewer
    }
}

/// Escape belongs to what it closes: an open menu, or the text field it takes
/// the keyboard from. egui does both itself; quitting on top of that would end
/// the app for someone who only wanted out of a menu.
fn escape_closes_a_widget(layer: KeyboardLayer, menu_open: bool, was_typing: bool) -> bool {
    match layer {
        KeyboardLayer::Viewer | KeyboardLayer::Catalog => menu_open || was_typing,
        KeyboardLayer::AuxiliaryWindow => menu_open,
        _ => false,
    }
}

pub(super) fn keyboard_route_for(
    layer: KeyboardLayer,
    escape_pressed: bool,
    enter_pressed: bool,
    wants_keyboard_input: bool,
) -> KeyboardRoute {
    match layer {
        KeyboardLayer::FastStartFailure => {
            if escape_pressed || enter_pressed {
                KeyboardRoute::DismissOverlay
            } else {
                KeyboardRoute::Block
            }
        }
        // The file-delete dialog reads the same egui frame later and owns its
        // Escape, arrows, Tab, and Enter handling. Global shortcuts stop here.
        KeyboardLayer::FileDeleteConfirmation => KeyboardRoute::DelegateToOverlay,
        // All dim the screen behind a full-area click blocker, so they own the
        // keyboard for as long as they are up.
        KeyboardLayer::GpuConfirmation
        | KeyboardLayer::BookmarkDeleteConfirmation
        | KeyboardLayer::AddPlugin => {
            if escape_pressed {
                KeyboardRoute::DismissOverlay
            } else {
                KeyboardRoute::Block
            }
        }
        // The edge prompt is a toast, not a dialog: it paints no scrim, blocks
        // no clicks, and dismisses itself after a timeout. Blocking the keyboard
        // for it stalled every page-turn and next-book key at the first and last
        // page -- and the prompt labels its own buttons with those very
        // shortcuts. Keyboard ownership follows pointer ownership, so only
        // Escape is consumed and the rest reaches the viewer, which clears the
        // prompt as it acts.
        KeyboardLayer::EdgePrompt => {
            if escape_pressed {
                KeyboardRoute::DismissOverlay
            } else {
                KeyboardRoute::PassToViewer
            }
        }
        KeyboardLayer::BookmarkPopover => {
            if escape_pressed {
                KeyboardRoute::DismissOverlay
            } else if wants_keyboard_input {
                KeyboardRoute::PassToBookmarkPopover
            } else {
                KeyboardRoute::PassToViewer
            }
        }
        KeyboardLayer::AuxiliaryWindow => {
            if escape_pressed {
                KeyboardRoute::DismissOverlay
            } else if wants_keyboard_input {
                KeyboardRoute::Block
            } else {
                KeyboardRoute::PassToViewer
            }
        }
        // Arrows, Enter and Tab move in the grid, so no viewer shortcut may
        // turn pages behind it; the overview reads its keys itself.
        KeyboardLayer::Overview | KeyboardLayer::Catalog => {
            if escape_pressed {
                KeyboardRoute::DismissOverlay
            } else {
                KeyboardRoute::DelegateToOverlay
            }
        }
        KeyboardLayer::Viewer => KeyboardRoute::PassToViewer,
    }
}

pub(super) fn focused_bookmark_popover_allows_action(action: KeyboardAction) -> bool {
    matches!(
        action,
        KeyboardAction::Command {
            command: AppCommand::ToggleBookmarkPopover,
            ..
        } | KeyboardAction::Release(NavigationRelease::PageTurn)
            | KeyboardAction::Release(NavigationRelease::SiblingBook)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auxiliary_windows_consume_escape_and_keep_text_editing_local() {
        for focused in [false, true] {
            assert_eq!(
                keyboard_route_for(KeyboardLayer::AuxiliaryWindow, true, false, focused),
                KeyboardRoute::DismissOverlay
            );
        }
        assert_eq!(
            keyboard_route_for(KeyboardLayer::AuxiliaryWindow, false, false, true),
            KeyboardRoute::Block
        );
        assert_eq!(
            keyboard_route_for(KeyboardLayer::AuxiliaryWindow, false, false, false),
            KeyboardRoute::PassToViewer
        );
        assert_eq!(
            keyboard_route_for(KeyboardLayer::Viewer, true, false, false),
            KeyboardRoute::PassToViewer
        );
    }

    #[test]
    fn overlays_preempt_viewer_shortcuts_in_modal_order() {
        assert_eq!(
            keyboard_layer_for(true, true, true, true, true, true),
            KeyboardLayer::FastStartFailure
        );
        assert_eq!(
            keyboard_layer_for(false, true, true, true, true, true),
            KeyboardLayer::FileDeleteConfirmation
        );
        assert_eq!(
            keyboard_layer_for(false, false, true, true, true, true),
            KeyboardLayer::GpuConfirmation
        );
        assert_eq!(
            keyboard_layer_for(false, false, false, true, true, true),
            KeyboardLayer::BookmarkDeleteConfirmation
        );
        assert_eq!(
            keyboard_layer_for(false, false, false, false, true, true),
            KeyboardLayer::EdgePrompt
        );
        assert_eq!(
            keyboard_layer_for(false, false, false, false, false, true),
            KeyboardLayer::BookmarkPopover
        );
        assert_eq!(
            keyboard_layer_for(false, false, false, false, false, false),
            KeyboardLayer::Viewer
        );

        assert_eq!(
            keyboard_route_for(
                KeyboardLayer::BookmarkDeleteConfirmation,
                false,
                false,
                false,
            ),
            KeyboardRoute::Block
        );
        assert_eq!(
            keyboard_route_for(
                KeyboardLayer::BookmarkDeleteConfirmation,
                true,
                false,
                false,
            ),
            KeyboardRoute::DismissOverlay
        );
        assert_eq!(
            keyboard_route_for(KeyboardLayer::GpuConfirmation, true, false, false),
            KeyboardRoute::DismissOverlay
        );
        assert_eq!(
            keyboard_route_for(KeyboardLayer::FileDeleteConfirmation, false, false, false),
            KeyboardRoute::DelegateToOverlay
        );
        assert_eq!(
            keyboard_route_for(KeyboardLayer::BookmarkPopover, true, false, true),
            KeyboardRoute::DismissOverlay
        );
        assert_eq!(
            keyboard_route_for(KeyboardLayer::BookmarkPopover, false, false, true),
            KeyboardRoute::PassToBookmarkPopover
        );
        assert_eq!(
            keyboard_route_for(KeyboardLayer::BookmarkPopover, false, false, false),
            KeyboardRoute::PassToViewer
        );
        assert_eq!(
            keyboard_route_for(KeyboardLayer::Viewer, true, false, false),
            KeyboardRoute::PassToViewer
        );
    }

    /// The edge prompt paints no scrim and blocks no clicks, so it must not
    /// block keys either. It once routed every non-Escape key to `Block`, which
    /// froze page turns and next-book shortcuts for as long as the prompt was
    /// up -- and hovering it suspends the auto-dismiss, so that was unbounded.
    #[test]
    fn edge_prompt_consumes_escape_but_never_blocks_the_viewer() {
        assert_eq!(
            keyboard_route_for(KeyboardLayer::EdgePrompt, true, false, false),
            KeyboardRoute::DismissOverlay
        );
        for wants_keyboard_input in [false, true] {
            for enter_pressed in [false, true] {
                assert_eq!(
                    keyboard_route_for(
                        KeyboardLayer::EdgePrompt,
                        false,
                        enter_pressed,
                        wants_keyboard_input,
                    ),
                    KeyboardRoute::PassToViewer,
                    "the edge prompt must not swallow viewer keys",
                );
            }
        }
    }

    #[test]
    fn scrimmed_dialogs_still_own_the_keyboard() {
        for layer in [
            KeyboardLayer::GpuConfirmation,
            KeyboardLayer::BookmarkDeleteConfirmation,
        ] {
            assert_eq!(
                keyboard_route_for(layer, false, false, false),
                KeyboardRoute::Block
            );
            assert_eq!(
                keyboard_route_for(layer, true, false, false),
                KeyboardRoute::DismissOverlay
            );
        }
        assert_eq!(
            keyboard_route_for(KeyboardLayer::FastStartFailure, false, false, false),
            KeyboardRoute::Block
        );
    }

    #[test]
    fn overview_keeps_viewer_shortcuts_away_and_closes_on_escape() {
        for focused in [false, true] {
            assert_eq!(
                keyboard_route_for(KeyboardLayer::Overview, true, false, focused),
                KeyboardRoute::DismissOverlay
            );
            for enter in [false, true] {
                assert_eq!(
                    keyboard_route_for(KeyboardLayer::Overview, false, enter, focused),
                    KeyboardRoute::DelegateToOverlay
                );
            }
        }
    }

    #[test]
    fn focused_bookmark_popover_allows_only_navigation_and_its_own_toggle() {
        assert!(focused_bookmark_popover_allows_action(
            KeyboardAction::Command {
                command: AppCommand::ToggleBookmarkPopover,
                repeat: false,
            }
        ));
        assert!(focused_bookmark_popover_allows_action(
            KeyboardAction::Release(NavigationRelease::PageTurn)
        ));
        assert!(focused_bookmark_popover_allows_action(
            KeyboardAction::Release(NavigationRelease::SiblingBook)
        ));
        assert!(!focused_bookmark_popover_allows_action(
            KeyboardAction::Command {
                command: AppCommand::ToggleCurrentPageBookmark,
                repeat: false,
            }
        ));
    }
}
