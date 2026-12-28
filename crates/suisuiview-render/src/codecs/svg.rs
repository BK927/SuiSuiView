//! SVG pages through resvg/usvg (`format-svg`), rasterized at the display
//! target.
//!
//! An SVG is a document, not pixels, so the limits sit on what it may make
//! the renderer do: the source size, usvg's element limit, a pixel cap on
//! the canvas and an estimate of the pixels resvg touches and the layers it
//! allocates, checked before rendering. The document gets no file or network
//! access: external `href`s resolve to nothing and there is no resources
//! directory. Text uses the installed system fonts, loaded once, on the first
//! page that needs them.

use flate2::read::GzDecoder;
use resvg::tiny_skia::{Pixmap, Transform};
use resvg::usvg::tiny_skia_path::{PathSegment, Point};
use resvg::usvg::{
    self, FontdbResolver, Group, ImageHrefResolver, ImageKind, Node, Options, Paint, Rect,
    Resolvers, Tree,
};
use std::borrow::Cow;
use std::io::{Cursor, Read};
use std::sync::{Arc, LazyLock};
use suisuiview_foundation::decoder_backend::{ensure_backend_rgba_budget, DecodedRgba};

/// Decompressed SVG text accepted for parsing.
const MAX_SOURCE_BYTES: usize = 32 * 1024 * 1024;
/// Longest rendered edge, whatever the target asks for.
const MAX_RENDER_LONG_EDGE: u32 = 8192;
const MIN_OWN_LONG_EDGE: f32 = 256.0;
const MAX_OWN_LONG_EDGE: f32 = 4096.0;
/// Rendered canvas pixels (128 MiB of RGBA).
const MAX_RENDER_PIXELS: u64 = 32 * 1024 * 1024;
/// Pixels of one embedded raster image; larger ones are left out.
const MAX_EMBEDDED_IMAGE_PIXELS: u64 = 64 * 1024 * 1024;
/// Render work is counted in blended anti-aliased pixels, resvg's slow case.
/// On the development PC a release build spent 2-7 ns per unit on documents
/// near the cap (`synthetic_svg_render_cost_calibration`), so the cap is
/// about 1-4 s there.
const MAX_RENDER_WORK: f64 = 5.0e8;
/// Opaque solid paint fills spans without blending: about 1 ns per pixel.
const OPAQUE_PAINT_WORK: f64 = 0.25;
/// Estimated pixmap bytes alive at once (nested layers, filters, patterns).
const MAX_LIVE_PIXMAP_BYTES: f64 = 768.0 * 1024.0 * 1024.0;
/// Per node: setup and traversal.
const NODE_WORK: f64 = 256.0;
/// Per path segment: edge building.
const SEGMENT_WORK: f64 = 4.0;
/// Per pixel of a path's clipped bounds, per fill or stroke: the rasterizer
/// walks every row and column of the bounds even for a hairline.
const BOUNDS_WORK: f64 = 0.035;
/// Per layer pixel: clearing, then compositing onto the parent.
const LAYER_WORK: f64 = 1.5;
/// Per layer pixel and filter primitive.
const FILTER_WORK: f64 = 3.0;

static SYSTEM_FONTS: LazyLock<FontdbResolver> = LazyLock::new(FontdbResolver::system);

/// The drawing at the target's size, and the size that counts as 100 %.
pub fn decode_svg(
    bytes: &[u8],
    target_long_edge: u32,
) -> Result<(DecodedRgba, [usize; 2]), String> {
    let source = svg_source(bytes)?;
    let tree = parse(&source)?;
    let size = tree.size();
    let (width, height) = render_size(size.width(), size.height(), target_long_edge)?;
    let scale_x = width as f32 / size.width();
    let scale_y = height as f32 / size.height();
    check_render_cost(&tree, width, height, scale_x, scale_y)?;
    ensure_backend_rgba_budget(width, height, "SVG render")?;
    let mut pixmap =
        Pixmap::new(width, height).ok_or_else(|| "SVG canvas could not be allocated".to_owned())?;
    resvg::render(
        &tree,
        Transform::from_scale(scale_x, scale_y),
        &mut pixmap.as_mut(),
    );
    // Pages are straight-alpha RGBA.
    let canvas = DecodedRgba::new(width, height, pixmap.take_demultiplied())?;
    Ok((canvas, own_size(size.width(), size.height())))
}

