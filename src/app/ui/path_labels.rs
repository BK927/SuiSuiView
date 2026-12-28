use super::theme;
use crate::core::formats::{descriptor_for_extension, is_built_in_archive_extension};
use crate::core::source::readable_entry_name;
use egui::{self, FontId};
use std::path::{Path, PathBuf};

pub(in crate::app) const RECENT_PATH_LABEL_CHARS: usize = 180;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::app) struct BookmarkDisplayParts {
    pub(in crate::app) title: String,
    pub(in crate::app) context: String,
    pub(in crate::app) full: String,
}

pub(in crate::app) fn compact_start(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_owned();
    }
    if max_chars <= 3 {
        return ".".repeat(max_chars);
    }

    let tail: String = text.chars().skip(count - (max_chars - 3)).collect();
    format!("...{tail}")
}

pub(in crate::app) fn compact_start_for_two_lines(text: &str, max_chars: usize) -> String {
    compact_start(text, max_chars)
}

/// At most `max_lines` lines of `width`. A text that needs more loses its
/// beginning, down to at most `max_chars`, because its end says which file it is.
pub(in crate::app::ui) fn wrap_path(
    ui: &egui::Ui,
    text: &str,
    width: f32,
    font_id: &FontId,
    max_lines: usize,
    max_chars: usize,
) -> Vec<String> {
    let (lines, fits) = wrap_lines(ui, text, width, font_id, max_lines);
    if fits {
        return lines;
    }

    let char_count = text.chars().count().min(max_chars);
    let mut best = 4_usize;
    let mut low = 4_usize;
    let mut high = char_count;
    while low <= high {
        let mid = low + (high - low) / 2;
        let candidate = compact_start_for_two_lines(text, mid);
        let (_, candidate_fits) = wrap_lines(ui, &candidate, width, font_id, max_lines);
        if candidate_fits {
            best = mid;
            low = mid + 1;
        } else {
            high = mid.saturating_sub(1);
        }
    }

    let compact = compact_start_for_two_lines(text, best);
    wrap_lines(ui, &compact, width, font_id, max_lines).0
}

fn wrap_lines(
    ui: &egui::Ui,
    text: &str,
    width: f32,
    font_id: &FontId,
    max_lines: usize,
) -> (Vec<String>, bool) {
    let mut lines = Vec::new();
    let mut rest = text.trim();
    while !rest.is_empty() && lines.len() < max_lines {
        let (line, next) = take_wrapped_line(ui, rest, width, font_id);
        if line.is_empty() {
            break;
        }
        lines.push(line.to_owned());
        rest = next.trim_start();
    }
    (lines, rest.is_empty())
}

fn take_wrapped_line<'a>(
    ui: &egui::Ui,
    text: &'a str,
    width: f32,
    font_id: &FontId,
) -> (&'a str, &'a str) {
    if text_width(ui, text, font_id) <= width {
        return (text.trim_end(), "");
    }

    let char_ends: Vec<usize> = text
        .char_indices()
        .map(|(index, ch)| index + ch.len_utf8())
        .collect();
    let last_fit = largest_fitting_prefix(ui, text, width, font_id, &char_ends);

    if last_fit == 0 {
        return ("", text);
    }

    let last_break = text[..last_fit]
        .char_indices()
        .filter_map(|(index, ch)| {
            matches!(ch, '\\' | '/' | ' ' | '|').then_some(index + ch.len_utf8())
        })
        .next_back();
    let end = last_break.unwrap_or(last_fit);

    (text[..end].trim_end(), &text[end..])
}

fn largest_fitting_prefix(
    ui: &egui::Ui,
    text: &str,
    width: f32,
    font_id: &FontId,
    char_ends: &[usize],
) -> usize {
    let mut best = 0;
    let mut low = 0;
    let mut high = char_ends.len();

    while low < high {
        let mid = low + (high - low) / 2;
        let end = char_ends[mid];
        if text_width(ui, &text[..end], font_id) <= width {
            best = end;
            low = mid + 1;
        } else {
            high = mid;
        }
    }

    best
}

