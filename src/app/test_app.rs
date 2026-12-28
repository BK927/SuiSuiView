//! The app with a synthetic book, and passes over its viewer, shared by the
//! tests of every part of the app.

use super::runtime::{AppRuntime, StartupReveal};
use super::{OpenOrigin, SuiSuiViewApp, ViewMode};
use crate::core::source::BookSource;
use crate::core::state::{FitMode, StateStore};
use crate::core::worker::{DecodeBackend, PagePixels, PreparedPage};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

pub(in crate::app) fn dummy_page(target_long_edge: u32) -> Arc<PreparedPage> {
    Arc::new(PreparedPage {
        pixels: PagePixels::Rgba(Arc::new(vec![255, 255, 255, 255])),
        original_width: 1,
        original_height: 1,
        display_width: 1,
        display_height: 1,
        byte_size: 4,
        target_long_edge,
        decode_backend: DecodeBackend::ImageCrate,
        notice: None,
        is_animated: false,
    })
}

pub(in crate::app) fn temp_test_dir(name: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("suisuiview-app-{name}-{stamp}"));
    fs::create_dir_all(&dir).unwrap();
    dir
}

pub(in crate::app) struct StripTestBook {
    pub(in crate::app) path: PathBuf,
    pub(in crate::app) id: String,
    pub(in crate::app) count: usize,
}

impl BookSource for StripTestBook {
    fn title(&self) -> &str {
        &self.id
    }
    fn source_path(&self) -> &Path {
        &self.path
    }
    fn book_id(&self) -> &str {
        &self.id
    }
    fn page_count(&self) -> usize {
        self.count
    }
    fn page_name(&self, index: usize) -> Option<&str> {
        (index < self.count).then_some("page.png")
    }
    fn read_page(&self, _index: usize) -> Result<Vec<u8>, crate::core::source::SourceError> {
        unreachable!("strip scroll tests do not decode page bytes")
    }
}

pub(in crate::app) fn strip_test_app(
    profile_dir: &Path,
    book_id: &str,
    page_count: usize,
    auto_save: bool,
) -> (SuiSuiViewApp, egui::Context, PathBuf) {
    let ctx = egui::Context::default();
    let store = StateStore::open_in(profile_dir);
    let book_path = profile_dir.join(book_id);
    let mut app = SuiSuiViewApp::new(
        AppRuntime::new(ctx.clone(), StartupReveal::HostManaged),
        store,
        None,
        None,
        None,
    );
    app.session.source = Some(Arc::new(StripTestBook {
        path: book_path.clone(),
        id: book_id.to_owned(),
        count: page_count,
    }));
    app.session.book_id = Some(book_id.to_owned());
    app.session.opened_path = Some(book_path.clone());
    app.session.open_origin = Some(OpenOrigin::ZipCbz);
    app.settings.auto_save_reading_position = auto_save;
    app.view_mode = ViewMode::VerticalStrip;
    app.fit_mode = FitMode::FitWidth;
    app.last_viewer_size_points = Some(egui::vec2(1000.0, 800.0));
    (app, ctx, book_path)
}

pub(in crate::app) const VIEWER: egui::Rect =
    egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1000.0, 800.0));
/// The centre of the right page arrow in `VIEWER`.
pub(in crate::app) const NEXT_ARROW: egui::Pos2 = egui::pos2(958.0, 400.0);

/// One pass over the viewer and the edge prompt, in `update_frame`'s order,
/// optionally under a modal layer like the delete dialog's.
pub(in crate::app) fn viewer_pass(
    app: &mut SuiSuiViewApp,
    ctx: &egui::Context,
    events: Vec<egui::Event>,
    time: f64,
    covered: bool,
) -> Vec<egui::ViewportCommand> {
    let input = egui::RawInput {
        screen_rect: Some(VIEWER),
        time: Some(time),
        events,
        ..Default::default()
    };
    let output = ctx.run(input, |ctx| {
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show(ctx, |ui| app.show_viewer(ui, ctx));
        app.show_edge_prompt(ctx);
        if covered {
            egui::Area::new(egui::Id::new("test-modal"))
                .fixed_pos(VIEWER.min)
                .order(egui::Order::Foreground)
                .show(ctx, |ui| {
                    ui.allocate_exact_size(VIEWER.size(), egui::Sense::click());
                });
        }
    });
    output
        .viewport_output
        .into_values()
        .flat_map(|viewport| viewport.commands)
        .collect()
}

/// Move to `pos`, press and release, 50 ms apart from `time` on.
pub(in crate::app) fn click_viewer(
    app: &mut SuiSuiViewApp,
    ctx: &egui::Context,
    pos: egui::Pos2,
    time: f64,
    covered: bool,
) -> Vec<egui::ViewportCommand> {
    let button = |pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    // egui routes a press by the widgets of the pass before it.
    let mut commands = viewer_pass(
        app,
        ctx,
        vec![egui::Event::PointerMoved(pos)],
        time,
        covered,
    );
    commands.extend(viewer_pass(
        app,
        ctx,
        vec![button(true)],
        time + 0.05,
        covered,
    ));
    commands.extend(viewer_pass(
        app,
        ctx,
        vec![button(false)],
        time + 0.10,
        covered,
    ));
    commands
}

pub(in crate::app) fn maximizes(commands: &[egui::ViewportCommand]) -> bool {
    commands
        .iter()
        .any(|command| matches!(command, egui::ViewportCommand::Maximized(_)))
}
