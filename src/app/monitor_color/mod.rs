//! Optional final-scene SDR color management for the WGPU host.
//! No worker, LUT, or offscreen scene is created while the setting is disabled.
use egui_wgpu::winit::Painter;

mod gpu;
mod loader;
mod scene;
pub(crate) const SCENE_FORMAT: wgpu::TextureFormat = scene::FORMAT;
#[cfg(test)]
mod tests;
#[cfg(target_os = "windows")]
mod windows;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum MonitorColorStatus {
    #[default]
    Off,
    Loading,
    Managed {
        profile: String,
    },
    SystemSrgb,
    Fallback {
        reason: MonitorColorFallback,
    },
}

/// Why monitor color management fell back to sRGB output. The hover text
/// shows it in the UI language; `error` fields keep the text Windows or
/// LittleCMS gave.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum MonitorColorFallback {
    WorkerStartFailed {
        error: String,
    },
    WorkerStopped,
    NoActiveDisplay,
    RendererUnavailable,
    WindowExceedsTextureLimit,
    SceneBudgetExceeded,
    /// A Windows color-system call failed with this Win32 error code.
    ProfileQueryFailed {
        call: &'static str,
        code: u32,
    },
    InvalidProfileName,
    ProfileOpenFailed {
        error: String,
    },
    ProfileReadFailed {
        error: String,
    },
    ProfileTooLarge,
    ProfileUnusable {
        error: String,
    },
    ProfileNonFiniteColors,
}

const MAX_SCENE_BYTES: u64 = 128 * 1024 * 1024;

impl MonitorColorFallback {
    pub(crate) fn text(&self, i18n: crate::core::i18n::I18n) -> String {
        let mib = |bytes: u64| (bytes / (1024 * 1024)).to_string();
        match self {
            Self::WorkerStartFailed { error } => i18n.with_vars(
                "adjust.monitor.reason.worker_start_failed",
                &[("error", error.clone())],
            ),
            Self::WorkerStopped => i18n.text("adjust.monitor.reason.worker_stopped"),
            Self::NoActiveDisplay => i18n.text("adjust.monitor.reason.no_display"),
            Self::RendererUnavailable => i18n.text("adjust.monitor.reason.renderer_unavailable"),
            Self::WindowExceedsTextureLimit => i18n.text("adjust.monitor.reason.window_too_large"),
            Self::SceneBudgetExceeded => i18n.with_vars(
                "adjust.monitor.reason.scene_budget",
                &[("limit", mib(MAX_SCENE_BYTES))],
            ),
            Self::ProfileQueryFailed { call, code } => i18n.with_vars(
                "adjust.monitor.reason.profile_query_failed",
                &[("call", (*call).to_owned()), ("code", code.to_string())],
            ),
            Self::InvalidProfileName => i18n.text("adjust.monitor.reason.invalid_profile_name"),
            Self::ProfileOpenFailed { error } => i18n.with_vars(
                "adjust.monitor.reason.profile_open_failed",
                &[("error", error.clone())],
            ),
            Self::ProfileReadFailed { error } => i18n.with_vars(
                "adjust.monitor.reason.profile_read_failed",
                &[("error", error.clone())],
            ),
            Self::ProfileTooLarge => i18n.with_vars(
                "adjust.monitor.reason.profile_too_large",
                &[("limit", mib(loader::MAX_PROFILE_BYTES))],
            ),
            Self::ProfileUnusable { error } => i18n.with_vars(
                "adjust.monitor.reason.profile_unusable",
                &[("error", error.clone())],
            ),
            Self::ProfileNonFiniteColors => i18n.text("adjust.monitor.reason.profile_non_finite"),
        }
    }
}

impl MonitorColorStatus {
    pub(crate) fn label(&self, i18n: crate::core::i18n::I18n) -> String {
        match self {
            Self::Off => i18n.text("adjust.monitor.off"),
            Self::Loading => i18n.text("adjust.monitor.loading"),
            Self::Managed { profile } => {
                i18n.with_vars("adjust.monitor.managed", &[("profile", profile.clone())])
            }
            Self::SystemSrgb => i18n.text("adjust.monitor.system_srgb"),
            Self::Fallback { .. } => i18n.text("adjust.monitor.fallback"),
        }
    }

    pub(crate) fn detail(&self, i18n: crate::core::i18n::I18n) -> Option<String> {
        match self {
            Self::Fallback { reason } => Some(reason.text(i18n)),
            _ => None,
        }
    }
}

pub(crate) fn status(ctx: &egui::Context) -> MonitorColorStatus {
    ctx.data(|data| {
        data.get_temp::<MonitorColorStatus>(status_id())
            .unwrap_or_default()
    })
}

fn status_id() -> egui::Id {
    egui::Id::new("monitor-color-output-status")
}