/// The document's size, within limits. Icons are written 16 or 24 units large
/// and other drawings in any unit at all, which says nothing about how large
/// they are meant to be seen, but fitting and zooming count from this size.
fn own_size(width: f32, height: f32) -> [usize; 2] {
    let long_edge = width.max(height);
    let scale = long_edge.clamp(MIN_OWN_LONG_EDGE, MAX_OWN_LONG_EDGE) / long_edge;
    [width, height].map(|side| (side * scale).round().max(1.0) as usize)
}

/// The SVG text: SVGZ is inflated here, with a bound, rather than by usvg.
fn svg_source(bytes: &[u8]) -> Result<Cow<'_, [u8]>, String> {
    let source = if bytes.starts_with(&[0x1F, 0x8B]) {
        let mut text = Vec::new();
        GzDecoder::new(bytes)
            .take(MAX_SOURCE_BYTES as u64 + 1)
            .read_to_end(&mut text)
            .map_err(|error| format!("SVGZ data is damaged: {error}"))?;
        Cow::Owned(text)
    } else {
        Cow::Borrowed(bytes)
    };
    if source.len() > MAX_SOURCE_BYTES {
        return Err(format!(
            "SVG source is larger than the {} MiB limit",
            MAX_SOURCE_BYTES / (1024 * 1024)
        ));
    }
    Ok(match source {
        Cow::Borrowed(text) => Cow::Borrowed(text.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(text)),
        Cow::Owned(mut text) => {
            if text.starts_with(b"\xEF\xBB\xBF") {
                text.drain(..3);
            }
            Cow::Owned(text)
        }
    })
}

fn parse(source: &[u8]) -> Result<Tree, String> {
    let options = Options {
        resources_dir: None,
        ..Options::default()
    };
    let resolvers = Resolvers {
        image_href: ImageHrefResolver {
            resolve_data: Box::new(resolve_embedded_image),
            // Files, URLs and anything else outside the document.
            resolve_string: Box::new(|_, _, _| None),
        },
        font: &*SYSTEM_FONTS,
    };
    Tree::from_data(source, &options, &resolvers).map_err(|error| format!("SVG: {error}"))
}

/// Embedded `data:` images, minus compressed SVG (whose inflation usvg does
/// not bound) and rasters over the pixel limit.
fn resolve_embedded_image(
    mime: &str,
    data: Arc<Vec<u8>>,
    options: &Options,
    resolvers: &Resolvers,
) -> Option<ImageKind> {
    if data.starts_with(&[0x1F, 0x8B]) {
        return None;
    }
    if raster_pixels(&data).is_some_and(|pixels| pixels > MAX_EMBEDDED_IMAGE_PIXELS) {
        return None;
    }
    (ImageHrefResolver::default_data_resolver())(mime, data, options, resolvers)
}

/// Header-only size of a PNG/JPEG/GIF/WebP payload.
fn raster_pixels(data: &[u8]) -> Option<u64> {
    let (width, height) = image::ImageReader::new(Cursor::new(data))
        .with_guessed_format()
        .ok()?
        .into_dimensions()
        .ok()?;
    Some(u64::from(width) * u64::from(height))
}

/// Long edge at the target, shrunk to the pixel caps.
fn render_size(width: f32, height: f32, target_long_edge: u32) -> Result<(u32, u32), String> {
    if !(width.is_finite() && height.is_finite() && width > 0.0 && height > 0.0) {
        return Err("SVG has no usable size".to_owned());
    }
    let long_edge = target_long_edge.clamp(1, MAX_RENDER_LONG_EDGE) as f64;
    let (width, height) = (f64::from(width), f64::from(height));
    let scale = long_edge / width.max(height);
    let pixels = width * height * scale * scale;
    let (render_width, render_height) = if pixels > MAX_RENDER_PIXELS as f64 {
        let scale = scale * (MAX_RENDER_PIXELS as f64 / pixels).sqrt();
        ((width * scale).floor(), (height * scale).floor())
    } else {
        ((width * scale).round(), (height * scale).round())
    };
    Ok((render_width.max(1.0) as u32, render_height.max(1.0) as u32))
}

