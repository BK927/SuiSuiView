//! OpenGL on the native window for the LowMemoryGlow renderer: the same
//! glutin display, config and context choices the winit host makes through
//! glutin-winit (`ApiPreference::FallbackEgl`, i.e. WGL then EGL), built from
//! the raw HWND instead of a winit window.

use egui_wgpu::wgpu::rwh;
use glutin::config::ConfigTemplateBuilder;
use glutin::context::{ContextApi, ContextAttributesBuilder, NotCurrentGlContext as _};
use glutin::display::{Display, DisplayApiPreference, GetGlDisplay as _, GlDisplay as _};
use glutin::prelude::GlSurface as _;
use glutin::surface::{SurfaceAttributesBuilder, SwapInterval, WindowSurface};
use std::ffi::CString;
use std::num::NonZeroU32;

pub(super) struct GlowSurface {
    // Field order is drop order: the surface and context go before the
    // display, and all of them before the window the host destroys later.
    gl_surface: glutin::surface::Surface<WindowSurface>,
    gl_context: glutin::context::PossiblyCurrentContext,
    _gl_display: Display,
}

impl GlowSurface {
    /// # Safety
    /// `raw_window` must stay a live window until the surface is dropped.
    pub(super) unsafe fn new(
        raw_window: rwh::RawWindowHandle,
        size: [u32; 2],
    ) -> Result<(Self, glow::Context), String> {
        let raw_display = rwh::RawDisplayHandle::Windows(rwh::WindowsDisplayHandle::new());
        let display = unsafe {
            Display::new(
                raw_display,
                DisplayApiPreference::WglThenEgl(Some(raw_window)),
            )
        }
        .map_err(|error| format!("failed to create GL config: {error}"))?;
        let template = ConfigTemplateBuilder::new()
            .prefer_hardware_accelerated(None)
            .with_depth_size(0)
            .with_stencil_size(0)
            .with_transparency(false)
            .compatible_with_native_window(raw_window)
            .build();
        let config = unsafe { display.find_configs(template) }
            .map_err(|error| format!("failed to create GL config: {error}"))?
            .next()
            .ok_or_else(|| "failed to create GL config: no config available".to_owned())?;
        let gl_display = config.display();
        let context_attributes = ContextAttributesBuilder::new().build(Some(raw_window));
        let fallback_attributes = ContextAttributesBuilder::new()
            .with_context_api(ContextApi::Gles(None))
            .build(Some(raw_window));
        let not_current = unsafe { gl_display.create_context(&config, &context_attributes) }
            .or_else(|_| unsafe { gl_display.create_context(&config, &fallback_attributes) })
            .map_err(|error| format!("failed to create GL context: {error}"))?;
        let width = NonZeroU32::new(size[0]).unwrap_or(NonZeroU32::MIN);
        let height = NonZeroU32::new(size[1]).unwrap_or(NonZeroU32::MIN);
        let surface_attributes =
            SurfaceAttributesBuilder::<WindowSurface>::new().build(raw_window, width, height);
        let gl_surface = unsafe { gl_display.create_window_surface(&config, &surface_attributes) }
            .map_err(|error| format!("failed to create GL surface: {error}"))?;
        let gl_context = not_current
            .make_current(&gl_surface)
            .map_err(|error| format!("failed to make GL context current: {error}"))?;
        gl_surface
            .set_swap_interval(&gl_context, SwapInterval::Wait(NonZeroU32::MIN))
            .map_err(|error| format!("failed to set swap interval: {error}"))?;
        let gl = unsafe {
            glow::Context::from_loader_function(|symbol| {
                let symbol = CString::new(symbol).expect("GL symbol names should not contain NUL");
                gl_display.get_proc_address(&symbol)
            })
        };
        Ok((
            Self {
                gl_surface,
                gl_context,
                _gl_display: gl_display,
            },
            gl,
        ))
    }

    pub(super) fn resize(&self, size: [u32; 2]) {
        let (Some(width), Some(height)) = (NonZeroU32::new(size[0]), NonZeroU32::new(size[1]))
        else {
            return;
        };
        self.gl_surface.resize(&self.gl_context, width, height);
    }

    pub(super) fn swap_buffers(&self) -> Result<(), String> {
        self.gl_surface
            .swap_buffers(&self.gl_context)
            .map_err(|error| format!("failed to swap GL buffers: {error}"))
    }
}
