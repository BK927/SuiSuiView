//! The line above the overview and the book lists: a title, tabs, and on the
//! right what changes how things are shown.

use super::card::{paint_text, Line};
use crate::app::ui::{fonts, icons, theme};
use egui::{pos2, vec2, Align, Align2, Color32, CornerRadius, Rect, Response, Sense, Vec2};

pub(in crate::app) const HEADER_HEIGHT: f32 = 54.0;
/// From the window's edge to the content, on both sides.
pub(in crate::app) const MARGIN: f32 = 28.0;
pub(in crate::app) const CHIP_HEIGHT: f32 = 27.0;
const TITLE_SIZE: f32 = 20.0;
const TAB_SIZE: f32 = 14.5;
const TAB_GAP: f32 = 26.0;
const AFTER_TITLE: f32 = 34.0;
const ICON_BUTTON: Vec2 = vec2(32.0, 30.0);

/// Fills up from both sides. What finds no room is left out.
pub(in crate::app) struct Header<'a> {
    ui: &'a mut egui::Ui,
    rect: Rect,
    left: f32,
    right: f32,
}

impl<'a> Header<'a> {
    pub(in crate::app) fn new(ui: &'a mut egui::Ui, rect: Rect) -> Self {
        let line = Rect::from_min_max(pos2(rect.left(), rect.bottom() - 1.0), rect.max);
        ui.painter().rect_filled(line, 0.0, theme::HAIRLINE);
        Self {
            left: rect.left() + MARGIN,
            // An icon has more room around it than a letter.
            right: rect.right() - MARGIN + 7.0,
            ui,
            rect,
        }
    }

    /// The next icon from the right.
    pub(in crate::app) fn icon(
        &mut self,
        icon: char,
        name: &str,
        active: bool,
        enabled: bool,
    ) -> Response {
        let center = pos2(self.right - ICON_BUTTON.x * 0.5, self.rect.center().y);
        let rect = Rect::from_center_size(center, ICON_BUTTON);
        self.right = rect.left() - 4.0;
        let id = self.ui.id().with(("header_icon", icon));
        let sense = if enabled { Sense::CLICK } else { Sense::HOVER };
        let response = self.ui.interact(rect, id, sense);
        let fill = match (active, enabled && response.hovered()) {
            (_, true) => Some(theme::CONTROL_FILL_HOVER),
            (true, false) => Some(theme::CONTROL_FILL),
            (false, false) => None,
        };
        if let Some(fill) = fill {
            let round = CornerRadius::same(7);
            self.ui.painter().rect_filled(rect, round, fill);
        }
        let color = match (active, enabled) {
            (true, _) => theme::TEXT_PRIMARY,
            (false, true) => theme::TEXT_MUTED,
            (false, false) => theme::SUBTLE_STROKE,
        };
        self.ui.painter().text(
            center,
            Align2::CENTER_CENTER,
            icon,
            icons::icon_font(icons::IconStyle::Regular, 18.0),
            color,
        );
        response.on_hover_text(name)
    }

    /// A chip from the right, for a switch that needs words. Alone, it shows
    /// that it can be pressed.
    pub(in crate::app) fn chip(&mut self, text: &str, active: bool) -> Response {
        let width = chip_width(self.ui, text, active);
        let min = pos2(
            self.right - 8.0 - width,
            self.rect.center().y - CHIP_HEIGHT * 0.5,
        );
        self.right = min.x - 4.0;
        let rect = Rect::from_min_size(min, vec2(width, CHIP_HEIGHT));
        let id = self.ui.id().with("header_chip");
        let response = self.ui.interact(rect, id, Sense::CLICK);
        if !active {
            let round = CornerRadius::same((CHIP_HEIGHT * 0.5) as u8);
            let ground = theme::CONTROL_FILL;
            self.ui.painter().rect_filled(rect, round, ground);
        }
        paint_chip(self.ui, rect, &response, text, active);
        response
    }

    /// Room between groups of icons.
    pub(in crate::app) fn gap(&mut self) {
        self.right -= 8.0;
    }

    /// Whether `text` still fits before the icons, as a remark.
    pub(in crate::app) fn hint(&mut self, text: &str) {
        let galley =
            self.ui
                .painter()
                .layout_no_wrap(text.to_owned(), fonts::text(12.5), theme::TEXT_MUTED);
        let left = self.right - 8.0 - galley.size().x;
        if left > self.left + AFTER_TITLE {
            let at = pos2(left, self.rect.center().y - galley.size().y * 0.5);
            self.ui.painter().galley(at, galley, theme::TEXT_MUTED);
        }
    }

