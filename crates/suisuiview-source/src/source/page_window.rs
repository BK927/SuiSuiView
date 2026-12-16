use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

/// Page bytes kept around the page being read. A page someone waits for is
/// always kept, even past the budget.
pub(super) const CACHE_BUDGET_BYTES: usize = 32 * 1024 * 1024;
/// Pages behind the latest request (in page order) worth keeping.
pub(super) const WINDOW_BEHIND_PAGES: usize = 2;
/// Pages ahead of the latest request worth keeping when the producer passes
/// them, which covers archives stored in a different order than pages sort.
pub(super) const WINDOW_AHEAD_PAGES: usize = 32;
/// Pages the producer reads past the latest request while nobody waits, so
/// the next request overlaps the previous page's decode.
pub(super) const READ_AHEAD_PAGES: usize = 4;

#[derive(Default)]
pub(super) struct PageWindow {
    pub(super) cache: HashMap<usize, Arc<Vec<u8>>>,
    pub(super) cache_bytes: usize,
    pub(super) waiting: BTreeMap<usize, Waiters>,
    /// Latest failure per page, stamped so a reader only reports failures
    /// recorded after it started waiting.
    pub(super) failures: HashMap<usize, (u64, String)>,
    pub(super) failure_seq: u64,
    /// The latest requested page.
    pub(super) focus: usize,
}

#[derive(Default, Clone, Copy)]
pub(super) struct Waiters {
    pub(super) count: usize,
    /// `failure_seq` when the newest waiter arrived.
    pub(super) newest_start: u64,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub(super) enum ProducerThread {
    #[default]
    NotStarted,
    Running,
    Exited,
}

impl PageWindow {
    /// Requested pages that still need reading or decoding.
    pub(super) fn pending(&self) -> impl Iterator<Item = usize> + '_ {
        self.waiting.iter().filter_map(|(&page, waiters)| {
            let fresh_failure = self
                .failures
                .get(&page)
                .is_some_and(|(seq, _)| *seq > waiters.newest_start);
            (!self.cache.contains_key(&page) && !fresh_failure).then_some(page)
        })
    }

    pub(super) fn in_window(page: usize, focus: usize) -> bool {
        page + WINDOW_BEHIND_PAGES >= focus && page <= focus + WINDOW_AHEAD_PAGES
    }

    /// Eviction order: pages behind the focus go first.
    pub(super) fn distance(page: usize, focus: usize) -> usize {
        if page < focus {
            (focus - page).saturating_mul(4)
        } else {
            page - focus
        }
    }

    /// Evicts pages farther from the focus than `page` until `size` more
    /// bytes fit. Pages someone waits for stay.
    pub(super) fn make_room(&mut self, page: usize, size: usize, force: bool) -> bool {
        let focus = self.focus;
        let own_distance = Self::distance(page, focus);
        while self.cache_bytes + size > CACHE_BUDGET_BYTES {
            let victim = self
                .cache
                .keys()
                .copied()
                .filter(|&cached| cached != page && !self.waiting.contains_key(&cached))
                .filter(|&cached| force || Self::distance(cached, focus) > own_distance)
                .max_by_key(|&cached| Self::distance(cached, focus));
            let Some(victim) = victim else {
                return force;
            };
            if let Some(bytes) = self.cache.remove(&victim) {
                self.cache_bytes -= bytes.len();
            }
        }
        true
    }

    pub(super) fn trim_to_budget(&mut self) {
        let focus = self.focus;
        while self.cache_bytes > CACHE_BUDGET_BYTES {
            let victim = self
                .cache
                .keys()
                .copied()
                .filter(|cached| !self.waiting.contains_key(cached))
                .max_by_key(|&cached| Self::distance(cached, focus));
            let Some(victim) = victim else {
                return;
            };
            if let Some(bytes) = self.cache.remove(&victim) {
                self.cache_bytes -= bytes.len();
            }
        }
    }

    pub(super) fn insert(&mut self, page: usize, bytes: Vec<u8>) {
        if self.cache.contains_key(&page) {
            return;
        }
        let forced = self.waiting.contains_key(&page);
        if self.make_room(page, bytes.len(), forced) {
            self.cache_bytes += bytes.len();
            self.cache.insert(page, Arc::new(bytes));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{PageWindow, Waiters, CACHE_BUDGET_BYTES};
    use std::sync::Arc;

    fn window_with_pages(pages: &[usize], focus: usize) -> PageWindow {
        let mut window = PageWindow {
            focus,
            ..PageWindow::default()
        };
        for &page in pages {
            window.cache.insert(page, Arc::new(vec![0]));
        }
        window.cache_bytes = CACHE_BUDGET_BYTES;
        window
    }

    #[test]
    fn eviction_prefers_pages_behind_focus() {
        let mut window = window_with_pages(&[9, 11, 13], 10);
        assert!(PageWindow::distance(9, 10) > PageWindow::distance(13, 10));
        assert!(window.make_room(12, 1, false));
        assert!(!window.cache.contains_key(&9));
        assert!(window.cache.contains_key(&11));
        assert!(window.cache.contains_key(&13));
    }

    #[test]
    fn waited_pages_are_never_evicted() {
        let mut window = window_with_pages(&[9, 11, 13], 10);
        window.waiting.insert(
            9,
            Waiters {
                count: 1,
                newest_start: 0,
            },
        );
        assert!(window.make_room(12, 2, true));
        assert!(window.cache.contains_key(&9));
        assert!(!window.cache.contains_key(&11));
        assert!(!window.cache.contains_key(&13));

        let mut window = window_with_pages(&[9], 10);
        window.waiting.insert(
            9,
            Waiters {
                count: 1,
                newest_start: 0,
            },
        );
        window.cache_bytes = CACHE_BUDGET_BYTES + 1;
        window.trim_to_budget();
        assert!(window.cache.contains_key(&9));
        assert_eq!(window.cache_bytes, CACHE_BUDGET_BYTES + 1);
    }

    #[test]
    fn make_room_refuses_without_force_when_nothing_may_be_evicted() {
        let mut window = window_with_pages(&[11], 10);
        assert!(!window.make_room(12, 1, false));
        assert!(window.cache.contains_key(&11));
        assert_eq!(window.cache_bytes, CACHE_BUDGET_BYTES);

        assert!(window.make_room(12, 1, true));
        assert!(!window.cache.contains_key(&11));
    }

    #[test]
    fn in_window_boundaries() {
        let focus = 10;
        assert!(PageWindow::in_window(8, focus));
        assert!(!PageWindow::in_window(7, focus));
        assert!(PageWindow::in_window(focus, focus));
        assert!(PageWindow::in_window(42, focus));
        assert!(!PageWindow::in_window(43, focus));
    }
}
