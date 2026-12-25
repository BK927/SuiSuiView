struct Params {
    source_output: vec4<u32>,
    transform_filter: vec4<u32>,
    color_origin: vec4<u32>,
    upscale: vec4<u32>,
    opacity: vec4<f32>,
    display: vec4<f32>,
    tone: vec4<f32>,
    levels: vec4<f32>,
};

@group(0) @binding(0)
var source_texture: texture_2d<f32>;

@group(0) @binding(1)
var source_sampler: sampler;

@group(1) @binding(0)
var<uniform> params: Params;

// Output-dither salt. Distinct from deband's GRAIN_SALT so the two coordinate-
// stable noise fields are independent.
const DITHER_SALT: u32 = 0x27D4EB2Fu;

struct VertexOut {
    @builtin(position) position: vec4<f32>,
};

// Same integer-hash convention as the foundation crate's deband.wgsl (WGSL u32 arithmetic wraps
// by spec), only the salt differs. Used to draw a coordinate-stable [0,1) value
// per output pixel for the final-composite dither.
fn dither_hash_u32(x: u32, y: u32, salt: u32) -> u32 {
    var h = x * 0x01000193u ^ y * 0x9E3779B1u ^ salt * 0x85EBCA77u;
    h = h ^ (h >> 15u);
    h = h * 0x2C1B3C6Du;
    h = h ^ (h >> 12u);
    h = h * 0x297A2D39u;
    h = h ^ (h >> 15u);
    return h;
}

fn dither_hash_unit(x: u32, y: u32, salt: u32) -> f32 {
    return f32(dither_hash_u32(x, y, salt)) / 4294967296.0;
}

// V13 linear-light downscale. The exact piecewise sRGB transfer pair (EOTF/OETF,
// not pow(2.2)). Applied per tap (RGB only; alpha is a linear quantity and is
// never converted) inside the DOWNSCALE weighted-sum legs when the linear flag is
// set, so the physically-correct mean of high-frequency content is preserved
// (gamma-space averaging of black/white lands at sRGB ~127 = 21% light; the
// correct 50%-light mean is sRGB ~188). Textures stay gamma-encoded at rest — a
// per-tap round trip only, nothing else in the pipeline changes meaning. Gated by
// bit 1 of `params.upscale.w`; bit 0 remains the V12 output dither.
fn srgb_to_linear_channel(c: f32) -> f32 {
    if c <= 0.04045 {
        return c / 12.92;
    }
    return pow((c + 0.055) / 1.055, 2.4);
}

fn linear_to_srgb_channel(c: f32) -> f32 {
    if c <= 0.0031308 {
        return c * 12.92;
    }
    return 1.055 * pow(c, 1.0 / 2.4) - 0.055;
}

fn srgb_to_linear(c: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(
        srgb_to_linear_channel(c.r),
        srgb_to_linear_channel(c.g),
        srgb_to_linear_channel(c.b),
    );
}

fn linear_to_srgb(c: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(
        linear_to_srgb_channel(c.r),
        linear_to_srgb_channel(c.g),
        linear_to_srgb_channel(c.b),
    );
}

fn linear_downscale_active() -> bool {
    return (params.upscale.w & 2u) != 0u;
}

fn downscale_axis_flags() -> u32 {
    return params.upscale.w & 12u;
}

@vertex
fn vs_main(@builtin(vertex_index) vertex_index: u32) -> VertexOut {
    var positions = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -3.0),
        vec2<f32>(-1.0, 1.0),
        vec2<f32>(3.0, 1.0),
    );
    var out: VertexOut;
    out.position = vec4<f32>(positions[vertex_index], 0.0, 1.0);
    return out;
}

fn transformed_pixel(dst_x: u32, dst_y: u32) -> vec4<f32> {
    let out_width = params.source_output.z;
    let out_height = params.source_output.w;
    let width = params.source_output.x;
    let height = params.source_output.y;

    var rotated_x = dst_x;
    var rotated_y = dst_y;
    if params.transform_filter.y != 0u {
        rotated_x = out_width - 1u - dst_x;
    }
    if params.transform_filter.z != 0u {
        rotated_y = out_height - 1u - dst_y;
    }

    var src_x = rotated_x;
    var src_y = rotated_y;
    if params.transform_filter.x == 1u {
        src_x = rotated_y;
        src_y = height - 1u - rotated_x;
    } else if params.transform_filter.x == 2u {
        src_x = width - 1u - rotated_x;
        src_y = height - 1u - rotated_y;
    } else if params.transform_filter.x == 3u {
        src_x = width - 1u - rotated_y;
        src_y = rotated_x;
    }

    return textureLoad(source_texture, vec2<i32>(i32(src_x), i32(src_y)), 0);
}

