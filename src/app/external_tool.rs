//! Connected upscalers: an image tool the user installed redraws pages that
//! are shown larger than their source.
//!
//! The page appears as always and the tool's picture takes its place when it
//! is ready, on the WGPU paint path only (`page_visual`). The pages on screen
//! go first, then the next two turns. A run starts once the pages on screen
//! have held still for a moment, and one that no longer helps is ended.
//! Pictures live in memory with the book's session; nothing is kept on disk.

pub(in crate::app) mod connection_file;
mod runner;
#[cfg(test)]
mod tests;

use super::background_job::{BackgroundJob, BackgroundJobError};
use super::gpu_paint::fit_mode_allows_display_upscale;
use super::{PageCacheKey, SuiSuiViewApp, ViewMode};
use crate::core::i18n::I18n;
use crate::core::source::PageId;
use crate::core::state::{AppSettings, FitMode, RendererMode, ToolConnection, ToolKind};
use crate::core::worker::{DecodeOptions, PagePixels, PreparedPage};
use lru::LruCache;
use runner::ToolRun;
pub(in crate::app) use runner::{ToolError, ToolImage};
use std::collections::HashSet;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// How long the pages on screen must stay the same before a run starts, so
/// flipping through a book starts none.
const QUIET: Duration = Duration::from_millis(200);
/// One run may take this long before it counts as hung.
const RUN_TIMEOUT: Duration = Duration::from_secs(120);
/// Pages handed over in one run. Small, so a page turn waits for little.
const MAX_RUN_PAGES: usize = 4;
/// Failed runs in a row before the tool rests until it is turned on again.
const MAX_FAILURES: u32 = 3;
/// Pictures kept, besides the byte limit in `prune_tool_pictures`.
const MAX_PICTURES: usize = 12;
/// The enlargement a page must leave room for within the texture limit.
const EXPECTED_SCALE: usize = 2;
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
    image: ToolImage,
}

/// The tool's pictures of one open book.
pub(in crate::app) struct ToolPages {
    /// The tool that made them; another one starts over.
    made_by: Option<ToolChoice>,
    pictures: LruCache<ToolPageKey, ToolPicture>,
    /// Pages the tool returned nothing usable for; they are not asked again.
    refused: HashSet<ToolPageKey>,
}

impl Default for ToolPages {
    fn default() -> Self {
        Self {
            made_by: None,
            pictures: LruCache::new(NonZeroUsize::new(MAX_PICTURES).unwrap()),
            refused: HashSet::new(),
        }
    }
}

/// What is run, as set by the user.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ToolChoice {
    connection: ToolConnection,
    program: PathBuf,
}

struct FinishedRun {
    tool: ToolChoice,
    book: u64,
    pages: Vec<(ToolPageKey, [usize; 2])>,
    result: Result<Vec<Result<ToolImage, String>>, ToolError>,
}

#[derive(Default)]
pub(in crate::app) struct ExternalTool {
    job: BackgroundJob<FinishedRun>,
    /// Pages of the run in progress.
    running: Vec<ToolPageKey>,
    tool: Option<ToolChoice>,
    /// The pages on screen and since when they have been there.
    settled: Option<(Vec<usize>, Instant)>,
    failures: u32,
    /// Why the tool rests.
    paused: Option<ToolError>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::app) enum ToolStatus {
    /// The pages on screen need no enlargement, or the view shows true pixels.
    Idle,
    Working,
    Shown,
    Paused(ToolError),
}

/// The upscaler the settings turn on, if its program was chosen.
pub(in crate::app) fn chosen_upscaler(
    settings: &AppSettings,
) -> Option<(&ToolConnection, PathBuf)> {
    let connection = settings
        .tool_connections
        .get(&settings.upscale_tool)
        .filter(|tool| tool.kind == ToolKind::Upscale)?;
    Some((connection, tool_program(settings, &connection.id)?))
}

pub(in crate::app) fn tool_program(settings: &AppSettings, id: &str) -> Option<PathBuf> {
    let path = settings.tool_programs.get(id)?.trim();
    (!path.is_empty()).then(|| PathBuf::from(path))
}

impl SuiSuiViewApp {
    /// The tool only works where its picture can be painted: the WGPU path.
    fn active_upscale_tool(&self) -> Option<(&ToolConnection, PathBuf)> {
        (matches!(self.settings.renderer_mode, RendererMode::Wgpu) && self.can_paint_wgsl_effects())
            .then(|| chosen_upscaler(&self.settings))
            .flatten()
    }

    /// Manual zoom and original size show the page's true pixels, as they do
    /// for the built-in upscalers.
    fn view_allows_tool(&self) -> bool {
        fit_mode_allows_display_upscale(self.fit_mode) && !self.debug_compare.enabled
    }

