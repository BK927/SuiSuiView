use crate::core::formats::{descriptor_for_extension, is_built_in_archive_extension};
use crate::core::natural::cmp_natural;
use crate::core::source::{classify_path, SourceKind};
use crate::core::worker::NavigationDirection;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

const SIBLING_DIR_CACHE_TTL: Duration = Duration::from_secs(2);

struct CachedSiblingDir {
    parent: PathBuf,
    dir_mtime: Option<SystemTime>,
    cached_at: Instant,
    entries: Arc<Vec<PathBuf>>,
}

fn sibling_dir_cache() -> &'static Mutex<Option<CachedSiblingDir>> {
    static CACHE: OnceLock<Mutex<Option<CachedSiblingDir>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(None))
}

pub(in crate::app) fn invalidate_sibling_book_cache() {
    if let Ok(mut guard) = sibling_dir_cache().lock() {
        *guard = None;
    }
}

/// Where the current book sits in the sibling list: at an index, or — when its
/// path no longer exists on disk (deleted externally) — at the natural-sort
/// position it would occupy (`Gap`), so next/previous still resolve.
enum SiblingAnchor {
    Present(usize),
    Gap(usize),
}

/// Blocks on the filesystem, or on the plugin for a remote book; called only
/// from the source task.
pub(in crate::app) fn sibling_book_path(current: &Path, direction: isize) -> Option<PathBuf> {
    if crate::core::plugin::locator::is_virtual_book_path(current) {
        return crate::core::source::plugin::adjacent_remote_book(current, direction);
    }
    let entries = sibling_book_entries(current)?;
    match sibling_book_anchor(&entries, current)? {
        SiblingAnchor::Present(index) => {
            if entries.len() <= 1 {
                return None;
            }
            let next_index = if direction >= 0 {
                (index + 1) % entries.len()
            } else {
                (index + entries.len() - 1) % entries.len()
            };
            Some(entries[next_index].clone())
        }
        SiblingAnchor::Gap(insertion) => {
            if entries.is_empty() {
                return None;
            }
            let index = if direction >= 0 {
                insertion % entries.len()
            } else {
                (insertion + entries.len() - 1) % entries.len()
            };
            Some(entries[index].clone())
        }
    }
}

/// Every book in the folder of `current`, in the order `[` and `]` walk them,
/// and where `current` sits among them. Blocks on the filesystem; called only
/// from the overview's thread. Remote plugin books have no folder here.
pub(in crate::app) fn sibling_book_list(
    current: &Path,
) -> Option<(Arc<Vec<PathBuf>>, Option<usize>)> {
    if crate::core::plugin::locator::is_virtual_book_path(current) {
        return None;
    }
    let entries = sibling_book_entries(current)?;
    let index = sibling_book_current_index(&entries, current);
    Some((entries, index))
}

#[cfg(test)]
pub(in crate::app) fn adjacent_sibling_book_paths(
    current: &Path,
) -> Vec<(PathBuf, isize, &'static str)> {
    adjacent_sibling_book_paths_ordered(current, NavigationDirection::Forward)
}

