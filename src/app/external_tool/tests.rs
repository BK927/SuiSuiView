//! The tool is played by `cmd.exe`, which copies a prepared picture into the
//! output folder, so runs go through a real process and real files.
use super::runner::{remove_stale_runs, ToolRun};
use super::*;
use crate::app::runtime::{AppRuntime, StartupReveal};
use crate::app::viewer::PageVisual;
use crate::core::source::{BookSource, SourceError};
use crate::core::state::{StateStore, WgpuUpscaleMethod};
use crate::core::worker::DecodeBackend;
use std::time::{SystemTime, UNIX_EPOCH};

struct TestDir(PathBuf);

impl TestDir {
    fn new(name: &str) -> Self {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("suisuiview tool {name} {stamp}"));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The connection of github.com/BK927/suisuiview-mangajanai, without its text.
const CONNECTION: &str = r#"{
  "connection": 1,
  "id": "mangajanai",
  "name": "MangaJaNai",
  "kind": "upscale",
  "homepage": "https://github.com/the-database/MangaJaNaiCLI",
  "program": "mangajanai.exe",
  "run": ["{in}", "-o", "{out}", "--no-config", "--preset", "manga", "--format", "png"],
  "network": false
}"#;

fn connection_with(run: &[&str]) -> ToolConnection {
    let mut document: serde_json::Value = serde_json::from_str(CONNECTION).unwrap();
    document["run"] = serde_json::json!(run);
    ToolConnection::parse(document.to_string().as_bytes()).unwrap()
}

fn gray(size: [usize; 2], value: u8) -> ToolImage {
    ToolImage {
        pixels: PagePixels::Luma(Arc::new(vec![value; size[0] * size[1]])),
        size,
    }
}

#[cfg(windows)]
mod runs {
    use super::*;

    fn cmd() -> PathBuf {
        PathBuf::from(std::env::var_os("ComSpec").expect("ComSpec"))
    }

