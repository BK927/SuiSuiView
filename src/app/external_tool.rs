//! Page tools of plugins: an upscaler redraws pages that are shown larger than
//! their source.
//!
//! The page appears with plain enlargement while the tool works and the tool's
//! picture takes its place when it is ready, on the WGPU paint path only
//! (`page_visual`). No built-in upscaler steps in while the tool is active; a
//! chosen built-in upscaler takes over only if the tool pauses. The pages on
//! screen go first, then those of the next turn, whatever the memory budget
//! says: a turned page must not change its look a moment later. Starting a
//! program costs more than a page, so the ones after them are prepared several
//! at a time as the budget allows, and only when few are left. A run starts
//! once the pages on screen have held still for a moment, and one that no
//! longer helps is ended. The program ends with its run: nothing stays loaded.
//! The plugin lists the scales its tool can make and every page asks for one of
//! them. No other upscaler touches the tool's picture.
//! Pictures live in memory with the book's session; nothing is kept on disk.

mod runner;
#[cfg(test)]
mod tests;

use super::background_job::{BackgroundJob, BackgroundJobError};
use super::gpu_paint::fit_mode_allows_display_upscale;
use super::{PageCacheKey, SuiSuiViewApp, ViewMode};
use crate::core::i18n::I18n;
use crate::core::plugin::manifest::LocalizedText;
use crate::core::plugin::page_tool::{PageTool, PageToolContribution, PageToolKind, ToolProgram};
use crate::core::plugin::runtime::{self, PluginRuntime};
use crate::core::source::PageId;
use crate::core::state::{AppSettings, FitMode, RendererMode, WgpuUpscaleMethod};
use crate::core::worker::{DecodeOptions, NavigationDirection, PagePixels, PreparedPage};
use crossbeam_channel::Receiver;
use lru::LruCache;
use runner::ToolRun;
pub(in crate::app) use runner::{ToolError, ToolImage};
use std::collections::{HashMap, HashSet};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};
use suisuiview_foundation::limits::MAX_DECODED_IMAGE_BYTES;

/// How long the pages on screen must stay the same before a run starts, so
/// flipping through a book starts none.
const QUIET: Duration = Duration::from_millis(200);
/// One run may take this long before it counts as hung.
const RUN_TIMEOUT: Duration = Duration::from_secs(120);
/// Pages handed over in one run. Small, so a page turn waits for little.
const MAX_RUN_PAGES: usize = 4;
/// The next run starts when fewer turns than this are ready ...
const READY_TURNS: usize = 2;
/// ... and looks this far for pages to fill it with.
const AHEAD_TURNS: usize = 5;
/// Failed runs in a row before the tool rests until it is turned on again.
const MAX_FAILURES: u32 = 3;
/// Pictures kept, besides the byte limit in `prune_tool_pictures`.
const MAX_PICTURES: usize = 12;
/// What enlarges a tool's picture further, and a page waiting for its picture
/// while the tool is active: nothing that redraws.
pub(in crate::app) const PLAIN_ENLARGEMENT: WgpuUpscaleMethod = WgpuUpscaleMethod::WgslBilinear;
/// How long the app waits for a run to end when it is closed.
const EXIT_WAIT: Duration = Duration::from_secs(2);
const WORK_DIR_NAME: &str = "external-tool";

/// A page's own pixels: the display target is not part of it, because only
/// pages decoded at their native size are handed over.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct ToolPageKey {
    page: PageId,
    decode: DecodeOptions,
}

impl From<PageCacheKey> for ToolPageKey {
    fn from(key: PageCacheKey) -> Self {
        Self {
            page: key.page_id,
            decode: key.decode,
        }
    }
}

struct ToolPicture {
    /// Size of the page it was made from.
    source_size: [usize; 2],
    scale: u32,
    image: ToolImage,
    /// Never the same for two pictures. The same page gets another picture when
    /// the tool, its arguments or the scale change, and the textures made from
    /// the earlier one must not stand in for it.
    serial: u64,
}

impl ToolPicture {
    fn new(source_size: [usize; 2], scale: u32, image: ToolImage) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self {
            source_size,
            scale,
            image,
            serial: NEXT.fetch_add(1, Ordering::Relaxed),
        }
    }
}

