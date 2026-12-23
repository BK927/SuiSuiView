//! What the bookmark list knows about a bookmark whose file or page is gone.
//! Nothing here checks files: the open book's snapshot answers for its own
//! bookmarks, and other books are known only from jumps that found their
//! target missing earlier in this run. Bookmarks themselves are never changed
//! (owner decision, 2026-12-11): the list marks them and the reader decides.

use super::super::opening::page_index_for_name;
use crate::core::i18n::I18n;
use crate::core::source::{BookSource, SharedSource};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Weak};

/// Page names of the open book's current snapshot, so a list row can ask
/// whether its page is still there without scanning the book per row and per
/// frame. Rebuilt when the snapshot changes (a refresh or another book).
#[derive(Default)]
pub(in crate::app) struct SnapshotPageNames {
    /// Held weakly so the cache keeps no closed book alive; a live `Weak`
    /// also keeps its address from being reused by a later snapshot.
    source: Option<Weak<dyn BookSource>>,
    names: HashSet<String>,
}

impl SnapshotPageNames {
    pub(in crate::app) fn contains(&mut self, source: &SharedSource, page_name: &str) -> bool {
        let cached = self
            .source
            .as_ref()
            .is_some_and(|cached| std::ptr::addr_eq(cached.as_ptr(), Arc::as_ptr(source)));
        if !cached {
            self.names = (0..source.page_count())
                .filter_map(|index| source.page_name(index))
                .map(str::to_owned)
                .collect();
            self.source = Some(Arc::downgrade(source));
        }
        self.names.contains(page_name)
    }
}

/// Pages a bookmark jump found missing from their book this run, by bookmark
/// path, so the list can mark those rows while another book is open. Never
/// saved; an open or refresh of that book that finds the page drops the mark.
#[derive(Debug, Default)]
pub(in crate::app) struct MissingBookmarkPages(HashMap<String, HashSet<String>>);

impl MissingBookmarkPages {
    pub(in crate::app) fn insert(&mut self, path: String, page_name: String) {
        self.0.entry(path).or_default().insert(page_name);
    }

    pub(in crate::app) fn contains(&self, path: &str, page_name: &str) -> bool {
        self.0
            .get(path)
            .is_some_and(|names| names.contains(page_name))
    }

    /// Drop the marks for `path` whose page `source` has again.
    pub(in crate::app) fn forget_found(&mut self, path: &str, source: &dyn BookSource) {
        let Some(names) = self.0.get_mut(path) else {
            return;
        };
        names.retain(|name| page_index_for_name(source, name).is_none());
        if names.is_empty() {
            self.0.remove(path);
        }
    }
}

/// How a list row shows a bookmark that cannot be opened: a short label under
/// its muted title, and the full sentence in its tooltip.
pub(super) struct MissingNote {
    pub(super) label: String,
    pub(super) note: String,
}

impl MissingNote {
    /// The book's own file or folder is gone (from a failed jump).
    pub(super) fn file(i18n: I18n, path: &str) -> Self {
        Self {
            label: i18n.text("bookmark.file_missing.label"),
            note: i18n.with_vars(
                "bookmark.file_missing",
                &[("name", file_name_of(path).to_owned())],
            ),
        }
    }

    /// The bookmarked page's file is no longer in the book.
    pub(super) fn page(i18n: I18n, page_name: &str) -> Self {
        Self {
            label: i18n.text("bookmark.page_missing.label"),
            note: page_missing_message(i18n, page_name),
        }
    }
}

/// The error for a bookmark whose page file is gone. It names the file, not
/// the folders above it.
pub(in crate::app) fn page_missing_message(i18n: I18n, page_name: &str) -> String {
    i18n.with_vars(
        "bookmark.page_missing",
        &[("name", file_name_of(page_name).to_owned())],
    )
}

/// The last component of a path or of a page name inside a book.
fn file_name_of(name: &str) -> &str {
    name.rsplit(['/', '\\'])
        .find(|part| !part.is_empty())
        .unwrap_or(name)
}

#[cfg(test)]
mod tests {
    use super::{page_missing_message, MissingBookmarkPages, MissingNote, SnapshotPageNames};
    use crate::core::i18n::{I18n, ResolvedLanguage};
    use crate::core::source::{FolderSource, SharedSource};
    use std::fs;
    use std::path::PathBuf;
    use std::sync::Arc;

    fn temp_folder(label: &str, names: &[&str]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "suisuiview-{label}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        for name in names {
            fs::write(dir.join(name), b"x").unwrap();
        }
        dir
    }

    #[test]
    fn snapshot_page_names_follow_a_refreshed_snapshot() {
        let dir = temp_folder(
            "bookmark-snapshot-names",
            &["001.jpg", "002.jpg", "003.jpg"],
        );
        let before: SharedSource = Arc::new(FolderSource::open(&dir).unwrap());
        let mut names = SnapshotPageNames::default();
        assert!(names.contains(&before, "002.jpg"));

        fs::remove_file(dir.join("002.jpg")).unwrap();
        let after = before.refresh_snapshot().unwrap().unwrap();
        // The old snapshot still lists it; the refreshed one does not.
        assert!(names.contains(&before, "002.jpg"));
        assert!(!names.contains(&after, "002.jpg"));
        assert!(names.contains(&after, "003.jpg"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_missing_page_mark_lasts_until_its_book_has_the_page_again() {
        let dir = temp_folder("bookmark-missing-marks", &["001.jpg", "003.jpg"]);
        let path = dir.to_string_lossy().into_owned();
        let mut marks = MissingBookmarkPages::default();
        marks.insert(path.clone(), "002.jpg".to_owned());
        marks.insert(path.clone(), "sub/009.jpg".to_owned());
        assert!(marks.contains(&path, "002.jpg"));
        assert!(!marks.contains(&path, "003.jpg"));
        assert!(!marks.contains("elsewhere", "002.jpg"));

        let without = FolderSource::open(&dir).unwrap();
        marks.forget_found(&path, &without);
        assert!(marks.contains(&path, "002.jpg"));

        fs::write(dir.join("002.jpg"), b"x").unwrap();
        let restored = FolderSource::open(&dir).unwrap();
        marks.forget_found(&path, &restored);
        assert!(!marks.contains(&path, "002.jpg"));
        assert!(marks.contains(&path, "sub/009.jpg"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_notes_name_the_file_not_its_folders() {
        let english = I18n::resolved(ResolvedLanguage::EnUs);
        let korean = I18n::resolved(ResolvedLanguage::KoKr);

        assert_eq!(
            page_missing_message(english, "chapter 1/002.jpg"),
            "This bookmark's page file no longer exists: 002.jpg"
        );
        assert_eq!(
            page_missing_message(korean, "002.jpg"),
            "이 책갈피의 페이지 파일을 찾을 수 없습니다: 002.jpg"
        );
        let page = MissingNote::page(english, "chapter\\002.jpg");
        assert_eq!(page.label, "Page missing");
        assert_eq!(
            page.note,
            "This bookmark's page file no longer exists: 002.jpg"
        );
        let file = MissingNote::file(korean, "C:/books/private folder/book.cbz");
        assert_eq!(file.label, "파일 없음");
        assert_eq!(file.note, "이 책갈피의 파일을 찾을 수 없습니다: book.cbz");
    }
}
