use super::super::external_tool::{self, ToolStatus};
use super::super::viewer::{CurrentViewState, PrepareScaleState, WgpuScaleState};
use super::super::{KernelChoice, SuiSuiViewApp};
use super::{icons, theme};
use crate::core::i18n::I18n;
use crate::core::state::{AppSettings, CpuScaleFilter, FitMode, RendererMode, WgpuUpscaleMethod};
use egui::{self, Color32, CornerRadius, Frame, Margin, RichText, Stroke};

/// Below this window width the toolbar has no room for two scaler names; the
/// menu still tells both.
const WAITING_CHIP_MIN_WIDTH: f32 = 1200.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::app::ui) enum UpscaleBadgeKind {
    /// WGPU upscaling (or background SR refinement) is actively enlarging the page.
    GpuUpscale,
    /// WGPU quality downscaling (pyramid filter) is actively shrinking a larger page.
    GpuDownscale,
    /// 1:1 native size, inspection zoom, basic interpolation, or WGPU off.
    Neutral,
    /// No book / no painted frame yet.
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::app) struct UpscaleStatusBadge {
    pub(in crate::app::ui) kind: UpscaleBadgeKind,
    pub(in crate::app) chip_text: String,
    pub(in crate::app) status_line: String,
}

impl UpscaleStatusBadge {
    /// Color for status-line labels in the dropdown card and status bar.
    pub(in crate::app::ui) fn status_color(&self) -> Color32 {
        match self.kind {
            UpscaleBadgeKind::GpuUpscale => theme::SELECT_STROKE,
            UpscaleBadgeKind::GpuDownscale => theme::TEXT_PRIMARY,
            UpscaleBadgeKind::Neutral | UpscaleBadgeKind::Unknown => theme::TEXT_MUTED,
        }
    }

    fn apply_pill_style(&self, ui: &mut egui::Ui) {
        let widgets = &mut ui.visuals_mut().widgets;
        match self.kind {
            UpscaleBadgeKind::GpuUpscale => {
                // Subtle cool-teal pill matching SuiSuiView's active selection palette.
                widgets.inactive.weak_bg_fill = theme::ROW_FILL_SELECTED;
                widgets.inactive.bg_fill = theme::ROW_FILL_SELECTED;
                widgets.inactive.bg_stroke =
                    Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(16, 151, 205, 165));
                widgets.hovered.weak_bg_fill = Color32::from_rgb(40, 58, 68);
                widgets.hovered.bg_fill = Color32::from_rgb(40, 58, 68);
                widgets.hovered.bg_stroke = Stroke::new(1.0_f32, theme::SELECT_STROKE);
                widgets.open.weak_bg_fill = theme::ROW_FILL_SELECTED;
                widgets.open.bg_fill = theme::ROW_FILL_SELECTED;
                widgets.open.bg_stroke = Stroke::new(1.0_f32, theme::SELECT_STROKE);
            }
            UpscaleBadgeKind::GpuDownscale => {
                // Calm neutral rim so GPU quality downscale reads as active, not disabled.
                widgets.inactive.weak_bg_fill = theme::CONTROL_FILL;
                widgets.inactive.bg_fill = theme::CONTROL_FILL;
                widgets.inactive.bg_stroke = Stroke::new(1.0_f32, Color32::from_rgb(86, 98, 110));
                widgets.hovered.bg_stroke = Stroke::new(1.0_f32, Color32::from_rgb(112, 126, 140));
                widgets.open.bg_stroke = Stroke::new(1.0_f32, Color32::from_rgb(112, 126, 140));
            }
            UpscaleBadgeKind::Neutral | UpscaleBadgeKind::Unknown => {}
        }
    }
}

