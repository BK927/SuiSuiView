//! The line above the overview and the book lists: a title, tabs, and on the
//! right what changes how things are shown.

use super::card::{paint_text, Line};
use crate::app::ui::theme::{self, Accent};
use crate::app::ui::{fonts, icons};
use egui::{pos2, vec2, Align, Align2, Color32, CornerRadius, Rect, Response, Sense, Vec2};

pub(in crate::app) const HEADER_HEIGHT: f32 = 54.0;
/// From the window's edge to the content, on both sides.
pub(in crate::app) const MARGIN: f32 = 28.0;
pub(in crate::app) const CHIP_HEIGHT: f32 = 27.0;
const TITLE_SIZE: f32 = 20.0;
const TAB_SIZE: f32 = 14.5;
const TAB_GAP: f32 = 26.0;
const AFTER_TITLE: f32 = 34.0;
const MAX_SEARCH_CHARS: usize = 200;
const ICON_BUTTON: Vec2 = vec2(32.0, 30.0);

/// Fills up from both sides. What finds no room is left out.
pub(in crate::app) struct Header<'a> {
    ui: &'a mut egui::Ui,
    rect: Rect,
    left: f32,
    right: f32,
    tabs: usize,
    accent: Accent,
}

/// What was done with the search field in this frame.
pub(in crate::app) struct SearchField {
    response: Response,
    /// Enter was pressed in it, or it was emptied with its button.
    pub(in crate::app) submitted: bool,
}