/// A page the tool can improve and the scale to ask for.
#[derive(Clone)]
struct ToolPage {
    key: ToolPageKey,
    page: Arc<PreparedPage>,
    scale: u32,
}

/// The most memory a page's picture can take.
fn picture_bytes(size: [usize; 2], bytes_per_pixel: usize, scale: u32) -> usize {
    size.map(|side| {
        side.saturating_mul(scale as usize)
            .saturating_add(runner::SIZE_SLACK)
    })
    .into_iter()
    .fold(bytes_per_pixel, usize::saturating_mul)
}

/// The pages on screen and those of the next turn are `certain`: without its
/// picture a turned page changes its look a moment later. The ones after them
/// count only as far as their pictures fit beside these. More would push each
/// other out of memory and be made again and again.
fn pages_that_fit(
    certain: Vec<ToolPage>,
    later: Vec<ToolPage>,
    budget: usize,
    mut bytes: impl FnMut(&ToolPage) -> usize,
) -> Vec<ToolPage> {
    let mut used: usize = certain.iter().map(&mut bytes).sum();
    let mut wanted = certain;
    wanted.extend(later.into_iter().take_while(|page| {
        used = used.saturating_add(bytes(page));
        used <= budget
    }));
    wanted.truncate(MAX_PICTURES);
    wanted
}

/// The tool's pictures of one open book.
pub(in crate::app) struct ToolPages {
    /// The tool that made them; another one starts over.
    made_by: Option<ToolChoice>,
    pictures: LruCache<ToolPageKey, ToolPicture>,
    /// The smallest scale the tool returned nothing usable for. The page is
    /// asked for a smaller one, if there is any, and never for this one again.
    refused: HashMap<ToolPageKey, u32>,
    /// Pages of a run that failed. One of them, or too many at once for this
    /// computer, may be the reason, so each gets a run of its own.
    alone: HashSet<ToolPageKey>,
    /// Pages without color, whose pictures take a quarter of the memory. Many
    /// black and white pages are saved in color.
    gray: HashMap<ToolPageKey, bool>,
}

impl ToolPages {
    fn forget_failures(&mut self) {
        self.refused.clear();
        self.alone.clear();
    }
}

impl Default for ToolPages {
    fn default() -> Self {
        Self {
            made_by: None,
            pictures: LruCache::new(NonZeroUsize::new(MAX_PICTURES).unwrap()),
            refused: HashMap::new(),
            alone: HashSet::new(),
            gray: HashMap::new(),
        }
    }
}

/// What is run, as set by the user.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ToolChoice {
    tool: PageTool,
    program: PathBuf,
}

struct FinishedRun {
    tool: ToolChoice,
    book: u64,
    scale: u32,
    /// The program was given one page only.
    single: bool,
    /// The pages whose pictures did not come early.
    pages: Vec<(ToolPageKey, [usize; 2])>,
    result: Result<Vec<Result<ToolImage, String>>, ToolError>,
}

/// Pictures that arrive while their run still works on other pages.
struct EarlyPictures {
    tool: ToolChoice,
    book: u64,
    pictures: Receiver<(ToolPageKey, ToolPicture)>,
}

#[derive(Default)]
pub(in crate::app) struct ExternalTool {
    job: BackgroundJob<FinishedRun>,
    early: Option<EarlyPictures>,
    /// Pages the run in progress still owes a picture.
    running: Vec<ToolPageKey>,
    /// Pages whose pictures are kept before all others, most important first.
    wanted: Vec<ToolPageKey>,
    /// How many of them, from the first, are kept whatever the budget.
    certain: usize,
    tool: Option<ToolChoice>,
    /// The pages on screen and since when they have been there.
    settled: Option<(Vec<usize>, Instant)>,
    failures: u32,
    /// Why the tool rests.
    paused: Option<ToolError>,
}

impl ExternalTool {
    pub(in crate::app) fn is_paused(&self) -> bool {
        self.paused.is_some()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::app) enum ToolStatus {
    /// The pages on screen need no enlargement, or the view shows true pixels.
    Idle,
    Working,
    Shown,
    Paused(ToolError),
}

/// The page tools of the plugins that are turned on, as of the last scan.
#[derive(Default)]
pub(in crate::app) struct PageTools {
    tools: Vec<PageTool>,
    seen: Weak<PluginRuntime>,
}

impl PageTools {
    pub(in crate::app) fn current() -> Self {
        let mut tools = Self::default();
        tools.refresh();
        tools
    }

