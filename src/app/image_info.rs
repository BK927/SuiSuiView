use super::background_job::{BackgroundJob, BackgroundJobError};
use super::SuiSuiViewApp;
use crate::core::image_info::{analyze_image_info, ImageInfo};
use crate::core::source::SharedSource;
use std::sync::Arc;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ImageInfoKey {
    book_id: String,
    source_instance_id: u64,
    page: usize,
}

impl ImageInfoKey {
    fn new(book_id: String, source_instance_id: u64, page: usize) -> Self {
        Self {
            book_id,
            source_instance_id,
            page,
        }
    }
}

#[derive(Debug, Clone)]
pub(super) enum ImageInfoStatus {
    Empty,
    Loading,
    Ready(Arc<ImageInfo>),
    Failed(String),
}

#[derive(Debug)]
struct ImageInfoEvent {
    key: ImageInfoKey,
    result: Result<Arc<ImageInfo>, String>,
}

pub(super) struct ImageInfoState {
    job: BackgroundJob<ImageInfoEvent>,
    inflight: Option<ImageInfoKey>,
    cached: Option<(ImageInfoKey, Result<Arc<ImageInfo>, String>)>,
}

impl ImageInfoState {
    pub(super) fn new() -> Self {
        Self {
            job: BackgroundJob::default(),
            inflight: None,
            cached: None,
        }
    }

    fn request(&mut self, ctx: &egui::Context, source: SharedSource, key: ImageInfoKey) {
        if self.inflight.as_ref() == Some(&key) {
            return;
        }
        self.inflight = Some(key.clone());
        self.job.request(ctx, move || {
            let result = source
                .read_page(key.page)
                .map_err(|error| error.to_string())
                .and_then(|bytes| analyze_image_info(&bytes).map(Arc::new));
            ImageInfoEvent { key, result }
        });
    }

    fn drain(&mut self, active_key: &ImageInfoKey) {
        if let Some(result) = self.job.poll_detailed() {
            self.accept_result(active_key, result);
        }
    }

    fn accept_result(
        &mut self,
        active_key: &ImageInfoKey,
        result: Result<ImageInfoEvent, BackgroundJobError>,
    ) {
        match result {
            Ok(event) => self.accept_event(active_key, event),
            Err(error) => {
                let Some(failed_key) = self.inflight.take() else {
                    return;
                };
                if &failed_key == active_key {
                    let message = match error {
                        BackgroundJobError::Start(message) => message,
                        BackgroundJobError::Stopped => {
                            "Background read stopped unexpectedly".to_owned()
                        }
                    };
                    self.cached = Some((failed_key, Err(message)));
                }
            }
        }
    }

    fn status(&self, key: &ImageInfoKey) -> Option<ImageInfoStatus> {
        let (cached_key, result) = self.cached.as_ref()?;
        if cached_key != key {
            return None;
        }
        Some(match result {
            Ok(info) => ImageInfoStatus::Ready(info.clone()),
            Err(error) => ImageInfoStatus::Failed(error.clone()),
        })
    }

    /// Drops the cached result and a request still waiting to run, with the
    /// book source it holds; a read already running cannot be cut off.
    pub(super) fn clear(&mut self) {
        if self.inflight.is_none() && self.cached.is_none() && !self.job.pending() {
            return;
        }
        self.job.cancel();
        self.inflight = None;
        self.cached = None;
    }

    fn accept_event(&mut self, active_key: &ImageInfoKey, event: ImageInfoEvent) {
        if self.inflight.as_ref() == Some(&event.key) {
            self.inflight = None;
        }
        if &event.key == active_key {
            self.cached = Some((event.key, event.result));
        }
    }
}

impl SuiSuiViewApp {
    pub(super) fn current_image_info_status(&mut self, ctx: &egui::Context) -> ImageInfoStatus {
        let Some(source) = self.session.source.clone() else {
            self.image_info.clear();
            return ImageInfoStatus::Empty;
        };
        let Some(book_id) = self.session.book_id.clone() else {
            self.image_info.clear();
            return ImageInfoStatus::Empty;
        };

        let key = ImageInfoKey::new(
            book_id,
            source.source_instance_id(),
            self.session.current_page,
        );
        self.image_info.drain(&key);
        if let Some(status) = self.image_info.status(&key) {
            return status;
        }

        self.image_info.request(ctx, source, key);
        ImageInfoStatus::Loading
    }
}

