//! Native Win32 window host, an alternative to the winit host selected at run
//! time with `SUISUIVIEW_HOST=win32` (winit stays the default).
//!
//! The host creates the main window itself, hidden and already at the saved
//! placement (maximized windows are created maximized), paints the first
//! frame into it and only then shows it with the same SetWindowPlacement
//! round-trip the winit host uses. Owning creation is what lets it drop the
//! winit-era workarounds: the startup flash-guard hook (there is no show
//! inside window creation to mask), DpiSizeGuard and the winit fork patch
//! (WM_DPICHANGED's suggested rect is applied directly), and the maximized
//! launch ordering.
//!
//! Everything else follows the winit host: one renderer per process (WGPU
//! with a prewarmed device, or LowMemoryGlow), the same failure stages so a
//! WGPU startup failure demotes to Glow and relaunches, the same
//! `SUISUIVIEW_HANDOFF_LOG` line, and egui input with egui-winit's rules.
//! The same variable also turns on this host's startup trace (`trace`).
#![allow(unsafe_code)]

mod glow_surface;
mod input;
mod placement;
mod reveal;
pub(crate) mod trace;
mod wgpu_surface;
mod window;

use super::gpu_paint::EffectShader;
use super::monitor_color::{self, MonitorColor, PaintOutcome};
use super::runtime::{AppRuntime, StartupReveal};
use super::winit_host::prewarm::{recv_prewarm_report, run_wgpu_prewarm, PrewarmReport};
use super::winit_host::{
    elapsed_ms, tuned_wgpu_configuration, HostFailure, HostFailureStage, WinitHostMetrics,
    WinitHostOptions, SUMMARY_LOG_ENV, WGPU_PREWARM_TIMEOUT,
};
use super::SuiSuiViewApp;
use egui_wgpu::WgpuSetupExisting;
use glow_surface::GlowSurface;
use reveal::{FirstFrame, FrameAttempt, RevealStep};
use std::cell::RefCell;
use std::ffi::OsStr;
use std::rc::Rc;
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};
use wgpu_surface::WgpuSurface;
use window::{RedrawTarget, Shared, WakeHandle, Window};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::Ole::OleInitialize;
use windows_sys::Win32::System::Threading::{
    CreateWaitableTimerExW, SetWaitableTimer, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, INFINITE,
    TIMER_ALL_ACCESS,
};
use windows_sys::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetSystemMetrics, MsgWaitForMultipleObjectsEx, PeekMessageW,
    TranslateMessage, MSG, MWMO_INPUTAVAILABLE, PM_REMOVE, QS_ALLINPUT, SM_CXVIRTUALSCREEN,
    SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, WM_QUIT,
};

/// Runtime switch: `SUISUIVIEW_HOST=win32` selects this host.
const HOST_ENV: &str = "SUISUIVIEW_HOST";
/// The viewer clear colour, as in the winit host.
const CLEAR_COLOR: [f32; 4] = [0.015, 0.016, 0.020, 1.0];

pub(crate) fn selected() -> bool {
    host_is_win32(std::env::var_os(HOST_ENV).as_deref())
}

fn host_is_win32(value: Option<&OsStr>) -> bool {
    value.is_some_and(|value| value.eq_ignore_ascii_case("win32"))
}