    /// The title, with an arrow if it opens a menu. Takes at most half of the
    /// room, so the tabs beside it stay.
    pub(in crate::app) fn title(&mut self, text: &str, menu: bool) -> Option<Response> {
        let arrow = if menu { 22.0 } else { 0.0 };
        let room = ((self.right - self.left) * 0.5 - arrow).max(40.0);
        let height = TITLE_SIZE * 1.36;
        let rect = Rect::from_min_size(
            pos2(self.left, self.rect.center().y - height * 0.5 - 1.0),
            vec2(room, height),
        );
        let line = Line {
            font: fonts::bold(TITLE_SIZE),
            color: theme::TEXT_PRIMARY,
            rows: 1,
            align: Align::Min,
        };
        let width = paint_text(self.ui, rect, text, line).x;
        let area = Rect::from_min_size(rect.min, vec2(width + arrow, height));
        self.left = area.right() + AFTER_TITLE;
        if !menu {
            return None;
        }
        let id = self.ui.id().with("header_title");
        let response = self.ui.interact(area, id, Sense::CLICK);
        let color = if response.hovered() {
            theme::TEXT_PRIMARY
        } else {
            theme::TEXT_MUTED
        };
        self.ui.painter().text(
            pos2(area.right() - 7.0, self.rect.center().y + 1.0),
            Align2::CENTER_CENTER,
            icons::CHEVRON_DOWN,
            icons::icon_font(icons::IconStyle::Regular, 14.0),
            color,
        );
        Some(response)
    }

    /// Whether all of `tabs` find room beside the longest title.
    pub(in crate::app) fn fits_after_title<'t>(
        &self,
        tabs: impl IntoIterator<Item = &'t str>,
    ) -> bool {
        let half = (self.right - self.left) * 0.5;
        self.left + half + AFTER_TITLE + self.tabs_width(tabs) <= self.right
    }

    /// Whether all of `tabs` find room.
    pub(in crate::app) fn fits<'t>(&self, tabs: impl IntoIterator<Item = &'t str>) -> bool {
        self.left + self.tabs_width(tabs) <= self.right
    }

    fn tabs_width<'t>(&self, tabs: impl IntoIterator<Item = &'t str>) -> f32 {
        tabs.into_iter()
            .map(|tab| self.tab_width(tab) + TAB_GAP)
            .sum()
    }

    /// As wide as in bold, so choosing a tab does not move the next ones.
    fn tab_width(&self, text: &str) -> f32 {
        let font = fonts::bold(TAB_SIZE);
        let color = theme::TEXT_PRIMARY;
        let galley = self
            .ui
            .painter()
            .layout_no_wrap(text.to_owned(), font, color);
        galley.size().x
    }

    /// The next tab after the title, underlined in `accent` while it is open.
    pub(in crate::app) fn tab(&mut self, text: &str, active: bool, accent: Color32) -> Response {
        let width = self.tab_width(text);
        let text_rect = Rect::from_min_max(
            pos2(self.left, self.rect.top()),
            pos2(self.left + width, self.rect.bottom()),
        );
        self.left = text_rect.right() + TAB_GAP;
        let id = self.ui.id().with(("header_tab", text));
        let hit = text_rect.expand2(vec2(TAB_GAP * 0.5, 0.0));
        let response = self.ui.interact(hit, id, Sense::CLICK);
        let (font, color) = if active {
            (fonts::bold(TAB_SIZE), theme::TEXT_PRIMARY)
        } else if response.hovered() {
            (fonts::text(TAB_SIZE), theme::TEXT_PRIMARY)
        } else {
            (fonts::text(TAB_SIZE), theme::TEXT_MUTED)
        };
        let center = text_rect.center();
        let painter = self.ui.painter();
        painter.text(center, Align2::CENTER_CENTER, text, font, color);
        if active {
            let line = Rect::from_min_max(
                pos2(text_rect.left(), text_rect.bottom() - 3.0),
                text_rect.max,
            );
            painter.rect_filled(line, CornerRadius::same(1), accent);
        }
        response
    }
}

fn chip_width(ui: &egui::Ui, text: &str, active: bool) -> f32 {
    let font = chip_font(active);
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_owned(), font, theme::TEXT_PRIMARY);
    galley.size().x + 22.0
}

fn chip_font(active: bool) -> egui::FontId {
    if active {
        fonts::bold(13.0)
    } else {
        fonts::text(13.0)
    }
}

/// One choice of a filter. Only the chosen one has a ground.
pub(in crate::app) fn chip(ui: &mut egui::Ui, text: &str, active: bool) -> Response {
    let size = vec2(chip_width(ui, text, active), CHIP_HEIGHT);
    let (rect, response) = ui.allocate_exact_size(size, Sense::CLICK);
    paint_chip(ui, rect, &response, text, active);
    response
}

fn paint_chip(ui: &egui::Ui, rect: Rect, response: &Response, text: &str, active: bool) {
    let round = CornerRadius::same((CHIP_HEIGHT * 0.5) as u8);
    let (fill, color) = if active {
        let ground = theme::SELECT_STROKE.gamma_multiply(0.24);
        (Some(ground), theme::SELECT_TEXT)
    } else if response.hovered() {
        (Some(theme::CONTROL_FILL_HOVER), theme::TEXT_PRIMARY)
    } else {
        (None, theme::TEXT_MUTED)
    };
    if let Some(fill) = fill {
        ui.painter().rect_filled(rect, round, fill);
    }
    let font = chip_font(active);
    ui.painter()
        .text(rect.center(), Align2::CENTER_CENTER, text, font, color);
}