    fn run(
        root: &Path,
        arguments: &[&str],
        pages: &[ToolImage],
        timeout: Duration,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Vec<Result<ToolImage, String>>, ToolError> {
        let connection = connection_with(arguments);
        ToolRun {
            connection: &connection,
            program: &cmd(),
            work_root: root,
            timeout,
        }
        .run(pages, cancelled)
    }

    fn folder_is_empty(root: &Path) -> bool {
        std::fs::read_dir(root).unwrap().next().is_none()
    }

    #[test]
    fn a_run_returns_the_pictures_and_leaves_no_page_on_disk() {
        let dir = TestDir::new("run");
        let work = dir.0.join("work");
        let made = dir.0.join("000.png");
        image::GrayImage::from_pixel(8, 12, image::Luma([90]))
            .save(&made)
            .unwrap();
        let made = made.display().to_string();
        // The second page's picture never comes; the first must still arrive.
        let results = run(
            &work,
            &[
                "/d",
                "/c",
                "if",
                "exist",
                "{in}\\001.png",
                "copy",
                &made,
                "{out}\\000.png",
            ],
            &[gray([4, 6], 10), gray([4, 6], 20)],
            Duration::from_secs(20),
            &|| false,
        )
        .unwrap();
        let first = results[0].as_ref().unwrap();
        assert_eq!(first.size, [8, 12]);
        assert!(first.pixels.is_luma());
        assert_eq!(first.pixels.as_slice(), vec![90; 96]);
        assert!(results[1].is_err());
        assert!(folder_is_empty(&work));
    }

    #[test]
    fn a_picture_of_another_shape_is_not_accepted() {
        let dir = TestDir::new("shape");
        let made = dir.0.join("wrong.png");
        image::GrayImage::new(80, 80).save(&made).unwrap();
        let made = made.display().to_string();
        let result = run(
            &dir.0.join("work"),
            &["/d", "/c", "copy", &made, "{out}\\000.png", "&rem", "{in}"],
            &[gray([40, 60], 10)],
            Duration::from_secs(20),
            &|| false,
        );
        assert!(matches!(result, Err(ToolError::NoPicture(_))));
    }

    #[test]
    fn a_failing_program_reports_its_own_words() {
        let dir = TestDir::new("fail");
        let result = run(
            &dir.0.join("work"),
            &["/d", "/c", "echo", "out of memory", "&rem", "{in}", "{out}"],
            &[gray([4, 6], 10)],
            Duration::from_secs(20),
            &|| false,
        );
        let Err(ToolError::NoPicture(reason)) = result else {
            panic!("expected no picture");
        };
        assert!(reason.contains("out of memory"), "{reason}");
    }

    #[test]
    fn a_hung_or_unwanted_run_is_ended_and_cleaned_up() {
        let dir = TestDir::new("hang");
        let work = dir.0.join("work");
        let wait = [
            "/d",
            "/c",
            "ping",
            "-n",
            "30",
            "127.0.0.1",
            "&rem",
            "{in}",
            "{out}",
        ];
        let started = Instant::now();
        let pages = [gray([4, 6], 10)];
        let hung = run(&work, &wait, &pages, Duration::from_millis(300), &|| false);
        assert!(matches!(hung, Err(ToolError::TimedOut)));
        let begun = Instant::now();
        let unwanted = run(&work, &wait, &pages, Duration::from_secs(25), &|| {
            begun.elapsed() > Duration::from_millis(300)
        });
        assert!(matches!(unwanted, Err(ToolError::Cancelled)));
        assert!(started.elapsed() < Duration::from_secs(15));
        assert!(folder_is_empty(&work));
    }

    #[test]
    fn a_missing_program_is_a_start_error() {
        let dir = TestDir::new("missing");
        let connection = connection_with(&["{in}", "{out}"]);
        let result = ToolRun {
            connection: &connection,
            program: &dir.0.join("gone.exe"),
            work_root: &dir.0.join("work"),
            timeout: Duration::from_secs(5),
        }
        .run(&[gray([4, 6], 10)], &|| false);
        assert!(matches!(result, Err(ToolError::Start(_))));
    }
}

#[test]
fn only_old_run_folders_are_removed() {
    let dir = TestDir::new("stale");
    let ours = dir.0.join("run-1-0");
    let other = dir.0.join("keep-me");
    std::fs::create_dir(&ours).unwrap();
    std::fs::create_dir(&other).unwrap();
    remove_stale_runs(&dir.0, SystemTime::now());
    assert!(ours.exists());
    remove_stale_runs(&dir.0, SystemTime::now() + Duration::from_secs(3600));
    assert!(!ours.exists());
    assert!(other.exists());
}

struct Pages(PathBuf);

impl BookSource for Pages {
    fn title(&self) -> &str {
        "pages"
    }
    fn source_path(&self) -> &Path {
        &self.0
    }
    fn book_id(&self) -> &str {
        "tool-pages"
    }
    fn page_count(&self) -> usize {
        4
    }
    fn page_name(&self, index: usize) -> Option<&str> {
        ["0.png", "1.png", "2.png", "3.png"].get(index).copied()
    }
    fn read_page(&self, _index: usize) -> Result<Vec<u8>, SourceError> {
        unreachable!("decoded pages are inserted directly")
    }
}

const PAGE: [usize; 2] = [40, 60];

/// A book of small pages shown at twice their size, with the tool turned on.
fn app_with_enlarged_pages(dir: &TestDir, ctx: &egui::Context) -> SuiSuiViewApp {
    let mut app = SuiSuiViewApp::new(
        AppRuntime::new(ctx.clone(), StartupReveal::HostManaged),
        StateStore::open_in(&dir.0),
        None,
        None,
        None,
    );
    app.gpu_effects_available = true;
    app.gpu_target_format = Some(wgpu::TextureFormat::Bgra8Unorm);
    app.settings.renderer_mode = RendererMode::Wgpu;
    let connection = ToolConnection::parse(CONNECTION.as_bytes()).unwrap();
    app.settings.add_tool_connection(connection);
    app.settings.upscale_tool = "mangajanai".to_owned();
    app.settings
        .tool_programs
        .insert("mangajanai".to_owned(), "C:/no such tool.exe".to_owned());
    app.fit_mode = FitMode::FitPage;
    app.view_mode = ViewMode::Single;
    app.session.source = Some(Arc::new(Pages(dir.0.join("book.cbz"))));
    app.session.book_id = Some("tool-pages".to_owned());
    for index in 0..4 {
        let key = app
            .page_key_at(index, app.session.target_long_edge)
            .unwrap();
        let page = PreparedPage {
            pixels: PagePixels::Luma(Arc::new(vec![50; PAGE[0] * PAGE[1]])),
            original_width: PAGE[0],
            original_height: PAGE[1],
            display_width: PAGE[0],
            display_height: PAGE[1],
            byte_size: PAGE[0] * PAGE[1],
            target_long_edge: app.session.target_long_edge,
            decode_backend: DecodeBackend::ImageCrate,
            notice: None,
            is_animated: false,
        };
        app.session
            .page_metrics
            .insert(key.page_id, super::super::PageMetrics::from_page(&page));
        app.session.decoded_pages.put(key, Arc::new(page));
    }
    app.session.painted_zoom = Some(2.0);
    app
}

fn candidates(app: &SuiSuiViewApp) -> usize {
    app.tool_candidates(&app.visible_page_indices()).len()
}

#[test]
fn a_connected_tool_gets_pages_the_cpu_has_not_enlarged() {
    let dir = TestDir::new("owner");
    let ctx = egui::Context::default();
    let mut app = app_with_enlarged_pages(&dir, &ctx);
    app.settings.wgpu_upscale_method = WgpuUpscaleMethod::None;
    assert!(!app.decode_options().allow_display_upscale);
    let stand_in = app.active_wgpu_upscale_method();
    assert_eq!(stand_in, WgpuUpscaleMethod::RECOMMENDED);
    app.settings.wgpu_upscale_method = WgpuUpscaleMethod::WgslBilinear;
    let chosen = app.active_wgpu_upscale_method();
    assert_eq!(chosen, WgpuUpscaleMethod::WgslBilinear);

    app.settings.wgpu_upscale_method = WgpuUpscaleMethod::None;
    app.settings.upscale_tool.clear();
    assert!(app.decode_options().allow_display_upscale);
    assert_eq!(app.active_wgpu_upscale_method(), WgpuUpscaleMethod::None);
}

/// Delivers a finished run for page 0 as if the program had made it.
fn finish_run(app: &mut SuiSuiViewApp, ctx: &egui::Context, book: u64) {
    let tool = app.external_tool.tool.clone().expect("the tool is on");
    let key = app.page_key_at(0, app.session.target_long_edge).unwrap();
    app.external_tool.job.request(ctx, move || FinishedRun {
        tool,
        book,
        pages: vec![(key.into(), PAGE)],
        result: Ok(vec![Ok(gray([80, 120], 200))]),
    });
    let deadline = Instant::now() + Duration::from_secs(20);
    while app.external_tool.job.pending() {
        assert!(Instant::now() < deadline, "the run was not delivered");
        std::thread::sleep(Duration::from_millis(2));
        app.collect_tool_run();
    }
}

fn painted(app: &mut SuiSuiViewApp, ctx: &egui::Context) -> ([usize; 2], u64, egui::Vec2) {
    let target = app.session.target_long_edge;
    match app.page_visual(ctx, 0, target) {
        PageVisual::ReadyGpu {
            image_size,
            source_key,
            size,
            ..
        } => (image_size, source_key.book, size),
        _ => panic!("expected the page on the GPU path"),
    }
}

#[test]
fn only_pages_shown_larger_than_their_source_are_handed_over() {
    let dir = TestDir::new("candidates");
    let ctx = egui::Context::default();
    let mut app = app_with_enlarged_pages(&dir, &ctx);
    assert_eq!(candidates(&app), 1);
    // The next two turns, but not the third.
    assert_eq!(app.next_turns_indices(), [1, 2]);

    app.session.painted_zoom = Some(0.8);
    assert_eq!(candidates(&app), 0, "a reduced page needs no upscaler");
    app.session.painted_zoom = Some(1.0);
    assert_eq!(candidates(&app), 0, "neither does a page at its own size");
}

#[test]
fn the_picture_replaces_the_pixels_but_not_the_layout() {
    let dir = TestDir::new("replace");
    let ctx = egui::Context::default();
    let mut app = app_with_enlarged_pages(&dir, &ctx);
    // Decoding stays the same without the tool, so turning it off shows the
    // same decoded page.
    app.settings.wgpu_upscale_method = WgpuUpscaleMethod::WgslBilinear;
    app.drive_external_tool(&ctx);
    let (size, source, layout) = painted(&mut app, &ctx);
    assert_eq!(size, PAGE, "the page appears before the tool is done");

    let book = app.gpu_paint_book_key();
    finish_run(&mut app, &ctx, book);
    let (tool_size, tool_source, tool_layout) = painted(&mut app, &ctx);
    assert_eq!(tool_size, [80, 120]);
    assert_eq!(tool_layout, layout);
    assert_ne!(tool_source, source, "GPU caches must tell the two apart");
    assert_eq!(app.tool_status(), ToolStatus::Shown);

    // Holding "uncorrected", inspecting true pixels or turning the tool off
    // shows the page itself; turning it on again needs no new run.
    app.adjustments.uncorrected = true;
    assert_eq!(painted(&mut app, &ctx).0, PAGE);
    app.adjustments.uncorrected = false;
    let key = app.page_key_at(0, app.session.target_long_edge).unwrap();
    let page = app.session.decoded_pages.peek(&key).cloned().unwrap();
    app.fit_mode = FitMode::Original;
    assert!(app.tool_picture(key, &page, 0).is_none());
    app.fit_mode = FitMode::FitPage;
    assert!(app.tool_picture(key, &page, 0).is_some());
    app.settings.upscale_tool.clear();
    app.drive_external_tool(&ctx);
    assert_eq!(painted(&mut app, &ctx).0, PAGE);
    app.settings.upscale_tool = "mangajanai".to_owned();
    app.drive_external_tool(&ctx);
    assert_eq!(painted(&mut app, &ctx).0, [80, 120]);
}

/// The same program with other arguments makes other pictures.
#[test]
fn a_replaced_connection_starts_over() {
    let dir = TestDir::new("replaced");
    let ctx = egui::Context::default();
    let mut app = app_with_enlarged_pages(&dir, &ctx);
    app.settings.wgpu_upscale_method = WgpuUpscaleMethod::WgslBilinear;
    app.drive_external_tool(&ctx);
    let book = app.gpu_paint_book_key();
    finish_run(&mut app, &ctx, book);
    assert_eq!(painted(&mut app, &ctx).0, [80, 120]);

    app.settings
        .add_tool_connection(connection_with(&["{in}", "{out}", "--other"]));
    assert!(app.settings.upscale_tool.is_empty());
    app.settings.upscale_tool = "mangajanai".to_owned();
    app.drive_external_tool(&ctx);
    assert_eq!(painted(&mut app, &ctx).0, PAGE);
}

#[test]
fn a_late_picture_of_another_book_is_dropped() {
    let dir = TestDir::new("late");
    let ctx = egui::Context::default();
    let mut app = app_with_enlarged_pages(&dir, &ctx);
    app.drive_external_tool(&ctx);
    let other_book = app.gpu_paint_book_key() ^ 1;
    finish_run(&mut app, &ctx, other_book);
    assert_eq!(painted(&mut app, &ctx).0, PAGE);
}

#[test]
fn a_program_that_cannot_start_rests_until_it_is_turned_on_again() {
    let dir = TestDir::new("rest");
    let ctx = egui::Context::default();
    let mut app = app_with_enlarged_pages(&dir, &ctx);
    app.rest_tool(ToolError::Start("gone".to_owned()));
    app.external_tool.tool =
        chosen_upscaler(&app.settings).map(|(connection, program)| ToolChoice {
            connection: connection.clone(),
            program,
        });
    app.drive_external_tool(&ctx);
    std::thread::sleep(QUIET);
    app.drive_external_tool(&ctx);
    assert!(
        !app.external_tool.job.pending(),
        "a resting tool must not run"
    );
    assert!(matches!(app.tool_status(), ToolStatus::Paused(_)));

    app.settings.upscale_tool.clear();
    app.drive_external_tool(&ctx);
    app.settings.upscale_tool = "mangajanai".to_owned();
    app.drive_external_tool(&ctx);
    assert_eq!(app.tool_status(), ToolStatus::Working);
}

/// One frame of the whole app, without a window.
fn frame(app: &mut SuiSuiViewApp, ctx: &egui::Context) {
    frame_with_drop(app, ctx, None);
}

/// Returns every text the frame drew.
fn frame_with_drop(
    app: &mut SuiSuiViewApp,
    ctx: &egui::Context,
    dropped: Option<PathBuf>,
) -> String {
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1000.0, 800.0),
        )),
        dropped_files: dropped
            .map(|path| egui::DroppedFile {
                path: Some(path),
                ..Default::default()
            })
            .into_iter()
            .collect(),
        ..Default::default()
    };
    fn collect(shape: &egui::Shape, texts: &mut String) {
        match shape {
            egui::Shape::Text(text) => {
                texts.push_str(text.galley.text());
                texts.push('\n');
            }
            egui::Shape::Vec(shapes) => shapes.iter().for_each(|shape| collect(shape, texts)),
            _ => {}
        }
    }
    let output = ctx.run(input, |ctx| app.update_frame(ctx));
    let mut texts = String::new();
    for clipped in &output.shapes {
        collect(&clipped.shape, &mut texts);
    }
    texts
}

