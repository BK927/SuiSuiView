#![allow(unsafe_code)]

use super::{StartupOpen, SuiSuiViewApp};
use crate::core::state::{AppSettings, RendererMode, StateStore};
use egui::{self};
use egui_wgpu::winit::Painter;
use egui_winit::winit;
use serde::Serialize;
use std::path::PathBuf;
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

mod clipboard_keys;
mod dpi_guard;
mod glow_stage;
mod glow_window;
pub(in crate::app) mod prewarm;
mod wgpu_stage;

pub(in crate::app) use wgpu_stage::tuned_wgpu_configuration;

use dpi_guard::DpiSizeGuard;
use glow_window::GlutinWindowContext;
use prewarm::{recv_prewarm_report, run_wgpu_prewarm, PrewarmReport, PrewarmedWgpu};

/// Forces the Glow-only host regardless of the persisted renderer setting.
/// Testing hook: lets a harness exercise the Glow path without touching the
/// user's state.json.
const FORCE_GLOW_ENV: &str = "SUISUIVIEW_FORCE_GLOW";
/// Opt-in startup timing line on stdout for the lifecycle benchmark. Without
/// it the app prints nothing, as the diagnostics rules require.
pub(in crate::app) const SUMMARY_LOG_ENV: &str = "SUISUIVIEW_HANDOFF_LOG";
pub(in crate::app) const WGPU_PREWARM_TIMEOUT: Duration = Duration::from_secs(10);

pub(crate) struct WinitHostOptions {
    pub(crate) store: StateStore,
    pub(crate) ipc_listener: Option<crate::single_instance::IpcListener>,
    pub(crate) startup_open_path: Option<PathBuf>,
    pub(crate) startup_open: Option<StartupOpen>,
    pub(crate) icon: egui::IconData,
    pub(crate) default_window_size: [f32; 2],
    pub(crate) min_window_size: [f32; 2],
}

pub(crate) fn glow_forced() -> bool {
    std::env::var_os(FORCE_GLOW_ENV).is_some()
}

pub(crate) fn enabled_for_settings(settings: &AppSettings) -> bool {
    matches!(settings.renderer_mode, RendererMode::Wgpu)
}

// HostFailure is intentionally rich diagnostic data; boxing it would only obscure the error path.
#[allow(clippy::result_large_err)]
pub(crate) fn run(options: WinitHostOptions, wgpu_direct: bool) -> Result<(), HostFailure> {
    let event_loop = winit::event_loop::EventLoop::<()>::new()
        .map_err(|error| HostFailure::new(HostFailureStage::EventLoop, error.to_string()))?;
    let wake_proxy = event_loop.create_proxy();
    let mut app = WinitHostApp::new(options, wgpu_direct, wake_proxy);
    let result = event_loop.run_app(&mut app);
    if let Some(failure) = app.failure.take() {
        return Err(failure);
    }
    result.map_err(|error| {
        HostFailure::with_metrics(
            HostFailureStage::EventLoop,
            format!("failed to run app handoff preview: {error}"),
            app.metrics.clone(),
        )
    })
}

#[derive(Debug, Clone)]
pub(crate) struct HostFailure {
    pub(crate) stage: HostFailureStage,
    pub(crate) error: String,
    pub(crate) metrics: WinitHostMetrics,
}

impl HostFailure {
    pub(in crate::app) fn new(stage: HostFailureStage, error: String) -> Self {
        Self {
            stage,
            error: error.clone(),
            metrics: WinitHostMetrics {
                error: Some(error),
                ..WinitHostMetrics::default()
            },
        }
    }

    pub(in crate::app) fn with_metrics(
        stage: HostFailureStage,
        error: String,
        mut metrics: WinitHostMetrics,
    ) -> Self {
        metrics.error = Some(error.clone());
        Self {
            stage,
            error,
            metrics,
        }
    }
}

struct HostStartFailure {
    stage: HostFailureStage,
    error: String,
}