    /// Cheap enough for every frame: a runtime is replaced, never changed.
    pub(in crate::app) fn refresh(&mut self) {
        // Tests set the list; the runtime belongs to the whole process.
        if cfg!(test) {
            return;
        }
        let Some(runtime) = runtime::current() else {
            return;
        };
        if self.seen.as_ptr() != Arc::as_ptr(&runtime) {
            self.tools = runtime.page_tools();
            self.seen = Arc::downgrade(&runtime);
        }
    }

    #[cfg(test)]
    pub(in crate::app) fn set(&mut self, tools: Vec<PageTool>) {
        self.tools = tools;
    }

    pub(in crate::app) fn iter(&self) -> impl Iterator<Item = &PageTool> {
        self.tools.iter()
    }
}

/// The upscaler the settings turn on, if its program is known.
pub(in crate::app) fn chosen_upscaler<'a>(
    settings: &AppSettings,
    tools: &'a PageTools,
) -> Option<(&'a PageTool, PathBuf)> {
    if settings.upscale_tool.is_empty() {
        return None;
    }
    let tool = tools.iter().find(|tool| {
        tool.tool.kind == PageToolKind::Upscale && tool.key() == settings.upscale_tool
    })?;
    Some((tool, tool_program(settings, tool)?))
}

pub(in crate::app) fn tool_program(settings: &AppSettings, tool: &PageTool) -> Option<PathBuf> {
    match &tool.program {
        ToolProgram::Bundled(program) => Some(program.clone()),
        ToolProgram::Installed(_) => {
            let path = settings.tool_programs.get(&tool.plugin_id)?.trim();
            (!path.is_empty()).then(|| PathBuf::from(path))
        }
    }
}

pub(in crate::app) fn tool_name(name: &LocalizedText, i18n: I18n) -> String {
    name.resolve(super::settings_plugins::plugin_locale(i18n))
        .to_owned()
}

impl SuiSuiViewApp {
    /// The tool only works where its picture can be painted: the WGPU path.
    fn active_upscale_tool(&self) -> Option<(&PageTool, PathBuf)> {
        (matches!(self.settings.renderer_mode, RendererMode::Wgpu) && self.can_paint_wgsl_effects())
            .then(|| chosen_upscaler(&self.settings, &self.page_tools))
            .flatten()
    }

    /// Manual zoom and original size show the page's true pixels, as they do
    /// for the built-in upscalers.
    fn view_allows_tool(&self) -> bool {
        fit_mode_allows_display_upscale(self.fit_mode) && !self.debug_compare.enabled
    }

    /// The tool starts afresh, for example after it was added or tested again.
    pub(in crate::app) fn restart_external_tool(&mut self) {
        self.external_tool = ExternalTool::default();
        self.session.tool_pages.forget_failures();
    }

    /// Ends a run before the app does: its folder holds the user's pages.
    pub(in crate::app) fn stop_tool_before_exit(&mut self) {
        self.external_tool.job.cancel_and_wait(EXIT_WAIT);
    }

    /// The picture to paint instead of the decoded page, and its serial.
    pub(in crate::app) fn tool_picture(
        &mut self,
        key: PageCacheKey,
        page: &PreparedPage,
        max_side: usize,
    ) -> Option<(ToolImage, u64)> {
        if self.session.tool_pages.pictures.is_empty()
            || self.adjustments.uncorrected
            || !self.view_allows_tool()
            || self.active_upscale_tool().is_none()
        {
            return None;
        }
        let picture = self.session.tool_pages.pictures.get(&key.into())?;
        let fits = max_side == 0 || picture.image.size.iter().all(|side| *side <= max_side);
        (fits && picture.source_size == page.image_size())
            .then(|| (picture.image.clone(), picture.serial))
    }

