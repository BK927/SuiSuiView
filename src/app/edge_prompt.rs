use super::{ui, SuiSuiViewApp};
use crate::core::state::CommandId;
use crate::core::worker::NavigationDirection;
use egui::{self, Color32, Pos2, RichText, Stroke, Vec2};
use std::time::{Duration, Instant};

/// Long enough to read it and reach a button.
const EDGE_PROMPT_AUTO_DISMISS: Duration = Duration::from_secs(4);
/// A turn sooner than this still belongs to the run of turns that ended here.
const EDGE_PROMPT_SETTLE: Duration = Duration::from_millis(400);

/// What a page turn came from. Only the end-of-book prompt tells them apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(in crate::app) enum TurnInput {
    /// A key press, a click or a command.
    #[default]
    Press,
    /// A held key, or a turn it had queued.
    KeyRepeat,
    /// The wheel or strip scrolling, which arrive as a stream.
    Wheel,
}

#[derive(Debug, Clone, Copy)]
pub(in crate::app) struct EdgePrompt {
    pub(in crate::app) direction: NavigationDirection,
    opened_at: Instant,
    /// When a turn last ran into this end.
    asked_at: Instant,
    /// The egui pass of the turn that last asked for this prompt. When that
    /// was a click (a page arrow, a toolbar button), the same click is still
    /// in this pass's input and must not count as a click beside the prompt.
    pub(in crate::app) requested_pass: u64,
}

impl EdgePrompt {
    pub(in crate::app) fn new(direction: NavigationDirection, requested_pass: u64) -> Self {
        let now = Instant::now();
        Self {
            direction,
            opened_at: now,
            asked_at: now,
            requested_pass,
        }
    }

    /// Another turn against the same end. `true` when the reader means to go
    /// on to the next file: a new press after the prompt could be seen, not the
    /// rest of a held key or a wheel flick. Any turn keeps the prompt open.
    pub(in crate::app) fn turn_again(&mut self, input: TurnInput, now: Instant, pass: u64) -> bool {
        let since_open = now.saturating_duration_since(self.opened_at);
        let since_last = now.saturating_duration_since(self.asked_at);
        self.asked_at = now;
        self.requested_pass = pass;
        match input {
            TurnInput::Press => since_open >= EDGE_PROMPT_SETTLE,
            TurnInput::Wheel => since_last >= EDGE_PROMPT_SETTLE,
            TurnInput::KeyRepeat => false,
        }
    }
}

impl SuiSuiViewApp {
    pub(in crate::app) fn show_edge_prompt(&mut self, ctx: &egui::Context) {
        let Some(prompt) = self.session.edge_prompt else {
            return;
        };
        if self.session.source.is_none() {
            self.session.edge_prompt = None;
            return;
        }
        if self.settings_open || self.about_open || self.bookmark_popover_open {
            self.session.edge_prompt = None;
            return;
        }

        let screen = ctx.screen_rect();
        let available_width = (screen.width() - 32.0).max(280.0);
        let width = available_width.min(560.0).max(available_width.min(360.0));
        let pos = Pos2::new(
            screen.center().x - width * 0.5,
            (screen.bottom() - 190.0).max(screen.top() + 80.0),
        );
        let response = egui::Area::new("edge_page_prompt".into())
            .order(egui::Order::Foreground)
            .fixed_pos(pos)
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(Color32::from_rgb(8, 9, 11))
                    .stroke(Stroke::new(1.2_f32, ui::theme::SUBTLE_STROKE))
                    .corner_radius(egui::CornerRadius::same(14))
                    .shadow(egui::epaint::Shadow {
                        offset: [0, 10],
                        blur: 22,
                        spread: 0,
                        color: Color32::from_black_alpha(150),
                    })
                    .inner_margin(egui::Margin::symmetric(22, 20))
                    .show(ui, |ui| {
                        ui.set_width(width - 44.0);
                        ui.vertical_centered(|ui| {
                            let i18n = self.i18n();
                            let title = match prompt.direction {
                                NavigationDirection::Forward => i18n.text("navigation.edge.last"),
                                NavigationDirection::Backward => i18n.text("navigation.edge.first"),
                            };
                            ui.label(
                                RichText::new(title)
                                    .size(24.0)
                                    .color(ui::theme::TEXT_PRIMARY)
                                    .strong(),
                            );
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new(i18n.text(match prompt.direction {
                                    NavigationDirection::Forward => "navigation.edge.again_next",
                                    NavigationDirection::Backward => {
                                        "navigation.edge.again_previous"
                                    }
                                }))
                                .color(ui::theme::TEXT_MUTED),
                            );
                            ui.add_space(14.0);
                            ui.columns(2, |columns| {
                                let previous_file = i18n.text("navigation.edge.previous_file");
                                let previous_label = self.edge_action_button_text(
                                    &previous_file,
                                    CommandId::PreviousBook,
                                );
                                if edge_prompt_button(&mut columns[0], &previous_label).clicked() {
                                    self.session.edge_prompt = None;
                                    self.open_sibling_book(-1);
                                }

                                let next_file = i18n.text("navigation.edge.next_file");
                                let next_label =
                                    self.edge_action_button_text(&next_file, CommandId::NextBook);
                                if edge_prompt_button(&mut columns[1], &next_label).clicked() {
                                    self.session.edge_prompt = None;
                                    self.open_sibling_book(1);
                                }
                            });
                        });
                    });
            });

        let prompt_rect = response.response.rect;
        let (clicked_outside, hovered) = ctx.input(|input| {
            let clicked_outside = input.pointer.any_click()
                && input
                    .pointer
                    .interact_pos()
                    .is_some_and(|pos| !prompt_rect.contains(pos));
            let hovered = input
                .pointer
                .hover_pos()
                .is_some_and(|pos| prompt_rect.contains(pos));
            (clicked_outside, hovered)
        });
        if clicked_outside && prompt.requested_pass != ctx.cumulative_pass_nr() {
            self.session.edge_prompt = None;
            return;
        }

        if edge_prompt_should_auto_dismiss(prompt, hovered, Instant::now()) {
            self.session.edge_prompt = None;
        } else {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }

    fn edge_action_button_text(&self, label: &str, command: CommandId) -> String {
        self.shortcut_hint_for_command(command).map_or_else(
            || label.to_owned(),
            |shortcut| format!("{label} ({shortcut})"),
        )
    }

    pub(in crate::app) fn shortcut_hint_for_command(&self, command: CommandId) -> Option<String> {
        self.settings
            .key_bindings
            .iter()
            .find(|binding| binding.command == command)
            .map(|binding| binding.shortcut.label())
    }
}