impl HostStartFailure {
    fn new(stage: HostFailureStage, error: String) -> Self {
        Self { stage, error }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub(crate) enum HostFailureStage {
    WindowCreate,
    EventLoop,
    GlCreate,
    GlSwap,
    WgpuPrewarm,
    WgpuSurfaceAttach,
    WgpuRenderState,
    /// While running, twice within a short time (see `gpu_recovery`).
    WgpuDeviceLost,
}

impl HostFailureStage {
    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::WindowCreate => "window_create",
            Self::EventLoop => "event_loop",
            Self::GlCreate => "gl_create",
            Self::GlSwap => "gl_swap",
            Self::WgpuPrewarm => "wgpu_prewarm",
            Self::WgpuSurfaceAttach => "wgpu_surface_attach",
            Self::WgpuRenderState => "wgpu_render_state",
            Self::WgpuDeviceLost => "wgpu_device_lost",
        }
    }

    /// Window-system and event-loop failures unrelated to the GPU driver
    /// should not permanently switch the user's renderer preference to
    /// LowMemoryGlow.
    pub(crate) fn should_demote_gpu(self) -> bool {
        !matches!(self, Self::WindowCreate | Self::EventLoop)
    }
}

struct WinitHostApp {
    options: Option<WinitHostOptions>,
    // true: build the window and attach a WGPU surface directly (renderer_mode
    // Wgpu). false: run the Glow-only host (LowMemoryGlow) for the whole session.
    wgpu_direct: bool,
    started_at: Instant,
    stage: Option<Stage>,
    prewarm_rx: Option<mpsc::Receiver<PrewarmReport>>,
    prewarmed_wgpu: Option<PrewarmedWgpu>,
    metrics: WinitHostMetrics,
    failure: Option<HostFailure>,
    summary_printed: bool,
    // Reactive control flow for the steady-state host (Glow-only, or the WGPU
    // stage after handoff): egui's repaint callback records the next requested
    // redraw time here so `about_to_wait` can `WaitUntil` it instead of
    // busy-polling. `None` means idle (wait for input).
    redraw_deadline: Arc<Mutex<Option<Instant>>>,
    // Wakes the (possibly sleeping) event loop when a repaint is requested from
    // another thread, so background work (image loads, thumbnails) is shown
    // without waiting for the next input event.
    wake_proxy: winit::event_loop::EventLoopProxy<()>,
    /// Authoritative logical inner size, defended against winit 0.30's mixed-DPI
    /// drag storms (see DpiSizeGuard docs).
    dpi_size_guard: DpiSizeGuard,
    // Saved placement (restore rect + maximized flag), captured when the window
    // is created (non-maximized) and applied at the first-frame reveal so the
    // first show lands directly at the saved rect on the correct monitor. See
    // `glow_window::reveal_main_window`.
    startup_placement: glow_window::StartupPlacement,
    monitor_color: Option<super::monitor_color::MonitorColor>,
}

enum Stage {
    Glow {
        app: SuiSuiViewApp,
        gl_window: GlutinWindowContext,
        gl: Arc<glow::Context>,
        egui_glow: egui_glow::EguiGlow,
    },
    Wgpu {
        app: SuiSuiViewApp,
        window: winit::window::Window,
        egui_state: egui_winit::State,
        painter: Painter,
        viewport_info: egui::ViewportInfo,
    },
}

#[derive(Debug, Clone, Default, Serialize)]
pub(crate) struct WinitHostMetrics {
    pub(crate) first_glow_present_ms: Option<f64>,
    pub(crate) last_glow_present_ms: Option<f64>,
    pub(crate) handoff_started_ms: Option<f64>,
    pub(crate) glow_destroy_ms: Option<f64>,
    pub(crate) gl_context_destroy_ms: Option<f64>,
    pub(crate) wgpu_painter_new_ms: Option<f64>,
    pub(crate) wgpu_set_window_ms: Option<f64>,
    pub(crate) first_wgpu_present_ms: Option<f64>,
    pub(crate) handoff_gap_ms: Option<f64>,
    pub(crate) prewarm_started_ms: Option<f64>,
    pub(crate) prewarm_ready_ms: Option<f64>,
    pub(crate) prewarm_init_ms: Option<f64>,
    pub(crate) prewarm_adapter_name: Option<String>,
    pub(crate) prewarm_backend: Option<String>,
    pub(crate) prewarm_device_type: Option<String>,
    pub(crate) used_prewarmed_wgpu: bool,
    pub(crate) prewarm_error: Option<String>,
    pub(crate) error: Option<String>,
    /// Native host: paint attempts until the window was first shown.
    pub(crate) first_frame_attempts: Option<u32>,
    /// Native host: when the window was shown without a presented frame,
    /// because presenting kept failing (see `first_frame_skip`).
    pub(crate) reveal_timed_out_ms: Option<f64>,
    /// Native host: wgpu's surface error on the last skipped first frame.
    pub(crate) first_frame_skip: Option<String>,
}