pub(in crate::app::ui) fn text_width(ui: &egui::Ui, text: &str, font_id: &FontId) -> f32 {
    ui.painter()
        .layout_no_wrap(text.to_owned(), font_id.clone(), theme::TEXT_PRIMARY)
        .size()
        .x
}

pub(in crate::app) fn bookmark_display_parts(
    known_path: Option<&str>,
    page_name: Option<&str>,
    fallback_title: &str,
) -> BookmarkDisplayParts {
    let page_name = useful_page_name(page_name, fallback_title);
    match (known_path.filter(|path| !path.trim().is_empty()), page_name) {
        (Some(path), Some(page_name)) if is_archive_path(path) => {
            let page_name = readable_entry_name(page_name);
            BookmarkDisplayParts {
                title: page_file_name(&page_name),
                context: path.to_owned(),
                full: format!("{path} | {page_name}"),
            }
        }
        (Some(path), Some(page_name)) => {
            let full = folder_page_display_path(path, page_name);
            BookmarkDisplayParts {
                title: page_file_name(page_name),
                context: parent_display(&full).unwrap_or_else(|| path.to_owned()),
                full,
            }
        }
        (Some(path), None) => BookmarkDisplayParts {
            title: path_file_name(path).unwrap_or_else(|| path.to_owned()),
            context: parent_display(path).unwrap_or_default(),
            full: path.to_owned(),
        },
        (None, Some(page_name)) => BookmarkDisplayParts {
            title: page_file_name(page_name),
            context: parent_display(page_name).unwrap_or_default(),
            full: page_name.to_owned(),
        },
        (None, None) => BookmarkDisplayParts {
            title: fallback_title.to_owned(),
            context: String::new(),
            full: fallback_title.to_owned(),
        },
    }
}

fn folder_page_display_path(path: &str, page_name: &str) -> String {
    let path = Path::new(path);
    let root = if is_image_path(path) {
        path.parent().unwrap_or(path)
    } else {
        path
    };
    root.join(page_name).display().to_string()
}

fn useful_page_name<'a>(page_name: Option<&'a str>, fallback_title: &'a str) -> Option<&'a str> {
    page_name
        .filter(|name| !name.trim().is_empty())
        .or_else(|| {
            let title = fallback_title.trim();
            (!title.is_empty() && !looks_like_page_label(title)).then_some(title)
        })
}

fn looks_like_page_label(text: &str) -> bool {
    let lower = text.trim().to_lowercase();
    lower.starts_with("p.") || lower.starts_with("p. ")
}

fn is_archive_path(path: &str) -> bool {
    Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(is_built_in_archive_extension)
}

fn is_image_path(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .and_then(descriptor_for_extension)
        .is_some_and(|descriptor| descriptor.is_image_page())
}

fn page_file_name(path: &str) -> String {
    path_file_name(path).unwrap_or_else(|| path.to_owned())
}

fn path_file_name(path: &str) -> Option<String> {
    Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
}

fn parent_display(path: &str) -> Option<String> {
    PathBuf::from(path)
        .parent()
        .map(|parent| parent.display().to_string())
        .filter(|parent| !parent.is_empty())
}

#[cfg(test)]
mod tests {
    use super::{
        bookmark_display_parts, compact_start, compact_start_for_two_lines, text_width, wrap_path,
        RECENT_PATH_LABEL_CHARS,
    };
    use egui::{self, FontId};

