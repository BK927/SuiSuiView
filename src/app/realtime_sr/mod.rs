#[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
use crate::core::perf_trace::{self, PerfField};
use crate::core::state::WgpuUpscaleMethod;
use crossbeam_channel::{bounded, Receiver, TryRecvError};
use std::borrow::Cow;
use std::thread;
#[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
use std::time::{Duration, Instant};
use wgpu::util::DeviceExt;

mod acnet;
mod anime4k;
mod artcnn;
pub(super) mod background;

use acnet::AcnetRenderer;
use anime4k::{Anime4kMRenderer, Anime4kSRenderer};
use artcnn::ArtcnnRenderer;

pub(super) const TEXTURE_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
const CUNNY_INPUT_SLOTS: usize = 8;
const CUNNY_OUTPUT_SLOTS: usize = 3;
const CUNNY_INTERMEDIATE_CAPACITY: usize = 16;
const DUMMY_READ: usize = CUNNY_INTERMEDIATE_CAPACITY;
const DUMMY_OUT0: usize = DUMMY_READ + 1;
const DUMMY_OUT1: usize = DUMMY_READ + 2;
const DUMMY_OUT2: usize = DUMMY_READ + 3;

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct CunnyParams {
    source_width: u32,
    source_height: u32,
    output_width: u32,
    output_height: u32,
}

pub(super) struct RealtimeSrResources {
    cunny: Option<CunnyRenderer>,
    anime4k_s: Option<Anime4kSRenderer>,
    anime4k_m: Option<Anime4kMRenderer>,
    artcnn: Option<ArtcnnRenderer>,
    acnet: Option<AcnetRenderer>,
}

pub(super) struct RealtimeSrOutput {
    pub(super) texture: wgpu::Texture,
    pub(super) view: wgpu::TextureView,
    pub(super) size: [usize; 2],
    pub(super) byte_size: usize,
}

impl RealtimeSrResources {
    pub(super) fn new() -> Self {
        Self {
            cunny: None,
            anime4k_s: None,
            anime4k_m: None,
            artcnn: None,
            acnet: None,
        }
    }

    pub(super) fn is_supported(method: WgpuUpscaleMethod) -> bool {
        matches!(
            method,
            WgpuUpscaleMethod::CunnyVeryfastNvl
                | WgpuUpscaleMethod::CunnyVeryfastSoft
                | WgpuUpscaleMethod::CunnyFasterNvl
                | WgpuUpscaleMethod::CunnyFasterSoft
                | WgpuUpscaleMethod::CunnyFasterDs
                | WgpuUpscaleMethod::CunnyFastNvl
                | WgpuUpscaleMethod::CunnyFastSoft
                | WgpuUpscaleMethod::CunnyFastDs
                | WgpuUpscaleMethod::Cunny2x12Soft
                | WgpuUpscaleMethod::Cunny2x12Ds
                | WgpuUpscaleMethod::Cunny3x12Nvl
                | WgpuUpscaleMethod::Cunny3x12Soft
                | WgpuUpscaleMethod::Cunny3x12Ds
                | WgpuUpscaleMethod::Cunny4x12Nvl
                | WgpuUpscaleMethod::Cunny4x12Soft
                | WgpuUpscaleMethod::Cunny4x12Ds
                | WgpuUpscaleMethod::Cunny4x16Nvl
                | WgpuUpscaleMethod::Cunny4x16Soft
                | WgpuUpscaleMethod::Cunny4x16Ds
                | WgpuUpscaleMethod::Cunny4x24Nvl
                | WgpuUpscaleMethod::Cunny4x24Soft
                | WgpuUpscaleMethod::Cunny4x24Ds
                | WgpuUpscaleMethod::Cunny4x32Nvl
                | WgpuUpscaleMethod::Cunny8x32Nvl
                | WgpuUpscaleMethod::WgslAnime4kV32CnnX2S
                | WgpuUpscaleMethod::WgslAnime4kV32CnnX2M
                | WgpuUpscaleMethod::WgslArtcnnC4F16
                | WgpuUpscaleMethod::WgslArtcnnC4F16Dn
                | WgpuUpscaleMethod::WgslArtcnnC4F16Ds
                | WgpuUpscaleMethod::WgslArtcnnC4F32
                | WgpuUpscaleMethod::WgslArtcnnC4F32Dn
                | WgpuUpscaleMethod::WgslArtcnnC4F32Ds
                | WgpuUpscaleMethod::WgslAcnetF8B4Luma
                | WgpuUpscaleMethod::WgslAcnetF8B4BoxLuma
                | WgpuUpscaleMethod::WgslAcnetF8B4HdnLuma
                | WgpuUpscaleMethod::WgslAcnetF8B4BoxHdnLuma
        )
    }

    pub(super) fn output_size(method: WgpuUpscaleMethod, source_size: [usize; 2]) -> [usize; 2] {
        if Self::is_supported(method) {
            [
                source_size[0].saturating_mul(2),
                source_size[1].saturating_mul(2),
            ]
        } else {
            source_size
        }
    }

    pub(super) fn render(
        &mut self,
        method: WgpuUpscaleMethod,
        _request_key: u64,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        source_view: &wgpu::TextureView,
        source_size: [usize; 2],
    ) -> Option<RealtimeSrOutput> {
        match method {
            WgpuUpscaleMethod::CunnyVeryfastNvl
            | WgpuUpscaleMethod::CunnyVeryfastSoft
            | WgpuUpscaleMethod::CunnyFasterNvl
            | WgpuUpscaleMethod::CunnyFasterSoft
            | WgpuUpscaleMethod::CunnyFasterDs
            | WgpuUpscaleMethod::CunnyFastNvl
            | WgpuUpscaleMethod::CunnyFastSoft
            | WgpuUpscaleMethod::CunnyFastDs
            | WgpuUpscaleMethod::Cunny2x12Soft
            | WgpuUpscaleMethod::Cunny2x12Ds
            | WgpuUpscaleMethod::Cunny3x12Nvl
            | WgpuUpscaleMethod::Cunny3x12Soft
            | WgpuUpscaleMethod::Cunny3x12Ds
            | WgpuUpscaleMethod::Cunny4x12Nvl
            | WgpuUpscaleMethod::Cunny4x12Soft
            | WgpuUpscaleMethod::Cunny4x12Ds
            | WgpuUpscaleMethod::Cunny4x16Nvl
            | WgpuUpscaleMethod::Cunny4x16Soft
            | WgpuUpscaleMethod::Cunny4x16Ds
            | WgpuUpscaleMethod::Cunny4x24Nvl
            | WgpuUpscaleMethod::Cunny4x24Soft
            | WgpuUpscaleMethod::Cunny4x24Ds
            | WgpuUpscaleMethod::Cunny4x32Nvl
            | WgpuUpscaleMethod::Cunny8x32Nvl => self
                .cunny
                .get_or_insert_with(|| CunnyRenderer::new(device))
                .render(method, device, encoder, source_view, source_size),
            WgpuUpscaleMethod::WgslAnime4kV32CnnX2S => Some(
                self.anime4k_s
                    .get_or_insert_with(|| Anime4kSRenderer::new(device))
                    .render(device, encoder, source_view, source_size),
            ),
            WgpuUpscaleMethod::WgslAnime4kV32CnnX2M => Some(
                self.anime4k_m
                    .get_or_insert_with(|| Anime4kMRenderer::new(device))
                    .render(device, encoder, source_view, source_size),
            ),
            method if method.is_artcnn() => self
                .artcnn
                .get_or_insert_with(ArtcnnRenderer::new)
                .render(method, device, encoder, source_view, source_size),
            WgpuUpscaleMethod::WgslAcnetF8B4Luma
            | WgpuUpscaleMethod::WgslAcnetF8B4BoxLuma
            | WgpuUpscaleMethod::WgslAcnetF8B4HdnLuma
            | WgpuUpscaleMethod::WgslAcnetF8B4BoxHdnLuma => self
                .acnet
                .get_or_insert_with(|| AcnetRenderer::new(device))
                .render(method, device, encoder, source_view, source_size),
            _ => None,
        }
    }

