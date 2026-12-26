//! WGPU presentation on the native window: egui-wgpu's winit `Painter`
//! without the winit window type. The surface is created from the raw HWND
//! and the device comes from the startup prewarm, exactly as the winit host
//! hands it to `Painter` through `WgpuSetupExisting`.

use super::super::monitor_color::PaintOutcome;
use egui_wgpu::{wgpu, RenderState, SurfaceErrorAction, WgpuConfiguration};
use wgpu::rwh;

pub(super) struct WgpuSurface {
    configuration: WgpuConfiguration,
    render_state: RenderState,
    surface: wgpu::Surface<'static>,
    width: u32,
    height: u32,
    /// Test seam: the next `get_current_texture` fails with this error.
    #[cfg(test)]
    pub(super) fail_next_acquire: Option<wgpu::SurfaceError>,
}

impl WgpuSurface {
    /// # Safety
    /// `raw_window` must stay a live window until the surface is dropped.
    pub(super) unsafe fn new(
        raw_window: rwh::RawWindowHandle,
        size: [u32; 2],
        configuration: WgpuConfiguration,
    ) -> Result<Self, String> {
        let instance = pollster::block_on(configuration.wgpu_setup.new_instance());
        let target = wgpu::SurfaceTargetUnsafe::RawHandle {
            raw_display_handle: rwh::RawDisplayHandle::Windows(rwh::WindowsDisplayHandle::new()),
            raw_window_handle: raw_window,
        };
        let surface = unsafe { instance.create_surface_unsafe(target) }
            .map_err(|error| format!("failed to attach WGPU surface: {error}"))?;
        let render_state = pollster::block_on(RenderState::create(
            &configuration,
            &instance,
            Some(&surface),
            None,
            1,
            true,
        ))
        .map_err(|error| format!("failed to attach WGPU surface: {error}"))?;
        let mut painter = Self {
            configuration,
            render_state,
            surface,
            width: size[0],
            height: size[1],
            #[cfg(test)]
            fail_next_acquire: None,
        };
        if size[0] > 0 && size[1] > 0 {
            painter.configure();
        }
        Ok(painter)
    }

    pub(super) fn device(&self) -> &wgpu::Device {
        &self.render_state.device
    }

    pub(super) fn target_format(&self) -> wgpu::TextureFormat {
        self.render_state.target_format
    }

    pub(super) fn is_integrated_gpu(&self) -> bool {
        self.render_state.adapter.get_info().device_type == wgpu::DeviceType::IntegratedGpu
    }

    pub(super) fn max_texture_side(&self) -> usize {
        self.render_state.device.limits().max_texture_dimension_2d as usize
    }

    fn configure(&mut self) {
        let render_state = &self.render_state;
        let Some(default) =
            self.surface
                .get_default_config(&render_state.adapter, self.width, self.height)
        else {
            return;
        };
        let mut config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format: render_state.target_format,
            present_mode: self.configuration.present_mode,
            alpha_mode: wgpu::CompositeAlphaMode::Auto,
            view_formats: vec![render_state.target_format],
            ..default
        };
        if let Some(latency) = self.configuration.desired_maximum_frame_latency {
            config.desired_maximum_frame_latency = latency;
        }
        self.surface.configure(&render_state.device, &config);
    }

    /// egui-wgpu's `on_window_resized`: zero sizes (minimized) keep the old
    /// configuration.
    pub(super) fn resize(&mut self, size: [u32; 2]) {
        if size[0] == 0 || size[1] == 0 || size == [self.width, self.height] {
            return;
        }
        self.width = size[0];
        self.height = size[1];
        self.configure();
    }

    /// egui-wgpu's `paint_and_update_textures` for one surface, no MSAA, no
    /// depth buffer and no screenshots. Unlike egui-wgpu it reports whether
    /// the frame reached the screen, and it frees `textures_delta.free` even
    /// when it did not: egui sends each free once, so a skipped frame that
    /// kept them would leak those GPU textures.
    pub(super) fn paint_and_update_textures(
        &mut self,
        pixels_per_point: f32,
        clear_color: [f32; 4],
        clipped_primitives: &[egui::ClippedPrimitive],
        textures_delta: &egui::TexturesDelta,
    ) -> PaintOutcome {
        let outcome = self.paint(
            pixels_per_point,
            clear_color,
            clipped_primitives,
            textures_delta,
        );
        // After the submit on a presented frame (it may still use them);
        // a skipped frame submitted nothing.
        let mut renderer = self.render_state.renderer.write();
        for id in &textures_delta.free {
            renderer.free_texture(id);
        }
        outcome
    }

    fn acquire(&self) -> Result<wgpu::SurfaceTexture, wgpu::SurfaceError> {
        #[cfg(test)]
        if let Some(error) = self.fail_next_acquire.clone() {
            return Err(error);
        }
        self.surface.get_current_texture()
    }

    fn paint(
        &mut self,
        pixels_per_point: f32,
        clear_color: [f32; 4],
        clipped_primitives: &[egui::ClippedPrimitive],
        textures_delta: &egui::TexturesDelta,
    ) -> PaintOutcome {
        let render_state = &self.render_state;
        let mut encoder =
            render_state
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("encoder"),
                });
        let screen_descriptor = egui_wgpu::ScreenDescriptor {
            size_in_pixels: [self.width, self.height],
            pixels_per_point,
        };
        let user_cmd_bufs = {
            let mut renderer = render_state.renderer.write();
            for (id, image_delta) in &textures_delta.set {
                renderer.update_texture(
                    &render_state.device,
                    &render_state.queue,
                    *id,
                    image_delta,
                );
            }
            renderer.update_buffers(
                &render_state.device,
                &render_state.queue,
                &mut encoder,
                clipped_primitives,
                &screen_descriptor,
            )
        };

        let output_frame = match self.acquire() {
            Ok(frame) => frame,
            Err(error) => {
                let key = surface_error_key(&error);
                let recreated = match (*self.configuration.on_surface_error)(error) {
                    SurfaceErrorAction::RecreateSurface => {
                        self.configure();
                        true
                    }
                    SurfaceErrorAction::SkipFrame => false,
                };
                return PaintOutcome::Skipped {
                    error: key,
                    recreated,
                };
            }
        };
        {
            let renderer = render_state.renderer.read();
            let view = output_frame
                .texture
                .create_view(&wgpu::TextureViewDescriptor::default());
            let render_pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("egui_render"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: f64::from(clear_color[0]),
                            g: f64::from(clear_color[1]),
                            b: f64::from(clear_color[2]),
                            a: f64::from(clear_color[3]),
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            renderer.render(
                &mut render_pass.forget_lifetime(),
                clipped_primitives,
                &screen_descriptor,
            );
        }
        render_state
            .queue
            .submit(user_cmd_bufs.into_iter().chain([encoder.finish()]));
        output_frame.present();
        PaintOutcome::Presented
    }
}

