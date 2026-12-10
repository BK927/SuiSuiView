use super::state::CompareSide;
use super::DebugCompareTarget;
use crate::app::ui::{icons, theme};
use crate::app::{adjustments::edit_effects, SuiSuiViewApp};
use crate::core::deband::DebandStrength;
use crate::core::i18n::I18n;
use crate::core::state::{GpuDownscaleChoice, WgpuUpscaleMethod};
use egui::{Align, Layout, RichText};

/// Narrow enough that, at its top-right spot, the panel usually sits in the
/// empty margin beside a portrait page instead of over it. Opening a side's
/// adjustments widens it to fit.
const COMPARE_PANEL_WIDTH: f32 = 440.0;
const COMPARE_PANEL_MARGIN: f32 = 16.0;
/// The title bar and frame margins around the content. Keeping the whole
/// window inside the screen stops egui from shifting it up over the top bar.
const COMPARE_PANEL_TITLE_ALLOWANCE: f32 = 56.0;

impl SuiSuiViewApp {
    /// The comparison controls, a sibling of the adjustments window shown
    /// while comparison is on. Like that window and its top bar button, the
    /// panel's close button and the compare toggle both end comparison; the
    /// panel can also be moved and collapsed.
    pub(in crate::app) fn show_compare_panel(&mut self, ctx: &egui::Context) {
        self.debug_compare.reason_in_panel = false;
        if !self.debug_compare.enabled {
            return;
        }
        let i18n = self.i18n();
        let blocked = self.compare_blocked_reason();
        let mut open = true;
        let screen = ctx.screen_rect();
        // The auto-hiding top bar is an overlay rather than a panel, so the
        // available rect does not keep the title bar clear of it.
        let top = ctx
            .available_rect()
            .top()
            .max(screen.top() + theme::TOP_BAR_HEIGHT)
            + COMPARE_PANEL_MARGIN;
        let content_height =
            (screen.bottom() - top - COMPARE_PANEL_MARGIN - COMPARE_PANEL_TITLE_ALLOWANCE)
                .max(160.0);
        // Opens at the right edge, clear of the adjustments window's spot at
        // the left, so both panels can stay open together.
        let shown = egui::Window::new(i18n.text("compare.options"))
            .id(egui::Id::new("compare-panel"))
            .open(&mut open)
            .resizable(false)
            .default_width(COMPARE_PANEL_WIDTH)
            // Gives the scroll area below the screen-bounded room; a window
            // that cannot be resized still draws only as tall as its content.
            // egui's own window scroll would stay at full height instead.
            .min_height(content_height)
            .max_height(content_height)
            .pivot(egui::Align2::RIGHT_TOP)
            .default_pos(egui::pos2(screen.right() - COMPARE_PANEL_MARGIN, top))
            .show(ctx, |ui| {
                // When nothing can paint, no control would have an effect:
                // the reason is the whole panel.
                if let Some(reason) = &blocked {
                    compare_notice(ui, reason);
                    return;
                }
                egui::ScrollArea::vertical()
                    .max_height(content_height)
                    .auto_shrink([false, true])
                    .show(ui, |ui| self.show_compare_panel_contents(ui, i18n));
            });
        // A collapsed panel shows only its title, so the viewer keeps its own
        // copy of the reason then.
        self.debug_compare.reason_in_panel =
            blocked.is_some() && shown.is_some_and(|window| window.inner.is_some());
        if !open {
            self.set_debug_compare_enabled(false);
        }
    }

    fn show_compare_panel_contents(&mut self, ui: &mut egui::Ui, i18n: I18n) {
        ui.columns(2, |columns| {
            for (index, column) in columns.iter_mut().enumerate() {
                column.push_id(("compare-side", index), |ui| {
                    ui.with_layout(Layout::top_down(Align::Min), |ui| {
                        self.show_compare_side(ui, index == 0, i18n);
                    });
                });
            }
        });
        ui.separator();
        self.show_compare_view_options(ui, i18n);
    }

    fn show_compare_side(&mut self, ui: &mut egui::Ui, left: bool, i18n: I18n) {
        let snapshot = self.debug_compare.snapshot;
        let mut side = if left {
            self.debug_compare.left
        } else {
            self.debug_compare.right
        };
        let header = if left {
            "compare.side_a"
        } else {
            "compare.side_b"
        };
        ui.label(
            RichText::new(i18n.text(header))
                .size(15.0)
                .strong()
                .color(theme::TEXT_PRIMARY),
        );
        ui.label(
            RichText::new(i18n.text("topbar.scale.wgpu_up"))
                .size(12.0)
                .color(theme::TEXT_MUTED),
        );
        egui::ComboBox::from_id_salt("compare-model")
            .width(ui.available_width())
            .selected_text(side.target.label(snapshot, i18n))
            .show_ui(ui, |ui| {
                let choices = std::iter::once(DebugCompareTarget::Current)
                    .chain(
                        WgpuUpscaleMethod::SETTINGS_CHOICES
                            .into_iter()
                            .map(DebugCompareTarget::Model),
                    )
                    .chain(std::iter::once(DebugCompareTarget::Model(
                        WgpuUpscaleMethod::NvidiaNis,
                    )));
                for candidate in choices {
                    let unavailable = self.compare_unavailable_reason(candidate);
                    let response = ui.add_enabled(
                        unavailable.is_none(),
                        egui::Button::selectable(
                            side.target == candidate,
                            candidate.label(snapshot, i18n),
                        ),
                    );
                    if response.clicked() {
                        side.target = candidate;
                    }
                    if let Some(reason) = unavailable {
                        response.on_disabled_hover_text(reason);
                    }
                }
            });
        if let Some(reason) = self.compare_unavailable_reason(side.target) {
            ui.label(reason);
        }
        // Collapsed like the quality sections below, so the panel opens short
        // and leaves the page visible.
        ui.collapsing(i18n.text("adjust.title"), |ui| {
            edit_effects(ui, &mut side.effects, i18n);
        });
        edit_side_quality(ui, &mut side, i18n);
        if ui.button(i18n.text("compare.reset")).clicked() {
            side.effects = self.session.effects;
            side.target = DebugCompareTarget::Current;
            side.downscale = self.settings.expert_downscale.gpu;
            side.linear = self.settings.linear_light_downscale;
            side.deband = self.active_deband().strength();
            side.custom_deband = self.settings.custom_deband;
        }
        if left {
            self.debug_compare.left = side;
        } else {
            self.debug_compare.right = side;
        }
    }