    pub(super) fn is_compiled(&self, method: WgpuUpscaleMethod) -> bool {
        if !method.is_cunny() {
            return true;
        }
        self.cunny.as_ref().is_some_and(|cunny| {
            cunny.variants.iter().any(|variant| {
                variant.method == method && matches!(variant.pipelines, CunnyPipelines::Ready(_))
            })
        })
    }

    pub(super) fn has_pending_async_work(&self, method: WgpuUpscaleMethod) -> bool {
        match method {
            method if method.is_artcnn() => {
                self.artcnn.as_ref().is_some_and(ArtcnnRenderer::is_loading)
            }
            method if method.is_cunny() => self
                .cunny
                .as_ref()
                .is_some_and(|cunny| cunny.is_compiling(method)),
            _ => false,
        }
    }

    pub(super) fn warm_up_async(&mut self, method: WgpuUpscaleMethod, device: &wgpu::Device) {
        if method.is_artcnn() {
            self.artcnn
                .get_or_insert_with(ArtcnnRenderer::new)
                .warm_up(method, device);
        }
        if method.is_cunny() {
            self.cunny
                .get_or_insert_with(|| CunnyRenderer::new(device))
                .prepare_pipelines(method, device);
        }
    }
}

struct CunnyRenderer {
    bind_group_layout: wgpu::BindGroupLayout,
    pipeline_layout: wgpu::PipelineLayout,
    variants: Vec<CunnyVariant>,
    dummies: CunnyDummies,
}

/// What a CuNNy pass binds to the slots its pass table maps to `DUMMY_*`:
/// one read texture and one per output slot, so no texture is bound for
/// both reading and writing in a pass. Binding checks only format and usage,
/// and no pass reads or writes those slots, so 1x1 textures do, made once
/// per renderer instead of at the source size on every render.
pub(super) struct CunnyDummies {
    read: wgpu::TextureView,
    outputs: [wgpu::TextureView; CUNNY_OUTPUT_SLOTS],
}

impl CunnyDummies {
    pub(super) fn new(device: &wgpu::Device) -> Self {
        // A view keeps its texture alive.
        let view = |index| {
            create_intermediate_texture(device, extent_for_size([1, 1]), index)
                .create_view(&wgpu::TextureViewDescriptor::default())
        };
        Self {
            read: view(DUMMY_READ),
            outputs: std::array::from_fn(|slot| view(dummy_output_index(slot))),
        }
    }

    /// The stand-in for pass-table index `index` (`DUMMY_READ` or above).
    pub(super) fn view(&self, index: usize) -> &wgpu::TextureView {
        if index == DUMMY_READ {
            &self.read
        } else {
            &self.outputs[index - DUMMY_OUT0]
        }
    }
}

struct CunnyVariant {
    method: WgpuUpscaleMethod,
    name: &'static str,
    shader: &'static str,
    entry_points: &'static [&'static str],
    pass_specs: &'static [CunnyPassSpec],
    intermediate_count: usize,
    pipelines: CunnyPipelines,
}

/// A CuNNy variant compiles up to 28 compute pipelines from a WGSL module of
/// up to 4.4 MB. That runs on a worker thread, as ArtCNN's load does, so the
/// paint thread never stalls; until the pipelines arrive the paint path draws
/// its non-SR fallback and asks for a repaint.
enum CunnyPipelines {
    NotStarted,
    Compiling(Receiver<Vec<wgpu::ComputePipeline>>),
    Ready(Vec<wgpu::ComputePipeline>),
    /// The compile worker ended without a result (it panicked); the variant
    /// stays on the fallback instead of retrying the same failure every frame.
    Failed,
}

#[derive(Clone, Copy)]
struct CunnyPassSpec {
    inputs: &'static [usize],
    outputs: &'static [usize],
}

impl CunnyRenderer {
    fn new(device: &wgpu::Device) -> Self {
        let mut layout_entries = Vec::with_capacity(1 + CUNNY_INPUT_SLOTS + CUNNY_OUTPUT_SLOTS + 2);
        layout_entries.push(texture_entry(0));
        for slot in 0..CUNNY_INPUT_SLOTS {
            layout_entries.push(texture_entry(input_binding(slot)));
        }
        for slot in 0..CUNNY_OUTPUT_SLOTS {
            layout_entries.push(storage_entry(output_binding(slot)));
        }
        layout_entries.push(storage_entry(final_binding()));
        layout_entries.push(wgpu::BindGroupLayoutEntry {
            binding: params_binding(),
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        });
        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("suisuiview-realtime-cunny-bind-group-layout"),
            entries: &layout_entries,
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("suisuiview-realtime-cunny-pipeline-layout"),
            bind_group_layouts: &[&bind_group_layout],
            push_constant_ranges: &[],
        });
        let variants = CUNNY_VARIANTS
            .iter()
            .map(|variant| CunnyVariant {
                method: variant.method,
                name: variant.name,
                shader: variant.shader,
                entry_points: variant.entry_points,
                pass_specs: variant.pass_specs,
                intermediate_count: intermediate_count(variant.pass_specs),
                pipelines: CunnyPipelines::NotStarted,
            })
            .collect();
        Self {
            bind_group_layout,
            pipeline_layout,
            variants,
            dummies: CunnyDummies::new(device),
        }
    }

    fn is_compiling(&self, method: WgpuUpscaleMethod) -> bool {
        self.variants.iter().any(|variant| {
            variant.method == method && matches!(variant.pipelines, CunnyPipelines::Compiling(_))
        })
    }

    /// Start compiling `method`'s pipelines on a worker thread, or collect
    /// them once the worker is done. Returns true when they are ready.
    fn prepare_pipelines(&mut self, method: WgpuUpscaleMethod, device: &wgpu::Device) -> bool {
        let layout = self.pipeline_layout.clone();
        let Some(variant) = self
            .variants
            .iter_mut()
            .find(|variant| variant.method == method)
        else {
            return false;
        };
        if let CunnyPipelines::Compiling(receiver) = &variant.pipelines {
            variant.pipelines = match receiver.try_recv() {
                Ok(pipelines) => CunnyPipelines::Ready(pipelines),
                Err(TryRecvError::Empty) => return false,
                Err(TryRecvError::Disconnected) => CunnyPipelines::Failed,
            };
        }
        if matches!(variant.pipelines, CunnyPipelines::NotStarted) {
            let (sender, receiver) = bounded(1);
            let worker_device = device.clone();
            let worker_layout = layout.clone();
            let (name, shader, entry_points) = (variant.name, variant.shader, variant.entry_points);
            let spawned = thread::Builder::new()
                .name("suisuiview-cunny-pipeline-compile".to_owned())
                .spawn(move || {
                    let _ = sender.send(compile_cunny_pipelines(
                        &worker_device,
                        &worker_layout,
                        name,
                        shader,
                        entry_points,
                    ));
                });
            variant.pipelines = match spawned {
                Ok(_) => CunnyPipelines::Compiling(receiver),
                // No thread available: compile here, as before the worker.
                Err(_) => CunnyPipelines::Ready(compile_cunny_pipelines(
                    device,
                    &layout,
                    variant.name,
                    variant.shader,
                    variant.entry_points,
                )),
            };
        }
        matches!(variant.pipelines, CunnyPipelines::Ready(_))
    }

    fn render(
        &mut self,
        method: WgpuUpscaleMethod,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        source_view: &wgpu::TextureView,
        source_size: [usize; 2],
    ) -> Option<RealtimeSrOutput> {
        if !self.prepare_pipelines(method, device) {
            return None;
        }
        let variant = self
            .variants
            .iter()
            .find(|variant| variant.method == method)
            .expect("CuNNy method should have a realtime variant");
        let CunnyPipelines::Ready(pipelines) = &variant.pipelines else {
            return None;
        };
        let output_size = RealtimeSrResources::output_size(method, source_size);
        let source_extent = extent_for_size(source_size);
        let output_extent = extent_for_size(output_size);
        let intermediates: Vec<wgpu::Texture> = (0..variant.intermediate_count)
            .map(|index| create_intermediate_texture(device, source_extent, index))
            .collect();
        let intermediate_views: Vec<wgpu::TextureView> = intermediates
            .iter()
            .map(|texture| texture.create_view(&wgpu::TextureViewDescriptor::default()))
            .collect();
        let output_texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some(variant.name),
            size: output_extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: TEXTURE_FORMAT,
            usage: wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let output_view = output_texture.create_view(&wgpu::TextureViewDescriptor::default());
        let params = CunnyParams {
            source_width: source_size[0] as u32,
            source_height: source_size[1] as u32,
            output_width: output_size[0] as u32,
            output_height: output_size[1] as u32,
        };
        let params_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("suisuiview-realtime-cunny-params"),
            contents: bytemuck::bytes_of(&params),
            usage: wgpu::BufferUsages::UNIFORM,
        });

        for (index, pass_spec) in variant.pass_specs.iter().enumerate() {
            let mut bind_entries =
                Vec::with_capacity(1 + CUNNY_INPUT_SLOTS + CUNNY_OUTPUT_SLOTS + 2);
            bind_entries.push(texture_binding(0, source_view));
            for slot in 0..CUNNY_INPUT_SLOTS {
                let input_index = pass_spec.inputs.get(slot).copied().unwrap_or(DUMMY_READ);
                bind_entries.push(texture_binding(
                    input_binding(slot),
                    intermediate_view(&intermediate_views, &self.dummies, input_index),
                ));
            }
            for slot in 0..CUNNY_OUTPUT_SLOTS {
                let output_index = pass_spec
                    .outputs
                    .get(slot)
                    .copied()
                    .unwrap_or_else(|| dummy_output_index(slot));
                bind_entries.push(storage_binding(
                    output_binding(slot),
                    intermediate_view(&intermediate_views, &self.dummies, output_index),
                ));
            }
            bind_entries.push(storage_binding(final_binding(), &output_view));
            bind_entries.push(wgpu::BindGroupEntry {
                binding: params_binding(),
                resource: params_buffer.as_entire_binding(),
            });
            let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some(variant.entry_points[index]),
                layout: &self.bind_group_layout,
                entries: &bind_entries,
            });
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some(variant.entry_points[index]),
                timestamp_writes: None,
            });
            pass.set_pipeline(&pipelines[index]);
            pass.set_bind_group(0, &bind_group, &[]);
            pass.dispatch_workgroups(
                (source_size[0] as u32).div_ceil(8),
                (source_size[1] as u32).div_ceil(8),
                1,
            );
        }

        Some(RealtimeSrOutput {
            texture: output_texture,
            view: output_view,
            size: output_size,
            byte_size: output_size[0]
                .saturating_mul(output_size[1])
                .saturating_mul(4),
        })
    }
}