// HostFailure mirrors the winit host's rich diagnostic data.
#[allow(clippy::result_large_err)]
pub(crate) fn run(options: WinitHostOptions, wgpu_direct: bool) -> Result<(), HostFailure> {
    let started_at = Instant::now();
    trace::stage(
        "host_start",
        format_args!("renderer={}", if wgpu_direct { "wgpu" } else { "glow" }),
    );
    become_dpi_aware();
    // winit initialises OLE (an STA) on the UI thread for drag and drop;
    // keep the same apartment for the shell, file-dialog and trash calls.
    unsafe { OleInitialize(std::ptr::null()) };
    let mut metrics = WinitHostMetrics::default();

    // Build the WGPU device on a worker thread while the window is created.
    let prewarm = if wgpu_direct {
        match start_prewarm(started_at, &mut metrics) {
            Ok(receiver) => Some(receiver),
            Err(error) => {
                return Err(HostFailure::with_metrics(
                    HostFailureStage::WgpuPrewarm,
                    error,
                    metrics,
                ))
            }
        }
    } else {
        None
    };

    let WinitHostOptions {
        store,
        ipc_listener,
        startup_open_path,
        startup_open,
        icon,
        default_window_size,
        min_window_size,
    } = options;
    let desktop = placement::Desktop {
        work_area_origin: crate::app::window::primary_work_area_origin(),
        virtual_screen: virtual_screen_rect(),
        primary: crate::app::window_fit::primary_monitor_work_area(),
        monitor_for_rect: &crate::app::window_fit::monitor_work_area_for_rect,
    };
    let plan = placement::plan_startup(
        store.window_placement(),
        default_window_size,
        min_window_size,
        &desktop,
    );
    let shared = Shared::new(min_window_size);
    let window = Window::create(&shared, &plan, "SuiSuiView", &icon).map_err(|error| {
        trace::stage("window_failed", format_args!(""));
        HostFailure::with_metrics(HostFailureStage::WindowCreate, error, metrics.clone())
    })?;
    trace::stage(
        "window_created",
        format_args!("maximized={}", plan.maximized),
    );

    let egui_ctx = egui::Context::default();
    let redraw_deadline = Arc::new(Mutex::new(None));
    install_repaint_callback(&egui_ctx, redraw_deadline.clone(), shared.wake_handle());

    let renderer = match prewarm {
        Some(receiver) => start_wgpu(&window, &shared, &egui_ctx, receiver, &mut metrics),
        None => start_glow(&window, &shared, &metrics),
    }
    .inspect_err(|failure| {
        trace::stage(
            "renderer_failed",
            format_args!("failure={}", failure.stage.key()),
        )
    })?;
    trace::stage("renderer_created", format_args!(""));
    shared.set_max_texture_side(renderer.max_texture_side());
    // Before the app reads its state and the first page: the driver may need
    // seconds for it.
    let effect_shader = match &renderer {
        Renderer::Wgpu { surface, .. } => Some(EffectShader::start(
            surface.device().clone(),
            surface.target_format(),
            egui_ctx.clone(),
        )),
        Renderer::Glow { .. } => None,
    };

    let mut app = SuiSuiViewApp::new(
        AppRuntime::new(egui_ctx.clone(), StartupReveal::HostManaged),
        store,
        ipc_listener,
        startup_open_path,
        startup_open,
    );
    if let Renderer::Wgpu { surface, .. } = &renderer {
        app.gpu_effects_available = true;
        app.gpu_target_format = Some(surface.target_format());
        app.gpu_is_integrated = surface.is_integrated_gpu();
    }
    app.effect_shader = effect_shader;
    trace::stage("app_created", format_args!(""));

    let runtime = Rc::new(RefCell::new(Runtime {
        shared: shared.clone(),
        window,
        egui_ctx,
        app: Some(app),
        renderer,
        redraw_deadline,
        started_at,
        metrics,
        failure: None,
        exit: false,
        summary_printed: false,
        first_frame: FirstFrame::default(),
        idle_wait_traced: false,
        current_cursor_icon: None,
        allow_ime: false,
        ime_rect_px: None,
        clipboard: None,
    }));
    let target: Rc<RefCell<dyn RedrawTarget>> = runtime.clone();
    shared.set_redraw_target(Rc::downgrade(&target));
    drop(target);

    trace::stage("loop_started", format_args!(""));
    run_message_loop(&shared, &runtime);
    trace::stage("loop_ended", format_args!(""));

    let runtime = match Rc::try_unwrap(runtime) {
        Ok(runtime) => runtime.into_inner(),
        Err(_) => unreachable!("the window holds only a weak reference to the runtime"),
    };
    runtime.shutdown()
}

/// winit's `become_dpi_aware`: Per-Monitor-V2, falling back to V1.
fn become_dpi_aware() {
    unsafe {
        if SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) == 0 {
            SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE);
        }
    }
}

fn virtual_screen_rect() -> Option<placement::ScreenRect> {
    let (left, top, width, height) = unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    };
    (width > 0 && height > 0).then_some(placement::ScreenRect {
        left,
        top,
        width,
        height,
    })
}

/// egui's repaint callback records the earliest requested redraw and wakes
/// the (possibly sleeping) loop; it runs on any thread.
fn install_repaint_callback(
    egui_ctx: &egui::Context,
    deadline: Arc<Mutex<Option<Instant>>>,
    wake: WakeHandle,
) {
    egui_ctx.set_request_repaint_callback(move |info| {
        let Some(at) = Instant::now().checked_add(info.delay) else {
            return;
        };
        {
            let mut slot = deadline
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *slot = Some(slot.map_or(at, |current| current.min(at)));
        }
        wake.wake();
    });
}

