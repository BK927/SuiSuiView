//! A list as a board: a line for each item with the plugin's columns, and the
//! chosen item beside them.

use super::badges;
use super::cells::{item_details, line, pages_text, paint_bar, paint_note, progress_text};
use super::cells::{ItemPainter, ItemState};
use crate::app::overview::card::{self, CardLook, Fit, PICTURE_RATIO};
use crate::app::ui::theme::{self, Accent};
use crate::app::ui::{fonts, icons};
use crate::core::i18n::I18n;
use crate::core::plugin::catalog::{CatalogItem, Column, Rgb};
use egui::{pos2, vec2, Align, Align2, Color32, CornerRadius, Rect};
use std::path::Path;

pub(super) const ROW_HEIGHT: f32 = 60.0;
pub(super) const HEAD_HEIGHT: f32 = 28.0;
/// From here on there is room for the chosen item beside the lines.
const PANE_FROM: f32 = 980.0;
const VALUE_WIDTH: f32 = 74.0;
const TIME_WIDTH: f32 = 100.0;
const AUTHOR_WIDTH: f32 = 124.0;
const CATEGORY_WIDTH: f32 = 72.0;
const PICTURE_WIDTH: f32 = 34.0;
/// The title keeps at least this much; columns that leave less are dropped.
const TITLE_WIDTH: f32 = 220.0;

pub(super) fn pane_width(window: f32) -> Option<f32> {
    (window >= PANE_FROM).then(|| (window * 0.29).clamp(320.0, 420.0))
}

/// Where each part of a line goes. The same for all lines, so they stand in
/// columns.
pub(super) struct Columns {
    category: Option<f32>,
    picture: Option<f32>,
    title: std::ops::Range<f32>,
    author: Option<f32>,
    /// The right edges of the others.
    time: Option<f32>,
    values: Vec<(Column, f32)>,
}

impl Columns {
    pub(super) fn new(left: f32, right: f32, items: &[CatalogItem], columns: &[Column]) -> Self {
        let mut start = left + 6.0;
        let mut take = |there: bool, width: f32| {
            let at = start;
            if there {
                start += width;
            }
            there.then_some(at)
        };
        let category = take(
            items.iter().any(|item| item.category.is_some()),
            CATEGORY_WIDTH,
        );
        let picture = take(
            items.iter().any(|item| item.thumbnail.is_some()),
            PICTURE_WIDTH + 14.0,
        );
        let mut end = right - 8.0;
        let mut room = |width: f32| {
            let edge = end;
            let fits = end - width - start >= TITLE_WIDTH;
            if fits {
                end -= width;
            }
            fits.then_some(edge)
        };
        // The last column stands at the edge, but the plugin's come first when
        // the room is short.
        let mut values = Vec::new();
        for column in columns.iter().rev() {
            if let Some(edge) = room(VALUE_WIDTH) {
                values.push((column.clone(), edge));
            }
        }
        let time = items.iter().any(|item| item.time.is_some());
        let time = time.then(|| room(TIME_WIDTH)).flatten();
        let author = items.iter().any(|item| item.author.is_some());
        let author = author.then(|| room(AUTHOR_WIDTH)).flatten();
        Self {
            category,
            picture,
            title: start..end - 12.0,
            author: author.map(|edge| edge - AUTHOR_WIDTH + 6.0),
            time,
            values,
        }
    }

    pub(super) fn show_head(&self, ui: &egui::Ui, top: f32, i18n: I18n) {
        let paint = |x: f32, align: Align2, text: &str| {
            ui.painter().text(
                pos2(x, top + 4.0),
                align,
                text,
                fonts::text(12.0),
                theme::TEXT_MUTED,
            );
        };
        let left = |x: Option<f32>, key: &str| {
            if let Some(x) = x {
                paint(x, Align2::LEFT_TOP, &i18n.text(key));
            }
        };
        left(self.category, "catalog.column.category");
        left(Some(self.title.start), "catalog.column.title");
        left(self.author, "catalog.column.author");
        if let Some(x) = self.time {
            paint(x, Align2::RIGHT_TOP, &i18n.text("catalog.column.time"));
        }
        for (column, x) in &self.values {
            paint(*x, Align2::RIGHT_TOP, &column.label);
        }
    }
}