/// Dropping the file from a repository is all it takes to add a tool, and
/// nothing runs until the user has chosen its program and turned it on.
#[test]
fn a_dropped_connection_file_is_added_turned_off_and_shown() {
    let dir = TestDir::new("drop");
    let ctx = egui::Context::default();
    let mut app = app_with_enlarged_pages(&dir, &ctx);
    app.settings = Default::default();
    app.settings.language = crate::core::state::Language::EnUs;
    app.settings.renderer_mode = RendererMode::Wgpu;
    let settings = app.settings.clone();
    app.settings = app.store.update_settings(settings).unwrap();
    let file = dir.0.join("mangajanai.JSON");

    // Any other JSON file is a file to open, as before.
    std::fs::write(&file, r#"{"name": "something else"}"#).unwrap();
    assert!(!app.add_dropped_connection(&ctx, &file));
    assert!(!app.settings_open);

    // A broken connection says what is wrong with it.
    std::fs::write(&file, CONNECTION.replace("{out}", "out")).unwrap();
    frame_with_drop(&mut app, &ctx, Some(file.clone()));
    assert!(app.settings.tool_connections.is_empty());
    let texts = (0..3).fold(String::new(), |_, _| frame_with_drop(&mut app, &ctx, None));
    assert!(texts.contains("run must contain {out}"), "{texts}");

    std::fs::write(&file, CONNECTION).unwrap();
    frame_with_drop(&mut app, &ctx, Some(file));
    assert!(app.settings_open);
    assert_eq!(app.settings.tool_connections.len(), 1);
    assert_eq!(app.store.settings().tool_connections.len(), 1);
    assert!(app.settings.upscale_tool.is_empty());
    assert!(chosen_upscaler(&app.settings).is_none());
    let texts = (0..3).fold(String::new(), |_, _| frame_with_drop(&mut app, &ctx, None));
    for shown in [
        "Added the connection for MangaJaNai",
        "mangajanai.exe {in} -o {out} --no-config --preset manga --format png",
        "No program chosen yet",
    ] {
        assert!(texts.contains(shown), "{shown} is missing in {texts}");
    }
}

#[test]
fn frames_alone_start_the_tool_and_show_its_picture_at_once() {
    let dir = TestDir::new("frames");
    let ctx = egui::Context::default();
    let mut app = app_with_enlarged_pages(&dir, &ctx);
    // The app opens and decodes real files, and without a GPU upscaler. Pages
    // handed in at their own size hid that the CPU had enlarged them.
    app.settings.wgpu_upscale_method = WgpuUpscaleMethod::None;
    let folder = dir.0.join("pages");
    std::fs::create_dir(&folder).unwrap();
    for page in 0..4 {
        image::GrayImage::from_pixel(PAGE[0] as u32, PAGE[1] as u32, image::Luma([50]))
            .save(folder.join(format!("{page}.png")))
            .unwrap();
    }
    app.open_path(folder);
    let deadline = Instant::now() + Duration::from_secs(30);
    // The program does not exist, so a started run ends in a rest.
    while !matches!(app.tool_status(), ToolStatus::Paused(ToolError::Start(_))) {
        assert!(Instant::now() < deadline, "no run: {:?}", app.tool_status());
        std::thread::sleep(Duration::from_millis(5));
        frame(&mut app, &ctx);
    }

    let tool = app.external_tool.tool.clone().unwrap();
    let book = app.gpu_paint_book_key();
    let target = app.session.target_long_edge;
    let [shown, other] =
        [0, 3].map(|page| ToolPageKey::from(app.page_key_at(page, target).unwrap()));
    let (delivered, wait) = crossbeam_channel::bounded(1);
    app.external_tool.job.request(&ctx, move || {
        let run = FinishedRun {
            tool,
            book,
            pages: vec![(shown, PAGE), (other, PAGE)],
            result: Ok(vec![Ok(gray([80, 120], 200)), Ok(gray([80, 120], 200))]),
        };
        delivered.send(()).unwrap();
        run
    });
    wait.recv_timeout(Duration::from_secs(20)).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    frame(&mut app, &ctx);
    // `other` was stored last, so only painting can have put `shown` first.
    let latest = app.session.tool_pages.pictures.iter().next();
    assert!(latest.is_some_and(|(key, _)| *key == shown));
}

/// Escape closes a menu or leaves a text field; only the next one quits.
#[test]
fn escape_quits_only_when_nothing_else_is_open() {
    let dir = TestDir::new("escape");
    let ctx = egui::Context::default();
    let mut app = app_with_enlarged_pages(&dir, &ctx);
    assert!(app.settings.esc_to_quit);
    let escape = |app: &mut SuiSuiViewApp| {
        let input = egui::RawInput {
            events: vec![egui::Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
            ..Default::default()
        };
        let _ = ctx.run(input, |ctx| app.update_frame(ctx));
        std::mem::take(&mut app.close_requested)
    };
    app.was_typing = true;
    assert!(!escape(&mut app), "a text field had the keyboard");
    egui::Popup::open_id(&ctx, egui::Id::new("a menu"));
    assert!(!escape(&mut app), "a menu was open");
    // egui forgets a menu that was not drawn again.
    for _ in 0..2 {
        frame(&mut app, &ctx);
    }
    assert!(escape(&mut app), "nothing was open any more");
}