    #[test]
    fn a_long_path_loses_its_beginning_and_nothing_between_the_lines() {
        let folders = "아주 긴 폴더 이름/".repeat(20);
        let path = format!("C:/Users/guest/Pictures/{folders}wallpaper/sample01.png");
        let font = FontId::proportional(14.0);
        let width = 300.0;
        let without_spaces = |text: &str| text.replace(' ', "");
        let _ = egui::Context::default().run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let short = "C:/a.cbz";
                assert_eq!(wrap_path(ui, short, width, &font, 2, 180), [short]);
                for (max_lines, max_chars) in [(1, 240), (2, 180), (3, 240)] {
                    let lines = wrap_path(ui, &path, width, &font, max_lines, max_chars);
                    assert!((1..=max_lines).contains(&lines.len()), "{lines:?}");
                    for line in &lines {
                        assert!(text_width(ui, line, &font) <= width, "{line}");
                    }
                    let shown = without_spaces(&lines.concat());
                    let tail = shown.strip_prefix("...").expect("a shortened path");
                    assert!(tail.ends_with("sample01.png"), "{lines:?}");
                    assert!(without_spaces(&path).ends_with(tail), "{lines:?}");
                }
            });
        });
    }

    #[test]
    fn compact_start_preserves_tail() {
        assert_eq!(
            compact_start("C:/books/series/page-001.png", 18),
            "...es/page-001.png"
        );
        assert_eq!(compact_start("short.png", 18), "short.png");
    }

    #[test]
    fn recent_path_label_limit_keeps_common_windows_paths_readable() {
        assert_eq!(
            compact_start(
                "C:/Users/guest/Pictures/wallpaper/sample01.png",
                RECENT_PATH_LABEL_CHARS
            ),
            "C:/Users/guest/Pictures/wallpaper/sample01.png"
        );
    }

    #[test]
    fn compact_start_for_two_lines_preserves_long_tail() {
        assert_eq!(
            compact_start_for_two_lines(
                "C:/Users/guest/Pictures/아주 긴 폴더 이름/wallpaper/sample01.png",
                34,
            ),
            "... 긴 폴더 이름/wallpaper/sample01.png"
        );
    }

    #[test]
    fn bookmark_display_uses_archive_separator() {
        for archive in ["C:/books/book.cbz", "C:/books/book.CBR", "C:/books/book.7z"] {
            assert_eq!(
                bookmark_display_parts(Some(archive), Some("chapter/page-001.jpg"), "ignored").full,
                format!("{archive} | chapter/page-001.jpg")
            );
        }
    }

    #[test]
    fn archive_bookmarks_show_utf8_names_saved_by_their_cp437_identity() {
        // `페이지-01.png` as stored for an archive without the UTF-8 flag.
        let identity = "φÄÿ∞¥┤∞ºÇ-01.png";
        let archive = bookmark_display_parts(Some("C:/books/book.cbz"), Some(identity), "");
        assert_eq!(archive.title, "페이지-01.png");
        assert_eq!(archive.full, "C:/books/book.cbz | 페이지-01.png");

        let folder = bookmark_display_parts(Some("C:/books/folder"), Some(identity), "");
        assert_eq!(folder.title, identity);
    }

    #[test]
    fn bookmark_display_parts_prioritize_file_name() {
        let folder = bookmark_display_parts(
            Some("C:/books/series"),
            Some("chapter/page-001.jpg"),
            "ignored",
        );
        assert_eq!(folder.title, "page-001.jpg");
        assert!(folder.context.contains("series"));

        let archive = bookmark_display_parts(
            Some("C:/books/book.cbz"),
            Some("chapter/page-001.jpg"),
            "ignored",
        );
        assert_eq!(archive.title, "page-001.jpg");
        assert_eq!(archive.context, "C:/books/book.cbz");
    }

    #[test]
    fn bookmark_display_combines_folder_and_page_name() {
        let display = bookmark_display_parts(
            Some("C:/books/series"),
            Some("chapter/page-001.jpg"),
            "ignored",
        )
        .full;
        assert!(
            display.ends_with("chapter\\page-001.jpg") || display.ends_with("chapter/page-001.jpg")
        );
    }

    #[test]
    fn bookmark_display_falls_back_without_page_name() {
        assert_eq!(
            bookmark_display_parts(Some("C:/books/series"), None, "p. 006").full,
            "C:/books/series"
        );
        assert_eq!(
            bookmark_display_parts(None, None, "cover.png").full,
            "cover.png"
        );
    }
}