    /// Once per frame, after the viewer was painted: which pages are shown
    /// enlarged is known only then.
    pub(in crate::app) fn drive_external_tool(&mut self, ctx: &egui::Context) {
        let tool = self
            .active_upscale_tool()
            .map(|(tool, program)| ToolChoice {
                tool: tool.clone(),
                program,
            });
        let Some(tool) = tool else {
            if self.external_tool.tool.is_some() {
                self.restart_external_tool();
            }
            if !self.session.tool_pages.pictures.is_empty() {
                // Pictures stay as long as the pages do, so turning the tool
                // off and on compares at once. Whoever reads on without it
                // needs the memory more.
                let on_screen = self.visible_page_indices();
                match &self.external_tool.settled {
                    Some((pages, _)) if *pages != on_screen => {
                        self.session.tool_pages.pictures.clear();
                    }
                    Some(_) => {}
                    None => self.external_tool.settled = Some((on_screen, Instant::now())),
                }
            }
            return;
        };
        if self.external_tool.tool.as_ref() != Some(&tool) {
            self.external_tool = ExternalTool {
                tool: Some(tool.clone()),
                ..ExternalTool::default()
            };
        }
        if self.session.tool_pages.made_by.as_ref() != Some(&tool) {
            self.session.tool_pages = ToolPages {
                made_by: Some(tool.clone()),
                ..ToolPages::default()
            };
            // A new book comes here too. Its page ids are those of the last
            // one, so a run or a page that held still there would pass for its
            // own.
            self.external_tool.job.cancel();
            self.external_tool.running.clear();
            self.external_tool.settled = None;
        }
        if self.external_tool.paused.is_some() || !self.view_allows_tool() {
            return;
        }

        let on_screen = self.visible_page_indices();
        let visible = self.tool_candidates(&tool.tool.tool, &on_screen);
        let visible_count = visible.len().min(MAX_PICTURES);
        let ahead = self.next_turns_indices(AHEAD_TURNS);
        let (next, later) = ahead.split_at(self.next_turns_indices(1).len());
        let mut certain = visible;
        certain.extend(self.tool_candidates(&tool.tool.tool, next));
        let later = self.tool_candidates(&tool.tool.tool, later);
        let budget = self.tool_picture_budget();
        let ToolPages { gray, pictures, .. } = &mut self.session.tool_pages;
        self.external_tool.certain = certain.len();
        let wanted = pages_that_fit(certain, later, budget, |page| {
            let pixels = &page.page.pixels;
            let gray = *gray
                .entry(page.key)
                .or_insert_with(|| runner::is_gray(pixels));
            let bytes_per_pixel = if gray { 1 } else { pixels.bytes_per_pixel() };
            let asked = picture_bytes(page.page.image_size(), bytes_per_pixel, page.scale);
            // A picture made at a larger scale stays, and takes its own size.
            pictures
                .peek(&page.key)
                .map_or(asked, |held| asked.max(held.image.pixels.byte_len()))
        });
        self.external_tool.wanted = wanted.iter().map(|page| page.key).collect();
        if self.external_tool.job.pending() {
            let running = &self.external_tool.running;
            // With all its pictures here, the run is about to end by itself.
            let useful =
                running.is_empty() || wanted.iter().any(|page| running.contains(&page.key));
            if !useful {
                self.external_tool.job.cancel();
                self.external_tool.running.clear();
            }
            return;
        }
        // A run has one scale: that of the first page that needs a picture.
        let alone = &self.session.tool_pages.alone;
        let missing = |pages: &[ToolPage]| -> Vec<ToolPage> {
            let mut pages: Vec<_> = pages
                .iter()
                .filter(|page| self.tool_picture_is_missing(page))
                .cloned()
                .collect();
            if let Some(first) = pages.first().cloned() {
                if alone.contains(&first.key) {
                    return vec![first];
                }
                pages.retain(|page| page.scale == first.scale && !alone.contains(&page.key));
                pages.truncate(MAX_RUN_PAGES);
            }
            pages
        };
        let (visible, upcoming) = wanted.split_at(visible_count);
        let mut pages = missing(visible);
        if pages.is_empty() {
            // Not before the pages on screen are there to be judged.
            if !self.pages_are_decoded(&on_screen) {
                return;
            }
            let soon = self.next_turns_indices(READY_TURNS);
            let soon = self.tool_candidates(&tool.tool.tool, &soon);
            let few_are_left = upcoming.iter().any(|page| {
                self.tool_picture_is_missing(page) && soon.iter().any(|soon| soon.key == page.key)
            });
            if few_are_left {
                pages = missing(upcoming);
            }
        }
        if pages.is_empty() || !self.view_has_settled(ctx, on_screen) {
            return;
        }
        self.start_tool_run(ctx, tool, pages);
    }

