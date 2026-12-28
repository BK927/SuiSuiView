use super::commands::shortcut_from_input_event;
use super::settings::setting_group;
use super::ui::{dialog, icons, theme};
use super::SuiSuiViewApp;
use crate::core::i18n::I18n;
use crate::core::state::{
    default_key_bindings, default_mouse_bindings, AppSettings, CommandId, KeyBinding, KeyShortcut,
    MouseBinding, MouseGesture,
};
use egui::{self, RichText};

/// The change button and the menu button beside it.
const SHORTCUT_ACTION_WIDTH: f32 = 132.0;
const SHORTCUT_COLUMN_GAP: f32 = 16.0;
const SHORTCUT_MIN_KEY_WIDTH: f32 = 96.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::app) struct ShortcutCapture {
    command: CommandId,
    replace_index: Option<usize>,
    /// The last key pressed is one no shortcut can have.
    rejected: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::app) struct ShortcutConflict {
    command: CommandId,
    shortcut: KeyShortcut,
    existing_command: CommandId,
    existing_index: usize,
    replace_index: Option<usize>,
}

impl SuiSuiViewApp {
    pub(in crate::app) fn show_keyboard_settings(
        &mut self,
        ctx: &egui::Context,
        ui: &mut egui::Ui,
        draft: &mut AppSettings,
        changed: &mut bool,
        i18n: I18n,
    ) {
        self.handle_shortcut_capture(ctx, draft, changed);
        self.show_shortcut_conflict(ui, draft, changed, i18n);

        setting_group(
            ui,
            &i18n.text("settings.keyboard.title"),
            &i18n.text("settings.keyboard.desc"),
            |ui| {
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .button(i18n.text("settings.keyboard.reset_all"))
                        .clicked()
                    {
                        draft.key_bindings = default_key_bindings();
                        self.shortcut_capture = None;
                        self.shortcut_conflict = None;
                        *changed = true;
                    }
                });
                ui.add_space(8.0);
                self.shortcut_binding_table(ui, draft, changed, i18n);
            },
        );
        self.show_shortcut_capture_dialog(ctx, draft, i18n);
    }

    fn shortcut_binding_table(
        &mut self,
        ui: &mut egui::Ui,
        draft: &mut AppSettings,
        changed: &mut bool,
        i18n: I18n,
    ) {
        dialog::setting_card(ui, |ui| {
            keyboard_table_header(ui, i18n);
            for group in shortcut_groups() {
                self.shortcut_group_table(ui, draft, changed, group, i18n);
            }
        });
    }

    fn shortcut_group_table(
        &mut self,
        ui: &mut egui::Ui,
        draft: &mut AppSettings,
        changed: &mut bool,
        group: ShortcutGroup,
        i18n: I18n,
    ) {
        shortcut_group_header(ui, group, i18n);
        let expanded = self.shortcut_expanded_groups.contains(group.title_key);
        for command in group.visible_commands(expanded) {
            self.shortcut_command_row(ui, draft, changed, *command, i18n);
        }
        if group.hidden_count() > 0
            && shortcut_more_row(ui, group.hidden_count(), expanded, i18n).clicked()
        {
            if expanded {
                self.shortcut_expanded_groups.remove(group.title_key);
            } else {
                self.shortcut_expanded_groups.insert(group.title_key);
            }
        }
    }

    fn shortcut_command_row(
        &mut self,
        ui: &mut egui::Ui,
        draft: &mut AppSettings,
        changed: &mut bool,
        command: CommandId,
        i18n: I18n,
    ) {
        let indices = key_binding_indices(&draft.key_bindings, command);
        egui::Frame::new()
            .fill(theme::ROW_FILL)
            .stroke(egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(43, 47, 53)))
            .inner_margin(egui::Margin::symmetric(10, 4))
            .show(ui, |ui| {
                let (command_width, key_width, _) = shortcut_column_widths(ui.available_width());
                ui.horizontal(|ui| {
                    // Both texts wrap: a command with several keys used to lose
                    // all but the first ones behind the button.
                    shortcut_cell(
                        ui,
                        command_width,
                        RichText::new(command.label_i18n(i18n)).color(theme::TEXT_PRIMARY),
                    )
                    .on_hover_text(command.group_i18n(i18n));

                    shortcut_cell(
                        ui,
                        key_width,
                        RichText::new(command_shortcut_label(&draft.key_bindings, &indices))
                            .monospace()
                            .color(if indices.is_empty() {
                                theme::TEXT_MUTED
                            } else {
                                theme::TEXT_PRIMARY
                            }),
                    )
                    .on_hover_text(command_shortcut_hover(
                        &draft.key_bindings,
                        &indices,
                        i18n,
                    ));

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.menu_button("...", |ui| {
                            if ui
                                .button(i18n.text("settings.keyboard.add_shortcut"))
                                .clicked()
                            {
                                self.shortcut_capture = Some(ShortcutCapture {
                                    command,
                                    replace_index: None,
                                    rejected: false,
                                });
                                self.shortcut_conflict = None;
                                ui.close();
                            }
                            if ui.button(i18n.text("settings.keyboard.default")).clicked() {
                                reset_command_shortcuts(&mut draft.key_bindings, command);
                                self.shortcut_capture = None;
                                self.shortcut_conflict = None;
                                *changed = true;
                                ui.close();
                            }
                            let delete = ui
                                .add_enabled(
                                    !indices.is_empty(),
                                    egui::Button::new(i18n.text("settings.keyboard.delete")),
                                )
                                .on_disabled_hover_text(
                                    i18n.text("settings.keyboard.no_shortcuts"),
                                );
                            if delete.clicked() {
                                draft
                                    .key_bindings
                                    .retain(|binding| binding.command != command);
                                self.shortcut_capture = None;
                                self.shortcut_conflict = None;
                                *changed = true;
                                ui.close();
                            }
                        });
                        let replace_index = indices.first().copied();
                        let edit_label = if replace_index.is_some() {
                            i18n.text("settings.keyboard.change")
                        } else {
                            i18n.text("settings.keyboard.add")
                        };
                        if theme::compact_button(ui, edit_label).clicked() {
                            self.shortcut_capture = Some(ShortcutCapture {
                                command,
                                replace_index,
                                rejected: false,
                            });
                            self.shortcut_conflict = None;
                        }
                    });
                });
            });
    }

    fn handle_shortcut_capture(
        &mut self,
        ctx: &egui::Context,
        draft: &mut AppSettings,
        changed: &mut bool,
    ) {
        let Some(capture) = self.shortcut_capture else {
            return;
        };
        let (events, current_modifiers) =
            ctx.input(|input| (input.events.clone(), input.modifiers));
        for event in events {
            if let egui::Event::Key {
                key,
                pressed: true,
                modifiers,
                ..
            } = event
            {
                if key == egui::Key::Escape {
                    self.shortcut_capture = None;
                    return;
                }
                if matches!(key, egui::Key::Delete | egui::Key::Backspace)
                    && capture.replace_index.is_some()
                {
                    if let Some(index) = capture.replace_index {
                        if index < draft.key_bindings.len() {
                            draft.key_bindings.remove(index);
                            *changed = true;
                        }
                    }
                    self.shortcut_capture = None;
                    return;
                }
                let Some(shortcut) = shortcut_from_input_event(&event, modifiers) else {
                    self.shortcut_capture = Some(ShortcutCapture {
                        rejected: true,
                        ..capture
                    });
                    continue;
                };
                self.capture_shortcut(draft, changed, capture, shortcut);
                return;
            }
            if let Some(shortcut) = shortcut_from_input_event(&event, current_modifiers) {
                self.capture_shortcut(draft, changed, capture, shortcut);
                return;
            }
        }
    }

    fn show_shortcut_capture_dialog(
        &mut self,
        ctx: &egui::Context,
        draft: &AppSettings,
        i18n: I18n,
    ) {
        let Some(capture) = self.shortcut_capture else {
            return;
        };
        let indices = key_binding_indices(&draft.key_bindings, capture.command);
        let current = command_shortcut_label(&draft.key_bindings, &indices);
        let title = if capture.replace_index.is_some() {
            i18n.text("settings.keyboard.change_title")
        } else {
            i18n.text("settings.keyboard.add_title")
        };
        let help = if capture.replace_index.is_some() {
            i18n.text("settings.keyboard.change_help")
        } else {
            i18n.text("settings.keyboard.add_help")
        };
        let prompt = if capture.rejected {
            i18n.text("settings.keyboard.key_unusable")
        } else {
            i18n.text("settings.keyboard.press_key")
        };

        egui::Window::new(title)
            .id(egui::Id::new("shortcut_capture_dialog"))
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .fixed_size(egui::vec2(360.0, 170.0))
            .collapsible(false)
            .order(egui::Order::Foreground)
            .resizable(false)
            .show(ctx, |ui| {
                dialog::setting_card(ui, |ui| {
                    ui.vertical_centered(|ui| {
                        ui.label(
                            RichText::new(capture.command.label_i18n(i18n))
                                .size(18.0)
                                .strong()
                                .color(theme::TEXT_PRIMARY),
                        );
                        ui.add_space(4.0);
                        ui.label(RichText::new(prompt).size(14.0).color(theme::ACCENT));
                    });
                    ui.add_space(10.0);
                    ui.add_sized(
                        [ui.available_width(), 20.0],
                        egui::Label::new(
                            RichText::new(i18n.with_vars(
                                "settings.keyboard.current",
                                &[("shortcut", current.clone())],
                            ))
                            .monospace()
                            .color(theme::TEXT_MUTED),
                        )
                        .truncate(),
                    )
                    .on_hover_text(current);
                    ui.label(RichText::new(help).size(12.5).color(theme::TEXT_MUTED));
                    ui.add_space(8.0);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button(i18n.text("common.cancel")).clicked() {
                            self.shortcut_capture = None;
                        }
                    });
                });
            });
    }

    fn capture_shortcut(
        &mut self,
        draft: &mut AppSettings,
        changed: &mut bool,
        capture: ShortcutCapture,
        shortcut: KeyShortcut,
    ) {
        if let Some((index, existing)) = draft
            .key_bindings
            .iter()
            .enumerate()
            .find(|(index, binding)| {
                binding.shortcut == shortcut && Some(*index) != capture.replace_index
            })
            .map(|(index, binding)| (index, binding.command))
        {
            self.shortcut_conflict = Some(ShortcutConflict {
                command: capture.command,
                shortcut,
                existing_command: existing,
                existing_index: index,
                replace_index: capture.replace_index,
            });
            self.shortcut_capture = None;
            return;
        }

        set_shortcut_binding(
            &mut draft.key_bindings,
            capture.command,
            capture.replace_index,
            shortcut,
        );
        self.shortcut_capture = None;
        self.shortcut_conflict = None;
        *changed = true;
    }

    fn show_shortcut_conflict(
        &mut self,
        ui: &mut egui::Ui,
        draft: &mut AppSettings,
        changed: &mut bool,
        i18n: I18n,
    ) {
        let Some(conflict) = self.shortcut_conflict else {
            return;
        };
        dialog::setting_card(ui, |ui| {
            ui.label(
                RichText::new(i18n.with_vars(
                    "settings.keyboard.conflict",
                    &[
                        ("shortcut", conflict.shortcut.label()),
                        ("command", conflict.existing_command.label_i18n(i18n)),
                    ],
                ))
                .color(theme::TEXT_PRIMARY),
            );
            ui.horizontal(|ui| {
                if ui
                    .button(i18n.text("settings.keyboard.replace_conflict"))
                    .clicked()
                {
                    if conflict.existing_index < draft.key_bindings.len() {
                        draft.key_bindings.remove(conflict.existing_index);
                    }
                    let adjusted_replace_index = conflict.replace_index.map(|index| {
                        if conflict.existing_index < index {
                            index - 1
                        } else {
                            index
                        }
                    });
                    set_shortcut_binding(
                        &mut draft.key_bindings,
                        conflict.command,
                        adjusted_replace_index,
                        conflict.shortcut,
                    );
                    self.shortcut_conflict = None;
                    *changed = true;
                }
                if ui.button(i18n.text("common.cancel")).clicked() {
                    self.shortcut_conflict = None;
                }
            });
        });
        ui.add_space(8.0);
    }
}

