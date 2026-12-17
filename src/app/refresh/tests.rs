use super::{
    book_tracks_folder_files, folder_page_file_vanished, handle_refresh_result, remap_current_page,
    ticket_matches, RefreshAction, RefreshOutcome, RefreshTicket,
};
use crate::app::background_job::{BackgroundJob, BackgroundJobError};
use crate::app::OpenOrigin;
use crate::core::source::{open_source_from_path, BookSource, FolderSource};
use crate::core::worker::NavigationDirection;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

fn finish_refresh_job(
    job: &mut BackgroundJob<RefreshOutcome>,
) -> Result<RefreshOutcome, BackgroundJobError> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(result) = job.poll_detailed() {
            return result;
        }
        assert!(Instant::now() < deadline, "refresh job did not finish");
        std::thread::yield_now();
    }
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

fn folder_with(dir: &Path, names: &[&str]) -> FolderSource {
    for name in names {
        fs::write(dir.join(name), b"x").unwrap();
    }
    FolderSource::open(dir).unwrap()
}

#[test]
fn remap_keeps_surviving_page_at_shifted_index() {
    let dir = temp_test_dir("remap-survives");
    let old = folder_with(&dir, &["p1.jpg", "p2.jpg", "p3.jpg", "p4.jpg", "p5.jpg"]);

    // Current is p3 (index 2); delete a page before it so p3 shifts down by one.
    fs::remove_file(dir.join("p1.jpg")).unwrap();
    let new = old.refresh_snapshot().unwrap().unwrap();

    let remapped = remap_current_page(&old, new.as_ref(), 2, NavigationDirection::Forward);
    assert_eq!(new.page_name(remapped), Some("p3.jpg"));
    assert_eq!(remapped, 1);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn remap_current_deleted_forward_picks_next_neighbor() {
    let dir = temp_test_dir("remap-fwd");
    let old = folder_with(&dir, &["p1.jpg", "p2.jpg", "p3.jpg", "p4.jpg", "p5.jpg"]);

    fs::remove_file(dir.join("p3.jpg")).unwrap();
    let new = old.refresh_snapshot().unwrap().unwrap();

    let remapped = remap_current_page(&old, new.as_ref(), 2, NavigationDirection::Forward);
    assert_eq!(new.page_name(remapped), Some("p4.jpg"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn remap_current_deleted_backward_picks_previous_neighbor() {
    let dir = temp_test_dir("remap-bwd");
    let old = folder_with(&dir, &["p1.jpg", "p2.jpg", "p3.jpg", "p4.jpg", "p5.jpg"]);

    fs::remove_file(dir.join("p3.jpg")).unwrap();
    let new = old.refresh_snapshot().unwrap().unwrap();

    let remapped = remap_current_page(&old, new.as_ref(), 2, NavigationDirection::Backward);
    assert_eq!(new.page_name(remapped), Some("p2.jpg"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn remap_falls_to_earlier_side_when_everything_after_current_deleted() {
    let dir = temp_test_dir("remap-tail-gone");
    let old = folder_with(&dir, &["p1.jpg", "p2.jpg", "p3.jpg", "p4.jpg", "p5.jpg"]);

    for name in ["p3.jpg", "p4.jpg", "p5.jpg"] {
        fs::remove_file(dir.join(name)).unwrap();
    }
    let new = old.refresh_snapshot().unwrap().unwrap();

    // Forward from p3 finds nothing ahead, so it falls back to the earlier side.
    let remapped = remap_current_page(&old, new.as_ref(), 2, NavigationDirection::Forward);
    assert_eq!(new.page_name(remapped), Some("p2.jpg"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn remap_returns_zero_when_all_pages_replaced() {
    let dir = temp_test_dir("remap-all-replaced");
    let old = folder_with(&dir, &["p1.jpg", "p2.jpg", "p3.jpg"]);

    for name in ["p1.jpg", "p2.jpg", "p3.jpg"] {
        fs::remove_file(dir.join(name)).unwrap();
    }
    for name in ["q1.jpg", "q2.jpg", "q3.jpg"] {
        fs::write(dir.join(name), b"x").unwrap();
    }
    let new = old.refresh_snapshot().unwrap().unwrap();

    let remapped = remap_current_page(&old, new.as_ref(), 1, NavigationDirection::Forward);
    assert_eq!(remapped, 0);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn refresh_then_remap_reflects_new_count_and_stable_ids() {
    let dir = temp_test_dir("refresh-integration");
    let old = folder_with(&dir, &["p1.jpg", "p2.jpg", "p3.jpg", "p4.jpg", "p5.jpg"]);
    let id_p2 = old.page_id(1).unwrap();
    let id_p4 = old.page_id(3).unwrap();

    fs::remove_file(dir.join("p3.jpg")).unwrap();
    let new = old.refresh_snapshot().unwrap().unwrap();

    // Count drops by one; surviving ids keep their identity at shifted indices.
    assert_eq!(new.page_count(), 4);
    assert_eq!(new.page_index_for_id(id_p2), Some(1));
    assert_eq!(new.page_index_for_id(id_p4), Some(2));

    // Current was p3 (deleted); Forward remap lands on p4.
    let remapped = remap_current_page(&old, new.as_ref(), 2, NavigationDirection::Forward);
    assert_eq!(new.page_index_for_id(id_p4), Some(remapped));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn page_file_vanished_only_when_file_is_gone() {
    let dir = temp_test_dir("probe-vanished");
    let source = folder_with(&dir, &["p1.jpg", "p2.jpg"]);

    // Both files exist: a decode failure here is corruption, not a vanished file.
    assert!(!folder_page_file_vanished(&source, 0));
    assert!(!folder_page_file_vanished(&source, 1));

    // Delete the on-disk file for index 1 (snapshot still lists it).
    fs::remove_file(dir.join("p2.jpg")).unwrap();
    assert!(folder_page_file_vanished(&source, 1));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn ticket_matches_requires_book_path_and_instance() {
    let ticket = RefreshTicket {
        book_id: "folder:abc".to_owned(),
        opened_path: PathBuf::from("/books/one"),
        source_instance_id: 7,
    };

    assert!(ticket_matches(
        Some("folder:abc"),
        Some(Path::new("/books/one")),
        Some(7),
        &ticket,
    ));
    // Book swapped underneath.
    assert!(!ticket_matches(
        Some("folder:other"),
        Some(Path::new("/books/one")),
        Some(7),
        &ticket,
    ));
    // A newer snapshot already replaced this instance.
    assert!(!ticket_matches(
        Some("folder:abc"),
        Some(Path::new("/books/one")),
        Some(8),
        &ticket,
    ));
    // No book open.
    assert!(!ticket_matches(None, None, None, &ticket));
}

#[test]
fn stale_refresh_result_is_dropped_without_touching_inflight() {
    let stale = RefreshTicket {
        book_id: "folder:abc".to_owned(),
        opened_path: PathBuf::from("/books/one"),
        source_instance_id: 7,
    };
    let current = RefreshTicket {
        book_id: "folder:abc".to_owned(),
        opened_path: PathBuf::from("/books/one"),
        source_instance_id: 8,
    };
    let mut inflight = Some(current.clone());
    let action = handle_refresh_result(
        Ok(RefreshOutcome {
            ticket: stale,
            result: None,
        }),
        Some("folder:abc"),
        Some(Path::new("/books/one")),
        Some(8),
        &mut inflight,
    );
    assert!(matches!(action, RefreshAction::None));
    assert_eq!(inflight, Some(current));
}

#[test]
fn panicking_refresh_for_current_ticket_clears_inflight_and_reports_failure() {
    let ctx = egui::Context::default();
    let mut job = BackgroundJob::<RefreshOutcome>::default();
    job.request(&ctx, || panic!("synthetic refresh failure"));
    let polled = finish_refresh_job(&mut job);
    let ticket = RefreshTicket {
        book_id: "folder:abc".to_owned(),
        opened_path: PathBuf::from("/books/one"),
        source_instance_id: 7,
    };
    let mut inflight = Some(ticket);
    let action = handle_refresh_result(
        polled,
        Some("folder:abc"),
        Some(Path::new("/books/one")),
        Some(7),
        &mut inflight,
    );
    assert!(
        matches!(action, RefreshAction::Failed(message) if message == "Background read stopped unexpectedly")
    );
    assert!(inflight.is_none());
}

#[test]
fn stale_panicking_refresh_changes_nothing() {
    let ctx = egui::Context::default();
    let mut job = BackgroundJob::<RefreshOutcome>::default();
    job.request(&ctx, || panic!("synthetic stale refresh failure"));
    let polled = finish_refresh_job(&mut job);
    let stale = RefreshTicket {
        book_id: "folder:abc".to_owned(),
        opened_path: PathBuf::from("/books/one"),
        source_instance_id: 7,
    };
    let mut inflight = Some(stale.clone());
    let action = handle_refresh_result(
        polled,
        Some("folder:abc"),
        Some(Path::new("/books/one")),
        Some(8),
        &mut inflight,
    );
    assert!(matches!(action, RefreshAction::None));
    assert_eq!(inflight, Some(stale));
}

#[test]
fn refresh_start_failure_clears_inflight_without_reporting() {
    let ticket = RefreshTicket {
        book_id: "folder:abc".to_owned(),
        opened_path: PathBuf::from("/books/one"),
        source_instance_id: 7,
    };
    let mut inflight = Some(ticket);
    let action = handle_refresh_result(
        Err(BackgroundJobError::Start("denied".to_owned())),
        Some("folder:abc"),
        Some(Path::new("/books/one")),
        Some(7),
        &mut inflight,
    );
    assert!(matches!(action, RefreshAction::None));
    assert!(inflight.is_none());
}

#[test]
fn folder_files_are_tracked_for_folders_and_single_images_only() {
    assert!(book_tracks_folder_files(Some(OpenOrigin::Folder)));
    assert!(book_tracks_folder_files(Some(OpenOrigin::SingleImage)));
    assert!(!book_tracks_folder_files(Some(OpenOrigin::ZipCbz)));
    assert!(!book_tracks_folder_files(Some(OpenOrigin::PluginFile)));
    assert!(!book_tracks_folder_files(Some(OpenOrigin::PluginRemote)));
    assert!(!book_tracks_folder_files(None));
}

#[test]
fn single_image_book_refresh_follows_deleted_and_added_files() {
    let dir = temp_test_dir("single-image-refresh");
    for name in ["p1.jpg", "p2.jpg", "p3.jpg", "p4.jpg"] {
        fs::write(dir.join(name), b"x").unwrap();
    }
    let (old, page) = open_source_from_path(&dir.join("p3.jpg")).unwrap();
    assert_eq!((old.page_count(), page), (4, Some(2)));

    fs::remove_file(dir.join("p2.jpg")).unwrap();
    fs::write(dir.join("p5.jpg"), b"x").unwrap();
    let new = old.refresh_snapshot().unwrap().unwrap();

    assert_eq!(new.page_count(), 4);
    assert_eq!(new.book_id(), old.book_id());
    let current = remap_current_page(old.as_ref(), new.as_ref(), 2, NavigationDirection::Forward);
    assert_eq!(new.page_name(current), Some("p3.jpg"));

    let _ = fs::remove_dir_all(&dir);
}