fn edge_prompt_should_auto_dismiss(prompt: EdgePrompt, hovered: bool, now: Instant) -> bool {
    !hovered && now.saturating_duration_since(prompt.asked_at) >= EDGE_PROMPT_AUTO_DISMISS
}

fn edge_prompt_button(ui: &mut egui::Ui, label: &str) -> egui::Response {
    let size = Vec2::new(ui.available_width(), 34.0);
    // `add_sized` centres the label; a column would push it to the left.
    ui.add_sized(
        size,
        egui::Button::new(
            RichText::new(label)
                .size(16.0)
                .color(ui::theme::TEXT_PRIMARY)
                .strong(),
        )
        .fill(Color32::from_rgb(5, 6, 8))
        .stroke(Stroke::new(1.0_f32, Color32::from_rgb(52, 55, 60))),
    )
}

#[cfg(test)]
mod tests {
    use super::{
        edge_prompt_should_auto_dismiss, EdgePrompt, TurnInput, EDGE_PROMPT_AUTO_DISMISS,
        EDGE_PROMPT_SETTLE,
    };
    use crate::core::worker::NavigationDirection;

    #[test]
    fn edge_prompt_auto_dismisses_after_timeout() {
        let prompt = EdgePrompt::new(NavigationDirection::Forward, 0);
        let opened_at = prompt.opened_at;

        assert!(!edge_prompt_should_auto_dismiss(
            prompt,
            false,
            opened_at + EDGE_PROMPT_AUTO_DISMISS / 2
        ));
        assert!(edge_prompt_should_auto_dismiss(
            prompt,
            false,
            opened_at + EDGE_PROMPT_AUTO_DISMISS
        ));
    }

    #[test]
    fn edge_prompt_stays_visible_while_hovered() {
        let prompt = EdgePrompt::new(NavigationDirection::Forward, 0);
        let opened_at = prompt.opened_at;

        assert!(!edge_prompt_should_auto_dismiss(
            prompt,
            true,
            opened_at + EDGE_PROMPT_AUTO_DISMISS
        ));
    }

    #[test]
    fn only_a_fresh_turn_goes_on_to_the_next_file() {
        let settle = EDGE_PROMPT_SETTLE;
        let new = || EdgePrompt::new(NavigationDirection::Forward, 0);
        // The tap that follows at once was meant for a page.
        let mut prompt = new();
        let start = prompt.opened_at;
        assert!(!prompt.turn_again(TurnInput::Press, start + settle / 2, 1));
        assert!(prompt.turn_again(TurnInput::Press, start + settle, 2));

        // However long a key is held, or a wheel keeps turning.
        let mut held = new();
        let mut wheel = new();
        for step in 1..200u32 {
            let now = start + settle / 4 * step;
            assert!(!held.turn_again(TurnInput::KeyRepeat, now, 1));
            assert!(!wheel.turn_again(TurnInput::Wheel, now, 1));
        }
        // Letting go and turning once more does.
        let later = start + settle * 60;
        assert!(held.turn_again(TurnInput::Press, later, 1));
        assert!(wheel.turn_again(TurnInput::Wheel, later, 1));
        // Every turn keeps the prompt open.
        assert!(!edge_prompt_should_auto_dismiss(
            held,
            false,
            later + settle
        ));
    }
}