fn weighted_average(dst_x: u32, dst_y: u32) -> vec4<f32> {
    let out_width = params.source_output.z;
    let out_height = params.source_output.w;
    let min_x = select(dst_x - 1u, 0u, dst_x == 0u);
    let min_y = select(dst_y - 1u, 0u, dst_y == 0u);
    let max_x = min(dst_x + 1u, out_width - 1u);
    let max_y = min(dst_y + 1u, out_height - 1u);

    var total = 0.0;
    var color = vec4<f32>(0.0);
    for (var y = min_y; y <= max_y; y = y + 1u) {
        for (var x = min_x; x <= max_x; x = x + 1u) {
            var weight = 1.0;
            if x == dst_x && y == dst_y {
                weight = 4.0;
            } else if x == dst_x || y == dst_y {
                weight = 2.0;
            }
            color = color + transformed_pixel(x, y) * weight;
            total = total + weight;
        }
    }
    return color / total;
}

fn luma(color: vec4<f32>) -> f32 {
    return dot(color.rgb, vec3<f32>(0.299, 0.587, 0.114));
}

// 0 = center, 1 = left, 2 = right, 3 = up, 4 = down.
fn cross_offset(index: i32) -> vec2<i32> {
    let horizontal = select(0, index * 2 - 3, index == 1 || index == 2);
    let vertical = select(0, index * 2 - 7, index >= 3);
    return vec2<i32>(horizontal, vertical);
}

fn rcas_sharpen(dst_x: u32, dst_y: u32, center: vec4<f32>) -> vec4<f32> {
    let out_width = params.source_output.z;
    let out_height = params.source_output.w;
    let left = transformed_pixel(select(dst_x - 1u, 0u, dst_x == 0u), dst_y);
    let right = transformed_pixel(min(dst_x + 1u, out_width - 1u), dst_y);
    let up = transformed_pixel(dst_x, select(dst_y - 1u, 0u, dst_y == 0u));
    let down = transformed_pixel(dst_x, min(dst_y + 1u, out_height - 1u));

    let min_luma = min(min(min(min(luma(left), luma(right)), luma(up)), luma(down)), luma(center));
    let max_luma = max(max(max(max(luma(left), luma(right)), luma(up)), luma(down)), luma(center));
    let contrast = clamp(max_luma - min_luma, 0.0, 1.0);
    let amount = 0.18 + (1.0 - contrast) * 0.22;
    let average = (left.rgb + right.rgb + up.rgb + down.rgb) * 0.25;
    let rgb = clamp(center.rgb + (center.rgb - average) * amount, vec3<f32>(0.0), vec3<f32>(1.0));
    return vec4<f32>(rgb, center.a);
}

// The sampling kernels below read this at about fifty places, and shader compilers
// inline all of it at each one, whether or not a filter is on. Every extra call to
// `weighted_average` or `transformed_pixel` here is multiplied by that: a second
// blur call and repeated reads of `original` took the first pipeline build from 3 s
// to over 10 s on an Intel UHD 620, with the window frozen meanwhile.
fn effect_pixel(dst_x: u32, dst_y: u32) -> vec4<f32> {
    let original = transformed_pixel(dst_x, dst_y);
    var color = original;

    if params.transform_filter.w == 1u || params.transform_filter.w == 2u {
        color = weighted_average(dst_x, dst_y);
        if params.transform_filter.w == 2u {
            color = clamp(original * 1.55 - color * 0.55, vec4<f32>(0.0), vec4<f32>(1.0));
        }
    } else if params.transform_filter.w == 3u {
        color = rcas_sharpen(dst_x, dst_y, original);
    }

    if params.transform_filter.w != 0u {
        if params.tone.w != 1.0 {
            color = vec4<f32>(clamp(mix(original.rgb, color.rgb, params.tone.w), vec3<f32>(0.0), vec3<f32>(1.0)), color.a);
        }
        color.a = original.a;
    }
    if params.levels.x != 0.0 || params.levels.y != 1.0 {
        color = vec4<f32>(clamp((color.rgb - params.levels.x) / max(params.levels.y - params.levels.x, 1.0 / 255.0), vec3<f32>(0.0), vec3<f32>(1.0)), color.a);
    }
    if params.tone.x != 0.0 || params.tone.y != 1.0 {
        color = vec4<f32>(clamp((color.rgb - 0.5) * params.tone.y + 0.5 + params.tone.x, vec3<f32>(0.0), vec3<f32>(1.0)), color.a);
    }
    if params.color_origin.x != 0u {
        color = vec4<f32>(pow(color.rgb, vec3<f32>(params.tone.z)), color.a);
    }
    if params.color_origin.y != 0u {
        color = vec4<f32>(vec3<f32>(1.0) - color.rgb, color.a);
    }
    return color;
}

fn effect_pixel_clamped(ix: i32, iy: i32) -> vec4<f32> {
    let max_x = i32(params.source_output.z) - 1;
    let max_y = i32(params.source_output.w) - 1;
    return effect_pixel(u32(clamp(ix, 0, max_x)), u32(clamp(iy, 0, max_y)));
}

