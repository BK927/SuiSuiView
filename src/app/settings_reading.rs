use super::settings::{checkbox_with_help, grid_label_with_help, setting_group};
use super::ui::theme;
use super::SuiSuiViewApp;
use crate::core::i18n::I18n;
use crate::core::state::{
    AppSettings, EdgePageAction, LargeImageAnchor, PageTransitionStyle, WheelMode,
    SLIDESHOW_INTERVAL_SECS_MAX, SLIDESHOW_INTERVAL_SECS_MIN, STRIP_DRAG_SCROLL_PCT_MAX,
    STRIP_DRAG_SCROLL_PCT_MIN, STRIP_WHEEL_SCROLL_PCT_MAX, STRIP_WHEEL_SCROLL_PCT_MIN,
};

impl SuiSuiViewApp {
    pub(in crate::app) fn show_reading_settings(
        &mut self,
        ui: &mut egui::Ui,
        draft: &mut AppSettings,
        changed: &mut bool,
        i18n: I18n,
    ) {
        setting_group(
            ui,
            &i18n.text("settings.reading.turning.title"),
            &i18n.text("settings.reading.turning.desc"),
            |ui| {
                theme::control_grid(ui, "settings_reading_turning_grid", 2, [14.0, 8.0], |ui| {
                    // Wheel navigation mode moved here from the Mouse section;
                    // the i18n key stays settings.mouse.wheel_mode by design.
                    grid_label_with_help(
                        ui,
                        &i18n.text("settings.mouse.wheel_mode"),
                        &i18n.text("settings.mouse.wheel_mode.help"),
                    );
                    egui::ComboBox::from_id_salt("wheel_mode")
                        .selected_text(draft.wheel_mode.label_i18n(i18n))
                        .show_ui(ui, |ui| {
                            for mode in WheelMode::ALL {
                                *changed |= ui
                                    .selectable_value(
                                        &mut draft.wheel_mode,
                                        mode,
                                        mode.label_i18n(i18n),
                                    )
                                    .changed();
                            }
                        });
                    ui.end_row();

                    // Large-image anchor moved here from the Mouse section;
                    // the i18n key stays settings.mouse.large_anchor by design.
                    grid_label_with_help(
                        ui,
                        &i18n.text("settings.mouse.large_anchor"),
                        &i18n.text("settings.mouse.large_anchor.help"),
                    );
                    egui::ComboBox::from_id_salt("large_image_anchor")
                        .selected_text(draft.large_image_anchor.label_i18n(i18n))
                        .show_ui(ui, |ui| {
                            for anchor in LargeImageAnchor::ALL {
                                *changed |= ui
                                    .selectable_value(
                                        &mut draft.large_image_anchor,
                                        anchor,
                                        anchor.label_i18n(i18n),
                                    )
                                    .changed();
                            }
                        });
                    ui.end_row();

                    // Page transition effect moved here from Rendering;
                    // the i18n key stays settings.rendering.transition by design.
                    grid_label_with_help(
                        ui,
                        &i18n.text("settings.rendering.transition"),
                        &i18n.text("settings.rendering.transition.help"),
                    );
                    let mut transition_style = draft.effective_page_transition_style();
                    egui::ComboBox::from_id_salt("page_transition_style")
                        .selected_text(transition_style.label_i18n(i18n))
                        .show_ui(ui, |ui| {
                            for style in PageTransitionStyle::ALL {
                                *changed |= ui
                                    .selectable_value(
                                        &mut transition_style,
                                        style,
                                        style.label_i18n(i18n),
                                    )
                                    .changed();
                            }
                        });
                    draft.set_page_transition_style(transition_style);
                    ui.end_row();
                });
            },
        );

        ui.add_space(8.0);
        // Page-edge behavior moved here from General; the group keeps its
        // settings.general.edge.* i18n keys by design.
        setting_group(
            ui,
            &i18n.text("settings.general.edge.title"),
            &i18n.text("settings.general.edge.desc"),
            |ui| {
                theme::control_grid(ui, "settings_edge_page_grid", 2, [14.0, 8.0], |ui| {
                    grid_label_with_help(
                        ui,
                        &i18n.text("settings.general.edge.image"),
                        &i18n.text("settings.general.edge.image.help"),
                    );
                    egui::ComboBox::from_id_salt("image_edge_page_action")
                        .selected_text(draft.image_edge_page_action.label_i18n(i18n))
                        .show_ui(ui, |ui| {
                            for action in EdgePageAction::ALL {
                                *changed |= ui
                                    .selectable_value(
                                        &mut draft.image_edge_page_action,
                                        action,
                                        action.label_i18n(i18n),
                                    )
                                    .changed();
                            }
                        });
                    ui.end_row();

                    grid_label_with_help(
                        ui,
                        &i18n.text("settings.general.edge.archive"),
                        &i18n.text("settings.general.edge.archive.help"),
                    );
                    egui::ComboBox::from_id_salt("archive_edge_page_action")
                        .selected_text(draft.archive_edge_page_action.label_i18n(i18n))
                        .show_ui(ui, |ui| {
                            for action in EdgePageAction::ALL {
                                *changed |= ui
                                    .selectable_value(
                                        &mut draft.archive_edge_page_action,
                                        action,
                                        action.label_i18n(i18n),
                                    )
                                    .changed();
                            }
                        });
                    ui.end_row();
                });
            },
        );

        ui.add_space(8.0);
        setting_group(
            ui,
            &i18n.text("settings.reading.slideshow.title"),
            &i18n.text("settings.reading.slideshow.desc"),
            |ui| {
                theme::control_grid(ui, "settings_slideshow_grid", 2, [14.0, 8.0], |ui| {
                    grid_label_with_help(
                        ui,
                        &i18n.text("settings.reading.slideshow.interval"),
                        &i18n.text("settings.reading.slideshow.interval.help"),
                    );
                    *changed |= ui
                        .add(
                            egui::DragValue::new(&mut draft.slideshow_interval_secs)
                                .range(SLIDESHOW_INTERVAL_SECS_MIN..=SLIDESHOW_INTERVAL_SECS_MAX)
                                .speed(0.2)
                                .suffix(i18n.text("settings.reading.slideshow.seconds_suffix")),
                        )
                        .changed();
                    ui.end_row();
                });
            },
        );

        ui.add_space(8.0);
        // Vertical-strip scroll amounts + cut stepping, absorbed from the former
        // Vertical Scroll section. Item-level i18n keys stay settings.mouse.strip_*
        // by design.
        setting_group(
            ui,
            &i18n.text("settings.reading.vertical_scroll.title"),
            &i18n.text("settings.reading.vertical_scroll.desc"),
            |ui| {
                theme::control_grid(ui, "settings_vertical_scroll_grid", 2, [14.0, 8.0], |ui| {
                    grid_label_with_help(
                        ui,
                        &i18n.text("settings.mouse.strip_wheel"),
                        &i18n.text("settings.mouse.strip_wheel.help"),
                    );
                    *changed |= ui
                        .add(
                            egui::DragValue::new(&mut draft.strip_wheel_scroll_pct)
                                .range(STRIP_WHEEL_SCROLL_PCT_MIN..=STRIP_WHEEL_SCROLL_PCT_MAX)
                                .speed(10)
                                .suffix("%"),
                        )
                        .changed();
                    ui.end_row();

                    grid_label_with_help(
                        ui,
                        &i18n.text("settings.mouse.strip_drag"),
                        &i18n.text("settings.mouse.strip_drag.help"),
                    );
                    *changed |= ui
                        .add(
                            egui::DragValue::new(&mut draft.strip_drag_scroll_pct)
                                .range(STRIP_DRAG_SCROLL_PCT_MIN..=STRIP_DRAG_SCROLL_PCT_MAX)
                                .speed(5)
                                .suffix("%"),
                        )
                        .changed();
                    ui.end_row();
                });
                ui.add_space(8.0);
                *changed |= checkbox_with_help(
                    ui,
                    &mut draft.strip_panel_snap,
                    &i18n.text("settings.mouse.strip_panel_snap"),
                    &i18n.text("settings.mouse.strip_panel_snap.help"),
                );
            },
        );

        ui.add_space(8.0);
        // Resume group: the former Bookmarks resume + archive controls, plus
        // remember_zoom relocated from the View viewer group. Item-level i18n
        // keys (settings.bookmarks.* / settings.view.remember_zoom) stay as-is.
        setting_group(
            ui,
            &i18n.text("settings.reading.resume.title"),
            &i18n.text("settings.reading.resume.desc"),
            |ui| {
                *changed |= checkbox_with_help(
                    ui,
                    &mut draft.auto_save_reading_position,
                    &i18n.text("settings.bookmarks.auto_save"),
                    &i18n.text("settings.bookmarks.auto_save.help"),
                );
                *changed |= checkbox_with_help(
                    ui,
                    &mut draft.resume_by_file_identity,
                    &i18n.text("settings.bookmarks.file_identity"),
                    &i18n.text("settings.bookmarks.file_identity.help"),
                );
                *changed |= checkbox_with_help(
                    ui,
                    &mut draft.continue_replaced_archive,
                    &i18n.text("settings.bookmarks.replaced_archive"),
                    &i18n.text("settings.bookmarks.replaced_archive.help"),
                );
                *changed |= checkbox_with_help(
                    ui,
                    &mut draft.remember_archive_page_name,
                    &i18n.text("settings.bookmarks.archive_page_name"),
                    &i18n.text("settings.bookmarks.archive_page_name.help"),
                );
                *changed |= checkbox_with_help(
                    ui,
                    &mut draft.remember_zoom_per_book,
                    &i18n.text("settings.view.remember_zoom"),
                    &i18n.text("settings.view.remember_zoom.help"),
                );
                if ui
                    .button(i18n.text("settings.bookmarks.clear_archive"))
                    .clicked()
                {
                    match self.store.clear_archive_page_names() {
                        Ok(cleared) => self.notify(i18n.with_vars(
                            "settings.bookmarks.clear_archive.status",
                            &[("count", cleared.to_string())],
                        )),
                        Err(error) => self.notify_state_save_failed(&error),
                    }
                }
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use crate::app::test_screen::Screen;
    use egui::{Event, Pos2, Rect, Shape};

    /// The status bar is hidden by default, so a text there is no answer.
    #[test]
    fn forgetting_archive_paths_is_confirmed_in_a_notice() {
        let dir = std::env::temp_dir().join(format!("suisuiview-forget-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut screen = Screen::new(&dir);
        let app = &mut screen.app;
        let i18n = app.i18n();
        let label = i18n.text("settings.bookmarks.clear_archive");
        // Tall enough to show the page whole, which the window has to scroll.
        let ctx = egui::Context::default();
        crate::app::platform::install_app_fonts(&ctx);
        let size = egui::vec2(900.0, 4000.0);
        let mut button = Pos2::ZERO;
        for step in 0..5 {
            let click = |pressed| Event::PointerButton {
                pos: button,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            let events = match step {
                2 => vec![Event::PointerMoved(button)],
                3 => vec![click(true)],
                4 => vec![click(false)],
                _ => Vec::new(),
            };
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
                events,
                ..Default::default()
            };
            let output = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let mut draft = app.settings.clone();
                    app.show_reading_settings(ui, &mut draft, &mut false, i18n);
                });
            });
            for clipped in &output.shapes {
                if let Shape::Text(text) = &clipped.shape {
                    if text.galley.text() == label {
                        button = text.visual_bounding_rect().center();
                    }
                }
            }
        }

        let done = "settings.bookmarks.clear_archive.status";
        assert_eq!(
            app.toast,
            i18n.with_vars(done, &[("count", "0".to_owned())])
        );
        drop(screen);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
