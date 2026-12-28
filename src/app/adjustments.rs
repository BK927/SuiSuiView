use super::ui::theme;
use super::SuiSuiViewApp;
use crate::core::deband::{CustomDeband, DebandStrength};
use crate::core::effects::{ImageFilter, ScanAdjustmentPreset, ViewEffects};
use crate::core::i18n::I18n;
use crate::core::state::{
    AppSettings, CpuDownscaleChoice, ExpertDownscale, GpuDownscaleChoice, WgpuUpscaleMethod,
};
use std::time::{Duration, Instant};
mod cpu;
pub(in crate::app) use cpu::{AdjustedSeed, SeedAdjustment};

#[derive(Default)]
pub(super) struct AdjustmentWindow {
    pub open: bool,
    pub uncorrected: bool,
    pub save_at: Option<Instant>,
    cpu: Option<cpu::CpuAdjustmentWorker>,
    cpu_error: Option<String>,
}

/// Copy only this window's controls while painting. The full settings include
/// owned shortcut and history lists and are cloned only after an actual edit.
#[derive(Clone, Copy, PartialEq, Eq)]
struct AdjustmentOptions {
    expert_downscale: ExpertDownscale,
    linear_light_downscale: bool,
    deband: DebandStrength,
    custom_deband: CustomDeband,
    background_refine: bool,
    monitor_color_management: bool,
    wgpu_upscale_method: WgpuUpscaleMethod,
}

impl From<&AppSettings> for AdjustmentOptions {
    fn from(settings: &AppSettings) -> Self {
        Self {
            expert_downscale: settings.expert_downscale,
            linear_light_downscale: settings.linear_light_downscale,
            deband: settings.deband,
            custom_deband: settings.custom_deband,
            background_refine: settings.background_refine,
            monitor_color_management: settings.monitor_color_management,
            wgpu_upscale_method: settings.wgpu_upscale_method,
        }
    }
}

impl AdjustmentOptions {
    fn apply(self, settings: &mut AppSettings) {
        settings.expert_downscale = self.expert_downscale;
        settings.linear_light_downscale = self.linear_light_downscale;
        settings.deband = self.deband;
        settings.custom_deband = self.custom_deband;
        settings.background_refine = self.background_refine;
        settings.monitor_color_management = self.monitor_color_management;
    }
}

impl SuiSuiViewApp {
    pub(in crate::app) fn refinement_status_text(&self, ctx: &egui::Context) -> String {
        let status = super::gpu_paint::refine::status(ctx);
        let i18n = self.i18n();
        if let Some(reason) = status.skip_reason {
            let key = match reason {
                "memory_budget" => "adjust.skip_memory",
                "unsupported_method" => "adjust.skip_model",
                "texture_limit" | "invalid_size" | "size_overflow" => "adjust.skip_size",
                _ => "adjust.skip_other",
            };
            i18n.text(key)
        } else if status.pending > 0 {
            i18n.with_vars(
                "adjust.refine_pending",
                &[
                    ("ready", status.ready.to_string()),
                    ("total", (status.ready + status.pending).to_string()),
                ],
            )
        } else if status.ready > 0 {
            i18n.text("adjust.refine_ready")
        } else {
            i18n.text("adjust.refine_inactive")
        }
    }

    pub(super) fn display_effects(&self) -> ViewEffects {
        self.effects_as_displayed(self.session.effects)
    }

    fn effects_as_displayed(&self, effects: ViewEffects) -> ViewEffects {
        if self.adjustments.uncorrected {
            effects.uncorrected()
        } else {
            effects.for_render()
        }
    }

    pub(super) fn schedule_adjustment_save(&mut self) {
        self.settings.view_adjustments = self.session.effects.saved();
        self.adjustments.save_at = Some(Instant::now() + Duration::from_millis(300));
        self.egui_ctx
            .request_repaint_after(Duration::from_millis(300));
    }

    /// The save merges in what other windows stored meanwhile. Take that over:
    /// with stale values left here, the next save would undo their changes.
    fn save_adjustments(&mut self, ctx: &egui::Context) {
        let saved = self
            .store
            .update_settings(self.with_stored_renderer(self.settings.clone()));
        let mut latest = self.store.settings().clone();
        if saved.is_err() {
            // Nothing was stored; the reader's choices stay on screen.
            AdjustmentOptions::from(&self.settings).apply(&mut latest);
        }
        // The page here keeps its correction and this window its renderer.
        latest.view_adjustments = self.settings.view_adjustments;
        latest.renderer_mode = self.settings.renderer_mode;
        if latest != self.settings {
            self.install_persisted_settings(ctx, latest, false, false);
        }
        if let Err(error) = saved {
            self.notify_state_save_failed(&error);
        }
    }