pub(in crate::app::ui) fn resolve_upscale_status_badge(
    current_view: Option<&CurrentViewState>,
    settings: &AppSettings,
    fit_mode: FitMode,
    refine_pending: bool,
    i18n: I18n,
) -> UpscaleStatusBadge {
    let Some(view) = current_view else {
        return UpscaleStatusBadge {
            kind: UpscaleBadgeKind::Unknown,
            chip_text: i18n.text("topbar.scale"),
            status_line: i18n.text("topbar.scale.current_unknown"),
        };
    };
    let summary = if refine_pending {
        "FSR1 EASU + RCAS".to_owned()
    } else {
        top_bar_scaler_summary(Some(view), i18n)
    };
    if !matches!(settings.renderer_mode, RendererMode::Wgpu) {
        return UpscaleStatusBadge {
            kind: UpscaleBadgeKind::Neutral,
            chip_text: summary,
            status_line: i18n.text("topbar.scale.status_wgpu_off"),
        };
    }
    if refine_pending || matches!(view.wgpu_scale, WgpuScaleState::Upscale { .. }) {
        return UpscaleStatusBadge {
            kind: UpscaleBadgeKind::GpuUpscale,
            chip_text: summary.clone(),
            status_line: i18n.with_vars("topbar.scale.status_upscale", &[("method", summary)]),
        };
    }
    if let (
        PrepareScaleState::CpuUpscale(filter),
        WgpuScaleState::Native | WgpuScaleState::Inactive | WgpuScaleState::FitsCpuEnlargement(_),
    ) = (view.prepare_scale, view.wgpu_scale)
    {
        return UpscaleStatusBadge {
            kind: UpscaleBadgeKind::Neutral,
            chip_text: summary,
            status_line: i18n.with_vars(
                "topbar.scale.status_cpu_upscale",
                &[("method", scale_filter_label(filter))],
            ),
        };
    }
    if let WgpuScaleState::SrExceedsTextureLimit { method } = view.wgpu_scale {
        return UpscaleStatusBadge {
            kind: UpscaleBadgeKind::Neutral,
            chip_text: summary,
            status_line: i18n.with_vars(
                "topbar.scale.status_sr_texture_limit",
                &[("method", method.label().to_owned())],
            ),
        };
    }
    if let WgpuScaleState::Downscale(method) = view.wgpu_scale {
        let method_label = method.label().to_owned();
        return UpscaleStatusBadge {
            kind: UpscaleBadgeKind::GpuDownscale,
            chip_text: summary,
            status_line: i18n.with_vars(
                "topbar.scale.status_downscale",
                &[("method", method_label)],
            ),
        };
    }
    let status_key = if matches!(fit_mode, FitMode::Manual | FitMode::Original) {
        "topbar.scale.status_inspection"
    } else {
        match view.wgpu_scale {
            WgpuScaleState::Native => "topbar.scale.status_native",
            WgpuScaleState::Mixed
            | WgpuScaleState::Inactive
            | WgpuScaleState::FitsCpuEnlargement(_) => "topbar.scale.status_basic",
            WgpuScaleState::Upscale { .. }
            | WgpuScaleState::SrExceedsTextureLimit { .. }
            | WgpuScaleState::Downscale(_) => unreachable!(),
        }
    };
    UpscaleStatusBadge {
        kind: UpscaleBadgeKind::Neutral,
        chip_text: summary,
        status_line: i18n.text(status_key),
    }
}

impl SuiSuiViewApp {
    pub(in crate::app) fn current_upscale_status_badge(
        &self,
        ctx: &egui::Context,
    ) -> UpscaleStatusBadge {
        let i18n = self.i18n();
        let view = self.session.current_view_state.as_ref();
        let tool =
            external_tool::chosen_upscaler(&self.settings, &self.page_tools).map(|(tool, _)| {
                (
                    external_tool::tool_name(&tool.name, i18n),
                    self.tool_status(),
                )
            });
        // The tool enlarged the page before the GPU saw it, so the GPU's own
        // step (often a reduction) would describe the wrong thing.
        if let Some((name, ToolStatus::Shown)) = &tool {
            let enlarged_further =
                view.is_some_and(|view| matches!(view.wgpu_scale, WgpuScaleState::Upscale { .. }));
            let status = if enlarged_further {
                "topbar.scale.status_tool_rest"
            } else {
                "topbar.scale.status_tool"
            };
            return UpscaleStatusBadge {
                kind: UpscaleBadgeKind::GpuUpscale,
                chip_text: short_tool_name(name),
                status_line: i18n.with_vars(status, &[("tool", name.clone())]),
            };
        }
        let refine = crate::app::gpu_paint::refine::status(ctx);
        let refine_pending = self.background_refine_active()
            && refine.pending > 0
            && tool
                .as_ref()
                .is_none_or(|(_, status)| matches!(status, ToolStatus::Paused(_)));
        let mut badge = resolve_upscale_status_badge(
            view,
            &self.settings,
            self.fit_mode,
            refine_pending,
            i18n,
        );
        if let Some(WgpuScaleState::Upscale { method, .. }) = view.map(|view| view.wgpu_scale) {
            if !refine_pending
                && crate::app::realtime_sr::RealtimeSrResources::is_supported(method)
                && crate::app::gpu_paint::display_status::sr_is_preparing(ctx)
            {
                badge = preparing_upscaler_badge(method, i18n);
            }
        }
        // Says that the look is about to change, and to what.
        if let (Some((name, ToolStatus::Working)), true) =
            (&tool, badge.kind != UpscaleBadgeKind::Unknown)
        {
            let waiting = compact_wgpu_upscale_label(external_tool::PLAIN_ENLARGEMENT);
            badge.status_line = i18n.with_vars(
                "topbar.scale.status_tool_waiting",
                &[("tool", name.clone()), ("method", waiting.clone())],
            );
            badge.chip_text = if ctx.screen_rect().width() >= WAITING_CHIP_MIN_WIDTH {
                format!("{waiting} \u{2192} {}", short_tool_name(name))
            } else {
                waiting
            };
        }
        badge
    }