fn compile_cunny_pipelines(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    name: &'static str,
    shader: &'static str,
    entry_points: &'static [&'static str],
) -> Vec<wgpu::ComputePipeline> {
    #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
    let compile_started = Instant::now();
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some(name),
        source: wgpu::ShaderSource::Wgsl(Cow::Borrowed(shader)),
    });
    let pipelines: Vec<_> = entry_points
        .iter()
        .map(|entry_point| {
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(entry_point),
                layout: Some(layout),
                module: &module,
                entry_point: Some(entry_point),
                compilation_options: Default::default(),
                cache: None,
            })
        })
        .collect();
    #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
    perf_trace::record_duration_if_at_least(
        "realtime_sr_pipeline_compile",
        compile_started.elapsed(),
        Duration::from_millis(16),
        &[
            PerfField::Str("method", name),
            PerfField::Usize("pipelines", pipelines.len()),
        ],
    );
    pipelines
}

fn intermediate_count(pass_specs: &[CunnyPassSpec]) -> usize {
    pass_specs
        .iter()
        .flat_map(|pass| pass.inputs.iter().chain(pass.outputs).copied())
        .filter(|&index| index < DUMMY_READ)
        .max()
        .map_or(0, |index| index + 1)
}

fn intermediate_view<'a>(
    intermediate_views: &'a [wgpu::TextureView],
    dummies: &'a CunnyDummies,
    index: usize,
) -> &'a wgpu::TextureView {
    if index >= DUMMY_READ {
        dummies.view(index)
    } else {
        &intermediate_views[index]
    }
}

struct CunnyVariantSource {
    method: WgpuUpscaleMethod,
    name: &'static str,
    shader: &'static str,
    entry_points: &'static [&'static str],
    pass_specs: &'static [CunnyPassSpec],
}