fn own_color(color: Option<Rgb>) -> Color32 {
    let own = |Rgb(red, green, blue)| Accent::new(Color32::from_rgb(red, green, blue)).mark;
    color.map_or(theme::TEXT_MUTED, own)
}

impl ItemPainter<'_> {
    pub(super) fn board_row(
        &mut self,
        ui: &egui::Ui,
        rect: Rect,
        columns: &Columns,
        item: &CatalogItem,
        state: ItemState,
    ) {
        let i18n = self.look.i18n;
        let middle = rect.center().y;
        let ground = rect.expand2(vec2(6.0, 0.0));
        let round = CornerRadius::same(8);
        let painter = ui.painter();
        if state.card.selected {
            let fill = self.accent.mark.gamma_multiply(0.13);
            painter.rect_filled(ground, round, fill);
        } else if state.card.hover > 0.0 {
            let fill = theme::INPUT_FILL.gamma_multiply(state.card.hover);
            painter.rect_filled(ground, round, fill);
        }
        let under = Rect::from_min_max(pos2(rect.left(), rect.bottom() - 1.0), rect.max);
        painter.rect_filled(under, 0.0, theme::HAIRLINE);
        if state.card.selected || state.card.current {
            let color = if state.card.selected {
                self.accent.mark
            } else {
                theme::ACCENT_HOVER
            };
            let bar = Rect::from_min_size(ground.min + vec2(0.0, 14.0), vec2(3.0, 32.0));
            painter.rect_filled(bar, CornerRadius::same(1), color);
        }
        // One line of text whose middle is the middle of the row.
        let set = |left: f32, right: f32, text: &str, size: f32, bold: bool, color, align| {
            let font = if bold {
                fonts::bold(size)
            } else {
                fonts::text(size)
            };
            let top = middle - size * 0.68;
            let room = Rect::from_min_max(pos2(left, top), pos2(right, top + size * 1.36));
            let style = card::Line {
                align,
                ..line(font, color, 1)
            };
            card::paint_text(ui, room, text, style).x
        };
        if let (Some(x), Some(category)) = (columns.category, item.category.as_ref()) {
            let color = own_color(category.color);
            let right = x + CATEGORY_WIDTH - 8.0;
            set(x, right, &category.label, 12.5, true, color, Align::Min);
        }
        if let Some(x) = columns.picture.filter(|_| item.thumbnail.is_some()) {
            let size = vec2(PICTURE_WIDTH, PICTURE_WIDTH * PICTURE_RATIO);
            let place = Rect::from_min_size(pos2(x, middle - size.y * 0.5), size);
            let picture = self.picture(item);
            let look = CardLook::default();
            card::paint_picture(ui, place, picture.as_ref().ok(), Fit::Cover, 4, look);
        }

        let finished = state.progress.is_some_and(|read| read.finished());
        let begun = state.progress.filter(|read| !read.finished());
        let comments = item.comments.filter(|count| *count > 0);
        let comments = comments.map(|count| count.to_string()).unwrap_or_default();
        let reading = begun
            .map(|read| progress_text(read, i18n))
            .unwrap_or_default();
        let wide = |text: &str, font| {
            let color = Color32::PLACEHOLDER;
            let galley = ui.painter().layout_no_wrap(text.to_owned(), font, color);
            galley.size().x + if text.is_empty() { 0.0 } else { 8.0 }
        };
        let marks = if item.badges.is_empty() {
            0.0
        } else {
            badges::width(ui, &item.badges) + 8.0
        };
        let after = marks
            + wide(&comments, fonts::bold(12.5))
            + wide(&reading, fonts::text(12.5))
            + if finished { 24.0 } else { 0.0 };
        let (left, right) = (columns.title.start, columns.title.end);
        // The title makes room for what follows it, but stays the larger part.
        let title_end = right - after.min((right - left) * 0.5);
        let color = if finished {
            theme::TEXT_MUTED
        } else {
            theme::TEXT_PRIMARY
        };
        let bold = state.card.selected;
        let mut x = left + set(left, title_end, &item.title, 14.5, bold, color, Align::Min) + 8.0;
        if !comments.is_empty() {
            let color = self.accent.text;
            x += set(x, right, &comments, 12.5, true, color, Align::Min) + 8.0;
        }
        if !item.badges.is_empty() && x < right {
            let at = pos2(x, middle - badges::HEIGHT * 0.5);
            let ground = theme::CONTROL_FILL_HOVER;
            badges::paint(ui, at, right - x, &item.badges, ground, self.accent);
            x += marks;
        }
        if finished && x + 16.0 < right {
            ui.painter().text(
                pos2(x + 8.0, middle),
                Align2::CENTER_CENTER,
                icons::CHECKMARK_FILLED,
                icons::icon_font(icons::IconStyle::Filled, 14.0),
                self.accent.mark,
            );
        }
        set(
            x,
            right,
            &reading,
            12.5,
            false,
            self.accent.text,
            Align::Min,
        );

        let muted = theme::TEXT_MUTED;
        if let (Some(x), Some(author)) = (columns.author, item.author.as_deref()) {
            let right = x + AUTHOR_WIDTH - 14.0;
            set(x, right, author, 13.0, false, muted, Align::Min);
        }
        if let (Some(x), Some(time)) = (columns.time, item.time.as_deref()) {
            set(
                x - TIME_WIDTH + 8.0,
                x,
                time,
                13.0,
                false,
                muted,
                Align::Max,
            );
        }
        for (column, x) in &columns.values {
            if let Some(value) = item.values.get(&column.id) {
                set(
                    x - VALUE_WIDTH + 8.0,
                    *x,
                    value,
                    13.0,
                    false,
                    muted,
                    Align::Max,
                );
            }
        }
    }

    /// The chosen item beside the board.
    pub(super) fn pane(&mut self, ui: &egui::Ui, area: Rect, item: &CatalogItem, path: &Path) {
        let i18n = self.look.i18n;
        ui.painter().rect_filled(area, 0.0, theme::INPUT_FILL);
        let inside = area.shrink2(vec2(26.0, 24.0));
        let widths = inside.width();
        let taken = self.buttons(ui, inside, item, path, true);
        let bottom = inside.bottom() - taken - 18.0;

        let mut text = Rect::from_min_max(inside.min, pos2(inside.right(), bottom));
        if item.thumbnail.is_some() {
            // Leaves room for the title and a few lines below it.
            let tall = (widths * 0.6 * PICTURE_RATIO).min((bottom - area.top()) * 0.52);
            let size = vec2(tall / PICTURE_RATIO, tall);
            let top = area.top() + 32.0;
            let place = Rect::from_min_size(pos2(area.center().x - size.x * 0.5, top), size);
            if let Some(soft) = self.soft(item) {
                let glow = Rect::from_min_max(area.min, pos2(area.right(), place.bottom() + 40.0));
                card::paint_backdrop(ui, glow, &soft, Color32::from_gray(150));
                let clear = Color32::TRANSPARENT;
                let ground = theme::INPUT_FILL;
                let low = Rect::from_min_max(pos2(glow.left(), glow.center().y), glow.max);
                card::paint_fade(ui, low, [clear, clear, ground, ground]);
            }
            let picture = self.picture(item);
            let look = CardLook {
                hover: 0.6,
                ..CardLook::default()
            };
            card::paint_picture(ui, place, picture.as_ref().ok(), Fit::Cover, 8, look);
            paint_note(ui, place, &picture);
            text.min.y = place.bottom() + 24.0;
        }
        let room = |text: Rect, line: f32| ((text.height() / line) as usize).max(1);
        let title = line(fonts::bold(18.0), theme::TEXT_PRIMARY, 2);
        text.min.y += card::paint_text(ui, text, &item.title, title).y + 6.0;
        let pages = item.page_count_hint.map(|count| pages_text(count, i18n));
        let muted = || line(fonts::text(13.0), theme::TEXT_MUTED, 1);
        let right = card::Line {
            align: Align::Max,
            ..muted()
        };
        let taken = card::paint_text(ui, text, pages.as_deref().unwrap_or_default(), right);
        let mut left = text;
        left.max.x -= taken.x + 10.0;
        let details = item_details(item, false, i18n).join(" · ");
        text.min.y += card::paint_text(ui, left, &details, muted()).y.max(taken.y) + 10.0;
        if let Some(read) = self.progress_of(path) {
            let words = line(fonts::text(12.5), self.accent.text, 1);
            text.min.y += card::paint_text(ui, text, &progress_text(read, i18n), words).y + 6.0;
            let track = theme::CONTROL_FILL_HOVER;
            paint_bar(ui, text.min, text.width(), track, read, self.accent);
            text.min.y += 16.0;
        }
        for (about, color) in [
            (&item.subtitle, theme::TEXT_MUTED),
            (&item.description, theme::TEXT_PRIMARY),
        ] {
            if text.height() > 20.0 {
                let style = line(fonts::text(13.5), color, room(text, 18.4));
                let about = about.as_deref().unwrap_or_default();
                let tall = card::paint_text(ui, text, about, style).y;
                text.min.y += if tall > 0.0 { tall + 12.0 } else { 0.0 };
            }
        }
        self.tags(ui, text, &item.tags);
    }

    fn tags(&self, ui: &egui::Ui, room: Rect, tags: &[String]) {
        const HEIGHT: f32 = 26.0;
        let mut at = room.min;
        for tag in tags {
            let color = theme::TEXT_PRIMARY;
            let galley =
                ui.painter()
                    .layout_no_wrap(tag.trim().to_owned(), fonts::text(12.5), color);
            let width = galley.size().x + 20.0;
            if at.x > room.left() && at.x + width > room.right() {
                at = pos2(room.left(), at.y + HEIGHT + 6.0);
            }
            if at.y + HEIGHT > room.bottom() || width > room.width() {
                break;
            }
            let rect = Rect::from_min_size(at, vec2(width, HEIGHT));
            let round = CornerRadius::same(13);
            ui.painter().rect_filled(rect, round, theme::CONTROL_FILL);
            let text = rect.center() - galley.size() * 0.5;
            ui.painter().galley(text, galley, color);
            at.x += width + 6.0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item() -> CatalogItem {
        CatalogItem {
            title: "One".into(),
            author: Some("x".into()),
            time: Some("now".into()),
            thumbnail: Some("t".into()),
            ..CatalogItem::default()
        }
    }

    fn votes() -> Vec<Column> {
        vec![Column {
            id: "votes".into(),
            label: "Votes".into(),
        }]
    }

    #[test]
    fn a_narrow_board_drops_the_usual_columns_before_the_title_suffers() {
        let wide = Columns::new(0.0, 900.0, &[item()], &votes());
        assert!(wide.author.is_some() && wide.time.is_some() && wide.values.len() == 1);
        assert!(wide.category.is_none(), "no item has one");

        let narrow = Columns::new(0.0, 400.0, &[item()], &votes());
        assert!(narrow.author.is_none() && narrow.values.len() == 1);
        for columns in [wide, narrow] {
            assert!(columns.title.end - columns.title.start >= TITLE_WIDTH - 12.5);
        }
    }

    #[test]
    fn the_pane_needs_a_wide_window() {
        assert_eq!(pane_width(900.0), None);
        assert_eq!(pane_width(1000.0), Some(320.0));
        assert_eq!(pane_width(3840.0), Some(420.0));
    }
}