fn check_render_cost(
    tree: &Tree,
    width: u32,
    height: u32,
    scale_x: f32,
    scale_y: f32,
) -> Result<(), String> {
    let cost = render_cost(tree, width, height, scale_x, scale_y)?;
    if cost.peak > MAX_LIVE_PIXMAP_BYTES {
        return Err(format!(
            "SVG needs too much render memory at {width}x{height} (about {:.0} MiB of layers)",
            cost.peak / (1024.0 * 1024.0)
        ));
    }
    if cost.work > MAX_RENDER_WORK {
        return Err(format!(
            "SVG is too complex to render at {width}x{height} (about {:.1}x the render budget)",
            cost.work / MAX_RENDER_WORK
        ));
    }
    Ok(())
}

fn render_cost(
    tree: &Tree,
    width: u32,
    height: u32,
    scale_x: f32,
    scale_y: f32,
) -> Result<RenderCost, String> {
    let size = tree.size();
    let canvas_pixels = f64::from(width) * f64::from(height);
    let mut cost = RenderCost {
        canvas: Rect::from_xywh(0.0, 0.0, size.width(), size.height())
            .ok_or_else(|| "SVG has no usable size".to_owned())?,
        canvas_pixels,
        scale_x: f64::from(scale_x),
        scale_y: f64::from(scale_y),
        work: 0.0,
        live: canvas_pixels * 4.0,
        peak: canvas_pixels * 4.0,
    };
    cost.group(tree.root());
    Ok(cost)
}

/// What resvg will do for a tree, in canvas pixels: each drawn path covers
/// its clipped bounds, each isolated group (opacity, filter, clip, mask)
/// renders into its own layer, and filters, clips, masks and patterns repeat
/// their contents over that layer or tile.
struct RenderCost {
    canvas: Rect,
    canvas_pixels: f64,
    scale_x: f64,
    scale_y: f64,
    work: f64,
    live: f64,
    peak: f64,
}

impl RenderCost {
    fn group(&mut self, group: &Group) {
        for node in group.children() {
            self.node(node);
        }
    }

    fn node(&mut self, node: &Node) {
        self.work += NODE_WORK;
        match node {
            Node::Group(group) if group.should_isolate() => self.layer(group),
            Node::Group(group) => self.group(group),
            Node::Path(path) => {
                if !path.is_visible() {
                    return;
                }
                let Some(bounds) = path
                    .abs_stroke_bounding_box()
                    .or_else(|| path.abs_bounding_box())
                else {
                    return;
                };
                let area = self.canvas_area(bounds);
                let (outline, segments) = self.outline(path);
                self.work += segments * SEGMENT_WORK;
                // A fill may cover its bounds; a stroke covers about its
                // length times its width, which for line art is far less.
                let fill = path
                    .fill()
                    .map(|fill| (fill.paint(), fill.opacity().get(), area));
                let stroke = path.stroke().map(|stroke| {
                    let width = (f64::from(stroke.width().get()) * outline.scale).max(1.0) + 2.0;
                    let covered = (outline.length * width).min(area);
                    (stroke.paint(), stroke.opacity().get(), covered)
                });
                for (paint, opacity, covered) in [fill, stroke].into_iter().flatten() {
                    let per_pixel = if matches!(paint, Paint::Color(_)) && opacity >= 1.0 {
                        OPAQUE_PAINT_WORK
                    } else {
                        1.0
                    };
                    self.work += covered * per_pixel + area * BOUNDS_WORK;
                    if let Paint::Pattern(pattern) = paint {
                        let (sx, sy) = path
                            .abs_transform()
                            .pre_concat(pattern.transform())
                            .get_scale();
                        let rect = pattern.rect();
                        let tile = f64::from(rect.width() * sx)
                            * self.scale_x
                            * f64::from(rect.height() * sy)
                            * self.scale_y;
                        self.work += tile * (1.0 + subtree_nodes(pattern.root()));
                        self.peak = self.peak.max(self.live + tile * 4.0);
                    }
                }
            }
            Node::Image(image) => {
                // resvg draws each image through a canvas-sized layer.
                self.work += self.canvas_pixels;
                let mut layer_bytes = self.canvas_pixels * 4.0;
                match image.kind() {
                    ImageKind::SVG(tree) => self.group(tree.root()),
                    ImageKind::JPEG(data)
                    | ImageKind::PNG(data)
                    | ImageKind::GIF(data)
                    | ImageKind::WEBP(data) => {
                        let pixels = raster_pixels(data).unwrap_or(0) as f64;
                        self.work += pixels;
                        layer_bytes += pixels * 4.0;
                    }
                }
                self.peak = self.peak.max(self.live + layer_bytes);
            }
            Node::Text(text) => self.group(text.flattened()),
        }
    }

