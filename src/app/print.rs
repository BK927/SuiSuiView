//! Printing the page or spread on screen through the Windows print dialog.
//!
//! The dialog, the decode at printer resolution and the GDI output all run
//! on one print thread: the UI keeps painting, and the slideshow waits while
//! the job is open. Pages are decoded again from the book (not taken from
//! the display caches) at most at the printable area's size, composited on
//! white, and fitted to the printable area with their aspect ratio kept; a
//! spread keeps its on-screen order and shares one height. The view's
//! rotation, flips and effects are not applied, and no color management is
//! done: Windows and the driver map sRGB as for any other document.

use super::background_job::{BackgroundJob, BackgroundJobError};
use super::SuiSuiViewApp;

/// One page's place on the sheet, in printer pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::app) struct PrintRect {
    pub(in crate::app) x: i32,
    pub(in crate::app) y: i32,
    pub(in crate::app) width: i32,
    pub(in crate::app) height: i32,
}

#[derive(Debug)]
pub(in crate::app) enum PrintOutcome {
    Printed,
    Cancelled,
    Failed(String),
}

#[derive(Default)]
pub(in crate::app) struct PrintJob {
    outcome: BackgroundJob<PrintOutcome>,
}

impl PrintJob {
    fn is_open(&self) -> bool {
        self.outcome.pending()
    }

    fn start(
        &mut self,
        ctx: &egui::Context,
        work: impl FnOnce() -> PrintOutcome + Send + 'static,
    ) -> bool {
        if self.outcome.pending() {
            return false;
        }
        self.outcome.request(ctx, work);
        true
    }

    fn poll(&mut self) -> Option<Result<PrintOutcome, BackgroundJobError>> {
        self.outcome.poll_detailed()
    }
}

fn print_job_outcome(
    result: Result<PrintOutcome, BackgroundJobError>,
) -> Result<PrintOutcome, String> {
    match result {
        Ok(outcome) => Ok(outcome),
        Err(BackgroundJobError::Start(error)) => Err(error),
        Err(BackgroundJobError::Stopped) => {
            Ok(PrintOutcome::Failed("the print job stopped".to_owned()))
        }
    }
}

/// Places the pages of a spread side by side, in the order given, all at
/// one height, and scales the group to fit an area of `area` printer pixels
/// with its aspect ratio kept, centred. `dpi` corrects for printers whose
/// pixels are not square. Pages without a size are skipped.
pub(in crate::app) fn fit_pages(
    pages: &[(u32, u32)],
    area: (i32, i32),
    dpi: (i32, i32),
) -> Vec<PrintRect> {
    let pages: Vec<(f64, f64)> = pages
        .iter()
        .filter(|(width, height)| *width > 0 && *height > 0)
        .map(|&(width, height)| (f64::from(width), f64::from(height)))
        .collect();
    if pages.is_empty() || area.0 <= 0 || area.1 <= 0 {
        return Vec::new();
    }
    let dpi_x = f64::from(dpi.0.max(1));
    let dpi_y = f64::from(dpi.1.max(1));
    // Work in inches so non-square printer pixels keep the page's shape.
    let area_width = f64::from(area.0) / dpi_x;
    let area_height = f64::from(area.1) / dpi_y;
    // Each page at height 1: its width is its aspect ratio.
    let total_width: f64 = pages.iter().map(|(width, height)| width / height).sum();
    let height = (area_width / total_width).min(area_height);
    let left = (area_width - total_width * height) / 2.0;
    let top = (area_height - height) / 2.0;
    let mut edge = left;
    pages
        .iter()
        .map(|(width, page_height)| {
            let next = edge + width / page_height * height;
            // Round shared edges once, so neighbouring pages neither overlap
            // nor leave a hairline between them.
            let x0 = (edge * dpi_x).round() as i32;
            let x1 = (next * dpi_x).round() as i32;
            let y0 = (top * dpi_y).round() as i32;
            let y1 = ((top + height) * dpi_y).round() as i32;
            edge = next;
            PrintRect {
                x: x0,
                y: y0,
                width: (x1 - x0).max(1),
                height: (y1 - y0).max(1),
            }
        })
        .collect()
}

/// RGBA (straight alpha) to GDI's BGRX, composited on white paper.
pub(in crate::app) fn rgba_to_bgrx_on_white(rgba: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(rgba.len());
    for pixel in rgba.as_chunks::<4>().0 {
        let alpha = u32::from(pixel[3]);
        let over_white = |channel: u8| -> u8 {
            ((u32::from(channel) * alpha + 255 * (255 - alpha) + 127) / 255) as u8
        };
        out.extend_from_slice(&[
            over_white(pixel[2]),
            over_white(pixel[1]),
            over_white(pixel[0]),
            0,
        ]);
    }
    out
}

