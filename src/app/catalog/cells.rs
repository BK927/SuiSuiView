//! Draws one item of a plugin's list: as a cover, a line or a framed picture,
//! with how far it was read.

use super::browse::{offers, Look};
use super::buttons::Wanted;
use super::thumbnails::{Thumbnail, ThumbnailCache, ThumbnailKey, COVER_EDGE, GALLERY_EDGE};
use super::{badges, Progress};
use crate::app::overview::card::{self, CardLook, Fit, Line, PICTURE_RATIO};
use crate::app::ui::theme::{self, Accent};
use crate::app::ui::{fonts, icons};
use crate::core::i18n::I18n;
use crate::core::plugin::catalog::{CatalogDescription, CatalogItem};
use crate::core::plugin::runtime::CatalogEntry;
use crate::core::worker::DecodeOptions;
use egui::{pos2, vec2, Align, Align2, Color32, CornerRadius, Rect, TextureHandle, Vec2};
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::Arc;

#[derive(Clone, Copy)]
pub(super) struct ItemState {
    pub(super) card: CardLook,
    pub(super) progress: Option<Progress>,
}

pub(super) struct ItemPainter<'a> {
    pub(super) ctx: &'a egui::Context,
    pub(super) look: Look,
    pub(super) accent: Accent,
    pub(super) entry: CatalogEntry,
    pub(super) description: Option<Arc<CatalogDescription>>,
    /// A button of the plugin is still at work.
    pub(super) busy: bool,
    pub(super) wanted: Wanted,
    pub(super) show_thumbnails: bool,
    pub(super) thumbnails: &'a mut ThumbnailCache,
    pub(super) progress: &'a HashMap<String, Progress>,
    pub(super) open_book: Option<&'a Path>,
}