    pub(in crate::app::ui) fn show_scale_group(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        let i18n = self.i18n();
        let current_view = self.session.current_view_state;
        let badge = self.current_upscale_status_badge(ctx);
        let mut tooltip = format!(
            "{}\n{}",
            badge.status_line,
            top_bar_scaler_tooltip(current_view.as_ref(), i18n)
        );
        tooltip.push_str(&format!(
            "\n{}: GPU Pyramid {:?} · CPU {:?}",
            i18n.text("adjust.selected_downscale"),
            self.settings.expert_downscale.gpu,
            self.settings.expert_downscale.cpu
        ));
        if self.zoom_settle_repaint_delay().is_some() {
            tooltip.push_str(&format!("\n{}", i18n.text("adjust.motion_downscale")));
        } else if matches!(self.fit_mode, FitMode::Manual | FitMode::Original) {
            tooltip.push_str(&format!("\n{}", i18n.text("adjust.inspection_bypass")));
        }
        if self.background_refine_active() {
            tooltip.push_str(&format!("\n{}", self.refinement_status_text(ctx)));
        }
        let chip_widget = icons::icon_text(icons::RESIZE_SMALL, &badge.chip_text);
        let menu_response = ui
            .scope(|ui| {
                badge.apply_pill_style(ui);
                ui.menu_button(chip_widget, |ui| {
                    self.hold_top_bar_open_for_menu();
                    ui.set_min_width(330.0);
                    Frame::new()
                        .fill(theme::ROW_FILL)
                        .stroke(theme::subtle_stroke())
                        .corner_radius(CornerRadius::same(6))
                        .inner_margin(Margin::symmetric(10, 7))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(&badge.status_line)
                                        .size(12.5)
                                        .color(badge.status_color())
                                        .strong(),
                                );
                                if self.session.source.is_some()
                                    && matches!(self.settings.renderer_mode, RendererMode::Wgpu)
                                {
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            let compare_label = if self.debug_compare.enabled {
                                                i18n.text("topbar.scale.close_compare")
                                            } else {
                                                i18n.text("topbar.scale.open_compare")
                                            };
                                            if ui.small_button(compare_label).clicked() {
                                                self.set_debug_compare_enabled(
                                                    !self.debug_compare.enabled,
                                                );
                                            }
                                        },
                                    );
                                }
                            });
                        });
                    ui.add_space(4.0);
                    self.show_cpu_filter_row(
                        ctx,
                        ui,
                        i18n.text("topbar.scale.cpu_up"),
                        self.settings.cpu_upscale_filter,
                        |settings, filter| settings.cpu_upscale_filter = filter,
                    );

                    ui.separator();
                    let gpu_enabled = matches!(self.settings.renderer_mode, RendererMode::Wgpu);
                    if !gpu_enabled {
                        ui.label(
                            RichText::new(i18n.text("topbar.scale.wgpu_disabled"))
                                .size(12.0)
                                .color(theme::TEXT_MUTED),
                        );
                        ui.add_space(4.0);
                    }
                    ui.add_enabled_ui(gpu_enabled, |ui| {
                        self.show_wgpu_upscale_row(ctx, ui, i18n);
                    })
                    .response
                    .on_disabled_hover_text(i18n.text("topbar.scale.wgpu_disabled"));
                    if gpu_enabled {
                        for (key, name) in self.tools_set_up(i18n) {
                            ui.separator();
                            let label = i18n.with_vars("topbar.scale.tool", &[("tool", name)]);
                            self.show_tool_toggle(ctx, ui, key, label);
                        }
                    }
                })
                .response
            })
            .inner;
        menu_response.on_hover_ui(|ui| {
            ui.label(tooltip);
            if matches!(self.settings.renderer_mode, RendererMode::Wgpu) {
                crate::app::gpu_paint::display_status::request_capture(ctx);
                if let Some(snapshot) = crate::app::gpu_paint::display_status::latest(ctx) {
                    let mut labels = Vec::new();
                    for entry in snapshot.entries {
                        let label = entry.label(i18n);
                        if !labels.contains(&label) {
                            labels.push(label);
                        }
                    }
                    for label in labels {
                        ui.label(format!(
                            "{}: {label}",
                            i18n.text("topbar.scale.current_display")
                        ));
                    }
                }
            }
        });
    }

    fn show_cpu_filter_row(
        &mut self,
        ctx: &egui::Context,
        ui: &mut egui::Ui,
        title: String,
        current: CpuScaleFilter,
        apply: impl Fn(&mut AppSettings, CpuScaleFilter),
    ) {
        ui.label(format!("{title}: {}", current.label()));
        let candidates = cpu_filter_candidates(&self.settings.top_bar_cpu_scale_filters, current);
        ui.horizontal_wrapped(|ui| {
            for candidate in candidates {
                if ui
                    .selectable_label(current == candidate, candidate.label())
                    .clicked()
                {
                    let mut settings = self.settings.clone();
                    apply(&mut settings, candidate);
                    self.apply_settings(ctx, settings);
                }
            }
        });
    }

    /// Key and name of each upscaler a plugin adds and whose program is known.
    pub(in crate::app::ui) fn tools_set_up(&self, i18n: I18n) -> Vec<(String, String)> {
        self.page_tools
            .iter()
            .filter(|tool| external_tool::tool_program(&self.settings, tool).is_some())
            .map(|tool| (tool.key(), external_tool::tool_name(&tool.name, i18n)))
            .collect()
    }

    /// The box that turns an upscaler on, and what it is doing. The scale menu
    /// and the plugin menu both have it.
    pub(in crate::app::ui) fn show_tool_toggle(
        &mut self,
        ctx: &egui::Context,
        ui: &mut egui::Ui,
        key: String,
        label: String,
    ) {
        let i18n = self.i18n();
        let mut on = self.settings.upscale_tool == key;
        let label = RichText::new(label).color(theme::TEXT_PRIMARY);
        if ui.checkbox(&mut on, label).changed() {
            let mut settings = self.settings.clone();
            settings.upscale_tool = if on { key } else { String::new() };
            self.apply_settings(ctx, settings);
        }
        if on {
            let status = match self.tool_status() {
                ToolStatus::Idle => i18n.text("topbar.scale.tool.idle"),
                ToolStatus::Working => i18n.text("topbar.scale.tool.working"),
                ToolStatus::Shown => i18n.text("topbar.scale.tool.shown"),
                ToolStatus::Paused(error) => i18n.with_vars(
                    "topbar.scale.tool.paused",
                    &[("reason", external_tool::tool_error_text(&error, i18n))],
                ),
            };
            ui.horizontal(|ui| {
                // Under the name, not under the box.
                let spacing = ui.spacing();
                let beside = spacing.icon_width + spacing.icon_spacing - spacing.item_spacing.x;
                ui.add_space(beside.max(0.0));
                ui.label(RichText::new(status).size(12.0).color(theme::TEXT_MUTED));
            });
        }
    }

    fn show_wgpu_upscale_row(&mut self, ctx: &egui::Context, ui: &mut egui::Ui, i18n: I18n) {
        let current = self.settings.wgpu_upscale_method;
        ui.label(format!(
            "{}: {}",
            i18n.text("topbar.scale.wgpu_up"),
            current.settings_label_i18n(i18n)
        ));
        let candidates =
            wgpu_upscale_candidates(&self.settings.top_bar_wgpu_upscale_methods, current);
        ui.horizontal_wrapped(|ui| {
            for candidate in candidates {
                if ui
                    .selectable_label(current == candidate, candidate.settings_label_i18n(i18n))
                    .clicked()
                {
                    let mut settings = self.settings.clone();
                    settings.wgpu_upscale_method = candidate;
                    self.apply_settings(ctx, settings);
                }
            }
        });
    }
}