    /// The picture to paint instead of the decoded page.
    pub(in crate::app) fn tool_picture(
        &mut self,
        key: PageCacheKey,
        page: &PreparedPage,
        max_side: usize,
    ) -> Option<ToolImage> {
        if self.session.tool_pages.pictures.is_empty()
            || self.adjustments.uncorrected
            || !self.view_allows_tool()
            || self.active_upscale_tool().is_none()
        {
            return None;
        }
        let picture = self.session.tool_pages.pictures.get(&key.into())?;
        let fits = max_side == 0 || picture.image.size.iter().all(|side| *side <= max_side);
        (fits && picture.source_size == page.image_size()).then(|| picture.image.clone())
    }

    /// Once per frame, after the viewer was painted: which pages are shown
    /// enlarged is known only then.
    pub(in crate::app) fn drive_external_tool(&mut self, ctx: &egui::Context) {
        let tool = self
            .active_upscale_tool()
            .map(|(connection, program)| ToolChoice {
                connection: connection.clone(),
                program,
            });
        let Some(tool) = tool else {
            if self.external_tool.tool.is_some() {
                // Pictures stay with the book, so turning the tool off and on
                // compares at once.
                self.external_tool = ExternalTool::default();
                self.session.tool_pages.refused.clear();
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
        }
        if self.external_tool.paused.is_some() || !self.view_allows_tool() {
            return;
        }

        let on_screen = self.visible_page_indices();
        let visible = self.tool_candidates(&on_screen);
        let upcoming = self.tool_candidates(&self.next_turns_indices());
        if self.external_tool.job.pending() {
            let useful = self.external_tool.running.iter().any(|key| {
                visible
                    .iter()
                    .chain(&upcoming)
                    .any(|(wanted, _)| wanted == key)
            });
            if !useful {
                self.external_tool.job.cancel();
                self.external_tool.running.clear();
            }
            return;
        }
        let missing = |pages: Vec<(ToolPageKey, Arc<PreparedPage>)>| -> Vec<_> {
            pages
                .into_iter()
                .filter(|(key, page)| self.tool_page_is_missing(*key, page))
                .take(MAX_RUN_PAGES)
                .collect()
        };
        let mut pages = missing(visible);
        if pages.is_empty() {
            // Not before the pages on screen are there to be judged.
            if !self.pages_are_decoded(&on_screen) {
                return;
            }
            pages = missing(upcoming);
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

    /// The next turn's pages and those of the turn after it.
    fn next_turns_indices(&self) -> Vec<usize> {
        let mut indices = self.upcoming_turn_indices();
        let after = indices
            .first()
            .and_then(|page| self.page_turn_target_from(*page, self.session.last_nav_direction));
        for index in after.map_or_else(Vec::new, |page| self.spread_indices_for(page)) {
            if !indices.contains(&index) {
                indices.push(index);
            }
        }
        indices
    }

    /// Pages among `indices` the tool can improve: decoded at their own size
    /// and shown clearly larger than that.
    fn tool_candidates(&self, indices: &[usize]) -> Vec<(ToolPageKey, Arc<PreparedPage>)> {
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
                let fits = max_side == 0
                    || size
                        .iter()
                        .all(|side| side.saturating_mul(EXPECTED_SCALE) <= max_side);
                (native && fits && !page.is_animated && shown.scale_of(size) >= min_scale)
                    .then(|| (key.into(), page.clone()))
            })
            .collect()
    }

    /// The size the pages on screen are drawn at, from the last paint. The
    /// decode target cannot tell: it follows the window, not the page.
    fn shown_extent(&self) -> Option<ShownExtent> {
        let zoom = self.shown_zoom()?;
        let page = self.page_metrics_at(*self.visible_page_indices().first()?)?;
        let by_width =
            self.view_mode == ViewMode::VerticalStrip || self.fit_mode == FitMode::FitWidth;
        Some(ShownExtent {
            by_width,
            pixels: zoom * if by_width { page.width } else { page.height },
        })
    }

    fn tool_page_is_missing(&self, key: ToolPageKey, page: &PreparedPage) -> bool {
        let pages = &self.session.tool_pages;
        !pages.refused.contains(&key)
            && pages
                .pictures
                .peek(&key)
                .is_none_or(|picture| picture.source_size != page.image_size())
    }

    fn start_tool_run(
        &mut self,
        ctx: &egui::Context,
        tool: ToolChoice,
        pages: Vec<(ToolPageKey, Arc<PreparedPage>)>,
    ) {
        let book = self.gpu_paint_book_key();
        self.external_tool.running = pages.iter().map(|(key, _)| *key).collect();
        self.external_tool
            .job
            .request_cancellable(ctx, move |cancellation| {
                let images: Vec<_> = pages
                    .iter()
                    .map(|(_, page)| ToolImage {
                        pixels: page.pixels.clone(),
                        size: page.image_size(),
                    })
                    .collect();
                let result = work_root().map_err(ToolError::Files).and_then(|root| {
                    ToolRun {
                        connection: &tool.connection,
                        program: &tool.program,
                        work_root: &root,
                        timeout: RUN_TIMEOUT,
                    }
                    .run(&images, &|| cancellation.cancelled())
                });
                FinishedRun {
                    pages: pages
                        .iter()
                        .map(|(key, page)| (*key, page.image_size()))
                        .collect(),
                    tool,
                    book,
                    result,
                }
            });
    }

    /// Once per frame, before the viewer is painted: the frame a finished run
    /// asked for must already show its pictures, as no other may follow.
    pub(in crate::app) fn collect_tool_run(&mut self) {
        let Some(finished) = self.external_tool.job.poll_detailed() else {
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
        let pages = &mut self.session.tool_pages;
        match run.result {
            Ok(images) => {
                self.external_tool.failures = 0;
                for ((key, source_size), image) in run.pages.into_iter().zip(images) {
                    match image {
                        Ok(image) => {
                            pages.pictures.put(key, ToolPicture { source_size, image });
                        }
                        Err(_) => {
                            pages.refused.insert(key);
                        }
                    }
                }
                self.prune_tool_pictures();
            }
            Err(ToolError::Cancelled) => {}
            Err(error @ (ToolError::Start(_) | ToolError::Files(_))) => self.rest_tool(error),
            Err(error @ (ToolError::TimedOut | ToolError::NoPicture(_))) => {
                // One page the tool cannot read must not cost the whole book,
                // but a tool that fails on every page must stop trying.
                pages
                    .refused
                    .extend(run.pages.into_iter().map(|(key, _)| key));
                self.external_tool.failures += 1;
                if self.external_tool.failures >= MAX_FAILURES {
                    self.rest_tool(error);
                }
            }
        }
    }

    fn rest_tool(&mut self, error: ToolError) {
        let i18n = self.i18n();
        let name = chosen_upscaler(&self.settings)
            .map_or_else(String::new, |(connection, _)| connection.name.clone());
        self.notify(i18n.with_vars(
            "status.tool.paused",
            &[("tool", name), ("reason", tool_error_text(&error, i18n))],
        ));
        self.external_tool.paused = Some(error);
    }

    /// Pictures take at most half of the page cache's budget, but the pages on
    /// screen always keep theirs.
    fn prune_tool_pictures(&mut self) {
        let budget = self.cpu_cache_budget_bytes() / 2;
        let keep = self.visible_page_indices().len().max(1);
        let pictures = &mut self.session.tool_pages.pictures;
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
        if self.active_upscale_tool().is_none() || !self.view_allows_tool() {
            return ToolStatus::Idle;
        }
        let visible = self.tool_candidates(&self.visible_page_indices());
        let missing = visible
            .iter()
            .any(|(key, page)| self.tool_page_is_missing(*key, page));
        let shown = visible
            .iter()
            .any(|(key, _)| self.session.tool_pages.pictures.contains(key));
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

/// The settings screen's trial run, on a generated picture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::app) enum TrialState {
    Running,
    Worked { millis: u64, scale_pct: u32 },
    Failed(ToolError),
}

static TRIAL: Mutex<Option<(ToolChoice, TrialState)>> = Mutex::new(None);

/// The last trial of exactly this command.
pub(in crate::app) fn trial_state(
    connection: &ToolConnection,
    program: &Path,
) -> Option<TrialState> {
    TRIAL
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .filter(|(tried, _)| tried.connection == *connection && tried.program == program)
        .map(|(_, state)| state.clone())
}

pub(in crate::app) fn start_trial(
    ctx: &egui::Context,
    connection: ToolConnection,
    program: PathBuf,
) {
    let set = |tool: ToolChoice, state| {
        *TRIAL.lock().unwrap_or_else(PoisonError::into_inner) = Some((tool, state));
    };
    let tool = ToolChoice {
        connection,
        program,
    };
    set(tool.clone(), TrialState::Running);
    let (ctx, tried) = (ctx.clone(), tool.clone());
    let started = std::thread::Builder::new()
        .name("suisuiview-tool-trial".to_owned())
        .spawn(move || {
            let state = trial(&tool.connection, &tool.program);
            set(tool, state);
            ctx.request_repaint();
        });
    if let Err(error) = started {
        set(
            tried,
            TrialState::Failed(ToolError::Start(error.to_string())),
        );
    }
}

fn trial(connection: &ToolConnection, program: &Path) -> TrialState {
    let started = Instant::now();
    let page = trial_page();
    let result = work_root().map_err(ToolError::Files).and_then(|root| {
        ToolRun {
            connection,
            program,
            work_root: &root,
            timeout: RUN_TIMEOUT,
        }
        .run(std::slice::from_ref(&page), &|| false)
    });
    match result.map(|mut pages| pages.pop()) {
        Ok(Some(Ok(image))) => TrialState::Worked {
            millis: started.elapsed().as_millis() as u64,
            scale_pct: (image.size[0] * 100 / page.size[0]) as u32,
        },
        Ok(Some(Err(error))) => TrialState::Failed(ToolError::NoPicture(error)),
        Ok(None) => TrialState::Failed(ToolError::NoPicture(String::new())),
        Err(error) => TrialState::Failed(error),
    }
}

/// A small gray page with lines and a gradient; no page of the user's.
fn trial_page() -> ToolImage {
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
