//! "Open in external editor": hands the current page to another program,
//! either the editor chosen in settings or the file type's default app.
//!
//! A page that is a real file opens as itself. A page inside an archive (or
//! from a plugin) is first copied to `external-open` in the app's cache
//! folder under a name unique to the book and page that keeps the page's own
//! file name, so the editor recognizes the type. Copies older than a day are
//! removed by later opens and once after each start; a copy an editor still
//! holds open stays until a later pass. Reading, copying and launching all
//! run on a short-lived thread.

use super::background_job::{BackgroundJob, BackgroundJobError};
use super::{platform, SuiSuiViewApp};
use crate::core::source::SharedSource;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const TEMP_DIR_NAME: &str = "external-open";
/// Copies older than this are removed.
const TEMP_MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);
/// The startup cleanup waits this long, so it stays off the startup path.
const STARTUP_CLEANUP_DELAY: Duration = Duration::from_secs(10);
/// Longest visible part of a copy's name, extension included.
const MAX_NAME_CHARS: usize = 80;

struct ExternalOpenRequest {
    source: SharedSource,
    index: usize,
    file: Option<PathBuf>,
    book_id: String,
    page_name: String,
    display_name: String,
    editor: Option<PathBuf>,
}

impl SuiSuiViewApp {
    pub(in crate::app) fn open_current_page_externally(&mut self) {
        let i18n = self.i18n();
        let Some(source) = self.session.source.clone() else {
            self.notify(i18n.text("status.no_current_book"));
            return;
        };
        if self.external_open.pending() {
            return;
        }
        let index = self
            .session
            .current_page
            .min(source.page_count().saturating_sub(1));
        let Some(page_name) = source.page_name(index).map(str::to_owned) else {
            self.notify(i18n.text("status.no_current_book"));
            return;
        };
        let request = ExternalOpenRequest {
            file: source.page_file_path(index),
            display_name: source
                .page_display_name(index)
                .map(|name| name.into_owned())
                .unwrap_or_else(|| page_name.clone()),
            book_id: self.session.book_id.clone().unwrap_or_default(),
            page_name,
            source,
            index,
            editor: Some(self.settings.external_editor_path.trim())
                .filter(|path| !path.is_empty())
                .map(PathBuf::from),
        };
        let _ = start_external_open(&mut self.external_open, &self.egui_ctx, move || {
            open_externally(request)
        });
    }

    pub(in crate::app) fn poll_external_open(&mut self) {
        let Some(result) = self.external_open.poll_detailed() else {
            return;
        };
        let result = external_open_result(result);
        let i18n = self.i18n();
        match result {
            Ok(()) => self.set_status(i18n.text("status.external_open.done")),
            Err(error) => {
                self.notify(i18n.with_vars("status.external_open.failed", &[("error", error)]))
            }
        }
    }
}

fn start_external_open(
    job: &mut BackgroundJob<Result<(), String>>,
    ctx: &egui::Context,
    work: impl FnOnce() -> Result<(), String> + Send + 'static,
) -> bool {
    if job.pending() {
        return false;
    }
    job.request(ctx, work);
    true
}

fn external_open_result(
    result: Result<Result<(), String>, BackgroundJobError>,
) -> Result<(), String> {
    match result {
        Ok(result) => result,
        Err(BackgroundJobError::Start(error)) => Err(error),
        Err(BackgroundJobError::Stopped) => Err("the worker stopped".to_owned()),
    }
}

fn open_externally(request: ExternalOpenRequest) -> Result<(), String> {
    let path = match request.file.filter(|path| path.is_file()) {
        Some(path) => path,
        None => {
            let dir = temp_dir()?;
            fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
            prune_old_copies(&dir, SystemTime::now(), TEMP_MAX_AGE);
            let bytes = request
                .source
                .read_page(request.index)
                .map_err(|error| error.to_string())?;
            let name = temp_file_name(
                &request.book_id,
                &request.page_name,
                &request.display_name,
                guessed_extension(&bytes),
            );
            let path = dir.join(name);
            write_copy(&path, &bytes)?;
            path
        }
    };
    platform::open_with_external_app(&path, request.editor.as_deref())
}