fn start_prewarm(
    started_at: Instant,
    metrics: &mut WinitHostMetrics,
) -> Result<mpsc::Receiver<PrewarmReport>, String> {
    metrics.prewarm_started_ms = Some(elapsed_ms(started_at.elapsed()));
    let (sender, receiver) = mpsc::channel();
    std::thread::Builder::new()
        .name("suisuiview-app-handoff-prewarm-wgpu".to_owned())
        .spawn(move || {
            let _ = sender.send(run_wgpu_prewarm(started_at));
        })
        .map_err(|error| {
            let error = format!("failed to spawn WGPU prewarm thread: {error}");
            metrics.prewarm_error = Some(error.clone());
            error
        })?;
    Ok(receiver)
}

/// Wait a bounded time for the prewarmed device. Any failure goes back to
/// `main`, which persists the Glow demotion and relaunches; retrying device
/// creation here could repeat the same driver hang behind a hidden window.
#[allow(clippy::result_large_err)]
fn start_wgpu(
    window: &Window,
    shared: &Shared,
    egui_ctx: &egui::Context,
    receiver: mpsc::Receiver<PrewarmReport>,
    metrics: &mut WinitHostMetrics,
) -> Result<Renderer, HostFailure> {
    let fail = |stage, error: String, metrics: &mut WinitHostMetrics| {
        HostFailure::with_metrics(stage, error, metrics.clone())
    };
    let report = match recv_prewarm_report(&receiver, WGPU_PREWARM_TIMEOUT) {
        Ok(report) => report,
        Err(error) => {
            metrics.prewarm_error = Some(error.clone());
            return Err(fail(HostFailureStage::WgpuPrewarm, error, metrics));
        }
    };
    metrics.prewarm_ready_ms = Some(report.ready_ms);
    metrics.prewarm_init_ms = Some(report.init_ms);
    metrics.prewarm_adapter_name = report.adapter_name;
    metrics.prewarm_backend = report.backend;
    metrics.prewarm_device_type = report.device_type;
    let prewarmed = match report.result {
        Ok(prewarmed) => prewarmed,
        Err(error) => {
            metrics.prewarm_error = Some(error.clone());
            return Err(fail(HostFailureStage::WgpuPrewarm, error, metrics));
        }
    };
    let painter_started = Instant::now();
    super::gpu_recovery::watch_device(egui_ctx, &prewarmed.device);
    let mut config = tuned_wgpu_configuration(egui_ctx);
    config.wgpu_setup = WgpuSetupExisting {
        instance: prewarmed.instance,
        adapter: prewarmed.adapter,
        device: prewarmed.device,
        queue: prewarmed.queue,
    }
    .into();
    metrics.used_prewarmed_wgpu = true;
    metrics.wgpu_painter_new_ms = Some(elapsed_ms(painter_started.elapsed()));

    let surface_started = Instant::now();
    // The window outlives the surface: the runtime drops the renderer first.
    let raw_window = window.raw_window_handle().ok_or_else(|| {
        fail(
            HostFailureStage::WgpuSurfaceAttach,
            "the window handle is null".to_owned(),
            metrics,
        )
    })?;
    let surface = unsafe { WgpuSurface::new(raw_window, shared.client_size(), config) }
        .map_err(|error| fail(HostFailureStage::WgpuSurfaceAttach, error, metrics))?;
    metrics.wgpu_set_window_ms = Some(elapsed_ms(surface_started.elapsed()));
    Ok(Renderer::Wgpu {
        surface: Box::new(surface),
        monitor_color: None,
    })
}

#[allow(clippy::result_large_err)]
fn start_glow(
    window: &Window,
    shared: &Shared,
    metrics: &WinitHostMetrics,
) -> Result<Renderer, HostFailure> {
    let fail = |error: String| {
        HostFailure::with_metrics(HostFailureStage::GlCreate, error, metrics.clone())
    };
    // The window outlives the context: the runtime drops the renderer first.
    let raw_window = window
        .raw_window_handle()
        .ok_or_else(|| fail("the window handle is null".to_owned()))?;
    let (surface, gl) =
        unsafe { GlowSurface::new(raw_window, shared.client_size()) }.map_err(fail)?;
    let gl = Arc::new(gl);
    let painter = egui_glow::Painter::new(gl.clone(), "", None, true)
        .map_err(|error| fail(format!("failed to create the Glow painter: {error}")))?;
    Ok(Renderer::Glow {
        surface,
        gl,
        painter,
    })
}

