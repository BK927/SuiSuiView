//! One run of a connected tool: pages out as PNG files, the program, its
//! pictures back in. Runs on a worker thread; nothing here touches the UI.
//!
//! The pages exist as files only while the program runs. The folder is removed
//! when the run ends, and folders a crash left behind go with a later run.

use crate::core::plugin::page_tool::PageToolContribution;
use crate::core::plugin::transport::{launch_contained, ProcessLimits};
use crate::core::worker::PagePixels;
use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{ExtendedColorType, ImageEncoder};
use std::borrow::Cow;
use std::fs;
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};
use suisuiview_foundation::limits::{MAX_DECODED_IMAGE_BYTES, MAX_DECODE_DIMENSION};

const MISSING: &str = "no picture came back";
const RUN_PREFIX: &str = "run-";
/// No run lasts this long, so an older folder belongs to a process that died.
const STALE_AFTER: Duration = Duration::from_secs(10 * 60);
const POLL_INTERVAL: Duration = Duration::from_millis(10);
/// How long the removal of a run's folder is tried.
const REMOVE_TIMEOUT: Duration = Duration::from_secs(3);
/// How much of the program's output is kept for an error message.
const OUTPUT_TAIL_BYTES: usize = 4096;
/// Tools round a side their own way, by a pixel or two.
pub(super) const SIZE_SLACK: usize = 2;

#[derive(Clone)]
pub(in crate::app) struct ToolImage {
    pub(in crate::app) pixels: PagePixels,
    pub(in crate::app) size: [usize; 2],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::app) enum ToolError {
    Cancelled,
    TimedOut,
    /// The program could not be started.
    Start(String),
    /// The pages could not be handed over.
    Files(String),
    /// The program ended without a usable picture. Its last line of output, or
    /// what was wrong with its picture.
    NoPicture(String),
}

pub(in crate::app) struct ToolRun<'a> {
    pub(in crate::app) tool: &'a PageToolContribution,
    pub(in crate::app) program: &'a Path,
    /// One of the tool's scales, for all pages of the run.
    pub(in crate::app) scale: u32,
    /// Folder the run's own folder is made in.
    pub(in crate::app) work_root: &'a Path,
    pub(in crate::app) timeout: Duration,
}