/// Tool names come from a file and may be long; the toolbar has little room.
fn short_tool_name(name: &str) -> String {
    const MAX_CHARS: usize = 20;
    if name.chars().count() <= MAX_CHARS {
        return name.to_owned();
    }
    let start: String = name.chars().take(MAX_CHARS - 1).collect();
    format!("{}\u{2026}", start.trim_end())
}

/// For the seconds in which the page is drawn plainly because the chosen
/// upscaler is not compiled yet.
fn preparing_upscaler_badge(method: WgpuUpscaleMethod, i18n: I18n) -> UpscaleStatusBadge {
    UpscaleStatusBadge {
        kind: UpscaleBadgeKind::Neutral,
        chip_text: i18n.with_vars(
            "topbar.scale.chip_preparing",
            &[("method", compact_wgpu_upscale_label(method))],
        ),
        status_line: i18n.with_vars(
            "topbar.scale.status_preparing",
            &[("method", method.label().to_owned())],
        ),
    }
}

fn top_bar_scaler_summary(current_view: Option<&CurrentViewState>, i18n: I18n) -> String {
    let Some(current_view) = current_view else {
        return i18n.text("topbar.scale");
    };
    let mut parts = Vec::new();
    if let Some(prepare_label) = compact_prepare_scale_state_label(current_view.prepare_scale) {
        parts.push(prepare_label);
    }
    // A native-prepared page that the Glow kernel enlarged at draw time reads as
    // the filter's technical name, not as shown at its original size.
    if let Some(kernel_label) = compact_glow_kernel_label(current_view) {
        parts.push(kernel_label);
    }
    if let Some(wgpu_label) = compact_wgpu_scale_state_label(current_view.wgpu_scale, i18n) {
        parts.push(wgpu_label);
    }
    if parts.is_empty() {
        // No scaler at work. That says nothing about the size on screen.
        return i18n.text("topbar.scale.no_filter");
    }
    parts.join(" | ")
}

