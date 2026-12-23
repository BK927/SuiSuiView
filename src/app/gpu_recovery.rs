//! Keeps the viewer usable when the GPU goes away while it runs.
//!
//! Windows restarts the graphics driver after a hang or an update. The WGPU
//! device is then gone for good: every later frame fails and the window stays
//! frozen on the last picture. The viewer restarts itself in the same renderer
//! and reopens the book. When that happens again soon after such a restart, the
//! driver is not stable enough and it restarts in the Glow renderer instead,
//! with the same notice a failed GPU start leaves.
//!
//! A lost or outdated surface is milder: configuring it again is enough.

use super::winit_host::{HostFailure, HostFailureStage};
use super::{fast_start, platform, SuiSuiViewApp};
use egui_wgpu::{wgpu, SurfaceErrorAction};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Unix time of the device loss that caused this process to be started.
const DEVICE_LOSS_RESTART_ENV: &str = "SUISUIVIEW_DEVICE_LOSS_RESTART_AT";
const REPEATED_LOSS_WINDOW: Duration = Duration::from_secs(10 * 60);
/// A surface that keeps failing is retried at this pace, not every frame.
const SURFACE_RETRY_DELAY: Duration = Duration::from_millis(100);

static DEVICE_LOST: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Recovery {
    SameRenderer,
    Glow,
}

/// `previous` is the loss that started this process, if one did.
fn recovery_for(previous: Option<Duration>, now: Duration) -> Recovery {
    match previous.and_then(|previous| now.checked_sub(previous)) {
        Some(since) if since <= REPEATED_LOSS_WINDOW => Recovery::Glow,
        _ => Recovery::SameRenderer,
    }
}

fn unix_now() -> Duration {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
}

pub(in crate::app) fn watch_device(ctx: &egui::Context, device: &wgpu::Device) {
    let ctx = ctx.clone();
    device.set_device_lost_callback(move |reason, message| {
        // Destroyed is the viewer itself closing.
        if reason == wgpu::DeviceLostReason::Unknown {
            eprintln!("SuiSuiView lost the GPU device: {message}");
            DEVICE_LOST.store(true, Ordering::Release);
            ctx.request_repaint();
        }
    });
}

/// What to do when the window's surface has no frame to draw into. The frame
/// is lost either way, so ask for another one.
pub(in crate::app) fn on_surface_error(
    ctx: &egui::Context,
    error: &wgpu::SurfaceError,
) -> SurfaceErrorAction {
    if ctx.input(|input| input.viewport().minimized) == Some(true) {
        // Expected while minimized: there is no area to draw on.
        return SurfaceErrorAction::SkipFrame;
    }
    ctx.request_repaint_after(SURFACE_RETRY_DELAY);
    match error {
        wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated => {
            SurfaceErrorAction::RecreateSurface
        }
        _ => SurfaceErrorAction::SkipFrame,
    }
}

impl SuiSuiViewApp {
    /// Runs at the start of every frame; does nothing unless the device is gone.
    pub(in crate::app) fn recover_from_lost_device(&mut self, ctx: &egui::Context) {
        // Taken once: when the restart itself fails, trying again every frame
        // would not help.
        if !DEVICE_LOST.swap(false, Ordering::AcqRel) || self.close_requested {
            return;
        }
        self.flush_deferred_state_save();
        let reopen = self.reopen_path();
        let now = unix_now();
        let previous = std::env::var(DEVICE_LOSS_RESTART_ENV)
            .ok()
            .and_then(|value| value.parse().ok())
            .map(Duration::from_secs);
        let restarted = match recovery_for(previous, now) {
            Recovery::SameRenderer => platform::restart_current_process_with(
                reopen.as_deref(),
                &[(DEVICE_LOSS_RESTART_ENV, now.as_secs().to_string())],
            ),
            Recovery::Glow => {
                let failure = HostFailure::new(
                    HostFailureStage::WgpuDeviceLost,
                    "the GPU device was lost again soon after a restart".to_owned(),
                );
                fast_start::disable_gpu_after_handoff_failure(
                    self.store.clone(),
                    &failure,
                    reopen.as_deref(),
                )
                .map_err(|error| error.to_string())
                .and_then(|_| platform::restart_current_process_into_glow(reopen.as_deref()))
            }
        };
        match restarted {
            Ok(()) => {
                self.close_requested = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            Err(error) => {
                eprintln!("SuiSuiView could not restart after losing the GPU: {error}");
                self.set_status(
                    self.i18n()
                        .with_vars("status.gpu_restart_failed", &[("error", error)]),
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_first_loss_keeps_the_renderer_and_a_repeated_one_falls_back_to_glow() {
        let now = Duration::from_secs(1_000_000);
        assert_eq!(recovery_for(None, now), Recovery::SameRenderer);
        assert_eq!(
            recovery_for(Some(now - Duration::from_secs(30)), now),
            Recovery::Glow
        );
        assert_eq!(
            recovery_for(Some(now - Duration::from_secs(3 * 60 * 60)), now),
            Recovery::SameRenderer
        );
        // A clock set back tells nothing about how recent the last one was.
        assert_eq!(
            recovery_for(Some(now + Duration::from_secs(60)), now),
            Recovery::SameRenderer
        );
    }

    #[test]
    fn a_lost_surface_is_configured_again_unless_minimized() {
        let ctx = egui::Context::default();
        let recreates = |ctx: &egui::Context, error| {
            matches!(
                on_surface_error(ctx, &error),
                SurfaceErrorAction::RecreateSurface
            )
        };
        assert!(recreates(&ctx, wgpu::SurfaceError::Lost));
        assert!(recreates(&ctx, wgpu::SurfaceError::Outdated));
        assert!(!recreates(&ctx, wgpu::SurfaceError::Timeout));

        let mut input = egui::RawInput::default();
        input
            .viewports
            .entry(egui::ViewportId::ROOT)
            .or_default()
            .minimized = Some(true);
        let _ = ctx.run(input, |_| {});
        assert!(!recreates(&ctx, wgpu::SurfaceError::Outdated));
    }
}