fn sample_effect(sample_x: f32, sample_y: f32) -> vec4<f32> {
    let max_x = params.source_output.z - 1u;
    let max_y = params.source_output.w - 1u;
    let x = clamp(sample_x, 0.0, f32(max_x));
    let y = clamp(sample_y, 0.0, f32(max_y));
    let x0 = u32(floor(x));
    let y0 = u32(floor(y));
    let x1 = min(x0 + 1u, max_x);
    let y1 = min(y0 + 1u, max_y);
    let tx = x - f32(x0);
    let ty = y - f32(y0);

    // Per-tap linear-light only when this is a downscale bilinear (flag set); the
    // shared upscale/NIS callers leave the flag clear, so those stay bit-exact.
    var p00 = effect_pixel(x0, y0);
    var p10 = effect_pixel(x1, y0);
    var p01 = effect_pixel(x0, y1);
    var p11 = effect_pixel(x1, y1);
    if linear_downscale_active() {
        p00 = vec4<f32>(srgb_to_linear(p00.rgb), p00.a);
        p10 = vec4<f32>(srgb_to_linear(p10.rgb), p10.a);
        p01 = vec4<f32>(srgb_to_linear(p01.rgb), p01.a);
        p11 = vec4<f32>(srgb_to_linear(p11.rgb), p11.a);
        let top = mix(p00, p10, tx);
        let bottom = mix(p01, p11, tx);
        let mixed = mix(top, bottom, ty);
        return vec4<f32>(linear_to_srgb(mixed.rgb), mixed.a);
    }
    let top = mix(p00, p10, tx);
    let bottom = mix(p01, p11, tx);
    return mix(top, bottom, ty);
}

fn cubic_weight(x: f32) -> f32 {
    let ax = abs(x);
    if ax <= 1.0 {
        return 1.5 * ax * ax * ax - 2.5 * ax * ax + 1.0;
    }
    if ax < 2.0 {
        return -0.5 * ax * ax * ax + 2.5 * ax * ax - 4.0 * ax + 2.0;
    }
    return 0.0;
}

fn cubic_effect_sample(coord: vec2<f32>) -> vec4<f32> {
    let base = vec2<i32>(floor(coord));
    var color = vec4<f32>(0.0);
    var total = 0.0;
    for (var yy = -1; yy <= 2; yy = yy + 1) {
        let wy = cubic_weight(coord.y - f32(base.y + yy));
        for (var xx = -1; xx <= 2; xx = xx + 1) {
            let wx = cubic_weight(coord.x - f32(base.x + xx));
            let weight = wx * wy;
            color = color + effect_pixel_clamped(base.x + xx, base.y + yy) * weight;
            total = total + weight;
        }
    }
    return clamp(color / max(total, 0.0001), vec4<f32>(0.0), vec4<f32>(1.0));
}

fn effect_luma3(color: vec3<f32>) -> f32 {
    return dot(color, vec3<f32>(0.2126, 0.7152, 0.0722));
}

fn contrast_effect_sharpen(color: vec4<f32>, coord: vec2<f32>, amount: f32) -> vec4<f32> {
    let p = vec2<i32>(round(coord));
    var taps: array<vec3<f32>, 5>;
    for (var index = 0; index < 5; index = index + 1) {
        let offset = cross_offset(index);
        taps[index] = effect_pixel_clamped(p.x + offset.x, p.y + offset.y).rgb;
    }
    let average = (taps[1] + taps[2] + taps[3] + taps[4]) * 0.25;
    let c = effect_luma3(taps[0]);
    let l = effect_luma3(taps[1]);
    let r = effect_luma3(taps[2]);
    let u = effect_luma3(taps[3]);
    let d = effect_luma3(taps[4]);
    let contrast = clamp(max(max(abs(c - l), abs(c - r)), max(abs(c - u), abs(c - d))), 0.0, 1.0);
    let adaptive = amount * (0.65 + (1.0 - contrast) * 0.35);
    return vec4<f32>(clamp(color.rgb + (color.rgb - average) * adaptive, vec3<f32>(0.0), vec3<f32>(1.0)), color.a);
}

// FSR1 style (`nis` false) and NIS style share the cubic and sharpening reads.
fn style_effect_sample(coord: vec2<f32>, bilinear: vec4<f32>, nis: bool) -> vec4<f32> {
    var color = cubic_effect_sample(coord);
    if nis {
        color = mix(bilinear, color, 0.65);
    }
    return contrast_effect_sharpen(color, coord, select(0.20, 0.34, nis));
}

fn safe_rcp(value: f32) -> f32 {
    if abs(value) < 0.000001 {
        return select(-1000000.0, 1000000.0, value >= 0.0);
    }
    return 1.0 / value;
}

fn fsr_luma(color: vec3<f32>) -> f32 {
    return color.b * 0.5 + (color.r * 0.5 + color.g);
}

