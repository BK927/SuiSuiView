//! Book-record reads through the per-store cache, and flushing the buffered
//! automatic positions.
//!
//! The struct and the persisted types live in the parent module; the other
//! `impl StateStore` blocks are `store.rs`, `persistence.rs` (transactions)
//! and `bookmarks.rs`.

use super::storage::records;
use super::{BookRecord, StateStore};
#[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
use std::time::Instant;
#[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
use suisuiview_foundation::perf_trace::{self, PerfField};

impl StateStore {
    pub(super) fn read_book_record(&self, book_id: &str) -> Option<BookRecord> {
        let _stall_scope = suisuiview_foundation::stall_trace::scope(
            suisuiview_foundation::stall_trace::Stage::ReadBookRecord,
        );
        if self.book_redirected(book_id) {
            self.books.borrow_mut().records.remove(book_id);
            return None;
        }
        if let Some(pending) = self.pending_books.get(book_id) {
            return Some(pending.clone());
        }
        if let Some(record) = self.books.borrow().records.get(book_id) {
            return Some(record.clone());
        }
        // A completed scan means every record is already here, so a miss is a
        // book that does not exist rather than one not read yet.
        if self.books.borrow().all_loaded {
            return None;
        }
        let record = self
            .db
            .read(|tx| Ok(records::read_record(tx, book_id)?))
            .ok()??;
        self.books
            .borrow_mut()
            .records
            .insert(record.book_id.clone(), record.clone());
        Some(record)
    }

    /// Whether `book_id` was retired by a re-key. An unreadable database
    /// counts as not redirected; the read that follows reports nothing either.
    pub(super) fn book_redirected(&self, book_id: &str) -> bool {
        let _stall_scope = suisuiview_foundation::stall_trace::scope(
            suisuiview_foundation::stall_trace::Stage::RedirectMetadata,
        );
        self.db
            .read(|tx| Ok(records::read_redirect(tx, book_id)?))
            .is_ok_and(|redirect| redirect.is_some())
    }

    pub(super) fn read_book_record_for_bookmarks(
        &self,
        book_id: &str,
    ) -> std::io::Result<Option<BookRecord>> {
        let pending = self.pending_books.get(book_id);
        self.db.read(|tx| {
            if records::read_redirect(tx, book_id)?.is_some() {
                return Ok(None);
            }
            if let Some(record) = pending {
                return Ok(Some(record.clone()));
            }
            Ok(records::read_record(tx, book_id)?)
        })
    }

    /// Read every book record once, then leave `records` complete so later
    /// whole-library questions stay in memory.
    pub(super) fn ensure_all_book_records_loaded(&self) -> std::io::Result<()> {
        let _stall_scope = suisuiview_foundation::stall_trace::scope(
            suisuiview_foundation::stall_trace::Stage::ScanBookRecords,
        );
        if !self.books.borrow().all_loaded {
            #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
            let started = Instant::now();
            let all = self.db.read(|tx| Ok(records::read_all_records(tx)?))?;
            #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
            let scanned = all.len();
            let mut books = self.books.borrow_mut();
            books.records = all
                .into_iter()
                .map(|record| (record.book_id.clone(), record))
                .collect();
            books.all_loaded = true;
            // Once per run, but it is the whole library and it blocks
            // whichever frame first asks a question about every book.
            #[cfg(any(feature = "perf-dev", feature = "perf-diagnostics"))]
            perf_trace::record_duration(
                "book_records_scan",
                started.elapsed(),
                &[PerfField::Usize("records", scanned)],
            );
        }
        Ok(())
    }

    pub(super) fn load_all_book_records(&self) -> Vec<BookRecord> {
        let _stall_scope = suisuiview_foundation::stall_trace::scope(
            suisuiview_foundation::stall_trace::Stage::CollectBookRecords,
        );
        let _ = self.ensure_all_book_records_loaded();
        // Another instance may have retired an identity since the scan.
        let redirected = self
            .db
            .read(|tx| Ok(records::redirected_book_ids(tx)?))
            .unwrap_or_default();
        let mut records: Vec<BookRecord> = self
            .books
            .borrow()
            .records
            .values()
            .filter(|record| !redirected.contains(&record.book_id))
            .cloned()
            .collect();
        for pending in self.pending_books.values() {
            if redirected.contains(&pending.book_id) {
                continue;
            }
            match records
                .iter_mut()
                .find(|record| record.book_id == pending.book_id)
            {
                Some(slot) => *slot = pending.clone(),
                None => records.push(pending.clone()),
            }
        }
        records
    }

    pub(super) fn flush_pending_books(&mut self) -> std::io::Result<()> {
        let mut first_error = None;
        let pending: Vec<_> = self.pending_books.values().cloned().collect();
        for record in pending {
            match self.persist_reading_record(&record) {
                Ok(()) => {
                    self.pending_books.remove(&record.book_id);
                }
                Err(error) if first_error.is_none() => first_error = Some(error),
                Err(_) => {}
            }
        }
        first_error.map_or(Ok(()), Err)
    }

    pub(super) fn flush_pending_book(&mut self, book_id: &str) -> std::io::Result<()> {
        let Some(record) = self.pending_books.get(book_id).cloned() else {
            return Ok(());
        };
        self.persist_reading_record(&record)?;
        self.pending_books.remove(book_id);
        Ok(())
    }
}