    pub(super) fn show_adjustment_window(&mut self, ctx: &egui::Context) {
        let i18n = self.i18n();
        let was_uncorrected = self.adjustments.uncorrected;
        self.adjustments.uncorrected = false;
        if let Some(at) = self.adjustments.save_at {
            let now = Instant::now();
            if now >= at {
                self.adjustments.save_at = None;
                self.save_adjustments(ctx);
            } else {
                // An earlier repaint may have won egui's deadline coalescing.
                ctx.request_repaint_after(at.saturating_duration_since(now));
            }
        }
        if !self.adjustments.open {
            if was_uncorrected {
                ctx.request_repaint();
            }
            return;
        }

        let mut open = self.adjustments.open;
        let mut effects = self.session.effects;
        let before = AdjustmentOptions::from(&self.settings);
        let mut settings = before;
        if open {
            egui::Window::new(i18n.text("adjust.title"))
                .id(egui::Id::new("view-adjustments"))
                .open(&mut open)
                .resizable(false)
                .default_width(320.0)
                .vscroll(true)
                .max_height((ctx.available_rect().height() - 24.0).max(160.0))
                .show(ctx, |ui| {
                    show_scan_presets(ui, &mut effects, i18n);
                    ui.separator();
                    edit_effects(ui, &mut effects, i18n);
                    ui.horizontal(|ui| {
                        if ui.button(i18n.text("adjust.reset_all")).clicked() {
                            effects = effects.uncorrected();
                            settings.expert_downscale = Default::default();
                            settings.linear_light_downscale = false;
                            settings.deband = DebandStrength::Off;
                            settings.custom_deband = Default::default();
                        }
                        self.adjustments.uncorrected = ui
                            .button(i18n.text("adjust.hold_original"))
                            .is_pointer_button_down_on();
                    });
                    ui.collapsing(i18n.text("adjust.downscale"), |ui| {
                        ui.add_enabled_ui(self.gpu_effects_available, |ui| {
                            egui::ComboBox::from_id_salt("gpu-downscale")
                                .selected_text(format!(
                                    "GPU · {}",
                                    settings.expert_downscale.gpu.method().base_filter().label()
                                ))
                                .show_ui(ui, |ui| {
                                    for value in GpuDownscaleChoice::ALL {
                                        ui.selectable_value(
                                            &mut settings.expert_downscale.gpu,
                                            value,
                                            value.method().label(),
                                        );
                                    }
                                });
                        });
                        egui::ComboBox::from_id_salt("cpu-downscale")
                            .selected_text(format!(
                                "CPU · {}",
                                settings.expert_downscale.cpu.filter().label()
                            ))
                            .show_ui(ui, |ui| {
                                for value in CpuDownscaleChoice::ALL {
                                    ui.selectable_value(
                                        &mut settings.expert_downscale.cpu,
                                        value,
                                        value.filter().label(),
                                    );
                                }
                            });
                        ui.add_enabled(
                            self.gpu_effects_available,
                            egui::Checkbox::new(
                                &mut settings.linear_light_downscale,
                                i18n.text("adjust.linear"),
                            ),
                        );
                        ui.small(i18n.text("adjust.downscale_help"));
                    });
                    ui.collapsing(i18n.text("adjust.deband"), |ui| {
                        ui.add_enabled_ui(self.gpu_effects_available, |ui| {
                            ui.spacing_mut().interact_size.y = theme::CONTROL_HEIGHT;
                            egui::ComboBox::from_id_salt("deband-control")
                                .selected_text(settings.deband.label_i18n(i18n))
                                .show_ui(ui, |ui| {
                                    for value in DebandStrength::ALL {
                                        ui.selectable_value(
                                            &mut settings.deband,
                                            value,
                                            value.label_i18n(i18n),
                                        );
                                    }
                                });
                            if settings.deband == DebandStrength::Custom {
                                let d = &mut settings.custom_deband;
                                ui.add(
                                    egui::Slider::new(&mut d.threshold_hundredths, 0..=800)
                                        .text(i18n.text("adjust.deband_strength"))
                                        .custom_formatter(|v, _| format!("{:.2}", v / 100.0))
                                        .custom_parser(parse_hundredths),
                                );
                                ui.add(
                                    egui::Slider::new(&mut d.radius, 1..=32)
                                        .text(i18n.text("adjust.radius")),
                                );
                                ui.add(
                                    egui::Slider::new(&mut d.grain_hundredths, 0..=200)
                                        .text(i18n.text("adjust.grain"))
                                        .custom_formatter(|v, _| format!("{:.2}", v / 100.0))
                                        .custom_parser(parse_hundredths),
                                );
                                ui.collapsing(i18n.text("adjust.advanced"), |ui| {
                                    ui.add(
                                        egui::Slider::new(&mut d.iterations, 1..=4)
                                            .text(i18n.text("adjust.iterations")),
                                    );
                                });
                            }
                        });
                    });
                    let supported = self.gpu_effects_available
                        && super::realtime_sr::background::BackgroundRefiner::supports(
                            settings.wgpu_upscale_method.resolved(),
                        );
                    ui.add_enabled(
                        supported || settings.background_refine,
                        egui::Checkbox::new(
                            &mut settings.background_refine,
                            i18n.text("adjust.background"),
                        ),
                    )
                    .on_hover_text(i18n.text("adjust.background_help"));
                    ui.add_enabled(
                        self.gpu_effects_available || settings.monitor_color_management,
                        egui::Checkbox::new(
                            &mut settings.monitor_color_management,
                            i18n.text("adjust.monitor"),
                        ),
                    )
                    .on_disabled_hover_text(i18n.text("settings.rendering.gpu_upscaler.disabled"));
                    if settings.monitor_color_management {
                        let status = super::monitor_color::status(ctx);
                        let response = ui.small(status.label(i18n));
                        if let Some(detail) = status.detail(i18n) {
                            response.on_hover_text(detail);
                        }
                    }
                    if settings.background_refine || self.background_refine_active() {
                        ui.small(self.refinement_status_text(ctx));
                    }
                });
        }
        self.adjustments.open = open;
        if effects != self.session.effects {
            self.update_effects(|value| *value = effects);
        }
        let decode_changed = self.settings.expert_downscale.cpu != settings.expert_downscale.cpu;
        let render_changed = before != settings;
        if render_changed {
            let controls = settings;
            let mut settings = self.settings.clone();
            controls.apply(&mut settings);
            settings.view_adjustments = self.session.effects.saved();
            if decode_changed {
                self.apply_settings(ctx, settings);
            } else {
                self.settings = settings;
                self.schedule_adjustment_save();
            }
            ctx.request_repaint();
        }
        if self.adjustments.uncorrected != was_uncorrected {
            ctx.request_repaint();
        }
    }
}

