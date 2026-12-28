use egui::{self, Color32, CornerRadius, Stroke};

pub(in crate::app) const TOP_BAR_HEIGHT: f32 = 56.0;
/// Height of a button or combo box, so that the labels and sliders beside them
/// can sit on the same line.
pub(in crate::app) const CONTROL_HEIGHT: f32 = 28.0;
pub(in crate::app) const VIEWER_BG: Color32 = Color32::from_rgb(13, 15, 18);
pub(in crate::app) const TOOLBAR_FILL: Color32 = Color32::from_rgb(30, 32, 35);
pub(in crate::app) const CONTROL_FILL: Color32 = Color32::from_rgb(36, 38, 42);
pub(in crate::app) const CONTROL_FILL_HOVER: Color32 = Color32::from_rgb(48, 51, 56);
pub(in crate::app) const CONTROL_FILL_ACTIVE: Color32 = Color32::from_rgb(23, 95, 126);
pub(in crate::app) const POPOVER_FILL: Color32 = Color32::from_rgb(26, 28, 32);
pub(in crate::app) const ROW_FILL: Color32 = Color32::from_rgb(31, 34, 38);
pub(in crate::app) const ROW_FILL_SELECTED: Color32 = Color32::from_rgb(34, 47, 55);
pub(in crate::app) const INPUT_FILL: Color32 = Color32::from_rgb(20, 22, 26);
pub(in crate::app) const ACCENT: Color32 = Color32::from_rgb(190, 24, 70);
pub(in crate::app) const ACCENT_HOVER: Color32 = Color32::from_rgb(214, 38, 88);
pub(in crate::app) const SELECT_STROKE: Color32 = Color32::from_rgb(16, 151, 205);
/// Text on a ground tinted with `SELECT_STROKE`.
pub(in crate::app) const SELECT_TEXT: Color32 = Color32::from_rgb(99, 187, 222);
/// A line between parts of one surface.
pub(in crate::app) const HAIRLINE: Color32 = Color32::from_rgb(36, 39, 44);
pub(in crate::app) const SUBTLE_STROKE: Color32 = Color32::from_rgb(70, 74, 82);
pub(in crate::app) const TEXT_PRIMARY: Color32 = Color32::from_rgb(235, 238, 242);
pub(in crate::app) const TEXT_MUTED: Color32 = Color32::from_rgb(168, 172, 180);

/// What marks the chosen, the open and the read. A plugin can bring its own.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::app) struct Accent {
    pub(in crate::app) mark: Color32,
    /// Text on a ground tinted with `mark`.
    pub(in crate::app) text: Color32,
}

impl Default for Accent {
    fn default() -> Self {
        Self {
            mark: SELECT_STROKE,
            text: SELECT_TEXT,
        }
    }
}

impl Accent {
    /// `color`, lighter if it could not be seen on the dark ground. So dark
    /// text can always be read on `mark`.
    pub(in crate::app) fn new(color: Color32) -> Self {
        let mut mark = color;
        while luminance(mark) < 0.2 {
            mark = mark.lerp_to_gamma(Color32::WHITE, 0.08);
        }
        Self {
            mark,
            text: mark.lerp_to_gamma(Color32::WHITE, 0.35),
        }
    }
}

fn luminance(color: Color32) -> f32 {
    let [red, green, blue, _] = egui::Rgba::from(color).to_array();
    0.2126 * red + 0.7152 * green + 0.0722 * blue
}

pub(in crate::app) fn apply_app_theme(ctx: &egui::Context) {
    // The app is dark-only. Following the system theme would swap in egui's
    // stock light style on light-mode Windows, under our light text colors.
    ctx.set_theme(egui::ThemePreference::Dark);
    let mut style = (*ctx.style()).clone();
    style.visuals = egui::Visuals::dark();
    style.visuals.panel_fill = VIEWER_BG;
    style.visuals.window_fill = POPOVER_FILL;
    style.visuals.extreme_bg_color = INPUT_FILL;
    style.visuals.faint_bg_color = Color32::from_rgb(28, 31, 35);
    style.visuals.selection.bg_fill = CONTROL_FILL_ACTIVE;
    style.visuals.selection.stroke = Stroke::new(1.0_f32, Color32::WHITE);
    style.visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, TEXT_MUTED);
    style.visuals.widgets.inactive.bg_fill = CONTROL_FILL;
    style.visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, SUBTLE_STROKE);
    style.visuals.widgets.inactive.corner_radius = CornerRadius::same(6);
    style.visuals.widgets.hovered.bg_fill = CONTROL_FILL_HOVER;
    style.visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, Color32::from_rgb(92, 97, 106));
    style.visuals.widgets.hovered.corner_radius = CornerRadius::same(6);
    style.visuals.widgets.active.bg_fill = CONTROL_FILL_ACTIVE;
    style.visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, SELECT_STROKE);
    style.visuals.widgets.active.corner_radius = CornerRadius::same(6);
    style.visuals.window_stroke = Stroke::new(1.0_f32, SUBTLE_STROKE);
    style.spacing.button_padding = egui::vec2(12.0, 7.0);
    style.spacing.item_spacing = egui::vec2(8.0, 6.0);
    ctx.set_style(style);
}

/// A grid of labels and the controls they name, each row centred on one line.
/// With egui's own row height a combo box hangs below its label.
pub(in crate::app) fn control_grid(
    ui: &mut egui::Ui,
    id: impl std::hash::Hash,
    columns: usize,
    spacing: [f32; 2],
    rows: impl FnOnce(&mut egui::Ui),
) {
    ui.scope(|ui| {
        ui.spacing_mut().interact_size.y = CONTROL_HEIGHT;
        egui::Grid::new(id)
            .num_columns(columns)
            .spacing(spacing)
            .show(ui, rows);
    });
}

/// A lower button for rows that repeat it. egui's own small button is as low as
/// its text.
pub(in crate::app) fn compact_button(ui: &mut egui::Ui, text: impl Into<String>) -> egui::Response {
    ui.add(
        egui::Button::new(text.into())
            .small()
            .min_size(egui::vec2(0.0, 24.0)),
    )
}

pub(in crate::app) fn subtle_stroke() -> Stroke {
    Stroke::new(1.0_f32, SUBTLE_STROKE)
}

pub(in crate::app) fn selected_stroke() -> Stroke {
    Stroke::new(1.4_f32, SELECT_STROKE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_accent_is_never_lost_on_the_dark_ground() {
        for color in [Color32::BLACK, Color32::from_rgb(0, 0, 160), Color32::RED] {
            assert!(luminance(Accent::new(color).mark) >= 0.2, "{color:?}");
        }
        let green = Color32::from_rgb(64, 190, 160);
        assert_eq!(Accent::new(green).mark, green);
        assert!(luminance(Accent::default().mark) >= 0.2);
    }

    #[test]
    fn app_theme_holds_when_windows_reports_light_mode() {
        let ctx = egui::Context::default();
        apply_app_theme(&ctx);
        let input = egui::RawInput {
            system_theme: Some(egui::Theme::Light),
            ..Default::default()
        };
        let _ = ctx.run(input, |_| {});
        let style = ctx.style();
        assert!(style.visuals.dark_mode);
        assert_eq!(style.visuals.widgets.inactive.bg_fill, CONTROL_FILL);
    }
}