pub(in crate::app) fn adjacent_sibling_book_paths_ordered(
    current: &Path,
    first_direction: NavigationDirection,
) -> Vec<(PathBuf, isize, &'static str)> {
    let Some(entries) = sibling_book_entries(current) else {
        return Vec::new();
    };
    let Some(anchor) = sibling_book_anchor(&entries, current) else {
        return Vec::new();
    };
    match anchor {
        SiblingAnchor::Present(_) => {
            if entries.len() <= 1 {
                return Vec::new();
            }
        }
        SiblingAnchor::Gap(_) => {
            if entries.is_empty() {
                return Vec::new();
            }
        }
    }
    let mut siblings = Vec::with_capacity(2);
    let ordered_directions = match first_direction {
        NavigationDirection::Forward => [(1, "next"), (-1, "previous")],
        NavigationDirection::Backward => [(-1, "previous"), (1, "next")],
    };
    for (direction, label) in ordered_directions {
        let index = match anchor {
            SiblingAnchor::Present(current_index) => {
                if direction >= 0 {
                    (current_index + 1) % entries.len()
                } else {
                    (current_index + entries.len() - 1) % entries.len()
                }
            }
            SiblingAnchor::Gap(insertion) => {
                if direction >= 0 {
                    insertion % entries.len()
                } else {
                    (insertion + entries.len() - 1) % entries.len()
                }
            }
        };
        let path = entries[index].clone();
        if siblings
            .iter()
            .any(|(existing, _, _): &(PathBuf, isize, &'static str)| existing == &path)
        {
            continue;
        }
        siblings.push((path, direction, label));
    }
    siblings
}

fn sibling_book_entries(current: &Path) -> Option<Arc<Vec<PathBuf>>> {
    let _stall_scope =
        crate::core::stall_trace::scope(crate::core::stall_trace::Stage::SiblingEntries);
    let parent = current.parent()?;
    let dir_mtime = fs::metadata(parent).ok().and_then(|meta| meta.modified().ok());
    if let Ok(guard) = sibling_dir_cache().lock() {
        if let Some(cached) = guard.as_ref() {
            if cached.parent == parent
                && cached.dir_mtime.is_some()
                && cached.dir_mtime == dir_mtime
                && cached.cached_at.elapsed() < SIBLING_DIR_CACHE_TTL
            {
                return Some(cached.entries.clone());
            }
        }
    }

    let mut entries = fs::read_dir(parent)
        .ok()?
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let path = entry.path();
            is_sibling_book_entry(&entry, &path).then_some(path)
        })
        .collect::<Vec<_>>();
    entries.sort_by(|left, right| {
        let left_name = left
            .file_name()
            .map(|name| name.to_string_lossy())
            .unwrap_or_default();
        let right_name = right
            .file_name()
            .map(|name| name.to_string_lossy())
            .unwrap_or_default();
        cmp_natural(&left_name, &right_name)
    });
    let entries = Arc::new(entries);
    if let Ok(mut guard) = sibling_dir_cache().lock() {
        *guard = Some(CachedSiblingDir {
            parent: parent.to_path_buf(),
            dir_mtime,
            cached_at: Instant::now(),
            entries: entries.clone(),
        });
    }
    Some(entries)
}

pub(in crate::app) fn is_sibling_book_entry(entry: &fs::DirEntry, path: &Path) -> bool {
    if let Ok(file_type) = entry.file_type() {
        if file_type.is_dir() {
            return true;
        }
        if file_type.is_file() {
            let ext = path
                .extension()
                .and_then(|extension| extension.to_str())
                .unwrap_or_default();
            // ZIP/CBZ, 7Z/CB7 and RAR/CBR books.
            if is_built_in_archive_extension(ext) {
                return true;
            }
            if descriptor_for_extension(ext).is_some_and(|descriptor| descriptor.is_image_page()) {
                return false;
            }
            return crate::core::plugin::runtime::current()
                .is_some_and(|runtime| runtime.file_source_for_path(path).is_some());
        }
    }
    // Symlinks or unusual directory entries fall back to full classification.
    matches!(
        classify_path(path),
        SourceKind::Folder | SourceKind::ZipCbz | SourceKind::PluginFile
    )
}

fn sibling_book_current_index(entries: &[PathBuf], current: &Path) -> Option<usize> {
    // Fast path: entries were enumerated from `current.parent()`, so matching
    // by exact path or file name avoids O(N) `canonicalize()` kernel calls.
    if let Some(index) = entries.iter().position(|path| path == current) {
        return Some(index);
    }
    if let Some(current_name) = current.file_name() {
        if let Some(index) = entries.iter().position(|path| {
            path.file_name()
                .is_some_and(|name| same_file_name(name, current_name))
        }) {
            return Some(index);
        }
    }
    // Symlink/junction fallback: canonicalize `current` once before scanning.
    let canonical_current = current.canonicalize().ok()?;
    entries
        .iter()
        .position(|path| path.canonicalize().ok().as_ref() == Some(&canonical_current))
}

#[cfg(windows)]
fn same_file_name(left: &std::ffi::OsStr, right: &std::ffi::OsStr) -> bool {
    left == right
        || left
            .to_str()
            .zip(right.to_str())
            .is_some_and(|(a, b)| a.eq_ignore_ascii_case(b))
}

#[cfg(not(windows))]
fn same_file_name(left: &std::ffi::OsStr, right: &std::ffi::OsStr) -> bool {
    left == right
}