fn set_status(ctx: &egui::Context, value: MonitorColorStatus) {
    if status(ctx) != value {
        ctx.data_mut(|data| data.insert_temp(status_id(), value));
        ctx.request_repaint();
    }
}

/// Whether a paint reached the screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PaintOutcome {
    /// The frame was presented. egui-wgpu's winit `Painter` does not report
    /// dropped frames, so it always answers this.
    Presented,
    /// The surface had no texture to draw into, so nothing was presented.
    /// `error` names wgpu's surface error; `recreated` says the surface was
    /// reconfigured, so painting again at once may succeed.
    Skipped {
        error: &'static str,
        recreated: bool,
    },
}

/// The window painter the final output stage draws through: egui-wgpu's
/// winit `Painter`, or the native host's surface. Either way the textures in
/// `textures_delta.free` are freed, presented or not: egui sends each free
/// only once.
pub(crate) trait ColorPainter {
    fn render_state(&self) -> Option<egui_wgpu::RenderState>;
    fn paint_and_update_textures(
        &mut self,
        pixels_per_point: f32,
        clear_color: [f32; 4],
        clipped_primitives: &[egui::ClippedPrimitive],
        textures_delta: &egui::TexturesDelta,
    ) -> PaintOutcome;
}

impl ColorPainter for Painter {
    fn render_state(&self) -> Option<egui_wgpu::RenderState> {
        Painter::render_state(self)
    }

    fn paint_and_update_textures(
        &mut self,
        pixels_per_point: f32,
        clear_color: [f32; 4],
        clipped_primitives: &[egui::ClippedPrimitive],
        textures_delta: &egui::TexturesDelta,
    ) -> PaintOutcome {
        Painter::paint_and_update_textures(
            self,
            egui::ViewportId::ROOT,
            pixels_per_point,
            clear_color,
            clipped_primitives,
            textures_delta,
            Vec::new(),
        );
        free_textures_after_paint(self, &textures_delta.free);
        PaintOutcome::Presented
    }
}

/// egui-wgpu 0.32's `Painter::paint_and_update_textures` returns before
/// freeing `textures_delta.free` when the surface has no texture, and egui
/// never sends those frees again. Freeing them after the call closes that
/// leak; on a presented frame egui-wgpu has already freed them, and freeing
/// an unknown id does nothing.
pub(crate) fn free_textures_after_paint(painter: &Painter, free: &[egui::TextureId]) {
    if free.is_empty() {
        return;
    }
    if let Some(state) = painter.render_state() {
        let mut renderer = state.renderer.write();
        for id in free {
            renderer.free_texture(id);
        }
    }
}

#[derive(Default)]
pub(crate) struct MonitorColor {
    loader: Option<loader::ProfileLoader>,
    display: Option<String>,
    ready: Option<loader::LoadedProfile>,
    scene: Option<gpu::SceneTexture>,
    start_failed: bool,
}

impl MonitorColor {
    pub(crate) fn disable(ctx: &egui::Context) {
        set_status(ctx, MonitorColorStatus::Off);
    }

