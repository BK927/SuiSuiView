//! The page shader's pipelines, built on a thread of their own.
//!
//! The driver of an integrated GPU needs seconds for the first one. Built at the
//! first page draw, they froze the window on every launch (#7). They are started
//! as soon as there is a device, and until they are ready pages are drawn plainly
//! through egui, without the upscaler.

use super::passes::{create_effect_pipeline_timed, EffectOutput};
use super::pools::INTERMEDIATE_TEXTURE_FORMAT;
use std::borrow::Cow;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

/// The first page waits this long, once. A fast GPU is ready within it, so its
/// first page does not change its look a moment after it appears.
const FIRST_PAGE_WAIT: Duration = Duration::from_millis(120);

#[derive(Clone)]
pub(super) struct EffectPipelines {
    pub(super) target_format: wgpu::TextureFormat,
    pub(super) texture_layout: wgpu::BindGroupLayout,
    pub(super) params_layout: wgpu::BindGroupLayout,
    /// Kept for pipelines of other target formats: once the driver has built one
    /// from this module, the next ones take milliseconds.
    pub(super) shader: wgpu::ShaderModule,
    pub(super) layout: wgpu::PipelineLayout,
    pub(super) display: wgpu::RenderPipeline,
    pub(super) intermediate: wgpu::RenderPipeline,
}

impl EffectPipelines {
    pub(super) fn new(device: &wgpu::Device, target_format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("suisuiview-gpu-effect-shader"),
            source: wgpu::ShaderSource::Wgsl(Cow::Borrowed(include_str!(
                "../../../crates/suisuiview-render/src/gpu_effect.wgsl"
            ))),
        });
        let texture_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("suisuiview-gpu-effect-texture-layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let params_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("suisuiview-gpu-effect-params-layout"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("suisuiview-gpu-effect-pipeline-layout"),
            bind_group_layouts: &[&texture_layout, &params_layout],
            push_constant_ranges: &[],
        });
        let display = create_effect_pipeline_timed(
            device,
            &shader,
            &layout,
            target_format,
            EffectOutput::Composite,
            "suisuiview-gpu-effect-pipeline",
        );
        let intermediate = create_effect_pipeline_timed(
            device,
            &shader,
            &layout,
            INTERMEDIATE_TEXTURE_FORMAT,
            EffectOutput::Intermediate,
            "suisuiview-gpu-effect-intermediate-pipeline",
        );
        Self {
            target_format,
            texture_layout,
            params_layout,
            shader,
            layout,
            display,
            intermediate,
        }
    }
}

/// The pipelines for the window's device, which may still be on their way.
#[derive(Clone)]
pub(in crate::app) struct EffectShader(Arc<Shared>);

struct Shared {
    state: Mutex<State>,
    changed: Condvar,
    /// Read every frame, so without the lock.
    ready: AtomicBool,
    waited: AtomicBool,
}

enum State {
    Building,
    Ready(EffectPipelines),
    /// Pages stay plain; the same failure is not repeated every frame.
    Failed,
}

impl EffectShader {
    /// Starts building and returns at once. `ctx` is repainted when it is done.
    pub(in crate::app) fn start(
        device: wgpu::Device,
        target_format: wgpu::TextureFormat,
        ctx: egui::Context,
    ) -> Self {
        Self::start_with(ctx, move || EffectPipelines::new(&device, target_format))
    }

    fn start_with(
        ctx: egui::Context,
        build: impl FnOnce() -> EffectPipelines + Send + 'static,
    ) -> Self {
        let shared = Arc::new(Shared {
            state: Mutex::new(State::Building),
            changed: Condvar::new(),
            ready: AtomicBool::new(false),
            waited: AtomicBool::new(false),
        });
        let worker = Arc::clone(&shared);
        let spawned = std::thread::Builder::new()
            .name("suisuiview-page-shader".to_owned())
            .spawn(move || {
                let state = match catch_unwind(AssertUnwindSafe(build)) {
                    Ok(pipelines) => State::Ready(pipelines),
                    Err(_) => State::Failed,
                };
                worker.finish(state);
                ctx.request_repaint();
            });
        if spawned.is_err() {
            shared.finish(State::Failed);
        }
        Self(shared)
    }

    #[cfg(test)]
    pub(super) fn built(device: &wgpu::Device, target_format: wgpu::TextureFormat) -> Self {
        Self(Arc::new(Shared {
            state: Mutex::new(State::Ready(EffectPipelines::new(device, target_format))),
            changed: Condvar::new(),
            ready: AtomicBool::new(true),
            waited: AtomicBool::new(true),
        }))
    }

    /// Whether pages can be drawn with the shader. Only the first call may wait,
    /// and only for `FIRST_PAGE_WAIT`.
    pub(in crate::app) fn is_ready(&self) -> bool {
        if self.0.ready.load(Ordering::Acquire) {
            return true;
        }
        if !self.0.waited.swap(true, Ordering::Relaxed) {
            let building = |state: &mut State| matches!(state, State::Building);
            let _ = self
                .0
                .changed
                .wait_timeout_while(self.0.state(), FIRST_PAGE_WAIT, building);
        }
        self.0.ready.load(Ordering::Acquire)
    }

    pub(super) fn pipelines(&self) -> Option<EffectPipelines> {
        match &*self.0.state() {
            State::Ready(pipelines) => Some(pipelines.clone()),
            State::Building | State::Failed => None,
        }
    }
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn finish(&self, state: State) {
        let ready = matches!(state, State::Ready(_));
        *self.state() = state;
        self.ready.store(ready, Ordering::Release);
        self.changed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    /// The window must keep responding however long the driver takes.
    #[test]
    fn only_the_first_page_waits_and_only_for_a_moment() {
        let (finish, finished) = std::sync::mpsc::channel::<()>();
        let shader = EffectShader::start_with(egui::Context::default(), move || {
            finished.recv().unwrap();
            panic!("the driver gave up");
        });
        let started = Instant::now();
        assert!(!shader.is_ready());
        assert!(started.elapsed() >= FIRST_PAGE_WAIT);
        let again = Instant::now();
        for _ in 0..100 {
            assert!(!shader.is_ready());
        }
        assert!(again.elapsed() < FIRST_PAGE_WAIT);

        // A failure leaves pages plain instead of ending the app.
        finish.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !matches!(*shader.0.state(), State::Failed) {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(!shader.is_ready() && shader.pipelines().is_none());
    }
}
