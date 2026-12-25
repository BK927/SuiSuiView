//! The sections a plugin puts above its items: a banner, what the user has
//! begun, a ranking, and rows of covers.

use super::browse::{book_path, COVER_GAP, COVER_LABEL};
use super::cells::{item_details, line, paint_note, ItemPainter, ItemState};
use super::thumbnails::BANNER_EDGE;
use super::Progress;
use crate::app::overview::card::{self, CardLook, Fit, PICTURE_RATIO};
use crate::app::overview::header::MARGIN;
use crate::app::ui::{fonts, icons, theme};
use crate::core::plugin::catalog::{CatalogItem, Section, SectionKind};
use egui::{pos2, vec2, Align2, Color32, CornerRadius, Rect, Sense, UiBuilder};
use std::collections::BTreeMap;
use std::path::PathBuf;

const BANNER_HEIGHT: f32 = 330.0;
const BANNER_COVER: f32 = 158.0;
pub(super) const TITLE_HEIGHT: f32 = 38.0;
const AFTER_SECTION: f32 = 26.0;
const CARD_WIDTH: f32 = 294.0;
const CARD_HEIGHT: f32 = 92.0;
const CARD_GAP: f32 = 14.0;
const RANK_WIDTH: f32 = 128.0;
const RANK_NUMBER: f32 = 48.0;
const RANK_PITCH: f32 = 206.0;
const RANK_LABEL: f32 = 46.0;

/// A book of the plugin that the user has begun.
pub(super) struct Begun {
    pub(super) path: PathBuf,
    pub(super) item: CatalogItem,
    pub(super) progress: Progress,
    pub(super) plugin_id: String,
    pub(super) source_id: String,
}

/// How tall a section is, for covers as wide as those of the list.
fn height(section: &Section, begun: usize, cover: f32) -> f32 {
    let content = match section.kind {
        SectionKind::Banner => return BANNER_HEIGHT + 8.0,
        SectionKind::Continue if begun == 0 => return 0.0,
        SectionKind::Continue => CARD_HEIGHT,
        SectionKind::Ranking => RANK_WIDTH * PICTURE_RATIO + RANK_LABEL,
        SectionKind::Row => cover * PICTURE_RATIO + COVER_LABEL,
    };
    TITLE_HEIGHT + content + AFTER_SECTION
}

pub(super) fn total_height(sections: &[Section], begun: usize, cover: f32) -> f32 {
    sections
        .iter()
        .map(|section| height(section, begun, cover))
        .sum()
}

/// The part of the page that is drawn: `page` is as wide as the window, and
/// only what meets `seen` is laid out.
pub(super) struct Front<'a> {
    pub(super) page: Rect,
    /// The window's edge: the scroll bar stands before it, over a banner.
    pub(super) edge: f32,
    pub(super) seen: egui::Rangef,
    pub(super) cover: f32,
    pub(super) begun: &'a [&'a Begun],
}