    fn layer(&mut self, group: &Group) {
        let filtered = !group.filters().is_empty();
        let layer = match group.abs_layer_bounding_box() {
            Some(bounds) if filtered => self.filter_area(bounds.to_rect()),
            Some(bounds) => self.canvas_area(bounds.to_rect()),
            None => 0.0,
        };
        let primitives: usize = group
            .filters()
            .iter()
            .map(|filter| filter.nodes().len())
            .sum();
        self.work += layer * (LAYER_WORK + FILTER_WORK * primitives as f64);
        let mut extra_buffers = if filtered { 2.0 } else { 0.0 };
        if let Some(clip) = group.clip_path() {
            self.work += layer * (1.0 + subtree_nodes(clip.root()));
            extra_buffers += 1.0;
        }
        let mut mask = group.mask();
        while let Some(current) = mask {
            self.work += layer * (1.0 + subtree_nodes(current.root()));
            extra_buffers += 1.0;
            mask = current.mask();
        }
        let bytes = layer * 4.0;
        self.live += bytes;
        self.peak = self.peak.max(self.live + bytes * extra_buffers);
        self.group(group);
        self.live -= bytes;
    }

    /// The path's length in canvas pixels (curves by their control polygon,
    /// an upper bound) and its segment count.
    fn outline(&self, path: &usvg::Path) -> (Outline, f64) {
        let (sx, sy) = path.abs_transform().get_scale();
        let scale = (f64::from(sx) * f64::from(sy) * self.scale_x * self.scale_y).sqrt();
        let mut length = 0.0_f64;
        let mut segments = 0.0_f64;
        let mut start = None;
        let mut last: Option<Point> = None;
        let mut walk = |points: &[Point], last: &mut Option<Point>| {
            for &point in points {
                if let Some(previous) = *last {
                    length += f64::from(previous.distance(point));
                }
                *last = Some(point);
            }
        };
        for segment in path.data().segments() {
            segments += 1.0;
            match segment {
                PathSegment::MoveTo(point) => {
                    start = Some(point);
                    last = Some(point);
                }
                PathSegment::LineTo(point) => walk(&[point], &mut last),
                PathSegment::QuadTo(control, point) => walk(&[control, point], &mut last),
                PathSegment::CubicTo(first, second, point) => {
                    walk(&[first, second, point], &mut last)
                }
                PathSegment::Close => {
                    if let Some(start) = start {
                        walk(&[start], &mut last);
                    }
                }
            }
        }
        (
            Outline {
                length: length * scale,
                scale,
            },
            segments,
        )
    }

    /// Canvas pixels covered by `bounds` (absolute user units).
    fn canvas_area(&self, bounds: Rect) -> f64 {
        let left = bounds.left().max(self.canvas.left());
        let top = bounds.top().max(self.canvas.top());
        let right = bounds.right().min(self.canvas.right());
        let bottom = bounds.bottom().min(self.canvas.bottom());
        if right <= left || bottom <= top {
            return 0.0;
        }
        f64::from(right - left) * self.scale_x * f64::from(bottom - top) * self.scale_y
    }

    /// Filter regions may reach past the canvas: resvg clips them to five
    /// canvas widths and heights centered on it.
    fn filter_area(&self, bounds: Rect) -> f64 {
        let (width, height) = (self.canvas.width(), self.canvas.height());
        let left = bounds.left().max(-2.0 * width);
        let top = bounds.top().max(-2.0 * height);
        let right = bounds.right().min(3.0 * width);
        let bottom = bounds.bottom().min(3.0 * height);
        if right <= left || bottom <= top {
            return 0.0;
        }
        f64::from(right - left) * self.scale_x * f64::from(bottom - top) * self.scale_y
    }
}

struct Outline {
    /// Canvas pixels along the path.
    length: f64,
    /// Canvas pixels per user unit at the path.
    scale: f64,
}

/// Nodes under a clip path, mask or pattern root, each assumed to cover the
/// whole layer or tile it renders into.
fn subtree_nodes(group: &Group) -> f64 {
    group
        .children()
        .iter()
        .map(|node| {
            1.0 + match node {
                Node::Group(group) => subtree_nodes(group),
                Node::Text(text) => subtree_nodes(text.flattened()),
                Node::Path(_) | Node::Image(_) => 0.0,
            }
        })
        .sum()
}

#[cfg(test)]
mod tests;