impl SearchField {
    /// Puts the keyboard into the field, with the earlier text selected so the
    /// next search replaces it.
    pub(in crate::app) fn enter(&self) {
        let (ctx, id) = (&self.response.ctx, self.response.id);
        self.response.request_focus();
        let mut state = egui::TextEdit::load_state(ctx, id).unwrap_or_default();
        let all = egui::text::CCursorRange::two(
            egui::text::CCursor::new(0),
            egui::text::CCursor::new(MAX_SEARCH_CHARS),
        );
        state.cursor.set_char_range(Some(all));
        state.store(ctx, id);
    }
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
            tabs: 0,
            accent: Accent::default(),
        }
    }

    pub(in crate::app) fn with_accent(mut self, accent: Accent) -> Self {
        self.accent = accent;
        self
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
        paint_chip(
            self.ui,
            rect,
            &response,
            text,
            active.then_some(self.accent),
        );
        response
    }

    /// A search field from the right, with a button that empties it.
    pub(in crate::app) fn search(
        &mut self,
        id: egui::Id,
        text: &mut String,
        hint: &str,
    ) -> SearchField {
        let width = ((self.right - self.left) * 0.28).clamp(150.0, 240.0);
        let center = pos2(self.right - 8.0 - width * 0.5, self.rect.center().y);
        let field = Rect::from_center_size(center, vec2(width, 32.0));
        self.right = field.left() - 8.0;
        // The whole field takes the click, not only the line of text.
        let ground = self.ui.interact(field, id.with("ground"), Sense::CLICK);
        if ground.clicked() {
            self.ui.memory_mut(|memory| memory.request_focus(id));
        }
        let round = CornerRadius::same(8);
        let painter = self.ui.painter();
        painter.rect_filled(field, round, theme::CONTROL_FILL);
        if self.ui.memory(|memory| memory.has_focus(id)) {
            let line = theme::selected_stroke();
            painter.rect_stroke(field, round, line, egui::StrokeKind::Inside);
        }
        painter.text(
            pos2(field.left() + 17.0, center.y),
            Align2::CENTER_CENTER,
            icons::SEARCH,
            icons::icon_font(icons::IconStyle::Regular, 15.0),
            theme::TEXT_MUTED,
        );
        let line = Rect::from_min_max(
            pos2(field.left() + 32.0, field.top()),
            pos2(field.right() - 28.0, field.bottom()),
        );
        let mut ui = self.ui.new_child(
            egui::UiBuilder::new()
                .max_rect(line)
                .layout(egui::Layout::left_to_right(Align::Center)),
        );
        let hint = egui::RichText::new(hint)
            .font(fonts::text(13.0))
            .color(theme::TEXT_MUTED);
        let response = ui.add(
            egui::TextEdit::singleline(text)
                .id(id)
                .font(fonts::text(13.0))
                .text_color(theme::TEXT_PRIMARY)
                .hint_text(hint)
                .char_limit(MAX_SEARCH_CHARS)
                .margin(egui::Margin::ZERO)
                .desired_width(line.width())
                .frame(false),
        );
        let enter = self.ui.input(|input| input.key_pressed(egui::Key::Enter));
        let mut submitted = response.lost_focus() && enter;
        if !text.is_empty() {
            let button = Rect::from_min_max(pos2(line.right(), field.top()), field.max);
            let clear = self.ui.interact(button, id.with("clear"), Sense::CLICK);
            let color = if clear.hovered() {
                theme::TEXT_PRIMARY
            } else {
                theme::TEXT_MUTED
            };
            self.ui.painter().text(
                button.center(),
                Align2::CENTER_CENTER,
                icons::DISMISS,
                icons::icon_font(icons::IconStyle::Regular, 13.0),
                color,
            );
            if clear.clicked() {
                text.clear();
                submitted = true;
            }
        }
        SearchField {
            response,
            submitted,
        }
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
    /// Cut short if there is too little room, and left out if there is none.
    /// Returns whether it was clicked.
    pub(in crate::app) fn tab(&mut self, text: &str, active: bool, accent: Color32) -> bool {
        let room = self.right - self.left - 8.0;
        let width = self.tab_width(text).min(room);
        if width < 24.0 {
            return false;
        }
        let text_rect = Rect::from_min_max(
            pos2(self.left, self.rect.top()),
            pos2(self.left + width, self.rect.bottom()),
        );
        self.left = text_rect.right() + TAB_GAP;
        // Not by its text: a plugin may name two tabs alike.
        let id = self.ui.id().with(("header_tab", self.tabs));
        self.tabs += 1;
        let hit = text_rect.expand2(vec2(TAB_GAP * 0.5, 0.0));
        let response = self.ui.interact(hit, id, Sense::CLICK);
        let (font, color) = if active {
            (fonts::bold(TAB_SIZE), theme::TEXT_PRIMARY)
        } else if response.hovered() {
            (fonts::text(TAB_SIZE), theme::TEXT_PRIMARY)
        } else {
            (fonts::text(TAB_SIZE), theme::TEXT_MUTED)
        };
        let line = Line {
            font,
            color,
            rows: 1,
            align: Align::Center,
        };
        let middle = Rect::from_center_size(text_rect.center(), vec2(width, TAB_SIZE * 1.36));
        paint_text(self.ui, middle, text, line);
        if active {
            let painter = self.ui.painter();
            let line = Rect::from_min_max(
                pos2(text_rect.left(), text_rect.bottom() - 3.0),
                text_rect.max,
            );
            painter.rect_filled(line, CornerRadius::same(1), accent);
        }
        response.clicked()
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

/// One choice of a filter. Only the chosen one has a ground, tinted with
/// `accent`.
pub(in crate::app) fn chip(
    ui: &mut egui::Ui,
    text: &str,
    active: bool,
    accent: Accent,
) -> Response {
    let size = vec2(chip_width(ui, text, active), CHIP_HEIGHT);
    let (rect, response) = ui.allocate_exact_size(size, Sense::CLICK);
    paint_chip(ui, rect, &response, text, active.then_some(accent));
    response
}

fn paint_chip(ui: &egui::Ui, rect: Rect, response: &Response, text: &str, active: Option<Accent>) {
    let round = CornerRadius::same((CHIP_HEIGHT * 0.5) as u8);
    let (fill, color) = if let Some(accent) = active {
        (Some(accent.mark.gamma_multiply(0.24)), accent.text)
    } else if response.hovered() {
        (Some(theme::CONTROL_FILL_HOVER), theme::TEXT_PRIMARY)
    } else {
        (None, theme::TEXT_MUTED)
    };
    if let Some(fill) = fill {
        ui.painter().rect_filled(rect, round, fill);
    }
    let font = chip_font(active.is_some());
    ui.painter()
        .text(rect.center(), Align2::CENTER_CENTER, text, font, color);
}
