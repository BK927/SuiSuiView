//! Real cjxl files (`codecs/jxl/fixtures`) through the page entry point.
//! Every source is the 320x200 `plain` image: red block top-left
//! (0..60 x 0..40), blue block top-right, and elsewhere R = x ramp,
//! G = y ramp, B = 96.

use crate::worker::{prepare_image_with_options, DecodeBackend, DecodeOptions, PreparedPage};

const ORIENT6: &[u8] = include_bytes!("../../codecs/jxl/fixtures/orient6.jxl");
const ALPHA: &[u8] = include_bytes!("../../codecs/jxl/fixtures/alpha_lossless.jxl");
const P3: &[u8] = include_bytes!("../../codecs/jxl/fixtures/p3_enum.jxl");
const HDR_PQ: &[u8] = include_bytes!("../../codecs/jxl/fixtures/hdr_pq.jxl");
const ANIM3: &[u8] = include_bytes!("../../codecs/jxl/fixtures/anim3.jxl");
const LOSSY: &[u8] = include_bytes!("../../codecs/jxl/fixtures/lossy_xyb.jxl");
const JPEG: &[u8] = include_bytes!("../../codecs/jxl/fixtures/jpeg_recompressed.jxl");

const WIDTH: usize = 320;
const HEIGHT: usize = 200;
const RED: [u8; 3] = [255, 0, 0];
const BLUE: [u8; 3] = [0, 0, 255];

/// The source pixel at (x, y), as `make_sources.py` writes it.
fn plain(x: usize, y: usize) -> [u8; 3] {
    if y < 40 && x < 60 {
        return RED;
    }
    if y < 40 && x >= WIDTH - 60 {
        return BLUE;
    }
    [
        (x * 255 / (WIDTH - 1)) as u8,
        (y * 255 / (HEIGHT - 1)) as u8,
        96,
    ]
}

/// The page at its own size, as the viewer prepares it.
fn prepare(bytes: &[u8], orientation: bool, icc: bool) -> PreparedPage {
    prepare_with(bytes, 4096, false, orientation, icc)
}

/// The page resized to a 1024-pixel long edge (pages never shrink below
/// that, so this upscales), to cover orientation after a resize.
fn prepare_resized(bytes: &[u8], orientation: bool, icc: bool) -> PreparedPage {
    prepare_with(bytes, 1024, true, orientation, icc)
}

fn prepare_with(
    bytes: &[u8],
    target: u32,
    upscale: bool,
    orientation: bool,
    icc: bool,
) -> PreparedPage {
    let page = prepare_image_with_options(
        bytes,
        target,
        DecodeOptions {
            allow_display_upscale: upscale,
            apply_exif_orientation: orientation,
            apply_embedded_icc: icc,
            ..DecodeOptions::default()
        },
    )
    .unwrap();
    assert_eq!(page.decode_backend, DecodeBackend::JxlOxide);
    assert!(!page.pixels.is_luma());
    page
}

fn size(page: &PreparedPage) -> (usize, usize) {
    (page.display_width, page.display_height)
}

fn pixel(page: &PreparedPage, x: usize, y: usize) -> [u8; 4] {
    let index = (y * page.display_width + x) * 4;
    page.pixels.as_slice()[index..index + 4].try_into().unwrap()
}

fn rgb(page: &PreparedPage, x: usize, y: usize) -> [u8; 3] {
    let [r, g, b, _] = pixel(page, x, y);
    [r, g, b]
}

fn assert_near(actual: [u8; 3], expected: [u8; 3], tolerance: u8, what: &str) {
    let close = actual
        .iter()
        .zip(expected)
        .all(|(&a, e)| a.abs_diff(e) <= tolerance);
    assert!(close, "{what}: {actual:?} vs {expected:?} (±{tolerance})");
}

/// Mean and largest per-channel difference from `plain`, and the number of
/// pixels off by more than `outlier` in some channel.
fn error_against_plain(page: &PreparedPage, outlier: u8) -> (f64, u8, usize) {
    assert_eq!(size(page), (WIDTH, HEIGHT));
    let (mut sum, mut max, mut outliers) = (0_u64, 0_u8, 0);
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            let mut worst = 0;
            for (actual, expected) in rgb(page, x, y).into_iter().zip(plain(x, y)) {
                let difference = actual.abs_diff(expected);
                sum += u64::from(difference);
                worst = worst.max(difference);
            }
            max = max.max(worst);
            outliers += usize::from(worst > outlier);
        }
    }
    (sum as f64 / (WIDTH * HEIGHT * 3) as f64, max, outliers)
}

/// Red stays in the top-left corner and blue in the top-right one.
fn assert_markers(page: &PreparedPage, tolerance: u8) {
    let (width, height) = size(page);
    let (marker_x, marker_y) = (30 * width / WIDTH, 20 * height / HEIGHT);
    assert_near(rgb(page, marker_x, marker_y), RED, tolerance, "top-left");
    assert_near(
        rgb(page, width - 1 - marker_x, marker_y),
        BLUE,
        tolerance,
        "top-right",
    );
}

