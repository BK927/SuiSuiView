use super::read_ahead::{consume_matching, ReadAhead};
#[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
use std::time::{Duration, Instant};
#[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
use suisuiview_foundation::{perf_trace, perf_trace::PerfField};
#[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
use suisuiview_source::source::PageReadHint;
use suisuiview_source::source::{PageId, SharedSource};

pub(super) struct SourcePageBytes(Vec<u8>);

impl AsRef<[u8]> for SourcePageBytes {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

pub(super) fn read_source_bytes(
    read_ahead: &mut Option<ReadAhead>,
    source: &SharedSource,
    book_id: &str,
    book_epoch: usize,
    page_id: PageId,
    index: usize,
) -> Result<SourcePageBytes, String> {
    consume_matching(read_ahead, book_id, book_epoch, page_id)
        .unwrap_or_else(|| {
            #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
            let read_hint = source.page_read_hint(index);
            #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
            let read_started = Instant::now();
            let read_result = source.read_page(index).map_err(|error| error.to_string());
            #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
            record_direct_page_read(
                index,
                book_epoch,
                read_started.elapsed(),
                read_result.is_ok(),
                read_hint,
            );
            read_result
        })
        .map(SourcePageBytes)
}

#[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
fn record_direct_page_read(
    index: usize,
    book_epoch: usize,
    duration: Duration,
    success: bool,
    hint: Option<PageReadHint>,
) {
    let hint = hint.unwrap_or_else(PageReadHint::unknown);
    perf_trace::record_duration_if_at_least(
        "page_read",
        duration,
        Duration::from_millis(25),
        &[
            PerfField::Usize("page", index),
            PerfField::Usize("book_epoch", book_epoch),
            PerfField::Bool("success", success),
            PerfField::Bool("read_ahead", false),
            PerfField::Bool("decode_ahead", false),
            PerfField::Str("source_kind", hint.source_kind.as_str()),
            PerfField::Str("compression_method", hint.compression_method.as_str()),
            PerfField::Str("compression_state", hint.compression_state()),
            PerfField::Usize("compressed_size", size_hint_to_usize(hint.compressed_size)),
            PerfField::Usize(
                "uncompressed_size",
                size_hint_to_usize(hint.uncompressed_size),
            ),
            PerfField::Usize("compression_ratio_milli", hint.compression_ratio_milli()),
        ],
    );
}

#[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
fn size_hint_to_usize(size: Option<u64>) -> usize {
    size.and_then(|size| usize::try_from(size).ok())
        .unwrap_or_default()
}