#[cfg(test)]
mod tests {
    use super::{ImageInfoEvent, ImageInfoKey, ImageInfoState, ImageInfoStatus};
    use crate::core::source::{BookSource, SharedSource, SourceError};
    use crossbeam_channel::bounded;
    use std::path::Path;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    struct PanickingImageSource;

    impl BookSource for PanickingImageSource {
        fn title(&self) -> &str {
            "panicking"
        }

        fn source_path(&self) -> &Path {
            Path::new("panicking")
        }

        fn book_id(&self) -> &str {
            "book-a"
        }

        fn page_count(&self) -> usize {
            1
        }

        fn page_name(&self, _index: usize) -> Option<&str> {
            Some("page.png")
        }

        fn read_page(&self, _index: usize) -> Result<Vec<u8>, SourceError> {
            panic!("synthetic image info failure")
        }
    }

    struct GatedImageSource {
        started: crossbeam_channel::Sender<()>,
        release: crossbeam_channel::Receiver<()>,
    }

    impl BookSource for GatedImageSource {
        fn title(&self) -> &str {
            "gated"
        }

        fn source_path(&self) -> &Path {
            Path::new("gated")
        }

        fn book_id(&self) -> &str {
            "book-a"
        }

        fn page_count(&self) -> usize {
            2
        }

        fn page_name(&self, index: usize) -> Option<&str> {
            match index {
                0 => Some("old.png"),
                1 => Some("new.png"),
                _ => None,
            }
        }

        fn read_page(&self, index: usize) -> Result<Vec<u8>, SourceError> {
            if index == 0 {
                let _ = self.started.send(());
                let _ = self.release.recv();
            }
            Ok(Vec::new())
        }
    }

    #[test]
    fn image_info_key_distinguishes_book_and_page() {
        assert_ne!(
            ImageInfoKey::new("book-a".to_owned(), 1, 1),
            ImageInfoKey::new("book-b".to_owned(), 1, 1)
        );
        assert_ne!(
            ImageInfoKey::new("book-a".to_owned(), 1, 1),
            ImageInfoKey::new("book-a".to_owned(), 1, 2)
        );
    }

    #[test]
    fn stale_image_info_event_is_ignored() {
        let mut state = ImageInfoState::new();
        let active = ImageInfoKey::new("book-a".to_owned(), 1, 1);
        let stale = ImageInfoKey::new("book-a".to_owned(), 1, 0);

        state.accept_event(
            &active,
            ImageInfoEvent {
                key: stale,
                result: Err("stale".to_owned()),
            },
        );

        assert!(state.status(&active).is_none());
    }

    #[test]
    fn active_image_info_event_is_cached() {
        let mut state = ImageInfoState::new();
        let active = ImageInfoKey::new("book-a".to_owned(), 1, 1);

        state.accept_event(
            &active,
            ImageInfoEvent {
                key: active.clone(),
                result: Err("failed".to_owned()),
            },
        );

        assert!(state.status(&active).is_some());
    }

    #[test]
    fn refreshed_source_rejects_cached_and_late_info_at_the_same_index() {
        let mut state = ImageInfoState::new();
        let old = ImageInfoKey::new("book-a".to_owned(), 1, 0);
        let refreshed = ImageInfoKey::new("book-a".to_owned(), 2, 0);
        state.accept_event(
            &old,
            ImageInfoEvent {
                key: old.clone(),
                result: Err("old image".into()),
            },
        );
        assert!(state.status(&old).is_some());
        assert!(state.status(&refreshed).is_none());
        state.inflight = Some(refreshed.clone());
        state.accept_event(
            &refreshed,
            ImageInfoEvent {
                key: old,
                result: Err("late old image".into()),
            },
        );
        assert_eq!(state.inflight.as_ref(), Some(&refreshed));
        assert!(state.status(&refreshed).is_none());
        state.accept_event(
            &refreshed,
            ImageInfoEvent {
                key: refreshed.clone(),
                result: Err("new image".into()),
            },
        );
        assert!(
            matches!(state.status(&refreshed), Some(super::ImageInfoStatus::Failed(message)) if message == "new image")
        );
    }