/// wgpu's surface error as a short key for metrics and the startup trace.
fn surface_error_key(error: &wgpu::SurfaceError) -> &'static str {
    match error {
        wgpu::SurfaceError::Timeout => "timeout",
        wgpu::SurfaceError::Outdated => "outdated",
        wgpu::SurfaceError::Lost => "lost",
        wgpu::SurfaceError::OutOfMemory => "out_of_memory",
        wgpu::SurfaceError::Other => "other",
    }
}

impl super::super::monitor_color::ColorPainter for WgpuSurface {
    fn render_state(&self) -> Option<RenderState> {
        Some(self.render_state.clone())
    }

    fn paint_and_update_textures(
        &mut self,
        pixels_per_point: f32,
        clear_color: [f32; 4],
        clipped_primitives: &[egui::ClippedPrimitive],
        textures_delta: &egui::TexturesDelta,
    ) -> PaintOutcome {
        WgpuSurface::paint_and_update_textures(
            self,
            pixels_per_point,
            clear_color,
            clipped_primitives,
            textures_delta,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::winit_host::prewarm::run_wgpu_prewarm;
    use super::super::super::winit_host::tuned_wgpu_configuration;
    use super::super::placement::{CreateGeometry, StartupPlan};
    use super::super::window::{Shared, Window};
    use super::*;
    use egui_wgpu::WgpuSetupExisting;

    #[test]
    #[ignore = "requires a local WGPU adapter and creates a native window; run locally with --ignored"]
    fn a_skipped_frame_still_frees_the_textures_egui_released() {
        let shared = Shared::new([200.0, 150.0]);
        let plan = StartupPlan {
            geometry: CreateGeometry::OsDefault {
                inner_logical: [320.0, 240.0],
            },
            maximized: false,
            restore_rect: None,
        };
        let icon = egui::IconData {
            rgba: vec![255; 16 * 16 * 4],
            width: 16,
            height: 16,
        };
        let window = Window::create(&shared, &plan, "SuiSuiView test", &icon).expect("window");
        let prewarmed = run_wgpu_prewarm(std::time::Instant::now())
            .result
            .expect("a local WGPU adapter");
        let mut config = tuned_wgpu_configuration(&egui::Context::default());
        config.wgpu_setup = WgpuSetupExisting {
            instance: prewarmed.instance,
            adapter: prewarmed.adapter,
            device: prewarmed.device,
            queue: prewarmed.queue,
        }
        .into();
        let raw = window.raw_window_handle().expect("window handle");
        // SAFETY: the window outlives the surface (dropped first below).
        let mut surface =
            unsafe { WgpuSurface::new(raw, shared.client_size(), config) }.expect("surface");

        let id = egui::TextureId::Managed(4242);
        let image = egui::ColorImage::filled([4, 4], egui::Color32::WHITE);
        let upload = egui::TexturesDelta {
            set: vec![(
                id,
                egui::epaint::ImageDelta::full(image, egui::TextureOptions::LINEAR),
            )],
            free: Vec::new(),
        };
        surface.paint_and_update_textures(1.0, [0.0; 4], &[], &upload);
        let uploaded = surface.render_state.renderer.read().texture(&id).is_some();
        assert!(uploaded, "the texture is uploaded");

        surface.fail_next_acquire = Some(wgpu::SurfaceError::Timeout);
        let release = egui::TexturesDelta {
            set: Vec::new(),
            free: vec![id],
        };
        let outcome = surface.paint_and_update_textures(1.0, [0.0; 4], &[], &release);
        assert_eq!(
            outcome,
            PaintOutcome::Skipped {
                error: "timeout",
                recreated: false
            }
        );
        let kept = surface.render_state.renderer.read().texture(&id).is_some();
        assert!(!kept, "a skipped frame frees what egui released");

        surface.fail_next_acquire = None;
        let outcome = surface.paint_and_update_textures(1.0, [0.0; 4], &[], &release);
        assert_eq!(outcome, PaintOutcome::Presented);
        drop(surface);
        drop(window);
    }
}