impl WinitHostApp {
    fn new(
        options: WinitHostOptions,
        wgpu_direct: bool,
        wake_proxy: winit::event_loop::EventLoopProxy<()>,
    ) -> Self {
        Self {
            options: Some(options),
            wgpu_direct,
            started_at: Instant::now(),
            stage: None,
            monitor_color: None,
            prewarm_rx: None,
            prewarmed_wgpu: None,
            metrics: WinitHostMetrics::default(),
            failure: None,
            summary_printed: false,
            redraw_deadline: Arc::new(Mutex::new(None)),
            wake_proxy,
            dpi_size_guard: DpiSizeGuard::new(),
            startup_placement: glow_window::StartupPlacement::default(),
        }
    }

    fn redraw(&mut self, event_loop: &winit::event_loop::ActiveEventLoop) {
        let Some(stage) = self.stage.take() else {
            return;
        };
        match stage {
            Stage::Glow {
                app,
                gl_window,
                gl,
                egui_glow,
            } => self.redraw_glow(event_loop, app, gl_window, gl, egui_glow),
            Stage::Wgpu {
                app,
                window,
                egui_state,
                painter,
                viewport_info,
            } => self.redraw_wgpu(event_loop, app, window, egui_state, painter, viewport_info),
        }
    }

    /// Register egui's repaint callback (records the next redraw deadline and
    /// wakes the loop). Shared by the Glow and WGPU-direct start paths.
    fn install_repaint_callback(&self, egui_ctx: &egui::Context) {
        let deadline = self.redraw_deadline.clone();
        let wake_proxy = self.wake_proxy.clone();
        egui_ctx.set_request_repaint_callback(move |info| {
            let at = Instant::now() + info.delay;
            {
                let mut slot = deadline
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                *slot = Some(slot.map_or(at, |current| current.min(at)));
            }
            // Wake the event loop so it re-evaluates the deadline; needed when
            // the request comes from a non-UI thread while idle.
            let _ = wake_proxy.send_event(());
        });
    }

    fn start_prewarm(&mut self) -> Result<(), String> {
        if self.prewarm_rx.is_some() || self.prewarmed_wgpu.is_some() {
            return Ok(());
        }
        if self.metrics.prewarm_started_ms.is_some() {
            return Err(self.metrics.prewarm_error.clone().unwrap_or_else(|| {
                "WGPU prewarm was already attempted without producing a usable device".to_owned()
            }));
        }
        self.metrics.prewarm_started_ms = Some(elapsed_ms(self.started_at.elapsed()));
        let started_at = self.started_at;
        let (sender, receiver) = mpsc::channel();
        if let Err(error) = std::thread::Builder::new()
            .name("suisuiview-app-handoff-prewarm-wgpu".to_owned())
            .spawn(move || {
                let _ = sender.send(run_wgpu_prewarm(started_at));
            })
        {
            let error = format!("failed to spawn WGPU prewarm thread: {error}");
            self.metrics.prewarm_error = Some(error.clone());
            return Err(error);
        }
        self.prewarm_rx = Some(receiver);
        Ok(())
    }

    fn apply_prewarm_report(&mut self, report: PrewarmReport) {
        self.metrics.prewarm_ready_ms = Some(report.ready_ms);
        self.metrics.prewarm_init_ms = Some(report.init_ms);
        self.metrics.prewarm_adapter_name = report.adapter_name;
        self.metrics.prewarm_backend = report.backend;
        self.metrics.prewarm_device_type = report.device_type;
        match report.result {
            Ok(prewarmed) => {
                self.prewarmed_wgpu = Some(prewarmed);
            }
            Err(error) => {
                self.metrics.prewarm_error = Some(error);
            }
        }
    }