    fn view_has_settled(&mut self, ctx: &egui::Context, on_screen: Vec<usize>) -> bool {
        if self.session.pending_page_turn.is_some() || self.session.transition.is_some() {
            self.external_tool.settled = None;
            return false;
        }
        let now = Instant::now();
        let since = match &self.external_tool.settled {
            Some((pages, since)) if *pages == on_screen => *since,
            _ => {
                self.external_tool.settled = Some((on_screen, now));
                now
            }
        };
        let remaining = QUIET.saturating_sub(now.duration_since(since));
        if !remaining.is_zero() {
            ctx.request_repaint_after(remaining);
        }
        remaining.is_zero()
    }

    fn pages_are_decoded(&self, indices: &[usize]) -> bool {
        indices.iter().all(|index| {
            self.page_key_at(*index, self.session.target_long_edge)
                .and_then(|key| self.final_quality_page_key(key))
                .is_some()
        })
    }

    /// The pages of the next `turns` page turns, nearest first. In the vertical
    /// strip a turn is the next page to be scrolled in.
    fn next_turns_indices(&self, turns: usize) -> Vec<usize> {
        if self.view_mode == ViewMode::VerticalStrip {
            return self.next_strip_indices(turns);
        }
        let mut turn = self.upcoming_turn_indices();
        let mut indices = turn.clone();
        for _ in 1..turns {
            let next = turn.first().and_then(|page| {
                self.page_turn_target_from(*page, self.session.last_nav_direction)
            });
            let Some(next) = next else {
                break;
            };
            turn = self.spread_indices_for(next);
            for index in &turn {
                if !indices.contains(index) {
                    indices.push(*index);
                }
            }
        }
        indices
    }

    fn next_strip_indices(&self, pages: usize) -> Vec<usize> {
        let shown = &self.session.strip_visible_indices;
        let (Some(source), Some(first), Some(last)) = (
            self.session
                .source
                .as_ref()
                .filter(|_| self.settings.prefetch_enabled),
            shown.iter().min(),
            shown.iter().max(),
        ) else {
            return Vec::new();
        };
        match self.strip_last_scroll_dir {
            NavigationDirection::Forward => (last + 1..source.page_count()).take(pages).collect(),
            NavigationDirection::Backward => (0..*first).rev().take(pages).collect(),
        }
    }

    /// Pages among `indices` the tool can improve: decoded at their own size
    /// and shown clearly larger than that.
    fn tool_candidates(&self, tool: &PageToolContribution, indices: &[usize]) -> Vec<ToolPage> {
        let Some(shown) = self.shown_extent() else {
            return Vec::new();
        };
        let max_side = self.egui_ctx.input(|input| input.max_texture_side);
        let min_scale = self.settings.fixed_2x_sr_min_scale();
        indices
            .iter()
            .filter_map(|index| {
                let key = self.page_key_at(*index, self.session.target_long_edge)?;
                let key = self.final_quality_page_key(key)?;
                let page = self.session.decoded_pages.peek(&key)?;
                let size = page.image_size();
                let native = size == [page.original_width, page.original_height];
                let needed = shown.scale_of(size);
                if !native || page.is_animated || needed < min_scale {
                    return None;
                }
                let key = ToolPageKey::from(key);
                let refused = self.session.tool_pages.refused.get(&key);
                let scale = tool.scale_for(needed, |scale| {
                    let fits = |side: &usize| side.saturating_mul(scale as usize) <= max_side;
                    refused.is_none_or(|refused| scale < *refused)
                        && (max_side == 0 || size.iter().all(fits))
                        && picture_bytes(size, page.pixels.bytes_per_pixel(), scale)
                            <= MAX_DECODED_IMAGE_BYTES
                })?;
                Some(ToolPage {
                    key,
                    page: page.clone(),
                    scale,
                })
            })
            .collect()
    }