// One allocation shared by foreground and background builders. A const table
// promotes its embedded shader strings separately in each codegen unit.
static CUNNY_VARIANTS: [CunnyVariantSource; 24] = [
    CunnyVariantSource {
        method: WgpuUpscaleMethod::CunnyVeryfastNvl,
        name: "CuNNy veryfast NVL",
        shader: include_str!("../../../crates/suisuiview-render/src/cunny_veryfast_nvl.wgsl"),
        entry_points: &CUNNY_VERYFAST_NVL_ENTRY_POINTS,
        pass_specs: &CUNNY_VERYFAST_NVL_PASSES,
    },
    CunnyVariantSource {
        method: WgpuUpscaleMethod::CunnyVeryfastSoft,
        name: "CuNNy veryfast SOFT",
        shader: include_str!("../../../crates/suisuiview-render/src/cunny_veryfast_soft.wgsl"),
        entry_points: &CUNNY_VERYFAST_SOFT_ENTRY_POINTS,
        pass_specs: &CUNNY_VERYFAST_SOFT_PASSES,
    },
    CunnyVariantSource {
        method: WgpuUpscaleMethod::CunnyFasterNvl,
        name: "CuNNy faster NVL",
        shader: include_str!("../../../crates/suisuiview-render/src/cunny_faster_nvl.wgsl"),
        entry_points: &CUNNY_FASTER_NVL_ENTRY_POINTS,
        pass_specs: &CUNNY_FASTER_NVL_PASSES,
    },
    CunnyVariantSource {
        method: WgpuUpscaleMethod::CunnyFasterSoft,
        name: "CuNNy faster SOFT",
        shader: include_str!("../../../crates/suisuiview-render/src/cunny_faster_soft.wgsl"),
        entry_points: &CUNNY_FASTER_SOFT_ENTRY_POINTS,
        pass_specs: &CUNNY_FASTER_SOFT_PASSES,
    },
    CunnyVariantSource {
        method: WgpuUpscaleMethod::CunnyFasterDs,
        name: "CuNNy faster DS",
        shader: include_str!("../../../crates/suisuiview-render/src/cunny_faster_ds.wgsl"),
        entry_points: &CUNNY_FASTER_DS_ENTRY_POINTS,
        pass_specs: &CUNNY_FASTER_DS_PASSES,
    },
    CunnyVariantSource {
        method: WgpuUpscaleMethod::CunnyFastNvl,
        name: "CuNNy fast NVL",
        shader: include_str!("../../../crates/suisuiview-render/src/cunny_fast_nvl.wgsl"),
        entry_points: &CUNNY_FAST_NVL_ENTRY_POINTS,
        pass_specs: &CUNNY_FAST_NVL_PASSES,
    },
    CunnyVariantSource {
        method: WgpuUpscaleMethod::CunnyFastSoft,
        name: "CuNNy fast SOFT",
        shader: include_str!("../../../crates/suisuiview-render/src/cunny_fast_soft.wgsl"),
        entry_points: &CUNNY_FAST_SOFT_ENTRY_POINTS,
        pass_specs: &CUNNY_FAST_SOFT_PASSES,
    },
    CunnyVariantSource {
        method: WgpuUpscaleMethod::CunnyFastDs,
        name: "CuNNy fast DS",
        shader: include_str!("../../../crates/suisuiview-render/src/cunny_fast_ds.wgsl"),
        entry_points: &CUNNY_FAST_DS_ENTRY_POINTS,
        pass_specs: &CUNNY_FAST_DS_PASSES,
    },
    CunnyVariantSource {
        method: WgpuUpscaleMethod::Cunny2x12Soft,
        name: "CuNNy 2x12 SOFT",
        shader: include_str!("../../../crates/suisuiview-render/src/cunny_2x12_soft.wgsl"),
        entry_points: &CUNNY_2X12_SOFT_ENTRY_POINTS,
        pass_specs: &CUNNY_2X12_MPV_PASSES,
    },
    CunnyVariantSource {
        method: WgpuUpscaleMethod::Cunny2x12Ds,
        name: "CuNNy 2x12 DS",
        shader: include_str!("../../../crates/suisuiview-render/src/cunny_2x12_ds.wgsl"),
        entry_points: &CUNNY_2X12_DS_ENTRY_POINTS,
        pass_specs: &CUNNY_2X12_MPV_PASSES,
    },
    CunnyVariantSource {
        method: WgpuUpscaleMethod::Cunny3x12Nvl,
        name: "CuNNy 3x12 NVL",
        shader: include_str!("../../../crates/suisuiview-render/src/cunny_3x12_nvl.wgsl"),
        entry_points: &CUNNY_3X12_NVL_ENTRY_POINTS,
        pass_specs: &CUNNY_3X12_NVL_PASSES,
    },
    CunnyVariantSource {
        method: WgpuUpscaleMethod::Cunny3x12Soft,
        name: "CuNNy 3x12 SOFT",
        shader: include_str!("../../../crates/suisuiview-render/src/cunny_3x12_soft.wgsl"),
        entry_points: &CUNNY_3X12_SOFT_ENTRY_POINTS,
        pass_specs: &CUNNY_3X12_NVL_PASSES,
    },
    CunnyVariantSource {
        method: WgpuUpscaleMethod::Cunny3x12Ds,
        name: "CuNNy 3x12 DS",
        shader: include_str!("../../../crates/suisuiview-render/src/cunny_3x12_ds.wgsl"),
        entry_points: &CUNNY_3X12_DS_ENTRY_POINTS,
        pass_specs: &CUNNY_3X12_NVL_PASSES,
    },
    CunnyVariantSource {
        method: WgpuUpscaleMethod::Cunny4x12Nvl,
        name: "CuNNy 4x12 NVL",
        shader: include_str!("../../../crates/suisuiview-render/src/cunny_4x12_nvl.wgsl"),
        entry_points: &CUNNY_4X12_NVL_ENTRY_POINTS,
        pass_specs: &CUNNY_4X12_NVL_PASSES,
    },
    CunnyVariantSource {
        method: WgpuUpscaleMethod::Cunny4x12Soft,
        name: "CuNNy 4x12 SOFT",
        shader: include_str!("../../../crates/suisuiview-render/src/cunny_4x12_soft.wgsl"),
        entry_points: &CUNNY_4X12_SOFT_ENTRY_POINTS,
        pass_specs: &CUNNY_4X12_NVL_PASSES,
    },
    CunnyVariantSource {
        method: WgpuUpscaleMethod::Cunny4x12Ds,
        name: "CuNNy 4x12 DS",
        shader: include_str!("../../../crates/suisuiview-render/src/cunny_4x12_ds.wgsl"),
        entry_points: &CUNNY_4X12_DS_ENTRY_POINTS,
        pass_specs: &CUNNY_4X12_NVL_PASSES,
    },
    CunnyVariantSource {
        method: WgpuUpscaleMethod::Cunny4x16Nvl,
        name: "CuNNy 4x16 NVL",
        shader: include_str!("../../../crates/suisuiview-render/src/cunny_4x16_nvl.wgsl"),
        entry_points: &CUNNY_4X16_NVL_ENTRY_POINTS,
        pass_specs: &CUNNY_4X16_NVL_PASSES,
    },
    CunnyVariantSource {
        method: WgpuUpscaleMethod::Cunny4x16Soft,
        name: "CuNNy 4x16 SOFT",
        shader: include_str!("../../../crates/suisuiview-render/src/cunny_4x16_soft.wgsl"),
        entry_points: &CUNNY_4X16_SOFT_ENTRY_POINTS,
        pass_specs: &CUNNY_4X16_NVL_PASSES,
    },
    CunnyVariantSource {
        method: WgpuUpscaleMethod::Cunny4x16Ds,
        name: "CuNNy 4x16 DS",
        shader: include_str!("../../../crates/suisuiview-render/src/cunny_4x16_ds.wgsl"),
        entry_points: &CUNNY_4X16_DS_ENTRY_POINTS,
        pass_specs: &CUNNY_4X16_NVL_PASSES,
    },
    CunnyVariantSource {
        method: WgpuUpscaleMethod::Cunny4x24Nvl,
        name: "CuNNy 4x24 NVL",
        shader: include_str!("../../../crates/suisuiview-render/src/cunny_4x24_nvl.wgsl"),
        entry_points: &CUNNY_4X24_NVL_ENTRY_POINTS,
        pass_specs: &CUNNY_4X24_NVL_PASSES,
    },
    CunnyVariantSource {
        method: WgpuUpscaleMethod::Cunny4x24Soft,
        name: "CuNNy 4x24 SOFT",
        shader: include_str!("../../../crates/suisuiview-render/src/cunny_4x24_soft.wgsl"),
        entry_points: &CUNNY_4X24_SOFT_ENTRY_POINTS,
        pass_specs: &CUNNY_4X24_NVL_PASSES,
    },
    CunnyVariantSource {
        method: WgpuUpscaleMethod::Cunny4x24Ds,
        name: "CuNNy 4x24 DS",
        shader: include_str!("../../../crates/suisuiview-render/src/cunny_4x24_ds.wgsl"),
        entry_points: &CUNNY_4X24_DS_ENTRY_POINTS,
        pass_specs: &CUNNY_4X24_NVL_PASSES,
    },
    CunnyVariantSource {
        method: WgpuUpscaleMethod::Cunny4x32Nvl,
        name: "CuNNy 4x32 NVL",
        shader: include_str!("../../../crates/suisuiview-render/src/cunny_4x32_nvl.wgsl"),
        entry_points: &CUNNY_4X32_NVL_ENTRY_POINTS,
        pass_specs: &CUNNY_4X32_NVL_PASSES,
    },
    CunnyVariantSource {
        method: WgpuUpscaleMethod::Cunny8x32Nvl,
        name: "CuNNy 8x32 NVL",
        shader: include_str!("../../../crates/suisuiview-render/src/cunny_8x32_nvl.wgsl"),
        entry_points: &CUNNY_8X32_NVL_ENTRY_POINTS,
        pass_specs: &CUNNY_8X32_NVL_PASSES,
    },
];

const CUNNY_VERYFAST_NVL_ENTRY_POINTS: [&str; 4] = [
    "cunny_veryfast_nvl_pass_0",
    "cunny_veryfast_nvl_pass_1",
    "cunny_veryfast_nvl_pass_2",
    "cunny_veryfast_nvl_pass_3",
];