fn top_bar_scaler_tooltip(current_view: Option<&CurrentViewState>, i18n: I18n) -> String {
    let Some(current_view) = current_view else {
        return i18n.text("topbar.scale.current_unknown");
    };
    let mut lines = vec![format!(
        "{}: {}",
        i18n.text("topbar.scale.current_prepare"),
        current_view.prepare_scale.label_i18n(i18n)
    )];
    if let Some(kernel) = glow_kernel_for_chip(current_view) {
        lines.push(i18n.with_vars(
            "topbar.scale.glow_kernel",
            &[("kernel", kernel.label().to_owned())],
        ));
    }
    if current_view.deband.is_active() {
        lines.push(i18n.with_vars(
            "topbar.scale.deband",
            &[("level", current_view.deband.label_i18n(i18n))],
        ));
    }
    if let Some(provenance) = wgpu_scale_provenance_sentence(current_view.wgpu_scale, i18n) {
        lines.push(provenance);
    }
    lines.join("\n")
}

/// The Glow draw-time kernel to surface on the chip: only when it drew this page
/// and the prepared texture was native (so the chip does not shadow a real CPU
/// prepare-resize label).
fn glow_kernel_for_chip(current_view: &CurrentViewState) -> Option<KernelChoice> {
    (current_view.prepare_scale == PrepareScaleState::Native)
        .then_some(current_view.glow_kernel)
        .flatten()
}

fn compact_glow_kernel_label(current_view: &CurrentViewState) -> Option<String> {
    glow_kernel_for_chip(current_view).map(|kernel| kernel.label().to_owned())
}

fn cpu_filter_candidates(
    configured: &[CpuScaleFilter],
    current: CpuScaleFilter,
) -> Vec<CpuScaleFilter> {
    unique_candidates(
        configured
            .iter()
            .copied()
            .filter(|filter| CpuScaleFilter::ALL.contains(filter)),
        current,
    )
}

fn wgpu_upscale_candidates(
    configured: &[WgpuUpscaleMethod],
    current: WgpuUpscaleMethod,
) -> Vec<WgpuUpscaleMethod> {
    let mut candidates = unique_candidates(
        configured
            .iter()
            .copied()
            .filter(|method| WgpuUpscaleMethod::SETTINGS_CHOICES.contains(method)),
        current,
    );
    // Turning the upscaler off is always one of the choices, and the last one.
    candidates.retain(|method| *method != WgpuUpscaleMethod::None);
    candidates.push(WgpuUpscaleMethod::None);
    candidates
}

fn unique_candidates<T: Copy + Eq>(configured: impl IntoIterator<Item = T>, current: T) -> Vec<T> {
    let mut candidates = Vec::new();
    for candidate in configured {
        if !candidates.contains(&candidate) {
            candidates.push(candidate);
        }
    }
    if !candidates.contains(&current) {
        candidates.push(current);
    }
    candidates
}

fn compact_prepare_scale_state_label(state: PrepareScaleState) -> Option<String> {
    match state {
        PrepareScaleState::Native => None,
        PrepareScaleState::CpuUpscale(filter) | PrepareScaleState::CpuDownscale(filter) => {
            Some(scale_filter_label(filter))
        }
        PrepareScaleState::FastSampledScaledDownscale(backend) => Some(backend.label().to_owned()),
    }
}

