//! Copying a page, the visible pages or a path. The current page is copied with
//! all its own pixels, however small the window shows it. Decoding a large photo
//! and handing it to the clipboard take a moment, so all copies run on a thread
//! of their own, one after the other: the one asked for last is the one that
//! stays on the clipboard.

use super::background_job::{BackgroundJob, Cancellation};
use super::worker_events::page_error_text;
use super::{platform, SuiSuiViewApp};
use crate::core::effects::{apply_effects_to_owned_image, ViewEffects};
use crate::core::source::SharedSource;
use crate::core::worker::{
    prepare_image_with_options, DecodeBackend, DecodeOptions, PageError, PreparedPage,
    MAX_ORIGINAL_TARGET_LONG_EDGE,
};
use egui::ColorImage;
use std::sync::Arc;
use std::time::Duration;
use suisuiview_foundation::limits::MAX_DECODED_IMAGE_BYTES;

/// Copying and closing at once is common, and the picture is wanted elsewhere.
const EXIT_WAIT: Duration = Duration::from_secs(5);

/// Ends with what to tell the reader.
pub(in crate::app) type CopyJob = BackgroundJob<String>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Copied {
    Whole,
    /// Too large to be decoded whole, so it is what the screen shows.
    Reduced,
    /// The file holds more than the preview the app can read.
    Preview,
}

struct PageToCopy {
    source: SharedSource,
    index: usize,
    /// The page as the app shows it, before corrections.
    shown: Arc<PreparedPage>,
    /// `shown` already has all the pixels.
    whole: bool,
    decode: DecodeOptions,
    effects: ViewEffects,
}

impl PageToCopy {
    fn image(self) -> Result<(ColorImage, Copied), PageError> {
        let shown = &self.shown;
        let is_drawing = matches!(
            shown.decode_backend,
            DecodeBackend::Resvg | DecodeBackend::PdfiumAi
        );
        let bytes = shown
            .original_width
            .saturating_mul(shown.original_height)
            .saturating_mul(4);
        let page = if self.whole {
            Some(Arc::clone(shown))
        } else if !is_drawing && bytes > MAX_DECODED_IMAGE_BYTES {
            None
        } else {
            let bytes = self
                .source
                .read_page(self.index)
                .map_err(|error| PageError::from(error.to_string()))?;
            // An archive that is deleted meanwhile must not be held open.
            drop(self.source);
            // A drawing has no pixels of its own, only the size it is drawn at.
            let long_edge = if is_drawing {
                self.shown.target_long_edge
            } else {
                MAX_ORIGINAL_TARGET_LONG_EDGE
            };
            match prepare_image_with_options(&bytes, long_edge, self.decode) {
                Ok(page) => Some(Arc::new(page)),
                Err(error) if is_too_large(&error) => None,
                Err(error) => return Err(error),
            }
        };
        let (page, copied) = match page {
            Some(page) => match page.decode_backend {
                DecodeBackend::CameraRawPreview | DecodeBackend::ClipPreview => {
                    (page, Copied::Preview)
                }
                _ => (page, Copied::Whole),
            },
            None => (self.shown, Copied::Reduced),
        };
        let image = apply_effects_to_owned_image(page.color_image(), self.effects);
        Ok((image, copied))
    }
}

/// Whether a page can only be decoded smaller than it is.
fn is_too_large(error: &PageError) -> bool {
    match error {
        PageError::DecodedTooLarge { .. } | PageError::PreparedTooLarge { .. } => true,
        PageError::FallbackFailed(failure) => is_too_large(&failure.fallback),
        _ => false,
    }
}

impl SuiSuiViewApp {
    fn start_copy(&mut self, work: impl FnOnce(&Cancellation) -> String + Send + 'static) {
        self.copy_job
            .request_cancellable(&self.egui_ctx, move |cancellation| work(&cancellation));
    }

    pub(in crate::app) fn poll_copy(&mut self) {
        match self.copy_job.poll() {
            Some(Ok(message)) => self.notify(message),
            Some(Err(error)) => {
                let failed = self
                    .i18n()
                    .with_vars("status.copy_page_failed", &[("error", error)]);
                self.notify(failed);
            }
            None => {}
        }
    }

    /// To be called while plugins still run: a page may come from one.
    pub(in crate::app) fn finish_copy_before_exit(&mut self) {
        self.copy_job.finish_within(EXIT_WAIT);
    }