fn temp_dir() -> Result<PathBuf, String> {
    let dirs = crate::core::profile::dirs().map_err(|error| error.to_string())?;
    Ok(dirs
        .map(|dirs| dirs.cache)
        .unwrap_or_else(|| std::env::temp_dir().join("SuiSuiView"))
        .join(TEMP_DIR_NAME))
}

/// An existing copy is reused as it is: it holds the same page (the name is
/// unique to the book and page), and an editor may have it open or changed.
fn write_copy(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if path.is_file() {
        return Ok(());
    }
    let partial = path.with_extension(format!("partial-{}", std::process::id()));
    fs::write(&partial, bytes).map_err(|error| error.to_string())?;
    fs::rename(&partial, path).map_err(|error| {
        let _ = fs::remove_file(&partial);
        error.to_string()
    })
}

/// `<hash>-<name>`: the hash of the book id and the page's identity keeps
/// copies of different pages apart, and the page's own file name (made safe
/// for Windows and shortened) keeps its extension for the editor. A name
/// without an extension gets the one its bytes suggest.
fn temp_file_name(
    book_id: &str,
    page_name: &str,
    display_name: &str,
    fallback_extension: Option<&str>,
) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(book_id.as_bytes());
    hasher.update(&[0]);
    hasher.update(page_name.as_bytes());
    let hash = hasher.finalize().to_hex();
    let base = display_name.rsplit(['/', '\\']).next().unwrap_or_default();
    let mut name: String = base
        .chars()
        .map(|c| {
            if c.is_control() || "<>:\"/\\|?*".contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = name.trim_end_matches(['.', ' ']).trim_start().to_owned();
    name = if trimmed.is_empty() {
        "page".to_owned()
    } else {
        trimmed
    };
    let has_extension = Path::new(&name)
        .extension()
        .is_some_and(|extension| !extension.is_empty());
    if !has_extension {
        if let Some(extension) = fallback_extension {
            name = format!("{name}.{extension}");
        }
    }
    let name = shorten_keeping_extension(&name, MAX_NAME_CHARS);
    format!("{}-{name}", &hash[..12])
}

fn shorten_keeping_extension(name: &str, max_chars: usize) -> String {
    if name.chars().count() <= max_chars {
        return name.to_owned();
    }
    let (stem, extension) = match name.rfind('.') {
        Some(dot) if dot > 0 && name.len() - dot <= 10 => (&name[..dot], &name[dot..]),
        _ => (name, ""),
    };
    let keep = max_chars.saturating_sub(extension.chars().count()).max(1);
    let stem: String = stem.chars().take(keep).collect();
    format!("{stem}{extension}")
}

fn guessed_extension(bytes: &[u8]) -> Option<&'static str> {
    image::guess_format(bytes)
        .ok()
        .and_then(|format| format.extensions_str().first().copied())
}