enum Renderer {
    Wgpu {
        surface: Box<WgpuSurface>,
        monitor_color: Option<MonitorColor>,
    },
    Glow {
        // Drop order: the painter's GL objects before the context.
        painter: egui_glow::Painter,
        gl: Arc<glow::Context>,
        surface: GlowSurface,
    },
}

impl Renderer {
    fn max_texture_side(&self) -> usize {
        match self {
            Self::Wgpu { surface, .. } => surface.max_texture_side(),
            Self::Glow { painter, .. } => painter.max_texture_side(),
        }
    }

    fn resize(&mut self, size: [u32; 2]) {
        match self {
            Self::Wgpu { surface, .. } => surface.resize(size),
            Self::Glow { surface, .. } => surface.resize(size),
        }
    }
}

struct Runtime {
    shared: Rc<Shared>,
    window: Window,
    egui_ctx: egui::Context,
    app: Option<SuiSuiViewApp>,
    renderer: Renderer,
    redraw_deadline: Arc<Mutex<Option<Instant>>>,
    started_at: Instant,
    metrics: WinitHostMetrics,
    failure: Option<HostFailure>,
    exit: bool,
    summary_printed: bool,
    /// Whether the window has been shown, and the retries until it is.
    first_frame: FirstFrame,
    /// The trace records the loop's waits until the first one after reveal.
    idle_wait_traced: bool,
    // egui-winit's platform-output state.
    current_cursor_icon: Option<egui::CursorIcon>,
    allow_ime: bool,
    ime_rect_px: Option<egui::Rect>,
    clipboard: Option<arboard::Clipboard>,
}

impl RedrawTarget for Runtime {
    fn service_from_window(&mut self, forced: bool) {
        if self.exit {
            return;
        }
        if forced || self.redraw_due(Instant::now()) {
            self.redraw();
        }
        if self.shared.in_modal_loop() {
            if let Some(at) = self.next_wake() {
                let delay = at.saturating_duration_since(Instant::now());
                self.window
                    .schedule_modal_repaint(delay.as_millis().min(u128::from(u32::MAX)) as u32);
            }
        }
    }
}