impl ItemPainter<'_> {
    pub(super) fn picture(&mut self, item: &CatalogItem) -> Result<TextureHandle, String> {
        self.picture_at(item.thumbnail.as_deref(), COVER_EDGE)
    }

    /// The picture `reference` means, with sides of up to `edge` pixels.
    pub(super) fn picture_at(
        &mut self,
        reference: Option<&str>,
        edge: usize,
    ) -> Result<TextureHandle, String> {
        picture_of(
            self.ctx,
            &self.entry.plugin_id,
            reference.map(|reference| (reference, edge)),
            self.thumbnails,
            self.show_thumbnails,
            self.look.decode,
            self.look.i18n,
        )
    }

    /// The colours of a cover, once it is there.
    pub(super) fn soft(&self, item: &CatalogItem) -> Option<TextureHandle> {
        let key = ThumbnailKey {
            plugin_id: self.entry.plugin_id.clone(),
            thumbnail: item.thumbnail.clone()?,
            edge: COVER_EDGE,
        };
        let soft = self.thumbnails.soft(&key).cloned();
        soft.filter(|_| self.show_thumbnails)
    }

    pub(super) fn progress_of(&self, path: &Path) -> Option<Progress> {
        self.progress.get(path.to_string_lossy().as_ref()).copied()
    }

    pub(super) fn state(&self, path: &Path, selected: bool, hover: f32) -> ItemState {
        ItemState {
            card: CardLook {
                current: self.open_book == Some(path),
                selected,
                hover,
                accent: self.accent,
            },
            progress: self.progress_of(path),
        }
    }

    /// Whether any of these filters can be chosen.
    pub(super) fn offers(&self, choices: &BTreeMap<String, String>) -> bool {
        self.description.as_ref().is_some_and(|description| {
            let mut choices = choices.iter();
            choices.any(|(group, option)| offers(description, group, option))
        })
    }

    /// The picture of an item with its marks.
    pub(super) fn cover(
        &mut self,
        ui: &egui::Ui,
        place: Rect,
        item: &CatalogItem,
        state: ItemState,
    ) {
        let picture = self.picture(item);
        let texture = picture.as_ref().ok();
        card::paint_picture(ui, place, texture, Fit::Cover, 8, state.card);
        paint_note(ui, place, &picture);
        let mut badges = Rect::from_min_max(
            pos2(place.left() + 8.0, place.bottom() - 8.0 - badges::HEIGHT),
            place.max - vec2(8.0, 0.0),
        );
        if let Some(progress) = state.progress {
            let lifted = card::lifted(place, state.card);
            paint_progress(ui, lifted, 8.0, progress, self.accent);
            if progress.finished() {
                badges.max.x -= 26.0;
            } else {
                badges.min.y -= 13.0;
            }
        }
        let ground = Color32::from_black_alpha(200);
        let room = badges.width();
        badges::paint(ui, badges.min, room, &item.badges, ground, self.accent);
    }

    /// A picture in its own shape. What it is stands on it under the pointer.
    pub(super) fn framed(
        &mut self,
        ui: &egui::Ui,
        rect: Rect,
        item: &CatalogItem,
        state: ItemState,
    ) {
        let picture = self.picture_at(item.thumbnail.as_deref(), GALLERY_EDGE);
        let texture = picture.as_ref().ok();
        card::paint_picture(ui, rect, texture, Fit::Cover, 6, state.card);
        paint_note(ui, rect, &picture);
        if state.card.hover == 0.0 && !state.card.selected && texture.is_some() {
            if let Some(progress) = state.progress {
                paint_progress(ui, rect, 6.0, progress, self.accent);
            }
            return;
        }
        let lifted = card::lifted(rect, state.card);
        card::paint_shade(ui, lifted, (rect.height() * 0.45).min(130.0), 6.0);
        let text = rect.shrink2(vec2(16.0, 14.0));
        let muted = theme::TEXT_PRIMARY.gamma_multiply(0.85);
        let below = Rect::from_min_max(pos2(text.left(), text.bottom() - 18.0), text.max);
        let details = item_details(item, true, self.look.i18n).join(" · ");
        card::paint_text(ui, below, &details, line(fonts::text(13.0), muted, 1));
        let title = Rect::from_min_max(pos2(text.left(), below.top() - 27.0), below.right_top());
        let style = line(fonts::bold(17.0), theme::TEXT_PRIMARY, 1);
        card::paint_text(ui, title, &item.title, style);
    }

    pub(super) fn cell(&mut self, ui: &egui::Ui, rect: Rect, item: &CatalogItem, state: ItemState) {
        let i18n = self.look.i18n;
        let place = vec2(rect.width(), rect.width() * PICTURE_RATIO);
        let place = Rect::from_min_size(rect.min, place);
        self.cover(ui, place, item, state);
        let mut below = Rect::from_min_max(place.left_bottom() + vec2(0.0, 10.0), rect.max);
        let title = line(fonts::bold(13.5), theme::TEXT_PRIMARY, 2);
        below.min.y += card::paint_text(ui, below, &item.title, title).y + 3.0;

        let time = item.time.clone().unwrap_or_default();
        let (left, color, right) = match state.progress {
            Some(progress) => (
                progress_text(progress, i18n),
                self.accent.text,
                String::new(),
            ),
            None => match item.page_count_hint {
                Some(count) => (pages_text(count, i18n), theme::TEXT_MUTED, time),
                None => (time, theme::TEXT_MUTED, String::new()),
            },
        };
        let details = |color| line(fonts::text(12.0), color, 1);
        let taken = card::paint_text(ui, below, &left, details(color)).x;
        // What is left of the line, so the two never run into each other.
        below.min.x += taken + 8.0;
        let right_line = Line {
            align: Align::Max,
            ..details(theme::TEXT_MUTED)
        };
        card::paint_text(ui, below, &right, right_line);
    }

    pub(super) fn row(&mut self, ui: &egui::Ui, rect: Rect, item: &CatalogItem, state: ItemState) {
        let i18n = self.look.i18n;
        let ground = theme::INPUT_FILL.lerp_to_gamma(theme::CONTROL_FILL, state.card.hover);
        let round = CornerRadius::same(10);
        ui.painter().rect_filled(rect, round, ground);
        card::paint_rings(ui, rect, 10, state.card);
        let height = rect.height() - 16.0;
        let place = Rect::from_min_size(
            rect.min + Vec2::splat(8.0),
            vec2(height / PICTURE_RATIO, height),
        );
        let picture = self.picture(item);
        let texture = picture.as_ref().ok();
        card::paint_picture(ui, place, texture, Fit::Cover, 5, CardLook::default());
        paint_note(ui, place, &picture);

        let mut text = Rect::from_min_max(
            pos2(place.right() + 16.0, rect.top() + 13.0),
            rect.max - vec2(16.0, 0.0),
        );
        let title = line(fonts::bold(14.0), theme::TEXT_PRIMARY, 1);
        // The badges follow the title, which makes room for them.
        let mut title_room = text;
        if !item.badges.is_empty() {
            let wanted = badges::width(ui, &item.badges) + 10.0;
            title_room.max.x -= wanted.min(text.width() * 0.5);
        }
        let taken = card::paint_text(ui, title_room, &item.title, title);
        let after = pos2(
            text.left() + taken.x + 10.0,
            text.top() + (taken.y - badges::HEIGHT) * 0.5,
        );
        let room = text.right() - after.x;
        let ground = theme::CONTROL_FILL_HOVER;
        badges::paint(ui, after, room, &item.badges, ground, self.accent);
        text.min.y += taken.y + 3.0;
        let muted = || line(fonts::text(12.5), theme::TEXT_MUTED, 1);
        let mut details = item_details(item, state.progress.is_none(), i18n);
        if let Some(progress) = state.progress {
            details.insert(0, progress_text(progress, i18n));
        }
        text.min.y += card::paint_text(ui, text, &details.join(" · "), muted()).y + 2.0;
        match state.progress {
            Some(progress) => {
                let left = pos2(text.left(), rect.bottom() - 19.0);
                let track = theme::CONTROL_FILL;
                paint_bar(ui, left, text.width(), track, progress, self.accent);
            }
            None => {
                let subtitle = item.subtitle.as_deref().unwrap_or_default();
                card::paint_text(ui, text, subtitle, muted());
            }
        }
    }
}