/// Removes copies last written more than `max_age` before `now`. Files an
/// editor still holds open fail to delete and stay for a later pass.
fn prune_old_copies(dir: &Path, now: SystemTime, max_age: Duration) -> usize {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if !metadata.is_file() {
            continue;
        }
        let old = metadata
            .modified()
            .ok()
            .and_then(|modified| now.duration_since(modified).ok())
            .is_some_and(|age| age > max_age);
        if old && fs::remove_file(entry.path()).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// Removes old copies once, a little after start, on its own thread.
pub(in crate::app) fn spawn_startup_cleanup() {
    if cfg!(test) {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("suisuiview-external-open-cleanup".to_owned())
        .spawn(|| {
            std::thread::sleep(STARTUP_CLEANUP_DELAY);
            if let Ok(dir) = temp_dir() {
                prune_old_copies(&dir, SystemTime::now(), TEMP_MAX_AGE);
            }
            super::external_tool::remove_leftovers();
        });
}

#[cfg(test)]
mod tests {
    use super::{
        external_open_result, prune_old_copies, shorten_keeping_extension, start_external_open,
        temp_file_name,
    };
    use crate::app::background_job::{BackgroundJob, BackgroundJobError};
    use crossbeam_channel::bounded;
    use std::fs;
    use std::time::{Duration, Instant, SystemTime};

    fn finish_external_open(
        job: &mut BackgroundJob<Result<(), String>>,
    ) -> Result<Result<(), String>, BackgroundJobError> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(result) = job.poll_detailed() {
                return result;
            }
            assert!(
                Instant::now() < deadline,
                "external open job did not finish"
            );
            std::thread::yield_now();
        }
    }

    #[test]
    fn copy_names_keep_the_page_name_and_differ_per_page() {
        let a = temp_file_name("book", "ch1/001.jpg", "ch1/001.jpg", None);
        let b = temp_file_name("book", "ch1/002.jpg", "ch1/002.jpg", None);
        let other_book = temp_file_name("other", "ch1/001.jpg", "ch1/001.jpg", None);
        assert!(a.ends_with("-001.jpg"), "{a}");
        assert_eq!(a.len(), 12 + 1 + "001.jpg".len());
        assert_ne!(a, b);
        assert_ne!(a, other_book);
        assert_eq!(
            a,
            temp_file_name("book", "ch1/001.jpg", "ch1/001.jpg", None)
        );
    }

    #[test]
    fn copy_names_are_safe_on_windows() {
        let name = temp_file_name("b", "x", r"dir\a:b*c?.png. ", None);
        assert!(name.ends_with("-a_b_c_.png"), "{name}");
        let empty = temp_file_name("b", "x", "...", Some("webp"));
        assert!(empty.ends_with("-page.webp"), "{empty}");
        let bare = temp_file_name("b", "x", "cover", Some("jpg"));
        assert!(bare.ends_with("-cover.jpg"), "{bare}");
        let korean = temp_file_name("b", "x", "표지 그림.png", None);
        assert!(korean.ends_with("-표지 그림.png"), "{korean}");
    }

    #[test]
    fn long_names_are_shortened_but_keep_the_extension() {
        let long = format!("{}.jpeg", "a".repeat(200));
        let short = shorten_keeping_extension(&long, 80);
        assert_eq!(short.chars().count(), 80);
        assert!(short.ends_with(".jpeg"));
        assert_eq!(shorten_keeping_extension("short.png", 80), "short.png");
    }

    #[test]
    fn pruning_removes_only_old_files() {
        let dir = std::env::temp_dir().join(format!(
            "suisuiview-external-open-test-{}",
            std::process::id()
        ));
        fs::create_dir_all(dir.join("nested")).unwrap();
        fs::write(dir.join("a.png"), b"a").unwrap();
        fs::write(dir.join("b.png"), b"b").unwrap();
        let now = SystemTime::now();
        // Nothing is a day old yet.
        assert_eq!(prune_old_copies(&dir, now, Duration::from_secs(86_400)), 0);
        // Seen from two days later, both files are old; the folder stays.
        let later = now + Duration::from_secs(2 * 86_400);
        assert_eq!(
            prune_old_copies(&dir, later, Duration::from_secs(86_400)),
            2
        );
        assert!(!dir.join("a.png").exists());
        assert!(dir.join("nested").is_dir());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn external_open_refuses_a_second_request_while_one_runs() {
        let ctx = egui::Context::default();
        let mut job = BackgroundJob::default();
        let (started_tx, started_rx) = bounded(1);
        let (release_tx, release_rx) = bounded(1);
        assert!(start_external_open(&mut job, &ctx, move || {
            started_tx.send(()).unwrap();
            release_rx.recv().unwrap();
            Ok(())
        }));
        started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(!start_external_open(&mut job, &ctx, || Ok(())));
        assert!(job.pending());
        release_tx.send(()).unwrap();
        assert_eq!(finish_external_open(&mut job), Ok(Ok(())));
        assert!(!job.pending());
    }

    #[test]
    fn external_open_errors_keep_their_existing_messages() {
        let ctx = egui::Context::default();
        let mut job = BackgroundJob::default();
        job.request(&ctx, || panic!("synthetic external open failure"));
        assert_eq!(
            external_open_result(finish_external_open(&mut job)),
            Err("the worker stopped".to_owned())
        );
        assert_eq!(
            external_open_result(Err(BackgroundJobError::Start("denied".to_owned()))),
            Err("denied".to_owned())
        );
        assert!(!job.pending());
    }
}