impl Front<'_> {
    /// Returns the filters of a section whose "Show all" was pressed.
    pub(super) fn show(
        &self,
        ui: &mut egui::Ui,
        painter: &mut ItemPainter<'_>,
        sections: &[Section],
        first: &mut Vec<usize>,
    ) -> Option<BTreeMap<String, String>> {
        first.resize(sections.len(), 0);
        let mut more = None;
        let mut top = self.page.top();
        for (index, section) in sections.iter().enumerate() {
            let height = height(section, self.begun.len(), self.cover);
            let area =
                Rect::from_min_size(pos2(self.page.left(), top), vec2(self.page.width(), height));
            top += height;
            if height == 0.0 || area.bottom() < self.seen.min || area.top() > self.seen.max {
                continue;
            }
            let salt = ("catalog_section", index);
            let mut ui = ui.new_child(UiBuilder::new().id_salt(salt).max_rect(area));
            if section.kind == SectionKind::Banner {
                let area = area.with_max_x(self.edge);
                ui.set_clip_rect(ui.clip_rect().with_max_x(self.edge));
                painter.banner(&ui, area, &section.items[0]);
                continue;
            }
            if painter.section_title(&ui, area, section) {
                more = Some(section.more.clone());
            }
            let row = Rect::from_min_max(
                pos2(area.left(), area.top() + TITLE_HEIGHT),
                pos2(area.right(), area.bottom() - AFTER_SECTION),
            );
            self.row(&mut ui, painter, section, row, &mut first[index]);
        }
        more
    }

    fn row(
        &self,
        ui: &mut egui::Ui,
        painter: &mut ItemPainter<'_>,
        section: &Section,
        row: Rect,
        first: &mut usize,
    ) {
        let (count, pitch, gap) = match section.kind {
            SectionKind::Continue => (self.begun.len(), CARD_WIDTH + CARD_GAP, CARD_GAP),
            SectionKind::Ranking => {
                let gap = RANK_PITCH - RANK_NUMBER - RANK_WIDTH;
                (section.items.len(), RANK_PITCH, gap)
            }
            _ => (section.items.len(), self.cover + COVER_GAP, COVER_GAP),
        };
        let room = row.width() - 2.0 * MARGIN + 6.0;
        let fitting = (((room + gap + 0.5) / pitch) as usize).max(1);
        let last_first = count.saturating_sub(fitting);
        *first = (*first).min(last_first);
        let shift =
            ui.ctx()
                .animate_value_with_time(ui.id().with("shift"), *first as f32 * pitch, 0.18);
        // Room for the marks around a card and its shadow.
        let clip = ui.clip_rect().intersect(row.expand2(vec2(0.0, 12.0)));
        ui.set_clip_rect(clip);
        for index in 0..count {
            let left = row.left() + MARGIN + index as f32 * pitch - shift;
            if left > row.right() || left + pitch < row.left() {
                continue;
            }
            let at = pos2(left, row.top());
            match section.kind {
                SectionKind::Continue => {
                    let begun = self.begun[index];
                    let rect = Rect::from_min_size(at, vec2(CARD_WIDTH, CARD_HEIGHT));
                    let state = painter.touch(ui, rect, index, &begun.item, &begun.path);
                    let state = ItemState {
                        progress: Some(begun.progress),
                        ..state
                    };
                    painter.row(ui, rect, &begun.item, state);
                }
                SectionKind::Ranking => painter.ranked(ui, at, index, &section.items[index]),
                _ => {
                    let size = vec2(self.cover, row.height());
                    let rect = Rect::from_min_size(at, size);
                    let item = &section.items[index];
                    let path = book_path(&painter.entry, item);
                    let state = painter.touch(ui, rect, index, item, &path);
                    painter.cell(ui, rect, item, state);
                }
            }
        }
        // Halfway down the pictures, not the titles below them.
        let middle = match section.kind {
            SectionKind::Continue => row.center().y,
            SectionKind::Ranking => row.top() + RANK_WIDTH * PICTURE_RATIO * 0.5,
            _ => row.top() + self.cover * PICTURE_RATIO * 0.5,
        };
        let i18n = painter.look.i18n;
        let tall = row.expand2(vec2(0.0, 12.0));
        let (ground, clear) = (theme::VIEWER_BG, Color32::TRANSPARENT);
        // What only peeks in fades away; what is there as a whole stays clear.
        if *first < last_first {
            let whole = row.left() + MARGIN + fitting as f32 * pitch - gap;
            let side = tall.with_min_x(whole.min(row.right() - 1.0));
            card::paint_fade(ui, side, [clear, ground, clear, ground]);
            if arrow(ui, row, middle, true, &i18n.text("catalog.row.on")) {
                *first = (*first + fitting).min(last_first);
            }
        }
        if *first > 0 {
            let side = tall.with_max_x(row.left() + MARGIN);
            card::paint_fade(ui, side, [ground, clear, ground, clear]);
            if arrow(ui, row, middle, false, &i18n.text("catalog.row.back")) {
                *first = first.saturating_sub(fitting);
            }
        }
    }
}