const CUNNY_VERYFAST_SOFT_ENTRY_POINTS: [&str; 4] = [
    "cunny_veryfast_soft_pass_0",
    "cunny_veryfast_soft_pass_1",
    "cunny_veryfast_soft_pass_2",
    "cunny_veryfast_soft_pass_3",
];

const CUNNY_FASTER_NVL_ENTRY_POINTS: [&str; 4] = [
    "cunny_faster_nvl_pass_0",
    "cunny_faster_nvl_pass_1",
    "cunny_faster_nvl_pass_2",
    "cunny_faster_nvl_pass_3",
];

const CUNNY_FASTER_SOFT_ENTRY_POINTS: [&str; 4] = [
    "cunny_faster_soft_pass_0",
    "cunny_faster_soft_pass_1",
    "cunny_faster_soft_pass_2",
    "cunny_faster_soft_pass_3",
];

const CUNNY_FASTER_DS_ENTRY_POINTS: [&str; 4] = [
    "cunny_faster_ds_pass_0",
    "cunny_faster_ds_pass_1",
    "cunny_faster_ds_pass_2",
    "cunny_faster_ds_pass_3",
];

const CUNNY_FAST_NVL_ENTRY_POINTS: [&str; 4] = [
    "cunny_fast_nvl_pass_0",
    "cunny_fast_nvl_pass_1",
    "cunny_fast_nvl_pass_2",
    "cunny_fast_nvl_pass_3",
];

const CUNNY_FAST_SOFT_ENTRY_POINTS: [&str; 4] = [
    "cunny_fast_soft_pass_0",
    "cunny_fast_soft_pass_1",
    "cunny_fast_soft_pass_2",
    "cunny_fast_soft_pass_3",
];

const CUNNY_FAST_DS_ENTRY_POINTS: [&str; 4] = [
    "cunny_fast_ds_pass_0",
    "cunny_fast_ds_pass_1",
    "cunny_fast_ds_pass_2",
    "cunny_fast_ds_pass_3",
];

const CUNNY_2X12_SOFT_ENTRY_POINTS: [&str; 4] = [
    "cunny_2x12_soft_pass_0",
    "cunny_2x12_soft_pass_1",
    "cunny_2x12_soft_pass_2",
    "cunny_2x12_soft_pass_3",
];

const CUNNY_2X12_DS_ENTRY_POINTS: [&str; 4] = [
    "cunny_2x12_ds_pass_0",
    "cunny_2x12_ds_pass_1",
    "cunny_2x12_ds_pass_2",
    "cunny_2x12_ds_pass_3",
];

const CUNNY_3X12_NVL_ENTRY_POINTS: [&str; 5] = [
    "cunny_3x12_nvl_pass_0",
    "cunny_3x12_nvl_pass_1",
    "cunny_3x12_nvl_pass_2",
    "cunny_3x12_nvl_pass_3",
    "cunny_3x12_nvl_pass_4",
];

const CUNNY_3X12_SOFT_ENTRY_POINTS: [&str; 5] = [
    "cunny_3x12_soft_pass_0",
    "cunny_3x12_soft_pass_1",
    "cunny_3x12_soft_pass_2",
    "cunny_3x12_soft_pass_3",
    "cunny_3x12_soft_pass_4",
];

const CUNNY_3X12_DS_ENTRY_POINTS: [&str; 5] = [
    "cunny_3x12_ds_pass_0",
    "cunny_3x12_ds_pass_1",
    "cunny_3x12_ds_pass_2",
    "cunny_3x12_ds_pass_3",
    "cunny_3x12_ds_pass_4",
];

const CUNNY_4X12_NVL_ENTRY_POINTS: [&str; 6] = [
    "cunny_4x12_nvl_pass_0",
    "cunny_4x12_nvl_pass_1",
    "cunny_4x12_nvl_pass_2",
    "cunny_4x12_nvl_pass_3",
    "cunny_4x12_nvl_pass_4",
    "cunny_4x12_nvl_pass_5",
];

const CUNNY_4X12_SOFT_ENTRY_POINTS: [&str; 6] = [
    "cunny_4x12_soft_pass_0",
    "cunny_4x12_soft_pass_1",
    "cunny_4x12_soft_pass_2",
    "cunny_4x12_soft_pass_3",
    "cunny_4x12_soft_pass_4",
    "cunny_4x12_soft_pass_5",
];

const CUNNY_4X12_DS_ENTRY_POINTS: [&str; 6] = [
    "cunny_4x12_ds_pass_0",
    "cunny_4x12_ds_pass_1",
    "cunny_4x12_ds_pass_2",
    "cunny_4x12_ds_pass_3",
    "cunny_4x12_ds_pass_4",
    "cunny_4x12_ds_pass_5",
];

const CUNNY_4X16_NVL_ENTRY_POINTS: [&str; 11] = [
    "cunny_4x16_nvl_pass_0_chunk_0",
    "cunny_4x16_nvl_pass_0_chunk_1",
    "cunny_4x16_nvl_pass_1_chunk_0",
    "cunny_4x16_nvl_pass_1_chunk_1",
    "cunny_4x16_nvl_pass_2_chunk_0",
    "cunny_4x16_nvl_pass_2_chunk_1",
    "cunny_4x16_nvl_pass_3_chunk_0",
    "cunny_4x16_nvl_pass_3_chunk_1",
    "cunny_4x16_nvl_pass_4_chunk_0",
    "cunny_4x16_nvl_pass_4_chunk_1",
    "cunny_4x16_nvl_pass_5",
];

const CUNNY_4X16_SOFT_ENTRY_POINTS: [&str; 11] = [
    "cunny_4x16_soft_pass_0_chunk_0",
    "cunny_4x16_soft_pass_0_chunk_1",
    "cunny_4x16_soft_pass_1_chunk_0",
    "cunny_4x16_soft_pass_1_chunk_1",
    "cunny_4x16_soft_pass_2_chunk_0",
    "cunny_4x16_soft_pass_2_chunk_1",
    "cunny_4x16_soft_pass_3_chunk_0",
    "cunny_4x16_soft_pass_3_chunk_1",
    "cunny_4x16_soft_pass_4_chunk_0",
    "cunny_4x16_soft_pass_4_chunk_1",
    "cunny_4x16_soft_pass_5",
];

const CUNNY_4X16_DS_ENTRY_POINTS: [&str; 11] = [
    "cunny_4x16_ds_pass_0_chunk_0",
    "cunny_4x16_ds_pass_0_chunk_1",
    "cunny_4x16_ds_pass_1_chunk_0",
    "cunny_4x16_ds_pass_1_chunk_1",
    "cunny_4x16_ds_pass_2_chunk_0",
    "cunny_4x16_ds_pass_2_chunk_1",
    "cunny_4x16_ds_pass_3_chunk_0",
    "cunny_4x16_ds_pass_3_chunk_1",
    "cunny_4x16_ds_pass_4_chunk_0",
    "cunny_4x16_ds_pass_4_chunk_1",
    "cunny_4x16_ds_pass_5",
];

const CUNNY_4X24_NVL_ENTRY_POINTS: [&str; 11] = [
    "cunny_4x24_nvl_pass_0_chunk_0",
    "cunny_4x24_nvl_pass_0_chunk_1",
    "cunny_4x24_nvl_pass_1_chunk_0",
    "cunny_4x24_nvl_pass_1_chunk_1",
    "cunny_4x24_nvl_pass_2_chunk_0",
    "cunny_4x24_nvl_pass_2_chunk_1",
    "cunny_4x24_nvl_pass_3_chunk_0",
    "cunny_4x24_nvl_pass_3_chunk_1",
    "cunny_4x24_nvl_pass_4_chunk_0",
    "cunny_4x24_nvl_pass_4_chunk_1",
    "cunny_4x24_nvl_pass_5",
];