    fn poll_prewarm(&mut self) {
        let Some(receiver) = self.prewarm_rx.take() else {
            return;
        };
        match receiver.try_recv() {
            Ok(report) => self.apply_prewarm_report(report),
            Err(mpsc::TryRecvError::Empty) => {
                self.prewarm_rx = Some(receiver);
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                self.metrics.prewarm_error = Some("prewarm thread disconnected".to_owned());
            }
        }
    }

    /// Wait a bounded amount of time for WGPU prewarm. On any failure the
    /// WGPU-direct startup must return to `main`, which performs the existing
    /// persisted Glow demotion + process restart. Retrying device creation in
    /// this hidden-window process can repeat the same driver hang indefinitely.
    fn wait_for_prewarm(&mut self) -> Result<(), String> {
        if self.prewarmed_wgpu.is_some() {
            return Ok(());
        }
        let Some(receiver) = self.prewarm_rx.take() else {
            let error = self.metrics.prewarm_error.clone().unwrap_or_else(|| {
                "WGPU prewarm receiver was unavailable before startup completed".to_owned()
            });
            self.metrics.prewarm_error = Some(error.clone());
            return Err(error);
        };
        match recv_prewarm_report(&receiver, WGPU_PREWARM_TIMEOUT) {
            Ok(report) => self.apply_prewarm_report(report),
            Err(error) => {
                self.metrics.prewarm_error = Some(error.clone());
                return Err(error);
            }
        }
        if let Some(error) = self.metrics.prewarm_error.clone() {
            return Err(error);
        }
        if self.prewarmed_wgpu.is_none() {
            let error = "WGPU prewarm completed without producing a usable device".to_owned();
            self.metrics.prewarm_error = Some(error.clone());
            return Err(error);
        }
        Ok(())
    }

    fn fail(
        &mut self,
        event_loop: &winit::event_loop::ActiveEventLoop,
        stage: HostFailureStage,
        error: String,
    ) {
        self.metrics.error = Some(error.clone());
        self.failure = Some(HostFailure::with_metrics(
            stage,
            error,
            self.metrics.clone(),
        ));
        self.print_summary();
        event_loop.exit();
    }

    fn print_summary(&mut self) {
        if self.summary_printed || std::env::var_os(SUMMARY_LOG_ENV).is_none() {
            return;
        }
        self.summary_printed = true;
        println!("{}", self.metrics.summary_line());
    }
}

impl WinitHostMetrics {
    /// The `SUISUIVIEW_HANDOFF_LOG` line both hosts print; field names keep
    /// their historical handoff-era spelling for the lifecycle benchmark.
    pub(in crate::app) fn summary_line(&self) -> String {
        format!(
            "app_handoff_preview glow_first_visible_ms={:.3} last_glow_present_ms={:.3} handoff_started_ms={:.3} glow_destroy_ms={:.3} gl_context_destroy_ms={:.3} wgpu_painter_new_ms={:.3} wgpu_set_window_ms={:.3} first_wgpu_present_ms={:.3} handoff_gap_ms={:.3} prewarm_started_ms={:.3} prewarm_ready_ms={:.3} prewarm_init_ms={:.3} prewarm_adapter={} prewarm_backend={} prewarm_device_type={} used_prewarmed_wgpu={} prewarm_error={} error={} first_frame_attempts={} reveal_timed_out_ms={:.3} first_frame_skip={}",
            self.first_glow_present_ms.unwrap_or(-1.0),
            self.last_glow_present_ms.unwrap_or(-1.0),
            self.handoff_started_ms.unwrap_or(-1.0),
            self.glow_destroy_ms.unwrap_or(-1.0),
            self.gl_context_destroy_ms.unwrap_or(-1.0),
            self.wgpu_painter_new_ms.unwrap_or(-1.0),
            self.wgpu_set_window_ms.unwrap_or(-1.0),
            self.first_wgpu_present_ms.unwrap_or(-1.0),
            self.handoff_gap_ms.unwrap_or(-1.0),
            self.prewarm_started_ms.unwrap_or(-1.0),
            self.prewarm_ready_ms.unwrap_or(-1.0),
            self.prewarm_init_ms.unwrap_or(-1.0),
            self.prewarm_adapter_name.as_deref().unwrap_or("unknown"),
            self.prewarm_backend.as_deref().unwrap_or("unknown"),
            self.prewarm_device_type.as_deref().unwrap_or("unknown"),
            self.used_prewarmed_wgpu,
            self.prewarm_error.as_deref().unwrap_or("none"),
            self.error.as_deref().unwrap_or("none"),
            self.first_frame_attempts.map_or(-1, i64::from),
            self.reveal_timed_out_ms.unwrap_or(-1.0),
            self.first_frame_skip.as_deref().unwrap_or("none"),
        )
    }
}