pub(super) fn line(font: egui::FontId, color: Color32, rows: usize) -> Line {
    Line {
        font,
        color,
        rows,
        align: Align::Min,
    }
}

/// Why there is no picture, where it would be.
pub(super) fn paint_note(ui: &egui::Ui, area: Rect, picture: &Result<TextureHandle, String>) {
    if let Err(note) = picture {
        ui.painter().text(
            area.center(),
            Align2::CENTER_CENTER,
            note,
            fonts::text(12.0),
            theme::TEXT_MUTED,
        );
    }
}

/// How far the book was read, on the lower edge of its cover.
fn paint_progress(ui: &egui::Ui, cover: Rect, round: f32, progress: Progress, accent: Accent) {
    if progress.finished() {
        let center = cover.max - Vec2::splat(19.0);
        ui.painter().circle_filled(center, 11.0, accent.mark);
        ui.painter().text(
            center,
            Align2::CENTER_CENTER,
            icons::CHECKMARK_FILLED,
            icons::icon_font(icons::IconStyle::Filled, 14.0),
            theme::VIEWER_BG,
        );
        return;
    }
    card::paint_shade(ui, cover, cover.height() * 0.3, round);
    let track = Color32::WHITE.gamma_multiply(0.3);
    let left = pos2(cover.left() + 10.0, cover.bottom() - 13.0);
    paint_bar(ui, left, cover.width() - 20.0, track, progress, accent);
}

pub(super) fn paint_bar(
    ui: &egui::Ui,
    left: egui::Pos2,
    width: f32,
    track: Color32,
    progress: Progress,
    accent: Accent,
) {
    let bar = |part: f32| Rect::from_min_size(left, vec2((width * part).max(3.0), 3.0));
    let round = CornerRadius::same(1);
    ui.painter().rect_filled(bar(1.0), round, track);
    ui.painter()
        .rect_filled(bar(progress.fraction()), round, accent.mark);
}

pub(super) fn progress_text(progress: Progress, i18n: I18n) -> String {
    let word = i18n.text(progress.text_key());
    if progress.finished() {
        word
    } else {
        format!("{} / {} {word}", progress.page, progress.total)
    }
}

pub(super) fn pages_text(count: u32, i18n: I18n) -> String {
    i18n.with_vars("catalog.pages", &[("count", count.to_string())])
}

/// A picture by its reference and longest side, or what to say in its place.
/// Asks the plugin for it if it may be shown.
pub(super) fn picture_of(
    ctx: &egui::Context,
    plugin_id: &str,
    wanted: Option<(&str, usize)>,
    thumbnails: &mut ThumbnailCache,
    show_thumbnails: bool,
    decode: DecodeOptions,
    i18n: I18n,
) -> Result<TextureHandle, String> {
    let Some((reference, edge)) = wanted else {
        return Err(String::new());
    };
    if !show_thumbnails {
        return Err(i18n.text("catalog.thumbnail_hidden"));
    }
    let key = ThumbnailKey {
        plugin_id: plugin_id.to_owned(),
        thumbnail: reference.to_owned(),
        edge,
    };
    match thumbnails.get(ctx, &key, decode) {
        Thumbnail::Ready(texture) => Ok(texture.clone()),
        Thumbnail::Loading => Err(String::new()),
        Thumbnail::Failed => Err("!".to_owned()),
    }
}

pub(super) fn item_details(item: &CatalogItem, with_pages: bool, i18n: I18n) -> Vec<String> {
    let text = |text: &Option<String>| text.clone().filter(|text| !text.is_empty());
    let pages = item
        .page_count_hint
        .filter(|_| with_pages)
        .map(|count| pages_text(count, i18n));
    [text(&item.author), text(&item.time), pages]
        .into_iter()
        .flatten()
        .collect()
}