    fn update_profile(
        &mut self,
        ctx: &egui::Context,
        display: Option<String>,
        painter: &impl ColorPainter,
    ) {
        let Some(state) = painter.render_state() else {
            return;
        };
        if self.loader.is_none() && !self.start_failed {
            match loader::ProfileLoader::start(ctx.clone(), state) {
                Ok(loader) => self.loader = Some(loader),
                Err(reason) => {
                    self.start_failed = true;
                    set_status(ctx, MonitorColorStatus::Fallback { reason });
                }
            }
        }
        if display != self.display {
            self.display = display;
            self.ready = None;
            self.scene = None;
            if let (Some(display), Some(loader)) = (&self.display, &self.loader) {
                if loader.requests.send(display.clone()).is_ok() {
                    set_status(ctx, MonitorColorStatus::Loading);
                }
            }
        }
        if self.display.is_none() {
            self.ready = None;
            set_status(
                ctx,
                MonitorColorStatus::Fallback {
                    reason: MonitorColorFallback::NoActiveDisplay,
                },
            );
        }
        while let Some(loader) = &self.loader {
            match loader.results.try_recv() {
                Ok(loaded) => self.accept_loaded(ctx, loaded),
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.loader = None;
                    self.ready = None;
                    self.scene = None;
                    self.start_failed = true;
                    set_status(
                        ctx,
                        MonitorColorStatus::Fallback {
                            reason: MonitorColorFallback::WorkerStopped,
                        },
                    );
                    break;
                }
            }
        }
    }

    fn accept_loaded(&mut self, ctx: &egui::Context, loaded: loader::LoadedProfile) {
        if Some(&loaded.display) == self.display.as_ref() {
            set_status(ctx, loaded.status.clone());
            self.ready = Some(loaded);
        }
    }

    /// Choose the attachment before the app creates format-specific callbacks.
    /// UI setting changes take effect at the next frame boundary.
    /// `display` is the monitor's device name (winit's `MonitorHandle::name`)
    /// and `size` the window's client size in pixels.
    pub(crate) fn prepare(
        &mut self,
        ctx: &egui::Context,
        display: Option<String>,
        size: [u32; 2],
        painter: &impl ColorPainter,
    ) -> bool {
        self.update_profile(ctx, display, painter);
        let Some(ready) = &self.ready else {
            return false;
        };
        let Some(lut) = &ready.lut else {
            self.scene = None;
            return false;
        };
        let Some(state) = painter.render_state() else {
            return false;
        };
        if ready
            .renderer
            .as_ref()
            .is_none_or(|renderer| renderer.is_poisoned())
        {
            self.scene = None;
            set_status(
                ctx,
                MonitorColorStatus::Fallback {
                    reason: MonitorColorFallback::RendererUnavailable,
                },
            );
            return false;
        }
        if size.contains(&0) {
            return false;
        }
        if size
            .iter()
            .any(|value| *value > state.device.limits().max_texture_dimension_2d)
        {
            self.scene = None;
            set_status(
                ctx,
                MonitorColorStatus::Fallback {
                    reason: MonitorColorFallback::WindowExceedsTextureLimit,
                },
            );
            return false;
        }
        let scene_bytes = u64::from(size[0])
            * u64::from(size[1])
            * u64::from(SCENE_FORMAT.block_copy_size(None).unwrap_or(8));
        if scene_bytes > MAX_SCENE_BYTES {
            self.scene = None;
            set_status(
                ctx,
                MonitorColorStatus::Fallback {
                    reason: MonitorColorFallback::SceneBudgetExceeded,
                },
            );
            return false;
        }
        set_status(ctx, ready.status.clone());
        if self
            .scene
            .as_ref()
            .is_none_or(|scene| scene.size != size || scene.fingerprint != ready.fingerprint)
        {
            self.scene = Some(gpu::SceneTexture::new(
                &state.device,
                size,
                ready.fingerprint,
                lut,
            ));
        }
        true
    }

    /// Called only after `prepare` selected an FP16 frame. Textures and callback
    /// resources stay owned by the normal renderer so fallback never reuploads.
    /// The output painter frees `delta.free` and reports whether the frame
    /// was presented.
    pub(crate) fn paint(
        &mut self,
        painter: &mut impl ColorPainter,
        pixels_per_point: f32,
        clear: [f32; 4],
        primitives: &mut [egui::ClippedPrimitive],
        delta: &egui::TexturesDelta,
    ) -> PaintOutcome {
        let ready = self.ready.as_ref().unwrap();
        let lut = ready.lut.as_ref().unwrap();
        let state = painter.render_state().unwrap();
        let scene = self.scene.as_ref().unwrap();
        let size = scene.size;
        let mut composition = ready
            .renderer
            .as_ref()
            .unwrap()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let screen = egui_wgpu::ScreenDescriptor {
            size_in_pixels: size,
            pixels_per_point,
        };
        let mut encoder = state
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("display-color-compose"),
            });
        let before = {
            let mut surface_renderer = state.renderer.write();
            for (id, image) in &delta.set {
                surface_renderer.update_texture(&state.device, &state.queue, *id, image);
            }
            composition.borrow_textures(&state.device, &surface_renderer, primitives);
            std::mem::swap(
                &mut surface_renderer.callback_resources,
                &mut composition.renderer.callback_resources,
            );
            composition.renderer.update_buffers(
                &state.device,
                &state.queue,
                &mut encoder,
                primitives,
                &screen,
            )
        };
        {
            let pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("display-color-compose"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &scene.view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: clear[0] as f64,
                            g: clear[1] as f64,
                            b: clear[2] as f64,
                            a: 1.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            composition
                .renderer
                .render(&mut pass.forget_lifetime(), primitives, &screen);
        }
        std::mem::swap(
            &mut state.renderer.write().callback_resources,
            &mut composition.renderer.callback_resources,
        );
        drop(composition);
        // Composition and output execute in order on the same device/queue.
        state
            .queue
            .submit(before.into_iter().chain([encoder.finish()]));
        let rect = egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(size[0] as f32, size[1] as f32) / pixels_per_point,
        );
        let callback = egui_wgpu::Callback::new_paint_callback(
            rect,
            gpu::OutputCallback {
                lut: lut.clone(),
                binding: scene.binding.clone(),
            },
        );
        painter.paint_and_update_textures(
            pixels_per_point,
            clear,
            &[egui::ClippedPrimitive {
                clip_rect: rect,
                primitive: egui::epaint::Primitive::Callback(callback),
            }],
            &egui::TexturesDelta {
                set: Vec::new(),
                free: delta.free.clone(),
            },
        )
    }
}