impl SuiSuiViewApp {
    /// Is a print dialog or print job open.
    pub(in crate::app) fn print_dialog_open(&self) -> bool {
        self.print_job.is_open()
    }

    pub(in crate::app) fn poll_print_job(&mut self) {
        let Some(result) = self.print_job.poll() else {
            return;
        };
        let outcome = match print_job_outcome(result) {
            Ok(outcome) => outcome,
            Err(error) => {
                let i18n = self.i18n();
                self.notify(i18n.with_vars("status.print.failed", &[("error", error)]));
                return;
            }
        };
        let i18n = self.i18n();
        match outcome {
            PrintOutcome::Printed => self.notify(i18n.text("status.print.done")),
            PrintOutcome::Cancelled => self.set_status(i18n.text("status.print.cancelled")),
            PrintOutcome::Failed(error) => {
                self.notify(i18n.with_vars("status.print.failed", &[("error", error)]))
            }
        }
    }

    pub(in crate::app) fn print_current_view(&mut self) {
        let i18n = self.i18n();
        if self.print_job.is_open() {
            return;
        }
        let Some(source) = self.session.source.clone() else {
            self.notify(i18n.text("status.no_current_book"));
            return;
        };
        #[cfg(target_os = "windows")]
        {
            let Some(owner) = super::window::main_window_handle() else {
                self.notify(i18n.with_vars(
                    "status.print.failed",
                    &[("error", "no main window".to_owned())],
                ));
                return;
            };
            let spread = if self.view_mode == super::ViewMode::VerticalStrip {
                vec![self.session.current_page]
            } else {
                self.spread_indices()
            };
            let current = self.session.current_page;
            let document = format!(
                "{} - {}",
                source.title(),
                spread
                    .iter()
                    .map(|index| (index + 1).to_string())
                    .collect::<Vec<_>>()
                    .join("-")
            );
            let mut decode = self.decode_options();
            // Auto-crop is display-only; printing renders the uncropped page,
            // matching rotation, flips and effects above.
            decode.auto_crop_margins = false;
            let _ = self.print_job.start(&self.egui_ctx, move || {
                windows::run(owner, &source, &spread, current, &document, decode)
            });
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = source;
            self.notify(i18n.text("status.print.unavailable"));
        }
    }
}

#[cfg(target_os = "windows")]
mod windows {
    use super::{fit_pages, rgba_to_bgrx_on_white, PrintOutcome};
    use crate::app::platform::{ComApartment, PrintImage, Printer};
    use crate::core::source::SharedSource;
    use crate::core::worker::{
        prepare_image_with_options, DecodeOptions, MAX_ORIGINAL_TARGET_LONG_EDGE,
    };

    pub(super) fn run(
        owner: isize,
        source: &SharedSource,
        spread: &[usize],
        current: usize,
        document: &str,
        decode: DecodeOptions,
    ) -> PrintOutcome {
        let _com = ComApartment::enter();
        let printer = match Printer::choose(owner, spread.len() > 1) {
            Ok(Some(printer)) => printer,
            Ok(None) => return PrintOutcome::Cancelled,
            Err(error) => return PrintOutcome::Failed(error),
        };
        let pages: Vec<usize> = if printer.current_page_only() {
            vec![current]
        } else {
            spread.to_vec()
        };
        let area = printer.area();
        // No page needs more pixels than the whole printable area has.
        let target = (area.width.max(area.height).max(1) as u32).min(MAX_ORIGINAL_TARGET_LONG_EDGE);
        let mut images = Vec::with_capacity(pages.len());
        for index in pages {
            let bytes = match source.read_page(index) {
                Ok(bytes) => bytes,
                Err(error) => return PrintOutcome::Failed(error.to_string()),
            };
            let page = match prepare_image_with_options(&bytes, target, decode) {
                Ok(page) => page,
                Err(error) => return PrintOutcome::Failed(error.to_string()),
            };
            let rgba = page
                .pixels
                .to_rgba_vec(page.display_width, page.display_height);
            images.push(PrintImage {
                width: page.display_width as u32,
                height: page.display_height as u32,
                bgrx: rgba_to_bgrx_on_white(&rgba),
            });
        }
        let sizes: Vec<(u32, u32)> = images
            .iter()
            .map(|image| (image.width, image.height))
            .collect();
        let rects = fit_pages(&sizes, (area.width, area.height), (area.dpi_x, area.dpi_y));
        let sheet: Vec<_> = rects.into_iter().zip(images).collect();
        match printer.print(document, &sheet) {
            Ok(()) => PrintOutcome::Printed,
            Err(error) => PrintOutcome::Failed(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        fit_pages, print_job_outcome, rgba_to_bgrx_on_white, PrintJob, PrintOutcome, PrintRect,
    };
    use crate::app::background_job::BackgroundJobError;
    use crossbeam_channel::bounded;
    use std::time::{Duration, Instant};

    fn finish_print_job(job: &mut PrintJob) -> Result<PrintOutcome, BackgroundJobError> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(result) = job.poll() {
                return result;
            }
            assert!(Instant::now() < deadline, "print job did not finish");
            std::thread::yield_now();
        }
    }

