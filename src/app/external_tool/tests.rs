//! The tool is played by `cmd.exe`, which copies a prepared picture into the
//! output folder, so runs go through a real process and real files.
use super::runner::{remove_stale_runs, ToolRun};
use super::*;
use crate::app::add_plugin::{PluginWindow, Step};
use crate::app::runtime::{AppRuntime, StartupReveal};
use crate::app::viewer::PageVisual;
use crate::core::plugin::manifest::PluginManifest;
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

/// The plugin of github.com/BK927/suisuiview-mangajanai, without its text.
const PLUGIN: &str = r#"{
  "id": "mangajanai",
  "name": "MangaJaNai",
  "version": "1.0.0",
  "protocol": "1",
  "homepage": "https://github.com/the-database/MangaJaNaiCLI",
  "program": "mangajanai.exe",
  "contributes": {
    "pageTools": [{
      "id": "upscale",
      "kind": "upscale",
      "scales": [2, 4],
      "run": ["{in}", "-o", "{out}", "--preset", "manga", "--scale", "{scale}"]
    }]
  }
}"#;
const KEY: &str = "mangajanai/upscale";

fn document() -> serde_json::Value {
    serde_json::from_str(PLUGIN).unwrap()
}

fn page_tool(document: &serde_json::Value) -> PageTool {
    let manifest = PluginManifest::parse(document.to_string().as_bytes()).unwrap();
    PageTool {
        plugin_id: manifest.id.clone(),
        name: manifest.name.clone(),
        program: ToolProgram::Installed(manifest.program.clone().unwrap()),
        tool: manifest.contributes.page_tools[0].clone(),
    }
}