fn compact_wgpu_scale_state_label(state: WgpuScaleState, i18n: I18n) -> Option<String> {
    match state {
        // The CPU filter's own label already names the enlargement.
        WgpuScaleState::Inactive
        | WgpuScaleState::Native
        | WgpuScaleState::FitsCpuEnlargement(_) => None,
        WgpuScaleState::Mixed | WgpuScaleState::SrExceedsTextureLimit { .. } => {
            Some("Bilinear".to_owned())
        }
        WgpuScaleState::Upscale {
            method,
            substituted_below,
        } => Some(compact_wgpu_upscale_provenance_label(
            method,
            substituted_below,
        )),
        // Keep the chip compact; the hover shows the actual preparation branch.
        WgpuScaleState::Downscale(_method) => Some(i18n.text("topbar.scale.downscale")),
    }
}

/// The compact name of the upscaler. FSR standing in for a fixed-2x model says so.
fn compact_wgpu_upscale_provenance_label(
    method: WgpuUpscaleMethod,
    substituted_below: Option<f32>,
) -> String {
    let base = compact_wgpu_upscale_label(method);
    match substituted_below {
        Some(threshold) => format!("{base}·<{threshold:.2}x"),
        None => base,
    }
}

/// Why FSR is shown instead of the chosen fixed-2x model, for the hover text.
fn wgpu_scale_provenance_sentence(state: WgpuScaleState, i18n: I18n) -> Option<String> {
    let WgpuScaleState::Upscale {
        substituted_below: Some(threshold),
        ..
    } = state
    else {
        return None;
    };
    Some(i18n.with_vars(
        "top_bar.scaler.origin.substituted",
        &[("threshold", format!("{threshold:.2}"))],
    ))
}

fn scale_filter_label(filter: CpuScaleFilter) -> String {
    filter.label().replace(" / Area", "")
}

fn compact_wgpu_upscale_label(method: WgpuUpscaleMethod) -> String {
    match method {
        WgpuUpscaleMethod::Recommended => compact_wgpu_upscale_label(method.resolved()),
        WgpuUpscaleMethod::None => "None".to_owned(),
        WgpuUpscaleMethod::WgslBilinear => "Linear".to_owned(),
        WgpuUpscaleMethod::WgslFsr1Style | WgpuUpscaleMethod::WgslFsr1EasuRcas => "FSR".to_owned(),
        WgpuUpscaleMethod::WgslNisStyle | WgpuUpscaleMethod::NvidiaNis => "NIS".to_owned(),
        WgpuUpscaleMethod::WgslAnime4kV32CnnX2S => "Anime4K S".to_owned(),
        WgpuUpscaleMethod::WgslAnime4kV32CnnX2M => "Anime4K M".to_owned(),
        WgpuUpscaleMethod::WgslAnime4kRestoreUpscaleM => "Anime4K Restore".to_owned(),
        WgpuUpscaleMethod::Cunny4x12Soft => "CuNNy 4x12".to_owned(),
        _ => abbreviate(method.label(), 14),
    }
}

fn abbreviate(label: &str, max_chars: usize) -> String {
    if label.chars().count() <= max_chars {
        return label.to_owned();
    }
    let kept = max_chars.saturating_sub(3);
    let mut text = label.chars().take(kept).collect::<String>();
    text.push_str("...");
    text
}

#[cfg(test)]
mod tests {
    use super::{
        cpu_filter_candidates, top_bar_scaler_summary, top_bar_scaler_tooltip, unique_candidates,
        wgpu_upscale_candidates,
    };
    use crate::app::viewer::{CurrentViewState, PrepareScaleState, WgpuScaleState};
    use crate::app::KernelChoice;
    use crate::core::i18n::{I18n, ResolvedLanguage};
    use crate::core::state::{
        AppSettings, CpuScaleFilter, RendererMode, WgpuDownscaleMethod, WgpuUpscaleMethod,
    };
    use crate::core::worker::{DecodeBackend, PreparedTargetIntent};

    #[test]
    fn quick_candidates_deduplicate_and_append_current() {
        let candidates = unique_candidates(
            [CpuScaleFilter::Nearest, CpuScaleFilter::Nearest],
            CpuScaleFilter::Lanczos3,
        );

        assert_eq!(
            candidates,
            vec![CpuScaleFilter::Nearest, CpuScaleFilter::Lanczos3]
        );
    }

    #[test]
    fn cpu_candidates_include_current_even_when_configured_empty() {
        assert_eq!(
            cpu_filter_candidates(&[], CpuScaleFilter::CatmullRom),
            vec![CpuScaleFilter::CatmullRom]
        );
    }