    /// The size the pages on screen are drawn at, from the last paint. The
    /// decode target cannot tell: it follows the window, not the page.
    fn shown_extent(&self) -> Option<ShownExtent> {
        if self.view_mode == ViewMode::VerticalStrip {
            // The strip draws every page as wide as its column, whatever the
            // page's own width. Across the column lies the height of a page
            // turned on its side.
            let column = self.strip_column_width(self.last_viewer_size_points?);
            return Some(ShownExtent {
                by_width: !self.pages_lie_sideways(),
                pixels: column * self.egui_ctx.pixels_per_point(),
            });
        }
        let zoom = self.shown_zoom()?;
        let page = self.page_metrics_at(*self.visible_page_indices().first()?)?;
        let by_width = self.fit_mode == FitMode::FitWidth;
        Some(ShownExtent {
            by_width,
            pixels: zoom * if by_width { page.width } else { page.height },
        })
    }

    /// The scale of the picture there is for this page.
    fn tool_picture_scale(&self, page: &ToolPage) -> Option<u32> {
        let picture = self.session.tool_pages.pictures.peek(&page.key)?;
        (picture.source_size == page.page.image_size()).then_some(picture.scale)
    }

    fn tool_picture_is_missing(&self, page: &ToolPage) -> bool {
        self.tool_picture_scale(page)
            .is_none_or(|scale| scale < page.scale)
    }

    fn start_tool_run(&mut self, ctx: &egui::Context, tool: ToolChoice, pages: Vec<ToolPage>) {
        let Some(scale) = pages.first().map(|page| page.scale) else {
            return;
        };
        let book = self.gpu_paint_book_key();
        self.external_tool.running = pages.iter().map(|page| page.key).collect();
        let (early, pictures) = crossbeam_channel::unbounded();
        self.external_tool.early = Some(EarlyPictures {
            tool: tool.clone(),
            book,
            pictures,
        });
        let repaint = ctx.clone();
        self.external_tool
            .job
            .request_cancellable(ctx, move |cancellation| {
                let images: Vec<_> = pages
                    .iter()
                    .map(|page| ToolImage {
                        pixels: page.page.pixels.clone(),
                        size: page.page.image_size(),
                    })
                    .collect();
                let mut came = vec![false; pages.len()];
                let mut take = |index: usize, image| {
                    let page = &pages[index];
                    let picture = ToolPicture::new(page.page.image_size(), scale, image);
                    came[index] = true;
                    // Nobody listens any more once the book or the tool changed.
                    let _ = early.send((page.key, picture));
                    repaint.request_repaint();
                };
                let result = work_root().map_err(ToolError::Files).and_then(|root| {
                    ToolRun {
                        tool: &tool.tool.tool,
                        program: &tool.program,
                        scale,
                        work_root: &root,
                        timeout: RUN_TIMEOUT,
                    }
                    .run(
                        &images,
                        &|| cancellation.cancelled(),
                        Some(&mut take),
                    )
                });
                FinishedRun {
                    single: pages.len() == 1,
                    pages: pages
                        .iter()
                        .zip(came)
                        .filter(|(_, came)| !came)
                        .map(|(page, _)| (page.key, page.page.image_size()))
                        .collect(),
                    tool,
                    book,
                    scale,
                    result,
                }
            });
    }

