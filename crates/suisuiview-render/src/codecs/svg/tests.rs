use super::{decode_svg, render_size, MAX_RENDER_LONG_EDGE, MAX_RENDER_PIXELS};
use flate2::write::GzEncoder;
use flate2::Compression;
use image::{ImageFormat, Rgba, RgbaImage};
use std::io::{Cursor, Write};
use std::time::{Duration, Instant};
use suisuiview_foundation::decoder_backend::{detect_format, DecoderFormat};

const SVG_NS: &str =
    r#"xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink""#;

fn svg(width: u32, height: u32, body: &str) -> Vec<u8> {
    format!(r#"<svg {SVG_NS} width="{width}" height="{height}">{body}</svg>"#).into_bytes()
}

fn pixel(decoded: &super::DecodedRgba, x: u32, y: u32) -> [u8; 4] {
    let offset = ((y * decoded.width + x) * 4) as usize;
    decoded.pixels[offset..offset + 4].try_into().unwrap()
}

fn png_bytes(color: [u8; 4]) -> Vec<u8> {
    let mut bytes = Cursor::new(Vec::new());
    RgbaImage::from_pixel(4, 4, Rgba(color))
        .write_to(&mut bytes, ImageFormat::Png)
        .unwrap();
    bytes.into_inner()
}

fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let value = chunk
            .iter()
            .enumerate()
            .fold(0_u32, |value, (index, &byte)| {
                value | u32::from(byte) << (16 - 8 * index)
            });
        for index in 0..4 {
            if index <= chunk.len() {
                out.push(ALPHABET[(value >> (18 - 6 * index) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn gzip(bytes: &[u8]) -> Vec<u8> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::best());
    encoder.write_all(bytes).unwrap();
    encoder.finish().unwrap()
}

#[test]
fn renders_at_the_display_target_long_edge() {
    let source = svg(
        100,
        50,
        r##"<rect width="100" height="50" fill="#ff0000"/>"##,
    );
    let decoded = decode_svg(&source, 1024).unwrap().0;
    assert_eq!((decoded.width, decoded.height), (1024, 512));
    assert_eq!(pixel(&decoded, 512, 256), [255, 0, 0, 255]);

    // A small icon is drawn at the target too, not enlarged from 24 pixels.
    let icon = svg(
        24,
        24,
        r##"<circle cx="12" cy="12" r="12" fill="#00ff00"/>"##,
    );
    let decoded = decode_svg(&icon, 2048).unwrap().0;
    assert_eq!((decoded.width, decoded.height), (2048, 2048));
    assert_eq!(pixel(&decoded, 1024, 1024), [0, 255, 0, 255]);
}

#[test]
fn view_box_without_size_uses_its_aspect_ratio() {
    let source =
        format!(r##"<svg {SVG_NS} viewBox="0 0 30 60"><rect width="30" height="60"/></svg>"##);
    let decoded = decode_svg(source.as_bytes(), 1200).unwrap().0;
    assert_eq!((decoded.width, decoded.height), (600, 1200));
}

#[test]
fn translucent_paint_comes_out_as_straight_alpha() {
    let source = svg(
        10,
        10,
        r##"<rect width="10" height="10" fill="#0000ff" fill-opacity="0.5"/>"##,
    );
    let decoded = decode_svg(&source, 1024).unwrap().0;
    let [red, green, blue, alpha] = pixel(&decoded, 500, 500);
    assert_eq!((red, green), (0, 0));
    assert!(blue >= 254, "blue {blue} should be unpremultiplied");
    assert!((127..=129).contains(&alpha), "alpha {alpha}");
    // Outside any shape the canvas stays transparent.
    let empty = decode_svg(&svg(10, 10, ""), 1024).unwrap().0;
    assert_eq!(pixel(&empty, 5, 5), [0, 0, 0, 0]);
}

#[test]
fn external_image_references_are_never_loaded() {
    let dir = std::env::temp_dir().join(format!(
        "suisuiview-svg-href-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let red = dir.join("red.png");
    std::fs::write(&red, png_bytes([255, 0, 0, 255])).unwrap();
    let absolute = red.display().to_string().replace('\\', "/");
    for href in [
        absolute.clone(),
        format!("file:///{absolute}"),
        "red.png".to_owned(),
        "http://127.0.0.1:9/red.png".to_owned(),
    ] {
        let source = svg(
            10,
            10,
            &format!(r#"<image href="{href}" x="0" y="0" width="10" height="10"/>"#),
        );
        let decoded = decode_svg(&source, 1024).unwrap().0;
        assert_eq!(pixel(&decoded, 500, 500), [0, 0, 0, 0], "{href}");
    }
}

#[test]
fn embedded_data_images_still_render() {
    let href = format!(
        "data:image/png;base64,{}",
        base64(&png_bytes([0, 0, 255, 255]))
    );
    let source = svg(
        10,
        10,
        &format!(r#"<image xlink:href="{href}" width="10" height="10"/>"#),
    );
    let decoded = decode_svg(&source, 1024).unwrap().0;
    assert_eq!(pixel(&decoded, 500, 500), [0, 0, 255, 255]);

    // Nested SVGZ in a data URL is refused rather than inflated unbounded.
    let nested = base64(&gzip(&svg(
        10,
        10,
        r##"<rect width="10" height="10" fill="#f00"/>"##,
    )));
    let source = svg(
        10,
        10,
        &format!(r#"<image href="data:image/svg+xml;base64,{nested}" width="10" height="10"/>"#),
    );
    let decoded = decode_svg(&source, 1024).unwrap().0;
    assert_eq!(pixel(&decoded, 500, 500), [0, 0, 0, 0]);
}

#[test]
fn svgz_decodes_and_its_inflation_is_bounded() {
    let source = svg(20, 10, r##"<rect width="20" height="10" fill="#00ff00"/>"##);
    let compressed = gzip(&source);
    assert_eq!(detect_format(&compressed), Some(DecoderFormat::Svg));
    let decoded = decode_svg(&compressed, 1024).unwrap().0;
    assert_eq!((decoded.width, decoded.height), (1024, 512));
    assert_eq!(pixel(&decoded, 100, 100), [0, 255, 0, 255]);

    let mut bomb = svg(10, 10, "<!--");
    bomb.resize(33 * 1024 * 1024, b' ');
    bomb.extend_from_slice(b"--></svg>");
    let error = decode_svg(&gzip(&bomb), 1024).err().unwrap();
    assert!(error.contains("larger than"), "{error}");
}

#[test]
fn oversized_sources_and_canvases_are_bounded() {
    let mut huge = svg(10, 10, "<!--");
    huge.resize(33 * 1024 * 1024, b' ');
    let error = decode_svg(&huge, 1024).err().unwrap();
    assert!(error.contains("larger than"), "{error}");

    // Original-size inspection may ask for 20000 px; the canvas stays capped.
    let (width, height) = render_size(100_000.0, 100_000.0, 20_000).unwrap();
    assert!(width.max(height) <= MAX_RENDER_LONG_EDGE);
    assert!(u64::from(width) * u64::from(height) <= MAX_RENDER_PIXELS);
    let (width, height) = render_size(1.0, 1_000_000.0, 20_000).unwrap();
    assert_eq!((width, height), (1, MAX_RENDER_LONG_EDGE));
    assert!(render_size(0.0, 10.0, 1024).is_err());
    assert!(render_size(f32::NAN, 10.0, 1024).is_err());
}

#[test]
fn work_heavy_documents_fail_before_rendering() {
    let started = Instant::now();
    let body = r#"<rect width="100%" height="100%" fill="red"/>"#.repeat(3000);
    let error = decode_svg(&svg(100, 100, &body), 4096).err().unwrap();
    assert!(error.contains("too complex"), "{error}");

    // Nested translucent layers each hold a full-canvas pixmap.
    let depth = 24;
    let body = format!(
        "{}{}{}",
        r#"<g opacity="0.9">"#.repeat(depth),
        r#"<rect width="100" height="100"/>"#,
        "</g>".repeat(depth)
    );
    let error = decode_svg(&svg(100, 100, &body), 4096).err().unwrap();
    assert!(error.contains("render memory"), "{error}");
    assert!(started.elapsed() < Duration::from_secs(20));
}

/// Thin strokes spanning the canvas, like a map or a chart: their bounds
/// cover everything, their ink does not.
fn line_art_body(lines: usize) -> String {
    (0..lines)
        .map(|index| {
            let offset = index % 100;
            format!(
                r#"<path d="M0 {offset} L100 {} L0 100" fill="none" stroke="black" stroke-width="0.05"/>"#,
                100 - offset
            )
        })
        .collect()
}

#[test]
fn line_art_is_weighed_by_ink_and_bounds_not_as_fills() {
    // Estimates only; the release calibration test times the renders.
    // 4000 hairlines took about 2.4 s at 2048 px and 6.5 s at 4096 px.
    let line_art = super::parse(&svg(100, 100, &line_art_body(4000))).unwrap();
    let at_2048 = super::render_cost(&line_art, 2048, 2048, 20.48, 20.48).unwrap();
    assert!(at_2048.work < super::MAX_RENDER_WORK, "{}", at_2048.work);
    let at_4096 = super::render_cost(&line_art, 4096, 4096, 40.96, 40.96).unwrap();
    assert!(at_4096.work > super::MAX_RENDER_WORK, "{}", at_4096.work);
    let filled = svg(
        100,
        100,
        &r#"<rect width="100" height="100"/>"#.repeat(4000),
    );
    let filled = super::parse(&filled).unwrap();
    let cost = super::render_cost(&filled, 2048, 2048, 20.48, 20.48).unwrap();
    assert!(cost.work > 10.0 * at_2048.work, "{}", cost.work);
}

/// Prints estimated work against measured render time for documents near
/// the limit; run with
/// `cargo test --release --lib synthetic_svg -- --ignored --nocapture`.
/// Every accepted case should stay near or under 7 ns per unit of work.
#[test]
#[ignore = "timing calibration for MAX_RENDER_WORK; run in release"]
fn synthetic_svg_render_cost_calibration() {
    let shapes = |count: usize| -> String {
        (0..count)
            .map(|index| {
                format!(
                    r#"<rect x="-10" y="-10" width="120" height="120" fill="rgb({},{},{})" fill-opacity="0.6" transform="rotate({} 50 50)"/>"#,
                    index % 255,
                    index * 7 % 255,
                    index * 13 % 255,
                    index % 90
                )
            })
            .collect()
    };
    let blurred = |count: usize| {
        format!(
            r#"<defs><filter id="b"><feGaussianBlur stdDeviation="2"/></filter></defs>{}"#,
            (0..count)
                .map(|_| format!(r#"<g filter="url(#b)">{}</g>"#, shapes(1)))
                .collect::<String>()
        )
    };
    let layers = |count: usize| -> String {
        (0..count)
            .map(|_| format!(r#"<g opacity="0.8">{}</g>"#, shapes(1)))
            .collect()
    };
    let opaque = r##"<rect width="100" height="100" fill="#336699"/>"##.repeat(60);
    let cases = [
        ("line art, 4000 strokes", line_art_body(4000), 2048),
        ("line art, 4000 strokes", line_art_body(4000), 4096),
        ("translucent rects x25", shapes(25), 4096),
        ("translucent rects x60", shapes(60), 4096),
        ("opaque rects x60", opaque, 4096),
        ("blurred groups x4", blurred(4), 4096),
        ("blurred groups x8", blurred(8), 2048),
        ("opacity layers x12", layers(12), 4096),
    ];
    for (label, body, target) in cases {
        let source = svg(100, 100, &body);
        let tree = super::parse(&source).unwrap();
        let scale = target as f32 / 100.0;
        let cost = super::render_cost(&tree, target, target, scale, scale).unwrap();
        let started = Instant::now();
        let result = decode_svg(&source, target);
        let elapsed = started.elapsed();
        eprintln!(
            "{label} @{target}: {:.2}x budget, {:.0} MiB peak, {:?} in {elapsed:?} ({:.1} ns/unit)",
            cost.work / super::MAX_RENDER_WORK,
            cost.peak / (1024.0 * 1024.0),
            result
                .as_ref()
                .map(|_| "rendered")
                .map_err(|error| error.as_str()),
            elapsed.as_nanos() as f64 / cost.work,
        );
        if result.is_err() {
            let tree = super::parse(&source).unwrap();
            let mut pixmap = resvg::tiny_skia::Pixmap::new(target, target).unwrap();
            let started = Instant::now();
            resvg::render(
                &tree,
                resvg::tiny_skia::Transform::from_scale(scale, scale),
                &mut pixmap.as_mut(),
            );
            eprintln!("  forced render took {:?}", started.elapsed());
        }
    }
}

#[test]
fn malformed_documents_fail_cleanly() {
    for source in [
        b"<svg".to_vec(),
        b"<svg xmlns=\"http://www.w3.org/2000/svg\"><rect".to_vec(),
        vec![0xFF, 0xFE, b'<', 0, b's', 0],
        svg(0, 10, ""),
        b"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"-5\" height=\"5\"/>".to_vec(),
    ] {
        assert!(decode_svg(&source, 1024).is_err());
    }
    // Entity expansion is bounded by the XML parser.
    let mut laughs =
        String::from("<?xml version=\"1.0\"?><!DOCTYPE svg [<!ENTITY a \"aaaaaaaaaa\">");
    let mut previous = 'a';
    for name in 'b'..='k' {
        laughs.push_str(&format!(
            "<!ENTITY {name} \"{}\">",
            format!("&{previous};").repeat(10)
        ));
        previous = name;
    }
    laughs.push_str(&format!(
        "]><svg {SVG_NS} width=\"10\" height=\"10\"><text>&k;</text></svg>"
    ));
    let started = Instant::now();
    let _ = decode_svg(laughs.as_bytes(), 1024);
    assert!(started.elapsed() < Duration::from_secs(20));
}

#[test]
fn text_renders_with_system_fonts() {
    let source = svg(
        200,
        60,
        r#"<text x="10" y="45" font-family="sans-serif" font-size="40" fill="black">SuiSui</text>"#,
    );
    let decoded = decode_svg(&source, 1024).unwrap().0;
    let painted = decoded
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|pixel| pixel[3] > 0)
        .count();
    assert!(painted > 1000, "{painted} painted pixels");
}

#[test]
fn detection_finds_svg_after_a_long_prolog() {
    let mut source = b"<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!-- ".to_vec();
    // Multi-byte characters around the old 512-byte probe end.
    source.extend("\u{d55c}\u{ae00}".repeat(300).as_bytes());
    source.extend_from_slice(b" -->\n");
    source.extend(svg(10, 10, ""));
    assert_eq!(detect_format(&source), Some(DecoderFormat::Svg));
    assert_eq!(detect_format(b"plain text, not an image"), None);
}