fn fsr_easu_set(state: vec3<f32>, weight: f32, l_a: f32, l_b: f32, l_c: f32, l_d: f32, l_e: f32) -> vec3<f32> {
    var next = state;
    let dc = l_d - l_c;
    let cb = l_c - l_b;
    let dir_x = l_d - l_b;
    let len_x = clamp(abs(dir_x) * safe_rcp(max(abs(dc), abs(cb))), 0.0, 1.0);
    next.x = next.x + dir_x * weight;
    next.z = next.z + len_x * len_x * weight;

    let ec = l_e - l_c;
    let ca = l_c - l_a;
    let dir_y = l_e - l_a;
    let len_y = clamp(abs(dir_y) * safe_rcp(max(abs(ec), abs(ca))), 0.0, 1.0);
    next.y = next.y + dir_y * weight;
    next.z = next.z + len_y * len_y * weight;
    return next;
}

fn fsr_easu_tap_weight(off: vec2<f32>, dir: vec2<f32>, len: vec2<f32>, lob: f32, clp: f32) -> f32 {
    var v = vec2<f32>(
        off.x * dir.x + off.y * dir.y,
        off.x * -dir.y + off.y * dir.x,
    );
    v = v * len;
    var d2 = v.x * v.x + v.y * v.y;
    d2 = min(d2, clp);
    var wb = (2.0 / 5.0) * d2 - 1.0;
    var wa = lob * d2 - 1.0;
    wb = wb * wb;
    wa = wa * wa;
    wb = (25.0 / 16.0) * wb - (25.0 / 16.0 - 1.0);
    return wb * wa;
}

fn fsr_easu_effect_sample(coord: vec2<f32>) -> vec4<f32> {
    let fp = vec2<i32>(floor(coord));
    let pp = coord - vec2<f32>(fp);

    let b = effect_pixel_clamped(fp.x, fp.y - 1);
    let c = effect_pixel_clamped(fp.x + 1, fp.y - 1);
    let e = effect_pixel_clamped(fp.x - 1, fp.y);
    let f = effect_pixel_clamped(fp.x, fp.y);
    let g = effect_pixel_clamped(fp.x + 1, fp.y);
    let h = effect_pixel_clamped(fp.x + 2, fp.y);
    let i = effect_pixel_clamped(fp.x - 1, fp.y + 1);
    let j = effect_pixel_clamped(fp.x, fp.y + 1);
    let k = effect_pixel_clamped(fp.x + 1, fp.y + 1);
    let l = effect_pixel_clamped(fp.x + 2, fp.y + 1);
    let n = effect_pixel_clamped(fp.x, fp.y + 2);
    let o = effect_pixel_clamped(fp.x + 1, fp.y + 2);

    let b_l = fsr_luma(b.rgb);
    let c_l = fsr_luma(c.rgb);
    let e_l = fsr_luma(e.rgb);
    let f_l = fsr_luma(f.rgb);
    let g_l = fsr_luma(g.rgb);
    let h_l = fsr_luma(h.rgb);
    let i_l = fsr_luma(i.rgb);
    let j_l = fsr_luma(j.rgb);
    let k_l = fsr_luma(k.rgb);
    let l_l = fsr_luma(l.rgb);
    let n_l = fsr_luma(n.rgb);
    let o_l = fsr_luma(o.rgb);

    var dir_len = vec3<f32>(0.0);
    dir_len = fsr_easu_set(dir_len, (1.0 - pp.x) * (1.0 - pp.y), b_l, e_l, f_l, g_l, j_l);
    dir_len = fsr_easu_set(dir_len, pp.x * (1.0 - pp.y), c_l, f_l, g_l, h_l, k_l);
    dir_len = fsr_easu_set(dir_len, (1.0 - pp.x) * pp.y, f_l, i_l, j_l, k_l, n_l);
    dir_len = fsr_easu_set(dir_len, pp.x * pp.y, g_l, j_l, k_l, l_l, o_l);

    var dir = dir_len.xy;
    var dir_r = dot(dir, dir);
    if dir_r < (1.0 / 32768.0) {
        dir = vec2<f32>(1.0, 0.0);
    } else {
        dir = dir * inverseSqrt(dir_r);
    }

    var len = dir_len.z * 0.5;
    len = len * len;
    let stretch = dot(dir, dir) * safe_rcp(max(abs(dir.x), abs(dir.y)));
    let len2 = vec2<f32>(1.0 + (stretch - 1.0) * len, 1.0 - 0.5 * len);
    let lob = 0.5 + ((1.0 / 4.0 - 0.04) - 0.5) * len;
    let clp = safe_rcp(lob);

    let min4 = min(min(f.rgb, g.rgb), min(j.rgb, k.rgb));
    let max4 = max(max(f.rgb, g.rgb), max(j.rgb, k.rgb));

    var accum = vec3<f32>(0.0);
    var weight_sum = 0.0;
    var weight = 0.0;

    weight = fsr_easu_tap_weight(vec2<f32>(0.0, -1.0) - pp, dir, len2, lob, clp);
    accum = accum + b.rgb * (b.a * weight); weight_sum = weight_sum + b.a * weight;
    weight = fsr_easu_tap_weight(vec2<f32>(1.0, -1.0) - pp, dir, len2, lob, clp);
    accum = accum + c.rgb * (c.a * weight); weight_sum = weight_sum + c.a * weight;
    weight = fsr_easu_tap_weight(vec2<f32>(-1.0, 1.0) - pp, dir, len2, lob, clp);
    accum = accum + i.rgb * (i.a * weight); weight_sum = weight_sum + i.a * weight;
    weight = fsr_easu_tap_weight(vec2<f32>(0.0, 1.0) - pp, dir, len2, lob, clp);
    accum = accum + j.rgb * (j.a * weight); weight_sum = weight_sum + j.a * weight;
    weight = fsr_easu_tap_weight(vec2<f32>(0.0, 0.0) - pp, dir, len2, lob, clp);
    accum = accum + f.rgb * (f.a * weight); weight_sum = weight_sum + f.a * weight;
    weight = fsr_easu_tap_weight(vec2<f32>(-1.0, 0.0) - pp, dir, len2, lob, clp);
    accum = accum + e.rgb * (e.a * weight); weight_sum = weight_sum + e.a * weight;
    weight = fsr_easu_tap_weight(vec2<f32>(1.0, 1.0) - pp, dir, len2, lob, clp);
    accum = accum + k.rgb * (k.a * weight); weight_sum = weight_sum + k.a * weight;
    weight = fsr_easu_tap_weight(vec2<f32>(2.0, 1.0) - pp, dir, len2, lob, clp);
    accum = accum + l.rgb * (l.a * weight); weight_sum = weight_sum + l.a * weight;
    weight = fsr_easu_tap_weight(vec2<f32>(2.0, 0.0) - pp, dir, len2, lob, clp);
    accum = accum + h.rgb * (h.a * weight); weight_sum = weight_sum + h.a * weight;
    weight = fsr_easu_tap_weight(vec2<f32>(1.0, 0.0) - pp, dir, len2, lob, clp);
    accum = accum + g.rgb * (g.a * weight); weight_sum = weight_sum + g.a * weight;
    weight = fsr_easu_tap_weight(vec2<f32>(1.0, 2.0) - pp, dir, len2, lob, clp);
    accum = accum + o.rgb * (o.a * weight); weight_sum = weight_sum + o.a * weight;
    weight = fsr_easu_tap_weight(vec2<f32>(0.0, 2.0) - pp, dir, len2, lob, clp);
    accum = accum + n.rgb * (n.a * weight); weight_sum = weight_sum + n.a * weight;

    let alpha = clamp(mix(mix(f.a, g.a, pp.x), mix(j.a, k.a, pp.x), pp.y), 0.0, 1.0);
    if alpha <= 0.0001 {
        return vec4<f32>(0.0);
    }
    var rgb = f.rgb;
    if weight_sum > 0.0001 {
        rgb = clamp(accum / weight_sum, min4, max4);
    }
    return vec4<f32>(rgb, alpha);
}