pub(in crate::app) fn show_mouse_settings(
    ui: &mut egui::Ui,
    draft: &mut AppSettings,
    changed: &mut bool,
    i18n: I18n,
) {
    setting_group(
        ui,
        &i18n.text("settings.mouse.title"),
        &i18n.text("settings.mouse.desc"),
        |ui| {
            ui.horizontal_wrapped(|ui| {
                if ui.button(i18n.text("settings.mouse.reset_all")).clicked() {
                    draft.mouse_bindings = default_mouse_bindings();
                    *changed = true;
                }
            });
            ui.add_space(6.0);
            theme::control_grid(ui, "settings_mouse_binding_grid", 3, [12.0, 8.0], |ui| {
                for gesture in MouseGesture::ALL {
                    ui.label(gesture.label_i18n(i18n));
                    mouse_command_combo(ui, draft, changed, gesture, i18n);
                    let default = i18n.text("settings.mouse.default");
                    if theme::compact_button(ui, default).clicked() {
                        reset_mouse_gesture(&mut draft.mouse_bindings, gesture);
                        *changed = true;
                    }
                    ui.end_row();
                }
            });
        },
    );
}

#[derive(Debug, Clone, Copy)]
struct ShortcutGroup {
    title_key: &'static str,
    icon: char,
    commands: &'static [CommandId],
    preview_count: usize,
}

