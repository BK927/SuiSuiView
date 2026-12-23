use super::{
    bookmark_path_for_open, followup_seed_matches_installed_page, pending_bookmark_page,
    selected_open_page, LoaderEvent, OpenFailureAction, OpenOrigin, OpenViewFallback,
};
use crate::app::{SeededPreparedPage, SuiSuiViewApp};
use crate::core::source::SharedSource;
use crate::core::state::{
    BookRecordAdoptionHint, PrepareBookForOpenError, PreparedBookState, ReadingPosition, StateStore,
};
use crate::core::worker::NavigationDirection;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

const MAX_BOOK_DISCOVERY_ATTEMPTS: u8 = 3;
const BOOK_DISCOVERY_RETRY_DELAY: Duration = Duration::from_millis(2);

pub(in crate::app) struct PreparedSourceOpen {
    pub(in crate::app) source: SharedSource,
    pub(in crate::app) forced_page: Option<usize>,
    /// What discovery found, or why the records could not be read.
    pub(in crate::app) adoption_hint: Result<BookRecordAdoptionHint, String>,
    pub(in crate::app) speculative_reading_position: Option<ReadingPosition>,
}

pub(super) struct PreparedSourceContext {
    pub(super) path: PathBuf,
    pub(super) origin: OpenOrigin,
    pub(super) initial_direction: NavigationDirection,
    pub(super) view_fallback: Option<OpenViewFallback>,
    pub(super) explicit_page: Option<usize>,
    pub(super) failure_action: OpenFailureAction,
    pub(super) seeded_page: Option<SeededPreparedPage>,
    pub(super) seeded_followup_page: Option<SeededPreparedPage>,
    pub(super) discovery_attempt: u8,
}

/// Finds the book's record. Never fails: a book opens without its history when
/// the saved data cannot be read.
pub(in crate::app) fn prepare_source_open(
    store: &StateStore,
    source: SharedSource,
    forced_page: Option<usize>,
    origin: OpenOrigin,
    opened_path: &Path,
    allow_identity_match: bool,
) -> PreparedSourceOpen {
    let _stall_scope =
        crate::core::stall_trace::scope(crate::core::stall_trace::Stage::PrepareBook);
    let bookmark_path = bookmark_path_for_open(origin, opened_path, source.as_ref());
    let mut attempt = 0;
    let adoption_hint = loop {
        match store.discover_book_record_adoption(source.book_id(), bookmark_path) {
            // Another archive under a known name is a new book, unless the
            // reader wants it to go on from the one it replaced.
            Ok(hint)
                if matches!(origin, OpenOrigin::ZipCbz | OpenOrigin::PluginFile)
                    && !store.settings().continue_replaced_archive =>
            {
                break hint.declined();
            }
            Ok(hint) => break hint,
            Err(error)
                if error.kind() == std::io::ErrorKind::WouldBlock
                    && attempt + 1 < MAX_BOOK_DISCOVERY_ATTEMPTS =>
            {
                attempt += 1;
                thread::sleep(BOOK_DISCOVERY_RETRY_DELAY);
            }
            Err(error) => {
                return PreparedSourceOpen {
                    source,
                    forced_page,
                    adoption_hint: Err(error.to_string()),
                    speculative_reading_position: None,
                };
            }
        }
    };
    let speculative_book_id = match &adoption_hint {
        BookRecordAdoptionHint::Candidate { book_id, .. } => book_id.as_str(),
        BookRecordAdoptionHint::DestinationExact { .. }
        | BookRecordAdoptionHint::NotFound { .. }
        | BookRecordAdoptionHint::Ambiguous { .. }
        | BookRecordAdoptionHint::Declined { .. } => source.book_id(),
    };
    let speculative_reading_position =
        store.reading_position(speculative_book_id, bookmark_path, allow_identity_match);
    PreparedSourceOpen {
        source,
        forced_page,
        adoption_hint: Ok(adoption_hint),
        speculative_reading_position,
    }
}