fn fsr_rcas_effect_sample(coord: vec2<f32>) -> vec4<f32> {
    let p = vec2<i32>(round(coord));
    let e = effect_pixel_clamped(p.x, p.y);
    if e.a <= 0.0001 {
        return vec4<f32>(0.0);
    }
    let b = effect_pixel_clamped(p.x, p.y - 1);
    let d = effect_pixel_clamped(p.x - 1, p.y);
    let f = effect_pixel_clamped(p.x + 1, p.y);
    let h = effect_pixel_clamped(p.x, p.y + 1);
    let b_rgb = select(b.rgb, e.rgb, b.a <= 0.0001);
    let d_rgb = select(d.rgb, e.rgb, d.a <= 0.0001);
    let f_rgb = select(f.rgb, e.rgb, f.a <= 0.0001);
    let h_rgb = select(h.rgb, e.rgb, h.a <= 0.0001);

    let b_l = fsr_luma(b_rgb);
    let d_l = fsr_luma(d_rgb);
    let e_l = fsr_luma(e.rgb);
    let f_l = fsr_luma(f_rgb);
    let h_l = fsr_luma(h_rgb);
    let nz_range = max(max(max(max(b_l, d_l), e_l), f_l), h_l) - min(min(min(min(b_l, d_l), e_l), f_l), h_l);
    var nz = abs(0.25 * b_l + 0.25 * d_l + 0.25 * f_l + 0.25 * h_l - e_l) * safe_rcp(nz_range);
    nz = -0.5 * clamp(nz, 0.0, 1.0) + 1.0;

    let mn4 = min(min(b_rgb, d_rgb), min(f_rgb, h_rgb));
    let mx4 = max(max(b_rgb, d_rgb), max(f_rgb, h_rgb));
    let peak = vec2<f32>(1.0, -4.0);
    let hit_min = min(mn4, e.rgb) / max(vec3<f32>(0.000001), 4.0 * mx4);
    let hit_max = (peak.x - max(mx4, e.rgb)) / min(vec3<f32>(-0.000001), 4.0 * mn4 + vec3<f32>(peak.y));
    let lobe_rgb = max(-hit_min, hit_max);
    let fsr_rcas_limit = 0.25 - (1.0 / 16.0);
    let sharpness = exp2(-0.2);
    var lobe = max(-fsr_rcas_limit, min(max(max(lobe_rgb.r, lobe_rgb.g), lobe_rgb.b), 0.0)) * sharpness;
    lobe = lobe * nz;
    let rcp_l = safe_rcp(4.0 * lobe + 1.0);
    let rgb = (lobe * b_rgb + lobe * d_rgb + lobe * h_rgb + lobe * f_rgb + e.rgb) * rcp_l;
    return vec4<f32>(clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0)), e.a);
}