impl ShortcutGroup {
    fn visible_commands(self, expanded: bool) -> &'static [CommandId] {
        if expanded {
            self.commands
        } else {
            let count = self.preview_count.min(self.commands.len());
            &self.commands[..count]
        }
    }

    fn hidden_count(self) -> usize {
        self.commands.len().saturating_sub(self.preview_count)
    }
}

const FILE_SHORTCUTS: &[CommandId] = &[
    CommandId::OpenFile,
    CommandId::OpenFolder,
    CommandId::CloseBook,
    CommandId::Quit,
    CommandId::QuitFromEsc,
    CommandId::OpenExplorer,
    CommandId::OpenInExternalEditor,
    CommandId::Print,
    CommandId::CopyPath,
];

const VIEW_SHORTCUTS: &[CommandId] = &[
    CommandId::ToggleFullscreen,
    CommandId::ToggleMaximized,
    CommandId::Minimize,
    CommandId::ToggleAlwaysOnTop,
    CommandId::FitOriginal,
    CommandId::FitPage,
    CommandId::FitWidth,
    CommandId::FitHeight,
    CommandId::SetDoubleLeftToRight,
    CommandId::SetDoubleRightToLeft,
    CommandId::ToggleDouble,
    CommandId::ToggleVerticalStrip,
    CommandId::ToggleOverview,
    CommandId::ZoomIn,
    CommandId::ZoomOut,
    CommandId::ZoomFineIn,
    CommandId::ZoomFineOut,
];

