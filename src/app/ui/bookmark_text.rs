use super::bookmark_missing::MissingNote;
use super::bookmark_rows::BookmarkRow;
use super::{path_labels, theme};
use egui::{self, Align2, FontId, Rect, Sense};
use std::borrow::Cow;

const TITLE_HEIGHT: f32 = 58.0;
const TEXT_HORIZONTAL_PADDING: f32 = 6.0;
const TEXT_LINE_GAP: f32 = 3.0;
const TEXT_MAX_CHARS: usize = 240;
const TEXT_MAX_LINES: usize = 3;
const MISSING_LABEL_FONT_SIZE: f32 = 12.5;

/// Within one book every row has the same path, which left the page to be read
/// off the end of it. There a row is the page number over the page's file name.
fn paint_page_in_book(
    ui: &egui::Ui,
    painter: &egui::Painter,
    rect: Rect,
    page: &str,
    file: &str,
    width: f32,
    missing: Option<&MissingNote>,
) {
    let small = FontId::proportional(MISSING_LABEL_FONT_SIZE);
    let file = bookmark_display_lines(ui, file, width, &small, 1);
    let mut lines = vec![(
        page,
        FontId::proportional(16.0),
        if missing.is_some() {
            theme::TEXT_MUTED
        } else {
            theme::TEXT_PRIMARY
        },
    )];
    lines.extend(
        file.first()
            .map(|file| (file.as_str(), small.clone(), theme::TEXT_MUTED)),
    );
    lines.extend(missing.map(|note| (note.label.as_str(), small.clone(), theme::TEXT_MUTED)));
    let height: f32 = lines
        .iter()
        .map(|(_, font, _)| text_line_height(font.size))
        .sum();
    let mut y = rect.center().y - height * 0.5;
    for (text, font, color) in lines {
        let line = text_line_height(font.size);
        painter.text(
            egui::pos2(rect.left() + TEXT_HORIZONTAL_PADDING, y + line * 0.5),
            Align2::LEFT_CENTER,
            text,
            font,
            color,
        );
        y += line;
    }
}

/// `missing` is set when the bookmark's file or page is known to be gone;
/// the title is then muted, a short label follows it, and the tooltip says
/// which file is missing.
pub(super) fn allocate_bookmark_title(
    ui: &mut egui::Ui,
    row: &BookmarkRow,
    width: f32,
    missing: Option<&MissingNote>,
) -> egui::Response {
    let (_, response) = ui.allocate_exact_size(egui::vec2(width, TITLE_HEIGHT), Sense::click());
    match missing {
        Some(missing) => response.on_hover_text(format!("{}\n{}", row.display_name, missing.note)),
        None => response.on_hover_text(&row.display_name),
    }
}

pub(super) fn paint_bookmark_title(
    ui: &egui::Ui,
    rect: Rect,
    row: &BookmarkRow,
    in_book: Option<&str>,
    missing: Option<&MissingNote>,
) {
    if !rect.is_positive() {
        return;
    }

    let painter = ui.painter_at(rect);
    let font_id = FontId::proportional(14.0);
    let text_width = (rect.width() - TEXT_HORIZONTAL_PADDING * 2.0).max(1.0);
    if let Some(page) = in_book {
        paint_page_in_book(
            ui,
            &painter,
            rect,
            page,
            &row.page_label,
            text_width,
            missing,
        );
        return;
    }
    // The label takes the last of the three lines.
    let max_lines = if missing.is_some() {
        TEXT_MAX_LINES - 1
    } else {
        TEXT_MAX_LINES
    };
    let lines = bookmark_display_lines(ui, &row.display_name, text_width, &font_id, max_lines);

    let line_height = text_line_height(font_id.size);
    let label_height = missing.map_or(0.0, |_| text_line_height(MISSING_LABEL_FONT_SIZE));
    let total_height = line_height * lines.len().max(1) as f32 + label_height;
    let first_y = rect.center().y - total_height * 0.5 + line_height * 0.5;
    let left = rect.left() + TEXT_HORIZONTAL_PADDING;
    let color = if missing.is_some() {
        theme::TEXT_MUTED
    } else {
        theme::TEXT_PRIMARY
    };
    for (index, line) in lines.iter().enumerate() {
        painter.text(
            egui::pos2(left, first_y + line_height * index as f32),
            Align2::LEFT_CENTER,
            line,
            font_id.clone(),
            color,
        );
    }
    if let Some(missing) = missing {
        let title_bottom = first_y - line_height * 0.5 + line_height * lines.len().max(1) as f32;
        painter.text(
            egui::pos2(left, title_bottom + label_height * 0.5),
            Align2::LEFT_CENTER,
            &missing.label,
            FontId::proportional(MISSING_LABEL_FONT_SIZE),
            theme::TEXT_MUTED,
        );
    }
}

fn text_line_height(font_size: f32) -> f32 {
    font_size + TEXT_LINE_GAP
}

fn bookmark_display_lines(
    ui: &egui::Ui,
    display_name: &str,
    width: f32,
    font_id: &FontId,
    max_lines: usize,
) -> Vec<String> {
    let static_display = static_bookmark_display(display_name);
    path_labels::wrap_path(
        ui,
        &static_display,
        width,
        font_id,
        max_lines,
        TEXT_MAX_CHARS,
    )
}

fn static_bookmark_display(display_name: &str) -> Cow<'_, str> {
    if display_name.chars().count() <= TEXT_MAX_CHARS {
        Cow::Borrowed(display_name)
    } else {
        Cow::Owned(path_labels::compact_start_for_two_lines(
            display_name,
            TEXT_MAX_CHARS,
        ))
    }
}