impl winit::application::ApplicationHandler<()> for WinitHostApp {
    fn resumed(&mut self, event_loop: &winit::event_loop::ActiveEventLoop) {
        if self.stage.is_some() {
            return;
        }
        // renderer_mode Wgpu builds the window + attaches a WGPU surface
        // directly; LowMemoryGlow runs the Glow-only host.
        if self.wgpu_direct {
            if let Err(failure) = self.start_wgpu_direct(event_loop) {
                self.fail(event_loop, failure.stage, failure.error);
            }
        } else if let Err(error) = self.start_glow(event_loop) {
            self.fail(event_loop, HostFailureStage::GlCreate, error);
        }
    }

    fn window_event(
        &mut self,
        event_loop: &winit::event_loop::ActiveEventLoop,
        _window_id: winit::window::WindowId,
        mut event: winit::event::WindowEvent,
    ) {
        let _stall_scope =
            crate::core::stall_trace::scope(crate::core::stall_trace::Stage::WindowEvent);
        // Resolve the event window up front and read its LIVE visibility +
        // maximized state, so the DPI guard never resizes/learns from a maximized
        // window (OS-determined size) and never emits a correction while the window
        // is still hidden (which could land post-reveal). See `window_live_state`
        // for why this reads Win32 style bits rather than winit's cached flags.
        let window = match self.stage.as_ref() {
            Some(Stage::Glow { gl_window, .. }) => Some(gl_window.window()),
            Some(Stage::Wgpu { window, .. }) => Some(window),
            None => None,
        };
        let live = window
            .map(window_live_state)
            .unwrap_or(dpi_guard::WindowLiveState {
                visible: true,
                maximized: false,
            });
        // Non-consuming: the event still flows to egui below (see the method doc).
        if let Some((w, h)) = self.dpi_size_guard.defend_scale_change(&mut event, live) {
            // A stale DPI suggested rect was applied as a plain Resized with no
            // scale event to hang the correction on; re-request the tracked size.
            if let Some(window) = window {
                let _ = window.request_inner_size(winit::dpi::PhysicalSize::new(w, h));
            }
        }
        if matches!(
            event,
            winit::event::WindowEvent::CloseRequested | winit::event::WindowEvent::Destroyed
        ) {
            self.print_summary();
            event_loop.exit();
            return;
        }
        if matches!(event, winit::event::WindowEvent::RedrawRequested) {
            self.redraw(event_loop);
            return;
        }

        if let Some(stage) = self.stage.as_mut() {
            match stage {
                Stage::Glow {
                    gl_window,
                    egui_glow,
                    ..
                } => Self::glow_window_event(event, gl_window, egui_glow),
                Stage::Wgpu {
                    window,
                    egui_state,
                    painter,
                    ..
                } => Self::wgpu_window_event(event, window, painter, egui_state),
            }
        }
    }