const NAVIGATION_SHORTCUTS: &[CommandId] = &[
    CommandId::NextPage,
    CommandId::PreviousPage,
    CommandId::Home,
    CommandId::End,
    CommandId::MoveForward10,
    CommandId::MoveBackward10,
    CommandId::MoveForward100,
    CommandId::MoveBackward100,
    CommandId::ForceNextPage,
    CommandId::ForcePreviousPage,
    CommandId::RandomForward,
    CommandId::RandomBackward,
    CommandId::NextBook,
    CommandId::PreviousBook,
    CommandId::ToggleSlideshow,
];

const IMAGE_SHORTCUTS: &[CommandId] = &[
    CommandId::RotateClockwise,
    CommandId::RotateCounterClockwise,
    CommandId::Rotate0,
    CommandId::Rotate90,
    CommandId::Rotate180,
    CommandId::Rotate270,
    CommandId::FlipHorizontal,
    CommandId::FlipVertical,
    CommandId::ToggleInvert,
    CommandId::FilterNone,
    CommandId::FilterSmooth,
    CommandId::FilterSmoothSharpen,
    CommandId::ToggleGamma,
];

const ACTION_SHORTCUTS: &[CommandId] = &[
    CommandId::DeleteRecycle,
    CommandId::DeletePermanent,
    CommandId::CopyPageImage,
    CommandId::CopyDisplayImage,
    CommandId::ToggleCurrentPageBookmark,
    CommandId::ToggleBookmarkPopover,
    CommandId::OpenSettings,
    CommandId::OpenAbout,
];