/// Turns a row onwards or back, on a side that runs out of sight.
fn arrow(ui: &egui::Ui, row: Rect, middle: f32, on: bool, name: &str) -> bool {
    let x = if on {
        row.right() - 38.0
    } else {
        row.left() + 38.0
    };
    let center = pos2(x, middle);
    let button = Rect::from_center_size(center, vec2(40.0, 40.0));
    let response = ui.interact(button, ui.id().with(("arrow", on)), Sense::CLICK);
    let fill = if response.hovered() {
        theme::SUBTLE_STROKE
    } else {
        theme::CONTROL_FILL_HOVER
    };
    // It stands on covers of any colour.
    ui.painter()
        .circle_filled(center, 21.0, Color32::from_black_alpha(110));
    ui.painter().circle_filled(center, 19.0, fill);
    let icon = if on {
        icons::CHEVRON_RIGHT
    } else {
        icons::CHEVRON_LEFT
    };
    let font = icons::icon_font(icons::IconStyle::Regular, 17.0);
    ui.painter().text(
        center,
        Align2::CENTER_CENTER,
        icon,
        font,
        theme::TEXT_PRIMARY,
    );
    response.on_hover_text(name).clicked()
}

impl ItemPainter<'_> {
    /// Takes the clicks on an item of a section.
    fn touch(
        &mut self,
        ui: &egui::Ui,
        rect: Rect,
        index: usize,
        item: &CatalogItem,
        path: &std::path::Path,
    ) -> ItemState {
        let response = ui.interact(rect, ui.id().with(("item", index)), Sense::CLICK);
        if response.clicked() {
            self.wanted.open = Some(path.to_path_buf());
        }
        self.menu(&response, item, path);
        self.state(path, false, card::hover(ui, &response))
    }

    /// Returns whether all of it was asked for.
    fn section_title(&self, ui: &egui::Ui, area: Rect, section: &Section) -> bool {
        let i18n = self.look.i18n;
        let usual = i18n.text("catalog.continue");
        let title = match section.kind {
            SectionKind::Continue if section.title.is_empty() => usual.as_str(),
            _ => section.title.as_str(),
        };
        let left = area.left() + MARGIN;
        let right = area.right() - MARGIN + 6.0;
        let mut room = Rect::from_min_max(pos2(left, area.top()), pos2(right, area.bottom()));
        let mut all = false;
        if self.offers(&section.more) {
            let text = i18n.text("catalog.show_all");
            let galley = ui
                .painter()
                .layout_no_wrap(text, fonts::text(13.0), Color32::PLACEHOLDER);
            let size = galley.size();
            let min = pos2(right - 18.0 - size.x, area.top() + 4.0);
            let hit = Rect::from_min_max(min, pos2(right, min.y + size.y)).expand(5.0);
            let response = ui.interact(hit, ui.id().with("all"), Sense::CLICK);
            let color = if response.hovered() {
                theme::TEXT_PRIMARY
            } else {
                theme::TEXT_MUTED
            };
            ui.painter().galley(min, galley, color);
            ui.painter().text(
                pos2(right - 7.0, min.y + size.y * 0.5),
                Align2::CENTER_CENTER,
                icons::CHEVRON_RIGHT,
                icons::icon_font(icons::IconStyle::Regular, 12.0),
                color,
            );
            all = response.clicked();
            room.max.x = min.x - 12.0;
        }
        let style = line(fonts::bold(17.0), theme::TEXT_PRIMARY, 1);
        card::paint_text(ui, room, title, style);
        all
    }

    /// A cover with its place in the ranking beside it.
    fn ranked(&mut self, ui: &egui::Ui, at: egui::Pos2, index: usize, item: &CatalogItem) {
        let place = Rect::from_min_size(
            at + vec2(RANK_NUMBER, 0.0),
            vec2(RANK_WIDTH, RANK_WIDTH * PICTURE_RATIO),
        );
        let whole = Rect::from_min_max(at, place.max + vec2(0.0, RANK_LABEL));
        let path = book_path(&self.entry, item);
        let state = self.touch(ui, whole, index, item, &path);
        let color = if index < 3 {
            self.accent.mark
        } else {
            theme::SUBTLE_STROKE
        };
        // Two digits need the same room.
        let size = if index < 9 { 62.0 } else { 40.0 };
        ui.painter().text(
            pos2(place.left() - 8.0, place.bottom() + size * 0.17),
            Align2::RIGHT_BOTTOM,
            index + 1,
            fonts::bold(size),
            color,
        );
        self.cover(ui, place, item, state);
        let mut below = Rect::from_min_max(place.left_bottom() + vec2(0.0, 9.0), whole.max);
        let title = line(fonts::bold(13.0), theme::TEXT_PRIMARY, 1);
        below.min.y += card::paint_text(ui, below, &item.title, title).y + 1.0;
        let author = item.author.as_deref().unwrap_or_default();
        let muted = line(fonts::text(12.0), theme::TEXT_MUTED, 1);
        card::paint_text(ui, below, author, muted);
    }

    fn banner(&mut self, ui: &egui::Ui, area: Rect, item: &CatalogItem) {
        let area = Rect::from_min_size(area.min, vec2(area.width(), BANNER_HEIGHT));
        let ground = theme::VIEWER_BG;
        let clear = Color32::TRANSPARENT;
        let wide = self.picture_at(item.picture.as_deref(), BANNER_EDGE).ok();
        if let Some(wide) = wide {
            card::paint_backdrop(ui, area, &wide, Color32::WHITE);
        } else if let Some(soft) = self.soft(item) {
            card::paint_backdrop(ui, area, &soft, Color32::from_gray(150));
        } else {
            ui.painter()
                .rect_filled(area, CornerRadius::ZERO, theme::INPUT_FILL);
        }
        let low = Rect::from_min_max(pos2(area.left(), area.bottom() - 120.0), area.max);
        card::paint_fade(ui, low, [clear, clear, ground, ground]);

        let path = book_path(&self.entry, item);
        let ink = |strength: f32| ground.gamma_multiply(strength);
        let top = area.top() + 44.0;
        let tall = BANNER_COVER * PICTURE_RATIO;
        let mut text = Rect::from_min_size(
            pos2(area.left() + MARGIN, top + 6.0),
            vec2((area.width() - 2.0 * MARGIN).min(460.0), tall),
        );
        let cover = Rect::from_min_size(pos2(text.left(), top), vec2(BANNER_COVER, tall));
        if item.thumbnail.is_some() {
            text = text.translate(vec2(BANNER_COVER + 30.0, 0.0));
            text.max.x = text.max.x.min(area.right() - MARGIN);
        }
        // Dark enough for the text wherever it reaches, whatever the picture.
        let under = area.with_max_x(text.right());
        card::paint_fade(ui, under, [ink(0.94), ink(0.7), ink(0.94), ink(0.7)]);
        let beyond = area.with_min_x(text.right());
        let beyond = beyond.with_max_x(text.right() + area.width() * 0.3);
        card::paint_fade(ui, beyond, [ink(0.7), clear, ink(0.7), clear]);
        if item.thumbnail.is_some() {
            let picture = self.picture(item);
            let look = CardLook {
                hover: 0.6,
                ..CardLook::default()
            };
            card::paint_picture(ui, cover, picture.as_ref().ok(), Fit::Cover, 8, look);
            paint_note(ui, cover, &picture);
        }
        let title = line(fonts::bold(30.0), theme::TEXT_PRIMARY, 1);
        text.min.y += card::paint_text(ui, text, &item.title, title).y + 8.0;
        let details = item_details(item, true, self.look.i18n);
        let details = line_of(details, item.subtitle.as_deref());
        let muted = theme::TEXT_PRIMARY.gamma_multiply(0.8);
        let style = line(fonts::text(14.0), muted, 1);
        text.min.y += card::paint_text(ui, text, &details, style).y + 10.0;
        let about = item.description.as_deref().unwrap_or_default();
        let style = line(fonts::text(14.0), theme::TEXT_PRIMARY, 3);
        text.min.y += card::paint_text(ui, text, about, style).y + 18.0;
        self.buttons(ui, text, item, &path, false);
    }
}

fn line_of(mut parts: Vec<String>, last: Option<&str>) -> String {
    parts.extend(last.filter(|text| !text.is_empty()).map(str::to_owned));
    parts.join(" · ")
}