    fn about_to_wait(&mut self, event_loop: &winit::event_loop::ActiveEventLoop) {
        use winit::event_loop::ControlFlow;

        // Bootstrap the first frame (Glow, or the first WGPU frame for
        // WGPU-direct) so we can reveal and measure it.
        let needs_first_frame = match self.stage {
            Some(Stage::Glow { .. }) => self.metrics.first_glow_present_ms.is_none(),
            Some(Stage::Wgpu { .. }) => self.metrics.first_wgpu_present_ms.is_none(),
            None => false,
        };
        if needs_first_frame {
            self.redraw(event_loop);
            event_loop.set_control_flow(ControlFlow::Poll);
            return;
        }

        // Reactive steady state (both the Glow-only host and the WGPU-direct
        // stage): sleep until egui's next requested repaint or an input event
        // instead of rendering every loop iteration.
        let deadline = *self
            .redraw_deadline
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match deadline {
            Some(at) if at <= Instant::now() => {
                match self.stage.as_ref() {
                    Some(Stage::Glow { gl_window, .. }) => gl_window.window().request_redraw(),
                    Some(Stage::Wgpu { window, .. }) => window.request_redraw(),
                    None => {}
                }
                event_loop.set_control_flow(ControlFlow::Poll);
            }
            Some(at) => event_loop.set_control_flow(ControlFlow::WaitUntil(at)),
            None => event_loop.set_control_flow(ControlFlow::Wait),
        }
    }

    fn exiting(&mut self, _event_loop: &winit::event_loop::ActiveEventLoop) {
        if let Some(Stage::Glow { egui_glow, .. }) = self.stage.as_mut() {
            egui_glow.destroy();
        }
        if let Some(Stage::Glow { app, .. } | Stage::Wgpu { app, .. }) = self.stage.as_mut() {
            app.finish_copy_before_exit();
        }
        // The window is gone; give running plugins their orderly shutdown.
        crate::core::plugin::runtime::shutdown_current();
    }
}

pub(in crate::app) fn elapsed_ms(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

/// The window's live visibility + maximized style, read from Win32
/// (`IsWindowVisible`/`IsZoomed`). Deliberately NOT winit's cached
/// `is_maximized()`/visibility: the reveal path shows+maximizes via
/// `SetWindowPlacement`, whose `Resized` reaches `window_event` BEFORE the
/// winit-flag reconcile (`set_visible(true)`/`set_maximized(true)`) runs, so
/// winit's cached flags still lag at that instant while the live style bits are
/// already correct. The DPI guard depends on the true state to avoid (a)
/// fighting/shrinking the freshly maximized window and (b) emitting a correction
/// while the window is still hidden that lands post-reveal.
#[cfg(target_os = "windows")]
fn window_live_state(window: &winit::window::Window) -> dpi_guard::WindowLiveState {
    use windows_sys::Win32::UI::WindowsAndMessaging::{IsWindowVisible, IsZoomed};
    use winit::raw_window_handle::{HasWindowHandle as _, RawWindowHandle};

    let Ok(RawWindowHandle::Win32(win32)) = window.window_handle().map(|handle| handle.as_raw())
    else {
        // No raw handle: default to visible/non-maximized (behavior as before the
        // gate, i.e. the guard is free to act).
        return dpi_guard::WindowLiveState {
            visible: true,
            maximized: false,
        };
    };
    let hwnd = win32.hwnd.get() as windows_sys::Win32::Foundation::HWND;
    dpi_guard::WindowLiveState {
        visible: unsafe { IsWindowVisible(hwnd) != 0 },
        maximized: unsafe { IsZoomed(hwnd) != 0 },
    }
}

#[cfg(not(target_os = "windows"))]
fn window_live_state(_window: &winit::window::Window) -> dpi_guard::WindowLiveState {
    dpi_guard::WindowLiveState {
        visible: true,
        maximized: false,
    }
}

#[cfg(test)]
mod stage_tests {
    use super::HostFailureStage;

    #[test]
    fn only_gpu_stages_demote_the_renderer() {
        for stage in [HostFailureStage::WindowCreate, HostFailureStage::EventLoop] {
            assert!(
                !stage.should_demote_gpu(),
                "{} must not demote",
                stage.key()
            );
        }
        for stage in [
            HostFailureStage::GlCreate,
            HostFailureStage::GlSwap,
            HostFailureStage::WgpuPrewarm,
            HostFailureStage::WgpuSurfaceAttach,
            HostFailureStage::WgpuRenderState,
        ] {
            assert!(stage.should_demote_gpu(), "{} must demote", stage.key());
        }
    }
}