    /// Once per frame, before the viewer is painted: the frame a finished run
    /// asked for must already show its pictures, as no other may follow.
    pub(in crate::app) fn collect_tool_run(&mut self) {
        // The end is asked for first: all pictures sent before it are here then.
        let finished = self.external_tool.job.poll_detailed();
        self.collect_early_pictures();
        let Some(finished) = finished else {
            return;
        };
        self.external_tool.running.clear();
        let run = match finished {
            Ok(run) => run,
            Err(BackgroundJobError::Start(error)) => {
                return self.rest_tool(ToolError::Start(error))
            }
            Err(error @ BackgroundJobError::Stopped) => {
                return self.rest_tool(ToolError::Start(error.to_string()))
            }
        };
        // Page ids start from 0 in every book, so a late answer must not land
        // in the next one.
        if self.external_tool.tool.as_ref() != Some(&run.tool)
            || self.gpu_paint_book_key() != run.book
        {
            return;
        }
        self.promote_wanted_pictures();
        let pages = &mut self.session.tool_pages;
        let single = run.single;
        match run.result {
            Ok(images) => {
                self.external_tool.failures = 0;
                for ((key, source_size), image) in run.pages.into_iter().zip(images) {
                    match image {
                        Ok(image) => {
                            let picture = ToolPicture::new(source_size, run.scale, image);
                            pages.pictures.put(key, picture);
                        }
                        Err(_) if single => {
                            pages.refused.insert(key, run.scale);
                        }
                        // A program that gave up on one page made none of
                        // those after it.
                        Err(_) => {
                            pages.alone.insert(key);
                        }
                    }
                }
                self.prune_tool_pictures();
            }
            Err(ToolError::Cancelled) => {}
            Err(error @ (ToolError::Start(_) | ToolError::Files(_))) => self.rest_tool(error),
            Err(ToolError::TimedOut | ToolError::NoPicture(_)) if !single => {
                pages.alone.extend(run.pages.into_iter().map(|(key, _)| key));
            }
            Err(error @ (ToolError::TimedOut | ToolError::NoPicture(_))) => {
                // One page the tool cannot read must not cost the whole book,
                // but a tool that fails on every page must stop trying.
                pages
                    .refused
                    .extend(run.pages.into_iter().map(|(key, _)| (key, run.scale)));
                self.external_tool.failures += 1;
                if self.external_tool.failures >= MAX_FAILURES {
                    self.rest_tool(error);
                }
            }
        }
    }

    fn collect_early_pictures(&mut self) {
        let Some(early) = &self.external_tool.early else {
            return;
        };
        if self.external_tool.tool.as_ref() != Some(&early.tool)
            || self.gpu_paint_book_key() != early.book
        {
            self.external_tool.early = None;
            return;
        }
        let came: Vec<_> = early.pictures.try_iter().collect();
        if came.is_empty() {
            return;
        }
        self.external_tool.failures = 0;
        self.promote_wanted_pictures();
        for (key, picture) in came {
            self.external_tool.running.retain(|page| *page != key);
            self.session.tool_pages.pictures.put(key, picture);
        }
        self.prune_tool_pictures();
    }

    fn rest_tool(&mut self, error: ToolError) {
        let i18n = self.i18n();
        let name = chosen_upscaler(&self.settings, &self.page_tools)
            .map_or_else(String::new, |(tool, _)| tool_name(&tool.name, i18n));
        self.notify(i18n.with_vars(
            "status.tool.paused",
            &[("tool", name), ("reason", tool_error_text(&error, i18n))],
        ));
        self.external_tool.paused = Some(error);
    }

    /// Pictures take at most half of the page cache's budget, apart from those
    /// of the pages on screen and the next turn.
    fn tool_picture_budget(&self) -> usize {
        self.cpu_cache_budget_bytes() / 2
    }

    /// Makes the pictures nobody waits for the first to go.
    fn promote_wanted_pictures(&mut self) {
        for key in self.external_tool.wanted.iter().rev() {
            self.session.tool_pages.pictures.promote(key);
        }
    }

    /// Keeps the budget, but the pages on screen and those of the next turn
    /// always keep theirs.
    fn prune_tool_pictures(&mut self) {
        self.promote_wanted_pictures();
        let budget = self.tool_picture_budget();
        let on_screen = self.visible_page_indices().len();
        let pictures = &mut self.session.tool_pages.pictures;
        let certain = self.external_tool.wanted.iter();
        let certain = certain
            .take(self.external_tool.certain)
            .filter(|key| pictures.contains(key))
            .count();
        let keep = certain.max(on_screen).max(1);
        let mut bytes: usize = pictures
            .iter()
            .map(|(_, picture)| picture.image.pixels.byte_len())
            .sum();
        while bytes > budget && pictures.len() > keep {
            let Some((_, picture)) = pictures.pop_lru() else {
                break;
            };
            bytes = bytes.saturating_sub(picture.image.pixels.byte_len());
        }
    }