#[test]
fn orientation_is_applied_once_when_honoured() {
    for icc in [false, true] {
        let page = prepare(ORIENT6, true, icc);
        assert_eq!(size(&page), (WIDTH, HEIGHT));
        assert_eq!((page.original_width, page.original_height), (WIDTH, HEIGHT));
        // Lossless: the oriented page is the source exactly.
        assert_eq!(error_against_plain(&page, 0), (0.0, 0, 0));
        assert!(pixel(&page, 0, 0)[3] == 255);

        // A resized page is oriented the same way.
        let resized = prepare_resized(ORIENT6, true, icc);
        assert_eq!(size(&resized), (1024, 640));
        assert_markers(&resized, 8);
    }
}

#[test]
fn orientation_setting_off_shows_the_stored_pixels() {
    for icc in [false, true] {
        let page = prepare(ORIENT6, false, icc);
        assert_eq!(size(&page), (HEIGHT, WIDTH));
        assert_eq!((page.original_width, page.original_height), (HEIGHT, WIDTH));
        // Stored is the source turned 90 degrees counter-clockwise: blue at
        // the top-left, red at the bottom-left.
        for y in 0..WIDTH {
            for x in 0..HEIGHT {
                assert_eq!(rgb(&page, x, y), plain(WIDTH - 1 - y, x), "({x}, {y})");
            }
        }
        assert_near(rgb(&page, 20, 30), BLUE, 0, "stored top-left");
        assert_near(rgb(&page, 20, WIDTH - 31), RED, 0, "stored bottom-left");

        let resized = prepare_resized(ORIENT6, false, icc);
        assert_eq!(size(&resized), (640, 1024));
        assert_near(rgb(&resized, 64, 96), BLUE, 8, "resized stored top-left");
        assert_near(rgb(&resized, 64, 927), RED, 8, "resized stored bottom-left");
    }
}

#[test]
fn alpha_levels_survive_as_straight_alpha() {
    for icc in [false, true] {
        let page = prepare(ALPHA, true, icc);
        assert_eq!(size(&page), (WIDTH, HEIGHT));
        for y in [0, 50, 100, 199] {
            for x in 0..WIDTH {
                let expected_alpha = match x {
                    0..160 => 255,
                    160..280 => 128,
                    _ => 0,
                };
                let [r, g, b, a] = pixel(&page, x, y);
                assert_eq!(a, expected_alpha, "alpha at ({x}, {y})");
                // Straight alpha: the half-transparent band keeps the source
                // color instead of color times alpha. (Lossless cjxl keeps
                // the color under alpha 0 too.)
                assert_eq!([r, g, b], plain(x, y), "color at ({x}, {y})");
            }
        }
    }
}

/// sRGB transfer function, both ways.
fn srgb_to_linear(value: u8) -> f64 {
    let value = f64::from(value) / 255.0;
    if value <= 0.04045 {
        value / 12.92
    } else {
        ((value + 0.055) / 1.055).powf(2.4)
    }
}

fn linear_to_srgb(value: f64) -> u8 {
    let value = value.clamp(0.0, 1.0);
    let encoded = if value <= 0.003_130_8 {
        value * 12.92
    } else {
        1.055 * value.powf(1.0 / 2.4) - 0.055
    };
    (encoded * 255.0).round() as u8
}

/// Display P3 (D65, sRGB transfer) to sRGB through linear light.
fn p3_to_srgb(p3: [u8; 3]) -> [u8; 3] {
    const P3_TO_SRGB: [[f64; 3]; 3] = [
        [1.224_940_2, -0.224_940_2, 0.0],
        [-0.042_056_9, 1.042_057_1, 0.0],
        [-0.019_637_6, -0.078_636_1, 1.098_273_5],
    ];
    let linear = p3.map(srgb_to_linear);
    P3_TO_SRGB.map(|row| linear_to_srgb(row.iter().zip(linear).map(|(m, v)| m * v).sum()))
}

#[test]
fn display_p3_converts_to_srgb_only_with_color_management_on() {
    let raw = prepare(P3, true, false);
    assert_eq!(error_against_plain(&raw, 0), (0.0, 0, 0));

    let managed = prepare(P3, true, true);
    assert_eq!(size(&managed), (WIDTH, HEIGHT));
    assert!(managed.notice.is_none(), "{:?}", managed.notice);
    for (x, y) in [(100, 100), (160, 100), (200, 60), (60, 150)] {
        let source = plain(x, y);
        let expected = p3_to_srgb(source);
        let actual = rgb(&managed, x, y);
        assert_near(actual, expected, 2, &format!("P3 ({x}, {y})"));
        // The matrix moves these mid-tones by several levels (at (100, 100)
        // red down, green up, blue down); the output must move the same way.
        for channel in 0..3 {
            let predicted = i16::from(expected[channel]) - i16::from(source[channel]);
            let moved = i16::from(actual[channel]) - i16::from(source[channel]);
            if predicted.abs() >= 3 {
                assert_eq!(
                    predicted.signum(),
                    moved.signum(),
                    "channel {channel} at ({x}, {y}): {source:?} -> {actual:?}, expected {expected:?}"
                );
            }
        }
    }
}