impl Runtime {
    fn deadline(&self) -> Option<Instant> {
        *self
            .redraw_deadline
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The earlier of egui's repaint deadline and a scheduled first-frame
    /// retry.
    fn next_wake(&self) -> Option<Instant> {
        match (self.deadline(), self.first_frame.retry_at()) {
            (Some(deadline), Some(retry)) => Some(deadline.min(retry)),
            (deadline, retry) => deadline.or(retry),
        }
    }

    /// The first frame is forced, and so are its retries while the window
    /// is hidden; after that the loop is reactive: input or a resize marks
    /// the window dirty, and egui's deadline schedules the rest.
    fn redraw_due(&self, now: Instant) -> bool {
        self.first_frame.due(now)
            || self.shared.needs_redraw()
            || self.deadline().is_some_and(|at| at <= now)
    }

    fn redraw(&mut self) {
        if self.exit {
            return;
        }
        if !self.first_frame.revealed() {
            trace::stage(
                "redraw_start",
                format_args!("attempt={}", self.first_frame.attempts() + 1),
            );
        }
        let stage = match self.renderer {
            Renderer::Wgpu { .. } => crate::core::stall_trace::Stage::RedrawWgpu,
            Renderer::Glow { .. } => crate::core::stall_trace::Stage::RedrawGlow,
        };
        let _stall_scope = crate::core::stall_trace::scope(stage);
        // Cleared first so repaint requests made during this frame set a
        // fresh deadline.
        *self
            .redraw_deadline
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        if let Some(size) = self.shared.take_size_change() {
            self.renderer.resize(size);
        }
        let Some(mut app) = self.app.take() else {
            return;
        };
        let raw_input = self.shared.take_egui_input(self.egui_ctx.zoom_factor());
        match self.renderer {
            Renderer::Wgpu { .. } => self.redraw_wgpu(&mut app, raw_input),
            Renderer::Glow { .. } => self.redraw_glow(&mut app, raw_input),
        }
        if app.close_requested {
            self.request_exit();
        }
        self.app = Some(app);
    }

    fn redraw_wgpu(&mut self, app: &mut SuiSuiViewApp, raw_input: egui::RawInput) {
        let egui_ctx = self.egui_ctx.clone();
        let display = app
            .settings
            .monitor_color_management
            .then(|| self.window.monitor_name());
        let size = self.shared.client_size();
        let Renderer::Wgpu {
            surface,
            monitor_color,
        } = &mut self.renderer
        else {
            return;
        };
        // Lock the render format for the whole frame before page callbacks
        // are built; a checkbox changed inside update_frame applies next frame.
        let color_managed = match display {
            Some(display) => monitor_color
                .get_or_insert_with(Default::default)
                .prepare(&egui_ctx, display, size, &**surface),
            None => {
                if monitor_color.take().is_some() {
                    MonitorColor::disable(&egui_ctx);
                }
                false
            }
        };
        app.gpu_target_format = Some(if color_managed {
            monitor_color::SCENE_FORMAT
        } else {
            surface.target_format()
        });
        let full_output = egui_ctx.run(raw_input, |ctx| app.update_frame(ctx));
        let close = self.apply_viewport_output(full_output.viewport_output);
        self.handle_platform_output(full_output.platform_output);
        // As in redraw_glow: a closing app neither paints nor shows.
        if app.close_requested || close {
            self.first_frame_attempt(FrameAttempt::Closing);
            self.request_exit();
            return;
        }
        self.trace_frame_built();
        let mut clipped_primitives =
            egui_ctx.tessellate(full_output.shapes, full_output.pixels_per_point);
        let Renderer::Wgpu {
            surface,
            monitor_color,
        } = &mut self.renderer
        else {
            return;
        };
        let outcome = match monitor_color.as_mut().filter(|_| color_managed) {
            Some(monitor_color) => monitor_color.paint(
                &mut **surface,
                full_output.pixels_per_point,
                CLEAR_COLOR,
                &mut clipped_primitives,
                &full_output.textures_delta,
            ),
            None => surface.paint_and_update_textures(
                full_output.pixels_per_point,
                CLEAR_COLOR,
                &clipped_primitives,
                &full_output.textures_delta,
            ),
        };
        if outcome == PaintOutcome::Presented && self.metrics.first_wgpu_present_ms.is_none() {
            self.metrics.first_wgpu_present_ms = Some(elapsed_ms(self.started_at.elapsed()));
        }
        self.first_frame_attempt(FrameAttempt::Painted(outcome));
    }

    fn redraw_glow(&mut self, app: &mut SuiSuiViewApp, raw_input: egui::RawInput) {
        let egui_ctx = self.egui_ctx.clone();
        let full_output = egui_ctx.run(raw_input, |ctx| app.update_frame(ctx));
        let close = self.apply_viewport_output(full_output.viewport_output);
        self.handle_platform_output(full_output.platform_output);
        if app.close_requested || close {
            self.first_frame_attempt(FrameAttempt::Closing);
            self.request_exit();
            return;
        }
        self.trace_frame_built();
        let dimensions = self.shared.client_size();
        let Renderer::Glow {
            painter,
            gl,
            surface,
        } = &mut self.renderer
        else {
            return;
        };
        unsafe {
            use glow::HasContext as _;
            gl.clear_color(
                CLEAR_COLOR[0],
                CLEAR_COLOR[1],
                CLEAR_COLOR[2],
                CLEAR_COLOR[3],
            );
            gl.clear(glow::COLOR_BUFFER_BIT);
        }
        let mut textures_delta = full_output.textures_delta;
        for (id, image_delta) in textures_delta.set.drain(..) {
            painter.set_texture(id, &image_delta);
        }
        let clipped_primitives =
            egui_ctx.tessellate(full_output.shapes, full_output.pixels_per_point);
        painter.paint_primitives(
            dimensions,
            full_output.pixels_per_point,
            &clipped_primitives,
        );
        for id in textures_delta.free.drain(..) {
            painter.free_texture(id);
        }
        if let Err(error) = surface.swap_buffers() {
            self.fail(HostFailureStage::GlSwap, error);
            return;
        }
        let now_ms = elapsed_ms(self.started_at.elapsed());
        self.metrics.last_glow_present_ms = Some(now_ms);
        if self.metrics.first_glow_present_ms.is_none() {
            self.metrics.first_glow_present_ms = Some(now_ms);
        }
        self.first_frame_attempt(FrameAttempt::Painted(PaintOutcome::Presented));
    }

    fn trace_frame_built(&self) {
        if !self.first_frame.revealed() {
            trace::stage(
                "frame_built",
                format_args!("attempt={}", self.first_frame.attempts() + 1),
            );
        }
    }

    /// Feeds a paint attempt to the reveal gate while the window is hidden:
    /// shows it after a real present (or after `reveal::REVEAL_TIMEOUT` of
    /// failed ones), otherwise leaves a retry scheduled for the loop.
    fn first_frame_attempt(&mut self, attempt: FrameAttempt) {
        if self.first_frame.revealed() {
            return;
        }
        let step = self.first_frame.record(attempt, Instant::now());
        let attempts = self.first_frame.attempts();
        if let FrameAttempt::Painted(PaintOutcome::Skipped { error, .. }) = attempt {
            self.metrics.first_frame_skip = Some(error.to_owned());
        }
        if trace::enabled() {
            let outcome = match attempt {
                FrameAttempt::Closing => "closing".to_owned(),
                FrameAttempt::Painted(PaintOutcome::Presented) => "presented".to_owned(),
                FrameAttempt::Painted(PaintOutcome::Skipped { error, recreated }) => {
                    format!("skipped error={error} recreated={recreated}")
                }
            };
            let next = match step {
                RevealStep::Reveal => "reveal".to_owned(),
                RevealStep::RevealTimedOut => "reveal_timed_out".to_owned(),
                RevealStep::Retry(delay) => format!("retry_in_ms={}", delay.as_millis()),
                RevealStep::Exit => "exit".to_owned(),
            };
            trace::stage(
                "paint_attempt",
                format_args!("attempt={attempts} outcome={outcome} next={next}"),
            );
        }
        let timed_out = match step {
            RevealStep::Reveal => false,
            RevealStep::RevealTimedOut => true,
            RevealStep::Retry(_) | RevealStep::Exit => return,
        };
        self.metrics.first_frame_attempts = Some(attempts);
        if timed_out {
            // Shown without a frame: presenting kept failing. The reason is
            // in `first_frame_skip`; later frames keep trying as usual.
            self.metrics.reveal_timed_out_ms = Some(elapsed_ms(self.started_at.elapsed()));
        }
        self.window.reveal();
        trace::stage(
            "revealed",
            format_args!("attempts={attempts} timed_out={timed_out}"),
        );
    }

    /// egui-winit's `process_viewport_commands` for the commands this app
    /// and egui issue. Returns whether the app asked to close.
    fn apply_viewport_output(
        &mut self,
        viewport_output: egui::ViewportIdMap<egui::ViewportOutput>,
    ) -> bool {
        use egui::ViewportCommand as C;
        let mut close = false;
        let pixels_per_point = self.shared.pixels_per_point();
        for (_, output) in viewport_output {
            for command in output.commands {
                match command {
                    C::Close => close = true,
                    C::Title(title) => self.window.set_title(&title),
                    C::Visible(visible) => self.window.set_visible(visible),
                    C::Focus => self.window.focus(),
                    C::Minimized(minimized) => self.window.set_minimized(minimized),
                    C::Maximized(maximized) => self.window.set_maximized(maximized),
                    C::Fullscreen(fullscreen) => self.window.set_fullscreen(fullscreen),
                    C::WindowLevel(level) => self
                        .window
                        .set_always_on_top(level == egui::WindowLevel::AlwaysOnTop),
                    C::OuterPosition(position) => self.window.set_outer_position(
                        (position.x * pixels_per_point).round() as i32,
                        (position.y * pixels_per_point).round() as i32,
                    ),
                    C::InnerSize(size) => self.window.set_inner_size(
                        (size.x.max(1.0) * pixels_per_point).round() as i32,
                        (size.y.max(1.0) * pixels_per_point).round() as i32,
                    ),
                    C::IMEAllowed(allowed) => self.window.set_ime_allowed(allowed),
                    C::IMERect(rect) => self.window.set_ime_cursor_area(rect * pixels_per_point),
                    _ => {}
                }
            }
        }
        close
    }

    /// egui-winit's `handle_platform_output`.
    fn handle_platform_output(&mut self, output: egui::PlatformOutput) {
        #[allow(deprecated)]
        let egui::PlatformOutput {
            commands,
            cursor_icon,
            open_url,
            copied_text,
            ime,
            ..
        } = output;
        for command in commands {
            match command {
                egui::OutputCommand::CopyText(text) => self.set_clipboard_text(text),
                egui::OutputCommand::CopyImage(image) => self.set_clipboard_image(&image),
                egui::OutputCommand::OpenUrl(open_url) => open_url_in_browser(&open_url.url),
            }
        }
        self.set_cursor_icon(cursor_icon);
        if let Some(open_url) = open_url {
            open_url_in_browser(&open_url.url);
        }
        if !copied_text.is_empty() {
            self.set_clipboard_text(copied_text);
        }
        let allow_ime = ime.is_some();
        if self.allow_ime != allow_ime {
            self.allow_ime = allow_ime;
            self.window.set_ime_allowed(allow_ime);
        }
        if let Some(ime) = ime {
            let rect_px = ime.rect * self.shared.pixels_per_point();
            if self.ime_rect_px != Some(rect_px)
                || self.egui_ctx.input(|input| !input.events.is_empty())
            {
                self.ime_rect_px = Some(rect_px);
                self.window.set_ime_cursor_area(rect_px);
            }
        } else {
            self.ime_rect_px = None;
        }
    }

    fn set_cursor_icon(&mut self, cursor_icon: egui::CursorIcon) {
        if self.current_cursor_icon == Some(cursor_icon) {
            // Also keeps Windows' resize cursors from flickering at the frame.
            return;
        }
        if self.shared.pointer_in_window() {
            self.current_cursor_icon = Some(cursor_icon);
            self.window.set_cursor(cursor_icon);
        } else {
            // Set again once the pointer returns.
            self.current_cursor_icon = None;
        }
    }

    fn clipboard(&mut self) -> Option<&mut arboard::Clipboard> {
        if self.clipboard.is_none() {
            self.clipboard = arboard::Clipboard::new().ok();
        }
        self.clipboard.as_mut()
    }

    fn set_clipboard_text(&mut self, text: String) {
        if let Some(clipboard) = self.clipboard() {
            if let Err(error) = clipboard.set_text(text) {
                eprintln!("SuiSuiView clipboard copy failed: {error}");
            }
        }
    }

    fn set_clipboard_image(&mut self, image: &egui::ColorImage) {
        if let Some(clipboard) = self.clipboard() {
            let data = arboard::ImageData {
                width: image.width(),
                height: image.height(),
                bytes: std::borrow::Cow::Borrowed(bytemuck::cast_slice(&image.pixels)),
            };
            if let Err(error) = clipboard.set_image(data) {
                eprintln!("SuiSuiView clipboard image copy failed: {error}");
            }
        }
    }

    fn request_exit(&mut self) {
        self.exit = true;
        self.print_summary();
    }

    fn fail(&mut self, stage: HostFailureStage, error: String) {
        self.metrics.error = Some(error.clone());
        self.failure = Some(HostFailure::with_metrics(
            stage,
            error,
            self.metrics.clone(),
        ));
        self.request_exit();
    }

    fn print_summary(&mut self) {
        if self.summary_printed || std::env::var_os(SUMMARY_LOG_ENV).is_none() {
            return;
        }
        self.summary_printed = true;
        println!("{}", self.metrics.summary_line());
    }

    /// The winit host's exit order: renderer teardown and plugin shutdown
    /// (its `exiting`), then the app (which flushes state), then the window.
    #[allow(clippy::result_large_err)]
    fn shutdown(mut self) -> Result<(), HostFailure> {
        self.print_summary();
        if let Renderer::Glow { painter, .. } = &mut self.renderer {
            painter.destroy();
        }
        if let Some(app) = self.app.as_mut() {
            app.finish_copy_before_exit();
        }
        crate::core::plugin::runtime::shutdown_current();
        drop(self.app.take());
        let Self {
            renderer,
            window,
            failure,
            ..
        } = self;
        drop(renderer);
        drop(window);
        failure.map_or(Ok(()), Err)
    }
}

/// The message pump: drain input, draw when a frame is due, otherwise sleep
/// until input, a cross-thread wake-up or egui's next repaint deadline.
fn run_message_loop(shared: &Shared, runtime: &Rc<RefCell<Runtime>>) {
    let timer = WaitTimer::new();
    loop {
        let mut msg: MSG = unsafe { std::mem::zeroed() };
        while unsafe { PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) } != 0 {
            if msg.message == WM_QUIT {
                return;
            }
            unsafe {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            if let Some(payload) = shared.take_panic() {
                std::panic::resume_unwind(payload);
            }
        }
        if shared.close_requested() {
            runtime.borrow_mut().request_exit();
        }
        if runtime.borrow().exit {
            return;
        }
        let now = Instant::now();
        let (due, wake) = {
            let runtime = runtime.borrow();
            (runtime.redraw_due(now), runtime.next_wake())
        };
        if due {
            runtime.borrow_mut().redraw();
            continue;
        }
        let timeout = wake.map(|at| at.saturating_duration_since(now));
        runtime.borrow_mut().trace_wait(timeout);
        timer.wait(timeout);
    }
}

impl Runtime {
    /// Traces the loop's waits while the window is hidden and the first one
    /// after it is shown: a launch whose window never appears shows whether
    /// the loop went to sleep, and on what.
    fn trace_wait(&mut self, timeout: Option<Duration>) {
        if !trace::enabled() || self.idle_wait_traced {
            return;
        }
        let revealed = self.first_frame.revealed();
        self.idle_wait_traced = revealed;
        let on = if self.first_frame.retry_at().is_some()
            && self.first_frame.retry_at() == self.next_wake()
        {
            "first_frame_retry"
        } else if self.deadline().is_some() {
            "repaint_deadline"
        } else {
            "input"
        };
        let timeout_ms = timeout.map_or(-1.0, |timeout| timeout.as_secs_f64() * 1000.0);
        trace::stage(
            "wait",
            format_args!("on={on} timeout_ms={timeout_ms:.3} revealed={revealed}"),
        );
    }
}

/// winit's wait: MsgWaitForMultipleObjectsEx with a high-resolution waitable
/// timer, so 16 ms repaint delays are not rounded up to the 15.6 ms tick.
struct WaitTimer {
    handle: HANDLE,
}

impl WaitTimer {
    fn new() -> Self {
        let handle = unsafe {
            CreateWaitableTimerExW(
                std::ptr::null(),
                std::ptr::null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS,
            )
        };
        Self { handle }
    }