fn tool_with(run: &[&str]) -> PageTool {
    let mut document = document();
    let tool = &mut document["contributes"]["pageTools"][0];
    tool["run"] = serde_json::json!(run);
    tool["scales"] = serde_json::json!([2]);
    page_tool(&document)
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
        let tool = tool_with(arguments);
        ToolRun {
            tool: &tool.tool,
            program: &cmd(),
            scale: 2,
            work_root: root,
            timeout,
        }
        .run(pages, cancelled, None)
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
    fn a_finished_picture_does_not_wait_for_the_other_pages() {
        let dir = TestDir::new("early");
        let made = dir.0.join("made.png");
        image::GrayImage::from_pixel(8, 12, image::Luma([90]))
            .save(&made)
            .unwrap();
        let whole = std::fs::read(&made).unwrap();
        let path = made.display().to_string();
        // Copies the first page's picture, then works on for `seconds`. The run
        // is cancelled at `limit`, or once `stop` pictures came.
        let run = |seconds: &str, stop: usize, limit: Duration| {
            let tool = tool_with(&[
                "/d",
                "/c",
                "copy",
                &path,
                "{out}\\000.png",
                "&",
                "ping",
                "-n",
                seconds,
                "127.0.0.1",
                "&rem",
                "{in}",
            ]);
            let came = std::cell::RefCell::new(Vec::new());
            let started = Instant::now();
            let result = ToolRun {
                tool: &tool.tool,
                program: &cmd(),
                scale: 2,
                work_root: &dir.0.join("work"),
                timeout: Duration::from_secs(60),
            }
            .run(
                &[gray([4, 6], 10), gray([4, 6], 20)],
                &|| came.borrow().len() >= stop || started.elapsed() > limit,
                Some(&mut |index, picture: ToolImage| {
                    came.borrow_mut().push((index, picture.size));
                }),
            );
            (came.into_inner(), result)
        };
        let long = Duration::from_secs(40);
        let (came, result) = run("60", 1, long);
        assert_eq!(came, [(0, [8, 12])]);
        assert!(matches!(result, Err(ToolError::Cancelled)));

        // The page that came early is not told again, the other one is missing.
        let (came, result) = run("4", 2, long);
        assert_eq!(came.len(), 1);
        let left = result.expect("the program made a picture");
        assert!(left.len() == 1 && left[0].is_err());

        // Not while it is being written, nor when it has the wrong size.
        let short = Duration::from_secs(1);
        std::fs::write(&made, &whole[..whole.len() - 1]).unwrap();
        assert!(run("60", 1, short).0.is_empty());
        image::GrayImage::new(4, 6).save(&made).unwrap();
        assert!(run("60", 1, short).0.is_empty());
    }

    /// The next run waits for this one, so a program that hangs at its end must
    /// not hold it up until the timeout.
    #[test]
    fn a_program_with_nothing_more_to_give_is_ended() {
        let dir = TestDir::new("linger");
        let made = dir.0.join("made.png");
        image::GrayImage::from_pixel(8, 12, image::Luma([90]))
            .save(&made)
            .unwrap();
        let path = made.display().to_string();
        let tool = tool_with(&[
            "/d",
            "/c",
            "copy",
            &path,
            "{out}\\000.png",
            "&",
            "ping",
            "-n",
            "60",
            "127.0.0.1",
            "&rem",
            "{in}",
        ]);
        let mut came = 0;
        let started = Instant::now();
        let left = ToolRun {
            tool: &tool.tool,
            program: &cmd(),
            scale: 2,
            work_root: &dir.0.join("work"),
            timeout: Duration::from_secs(40),
        }
        .run(
            &[gray([4, 6], 10)],
            &|| false,
            Some(&mut |_: usize, _: ToolImage| came += 1),
        )
        .expect("the program made its picture");
        assert!(left.is_empty());
        assert_eq!(came, 1);
        assert!(started.elapsed() < Duration::from_secs(15));
    }

    /// The app asked for 2x; another shape or another scale is not that.
    #[test]
    fn only_the_page_at_the_scale_asked_for_is_accepted() {
        let dir = TestDir::new("shape");
        let made = dir.0.join("made.png");
        let path = made.display().to_string();
        for (size, accepted) in [
            ((80, 120), true),
            ((81, 118), true),
            ((80, 80), false),
            ((160, 240), false),
            ((40, 60), false),
        ] {
            image::GrayImage::new(size.0, size.1).save(&made).unwrap();
            let result = run(
                &dir.0.join("work"),
                &["/d", "/c", "copy", &path, "{out}\\000.png", "&rem", "{in}"],
                &[gray([40, 60], 10)],
                Duration::from_secs(20),
                &|| false,
            );
            assert_eq!(result.is_ok(), accepted, "{size:?}");
        }
    }

    #[test]
    fn a_color_file_of_a_gray_page_stays_gray() {
        let dir = TestDir::new("gray");
        let made = dir.0.join("made.png");
        image::RgbImage::from_pixel(8, 12, image::Rgb([90, 90, 90]))
            .save(&made)
            .unwrap();
        let made = made.display().to_string();
        let results = run(
            &dir.0.join("work"),
            &["/d", "/c", "copy", &made, "{out}\\000.png", "&rem", "{in}"],
            &[gray([4, 6], 10)],
            Duration::from_secs(20),
            &|| false,
        )
        .unwrap();
        let picture = results[0].as_ref().unwrap();
        assert!(picture.pixels.is_luma());
        assert_eq!(picture.pixels.as_slice(), vec![90; 96]);
    }

    /// A plugin whose program answers for the 256x384 test page at 2x only.
    fn half_working_plugin(dir: &TestDir) -> serde_json::Value {
        let made = dir.0.join("x2.png");
        image::GrayImage::new(512, 768).save(&made).unwrap();
        let made = made.display().to_string().replace("x2.png", "x{scale}.png");
        let mut document = document();
        document["contributes"]["pageTools"][0]["run"] =
            serde_json::json!(["/d", "/c", "copy", made, "{out}\\000.png", "&rem", "{in}"]);
        document
    }

    #[test]
    fn a_test_runs_every_scale_and_tells_them_apart() {
        let dir = TestDir::new("trial");
        let tool = page_tool(&half_working_plugin(&dir));
        let results = test_tool(&tool.tool, &cmd(), &|| false);
        assert_eq!(results.len(), 2);
        assert!(matches!(results[0], (2, Ok(_))), "{results:?}");
        assert!(
            matches!(results[1], (4, Err(ToolError::NoPicture(_)))),
            "{results:?}"
        );
    }

    /// From the dropped file to the working tool: one file, one button.
    #[test]
    fn a_dropped_plugin_is_tested_added_and_turned_on() {
        // Turning a plugin on changes the runtime all tests share.
        let _runtime = crate::app::catalog::tests::runtime_lock();
        let dir = TestDir::new("drop");
        let ctx = egui::Context::default();
        let mut app = app_with_enlarged_pages(&dir, &ctx);
        app.settings = Default::default();
        app.settings.language = crate::core::state::Language::EnUs;
        app.settings.renderer_mode = RendererMode::Wgpu;
        let settings = app.settings.clone();
        app.settings = app.store.update_settings(settings).unwrap();
        let downloads = dir.0.join("downloads");
        std::fs::create_dir(&downloads).unwrap();
        let file = downloads.join("plugin.json");
        let texts = |app: &mut SuiSuiViewApp| {
            (0..3).fold(String::new(), |_, _| frame_with_drop(app, &ctx, None))
        };

        // Any other file is a file to open, as before.
        let other = downloads.join("package.json");
        std::fs::write(&other, r#"{"name": "something else"}"#).unwrap();
        assert!(!app.open_plugin_window(&ctx, &other));

        // A broken plugin says what is wrong with it.
        std::fs::write(&file, PLUGIN.replace("{out}", "out")).unwrap();
        frame_with_drop(&mut app, &ctx, Some(file.clone()));
        let shown = texts(&mut app);
        assert!(shown.contains("must contain {out}"), "{shown}");

        std::fs::write(&file, half_working_plugin(&dir).to_string()).unwrap();
        frame_with_drop(&mut app, &ctx, Some(file));
        let deadline = Instant::now() + Duration::from_secs(30);
        let step = |app: &SuiSuiViewApp| match &app.plugin_window {
            Some(PluginWindow::Add(add)) => Some(add.step.clone()),
            _ => None,
        };
        while step(&app) == Some(Step::Searching) {
            assert!(Instant::now() < deadline);
            texts(&mut app);
        }
        // The program is not there, and nothing happened on its own.
        assert_eq!(step(&app), Some(Step::Ready));
        let shown = texts(&mut app);
        for expected in ["Add MangaJaNai?", "mangajanai.exe", "Open download page"] {
            assert!(shown.contains(expected), "{expected} is missing in {shown}");
        }
        assert!(app.settings.enabled_plugins.is_empty());

        let plugins = dir.0.join("plugins");
        if let Some(PluginWindow::Add(add)) = &mut app.plugin_window {
            add.program = Some(cmd());
            add.plugins_dir = Some(plugins.clone());
        }
        app.confirm_plugin_window(&ctx);
        while app.plugin_window.is_some() {
            assert!(Instant::now() < deadline, "{:?}", step(&app));
            assert!(!matches!(
                step(&app),
                Some(Step::TestFailed(_) | Step::Failed(_))
            ));
            std::thread::sleep(Duration::from_millis(5));
            frame(&mut app, &ctx);
        }
        assert!(plugins.join("mangajanai").join("plugin.json").is_file());
        assert_eq!(app.settings.upscale_tool, KEY);
        assert_eq!(app.settings.enabled_plugins, ["mangajanai"]);
        assert_eq!(app.store.settings().upscale_tool, KEY);
        assert!(chosen_upscaler(&app.settings, &app.page_tools).is_some());
    }

    #[test]
    fn setup_is_offered_once_before_reporting_failure() {
        let dir = TestDir::new("setup-once");
        let ctx = egui::Context::default();
        let mut app = app_with_enlarged_pages(&dir, &ctx);
        app.settings = Default::default();
        app.settings.language = crate::core::state::Language::EnUs;

        let failing_plugin = |with_setup: bool| {
            let mut doc = document();
            doc["contributes"]["pageTools"][0]["scales"] = serde_json::json!([2]);
            doc["contributes"]["pageTools"][0]["run"] =
                serde_json::json!(["/d", "/c", "echo", "missing model", "&rem", "{in}", "{out}"]);
            if with_setup {
                doc["setup"] = serde_json::json!(["/d", "/c", "rem"]);
            }
            doc
        };

        // Without setup: first failure goes straight to TestFailed.
        let file = dir.0.join("plugin.json");
        std::fs::write(&file, failing_plugin(false).to_string()).unwrap();
        assert!(app.open_plugin_window(&ctx, &file));
        if let Some(PluginWindow::Add(add)) = &mut app.plugin_window {
            add.program = Some(cmd());
            add.step = Step::Ready;
        }
        app.confirm_plugin_window(&ctx);
        let deadline = Instant::now() + Duration::from_secs(20);
        while matches!(
            &app.plugin_window,
            Some(PluginWindow::Add(add)) if add.step == Step::Testing
        ) {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
            frame(&mut app, &ctx);
        }
        assert!(matches!(
            &app.plugin_window,
            Some(PluginWindow::Add(add)) if matches!(add.step, Step::TestFailed(_))
        ));

        // With setup: first failure offers NeedsSetup; after setup runs and
        // re-testing still fails, it reports TestFailed.
        std::fs::write(&file, failing_plugin(true).to_string()).unwrap();
        assert!(app.open_plugin_window(&ctx, &file));
        if let Some(PluginWindow::Add(add)) = &mut app.plugin_window {
            add.program = Some(cmd());
            add.step = Step::Ready;
        }
        app.confirm_plugin_window(&ctx);
        while matches!(
            &app.plugin_window,
            Some(PluginWindow::Add(add)) if add.step == Step::Testing
        ) {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
            frame(&mut app, &ctx);
        }
        assert!(matches!(
            &app.plugin_window,
            Some(PluginWindow::Add(add)) if matches!(add.step, Step::NeedsSetup(_)) && !add.setup_ran
        ));

        // Pressing Enter in NeedsSetup runs setup, then automatically re-tests
        // and lands on TestFailed.
        let enter = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1400.0, 800.0),
            )),
            events: vec![egui::Event::Key {
                key: egui::Key::Enter,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
            ..Default::default()
        };
        let _ = ctx.run(enter, |ctx| app.update_frame(ctx));
        while matches!(
            &app.plugin_window,
            Some(PluginWindow::Add(add)) if matches!(add.step, Step::SettingUp | Step::Testing)
        ) {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
            frame(&mut app, &ctx);
        }
        assert!(matches!(
            &app.plugin_window,
            Some(PluginWindow::Add(add)) if matches!(add.step, Step::TestFailed(_)) && add.setup_ran
        ));
    }

    #[test]
    fn a_wrong_picture_is_named_instead_of_the_progress() {
        let dir = TestDir::new("progress");
        let made = dir.0.join("small.png");
        image::GrayImage::new(5, 5).save(&made).unwrap();
        let made = made.display().to_string();
        let copy = ["/d", "/c", "copy", &made, "{out}\\000.png", "&rem", "{in}"];
        let work = dir.0.join("work");
        let limit = Duration::from_secs(20);
        let result = run(&work, &copy, &[gray([4, 6], 10)], limit, &|| false);
        let Err(ToolError::NoPicture(reason)) = result else {
            panic!("expected no picture");
        };
        assert!(reason.contains("the picture is 5x5"), "{reason}");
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
        let tool = tool_with(&["{in}", "{out}"]);
        let result = ToolRun {
            tool: &tool.tool,
            program: &dir.0.join("gone.exe"),
            scale: 2,
            work_root: &dir.0.join("work"),
            timeout: Duration::from_secs(5),
        }
        .run(&[gray([4, 6], 10)], &|| false, None);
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
        PAGE_NAMES.len()
    }
    fn page_name(&self, index: usize) -> Option<&str> {
        PAGE_NAMES.get(index).copied()
    }
    fn read_page(&self, _index: usize) -> Result<Vec<u8>, SourceError> {
        unreachable!("decoded pages are inserted directly")
    }
}