fn show_scan_presets(ui: &mut egui::Ui, effects: &mut ViewEffects, i18n: I18n) {
    ui.label(i18n.text("adjust.presets"));
    ui.horizontal_wrapped(|ui| {
        for preset in ScanAdjustmentPreset::ALL {
            let selected = preset.matches(*effects);
            if ui
                .selectable_label(selected, i18n.text(preset.label_key()))
                .on_hover_text(i18n.text(preset.help_key()))
                .clicked()
            {
                *effects = preset.apply(*effects);
            }
        }
    });
}

pub(super) fn edit_effects(ui: &mut egui::Ui, effects: &mut ViewEffects, i18n: I18n) -> bool {
    let before = *effects;
    egui::Grid::new("adjust-effects")
        .num_columns(4)
        .spacing([12.0, 4.0])
        .min_row_height(theme::CONTROL_HEIGHT)
        .show(ui, |ui| {
            ui.label(i18n.text("adjust.filter"));
            ui.scope(|ui| {
                // As high as its row, or it would hang below its label. The
                // sliders keep the lower size, which also sets their knobs.
                ui.spacing_mut().interact_size.y = theme::CONTROL_HEIGHT;
                egui::ComboBox::from_id_salt("adjust-filter")
                    .selected_text(effects.filter.label_i18n(i18n))
                    .show_ui(ui, |ui| {
                        for filter in [
                            ImageFilter::None,
                            ImageFilter::Smooth,
                            ImageFilter::SmoothSharpen,
                            ImageFilter::RcasSharpen,
                        ] {
                            let label = filter.label_i18n(i18n);
                            ui.selectable_value(&mut effects.filter, filter, label);
                        }
                    });
            });
            ui.end_row();
            macro_rules! row {
                ($field:ident, $range:expr, $default:expr, $key:literal) => {
                    ui.label(i18n.text($key));
                    ui.add(egui::Slider::new(&mut effects.tone.$field, $range).show_value(false));
                    ui.add(egui::DragValue::new(&mut effects.tone.$field).range($range));
                    if theme::compact_button(ui, "↺").clicked() {
                        effects.tone.$field = $default;
                    }
                    ui.end_row();
                };
            }
            row!(filter_pct, 0..=200, 100, "adjust.filter_strength");
            ui.checkbox(&mut effects.gamma, i18n.text("adjust.gamma"));
            ui.add(egui::Slider::new(&mut effects.tone.gamma_pct, 10..=400).show_value(false));
            ui.add(
                egui::DragValue::new(&mut effects.tone.gamma_pct)
                    .range(10..=400)
                    .custom_formatter(|v, _| format!("{:.2}", v / 100.0))
                    .custom_parser(parse_hundredths),
            );
            if theme::compact_button(ui, "↺").clicked() {
                effects.gamma = false;
                effects.tone.gamma_pct = 120;
            }
            ui.end_row();
            row!(brightness_pct, -100..=100, 0, "adjust.brightness");
            row!(contrast_pct, 0..=200, 100, "adjust.contrast");
            row!(
                black,
                0..=effects.tone.white.saturating_sub(1),
                0,
                "adjust.black"
            );
            row!(
                white,
                effects.tone.black.saturating_add(1)..=255,
                255,
                "adjust.white"
            );
        });
    ui.checkbox(&mut effects.invert_colors, i18n.text("adjust.invert"));
    effects.tone.normalize();
    before != *effects
}