fn shortcut_groups() -> [ShortcutGroup; 5] {
    [
        ShortcutGroup {
            title_key: "label.command.group.file",
            icon: icons::FOLDER_OPEN,
            commands: FILE_SHORTCUTS,
            preview_count: 4,
        },
        ShortcutGroup {
            title_key: "label.command.group.view",
            icon: icons::EYE,
            commands: VIEW_SHORTCUTS,
            preview_count: 3,
        },
        ShortcutGroup {
            title_key: "label.command.group.navigation",
            icon: icons::CHEVRON_RIGHT,
            commands: NAVIGATION_SHORTCUTS,
            preview_count: 3,
        },
        ShortcutGroup {
            title_key: "label.command.group.processing",
            icon: icons::WAND,
            commands: IMAGE_SHORTCUTS,
            preview_count: 4,
        },
        ShortcutGroup {
            title_key: "label.command.group.action",
            icon: icons::DOCUMENT,
            commands: ACTION_SHORTCUTS,
            preview_count: 4,
        },
    ]
}

fn keyboard_table_header(ui: &mut egui::Ui, i18n: I18n) {
    egui::Frame::new()
        .fill(egui::Color32::from_rgb(21, 25, 30))
        .stroke(egui::Stroke::new(1.0_f32, theme::SUBTLE_STROKE))
        .corner_radius(egui::CornerRadius::same(6))
        .inner_margin(egui::Margin::symmetric(14, 8))
        .show(ui, |ui| {
            let (command_width, key_width, _) = shortcut_column_widths(ui.available_width());
            ui.horizontal(|ui| {
                for (width, key) in [
                    (command_width, "settings.keyboard.command"),
                    (key_width, "settings.keyboard.current_shortcut"),
                ] {
                    shortcut_cell(
                        ui,
                        width,
                        RichText::new(i18n.text(key))
                            .strong()
                            .color(theme::TEXT_MUTED),
                    );
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        RichText::new(i18n.text("settings.keyboard.action"))
                            .strong()
                            .color(theme::TEXT_MUTED),
                    );
                });
            });
        });
}

/// One text of a table row: as wide as its column, as tall as it needs.
fn shortcut_cell(ui: &mut egui::Ui, width: f32, text: RichText) -> egui::Response {
    ui.allocate_ui_with_layout(
        egui::vec2(width, theme::CONTROL_HEIGHT),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.set_width(width);
            ui.add(egui::Label::new(text).wrap())
        },
    )
    .inner
}

fn shortcut_column_widths(total_width: f32) -> (f32, f32, f32) {
    let reserved = SHORTCUT_ACTION_WIDTH + SHORTCUT_COLUMN_GAP;
    let preferred_command = (total_width * 0.36).clamp(150.0, 260.0);
    let command_width = if total_width < preferred_command + reserved + SHORTCUT_MIN_KEY_WIDTH {
        (total_width - reserved - SHORTCUT_MIN_KEY_WIDTH).clamp(120.0, preferred_command)
    } else {
        preferred_command
    };
    let key_width = (total_width - command_width - reserved).max(SHORTCUT_MIN_KEY_WIDTH);
    (command_width, key_width, SHORTCUT_ACTION_WIDTH)
}

fn shortcut_group_header(ui: &mut egui::Ui, group: ShortcutGroup, i18n: I18n) {
    ui.add_space(8.0);
    egui::Frame::new()
        .fill(egui::Color32::from_rgb(17, 22, 27))
        .stroke(egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(39, 44, 50)))
        .inner_margin(egui::Margin::symmetric(14, 8))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(icons::icon(
                    group.icon,
                    icons::IconStyle::Regular,
                    18.0,
                    theme::SELECT_STROKE,
                ));
                ui.label(
                    RichText::new(i18n.text(group.title_key))
                        .size(16.0)
                        .strong()
                        .color(theme::TEXT_PRIMARY),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        RichText::new(group.commands.len().to_string())
                            .monospace()
                            .color(theme::TEXT_MUTED),
                    );
                });
            });
        });
}