    #[test]
    fn scaler_summary_uses_current_view_state() {
        let i18n = I18n::resolved(ResolvedLanguage::EnUs);
        let state = test_view_state(
            PrepareScaleState::CpuDownscale(CpuScaleFilter::Hamming),
            WgpuScaleState::Downscale(WgpuDownscaleMethod::PyramidLanczos3),
        );

        // The fixed display downscaler shows as plain "Downscale" on the chip
        // (the technical name lives in the tooltip).
        assert_eq!(
            top_bar_scaler_summary(Some(&state), i18n),
            "Hamming | Downscale"
        );
    }

    #[test]
    fn scaler_summary_names_the_upscaler_and_its_stand_in() {
        let i18n = I18n::resolved(ResolvedLanguage::EnUs);

        let plain = test_view_state(
            PrepareScaleState::Native,
            WgpuScaleState::Upscale {
                method: WgpuUpscaleMethod::Cunny4x12Soft,
                substituted_below: None,
            },
        );
        assert_eq!(top_bar_scaler_summary(Some(&plain), i18n), "CuNNy 4x12");

        // FSR standing in for the chosen model says so.
        let substituted = test_view_state(
            PrepareScaleState::Native,
            WgpuScaleState::Upscale {
                method: WgpuUpscaleMethod::WgslFsr1EasuRcas,
                substituted_below: Some(1.10),
            },
        );
        assert_eq!(
            top_bar_scaler_summary(Some(&substituted), i18n),
            "FSR·<1.10x"
        );
    }

    #[test]
    fn scaler_summary_names_fast_prepare_backend() {
        let i18n = I18n::resolved(ResolvedLanguage::EnUs);
        let state = test_view_state(
            PrepareScaleState::FastSampledScaledDownscale(DecodeBackend::PngSampled),
            WgpuScaleState::Inactive,
        );

        assert_eq!(top_bar_scaler_summary(Some(&state), i18n), "PNG sampled");
    }

    #[test]
    fn scaler_summary_falls_back_to_plain_label_when_current_state_is_unknown() {
        let i18n = I18n::resolved(ResolvedLanguage::EnUs);

        assert_eq!(top_bar_scaler_summary(None, i18n), "Scale");
    }

    #[test]
    fn native_prepare_with_glow_kernel_shows_the_filter_label() {
        let i18n = I18n::resolved(ResolvedLanguage::EnUs);
        // Native prepare + a Glow draw-time kernel: the chip names the kernel
        // instead of claiming the original size.
        let mut state = test_view_state(PrepareScaleState::Native, WgpuScaleState::Inactive);
        state.glow_kernel = Some(KernelChoice::CatmullRom);
        assert_eq!(top_bar_scaler_summary(Some(&state), i18n), "CatmullRom");

        // A real CPU prepare-upscale label is not shadowed by the kernel field.
        let mut cpu = test_view_state(
            PrepareScaleState::CpuUpscale(CpuScaleFilter::Lanczos3),
            WgpuScaleState::Inactive,
        );
        cpu.glow_kernel = Some(KernelChoice::Lanczos3);
        assert_eq!(top_bar_scaler_summary(Some(&cpu), i18n), "Lanczos3");
    }

    #[test]
    fn wgpu_inactive_summary_does_not_imply_gpu_scaler_is_active() {
        let i18n = I18n::resolved(ResolvedLanguage::EnUs);
        let state = test_view_state(PrepareScaleState::Native, WgpuScaleState::Inactive);

        assert_eq!(top_bar_scaler_summary(Some(&state), i18n), "No filter");
    }

    #[test]
    fn a_page_at_its_own_size_is_described_in_the_ui_language() {
        let i18n = I18n::resolved(ResolvedLanguage::KoKr);
        let state = test_view_state(PrepareScaleState::Native, WgpuScaleState::Native);

        assert_eq!(top_bar_scaler_summary(Some(&state), i18n), "필터 없음");
        assert_eq!(
            top_bar_scaler_tooltip(Some(&state), i18n),
            "현재 준비: 크기 그대로"
        );
    }

    #[test]
    fn the_menu_always_offers_to_turn_the_upscaler_off() {
        use WgpuUpscaleMethod as M;
        let configured = [M::Recommended, M::None, M::WgslBilinear];
        let expected = [M::Recommended, M::WgslBilinear, M::None];
        for current in expected {
            assert_eq!(wgpu_upscale_candidates(&configured, current), expected);
        }
    }