const CUNNY_4X24_SOFT_ENTRY_POINTS: [&str; 11] = [
    "cunny_4x24_soft_pass_0_chunk_0",
    "cunny_4x24_soft_pass_0_chunk_1",
    "cunny_4x24_soft_pass_1_chunk_0",
    "cunny_4x24_soft_pass_1_chunk_1",
    "cunny_4x24_soft_pass_2_chunk_0",
    "cunny_4x24_soft_pass_2_chunk_1",
    "cunny_4x24_soft_pass_3_chunk_0",
    "cunny_4x24_soft_pass_3_chunk_1",
    "cunny_4x24_soft_pass_4_chunk_0",
    "cunny_4x24_soft_pass_4_chunk_1",
    "cunny_4x24_soft_pass_5",
];

const CUNNY_4X24_DS_ENTRY_POINTS: [&str; 11] = [
    "cunny_4x24_ds_pass_0_chunk_0",
    "cunny_4x24_ds_pass_0_chunk_1",
    "cunny_4x24_ds_pass_1_chunk_0",
    "cunny_4x24_ds_pass_1_chunk_1",
    "cunny_4x24_ds_pass_2_chunk_0",
    "cunny_4x24_ds_pass_2_chunk_1",
    "cunny_4x24_ds_pass_3_chunk_0",
    "cunny_4x24_ds_pass_3_chunk_1",
    "cunny_4x24_ds_pass_4_chunk_0",
    "cunny_4x24_ds_pass_4_chunk_1",
    "cunny_4x24_ds_pass_5",
];

const CUNNY_4X32_NVL_ENTRY_POINTS: [&str; 16] = [
    "cunny_4x32_nvl_pass_0_chunk_0",
    "cunny_4x32_nvl_pass_0_chunk_1",
    "cunny_4x32_nvl_pass_0_chunk_2",
    "cunny_4x32_nvl_pass_1_chunk_0",
    "cunny_4x32_nvl_pass_1_chunk_1",
    "cunny_4x32_nvl_pass_1_chunk_2",
    "cunny_4x32_nvl_pass_2_chunk_0",
    "cunny_4x32_nvl_pass_2_chunk_1",
    "cunny_4x32_nvl_pass_2_chunk_2",
    "cunny_4x32_nvl_pass_3_chunk_0",
    "cunny_4x32_nvl_pass_3_chunk_1",
    "cunny_4x32_nvl_pass_3_chunk_2",
    "cunny_4x32_nvl_pass_4_chunk_0",
    "cunny_4x32_nvl_pass_4_chunk_1",
    "cunny_4x32_nvl_pass_4_chunk_2",
    "cunny_4x32_nvl_pass_5",
];

const CUNNY_8X32_NVL_ENTRY_POINTS: [&str; 28] = [
    "cunny_8x32_nvl_pass_0_chunk_0",
    "cunny_8x32_nvl_pass_0_chunk_1",
    "cunny_8x32_nvl_pass_0_chunk_2",
    "cunny_8x32_nvl_pass_1_chunk_0",
    "cunny_8x32_nvl_pass_1_chunk_1",
    "cunny_8x32_nvl_pass_1_chunk_2",
    "cunny_8x32_nvl_pass_2_chunk_0",
    "cunny_8x32_nvl_pass_2_chunk_1",
    "cunny_8x32_nvl_pass_2_chunk_2",
    "cunny_8x32_nvl_pass_3_chunk_0",
    "cunny_8x32_nvl_pass_3_chunk_1",
    "cunny_8x32_nvl_pass_3_chunk_2",
    "cunny_8x32_nvl_pass_4_chunk_0",
    "cunny_8x32_nvl_pass_4_chunk_1",
    "cunny_8x32_nvl_pass_4_chunk_2",
    "cunny_8x32_nvl_pass_5_chunk_0",
    "cunny_8x32_nvl_pass_5_chunk_1",
    "cunny_8x32_nvl_pass_5_chunk_2",
    "cunny_8x32_nvl_pass_6_chunk_0",
    "cunny_8x32_nvl_pass_6_chunk_1",
    "cunny_8x32_nvl_pass_6_chunk_2",
    "cunny_8x32_nvl_pass_7_chunk_0",
    "cunny_8x32_nvl_pass_7_chunk_1",
    "cunny_8x32_nvl_pass_7_chunk_2",
    "cunny_8x32_nvl_pass_8_chunk_0",
    "cunny_8x32_nvl_pass_8_chunk_1",
    "cunny_8x32_nvl_pass_8_chunk_2",
    "cunny_8x32_nvl_pass_9",
];

const CUNNY_VERYFAST_NVL_PASSES: [CunnyPassSpec; 4] = [
    CunnyPassSpec {
        inputs: &[DUMMY_READ, DUMMY_READ, DUMMY_READ],
        outputs: &[0, 1, DUMMY_OUT0],
    },
    CunnyPassSpec {
        inputs: &[0, 1, DUMMY_READ],
        outputs: &[2, 3, DUMMY_OUT0],
    },
    CunnyPassSpec {
        inputs: &[2, 3, DUMMY_READ],
        outputs: &[0, DUMMY_OUT0, DUMMY_OUT1],
    },
    CunnyPassSpec {
        inputs: &[0, DUMMY_READ, DUMMY_READ],
        outputs: &[DUMMY_OUT0, DUMMY_OUT1, DUMMY_OUT2],
    },
];

const CUNNY_FASTER_NVL_PASSES: [CunnyPassSpec; 4] = [
    CunnyPassSpec {
        inputs: &[DUMMY_READ, DUMMY_READ, DUMMY_READ],
        outputs: &[0, 1, DUMMY_OUT0],
    },
    CunnyPassSpec {
        inputs: &[0, 1, DUMMY_READ],
        outputs: &[2, 3, DUMMY_OUT0],
    },
    CunnyPassSpec {
        inputs: &[2, 3, DUMMY_READ],
        outputs: &[0, 1, DUMMY_OUT0],
    },
    CunnyPassSpec {
        inputs: &[0, 1, DUMMY_READ],
        outputs: &[DUMMY_OUT0, DUMMY_OUT1, DUMMY_OUT2],
    },
];

const CUNNY_VERYFAST_SOFT_PASSES: [CunnyPassSpec; 4] = [
    CunnyPassSpec {
        inputs: &[DUMMY_READ, DUMMY_READ, DUMMY_READ],
        outputs: &[0, 1, DUMMY_OUT0],
    },
    CunnyPassSpec {
        inputs: &[0, 1, DUMMY_READ],
        outputs: &[2, 3, DUMMY_OUT0],
    },
    CunnyPassSpec {
        inputs: &[2, 3, DUMMY_READ],
        outputs: &[0, DUMMY_OUT0, DUMMY_OUT1],
    },
    CunnyPassSpec {
        inputs: &[0, DUMMY_READ, DUMMY_READ],
        outputs: &[DUMMY_OUT0, DUMMY_OUT1, DUMMY_OUT2],
    },
];

const CUNNY_FASTER_SOFT_PASSES: [CunnyPassSpec; 4] = [
    CunnyPassSpec {
        inputs: &[DUMMY_READ, DUMMY_READ, DUMMY_READ],
        outputs: &[0, 1, DUMMY_OUT0],
    },
    CunnyPassSpec {
        inputs: &[0, 1, DUMMY_READ],
        outputs: &[2, 3, DUMMY_OUT0],
    },
    CunnyPassSpec {
        inputs: &[2, 3, DUMMY_READ],
        outputs: &[0, 1, DUMMY_OUT0],
    },
    CunnyPassSpec {
        inputs: &[0, 1, DUMMY_READ],
        outputs: &[DUMMY_OUT0, DUMMY_OUT1, DUMMY_OUT2],
    },
];