impl ToolRun<'_> {
    /// One result per page, in order. `Err` for a page means the program ran
    /// but this page came back missing or unusable.
    pub(in crate::app) fn run(
        &self,
        pages: &[ToolImage],
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Vec<Result<ToolImage, String>>, ToolError> {
        remove_stale_runs(self.work_root, SystemTime::now());
        let files = |error: std::io::Error| ToolError::Files(error.to_string());
        let folder = RunFolder::create(self.work_root).map_err(files)?;
        let input = folder.0.join("in");
        let output = folder.0.join("out");
        fs::create_dir(&input).map_err(files)?;
        fs::create_dir(&output).map_err(files)?;
        for (index, page) in pages.iter().enumerate() {
            if cancelled() {
                return Err(ToolError::Cancelled);
            }
            write_page(&input.join(format!("{}.png", page_stem(index))), page)
                .map_err(ToolError::Files)?;
        }

        let last_line = self.run_program(&folder.0, &input, &output, cancelled)?;
        let results: Vec<_> = pages
            .iter()
            .enumerate()
            .map(|(index, page)| read_page(&output, &page_stem(index), page, self.scale))
            .collect();
        if results.iter().all(Result::is_err) {
            // What is wrong with a picture says more than the program's last
            // words, which are often only its progress.
            let wrong = results
                .into_iter()
                .filter_map(Result::err)
                .find(|error| error != MISSING);
            let reason = wrong.or(last_line).unwrap_or_else(|| MISSING.to_owned());
            return Err(ToolError::NoPicture(reason));
        }
        Ok(results)
    }

    /// Runs the program to its end and returns its last line of output.
    fn run_program(
        &self,
        folder: &Path,
        input: &Path,
        output: &Path,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Option<String>, ToolError> {
        let mut command = Command::new(self.program);
        command
            .args(self.tool.arguments(input, output, self.scale))
            .current_dir(folder)
            .stderr(Stdio::piped());
        let launched = launch_contained(&mut command, ProcessLimits::default())
            .map_err(|error| ToolError::Start(error.to_string()))?;
        drop(launched.stdin);
        // Both pipes are read all along: a full one would stop the program.
        let stdout = keep_tail(launched.stdout);
        let stderr = launched.stderr.map(keep_tail);
        let mut process = launched.process;
        let started = Instant::now();
        let stopped = loop {
            if cancelled() {
                break Some(ToolError::Cancelled);
            }
            if process.has_exited() {
                break None;
            }
            if started.elapsed() >= self.timeout {
                break Some(ToolError::TimedOut);
            }
            std::thread::sleep(POLL_INTERVAL);
        };
        // Also ends anything the program started and left running.
        process.kill();
        if let Some(error) = stopped {
            return Err(error);
        }
        let tail = |receiver: crossbeam_channel::Receiver<Vec<u8>>| {
            let bytes = receiver.recv_timeout(Duration::from_millis(500)).ok()?;
            last_line(&bytes)
        };
        Ok(stderr.and_then(tail).or_else(|| tail(stdout)))
    }
}

struct RunFolder(PathBuf);

impl RunFolder {
    fn create(root: &Path) -> std::io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        fs::create_dir_all(root)?;
        let path = root.join(format!(
            "{RUN_PREFIX}{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        // A process id is reused in time; its old folder must not leak in.
        let _ = fs::remove_dir_all(&path);
        fs::create_dir(&path)?;
        Ok(Self(path))
    }
}

impl Drop for RunFolder {
    /// Waits a little for the folder: a program that was just ended can hold
    /// it a moment longer, and the user's pages must not stay behind.
    fn drop(&mut self) {
        let started = Instant::now();
        while let Err(error) = fs::remove_dir_all(&self.0) {
            let gone = error.kind() == std::io::ErrorKind::NotFound;
            if gone || started.elapsed() >= REMOVE_TIMEOUT {
                return;
            }
            std::thread::sleep(POLL_INTERVAL);
        }
    }
}

/// Removes run folders that a crash or a power cut left behind.
pub(in crate::app) fn remove_stale_runs(root: &Path, now: SystemTime) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let ours = entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with(RUN_PREFIX));
        let stale = entry
            .metadata()
            .ok()
            .filter(fs::Metadata::is_dir)
            .and_then(|metadata| metadata.modified().ok())
            .and_then(|modified| now.duration_since(modified).ok())
            .is_some_and(|age| age >= STALE_AFTER);
        if ours && stale {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

fn page_stem(index: usize) -> String {
    format!("{index:03}")
}

fn has_transparency(page: &ToolImage) -> bool {
    match &page.pixels {
        PagePixels::Luma(_) => false,
        PagePixels::Rgba(bytes) => bytes.as_chunks::<4>().0.iter().any(|pixel| pixel[3] != 255),
    }
}

/// Opaque pages are written without an alpha channel, which some tools treat
/// as a second picture.
fn write_page(path: &Path, page: &ToolImage) -> Result<(), String> {
    let (bytes, color): (Cow<'_, [u8]>, _) = match &page.pixels {
        PagePixels::Luma(bytes) => (Cow::Borrowed(bytes.as_slice()), ExtendedColorType::L8),
        PagePixels::Rgba(bytes) if has_transparency(page) => {
            (Cow::Borrowed(bytes.as_slice()), ExtendedColorType::Rgba8)
        }
        PagePixels::Rgba(bytes) => (
            Cow::Owned(
                bytes
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .flat_map(|pixel| [pixel[0], pixel[1], pixel[2]])
                    .collect(),
            ),
            ExtendedColorType::Rgb8,
        ),
    };
    let dimension = |side: usize| u32::try_from(side).map_err(|error| error.to_string());
    let file = fs::File::create(path).map_err(|error| error.to_string())?;
    let mut writer = BufWriter::new(file);
    PngEncoder::new_with_quality(&mut writer, CompressionType::Fast, FilterType::Sub)
        .write_image(
            &bytes,
            dimension(page.size[0])?,
            dimension(page.size[1])?,
            color,
        )
        .map_err(|error| error.to_string())?;
    writer.flush().map_err(|error| error.to_string())
}

/// The program's picture for `stem`, in whatever image format it chose.
fn read_page(folder: &Path, stem: &str, page: &ToolImage, scale: u32) -> Result<ToolImage, String> {
    let path = fs::read_dir(folder)
        .map_err(|error| error.to_string())?
        .flatten()
        .map(|entry| entry.path())
        .find(|path| path.is_file() && path.file_stem().is_some_and(|name| name == stem))
        .ok_or_else(|| MISSING.to_owned())?;
    let mut reader = image::ImageReader::open(path)
        .and_then(image::ImageReader::with_guessed_format)
        .map_err(|error| error.to_string())?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_DECODE_DIMENSION);
    limits.max_image_height = Some(MAX_DECODE_DIMENSION);
    limits.max_alloc = Some(MAX_DECODED_IMAGE_BYTES as u64);
    reader.limits(limits);
    let picture = reader.decode().map_err(|error| error.to_string())?;
    let size = [picture.width() as usize, picture.height() as usize];
    check_size(page.size, size, scale as usize)?;
    let color = picture.color();
    if has_transparency(page) && !color.has_alpha() {
        return Err("the picture lost its transparency".to_owned());
    }
    // Many tools write RGB for every page. A gray page stays gray, which also
    // keeps its picture as small as the page cache expects.
    let gray = page.pixels.is_luma() || (!color.has_alpha() && !color.has_color());
    let bytes_per_pixel = if gray { 1 } else { 4 };
    if size[0]
        .checked_mul(size[1])
        .and_then(|pixels| pixels.checked_mul(bytes_per_pixel))
        .is_none_or(|bytes| bytes > MAX_DECODED_IMAGE_BYTES)
    {
        return Err("the picture is too large".to_owned());
    }
    let pixels = if gray {
        PagePixels::Luma(Arc::new(picture.into_luma8().into_raw()))
    } else {
        PagePixels::Rgba(Arc::new(picture.into_rgba8().into_raw()))
    };
    Ok(ToolImage { pixels, size })
}

/// The picture replaces the page in place, so it must be the page times the
/// scale the tool was asked for.
fn check_size(page: [usize; 2], picture: [usize; 2], scale: usize) -> Result<(), String> {
    let asked = page.map(|side| side.saturating_mul(scale));
    let fits = |axis: usize| picture[axis].abs_diff(asked[axis]) <= SIZE_SLACK;
    if fits(0) && fits(1) {
        return Ok(());
    }
    Err(format!(
        "asked for {scale}x of a {}x{} page, which is {}x{}, but the picture is {}x{}",
        page[0], page[1], asked[0], asked[1], picture[0], picture[1]
    ))
}

/// Reads `pipe` to its end on its own thread and sends the last bytes. The
/// caller waits with a limit: a process that outlived the run may hold the
/// pipe open.
fn keep_tail(mut pipe: Box<dyn Read + Send>) -> crossbeam_channel::Receiver<Vec<u8>> {
    let (sender, receiver) = crossbeam_channel::bounded(1);
    let _ = std::thread::Builder::new()
        .name("suisuiview-tool-output".to_owned())
        .spawn(move || {
            let mut tail = Vec::new();
            let mut chunk = [0_u8; OUTPUT_TAIL_BYTES];
            while let Ok(read) = pipe.read(&mut chunk) {
                if read == 0 {
                    break;
                }
                tail.extend_from_slice(&chunk[..read]);
                let excess = tail.len().saturating_sub(OUTPUT_TAIL_BYTES);
                tail.drain(..excess);
            }
            let _ = sender.send(tail);
        });
    receiver
}

fn last_line(bytes: &[u8]) -> Option<String> {
    String::from_utf8_lossy(bytes)
        .split(['\n', '\r'])
        .map(str::trim)
        .rfind(|line| !line.is_empty())
        .map(|line| line.chars().take(200).collect())
}
