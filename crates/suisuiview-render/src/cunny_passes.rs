//! Shared CuNNy pass metadata: entry-point names, per-pass slot wiring, and
//! WGSL sources used by both the real-time renderer and the upscale bench.

use suisuiview_state::state::WgpuUpscaleMethod;

pub const CUNNY_INPUT_SLOTS: usize = 8;
pub const CUNNY_OUTPUT_SLOTS: usize = 3;
const CUNNY_INTERMEDIATE_CAPACITY: usize = 16;
pub const DUMMY_READ: usize = CUNNY_INTERMEDIATE_CAPACITY;
pub const DUMMY_OUT0: usize = DUMMY_READ + 1;
const DUMMY_OUT1: usize = DUMMY_READ + 2;
const DUMMY_OUT2: usize = DUMMY_READ + 3;

#[derive(Clone, Copy)]
pub struct CunnyPassSpec {
    pub inputs: &'static [usize],
    pub outputs: &'static [usize],
}

pub struct CunnyVariantSource {
    pub method: WgpuUpscaleMethod,
    pub name: &'static str,
    pub shader: &'static str,
    pub entry_points: &'static [&'static str],
    pub pass_specs: &'static [CunnyPassSpec],
}

// One allocation shared by foreground and background builders. A const table
// promotes its embedded shader strings separately in each codegen unit.
pub static CUNNY_VARIANTS: [CunnyVariantSource; 24] = [
    CunnyVariantSource {
        method: WgpuUpscaleMethod::CunnyVeryfastNvl,
        name: "CuNNy veryfast NVL",
        shader: include_str!("cunny_veryfast_nvl.wgsl"),
        entry_points: &CUNNY_VERYFAST_NVL_ENTRY_POINTS,
        pass_specs: &CUNNY_VERYFAST_NVL_PASSES,
    },
    CunnyVariantSource {
        method: WgpuUpscaleMethod::CunnyVeryfastSoft,
        name: "CuNNy veryfast SOFT",
        shader: include_str!("cunny_veryfast_soft.wgsl"),
        entry_points: &CUNNY_VERYFAST_SOFT_ENTRY_POINTS,
        pass_specs: &CUNNY_VERYFAST_SOFT_PASSES,
    },
    CunnyVariantSource {
        method: WgpuUpscaleMethod::CunnyFasterNvl,
        name: "CuNNy faster NVL",
        shader: include_str!("cunny_faster_nvl.wgsl"),
        entry_points: &CUNNY_FASTER_NVL_ENTRY_POINTS,
        pass_specs: &CUNNY_FASTER_NVL_PASSES,
    },
    CunnyVariantSource {
        method: WgpuUpscaleMethod::CunnyFasterSoft,
        name: "CuNNy faster SOFT",
        shader: include_str!("cunny_faster_soft.wgsl"),
        entry_points: &CUNNY_FASTER_SOFT_ENTRY_POINTS,
        pass_specs: &CUNNY_FASTER_SOFT_PASSES,
    },
    CunnyVariantSource {
        method: WgpuUpscaleMethod::CunnyFasterDs,
        name: "CuNNy faster DS",
        shader: include_str!("cunny_faster_ds.wgsl"),
        entry_points: &CUNNY_FASTER_DS_ENTRY_POINTS,
        pass_specs: &CUNNY_FASTER_DS_PASSES,
    },
    CunnyVariantSource {
        method: WgpuUpscaleMethod::CunnyFastNvl,
        name: "CuNNy fast NVL",
        shader: include_str!("cunny_fast_nvl.wgsl"),
        entry_points: &CUNNY_FAST_NVL_ENTRY_POINTS,
        pass_specs: &CUNNY_FAST_NVL_PASSES,
    },
    CunnyVariantSource {
        method: WgpuUpscaleMethod::CunnyFastSoft,
        name: "CuNNy fast SOFT",
        shader: include_str!("cunny_fast_soft.wgsl"),
        entry_points: &CUNNY_FAST_SOFT_ENTRY_POINTS,
        pass_specs: &CUNNY_FAST_SOFT_PASSES,
    },
    CunnyVariantSource {
        method: WgpuUpscaleMethod::CunnyFastDs,
        name: "CuNNy fast DS",
        shader: include_str!("cunny_fast_ds.wgsl"),
        entry_points: &CUNNY_FAST_DS_ENTRY_POINTS,
        pass_specs: &CUNNY_FAST_DS_PASSES,
    },
    CunnyVariantSource {
        method: WgpuUpscaleMethod::Cunny2x12Soft,
        name: "CuNNy 2x12 SOFT",
        shader: include_str!("cunny_2x12_soft.wgsl"),
        entry_points: &CUNNY_2X12_SOFT_ENTRY_POINTS,
        pass_specs: &CUNNY_2X12_MPV_PASSES,
    },
    CunnyVariantSource {
        method: WgpuUpscaleMethod::Cunny2x12Ds,
        name: "CuNNy 2x12 DS",
        shader: include_str!("cunny_2x12_ds.wgsl"),
        entry_points: &CUNNY_2X12_DS_ENTRY_POINTS,
        pass_specs: &CUNNY_2X12_MPV_PASSES,
    },
    CunnyVariantSource {
        method: WgpuUpscaleMethod::Cunny3x12Nvl,
        name: "CuNNy 3x12 NVL",
        shader: include_str!("cunny_3x12_nvl.wgsl"),
        entry_points: &CUNNY_3X12_NVL_ENTRY_POINTS,
        pass_specs: &CUNNY_3X12_NVL_PASSES,
    },
    CunnyVariantSource {
        method: WgpuUpscaleMethod::Cunny3x12Soft,
        name: "CuNNy 3x12 SOFT",
        shader: include_str!("cunny_3x12_soft.wgsl"),
        entry_points: &CUNNY_3X12_SOFT_ENTRY_POINTS,
        pass_specs: &CUNNY_3X12_NVL_PASSES,
    },
    CunnyVariantSource {
        method: WgpuUpscaleMethod::Cunny3x12Ds,
        name: "CuNNy 3x12 DS",
        shader: include_str!("cunny_3x12_ds.wgsl"),
        entry_points: &CUNNY_3X12_DS_ENTRY_POINTS,
        pass_specs: &CUNNY_3X12_NVL_PASSES,
    },
    CunnyVariantSource {
        method: WgpuUpscaleMethod::Cunny4x12Nvl,
        name: "CuNNy 4x12 NVL",
        shader: include_str!("cunny_4x12_nvl.wgsl"),
        entry_points: &CUNNY_4X12_NVL_ENTRY_POINTS,
        pass_specs: &CUNNY_4X12_NVL_PASSES,
    },
    CunnyVariantSource {
        method: WgpuUpscaleMethod::Cunny4x12Soft,
        name: "CuNNy 4x12 SOFT",
        shader: include_str!("cunny_4x12_soft.wgsl"),
        entry_points: &CUNNY_4X12_SOFT_ENTRY_POINTS,
        pass_specs: &CUNNY_4X12_NVL_PASSES,
    },
    CunnyVariantSource {
        method: WgpuUpscaleMethod::Cunny4x12Ds,
        name: "CuNNy 4x12 DS",
        shader: include_str!("cunny_4x12_ds.wgsl"),
        entry_points: &CUNNY_4X12_DS_ENTRY_POINTS,
        pass_specs: &CUNNY_4X12_NVL_PASSES,
    },
    CunnyVariantSource {
        method: WgpuUpscaleMethod::Cunny4x16Nvl,
        name: "CuNNy 4x16 NVL",
        shader: include_str!("cunny_4x16_nvl.wgsl"),
        entry_points: &CUNNY_4X16_NVL_ENTRY_POINTS,
        pass_specs: &CUNNY_4X16_NVL_PASSES,
    },
    CunnyVariantSource {
        method: WgpuUpscaleMethod::Cunny4x16Soft,
        name: "CuNNy 4x16 SOFT",
        shader: include_str!("cunny_4x16_soft.wgsl"),
        entry_points: &CUNNY_4X16_SOFT_ENTRY_POINTS,
        pass_specs: &CUNNY_4X16_NVL_PASSES,
    },
    CunnyVariantSource {
        method: WgpuUpscaleMethod::Cunny4x16Ds,
        name: "CuNNy 4x16 DS",
        shader: include_str!("cunny_4x16_ds.wgsl"),
        entry_points: &CUNNY_4X16_DS_ENTRY_POINTS,
        pass_specs: &CUNNY_4X16_NVL_PASSES,
    },
    CunnyVariantSource {
        method: WgpuUpscaleMethod::Cunny4x24Nvl,
        name: "CuNNy 4x24 NVL",
        shader: include_str!("cunny_4x24_nvl.wgsl"),
        entry_points: &CUNNY_4X24_NVL_ENTRY_POINTS,
        pass_specs: &CUNNY_4X24_NVL_PASSES,
    },
    CunnyVariantSource {
        method: WgpuUpscaleMethod::Cunny4x24Soft,
        name: "CuNNy 4x24 SOFT",
        shader: include_str!("cunny_4x24_soft.wgsl"),
        entry_points: &CUNNY_4X24_SOFT_ENTRY_POINTS,
        pass_specs: &CUNNY_4X24_NVL_PASSES,
    },
    CunnyVariantSource {
        method: WgpuUpscaleMethod::Cunny4x24Ds,
        name: "CuNNy 4x24 DS",
        shader: include_str!("cunny_4x24_ds.wgsl"),
        entry_points: &CUNNY_4X24_DS_ENTRY_POINTS,
        pass_specs: &CUNNY_4X24_NVL_PASSES,
    },
    CunnyVariantSource {
        method: WgpuUpscaleMethod::Cunny4x32Nvl,
        name: "CuNNy 4x32 NVL",
        shader: include_str!("cunny_4x32_nvl.wgsl"),
        entry_points: &CUNNY_4X32_NVL_ENTRY_POINTS,
        pass_specs: &CUNNY_4X32_NVL_PASSES,
    },
    CunnyVariantSource {
        method: WgpuUpscaleMethod::Cunny8x32Nvl,
        name: "CuNNy 8x32 NVL",
        shader: include_str!("cunny_8x32_nvl.wgsl"),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cunny_tables_are_consistent() {
        for variant in &CUNNY_VARIANTS {
            assert_eq!(
                variant.entry_points.len(),
                variant.pass_specs.len(),
                "{} entry-point count differs from pass count",
                variant.name
            );

            for (pass_index, pass) in variant.pass_specs.iter().enumerate() {
                assert!(
                    pass.inputs.len() <= CUNNY_INPUT_SLOTS,
                    "{} pass {pass_index} exceeds {CUNNY_INPUT_SLOTS} input slots",
                    variant.name
                );
                assert!(
                    pass.outputs.len() <= CUNNY_OUTPUT_SLOTS,
                    "{} pass {pass_index} exceeds {CUNNY_OUTPUT_SLOTS} output slots",
                    variant.name
                );
                for &slot in pass.inputs {
                    assert!(
                        slot < CUNNY_INTERMEDIATE_CAPACITY || slot == DUMMY_READ,
                        "{} pass {pass_index} input slot {slot} is out of range",
                        variant.name
                    );
                }
                for &slot in pass.outputs {
                    assert!(
                        slot < CUNNY_INTERMEDIATE_CAPACITY
                            || (DUMMY_OUT0..DUMMY_OUT0 + CUNNY_OUTPUT_SLOTS).contains(&slot),
                        "{} pass {pass_index} output slot {slot} is out of range",
                        variant.name
                    );
                }
            }

            for &entry_point in variant.entry_points {
                assert!(
                    variant.shader.contains(entry_point),
                    "{} shader is missing entry point {entry_point}",
                    variant.name
                );
            }
        }
    }
}