const CUNNY_FASTER_DS_PASSES: [CunnyPassSpec; 4] = CUNNY_FASTER_SOFT_PASSES;

const CUNNY_FAST_NVL_PASSES: [CunnyPassSpec; 4] = [
    CunnyPassSpec {
        inputs: &[DUMMY_READ, DUMMY_READ, DUMMY_READ],
        outputs: &[0, 1, 2],
    },
    CunnyPassSpec {
        inputs: &[0, 1, 2],
        outputs: &[3, 4, 5],
    },
    CunnyPassSpec {
        inputs: &[3, 4, 5],
        outputs: &[0, 1, DUMMY_OUT0],
    },
    CunnyPassSpec {
        inputs: &[0, 1, DUMMY_READ],
        outputs: &[DUMMY_OUT0, DUMMY_OUT1, DUMMY_OUT2],
    },
];

const CUNNY_FAST_SOFT_PASSES: [CunnyPassSpec; 4] = [
    CunnyPassSpec {
        inputs: &[DUMMY_READ, DUMMY_READ, DUMMY_READ],
        outputs: &[0, 1, 2],
    },
    CunnyPassSpec {
        inputs: &[0, 1, 2],
        outputs: &[3, 4, 5],
    },
    CunnyPassSpec {
        inputs: &[3, 4, 5],
        outputs: &[0, 1, DUMMY_OUT0],
    },
    CunnyPassSpec {
        inputs: &[0, 1, DUMMY_READ],
        outputs: &[DUMMY_OUT0, DUMMY_OUT1, DUMMY_OUT2],
    },
];

const CUNNY_FAST_DS_PASSES: [CunnyPassSpec; 4] = CUNNY_FAST_SOFT_PASSES;

const CUNNY_2X12_MPV_PASSES: [CunnyPassSpec; 4] = [
    CunnyPassSpec {
        inputs: &[DUMMY_READ, DUMMY_READ, DUMMY_READ],
        outputs: &[0, 1, 2],
    },
    CunnyPassSpec {
        inputs: &[0, 1, 2],
        outputs: &[3, 4, 5],
    },
    CunnyPassSpec {
        inputs: &[3, 4, 5],
        outputs: &[0, 1, 2],
    },
    CunnyPassSpec {
        inputs: &[0, 1, 2],
        outputs: &[DUMMY_OUT0, DUMMY_OUT1, DUMMY_OUT2],
    },
];

const CUNNY_3X12_NVL_PASSES: [CunnyPassSpec; 5] = [
    CunnyPassSpec {
        inputs: &[DUMMY_READ, DUMMY_READ, DUMMY_READ],
        outputs: &[0, 1, 2],
    },
    CunnyPassSpec {
        inputs: &[0, 1, 2],
        outputs: &[3, 4, 5],
    },
    CunnyPassSpec {
        inputs: &[3, 4, 5],
        outputs: &[0, 1, 2],
    },
    CunnyPassSpec {
        inputs: &[0, 1, 2],
        outputs: &[3, 4, 5],
    },
    CunnyPassSpec {
        inputs: &[3, 4, 5],
        outputs: &[DUMMY_OUT0, DUMMY_OUT1, DUMMY_OUT2],
    },
];

const CUNNY_4X12_NVL_PASSES: [CunnyPassSpec; 6] = [
    CunnyPassSpec {
        inputs: &[DUMMY_READ, DUMMY_READ, DUMMY_READ],
        outputs: &[0, 1, 2],
    },
    CunnyPassSpec {
        inputs: &[0, 1, 2],
        outputs: &[3, 4, 5],
    },
    CunnyPassSpec {
        inputs: &[3, 4, 5],
        outputs: &[0, 1, 2],
    },
    CunnyPassSpec {
        inputs: &[0, 1, 2],
        outputs: &[3, 4, 5],
    },
    CunnyPassSpec {
        inputs: &[3, 4, 5],
        outputs: &[0, 1, 2],
    },
    CunnyPassSpec {
        inputs: &[0, 1, 2],
        outputs: &[DUMMY_OUT0, DUMMY_OUT1, DUMMY_OUT2],
    },
];

const CUNNY_4X16_NVL_PASSES: [CunnyPassSpec; 11] = [
    CunnyPassSpec {
        inputs: &[],
        outputs: &[0, 1, 2],
    },
    CunnyPassSpec {
        inputs: &[],
        outputs: &[3],
    },
    CunnyPassSpec {
        inputs: &[0, 1, 2, 3],
        outputs: &[4, 5, 6],
    },
    CunnyPassSpec {
        inputs: &[0, 1, 2, 3],
        outputs: &[7],
    },
    CunnyPassSpec {
        inputs: &[4, 5, 6, 7],
        outputs: &[0, 1, 2],
    },
    CunnyPassSpec {
        inputs: &[4, 5, 6, 7],
        outputs: &[3],
    },
    CunnyPassSpec {
        inputs: &[0, 1, 2, 3],
        outputs: &[4, 5, 6],
    },
    CunnyPassSpec {
        inputs: &[0, 1, 2, 3],
        outputs: &[7],
    },
    CunnyPassSpec {
        inputs: &[4, 5, 6, 7],
        outputs: &[0, 1, 2],
    },
    CunnyPassSpec {
        inputs: &[4, 5, 6, 7],
        outputs: &[3],
    },
    CunnyPassSpec {
        inputs: &[0, 1, 2, 3],
        outputs: &[],
    },
];

const CUNNY_4X24_NVL_PASSES: [CunnyPassSpec; 11] = [
    CunnyPassSpec {
        inputs: &[],
        outputs: &[0, 1, 2],
    },
    CunnyPassSpec {
        inputs: &[],
        outputs: &[3, 4, 5],
    },
    CunnyPassSpec {
        inputs: &[0, 1, 2, 3, 4, 5],
        outputs: &[6, 7, 8],
    },
    CunnyPassSpec {
        inputs: &[0, 1, 2, 3, 4, 5],
        outputs: &[9, 10, 11],
    },
    CunnyPassSpec {
        inputs: &[6, 7, 8, 9, 10, 11],
        outputs: &[0, 1, 2],
    },
    CunnyPassSpec {
        inputs: &[6, 7, 8, 9, 10, 11],
        outputs: &[3, 4, 5],
    },
    CunnyPassSpec {
        inputs: &[0, 1, 2, 3, 4, 5],
        outputs: &[6, 7, 8],
    },
    CunnyPassSpec {
        inputs: &[0, 1, 2, 3, 4, 5],
        outputs: &[9, 10, 11],
    },
    CunnyPassSpec {
        inputs: &[6, 7, 8, 9, 10, 11],
        outputs: &[0, 1, 2],
    },
    CunnyPassSpec {
        inputs: &[6, 7, 8, 9, 10, 11],
        outputs: &[3, 4, 5],
    },
    CunnyPassSpec {
        inputs: &[0, 1, 2, 3, 4, 5],
        outputs: &[],
    },
];