fn downscale_sinc(x: f32) -> f32 {
    if abs(x) < 0.000001 {
        return 1.0;
    }
    let pix = 3.141592653589793 * x;
    return sin(pix) / pix;
}

fn downscale_hamming_weight(x: f32) -> f32 {
    let ax = abs(x);
    if ax >= 1.0 {
        return 0.0;
    }
    if ax < 0.000001 {
        return 1.0;
    }
    let pix = 3.141592653589793 * ax;
    return (0.54 + 0.46 * cos(pix)) * sin(pix) / pix;
}

fn downscale_catmull_weight(x: f32) -> f32 {
    let ax = abs(x);
    if ax < 1.0 {
        return 1.5 * ax * ax * ax - 2.5 * ax * ax + 1.0;
    }
    if ax < 2.0 {
        return -0.5 * ax * ax * ax + 2.5 * ax * ax - 4.0 * ax + 2.0;
    }
    return 0.0;
}

fn downscale_mitchell_weight(x: f32) -> f32 {
    let ax = abs(x);
    if ax < 1.0 {
        return (7.0 * ax / 6.0 - 2.0) * ax * ax + 16.0 / 18.0;
    }
    if ax < 2.0 {
        return ((2.0 - 7.0 * ax / 18.0) * ax - 10.0 / 3.0) * ax + 16.0 / 9.0;
    }
    return 0.0;
}

fn downscale_lanczos_weight(x: f32, support: f32) -> f32 {
    if abs(x) >= support {
        return 0.0;
    }
    return downscale_sinc(x) * downscale_sinc(x / support);
}

fn downscale_filter_support(method: u32) -> f32 {
    if method == 3u {
        return 0.5;
    }
    if method == 4u {
        return 1.0;
    }
    if method == 5u || method == 6u || method == 7u {
        return 2.0;
    }
    if method == 8u {
        return 3.0;
    }
    return 1.0;
}

fn downscale_filter_weight(method: u32, x: f32) -> f32 {
    let ax = abs(x);
    if method == 3u {
        return select(0.0, 1.0, ax <= 0.5);
    }
    if method == 4u {
        return downscale_hamming_weight(x);
    }
    if method == 5u {
        return downscale_catmull_weight(x);
    }
    if method == 6u {
        return downscale_mitchell_weight(x);
    }
    if method == 7u {
        return downscale_lanczos_weight(x, 2.0);
    }
    if method == 8u {
        return downscale_lanczos_weight(x, 3.0);
    }
    return max(1.0 - ax, 0.0);
}

fn finalize_downscale_accum(
    color_rgb: vec3<f32>,
    color_a: f32,
    total: f32,
    linear: bool,
) -> vec4<f32> {
    let inv_total = 1.0 / total;
    let alpha = clamp(color_a * inv_total, 0.0, 1.0);
    if alpha <= 0.0001 {
        return vec4<f32>(0.0);
    }
    var rgb = clamp((color_rgb * inv_total) / alpha, vec3<f32>(0.0), vec3<f32>(1.0));
    if linear {
        rgb = linear_to_srgb(rgb);
    }
    return vec4<f32>(clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0)), alpha);
}

fn downscale_bilinear_sample(coord: vec2<f32>) -> vec4<f32> {
    let max_x = params.source_output.z - 1u;
    let max_y = params.source_output.w - 1u;
    let x = clamp(coord.x, 0.0, f32(max_x));
    let y = clamp(coord.y, 0.0, f32(max_y));
    let x0 = u32(floor(x));
    let y0 = u32(floor(y));
    let x1 = min(x0 + 1u, max_x);
    let y1 = min(y0 + 1u, max_y);
    let tx = x - f32(x0);
    let ty = y - f32(y0);
    let linear = linear_downscale_active();

    let w00 = (1.0 - tx) * (1.0 - ty);
    let w10 = tx * (1.0 - ty);
    let w01 = (1.0 - tx) * ty;
    let w11 = tx * ty;

    var p00 = effect_pixel(x0, y0);
    var p10 = effect_pixel(x1, y0);
    var p01 = effect_pixel(x0, y1);
    var p11 = effect_pixel(x1, y1);
    if linear {
        p00 = vec4<f32>(srgb_to_linear(p00.rgb), p00.a);
        p10 = vec4<f32>(srgb_to_linear(p10.rgb), p10.a);
        p01 = vec4<f32>(srgb_to_linear(p01.rgb), p01.a);
        p11 = vec4<f32>(srgb_to_linear(p11.rgb), p11.a);
    }
    let rgb_premul =
        p00.rgb * (p00.a * w00) +
        p10.rgb * (p10.a * w10) +
        p01.rgb * (p01.a * w01) +
        p11.rgb * (p11.a * w11);
    let alpha = p00.a * w00 + p10.a * w10 + p01.a * w01 + p11.a * w11;
    return finalize_downscale_accum(rgb_premul, alpha, 1.0, linear);
}

