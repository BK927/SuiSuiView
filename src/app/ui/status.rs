use super::super::SuiSuiViewApp;
use egui::{self, Align2, Color32, CornerRadius, Frame, Margin, Stroke};
use std::time::Duration;

const TOAST_VISIBLE_FOR: Duration = Duration::from_secs(4);

impl SuiSuiViewApp {
    pub(in crate::app) fn show_status_surfaces(&self, ctx: &egui::Context) {
        if self.settings.show_status_bar {
            self.show_status_bar(ctx);
        } else {
            self.show_status_toast(ctx);
        }
    }

    fn show_status_bar(&self, ctx: &egui::Context) {
        egui::TopBottomPanel::bottom("status").show(ctx, |ui| {
            ui.horizontal_wrapped(|ui| {
                if self.loader_pending {
                    ui.spinner();
                }
                ui.label(&self.status);
                if self.session.source.is_some() {
                    ui.separator();
                    let i18n = self.i18n();
                    ui.label(i18n.with_vars(
                        "status.bar.cpu_cache",
                        &[
                            (
                                "used",
                                format!(
                                    "{:.1}",
                                    self.session.decoded_bytes as f32 / (1024.0 * 1024.0)
                                ),
                            ),
                            (
                                "budget",
                                format!(
                                    "{:.0}",
                                    self.cpu_cache_budget_bytes() as f32 / (1024.0 * 1024.0)
                                ),
                            ),
                        ],
                    ));
                    ui.separator();
                    let badge = self.current_upscale_status_badge(ctx);
                    let badge_color = badge.status_color();
                    ui.label(egui::RichText::new(badge.status_line).color(badge_color));
                    ui.separator();
                    ui.label(i18n.text(if self.gpu_effects_available {
                        "status.bar.gpu_effects_available"
                    } else {
                        "status.bar.gpu_effects_cpu_fallback"
                    }));
                }
            });
        });
    }

    fn show_status_toast(&self, ctx: &egui::Context) {
        let elapsed = self.toast_updated_at.elapsed();
        if !self.loader_pending && (self.toast.is_empty() || elapsed > TOAST_VISIBLE_FOR) {
            return;
        }
        if !self.loader_pending {
            ctx.request_repaint_after(TOAST_VISIBLE_FOR.saturating_sub(elapsed));
        }

        let top_offset = if self.top_bar_is_visible(ctx) {
            58.0
        } else {
            16.0
        };

        // An area keeps the width of what it showed before, and would break the
        // next, longer text there. A new text is measured anew.
        let text = (!self.loader_pending).then_some(&self.toast);
        egui::Area::new(egui::Id::new(("status_toast", text)))
            .default_width(420.0)
            .anchor(Align2::RIGHT_TOP, egui::vec2(-16.0, top_offset))
            .order(egui::Order::Foreground)
            .interactable(false)
            .show(ctx, |ui| {
                Frame::new()
                    .fill(Color32::from_rgb(31, 33, 36))
                    .stroke(Stroke::new(1.0_f32, Color32::from_rgb(74, 78, 84)))
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(Margin::symmetric(10, 7))
                    .show(ui, |ui| {
                        if self.loader_pending {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label(self.i18n().text("status.opening"));
                            });
                        } else {
                            ui.label(&self.toast);
                        }
                    });
            });
    }
}