    #[test]
    fn panicking_image_info_request_clears_inflight_and_reports_failure() {
        let ctx = egui::Context::default();
        let mut state = ImageInfoState::new();
        let key = ImageInfoKey::new("book-a".to_owned(), 1, 0);
        let source: SharedSource = Arc::new(PanickingImageSource);
        state.request(&ctx, source, key.clone());
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            state.drain(&key);
            if let Some(status) = state.status(&key) {
                assert!(matches!(
                    status,
                    ImageInfoStatus::Failed(message)
                        if message == "Background read stopped unexpectedly"
                ));
                break;
            }
            assert!(Instant::now() < deadline, "image info panic did not finish");
            std::thread::yield_now();
        }
        assert!(state.inflight.is_none());
        assert!(!state.job.pending());
    }

    #[test]
    fn superseding_image_info_key_ignores_the_old_result() {
        let ctx = egui::Context::default();
        let (started_tx, started_rx) = bounded(1);
        let (release_tx, release_rx) = bounded(1);
        let source: SharedSource = Arc::new(GatedImageSource {
            started: started_tx,
            release: release_rx,
        });
        let mut state = ImageInfoState::new();
        let old_key = ImageInfoKey::new("book-a".to_owned(), 1, 0);
        let new_key = ImageInfoKey::new("book-a".to_owned(), 1, 1);

        state.request(&ctx, source.clone(), old_key.clone());
        started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        state.request(&ctx, source, new_key.clone());
        assert_eq!(state.inflight.as_ref(), Some(&new_key));

        release_tx.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            state.drain(&new_key);
            if state.status(&new_key).is_some() {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "replacement image info did not finish"
            );
            std::thread::yield_now();
        }
        assert!(state.status(&old_key).is_none());
        assert!(state.inflight.is_none());
    }

    /// Parks a request behind one whose read is running and returns the
    /// parked request's own source. The running read keeps the job's slot
    /// until it is polled, so the second request waits in the queue.
    fn park_request(
        state: &mut ImageInfoState,
        ctx: &egui::Context,
        running: &SharedSource,
    ) -> SharedSource {
        state.request(
            ctx,
            running.clone(),
            ImageInfoKey::new("book-a".to_owned(), 1, 0),
        );
        let parked: SharedSource = Arc::new(PanickingImageSource);
        state.request(
            ctx,
            parked.clone(),
            ImageInfoKey::new("book-a".to_owned(), 1, 1),
        );
        assert_eq!(Arc::strong_count(&parked), 2, "the request is parked");
        parked
    }

    #[test]
    fn a_parked_image_info_request_lets_go_of_its_book() {
        use crate::app::runtime::{AppRuntime, StartupReveal};
        use crate::app::{OpenOrigin, SuiSuiViewApp};
        use crate::core::state::StateStore;

        let ctx = egui::Context::default();
        let (started_tx, _started_rx) = bounded(4);
        let (release_tx, release_rx) = bounded(4);
        let running: SharedSource = Arc::new(GatedImageSource {
            started: started_tx,
            release: release_rx,
        });

        let mut state = ImageInfoState::new();
        let parked = park_request(&mut state, &ctx, &running);
        state.clear();
        assert_eq!(Arc::strong_count(&parked), 1);

        let dir = std::env::temp_dir().join(format!(
            "suisuiview-image-info-release-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let mut app = SuiSuiViewApp::new(
            AppRuntime::new(ctx.clone(), StartupReveal::HostManaged),
            StateStore::open_in(&dir),
            None,
            None,
            None,
        );
        let parked = park_request(&mut app.image_info, &ctx, &running);
        let _pending = app.release_handles_for_delete(&dir.join("book.cbz"), OpenOrigin::ZipCbz);
        assert_eq!(Arc::strong_count(&parked), 1, "delete releases it");

        let parked = park_request(&mut app.image_info, &ctx, &running);
        app.replace_session(None);
        assert_eq!(Arc::strong_count(&parked), 1, "closing releases it");

        for _ in 0..3 {
            let _ = release_tx.send(());
        }
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