    #[test]
    fn upscale_status_badge_distinguishes_upscale_downscale_and_neutral_states() {
        use super::{resolve_upscale_status_badge, UpscaleBadgeKind};
        use crate::core::state::FitMode;

        let i18n = I18n::resolved(ResolvedLanguage::EnUs);
        let mut settings = AppSettings {
            renderer_mode: RendererMode::Wgpu,
            ..AppSettings::default()
        };

        let unknown = resolve_upscale_status_badge(None, &settings, FitMode::FitPage, false, i18n);
        assert_eq!(unknown.kind, UpscaleBadgeKind::Unknown);

        let active_view = test_view_state(
            PrepareScaleState::Native,
            WgpuScaleState::Upscale {
                method: WgpuUpscaleMethod::WgslAnime4kV32CnnX2M,
                substituted_below: None,
            },
        );
        let active = resolve_upscale_status_badge(
            Some(&active_view),
            &settings,
            FitMode::FitPage,
            false,
            i18n,
        );
        assert_eq!(active.kind, UpscaleBadgeKind::GpuUpscale);
        // Chip stays concise with no verbose prefix.
        assert_eq!(active.chip_text, "Anime4K M");
        assert!(active.status_line.contains("GPU upscale active"));
        assert!(active.status_line.contains("Anime4K M"));

        let downscale_view = test_view_state(
            PrepareScaleState::Native,
            WgpuScaleState::Downscale(WgpuDownscaleMethod::PyramidLanczos3),
        );
        let downscale = resolve_upscale_status_badge(
            Some(&downscale_view),
            &settings,
            FitMode::FitPage,
            false,
            i18n,
        );
        assert_eq!(downscale.kind, UpscaleBadgeKind::GpuDownscale);
        assert_eq!(downscale.chip_text, "Downscale");
        assert!(downscale.status_line.contains("GPU quality downscale active"));
        assert!(downscale.status_line.contains("Lanczos3"));

        let native_view = test_view_state(PrepareScaleState::Native, WgpuScaleState::Native);
        let native = resolve_upscale_status_badge(
            Some(&native_view),
            &settings,
            FitMode::FitPage,
            false,
            i18n,
        );
        assert_eq!(native.kind, UpscaleBadgeKind::Neutral);
        assert_eq!(native.chip_text, "No filter");
        assert!(native.status_line.contains("1:1 native"));

        let inspection = resolve_upscale_status_badge(
            Some(&native_view),
            &settings,
            FitMode::Original,
            false,
            i18n,
        );
        assert_eq!(inspection.kind, UpscaleBadgeKind::Neutral);
        assert!(inspection.status_line.contains("Original / Manual"));

        // With the upscaler off the CPU enlarges the page. That is what the badge
        // says, also when the GPU trims the result to the window.
        for wgpu_scale in [
            WgpuScaleState::Native,
            WgpuScaleState::FitsCpuEnlargement(WgpuDownscaleMethod::PyramidLanczos3),
        ] {
            let view = test_view_state(
                PrepareScaleState::CpuUpscale(CpuScaleFilter::CatmullRom),
                wgpu_scale,
            );
            let badge =
                resolve_upscale_status_badge(Some(&view), &settings, FitMode::FitPage, false, i18n);
            assert_eq!(badge.kind, UpscaleBadgeKind::Neutral);
            assert_eq!(badge.chip_text, "CatmullRom");
            assert!(badge.status_line.contains("CPU enlargement active"));
        }

        // An SR model whose output exceeds the texture limit is drawn with basic
        // interpolation: the badge must not claim the model is active.
        let skipped_view = test_view_state(
            PrepareScaleState::Native,
            WgpuScaleState::SrExceedsTextureLimit {
                method: WgpuUpscaleMethod::Cunny4x12Soft,
            },
        );
        let skipped = resolve_upscale_status_badge(
            Some(&skipped_view),
            &settings,
            FitMode::FitWidth,
            false,
            i18n,
        );
        assert_eq!(skipped.kind, UpscaleBadgeKind::Neutral);
        assert_eq!(skipped.chip_text, "Bilinear");
        assert!(skipped.status_line.contains("texture limit"));
        assert!(!skipped.status_line.contains("GPU upscale active"));

        settings.renderer_mode = RendererMode::LowMemoryGlow;
        let wgpu_off = resolve_upscale_status_badge(
            Some(&active_view),
            &settings,
            FitMode::FitPage,
            false,
            i18n,
        );
        assert_eq!(wgpu_off.kind, UpscaleBadgeKind::Neutral);
        assert!(wgpu_off.status_line.contains("GPU scaling off"));
    }

    fn test_view_state(
        prepare_scale: PrepareScaleState,
        wgpu_scale: WgpuScaleState,
    ) -> CurrentViewState {
        CurrentViewState {
            page_index: 0,
            decode_backend: DecodeBackend::ImageCrate,
            prepare_scale,
            wgpu_scale,
            glow_kernel: None,
            deband: crate::core::deband::ResolvedDeband::Off,
            target_intent: PreparedTargetIntent::NormalNavigation,
        }
    }
}
