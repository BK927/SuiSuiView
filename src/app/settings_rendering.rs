use super::fast_start::{self, FastStartReportAction};
use super::settings::{checkbox_with_help, grid_label_with_help, setting_group};
use super::ui::theme;
use crate::core::deband::DebandStrength;
use crate::core::i18n::I18n;
use crate::core::state::{AppSettings, CpuScaleFilter, RendererMode};
use egui::{self, RichText};

// established call surface; a params struct would be pure boilerplate
#[allow(clippy::too_many_arguments)]
pub(in crate::app) fn show_rendering_settings(
    ui: &mut egui::Ui,
    draft: &mut AppSettings,
    pending_gpu_acceleration: &mut Option<bool>,
    fast_start_failure_notice: Option<&crate::core::state::FastStartFailureNotice>,
    fast_start_action: &mut Option<FastStartReportAction>,
    changed: &mut bool,
    i18n: I18n,
) {
    let mut gpu_enabled = matches!(draft.renderer_mode, RendererMode::Wgpu);

    // [렌더러·GPU 가속] — GPU acceleration toggle, split out of the scaling group.
    // The restart-confirm dialog machinery lives in settings.rs and is untouched.
    setting_group(
        ui,
        &i18n.text("settings.rendering.renderer.title"),
        &i18n.text("settings.rendering.renderer.desc"),
        |ui| {
            theme::control_grid(ui, "settings_gpu_toggle_grid", 2, [14.0, 8.0], |ui| {
                let gpu_help = i18n.text("settings.rendering.gpu.help");
                grid_label_with_help(ui, &i18n.text("settings.rendering.gpu"), &gpu_help);
                let gpu_changed = ui
                    .checkbox(&mut gpu_enabled, "")
                    .on_hover_text(gpu_help)
                    .changed();
                if gpu_changed {
                    *pending_gpu_acceleration = Some(gpu_enabled);
                    ui.ctx().request_repaint();
                    gpu_enabled = matches!(draft.renderer_mode, RendererMode::Wgpu);
                }
                ui.end_row();
            });
            fast_start::show_settings_status(
                ui,
                fast_start_failure_notice,
                fast_start_action,
                i18n,
            );
        },
    );

    ui.add_space(8.0);
    // [스케일링] — CPU/GPU scaling controls (the rest of the former upscaler group).
    setting_group(
        ui,
        &i18n.text("settings.rendering.upscaler.title"),
        &i18n.text("settings.rendering.upscaler.desc"),
        |ui| {
            theme::control_grid(ui, "settings_scaler_grid", 2, [14.0, 8.0], |ui| {
                let fast_decode_help =
                    i18n.text("settings.rendering.fast_sampled_scaled_decode.help");
                grid_label_with_help(
                    ui,
                    &i18n.text("settings.rendering.fast_sampled_scaled_decode"),
                    &fast_decode_help,
                );
                *changed |= ui
                    .checkbox(&mut draft.fast_sampled_scaled_decode, "")
                    .on_hover_text(fast_decode_help)
                    .changed();
                ui.end_row();

                grid_label_with_help(
                    ui,
                    &i18n.text("settings.rendering.cpu_upscale_filter"),
                    &i18n.text("settings.rendering.cpu_upscale_filter.help"),
                );
                egui::ComboBox::from_id_salt("cpu_upscale_filter")
                    .selected_text(draft.cpu_upscale_filter.label())
                    .show_ui(ui, |ui| {
                        for filter in CpuScaleFilter::ALL {
                            *changed |= ui
                                .selectable_value(
                                    &mut draft.cpu_upscale_filter,
                                    filter,
                                    filter.label(),
                                )
                                .changed();
                        }
                    });
                ui.end_row();
            });

            ui.add_space(10.0);
            ui.separator();
            ui.add_space(10.0);

            theme::control_grid(ui, "settings_gpu_upscaler_grid", 2, [14.0, 8.0], |ui| {
                grid_label_with_help(
                    ui,
                    &i18n.text("settings.rendering.gpu_upscaler"),
                    &i18n.text("settings.rendering.gpu_upscaler.help"),
                );
                let mut selected_upscaler = draft.wgpu_upscale_method;
                let mut selected_upscaler_changed = false;
                let upscaler_response = ui
                    .add_enabled_ui(gpu_enabled, |ui| {
                        egui::ComboBox::from_id_salt("wgpu_upscale_method")
                            .selected_text(selected_upscaler.settings_label_i18n(i18n))
                            // Its tabs are inside the list; choosing closes it.
                            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                            .show_ui(ui, |ui| {
                                selected_upscaler_changed |=
                                    super::scaler_catalog::show(ui, &mut selected_upscaler, i18n);
                            });
                    })
                    .response;
                if gpu_enabled {
                    upscaler_response
                        .on_hover_text(i18n.text("settings.rendering.gpu_upscaler.help"));
                } else {
                    upscaler_response.on_disabled_hover_text(
                        i18n.text("settings.rendering.gpu_upscaler.disabled"),
                    );
                }
                if selected_upscaler_changed {
                    draft.wgpu_upscale_method = selected_upscaler;
                    *changed = true;
                }
                ui.end_row();

                grid_label_with_help(
                    ui,
                    &i18n.text("settings.rendering.fixed_2x_min_scale"),
                    &i18n.text("settings.rendering.fixed_2x_min_scale.help"),
                );
                ui.add_enabled_ui(gpu_enabled, |ui| {
                    *changed |= ui
                        .add(
                            egui::DragValue::new(&mut draft.fixed_2x_sr_min_scale_pct)
                                .range(100..=200)
                                .speed(1)
                                .suffix("%"),
                        )
                        .changed();
                });
                ui.end_row();

                let deband_help = i18n.text("settings.rendering.deband.help");
                grid_label_with_help(ui, &i18n.text("settings.rendering.deband"), &deband_help);
                let deband_response = ui
                    .add_enabled_ui(gpu_enabled, |ui| {
                        egui::ComboBox::from_id_salt("deband_strength")
                            .selected_text(draft.deband.label_i18n(i18n))
                            .show_ui(ui, |ui| {
                                for level in DebandStrength::ALL {
                                    *changed |= ui
                                        .selectable_value(
                                            &mut draft.deband,
                                            level,
                                            level.label_i18n(i18n),
                                        )
                                        .changed();
                                }
                            });
                    })
                    .response;
                if gpu_enabled {
                    deband_response.on_hover_text(deband_help);
                } else {
                    deband_response.on_disabled_hover_text(
                        i18n.text("settings.rendering.gpu_upscaler.disabled"),
                    );
                }
                ui.end_row();

                let linear_help = i18n.text("settings.rendering.linear_downscale.help");
                grid_label_with_help(
                    ui,
                    &i18n.text("settings.rendering.linear_downscale"),
                    &linear_help,
                );
                let linear_response = ui
                    .add_enabled_ui(gpu_enabled, |ui| {
                        *changed |= ui.checkbox(&mut draft.linear_light_downscale, "").changed();
                    })
                    .response;
                if gpu_enabled {
                    linear_response.on_hover_text(linear_help);
                } else {
                    linear_response.on_disabled_hover_text(
                        i18n.text("settings.rendering.gpu_upscaler.disabled"),
                    );
                }
                ui.end_row();
            });
            ui.add_space(4.0);
            ui.label(
                RichText::new(i18n.text("settings.rendering.gpu_off_note"))
                    .size(12.0)
                    .color(theme::TEXT_MUTED),
            );
        },
    );

    ui.add_space(8.0);
    setting_group(
        ui,
        &i18n.text("settings.rendering.image_info.title"),
        &i18n.text("settings.rendering.image_info.desc"),
        |ui| {
            *changed |= checkbox_with_help(
                ui,
                &mut draft.apply_exif_orientation,
                &i18n.text("settings.rendering.exif_orientation"),
                &i18n.text("settings.rendering.exif_orientation.help"),
            );
            *changed |= checkbox_with_help(
                ui,
                &mut draft.apply_embedded_icc,
                &i18n.text("settings.rendering.icc"),
                &i18n.text("settings.rendering.icc.help"),
            );
            if draft.apply_embedded_icc {
                ui.add_space(4.0);
                ui.label(
                    RichText::new(i18n.text("settings.rendering.icc.note"))
                        .size(12.0)
                        .color(theme::TEXT_MUTED),
                );
            }
        },
    );
}

#[cfg(test)]
mod tests {
    use crate::app::settings::SettingsSection;
    use crate::app::test_app::temp_test_dir;
    use crate::app::test_screen::Screen;
    use crate::core::state::WgpuUpscaleMethod;

    #[test]
    fn the_upscaler_list_stays_open_until_something_is_chosen() {
        let mut screen = Screen::new(&temp_test_dir("upscaler-list"));
        screen.app.settings_open = true;
        screen.app.settings_section = SettingsSection::Rendering;
        screen.settle();
        let chosen = WgpuUpscaleMethod::Recommended.settings_label_i18n(screen.app.i18n());
        let other = WgpuUpscaleMethod::WgslFsr1EasuRcas.settings_label_i18n(screen.app.i18n());
        assert!(!screen.shows("Experimental"), "closed at first");
        screen.click(&chosen);
        screen.click("All");
        assert!(
            screen.shows("Experimental"),
            "the tab must not close the list"
        );
        screen.click(&other);
        assert_eq!(
            screen.app.settings.wgpu_upscale_method,
            WgpuUpscaleMethod::WgslFsr1EasuRcas
        );
        assert!(!screen.shows("Experimental"), "choosing closes it");
    }
}