impl SuiSuiViewApp {
    pub(super) fn finish_prepared_source_open(
        &mut self,
        prepared: PreparedSourceOpen,
        context: PreparedSourceContext,
    ) {
        let _stall_scope =
            crate::core::stall_trace::scope(crate::core::stall_trace::Stage::InstallBook);
        let PreparedSourceOpen {
            source,
            forced_page,
            adoption_hint,
            ..
        } = prepared;
        let bookmark_path =
            bookmark_path_for_open(context.origin, &context.path, source.as_ref()).to_path_buf();
        let book_id = source.book_id().to_owned();
        let finalized = match adoption_hint {
            Ok(hint) => self.store.prepare_book_for_open_from_hint(
                &book_id,
                &bookmark_path,
                self.settings.resume_by_file_identity,
                hint,
            ),
            Err(reason) => Err(PrepareBookForOpenError::Io(std::io::Error::other(reason))),
        };
        // Another instance changed the catalog after the read-only discovery,
        // or is writing right now: keep the source and repeat only the state
        // lookup in the background.
        let retry = match &finalized {
            Ok(_) => false,
            Err(PrepareBookForOpenError::StaleHint) => true,
            Err(PrepareBookForOpenError::Io(error)) => {
                error.kind() == std::io::ErrorKind::WouldBlock
            }
        };
        if retry && context.discovery_attempt < MAX_BOOK_DISCOVERY_ATTEMPTS {
            self.retry_prepared_source_open(source, forced_page, context);
            return;
        }
        let (prepared_book_state, unavailable) = match finalized {
            Ok(book_state) => (book_state, None),
            Err(error) => {
                let reason = match error {
                    PrepareBookForOpenError::StaleHint => {
                        self.i18n().text("status.history_changing")
                    }
                    PrepareBookForOpenError::Io(error) => error.to_string(),
                };
                (PreparedBookState::unavailable(), Some(reason))
            }
        };
        let pending_page = self
            .pending_bookmark_jump
            .as_ref()
            .and_then(|pending| pending_bookmark_page(source.as_ref(), pending));
        let final_page = selected_open_page(
            source.as_ref(),
            context.explicit_page,
            forced_page,
            prepared_book_state.reading_position.as_ref(),
            pending_page,
        );
        // The background seed is speculative; main-store finalization can
        // observe a newer automatic position before the source is installed.
        let seeded_page = context.seeded_page.filter(|seed| seed.index == final_page);
        let seeded_page_index = seeded_page.as_ref().map(|seed| seed.index);
        let seeded_followup_page = if seeded_page.is_some() {
            context.seeded_followup_page
        } else {
            None
        };
        self.install_source(
            source,
            forced_page,
            prepared_book_state,
            context.origin,
            context.path,
            seeded_page,
            context.initial_direction,
            context.view_fallback,
            context.explicit_page,
        );
        if followup_seed_matches_installed_page(seeded_page_index, self.session.current_page) {
            self.insert_seeded_page_if_matching_target(seeded_followup_page);
        }
        if let Some(reason) = unavailable {
            let message = self
                .i18n()
                .with_vars("status.history_unavailable", &[("error", reason)]);
            self.notify(message);
        }
    }

    fn retry_prepared_source_open(
        &mut self,
        source: SharedSource,
        forced_page: Option<usize>,
        context: PreparedSourceContext,
    ) {
        self.loader_generation = self.loader_generation.wrapping_add(1);
        let generation = self.loader_generation;
        let store = self.store.fork_for_background();
        let resume_by_file_identity = self.settings.resume_by_file_identity;
        let failure_action = context.failure_action;
        let failure_path = context.path.clone();
        self.loader_pending = true;
        self.set_status(self.i18n().text("status.opening"));
        self.retry_loader.request(
            &self.egui_ctx,
            generation,
            failure_path,
            failure_action,
            move || {
                let result = Ok(prepare_source_open(
                    &store,
                    source,
                    forced_page,
                    context.origin,
                    &context.path,
                    resume_by_file_identity,
                ));
                LoaderEvent {
                    generation,
                    path: context.path,
                    origin: context.origin,
                    initial_direction: context.initial_direction,
                    view_fallback: context.view_fallback,
                    explicit_page: context.explicit_page,
                    failure_action: context.failure_action,
                    result,
                    seeded_page: context.seeded_page,
                    seeded_followup_page: context.seeded_followup_page,
                    discovery_attempt: context.discovery_attempt + 1,
                }
            },
        );
    }
}

#[cfg(test)]
mod tests;
