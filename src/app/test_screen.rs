//! The whole app without a window, used by its visible texts.

use super::runtime::{AppRuntime, StartupReveal};
use super::SuiSuiViewApp;
use crate::core::i18n::Language;
use crate::core::state::StateStore;
use std::path::Path;

pub(in crate::app) struct Screen {
    pub(in crate::app) app: SuiSuiViewApp,
    ctx: egui::Context,
    texts: Vec<(String, egui::Pos2)>,
    time: f64,
    size: egui::Vec2,
}

impl Screen {
    pub(in crate::app) fn new(profile: &Path) -> Self {
        let ctx = egui::Context::default();
        super::platform::install_app_fonts(&ctx);
        let mut app = SuiSuiViewApp::new(
            AppRuntime::new(ctx.clone(), StartupReveal::HostManaged),
            StateStore::open_in(profile),
            None,
            None,
            None,
        );
        app.settings.language = Language::EnUs;
        let mut screen = Self {
            app,
            ctx,
            texts: Vec::new(),
            time: 0.0,
            size: egui::vec2(1400.0, 900.0),
        };
        screen.settle();
        screen
    }

    /// Menus are laid out in one frame and drawn in the next.
    pub(in crate::app) fn settle(&mut self) {
        for _ in 0..4 {
            self.frame(Vec::new());
        }
    }

    pub(in crate::app) fn resize(&mut self, size: egui::Vec2) {
        self.size = size;
        self.settle();
    }

    fn frame(&mut self, events: Vec<egui::Event>) {
        self.time += 0.1;
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, self.size)),
            time: Some(self.time),
            events,
            ..Default::default()
        };
        let app = &mut self.app;
        let output = self.ctx.run(input, |ctx| app.update_frame(ctx));
        self.texts.clear();
        for clipped in &output.shapes {
            collect(&clipped.shape, clipped.clip_rect, &mut self.texts);
        }
    }

    pub(in crate::app) fn shows(&self, text: &str) -> bool {
        self.position(text).is_some()
    }

    fn position(&self, text: &str) -> Option<egui::Pos2> {
        // What is drawn last is on top.
        let found = self
            .texts
            .iter()
            .rev()
            .find(|(shown, _)| shown.contains(text));
        found.map(|(_, position)| *position)
    }

    pub(in crate::app) fn press(&mut self, key: egui::Key) {
        // The keyboard sends what a key writes along with it.
        let text = match key {
            egui::Key::Slash => Some("/"),
            _ => None,
        };
        let key = |pressed| egui::Event::Key {
            key,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        let text = text.map(|text| egui::Event::Text(text.to_owned()));
        self.frame([key(true)].into_iter().chain(text).collect());
        self.frame(vec![key(false)]);
        self.settle();
    }

    pub(in crate::app) fn write(&mut self, text: &str) {
        self.frame(vec![egui::Event::Text(text.to_owned())]);
        self.settle();
    }

    pub(in crate::app) fn click(&mut self, text: &str) {
        let Some(pos) = self.position(text) else {
            let shown: Vec<&str> = self.texts.iter().map(|(shown, _)| shown.as_str()).collect();
            panic!("{text:?} is not on the screen: {shown:?}");
        };
        let button = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        self.frame(vec![egui::Event::PointerMoved(pos)]);
        self.frame(vec![button(true)]);
        self.frame(vec![button(false)]);
        self.settle();
    }
}

fn collect(shape: &egui::Shape, clip: egui::Rect, texts: &mut Vec<(String, egui::Pos2)>) {
    match shape {
        egui::Shape::Text(text) => {
            let center = text.pos + text.galley.rect.center().to_vec2();
            if clip.contains(center) {
                texts.push((text.galley.text().to_owned(), center));
            }
        }
        egui::Shape::Vec(shapes) => {
            for shape in shapes {
                collect(shape, clip, texts);
            }
        }
        _ => {}
    }
}