    fn show_compare_view_options(&mut self, ui: &mut egui::Ui, i18n: I18n) {
        let compare = &mut self.debug_compare;
        ui.columns(2, |columns| {
            let [layout, loupe] = columns else {
                return;
            };
            let mode_row = layout.horizontal(|ui| {
                ui.label(i18n.text("topbar.layout"));
                ui.selectable_value(
                    &mut compare.side_by_side,
                    false,
                    i18n.text("compare.mode_wipe"),
                );
                ui.selectable_value(
                    &mut compare.side_by_side,
                    true,
                    i18n.text("compare.side_by_side"),
                );
            });
            // The wipe position only splits the shared view; side by side
            // always halves the viewer.
            layout.add_enabled(
                !compare.side_by_side,
                egui::Slider::new(&mut compare.wipe, 0.0..=1.0).text(i18n.text("compare.wipe")),
            );
            // Same row height as the mode choice, so both sliders line up.
            loupe.horizontal(|ui| {
                ui.set_min_height(mode_row.response.rect.height());
                ui.checkbox(&mut compare.loupe, i18n.text("compare.loupe"));
            });
            loupe.add_enabled(
                compare.loupe,
                egui::Slider::new(&mut compare.loupe_zoom, 2.0..=8.0)
                    .text(i18n.text("compare.magnification")),
            );
        });
        ui.add_space(2.0);
        ui.small(i18n.text("compare.same_input"));
        ui.small(i18n.text("compare.snapshot"));
    }

    pub(in crate::app) fn compare_unavailable_reason(
        &self,
        target: DebugCompareTarget,
    ) -> Option<String> {
        if let Some(reason) = self.compare_blocked_reason() {
            return Some(reason);
        }
        let method = target.resolved(self.debug_compare.snapshot);
        if method == WgpuUpscaleMethod::NvidiaNis {
            return Some(self.i18n().text("compare.vendor_unavailable"));
        }
        None
    }

    /// Why neither side can paint at all, whatever its target: the renderer
    /// or its GPU effects are unavailable.
    pub(super) fn compare_blocked_reason(&self) -> Option<String> {
        (!self.can_paint_wgsl_effects()).then(|| self.i18n().text("compare.gpu_unavailable"))
    }
}

fn compare_notice(ui: &mut egui::Ui, text: &str) {
    egui::Frame::new()
        .fill(theme::ROW_FILL)
        .stroke(theme::subtle_stroke())
        .corner_radius(egui::CornerRadius::same(6))
        .inner_margin(egui::Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(icons::icon_text(icons::INFO, text));
        });
}

fn edit_side_quality(ui: &mut egui::Ui, side: &mut CompareSide, i18n: I18n) {
    ui.collapsing(i18n.text("adjust.downscale"), |ui| {
        egui::ComboBox::from_id_salt("comparison-downscale")
            .selected_text(side.downscale.method().label())
            .show_ui(ui, |ui| {
                for value in GpuDownscaleChoice::ALL {
                    ui.selectable_value(&mut side.downscale, value, value.method().label());
                }
            });
        ui.checkbox(&mut side.linear, i18n.text("adjust.linear"));
    });
    ui.collapsing(i18n.text("adjust.deband"), |ui| {
        egui::ComboBox::from_id_salt("comparison-deband")
            .selected_text(side.deband.label_i18n(i18n))
            .show_ui(ui, |ui| {
                for value in DebandStrength::ALL {
                    ui.selectable_value(&mut side.deband, value, value.label_i18n(i18n));
                }
            });
        if side.deband == DebandStrength::Custom {
            let d = &mut side.custom_deband;
            ui.add(
                egui::Slider::new(&mut d.threshold_hundredths, 0..=800)
                    .text(i18n.text("adjust.deband_strength"))
                    .custom_formatter(|v, _| format!("{:.2}", v / 100.0))
                    .custom_parser(crate::app::adjustments::parse_hundredths),
            );
            ui.add(egui::Slider::new(&mut d.radius, 1..=32).text(i18n.text("adjust.radius")));
            ui.add(
                egui::Slider::new(&mut d.grain_hundredths, 0..=200)
                    .text(i18n.text("adjust.grain"))
                    .custom_formatter(|v, _| format!("{:.2}", v / 100.0))
                    .custom_parser(crate::app::adjustments::parse_hundredths),
            );
            ui.add(
                egui::Slider::new(&mut d.iterations, 1..=4).text(i18n.text("adjust.iterations")),
            );
        }
    });
}