const CUNNY_4X32_NVL_PASSES: [CunnyPassSpec; 16] = [
    CunnyPassSpec {
        inputs: &[],
        outputs: &[0, 1, 2],
    },
    CunnyPassSpec {
        inputs: &[],
        outputs: &[3, 4, 5],
    },
    CunnyPassSpec {
        inputs: &[],
        outputs: &[6, 7],
    },
    CunnyPassSpec {
        inputs: &[0, 1, 2, 3, 4, 5, 6, 7],
        outputs: &[8, 9, 10],
    },
    CunnyPassSpec {
        inputs: &[0, 1, 2, 3, 4, 5, 6, 7],
        outputs: &[11, 12, 13],
    },
    CunnyPassSpec {
        inputs: &[0, 1, 2, 3, 4, 5, 6, 7],
        outputs: &[14, 15],
    },
    CunnyPassSpec {
        inputs: &[8, 9, 10, 11, 12, 13, 14, 15],
        outputs: &[0, 1, 2],
    },
    CunnyPassSpec {
        inputs: &[8, 9, 10, 11, 12, 13, 14, 15],
        outputs: &[3, 4, 5],
    },
    CunnyPassSpec {
        inputs: &[8, 9, 10, 11, 12, 13, 14, 15],
        outputs: &[6, 7],
    },
    CunnyPassSpec {
        inputs: &[0, 1, 2, 3, 4, 5, 6, 7],
        outputs: &[8, 9, 10],
    },
    CunnyPassSpec {
        inputs: &[0, 1, 2, 3, 4, 5, 6, 7],
        outputs: &[11, 12, 13],
    },
    CunnyPassSpec {
        inputs: &[0, 1, 2, 3, 4, 5, 6, 7],
        outputs: &[14, 15],
    },
    CunnyPassSpec {
        inputs: &[8, 9, 10, 11, 12, 13, 14, 15],
        outputs: &[0, 1, 2],
    },
    CunnyPassSpec {
        inputs: &[8, 9, 10, 11, 12, 13, 14, 15],
        outputs: &[3, 4, 5],
    },
    CunnyPassSpec {
        inputs: &[8, 9, 10, 11, 12, 13, 14, 15],
        outputs: &[6, 7],
    },
    CunnyPassSpec {
        inputs: &[0, 1, 2, 3, 4, 5, 6, 7],
        outputs: &[],
    },
];

const CUNNY_8X32_NVL_PASSES: [CunnyPassSpec; 28] = [
    CunnyPassSpec {
        inputs: &[],
        outputs: &[0, 1, 2],
    },
    CunnyPassSpec {
        inputs: &[],
        outputs: &[3, 4, 5],
    },
    CunnyPassSpec {
        inputs: &[],
        outputs: &[6, 7],
    },
    CunnyPassSpec {
        inputs: &[0, 1, 2, 3, 4, 5, 6, 7],
        outputs: &[8, 9, 10],
    },
    CunnyPassSpec {
        inputs: &[0, 1, 2, 3, 4, 5, 6, 7],
        outputs: &[11, 12, 13],
    },
    CunnyPassSpec {
        inputs: &[0, 1, 2, 3, 4, 5, 6, 7],
        outputs: &[14, 15],
    },
    CunnyPassSpec {
        inputs: &[8, 9, 10, 11, 12, 13, 14, 15],
        outputs: &[0, 1, 2],
    },
    CunnyPassSpec {
        inputs: &[8, 9, 10, 11, 12, 13, 14, 15],
        outputs: &[3, 4, 5],
    },
    CunnyPassSpec {
        inputs: &[8, 9, 10, 11, 12, 13, 14, 15],
        outputs: &[6, 7],
    },
    CunnyPassSpec {
        inputs: &[0, 1, 2, 3, 4, 5, 6, 7],
        outputs: &[8, 9, 10],
    },
    CunnyPassSpec {
        inputs: &[0, 1, 2, 3, 4, 5, 6, 7],
        outputs: &[11, 12, 13],
    },
    CunnyPassSpec {
        inputs: &[0, 1, 2, 3, 4, 5, 6, 7],
        outputs: &[14, 15],
    },
    CunnyPassSpec {
        inputs: &[8, 9, 10, 11, 12, 13, 14, 15],
        outputs: &[0, 1, 2],
    },
    CunnyPassSpec {
        inputs: &[8, 9, 10, 11, 12, 13, 14, 15],
        outputs: &[3, 4, 5],
    },
    CunnyPassSpec {
        inputs: &[8, 9, 10, 11, 12, 13, 14, 15],
        outputs: &[6, 7],
    },
    CunnyPassSpec {
        inputs: &[0, 1, 2, 3, 4, 5, 6, 7],
        outputs: &[8, 9, 10],
    },
    CunnyPassSpec {
        inputs: &[0, 1, 2, 3, 4, 5, 6, 7],
        outputs: &[11, 12, 13],
    },
    CunnyPassSpec {
        inputs: &[0, 1, 2, 3, 4, 5, 6, 7],
        outputs: &[14, 15],
    },
    CunnyPassSpec {
        inputs: &[8, 9, 10, 11, 12, 13, 14, 15],
        outputs: &[0, 1, 2],
    },
    CunnyPassSpec {
        inputs: &[8, 9, 10, 11, 12, 13, 14, 15],
        outputs: &[3, 4, 5],
    },
    CunnyPassSpec {
        inputs: &[8, 9, 10, 11, 12, 13, 14, 15],
        outputs: &[6, 7],
    },
    CunnyPassSpec {
        inputs: &[0, 1, 2, 3, 4, 5, 6, 7],
        outputs: &[8, 9, 10],
    },
    CunnyPassSpec {
        inputs: &[0, 1, 2, 3, 4, 5, 6, 7],
        outputs: &[11, 12, 13],
    },
    CunnyPassSpec {
        inputs: &[0, 1, 2, 3, 4, 5, 6, 7],
        outputs: &[14, 15],
    },
    CunnyPassSpec {
        inputs: &[8, 9, 10, 11, 12, 13, 14, 15],
        outputs: &[0, 1, 2],
    },
    CunnyPassSpec {
        inputs: &[8, 9, 10, 11, 12, 13, 14, 15],
        outputs: &[3, 4, 5],
    },
    CunnyPassSpec {
        inputs: &[8, 9, 10, 11, 12, 13, 14, 15],
        outputs: &[6, 7],
    },
    CunnyPassSpec {
        inputs: &[0, 1, 2, 3, 4, 5, 6, 7],
        outputs: &[],
    },
];

fn extent_for_size(size: [usize; 2]) -> wgpu::Extent3d {
    wgpu::Extent3d {
        width: size[0] as u32,
        height: size[1] as u32,
        depth_or_array_layers: 1,
    }
}

fn create_intermediate_texture(
    device: &wgpu::Device,
    extent: wgpu::Extent3d,
    index: usize,
) -> wgpu::Texture {
    let label = format!("suisuiview-realtime-cunny-intermediate-{index}");
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some(&label),
        size: extent,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: TEXTURE_FORMAT,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::STORAGE_BINDING,
        view_formats: &[],
    })
}

fn input_binding(slot: usize) -> u32 {
    1 + slot as u32
}

fn output_binding(slot: usize) -> u32 {
    1 + CUNNY_INPUT_SLOTS as u32 + slot as u32
}

fn final_binding() -> u32 {
    1 + CUNNY_INPUT_SLOTS as u32 + CUNNY_OUTPUT_SLOTS as u32
}

fn params_binding() -> u32 {
    final_binding() + 1
}

fn dummy_output_index(slot: usize) -> usize {
    DUMMY_OUT0 + slot
}

fn texture_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: false },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    }
}

fn storage_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::StorageTexture {
            access: wgpu::StorageTextureAccess::WriteOnly,
            format: TEXTURE_FORMAT,
            view_dimension: wgpu::TextureViewDimension::D2,
        },
        count: None,
    }
}

fn texture_binding(binding: u32, view: &wgpu::TextureView) -> wgpu::BindGroupEntry<'_> {
    wgpu::BindGroupEntry {
        binding,
        resource: wgpu::BindingResource::TextureView(view),
    }
}

fn storage_binding(binding: u32, view: &wgpu::TextureView) -> wgpu::BindGroupEntry<'_> {
    wgpu::BindGroupEntry {
        binding,
        resource: wgpu::BindingResource::TextureView(view),
    }
}