fn downscale_effect_sample_1d_x(coord: vec2<f32>, method: u32) -> vec4<f32> {
    let scale_x = max(f32(params.source_output.z) / max(params.display.z, 1.0), 1.0);
    let support = downscale_filter_support(method);
    // Keep full filter support up to 16 source px per side (33 taps max), which
    // covers Lanczos3 exactly through 5.33x, Mitchell through 8x, Hamming through 16x.
    // Past the cap only the tap window shrinks: the kernel stays stretched by the
    // full scale so its cutoff keeps tracking the target's Nyquist frequency.
    let radius_x = min(support * scale_x, 16.0);
    let start_x = i32(ceil(coord.x - radius_x));
    let end_x = i32(floor(coord.x + radius_x));
    let row_y = i32(round(coord.y));
    let linear = linear_downscale_active();

    var color_rgb = vec3<f32>(0.0);
    var color_a = 0.0;
    var total = 0.0;
    for (var xx = start_x; xx <= end_x; xx = xx + 1) {
        let dx = f32(xx) - coord.x;
        let weight = downscale_filter_weight(method, dx / scale_x);
        if weight != 0.0 {
            let tap = effect_pixel_clamped(xx, row_y);
            var rgb = tap.rgb;
            if linear {
                rgb = srgb_to_linear(rgb);
            }
            // Premultiply RGB by alpha so transparent pixels do not bleed dark halos.
            color_rgb = color_rgb + rgb * (tap.a * weight);
            color_a = color_a + tap.a * weight;
            total = total + weight;
        }
    }
    if total <= 0.0001 {
        return clamp(
            effect_pixel_clamped(i32(round(coord.x)), row_y),
            vec4<f32>(0.0),
            vec4<f32>(1.0),
        );
    }
    return finalize_downscale_accum(color_rgb, color_a, total, linear);
}

fn downscale_effect_sample_1d_y(coord: vec2<f32>, method: u32) -> vec4<f32> {
    let scale_y = max(f32(params.source_output.w) / max(params.display.w, 1.0), 1.0);
    let support = downscale_filter_support(method);
    let radius_y = min(support * scale_y, 16.0);
    let start_y = i32(ceil(coord.y - radius_y));
    let end_y = i32(floor(coord.y + radius_y));
    let col_x = i32(round(coord.x));
    let linear = linear_downscale_active();

    var color_rgb = vec3<f32>(0.0);
    var color_a = 0.0;
    var total = 0.0;
    for (var yy = start_y; yy <= end_y; yy = yy + 1) {
        let dy = f32(yy) - coord.y;
        let weight = downscale_filter_weight(method, dy / scale_y);
        if weight != 0.0 {
            let tap = effect_pixel_clamped(col_x, yy);
            var rgb = tap.rgb;
            if linear {
                rgb = srgb_to_linear(rgb);
            }
            color_rgb = color_rgb + rgb * (tap.a * weight);
            color_a = color_a + tap.a * weight;
            total = total + weight;
        }
    }
    if total <= 0.0001 {
        return clamp(
            effect_pixel_clamped(col_x, i32(round(coord.y))),
            vec4<f32>(0.0),
            vec4<f32>(1.0),
        );
    }
    return finalize_downscale_accum(color_rgb, color_a, total, linear);
}