    fn wait(&self, timeout: Option<Duration>) {
        const MIN_WAIT: Duration = Duration::from_nanos(100);
        const MAX_WAIT: Duration = Duration::from_secs(50 * 24 * 60 * 60);
        let timeout = match timeout {
            Some(timeout) if timeout.is_zero() => return,
            Some(timeout) => Some(timeout.clamp(MIN_WAIT, MAX_WAIT)),
            None => None,
        };
        let use_timer = match timeout {
            Some(timeout) if !self.handle.is_null() => {
                let intervals = (timeout.as_nanos() / 100) as i64;
                let due = -intervals;
                unsafe { SetWaitableTimer(self.handle, &due, 0, None, std::ptr::null(), 0) != 0 }
            }
            _ => false,
        };
        let millis = timeout.map_or(INFINITE, duration_to_timeout_ms);
        let handles = [self.handle];
        unsafe {
            MsgWaitForMultipleObjectsEx(
                u32::from(use_timer),
                handles.as_ptr(),
                millis,
                QS_ALLINPUT,
                MWMO_INPUTAVAILABLE,
            );
        }
    }
}

impl Drop for WaitTimer {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe { CloseHandle(self.handle) };
        }
    }
}

/// Milliseconds for a Win32 wait, rounding sub-millisecond remainders up so
/// a pending deadline is never turned into a busy spin.
fn duration_to_timeout_ms(duration: Duration) -> u32 {
    let millis =
        duration.as_millis() + u128::from(!duration.subsec_nanos().is_multiple_of(1_000_000));
    u32::try_from(millis).map_or(INFINITE - 1, |millis| millis.min(INFINITE - 1))
}

fn open_url_in_browser(url: &str) {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let wide = |text: &str| -> Vec<u16> { text.encode_utf16().chain(std::iter::once(0)).collect() };
    let operation = wide("open");
    let url = wide(url);
    unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            operation.as_ptr(),
            url.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{duration_to_timeout_ms, host_is_win32};
    use std::ffi::OsStr;
    use std::time::Duration;

    #[test]
    fn only_the_win32_value_selects_the_native_host() {
        assert!(host_is_win32(Some(OsStr::new("win32"))));
        assert!(host_is_win32(Some(OsStr::new("WIN32"))));
        assert!(!host_is_win32(Some(OsStr::new("winit"))));
        assert!(!host_is_win32(Some(OsStr::new(""))));
        assert!(!host_is_win32(None));
    }

    #[test]
    fn wait_timeouts_round_up_and_stay_finite() {
        assert_eq!(duration_to_timeout_ms(Duration::from_micros(1)), 1);
        assert_eq!(duration_to_timeout_ms(Duration::from_millis(16)), 16);
        assert_eq!(duration_to_timeout_ms(Duration::from_micros(16_100)), 17);
        assert!(duration_to_timeout_ms(Duration::from_secs(u64::MAX)) < u32::MAX);
    }
}