    pub(in crate::app) fn copy_current_page_image(&mut self) {
        let i18n = self.i18n();
        let index = self.session.current_page;
        let shown = self
            .page_key_at(index, self.session.target_long_edge)
            .and_then(|key| self.best_page_key(key))
            .and_then(|key| self.session.decoded_pages.peek(&key).cloned());
        let (Some(source), Some(shown)) = (self.session.source.clone(), shown) else {
            self.notify(i18n.text("status.copy_page_not_ready"));
            return;
        };
        let options = self.decode_options();
        // A drawing is as sharp as it is drawn; its own size may be an icon's.
        let whole = !options.auto_crop_margins
            && (shown.decode_backend == DecodeBackend::Resvg
                || shown.image_size() == [shown.original_width, shown.original_height]);
        let page = PageToCopy {
            source,
            index,
            shown,
            whole,
            // Cut margins and enlargement belong to the screen, not the page.
            decode: DecodeOptions {
                auto_crop_margins: false,
                allow_display_upscale: false,
                ..options
            },
            effects: self.display_effects(),
        };
        if !whole {
            self.notify(i18n.text("status.copy_page_working"));
        }
        self.start_copy(move |cancellation| {
            let copied = page.image().and_then(|(image, copied)| {
                // Another copy was asked for meanwhile.
                if !cancellation.cancelled() {
                    platform::copy_color_image_to_clipboard(&image).map_err(PageError::from)?;
                }
                Ok(copied)
            });
            // Another page may be on the screen by now, so name this one.
            let number = ("page", (index + 1).to_string());
            match copied {
                Ok(Copied::Whole) => i18n.with_vars("status.copy_page_done", &[number]),
                Ok(Copied::Reduced) => i18n.with_vars("status.copy_page_reduced", &[number]),
                Ok(Copied::Preview) => i18n.with_vars("status.copy_page_preview", &[number]),
                Err(error) => {
                    let error = page_error_text(&error, i18n);
                    i18n.with_vars("status.copy_page_failed", &[("error", error)])
                }
            }
        });
    }

    pub(in crate::app) fn copy_current_spread_image(&mut self) {
        let i18n = self.i18n();
        let indices = self.spread_indices();
        let Some(image) = self.compose_spread_image(&indices, self.session.target_long_edge) else {
            self.notify(i18n.text("status.copy_display_not_ready"));
            return;
        };
        self.start_copy(
            move |_| match platform::copy_color_image_to_clipboard(&image) {
                Ok(()) => i18n.text("status.copy_display_done"),
                Err(error) => i18n.with_vars("status.copy_display_failed", &[("error", error)]),
            },
        );
    }

    pub(in crate::app) fn copy_current_path(&mut self) {
        let i18n = self.i18n();
        let page = self.session.current_page;
        let Some(text) = self
            .session
            .source
            .as_ref()
            .and_then(|source| source.page_display_path(page))
        else {
            self.notify(i18n.text("status.copy_path_none"));
            return;
        };
        self.start_copy(move |_| match platform::copy_text_to_clipboard(&text) {
            Ok(()) => i18n.text("status.copy_path_done"),
            Err(error) => i18n.with_vars("status.copy_path_failed", &[("error", error)]),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::{Copied, PageToCopy};
    use crate::core::effects::ViewEffects;
    use crate::core::source::{BookSource, SourceError};
    use crate::core::worker::{prepare_image_with_options, DecodeOptions};
    use std::path::Path;
    use std::sync::Arc;

    struct OnePhoto(Vec<u8>);

    impl BookSource for OnePhoto {
        fn title(&self) -> &str {
            "photo"
        }

        fn source_path(&self) -> &Path {
            Path::new("photo.png")
        }

        fn book_id(&self) -> &str {
            "photo"
        }

        fn page_count(&self) -> usize {
            1
        }

        fn page_name(&self, index: usize) -> Option<&str> {
            (index == 0).then_some("photo.png")
        }

        fn read_page(&self, _index: usize) -> Result<Vec<u8>, SourceError> {
            Ok(self.0.clone())
        }
    }

    /// The window shows it at 1024 pixels with its margins cut.
    #[test]
    fn a_large_photo_is_copied_with_all_its_pixels() {
        let mut photo = image::RgbImage::from_pixel(1600, 1200, image::Rgb([255; 3]));
        for y in 300..900 {
            for x in 400..1200 {
                photo.put_pixel(x, y, image::Rgb([20, 90, 160]));
            }
        }
        let mut png = std::io::Cursor::new(Vec::new());
        photo.write_to(&mut png, image::ImageFormat::Png).unwrap();
        let png = png.into_inner();
        let cropped = DecodeOptions {
            auto_crop_margins: true,
            ..DecodeOptions::default()
        };
        let shown = Arc::new(prepare_image_with_options(&png, 1024, cropped).unwrap());
        assert!(shown.original_width < 1600);
        let copy = |quadrants| {
            let mut effects = ViewEffects::default();
            effects.transform.rotation_quadrants = quadrants;
            PageToCopy {
                source: Arc::new(OnePhoto(png.clone())),
                index: 0,
                shown: Arc::clone(&shown),
                whole: false,
                decode: DecodeOptions::default(),
                effects,
            }
            .image()
            .unwrap()
        };
        let (image, copied) = copy(0);
        assert_eq!((image.size, copied), ([1600, 1200], Copied::Whole));
        assert_eq!(image.pixels[0], egui::Color32::WHITE);
        assert_eq!(copy(1).0.size, [1200, 1600]);
    }

    /// Decoders report it in several ways, so the size known before decides.
    #[test]
    fn a_page_too_large_to_decode_is_copied_as_shown() {
        let mut shown = crate::app::test_app::dummy_page(1024);
        let page = Arc::make_mut(&mut shown);
        page.original_width = 12_000;
        page.original_height = 9_000;
        let copy = PageToCopy {
            source: Arc::new(OnePhoto(b"never read".to_vec())),
            index: 0,
            shown,
            whole: false,
            decode: DecodeOptions::default(),
            effects: ViewEffects::default(),
        };
        let (image, copied) = copy.image().unwrap();
        assert_eq!((image.size, copied), ([1, 1], Copied::Reduced));
    }
}