#[test]
fn pq_hdr_tone_maps_to_sdr_in_either_color_setting() {
    for icc in [false, true] {
        let page = prepare(HDR_PQ, true, icc);
        assert_eq!(size(&page), (WIDTH, HEIGHT));
        assert_eq!(page.pixels.bytes_per_pixel(), 4);
        assert!(page.notice.is_none(), "{:?}", page.notice);

        // Not the PQ code values passed through as if they were sRGB.
        let mid = rgb(&page, 160, 100);
        assert!(
            mid.iter()
                .zip(plain(160, 100))
                .any(|(&a, e)| a.abs_diff(e) > 10),
            "mid-tone {mid:?} looks untransformed"
        );

        // Not blown out: almost nothing is white, and the image keeps a range.
        let pixels = WIDTH * HEIGHT;
        let white = (0..pixels)
            .filter(|index| {
                rgb(&page, index % WIDTH, index / WIDTH)
                    .iter()
                    .all(|&c| c >= 250)
            })
            .count();
        assert!(white * 100 < pixels, "{white} white pixels");
        let mean = |channel: usize| {
            (0..pixels)
                .map(|index| u32::from(rgb(&page, index % WIDTH, index / WIDTH)[channel]))
                .sum::<u32>() as f64
                / pixels as f64
        };
        for channel in 0..3 {
            assert!(
                mean(channel) < 220.0,
                "channel {channel} mean {}",
                mean(channel)
            );
        }

        // Each ramp stays monotonic: red along every row below the markers,
        // green down every column.
        for y in (40..HEIGHT).step_by(10) {
            let row: Vec<u8> = (0..WIDTH).map(|x| rgb(&page, x, y)[0]).collect();
            assert!(
                row.windows(2)
                    .all(|pair| pair[0].saturating_sub(pair[1]) <= 1),
                "row {y}: {row:?}"
            );
            assert!(row[WIDTH - 1] > row[0], "row {y} has no red ramp");
        }
        for x in (0..WIDTH).step_by(20) {
            let column: Vec<u8> = (40..HEIGHT).map(|y| rgb(&page, x, y)[1]).collect();
            assert!(
                column
                    .windows(2)
                    .all(|pair| pair[0].saturating_sub(pair[1]) <= 1),
                "column {x}: {column:?}"
            );
            assert!(
                column[column.len() - 1] > column[0],
                "column {x} has no green ramp"
            );
        }

        let [r, g, b] = rgb(&page, 30, 20);
        assert!(r >= 200 && g <= 60 && b <= 60, "red marker {:?}", [r, g, b]);
        let [r, g, b] = rgb(&page, WIDTH - 31, 20);
        assert!(
            b >= 200 && r <= 60 && g <= 60,
            "blue marker {:?}",
            [r, g, b]
        );
    }
}

#[test]
fn animation_shows_its_first_frame() {
    let page = prepare(ANIM3, true, false);
    assert_eq!(size(&page), (WIDTH, HEIGHT));
    assert_markers(&page, 0);
    // Frame 0 puts a white bar at x 40..60, y 90..110; frames 1 and 2 move
    // it to x 120..140 and 200..220.
    for y in 90..110 {
        for x in 0..WIDTH {
            let expected = if (40..60).contains(&x) {
                [255; 3]
            } else {
                plain(x, y)
            };
            assert_eq!(rgb(&page, x, y), expected, "({x}, {y})");
        }
    }
}

#[test]
fn lossy_and_recompressed_jpeg_decode_close_to_the_source() {
    for (name, bytes) in [("lossy XYB", LOSSY), ("recompressed JPEG", JPEG)] {
        for icc in [false, true] {
            let page = prepare(bytes, true, icc);
            assert_eq!(size(&page), (WIDTH, HEIGHT), "{name}");
            assert_markers(&page, 12);
            // Only the sharp red/blue marker edges may ring.
            let (mean, max, outliers) = error_against_plain(&page, 24);
            assert!(
                mean < 2.0 && outliers * 100 < WIDTH * HEIGHT,
                "{name}: mean {mean:.2}, max {max}, {outliers} pixels off by more than 24"
            );
            assert!(pixel(&page, 160, 100)[3] == 255, "{name}");
        }
    }
}