const PAGE: [usize; 2] = [40, 60];
const PAGE_NAMES: [&str; 10] = [
    "0.png", "1.png", "2.png", "3.png", "4.png", "5.png", "6.png", "7.png", "8.png", "9.png",
];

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
    app.page_tools.set(vec![page_tool(&document())]);
    app.settings.upscale_tool = KEY.to_owned();
    app.settings
        .tool_programs
        .insert("mangajanai".to_owned(), "C:/no such tool.exe".to_owned());
    app.fit_mode = FitMode::FitPage;
    app.view_mode = ViewMode::Single;
    app.session.source = Some(Arc::new(Pages(dir.0.join("book.cbz"))));
    app.session.book_id = Some("tool-pages".to_owned());
    for index in 0..PAGE_NAMES.len() {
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

fn visible_candidates(app: &SuiSuiViewApp) -> Vec<ToolPage> {
    let (tool, _) = chosen_upscaler(&app.settings, &app.page_tools).expect("the tool is on");
    app.tool_candidates(&tool.tool, &app.visible_page_indices())
}

fn candidates(app: &SuiSuiViewApp) -> usize {
    visible_candidates(app).len()
}

/// The scale the page on screen asks for.
fn asked_scale(app: &SuiSuiViewApp) -> Option<u32> {
    visible_candidates(app).first().map(|page| page.scale)
}

#[test]
fn a_connected_tool_gets_pages_the_cpu_has_not_enlarged() {
    let dir = TestDir::new("owner");
    let ctx = egui::Context::default();
    let mut app = app_with_enlarged_pages(&dir, &ctx);
    app.settings.wgpu_upscale_method = WgpuUpscaleMethod::None;
    assert!(!app.decode_options().allow_display_upscale);
    assert_eq!(app.active_wgpu_upscale_method(), PLAIN_ENLARGEMENT);

    // While the plugin upscaler is active (not paused), no built-in upscaler
    // stands in while waiting for its picture.
    app.settings.wgpu_upscale_method = WgpuUpscaleMethod::WgslFsr1EasuRcas;
    assert_eq!(app.active_wgpu_upscale_method(), PLAIN_ENLARGEMENT);
    app.settings.wgpu_upscale_method = WgpuUpscaleMethod::WgslAnime4kV32CnnX2M;
    assert_eq!(app.active_wgpu_upscale_method(), PLAIN_ENLARGEMENT);

    // Only when the plugin pauses does the chosen built-in upscaler take over,
    // while None keeps plain enlargement so decoded pages remain native-sized.
    app.rest_tool(ToolError::Start("gone".to_owned()));
    assert_eq!(
        app.active_wgpu_upscale_method(),
        WgpuUpscaleMethod::WgslAnime4kV32CnnX2M
    );
    app.settings.wgpu_upscale_method = WgpuUpscaleMethod::None;
    assert_eq!(app.active_wgpu_upscale_method(), PLAIN_ENLARGEMENT);

    app.settings.upscale_tool.clear();
    assert!(app.decode_options().allow_display_upscale);
    assert_eq!(app.active_wgpu_upscale_method(), WgpuUpscaleMethod::None);
}

/// Delivers a finished run for page 0 as if the program had made it.
fn finish_run(app: &mut SuiSuiViewApp, ctx: &egui::Context, book: u64) {
    let result = Ok(vec![Ok(gray([80, 120], 200))]);
    finish_run_of(app, ctx, book, &[0], result);
}

fn finish_run_of(
    app: &mut SuiSuiViewApp,
    ctx: &egui::Context,
    book: u64,
    pages: &[usize],
    result: Result<Vec<Result<ToolImage, String>>, ToolError>,
) {
    let tool = app.external_tool.tool.clone().expect("the tool is on");
    let target = app.session.target_long_edge;
    let pages: Vec<_> = pages
        .iter()
        .map(|page| (app.page_key_at(*page, target).unwrap().into(), PAGE))
        .collect();
    app.external_tool.job.request(ctx, move || FinishedRun {
        tool,
        book,
        scale: 2,
        single: pages.len() == 1,
        pages,
        result,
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
    assert_eq!(app.next_turns_indices(2), [1, 2]);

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
    finish_run(&mut app, &ctx, book);
    let again = painted(&mut app, &ctx).1;
    assert_ne!(again, tool_source, "nor may a new picture show as the old one");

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
    app.settings.upscale_tool = KEY.to_owned();
    app.drive_external_tool(&ctx);
    assert_eq!(painted(&mut app, &ctx).0, [80, 120]);

    // Reading on without the tool frees its pictures.
    app.settings.upscale_tool.clear();
    for _ in 0..2 {
        app.drive_external_tool(&ctx);
        assert!(!app.session.tool_pages.pictures.is_empty());
    }
    app.session.current_page = 1;
    app.drive_external_tool(&ctx);
    assert!(app.session.tool_pages.pictures.is_empty());
}

#[test]
fn a_page_shown_larger_asks_for_the_next_scale_and_keeps_its_picture() {
    let dir = TestDir::new("scales");
    let ctx = egui::Context::default();
    let mut app = app_with_enlarged_pages(&dir, &ctx);
    app.drive_external_tool(&ctx);
    assert_eq!(asked_scale(&app), Some(2));
    let book = app.gpu_paint_book_key();
    finish_run(&mut app, &ctx, book);
    assert!(!app.tool_picture_is_missing(&visible_candidates(&app)[0]));

    app.session.painted_zoom = Some(3.0);
    let page = visible_candidates(&app).remove(0);
    assert_eq!(page.scale, 4);
    assert!(app.tool_picture_is_missing(&page));
    assert_eq!(painted(&mut app, &ctx).0, [80, 120]);
    assert_eq!(app.tool_status(), ToolStatus::Shown);

    // What the tool cannot make at 4x it is asked for at 2x, and it has that.
    app.session.tool_pages.refused.insert(page.key, 4);
    assert_eq!(asked_scale(&app), Some(2));
    assert!(!app.tool_picture_is_missing(&visible_candidates(&app)[0]));
    app.session.tool_pages.refused.insert(page.key, 2);
    assert_eq!(asked_scale(&app), None);
}

/// Whoever turns the tool on sees plain enlargement while waiting and the
/// tool's work once ready, never a built-in upscaler unless the tool pauses.
#[test]
fn no_other_upscaler_touches_the_picture() {
    let dir = TestDir::new("alone");
    let ctx = egui::Context::default();
    let mut app = app_with_enlarged_pages(&dir, &ctx);
    let method = |app: &mut SuiSuiViewApp| {
        let target = app.session.target_long_edge;
        match app.page_visual(&ctx, 0, target) {
            PageVisual::ReadyGpu {
                wgpu_upscale_method,
                ..
            } => wgpu_upscale_method,
            _ => panic!("expected the page on the GPU path"),
        }
    };
    app.settings.wgpu_upscale_method = WgpuUpscaleMethod::Recommended;
    app.drive_external_tool(&ctx);
    assert_eq!(method(&mut app), PLAIN_ENLARGEMENT);
    let book = app.gpu_paint_book_key();
    finish_run(&mut app, &ctx, book);
    assert_eq!(method(&mut app), PLAIN_ENLARGEMENT);

    // After the tool pauses, an unprepared page falls back to the chosen built-in upscaler.
    app.session.tool_pages.pictures.clear();
    app.rest_tool(ToolError::Start("gone".to_owned()));
    assert_eq!(method(&mut app), WgpuUpscaleMethod::RECOMMENDED);
}

#[test]
fn turning_to_an_unprepared_page_never_flashes_builtin_upscaler() {
    let dir = TestDir::new("turn-unprepared");
    let ctx = egui::Context::default();
    let mut app = app_with_enlarged_pages(&dir, &ctx);
    app.settings.wgpu_upscale_method = WgpuUpscaleMethod::WgslAnime4kV32CnnX2M;
    app.drive_external_tool(&ctx);
    let book = app.gpu_paint_book_key();
    finish_run(&mut app, &ctx, book);

    // Turn to page 1 (not prepared yet): the very first paint before
    // `drive_external_tool` runs must use plain enlargement, not Anime4K.
    app.session.current_page = 1;
    let target = app.session.target_long_edge;
    match app.page_visual(&ctx, 1, target) {
        PageVisual::ReadyGpu {
            image_size,
            wgpu_upscale_method,
            ..
        } => {
            assert_eq!(image_size, PAGE);
            assert_eq!(wgpu_upscale_method, PLAIN_ENLARGEMENT);
        }
        _ => panic!("expected the page on the GPU path"),
    }

    // Even if current_view_state still holds Anime4K from an earlier frame,
    // the waiting toolbar badge must report Linear, never Anime4K.
    app.session.current_view_state = Some(crate::app::viewer::CurrentViewState {
        page_index: 1,
        decode_backend: DecodeBackend::ImageCrate,
        prepare_scale: crate::app::viewer::PrepareScaleState::Native,
        wgpu_scale: crate::app::viewer::WgpuScaleState::Upscale {
            method: WgpuUpscaleMethod::WgslAnime4kV32CnnX2M,
            substituted_below: None,
        },
        glow_kernel: None,
        deband: crate::core::deband::ResolvedDeband::Off,
        target_intent: crate::core::worker::PreparedTargetIntent::NormalNavigation,
    });
    let badge = app.current_upscale_status_badge(&ctx);
    assert!(!badge.status_line.contains("Anime4K"), "{badge:?}");
    assert!(!badge.chip_text.contains("Anime4K"), "{badge:?}");
    assert!(badge.status_line.contains("Linear"), "{badge:?}");
    assert!(badge.status_line.contains("MangaJaNai"), "{badge:?}");
}

#[test]
fn turning_to_a_prepared_page_shows_plugin_picture_on_first_frame() {
    let dir = TestDir::new("turn-prepared");
    let ctx = egui::Context::default();
    let mut app = app_with_enlarged_pages(&dir, &ctx);
    app.settings.wgpu_upscale_method = WgpuUpscaleMethod::WgslAnime4kV32CnnX2M;
    app.drive_external_tool(&ctx);
    let book = app.gpu_paint_book_key();
    finish_run_of(&mut app, &ctx, book, &[1], Ok(vec![Ok(gray([80, 120], 200))]));

    // Turn to page 1: the very first paint before `drive_external_tool` runs
    // must already draw the plugin's prepared picture.
    app.session.current_page = 1;
    let target = app.session.target_long_edge;
    match app.page_visual(&ctx, 1, target) {
        PageVisual::ReadyGpu {
            image_size,
            wgpu_upscale_method,
            ..
        } => {
            assert_eq!(image_size, [80, 120]);
            assert_eq!(wgpu_upscale_method, PLAIN_ENLARGEMENT);
        }
        _ => panic!("expected the prepared plugin picture on the GPU path"),
    }
}

/// Pictures beyond the budget would be thrown away and made again forever.
#[test]
fn only_pages_whose_pictures_fit_are_prepared_further_ahead() {
    let dir = TestDir::new("budget");
    let ctx = egui::Context::default();
    let app = app_with_enlarged_pages(&dir, &ctx);
    let page = visible_candidates(&app).remove(0);
    let bytes = picture_bytes(PAGE, 1, 2);
    assert_eq!(bytes, 82 * 122);
    let kept = |certain: usize, budget: usize| {
        let pages = |count: usize| vec![page.clone(); count];
        pages_that_fit(pages(certain), pages(4), budget, |_| bytes).len()
    };
    assert_eq!(kept(1, bytes * 3), 3);
    assert_eq!(kept(1, bytes * 3 - 1), 2);
    assert_eq!(kept(2, 0), 2, "these always count");
    assert_eq!(kept(MAX_PICTURES + 3, usize::MAX), MAX_PICTURES);
}

/// A page shown smaller than before keeps its larger picture, which leaves less
/// room for later pages than the scale asked for now suggests.
#[test]
fn a_larger_picture_made_before_counts_with_its_own_size() {
    let dir = TestDir::new("held");
    let ctx = egui::Context::default();
    let mut app = app_with_enlarged_pages(&dir, &ctx);
    app.settings.cache_memory_mode = crate::core::state::CacheMemoryMode::Saver;
    app.drive_external_tool(&ctx);
    assert!(app.external_tool.wanted.len() > 2);
    let side = 8000;
    assert!(side * side > app.tool_picture_budget());
    let target = app.session.target_long_edge;
    let held = [0, 1].map(|page| ToolPageKey::from(app.page_key_at(page, target).unwrap()));
    for key in held {
        let picture = ToolPicture::new(PAGE, 4, gray([side, side], 0));
        app.session.tool_pages.pictures.put(key, picture);
    }
    app.drive_external_tool(&ctx);
    assert_eq!(app.external_tool.wanted, held);
}

/// One large picture can be more than the whole budget. The reader still turns
/// to a finished page.
#[test]
fn the_next_turn_keeps_its_picture_whatever_the_budget() {
    let dir = TestDir::new("next-turn");
    let ctx = egui::Context::default();
    let mut app = app_with_enlarged_pages(&dir, &ctx);
    app.settings.cache_memory_mode = crate::core::state::CacheMemoryMode::Saver;
    let side = 8000;
    assert!(side * side > app.tool_picture_budget());
    let target = app.session.target_long_edge;
    let key = |app: &SuiSuiViewApp, page| ToolPageKey::from(app.page_key_at(page, target).unwrap());
    app.session.current_page = 1;
    app.drive_external_tool(&ctx);
    for page in [3, 2, 1, 0] {
        let picture = ToolPicture::new(PAGE, 2, gray([side, side], 0));
        let key = key(&app, page);
        app.session.tool_pages.pictures.put(key, picture);
    }
    app.prune_tool_pictures();
    let kept: Vec<_> = (0..4)
        .filter(|page| app.session.tool_pages.pictures.contains(&key(&app, *page)))
        .collect();
    assert_eq!(kept, [1, 2]);

    // A spread turns by two pages.
    app.view_mode = ViewMode::DoubleLeftToRight;
    app.drive_external_tool(&ctx);
    assert_eq!(app.external_tool.certain, 4);
}

#[test]
fn the_strip_prepares_the_page_that_is_scrolled_in_next() {
    let dir = TestDir::new("strip");
    let ctx = egui::Context::default();
    let mut app = app_with_enlarged_pages(&dir, &ctx);
    app.view_mode = ViewMode::VerticalStrip;
    app.session.strip_visible_indices = vec![2, 3];
    assert_eq!(app.next_turns_indices(2), [4, 5]);
    app.strip_last_scroll_dir = NavigationDirection::Backward;
    assert_eq!(app.next_turns_indices(5), [1, 0]);
    app.settings.prefetch_enabled = false;
    assert!(app.next_turns_indices(5).is_empty());
}

/// A double page among the others is as wide as the column too, so it needs less
/// enlargement and changes nothing for the pages after it.
#[test]
fn every_page_of_the_strip_is_measured_against_the_column() {
    let dir = TestDir::new("column");
    let ctx = egui::Context::default();
    let mut app = app_with_enlarged_pages(&dir, &ctx);
    app.view_mode = ViewMode::VerticalStrip;
    app.fit_mode = FitMode::FitWidth;
    app.last_viewer_size_points = Some(egui::vec2(72.0, 90.0));
    let target = app.session.target_long_edge;
    let [double, after] = [2, 3].map(|page| app.page_key_at(page, target).unwrap());
    let mut page = PreparedPage::clone(app.session.decoded_pages.peek(&double).unwrap());
    let size = [2 * PAGE[0], PAGE[1]];
    page.pixels = PagePixels::Luma(Arc::new(vec![50; size[0] * size[1]]));
    page.original_width = size[0];
    page.display_width = size[0];
    page.byte_size = size[0] * size[1];
    let metrics = super::super::PageMetrics::from_page(&page);
    app.session.page_metrics.insert(double.page_id, metrics);
    app.session.decoded_pages.put(double, Arc::new(page));
    app.note_strip_dims_changed();
    app.session.strip_visible_indices = vec![2, 3];

    let asked: Vec<_> = visible_candidates(&app)
        .iter()
        .map(|page| (page.key, page.scale))
        .collect();
    assert_eq!(asked, [(ToolPageKey::from(after), 2)]);

    // On their sides both pages lie with the same height across the column.
    app.session.effects.transform.rotation_quadrants = 1;
    app.note_strip_dims_changed();
    let asked: Vec<_> = visible_candidates(&app)
        .iter()
        .map(|page| (page.key, page.scale))
        .collect();
    let both = [double, after].map(|key| (ToolPageKey::from(key), 2));
    assert_eq!(asked, both);
}

#[test]
fn a_page_without_color_is_known_however_it_is_saved() {
    let rgba = |last: [u8; 4]| {
        let mut bytes = [9, 9, 9, 255].repeat(3000);
        bytes.extend(last);
        PagePixels::Rgba(Arc::new(bytes))
    };
    assert!(runner::is_gray(&gray([2, 2], 9).pixels));
    assert!(runner::is_gray(&rgba([0, 0, 0, 255])));
    assert!(!runner::is_gray(&rgba([9, 9, 10, 255])));
    assert!(!runner::is_gray(&rgba([9, 9, 9, 254])));
}

/// The first of several pages is shown while the program works on the others.
#[test]
fn an_early_picture_is_shown_before_its_run_ends() {
    let dir = TestDir::new("early-shown");
    let ctx = egui::Context::default();
    let mut app = app_with_enlarged_pages(&dir, &ctx);
    app.drive_external_tool(&ctx);
    let target = app.session.target_long_edge;
    let [first, second] =
        [0, 1].map(|page| ToolPageKey::from(app.page_key_at(page, target).unwrap()));
    let arrive = |app: &mut SuiSuiViewApp, book: u64| {
        let (sender, pictures) = crossbeam_channel::unbounded();
        app.external_tool.early = Some(EarlyPictures {
            tool: app.external_tool.tool.clone().unwrap(),
            book,
            pictures,
        });
        app.external_tool.running = vec![first, second];
        let picture = ToolPicture::new(PAGE, 2, gray([80, 120], 200));
        sender.send((first, picture)).unwrap();
        app.collect_tool_run();
    };
    let book = app.gpu_paint_book_key();
    arrive(&mut app, book ^ 1);
    assert_eq!(painted(&mut app, &ctx).0, PAGE, "another book's picture");
    arrive(&mut app, book);
    assert_eq!(painted(&mut app, &ctx).0, [80, 120]);
    assert_eq!(app.external_tool.running, [second]);
}

/// The same program with other arguments makes other pictures.
#[test]
fn a_replaced_plugin_starts_over() {
    let dir = TestDir::new("replaced");
    let ctx = egui::Context::default();
    let mut app = app_with_enlarged_pages(&dir, &ctx);
    app.settings.wgpu_upscale_method = WgpuUpscaleMethod::WgslBilinear;
    app.drive_external_tool(&ctx);
    let book = app.gpu_paint_book_key();
    finish_run(&mut app, &ctx, book);
    assert_eq!(painted(&mut app, &ctx).0, [80, 120]);

    app.page_tools
        .set(vec![tool_with(&["{in}", "{out}", "--other"])]);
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

/// Both books have a page 0. The run for the first one must neither hold up the
/// second one nor count as its own, and flipping through books starts none.
#[test]
fn the_next_book_ends_the_run_of_the_one_before() {
    let dir = TestDir::new("next-book");
    let ctx = egui::Context::default();
    let mut app = app_with_enlarged_pages(&dir, &ctx);
    app.drive_external_tool(&ctx);
    let tool = app.external_tool.tool.clone().expect("the tool is on");
    let book = app.gpu_paint_book_key();
    app.external_tool
        .job
        .request_cancellable(&ctx, move |cancellation| {
            while !cancellation.cancelled() {
                std::thread::sleep(Duration::from_millis(2));
            }
            FinishedRun {
                tool,
                book,
                scale: 2,
                single: true,
                pages: Vec::new(),
                result: Err(ToolError::Cancelled),
            }
        });
    app.external_tool.running = vec![visible_candidates(&app)[0].key];
    std::thread::sleep(QUIET + Duration::from_millis(20));

    // Every book starts without tool pictures.
    app.session.tool_pages = ToolPages::default();
    app.drive_external_tool(&ctx);
    assert!(app.external_tool.running.is_empty());
    assert!(
        !app.external_tool.job.pending(),
        "its page has not held still"
    );
}

#[test]
fn a_program_that_cannot_start_rests_until_it_is_turned_on_again() {
    let dir = TestDir::new("rest");
    let ctx = egui::Context::default();
    let mut app = app_with_enlarged_pages(&dir, &ctx);
    app.rest_tool(ToolError::Start("gone".to_owned()));
    app.external_tool.tool =
        chosen_upscaler(&app.settings, &app.page_tools).map(|(tool, program)| ToolChoice {
            tool: tool.clone(),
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
    app.settings.upscale_tool = KEY.to_owned();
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
            egui::vec2(1400.0, 800.0),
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

/// Starting the program costs more than a page, so it is not started for each.
#[test]
fn the_following_pages_are_prepared_several_at_a_time() {
    let dir = TestDir::new("batches");
    let ctx = egui::Context::default();
    let mut app = app_with_enlarged_pages(&dir, &ctx);
    app.drive_external_tool(&ctx);
    let target = app.session.target_long_edge;
    let key = |app: &SuiSuiViewApp, page| ToolPageKey::from(app.page_key_at(page, target).unwrap());
    // The pages a run is started for when `page` is on screen for a while.
    let started = |app: &mut SuiSuiViewApp, page: usize| -> Vec<usize> {
        app.session.current_page = page;
        app.external_tool = ExternalTool {
            tool: app.external_tool.tool.clone(),
            ..ExternalTool::default()
        };
        app.drive_external_tool(&ctx);
        std::thread::sleep(QUIET + Duration::from_millis(20));
        app.drive_external_tool(&ctx);
        let running = app.external_tool.running.clone();
        (0..PAGE_NAMES.len())
            .filter(|page| running.contains(&key(app, *page)))
            .collect()
    };
    let finish = |app: &mut SuiSuiViewApp, pages: &[usize]| {
        for page in pages {
            let picture = ToolPicture::new(PAGE, 2, gray([80, 120], 200));
            let key = key(app, *page);
            app.session.tool_pages.pictures.put(key, picture);
        }
    };
    assert_eq!(started(&mut app, 0), [0], "the page on screen goes first");
    finish(&mut app, &[0]);
    assert_eq!(started(&mut app, 0), [1, 2, 3, 4]);
    finish(&mut app, &[1, 2, 3, 4]);
    assert!(started(&mut app, 1).is_empty(), "two turns are ready");
    assert!(started(&mut app, 2).is_empty());
    assert_eq!(started(&mut app, 3), [5, 6, 7, 8]);
}

/// A batch can fail for one of its pages, or because four are too many for a slow
/// computer in the time there is. Neither may cost the other pages.
#[test]
fn the_pages_of_a_failed_run_are_tried_one_by_one() {
    let dir = TestDir::new("alone");
    let ctx = egui::Context::default();
    let mut app = app_with_enlarged_pages(&dir, &ctx);
    app.drive_external_tool(&ctx);
    let book = app.gpu_paint_book_key();
    finish_run(&mut app, &ctx, book);
    let target = app.session.target_long_edge;
    let next = |app: &mut SuiSuiViewApp| -> Vec<usize> {
        app.external_tool.running.clear();
        app.drive_external_tool(&ctx);
        std::thread::sleep(QUIET + Duration::from_millis(20));
        app.drive_external_tool(&ctx);
        let running = app.external_tool.running.clone();
        let key = |page| ToolPageKey::from(app.page_key_at(page, target).unwrap());
        (0..PAGE_NAMES.len())
            .filter(|page| running.contains(&key(*page)))
            .collect()
    };
    assert_eq!(next(&mut app), [1, 2, 3, 4]);
    for _ in 0..MAX_FAILURES {
        let hung = Err(ToolError::TimedOut);
        finish_run_of(&mut app, &ctx, book, &[1, 2, 3, 4], hung);
    }
    assert!(app.external_tool.paused.is_none(), "not one page was tried alone");
    assert_eq!(next(&mut app), [1]);

    // Alone it counts: this page is not tried again, the next one is.
    finish_run_of(&mut app, &ctx, book, &[1], Err(ToolError::TimedOut));
    assert_eq!(app.external_tool.failures, 1);
    assert_eq!(next(&mut app), [2]);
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
    let mut announced = false;
    while !matches!(app.tool_status(), ToolStatus::Paused(ToolError::Start(_))) {
        assert!(Instant::now() < deadline, "no run: {:?}", app.tool_status());
        std::thread::sleep(Duration::from_millis(5));
        announced |= frame_with_drop(&mut app, &ctx, None).contains("\u{2192} MangaJaNai");
    }
    assert!(announced, "the toolbar must say that the look will change");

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
            scale: 2,
            single: false,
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
    app.adjustments.open = true;
    assert!(!escape(&mut app), "the adjustment window was open");
    assert!(!app.adjustments.open);
    app.debug_compare.enabled = true;
    assert!(!escape(&mut app), "the comparison was open");
    assert!(!app.debug_compare.enabled);
    assert!(escape(&mut app), "nothing was open any more");
}

#[test]
fn add_plugin_window_keeps_details_collapsed_handles_setup_and_keys() {
    let dir = TestDir::new("add-ui");
    let ctx = egui::Context::default();
    let mut app = app_with_enlarged_pages(&dir, &ctx);
    app.settings = Default::default();
    app.settings.language = crate::core::state::Language::EnUs;
    app.settings.renderer_mode = RendererMode::Wgpu;

    let folder = dir.0.join("downloads");
    std::fs::create_dir_all(&folder).unwrap();
    let program = folder.join("mangajanai.exe");
    std::fs::write(&program, b"").unwrap();
    let mut doc = document();
    doc["description"] = serde_json::json!("Restores manga lines.");
    doc["setup"] = serde_json::json!(["setup"]);
    doc["permissions"] = serde_json::json!({ "network": ["example.com"] });
    doc["extraTypo"] = serde_json::json!(true);
    let manifest_file = folder.join("plugin.json");
    std::fs::write(&manifest_file, doc.to_string()).unwrap();

    assert!(app.open_plugin_window(&ctx, &manifest_file));
    let deadline = Instant::now() + Duration::from_secs(10);
    while matches!(
        &app.plugin_window,
        Some(PluginWindow::Add(add)) if add.step == Step::Searching
    ) {
        assert!(Instant::now() < deadline);
        frame(&mut app, &ctx);
    }

    let texts = |app: &mut SuiSuiViewApp| {
        (0..2).fold(String::new(), |_, _| frame_with_drop(app, &ctx, None))
    };

    // Found state: default view shows title, description, network warning,
    // safety line, Details/Cancel/Add — not path, command, or unknown fields.
    let shown = texts(&mut app);
    for expected in [
        "Add MangaJaNai?",
        "Restores manga lines.",
        "example.com",
        "Details",
        "Cancel",
        "Add",
    ] {
        assert!(shown.contains(expected), "{expected} missing in {shown}");
    }
    for hidden in [
        "Choose another location...",
        "mangajanai.exe {in}",
        "extraTypo",
    ] {
        assert!(!shown.contains(hidden), "{hidden} leaked in {shown}");
    }

    // Opening Details reveals path, change-location, command, and unknown fields.
    if let Some(PluginWindow::Add(add)) = &mut app.plugin_window {
        add.details_open = true;
    }
    let expanded = texts(&mut app);
    for expected in [
        "Choose another location...",
        "mangajanai.exe {in}",
        "mangajanai.exe setup",
        "extraTypo",
    ] {
        assert!(
            expanded.contains(expected),
            "{expected} missing in {expanded}"
        );
    }

    // NeedsSetup: calm prompt + Start setup button; failure reason stays inside Details.
    let failure = vec![(2, Err(ToolError::NoPicture("missing model".to_owned())))];
    if let Some(PluginWindow::Add(add)) = &mut app.plugin_window {
        add.details_open = false;
        add.step = Step::NeedsSetup(failure.clone());
    }
    let setup_view = texts(&mut app);
    assert!(setup_view.contains("One-time setup is needed"), "{setup_view}");
    assert!(setup_view.contains("Start setup"), "{setup_view}");
    assert!(!setup_view.contains("missing model"), "{setup_view}");
    assert!(!setup_view.contains("It did not work"), "{setup_view}");

    if let Some(PluginWindow::Add(add)) = &mut app.plugin_window {
        add.details_open = true;
    }
    let setup_details = texts(&mut app);
    assert!(setup_details.contains("missing model"), "{setup_details}");

    // TestFailed: shows "It did not work", failure reason, Check again, and Choose another location.
    if let Some(PluginWindow::Add(add)) = &mut app.plugin_window {
        add.details_open = false;
        add.setup_ran = true;
        add.step = Step::TestFailed(failure);
    }
    let failed_view = texts(&mut app);
    for expected in [
        "It did not work",
        "missing model",
        "Check again",
        "Choose another location...",
    ] {
        assert!(
            failed_view.contains(expected),
            "{expected} missing in {failed_view}"
        );
    }

    // Missing program: Enter must not start testing while Add is disabled.
    if let Some(PluginWindow::Add(add)) = &mut app.plugin_window {
        add.program = None;
        add.step = Step::Ready;
    }
    let send_key = |app: &mut SuiSuiViewApp, key: egui::Key| {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1400.0, 800.0),
            )),
            events: vec![egui::Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
            ..Default::default()
        };
        let _ = ctx.run(input, |ctx| app.update_frame(ctx));
    };
    send_key(&mut app, egui::Key::Enter);
    assert!(matches!(
        &app.plugin_window,
        Some(PluginWindow::Add(add)) if add.step == Step::Ready
    ));

    // Ready with program: Enter starts the primary action (Testing).
    if let Some(PluginWindow::Add(add)) = &mut app.plugin_window {
        add.program = Some(program);
    }
    send_key(&mut app, egui::Key::Enter);
    assert!(matches!(
        &app.plugin_window,
        Some(PluginWindow::Add(add)) if add.step == Step::Testing
    ));

    // Escape cancels and closes the window.
    send_key(&mut app, egui::Key::Escape);
    assert!(app.plugin_window.is_none());
}