fn sibling_book_anchor(entries: &[PathBuf], current: &Path) -> Option<SiblingAnchor> {
    if let Some(index) = sibling_book_current_index(entries, current) {
        return Some(SiblingAnchor::Present(index));
    }
    if current.exists() {
        return None;
    }
    let insertion = entries.partition_point(|entry| {
        cmp_natural(&name(entry), &name(current)) == std::cmp::Ordering::Less
    });
    Some(SiblingAnchor::Gap(insertion))
}

fn name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

pub(in crate::app) fn same_path(left: &Path, right: &Path) -> bool {
    if left == right {
        return true;
    }
    let _stall_scope =
        crate::core::stall_trace::scope(crate::core::stall_trace::Stage::ComparePaths);
    match (left.canonicalize(), right.canonicalize()) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::{
        adjacent_sibling_book_paths, adjacent_sibling_book_paths_ordered,
        invalidate_sibling_book_cache, sibling_book_list, sibling_book_path,
    };
    use crate::core::worker::NavigationDirection;
    use std::fs;
    use std::path::PathBuf;

    #[test]
    fn sibling_books_sort_naturally_and_wrap() {
        let dir = temp_test_dir("siblings");
        fs::create_dir_all(dir.join("book-2")).unwrap();
        fs::create_dir_all(dir.join("book-10")).unwrap();
        fs::write(dir.join("book-1.cbz"), b"placeholder").unwrap();

        assert_eq!(
            sibling_book_path(&dir.join("book-1.cbz"), 1),
            Some(dir.join("book-2"))
        );
        assert_eq!(
            sibling_book_path(&dir.join("book-1.cbz"), -1),
            Some(dir.join("book-10"))
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn sibling_book_path_falls_back_to_sort_position_when_current_is_missing() {
        let dir = temp_test_dir("siblings-missing-current");
        fs::create_dir_all(dir.join("book-2")).unwrap();
        fs::write(dir.join("book-1.cbz"), b"placeholder").unwrap();

        // "missing.cbz" sorts after both siblings, so it anchors past the end:
        // next wraps to the first entry, previous lands on the last.
        assert_eq!(
            sibling_book_path(&dir.join("missing.cbz"), 1),
            Some(dir.join("book-1.cbz"))
        );
        assert_eq!(
            sibling_book_path(&dir.join("missing.cbz"), -1),
            Some(dir.join("book-2"))
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn adjacent_sibling_books_report_next_then_previous() {
        let dir = temp_test_dir("adjacent-siblings");
        fs::create_dir_all(dir.join("book-2")).unwrap();
        fs::create_dir_all(dir.join("book-10")).unwrap();
        fs::write(dir.join("book-1.cbz"), b"placeholder").unwrap();

        let adjacent = adjacent_sibling_book_paths(&dir.join("book-1.cbz"));

        assert_eq!(adjacent.len(), 2);
        assert_eq!(adjacent[0], (dir.join("book-2"), 1, "next"));
        assert_eq!(adjacent[1], (dir.join("book-10"), -1, "previous"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn adjacent_sibling_books_can_prefer_previous_direction() {
        let dir = temp_test_dir("adjacent-siblings-previous");
        fs::create_dir_all(dir.join("book-2")).unwrap();
        fs::create_dir_all(dir.join("book-10")).unwrap();
        fs::write(dir.join("book-1.cbz"), b"placeholder").unwrap();

        let adjacent = adjacent_sibling_book_paths_ordered(
            &dir.join("book-1.cbz"),
            NavigationDirection::Backward,
        );

        assert_eq!(adjacent.len(), 2);
        assert_eq!(adjacent[0], (dir.join("book-10"), -1, "previous"));
        assert_eq!(adjacent[1], (dir.join("book-2"), 1, "next"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn book_list_is_in_natural_order_and_finds_the_current_book() {
        let dir = temp_test_dir("sibling-list");
        for name in ["book-10.cbz", "book-2.cbz", "book-1.cbz", "cover.jpg"] {
            fs::write(dir.join(name), b"").unwrap();
        }
        fs::create_dir(dir.join("book-3")).unwrap();
        invalidate_sibling_book_cache();

        let (books, current) = sibling_book_list(&dir.join("book-2.cbz")).unwrap();

        let names: Vec<_> = books
            .iter()
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["book-1.cbz", "book-2.cbz", "book-3", "book-10.cbz"]);
        assert_eq!(current, Some(1));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn deleted_current_in_middle_resolves_both_neighbors() {
        let dir = temp_test_dir("sibling-gap-middle");
        fs::write(dir.join("book-1.cbz"), b"").unwrap();
        fs::write(dir.join("book-3.cbz"), b"").unwrap();

        let current = dir.join("book-2.cbz");
        assert_eq!(sibling_book_path(&current, 1), Some(dir.join("book-3.cbz")));
        assert_eq!(
            sibling_book_path(&current, -1),
            Some(dir.join("book-1.cbz"))
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn deleted_current_before_first_wraps_previous() {
        let dir = temp_test_dir("sibling-gap-before");
        fs::write(dir.join("book-1.cbz"), b"").unwrap();
        fs::write(dir.join("book-3.cbz"), b"").unwrap();

        let current = dir.join("book-0.cbz");
        assert_eq!(sibling_book_path(&current, 1), Some(dir.join("book-1.cbz")));
        assert_eq!(
            sibling_book_path(&current, -1),
            Some(dir.join("book-3.cbz"))
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn deleted_current_after_last_wraps_next() {
        let dir = temp_test_dir("sibling-gap-after");
        fs::write(dir.join("book-1.cbz"), b"").unwrap();
        fs::write(dir.join("book-3.cbz"), b"").unwrap();

        let current = dir.join("book-9.cbz");
        assert_eq!(sibling_book_path(&current, 1), Some(dir.join("book-1.cbz")));
        assert_eq!(
            sibling_book_path(&current, -1),
            Some(dir.join("book-3.cbz"))
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn deleted_current_with_single_survivor_resolves_to_it() {
        let dir = temp_test_dir("sibling-gap-single");
        fs::write(dir.join("book-1.cbz"), b"").unwrap();

        let current = dir.join("book-2.cbz");
        assert_eq!(sibling_book_path(&current, 1), Some(dir.join("book-1.cbz")));
        assert_eq!(
            sibling_book_path(&current, -1),
            Some(dir.join("book-1.cbz"))
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn existing_non_book_current_has_no_sibling() {
        let dir = temp_test_dir("sibling-non-book");
        fs::write(dir.join("book-1.cbz"), b"").unwrap();
        let photo = dir.join("photo.jpg");
        fs::write(&photo, b"").unwrap();

        assert_eq!(sibling_book_path(&photo, 1), None);
        assert_eq!(sibling_book_path(&photo, -1), None);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn deleted_current_uses_natural_sort_position() {
        let dir = temp_test_dir("sibling-gap-natural");
        fs::write(dir.join("book-2.cbz"), b"").unwrap();
        fs::write(dir.join("book-10.cbz"), b"").unwrap();

        let current = dir.join("book-3.cbz");
        assert_eq!(
            sibling_book_path(&current, 1),
            Some(dir.join("book-10.cbz"))
        );
        assert_eq!(
            sibling_book_path(&current, -1),
            Some(dir.join("book-2.cbz"))
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn present_single_book_still_has_no_sibling() {
        let dir = temp_test_dir("sibling-present-single");
        let current = dir.join("book-1.cbz");
        fs::write(&current, b"").unwrap();

        assert_eq!(sibling_book_path(&current, 1), None);
        assert_eq!(sibling_book_path(&current, -1), None);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn sibling_cache_invalidation_observes_newly_added_books() {
        let dir = temp_test_dir("sibling-cache-invalidate");
        let b1 = dir.join("book-1.cbz");
        let b3 = dir.join("book-3.cbz");
        fs::write(&b1, b"").unwrap();
        fs::write(&b3, b"").unwrap();
        assert_eq!(sibling_book_path(&b1, 1), Some(b3.clone()));

        let b2 = dir.join("book-2.cbz");
        fs::write(&b2, b"").unwrap();
        super::invalidate_sibling_book_cache();
        assert_eq!(sibling_book_path(&b1, 1), Some(b2));
        let _ = fs::remove_dir_all(dir);
    }

    fn temp_test_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "suisuiview-{label}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }
}