pub(super) fn parse_hundredths(text: &str) -> Option<f64> {
    text.trim()
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite())
        .map(|value| value * 100.0)
}

#[cfg(test)]
mod tests {
    use crate::app::catalog::tests::runtime_lock;
    use crate::app::test_screen::Screen;
    use crate::core::deband::DebandStrength;
    use crate::core::state::StateStore;
    use std::time::Instant;

    /// The first save already merged the other window's change in. The next
    /// one must not take it back.
    #[test]
    fn saving_corrections_keeps_what_another_window_changed() {
        // Installing settings reaches the process-wide plugin runtime.
        let _runtime = runtime_lock();
        let dir = std::env::temp_dir().join(format!("suisuiview-adjust-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut screen = Screen::new(&dir);
        let mut other = StateStore::open_in(&dir);
        let mut settings = other.settings().clone();
        settings.show_status_bar = true;
        settings.deband = DebandStrength::Weak;
        other.update_settings(settings).unwrap();

        let ctx = egui::Context::default();
        let app = &mut screen.app;
        app.update_effects(|effects| effects.gamma = true);
        app.adjustments.save_at = Some(Instant::now());
        app.show_adjustment_window(&ctx);
        app.update_effects(|effects| effects.invert_colors = true);
        app.adjustments.save_at = Some(Instant::now());
        app.show_adjustment_window(&ctx);

        assert!(app.settings.show_status_bar);
        let stored = StateStore::open_in(&dir);
        let settings = stored.settings();
        assert!(settings.show_status_bar);
        assert_eq!(settings.deband, DebandStrength::Weak);
        assert!(settings.view_adjustments.gamma && settings.view_adjustments.invert_colors);
        drop((screen, other, stored));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn turning_a_page_leaves_another_windows_corrections_alone() {
        let _runtime = runtime_lock();
        let dir = std::env::temp_dir().join(format!("suisuiview-rotate-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut screen = Screen::new(&dir);
        let mut other = StateStore::open_in(&dir);
        let mut settings = other.settings().clone();
        settings.view_adjustments.gamma = true;
        other.update_settings(settings).unwrap();

        let app = &mut screen.app;
        for _ in 0..2 {
            app.update_effects(|effects| effects.transform.rotation_quadrants += 1);
            assert!(app.adjustments.save_at.is_none());
        }
        drop(screen);
        assert!(StateStore::open_in(&dir).settings().view_adjustments.gamma);
        drop(other);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