    #[test]
    fn a_portrait_page_fills_the_height_of_a_portrait_sheet() {
        // A4 at 600 dpi minus margins, and a 2:3 page.
        let rects = fit_pages(&[(1000, 1500)], (4800, 6800), (600, 600));
        assert_eq!(
            rects,
            vec![PrintRect {
                x: 133,
                y: 0,
                width: 4534,
                height: 6800
            }]
        );
    }

    #[test]
    fn a_wide_page_fills_the_width_and_is_centred_vertically() {
        let rects = fit_pages(&[(3000, 1000)], (3000, 3000), (300, 300));
        assert_eq!(
            rects,
            vec![PrintRect {
                x: 0,
                y: 1000,
                width: 3000,
                height: 1000
            }]
        );
    }

    #[test]
    fn a_spread_shares_one_height_and_its_pages_touch() {
        // Pages of different sizes are scaled to one height, in order.
        let rects = fit_pages(&[(800, 1200), (400, 600)], (6000, 4000), (600, 600));
        assert_eq!(rects.len(), 2);
        assert_eq!(rects[0].height, rects[1].height);
        assert_eq!(rects[0].width, rects[1].width);
        assert_eq!(rects[0].x + rects[0].width, rects[1].x);
        let total = rects[1].x + rects[1].width - rects[0].x;
        // 2 * (2/3) * 4000 wide, centred in 6000.
        assert_eq!(total, 5334);
        assert_eq!(rects[0].x, 333);
    }

    #[test]
    fn non_square_printer_pixels_keep_the_page_shape() {
        // 600 x 300 dpi: one inch is 600 pixels across but 300 down.
        let rects = fit_pages(&[(1000, 1000)], (3000, 3000), (600, 300));
        let rect = rects[0];
        // The area is 5 x 10 inches, so a square page is 5 inches each way.
        assert_eq!((rect.width, rect.height), (3000, 1500));
        assert_eq!(rect.y, 750);
    }

    #[test]
    fn nothing_to_place_gives_no_rectangles() {
        assert!(fit_pages(&[], (100, 100), (96, 96)).is_empty());
        assert!(fit_pages(&[(0, 10)], (100, 100), (96, 96)).is_empty());
        assert!(fit_pages(&[(10, 10)], (0, 100), (96, 96)).is_empty());
    }

    #[test]
    fn transparent_pixels_print_as_white_paper() {
        let rgba = [255, 0, 0, 255, 0, 0, 255, 0, 0, 0, 0, 128];
        assert_eq!(
            rgba_to_bgrx_on_white(&rgba),
            vec![0, 0, 255, 0, 255, 255, 255, 0, 127, 127, 127, 0]
        );
    }

    #[test]
    fn print_job_refuses_a_second_start_while_open() {
        let ctx = egui::Context::default();
        let mut job = PrintJob::default();
        let (started_tx, started_rx) = bounded(1);
        let (release_tx, release_rx) = bounded(1);
        assert!(job.start(&ctx, move || {
            started_tx.send(()).unwrap();
            release_rx.recv().unwrap();
            PrintOutcome::Printed
        }));
        started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(job.is_open());
        assert!(!job.start(&ctx, || PrintOutcome::Cancelled));
        release_tx.send(()).unwrap();
        assert!(matches!(
            finish_print_job(&mut job),
            Ok(PrintOutcome::Printed)
        ));
        assert!(!job.is_open());
    }

    #[test]
    fn panicking_print_job_reports_the_existing_stopped_message() {
        let ctx = egui::Context::default();
        let mut job = PrintJob::default();
        assert!(job.start(&ctx, || panic!("synthetic print failure")));
        assert!(matches!(
            print_job_outcome(finish_print_job(&mut job)),
            Ok(PrintOutcome::Failed(message)) if message == "the print job stopped"
        ));
        assert!(matches!(
            print_job_outcome(Err(BackgroundJobError::Start("denied".to_owned()))),
            Err(message) if message == "denied"
        ));
        assert!(!job.is_open());
    }
}