fn shortcut_more_row(
    ui: &mut egui::Ui,
    count: usize,
    expanded: bool,
    i18n: I18n,
) -> egui::Response {
    let text = if expanded {
        i18n.text("settings.keyboard.collapse")
    } else {
        i18n.with_vars("settings.keyboard.more", &[("count", count.to_string())])
    };
    ui.add_sized(
        [ui.available_width(), 30.0],
        egui::Button::new(RichText::new(text).color(theme::TEXT_MUTED)).fill(theme::ROW_FILL),
    )
    .on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn set_shortcut_binding(
    bindings: &mut Vec<KeyBinding>,
    command: CommandId,
    replace_index: Option<usize>,
    shortcut: KeyShortcut,
) {
    if let Some(index) = replace_index {
        if let Some(binding) = bindings.get_mut(index) {
            binding.command = command;
            binding.shortcut = shortcut;
            return;
        }
    }

    bindings.push(KeyBinding { command, shortcut });
}

fn key_binding_indices(bindings: &[KeyBinding], command: CommandId) -> Vec<usize> {
    bindings
        .iter()
        .enumerate()
        .filter_map(|(index, binding)| (binding.command == command).then_some(index))
        .collect()
}

fn command_shortcut_label(bindings: &[KeyBinding], indices: &[usize]) -> String {
    if indices.is_empty() {
        return String::from("-");
    }
    indices
        .iter()
        .filter_map(|index| bindings.get(*index))
        .map(|binding| binding.shortcut.label())
        .collect::<Vec<_>>()
        .join(" / ")
}

fn command_shortcut_hover(bindings: &[KeyBinding], indices: &[usize], i18n: I18n) -> String {
    if indices.is_empty() {
        i18n.text("settings.keyboard.no_registered")
    } else {
        command_shortcut_label(bindings, indices)
    }
}

/// Restore `command`'s factory shortcuts, skipping any chord another command has
/// since taken. Without the skip the table can hold one chord twice, and
/// `collect_shortcut_commands` then dispatches both commands on a single press —
/// e.g. `N` toggling fullscreen and firing a delete at the same time. This is the
/// same guard `adopt_default_bindings_for_new_commands` applies.
fn reset_command_shortcuts(bindings: &mut Vec<KeyBinding>, command: CommandId) {
    bindings.retain(|binding| binding.command != command);
    for default in default_key_bindings()
        .into_iter()
        .filter(|binding| binding.command == command)
    {
        if bindings
            .iter()
            .any(|binding| binding.shortcut == default.shortcut)
        {
            continue;
        }
        bindings.push(default);
    }
}

fn mouse_command_combo(
    ui: &mut egui::Ui,
    draft: &mut AppSettings,
    changed: &mut bool,
    gesture: MouseGesture,
    i18n: I18n,
) {
    let current = draft
        .mouse_bindings
        .iter()
        .find(|binding| binding.gesture == gesture)
        .map(|binding| binding.command);
    let selected_text = current
        .map(|command| command.label_i18n(i18n))
        .unwrap_or_else(|| i18n.text("settings.mouse.no_action"));
    egui::ComboBox::from_id_salt(("mouse_gesture", gesture))
        .selected_text(selected_text)
        .width(220.0)
        .show_ui(ui, |ui| {
            if ui
                .selectable_label(current.is_none(), i18n.text("settings.mouse.no_action"))
                .clicked()
            {
                draft
                    .mouse_bindings
                    .retain(|binding| binding.gesture != gesture);
                *changed = true;
            }
            for command in CommandId::ALL {
                if ui
                    .selectable_label(current == Some(command), command.label_i18n(i18n))
                    .clicked()
                {
                    set_mouse_binding(&mut draft.mouse_bindings, gesture, command);
                    *changed = true;
                }
            }
        });
}

fn set_mouse_binding(bindings: &mut Vec<MouseBinding>, gesture: MouseGesture, command: CommandId) {
    if let Some(binding) = bindings
        .iter_mut()
        .find(|binding| binding.gesture == gesture)
    {
        binding.command = command;
    } else {
        bindings.push(MouseBinding { gesture, command });
    }
}

fn reset_mouse_gesture(bindings: &mut Vec<MouseBinding>, gesture: MouseGesture) {
    bindings.retain(|binding| binding.gesture != gesture);
    if let Some(default_binding) = default_mouse_bindings()
        .into_iter()
        .find(|binding| binding.gesture == gesture)
    {
        bindings.push(default_binding);
    }
}

#[cfg(test)]
mod tests {
    use super::{shortcut_groups, CommandId, KeyBinding, KeyShortcut, ShortcutCapture};
    use crate::app::catalog::tests::runtime_lock;
    use crate::app::settings::SettingsSection;
    use crate::app::test_screen::Screen;
    use crate::core::state::KeyCode;

    #[test]
    fn the_shortcut_editor_says_when_a_key_cannot_be_used() {
        // Saving the new shortcut reaches the process-wide plugin runtime.
        let _runtime = runtime_lock();
        let dir = std::env::temp_dir().join(format!("suisuiview-shortcut-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut screen = Screen::new(&dir);
        screen.app.settings_section = SettingsSection::Keyboard;
        screen.app.settings_open = true;
        screen.app.shortcut_capture = Some(ShortcutCapture {
            command: CommandId::NextPage,
            replace_index: None,
            rejected: false,
        });
        screen.settle();
        assert!(screen.shows("Press the key to register"));

        // Shift and the slash key arrive as a key of their own.
        screen.press(egui::Key::Questionmark);
        assert!(screen.shows("This key cannot be used"));

        screen.press(egui::Key::D);
        assert!(screen.app.shortcut_capture.is_none());
        assert!(screen.app.settings.key_bindings.contains(&KeyBinding {
            command: CommandId::NextPage,
            shortcut: KeyShortcut::new(KeyCode::D),
        }));
        drop(screen);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_shortcut_editor_lists_every_command_once() {
        let listed: Vec<CommandId> = shortcut_groups()
            .iter()
            .flat_map(|group| group.commands.iter().copied())
            .collect();
        for command in CommandId::ALL {
            let count = listed.iter().filter(|listed| **listed == command).count();
            assert_eq!(count, 1, "{command:?} is listed {count} times");
        }
    }

    /// The keys and the buttons beside them share a row without overlapping,
    /// and a command with several keys shows all of them.
    #[test]
    fn a_shortcut_row_shows_every_key_beside_its_buttons() {
        use crate::app::ui::theme;
        let ctx = egui::Context::default();
        theme::apply_app_theme(&ctx);
        let keys = "Ctrl+Right / PageDown / Space / Down / Enter";
        for total in [400.0_f32, 460.0, 700.0] {
            let (command, key, action) = super::shortcut_column_widths(total);
            let mut buttons: f32 = 0.0;
            let mut shown = None;
            // An area only measures itself in its first pass.
            for _ in 0..3 {
                let output = ctx.run(egui::RawInput::default(), |ctx| {
                    egui::Area::new("row".into()).show(ctx, |ui| {
                        ui.spacing_mut().item_spacing = egui::vec2(10.0, 8.0);
                        super::shortcut_cell(ui, key, egui::RichText::new(keys).monospace());
                        buttons = 0.0;
                        for change in ["Change", "변경"] {
                            let width = theme::compact_button(ui, change).rect.width()
                                + 10.0
                                + ui.button("...").rect.width();
                            buttons = buttons.max(width);
                        }
                    });
                });
                shown = output
                    .shapes
                    .iter()
                    .filter_map(|shape| match &shape.shape {
                        egui::Shape::Text(text) if text.galley.text() == keys => {
                            assert!(text.galley.size().x <= key + 0.5);
                            assert!(!text.galley.elided);
                            Some(text.galley.rows.len())
                        }
                        _ => None,
                    })
                    .next();
            }
            assert!(shown.is_some_and(|rows| rows >= 1), "{total}");
            assert!(buttons <= action, "buttons {buttons} in {action}");
            assert!(command + key + action <= total + 0.5, "{total}");
        }
    }
}