    /// What the scale menu says about the pages on screen.
    pub(in crate::app) fn tool_status(&self) -> ToolStatus {
        if let Some(error) = &self.external_tool.paused {
            return ToolStatus::Paused(error.clone());
        }
        let Some((tool, _)) = self.active_upscale_tool() else {
            return ToolStatus::Idle;
        };
        if !self.view_allows_tool() {
            return ToolStatus::Idle;
        }
        // A picture of a smaller scale is the tool's work too.
        let visible = self.tool_candidates(&tool.tool, &self.visible_page_indices());
        let has_picture = |page: &ToolPage| self.tool_picture_scale(page).is_some();
        let missing = !visible.iter().all(has_picture);
        let shown = visible.iter().any(has_picture);
        match (missing, shown) {
            (true, _) => ToolStatus::Working,
            (false, true) => ToolStatus::Shown,
            (false, false) => ToolStatus::Idle,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct ShownExtent {
    by_width: bool,
    pixels: f32,
}

impl ShownExtent {
    fn scale_of(self, size: [usize; 2]) -> f32 {
        self.pixels / size[usize::from(!self.by_width)].max(1) as f32
    }
}

fn work_root() -> Result<PathBuf, String> {
    if cfg!(test) {
        // Tests must not touch the user's cache folder.
        return Ok(std::env::temp_dir().join("suisuiview-tool-tests"));
    }
    let dirs = crate::core::profile::dirs().map_err(|error| error.to_string())?;
    Ok(dirs
        .map(|dirs| dirs.cache)
        .unwrap_or_else(|| std::env::temp_dir().join("SuiSuiView"))
        .join(WORK_DIR_NAME))
}

/// Pages a crash left on disk go even when no tool runs again.
pub(in crate::app) fn remove_leftovers() {
    if let Ok(root) = work_root() {
        runner::remove_stale_runs(&root, std::time::SystemTime::now());
    }
}

pub(in crate::app) fn tool_error_text(error: &ToolError, i18n: I18n) -> String {
    let with_error = |key: &str, error: &String| i18n.with_vars(key, &[("error", error.clone())]);
    match error {
        ToolError::Cancelled => i18n.text("tool.error.cancelled"),
        ToolError::TimedOut => i18n.text("tool.error.timed_out"),
        ToolError::Start(error) => with_error("tool.error.start", error),
        ToolError::Files(error) => with_error("tool.error.files", error),
        ToolError::NoPicture(error) => with_error("tool.error.no_picture", error),
    }
}

/// The time or the problem for each scale of a tool.
pub(in crate::app) type TestResults = Vec<(u32, Result<u64, ToolError>)>;

/// Runs every scale on its own, as pages would be, on a generated picture.
/// Blocks, so it belongs on a background thread.
pub(in crate::app) fn test_tool(
    tool: &PageToolContribution,
    program: &Path,
    cancelled: &dyn Fn() -> bool,
) -> TestResults {
    let page = test_page();
    let mut results = Vec::new();
    for scale in &tool.scales {
        let started = Instant::now();
        let result = work_root().map_err(ToolError::Files).and_then(|root| {
            ToolRun {
                tool,
                program,
                scale: *scale,
                work_root: &root,
                timeout: RUN_TIMEOUT,
            }
            .run(std::slice::from_ref(&page), cancelled, None)
        });
        let result = match result.map(|mut pages| pages.pop()) {
            Ok(Some(Ok(_))) => Ok(started.elapsed().as_millis() as u64),
            Ok(Some(Err(error))) => Err(ToolError::NoPicture(error)),
            Ok(None) => Err(ToolError::NoPicture(String::new())),
            Err(error) => Err(error),
        };
        // The other scales would only repeat it, or nobody waits for them.
        let hopeless = matches!(
            result,
            Err(ToolError::Start(_) | ToolError::Files(_) | ToolError::Cancelled)
        );
        results.push((*scale, result));
        if hopeless {
            break;
        }
    }
    results
}

/// A small gray page with lines and a gradient; no page of the user's.
fn test_page() -> ToolImage {
    let size = [256, 384];
    let pixels = (0..size[1])
        .flat_map(|y| {
            (0..size[0]).map(move |x| {
                if (x + y) % 32 < 3 {
                    0
                } else {
                    (x / 2 + 127) as u8
                }
            })
        })
        .collect();
    ToolImage {
        pixels: PagePixels::Luma(Arc::new(pixels)),
        size,
    }
}