fn downscale_effect_sample(coord: vec2<f32>, method: u32) -> vec4<f32> {
    if method == 1u {
        return effect_pixel_clamped(i32(round(coord.x)), i32(round(coord.y)));
    }
    if method == 2u {
        return downscale_bilinear_sample(coord);
    }
    let axis = downscale_axis_flags();
    if axis == 4u {
        return downscale_effect_sample_1d_x(coord, method);
    }
    if axis == 8u {
        return downscale_effect_sample_1d_y(coord, method);
    }

    // 2D fallback (direct single-pass draws, and separable steps whose 1D scratch
    // does not fit): derive the kernel scale from the FULL target `display.zw`, keep
    // symmetric ceil/floor tap bounds, and premultiply alpha. The tap window is capped
    // at 4 source px per side (9x9 taps), but the kernel is always stretched by the
    // full scale: past the cap it is truncated, never narrowed, because a narrowed
    // kernel cuts off above the target's Nyquist frequency and aliases (moire on
    // screentone). Lanczos3 keeps its full support through 1.33x.
    let scale_x = max(f32(params.source_output.z) / max(params.display.z, 1.0), 1.0);
    let scale_y = max(f32(params.source_output.w) / max(params.display.w, 1.0), 1.0);
    let support = downscale_filter_support(method);
    let radius_x = min(support * scale_x, 4.0);
    let radius_y = min(support * scale_y, 4.0);
    let start_x = i32(ceil(coord.x - radius_x));
    let end_x = i32(floor(coord.x + radius_x));
    let start_y = i32(ceil(coord.y - radius_y));
    let end_y = i32(floor(coord.y + radius_y));
    let linear = linear_downscale_active();

    var color_rgb = vec3<f32>(0.0);
    var color_a = 0.0;
    var total = 0.0;
    for (var yy = start_y; yy <= end_y; yy = yy + 1) {
        let dy = f32(yy) - coord.y;
        let wy = downscale_filter_weight(method, dy / scale_y);
        if wy != 0.0 {
            for (var xx = start_x; xx <= end_x; xx = xx + 1) {
                let dx = f32(xx) - coord.x;
                let wx = downscale_filter_weight(method, dx / scale_x);
                let weight = wx * wy;
                if weight != 0.0 {
                    let tap = effect_pixel_clamped(xx, yy);
                    var rgb = tap.rgb;
                    if linear {
                        rgb = srgb_to_linear(rgb);
                    }
                    color_rgb = color_rgb + rgb * (tap.a * weight);
                    color_a = color_a + tap.a * weight;
                    total = total + weight;
                }
            }
        }
    }
    if total <= 0.0001 {
        return clamp(
            effect_pixel_clamped(i32(round(coord.x)), i32(round(coord.y))),
            vec4<f32>(0.0),
            vec4<f32>(1.0),
        );
    }
    return finalize_downscale_accum(color_rgb, color_a, total, linear);
}

fn hardware_mipmap_sample(coord: vec2<f32>, lod: f32) -> vec4<f32> {
    let size = vec2<f32>(f32(params.source_output.z), f32(params.source_output.w));
    let uv = clamp((coord + vec2<f32>(0.5)) / max(size, vec2<f32>(1.0)), vec2<f32>(0.0), vec2<f32>(1.0));
    return textureSampleLevel(source_texture, source_sampler, uv, max(lod, 0.0));
}

fn sample_display(sample_x: f32, sample_y: f32) -> vec4<f32> {
    let coord = vec2<f32>(sample_x, sample_y);
    if params.upscale.z == 1u {
        return hardware_mipmap_sample(coord, params.opacity.w);
    }
    let target_is_smaller =
        params.display.z < f32(params.source_output.z) ||
        params.display.w < f32(params.source_output.w);
    if target_is_smaller && params.upscale.y != 0u {
        return downscale_effect_sample(coord, params.upscale.y);
    }
    if params.upscale.x == 4u {
        return fsr_easu_effect_sample(coord);
    }
    if params.upscale.x == 5u {
        return fsr_rcas_effect_sample(coord);
    }
    var bilinear = vec4<f32>(0.0);
    if params.upscale.x != 2u {
        bilinear = sample_effect(sample_x, sample_y);
    }
    if params.upscale.x == 2u || params.upscale.x == 3u {
        return style_effect_sample(coord, bilinear, params.upscale.x == 3u);
    }
    return bilinear;
}

@fragment
fn fs_main(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let local_x = floor(max(position.x - f32(params.color_origin.z) + params.display.x, 0.0));
    let local_y = floor(max(position.y - f32(params.color_origin.w) + params.display.y, 0.0));
    let sample_x = (local_x + 0.5) * f32(params.source_output.z) / params.display.z - 0.5;
    let sample_y = (local_y + 0.5) * f32(params.source_output.w) / params.display.w - 0.5;
    let color = sample_display(sample_x, sample_y);
    var rgb = color.rgb;
    // V12 output dither: when this composite sampled an fp16 quality-chain
    // intermediate (upscale.w bit 0 set by the Rust side; bit 1 is V13's
    // linear-downscale flag, handled per-tap in the downscale legs), spread the final 8-bit
    // quantization into coordinate-stable, channel-shared noise the eye averages
    // out. One offset shared across RGB (no chroma tint); alpha untouched. Applied
    // last, before output. Direct-source draws leave upscale.w = 0 and pass
    // through bit-exact.
    if (params.upscale.w & 1u) != 0u {
        let px = u32(floor(position.x));
        let py = u32(floor(position.y));
        let offset = (dither_hash_unit(px, py, DITHER_SALT) - 0.5) / 255.0;
        rgb = rgb + vec3<f32>(offset, offset, offset);
    }
    return vec4<f32>(rgb, color.a * params.opacity.x);
}
