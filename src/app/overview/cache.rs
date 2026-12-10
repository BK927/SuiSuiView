//! A least-recently-used map with a byte budget, for decoded thumbnails.

use lru::LruCache;
use std::hash::Hash;

pub(super) struct ByteBudgetCache<K: Hash + Eq, V> {
    entries: LruCache<K, (V, usize)>,
    bytes: usize,
    budget: usize,
}

impl<K: Hash + Eq, V> ByteBudgetCache<K, V> {
    pub(super) fn new(budget: usize) -> Self {
        Self {
            entries: LruCache::unbounded(),
            bytes: 0,
            budget,
        }
    }

    /// The entry for `key`, marked as just used.
    pub(super) fn get(&mut self, key: &K) -> Option<&V> {
        self.entries.get(key).map(|(value, _)| value)
    }

    #[cfg(test)]
    pub(super) fn contains(&self, key: &K) -> bool {
        self.entries.contains(key)
    }

    /// Changes the budget, evicting the least recently used entries now if
    /// the cache is over the new one.
    pub(super) fn set_budget(&mut self, budget: usize) {
        self.budget = budget;
        self.evict_to_budget();
    }

    /// Inserts `value` and evicts the least recently used entries until the
    /// cache fits its budget again. The new entry itself is never evicted, so
    /// one oversized thumbnail still shows.
    pub(super) fn insert(&mut self, key: K, value: V, bytes: usize) {
        if let Some((_, old)) = self.entries.put(key, (value, bytes)) {
            self.bytes -= old;
        }
        self.bytes += bytes;
        self.evict_to_budget();
    }

    fn evict_to_budget(&mut self) {
        while self.bytes > self.budget && self.entries.len() > 1 {
            match self.entries.pop_lru() {
                Some((_, (_, evicted))) => self.bytes -= evicted,
                None => break,
            }
        }
    }

    #[cfg(test)]
    pub(super) fn bytes(&self) -> usize {
        self.bytes
    }
}

#[cfg(test)]
mod tests {
    use super::ByteBudgetCache;

    #[test]
    fn eviction_keeps_the_cache_within_its_byte_budget() {
        let mut cache = ByteBudgetCache::new(100);
        cache.insert(1, "a", 40);
        cache.insert(2, "b", 40);
        assert!(cache.get(&1).is_some()); // 1 is now more recent than 2
        cache.insert(3, "c", 40);
        assert!(cache.contains(&1));
        assert!(
            !cache.contains(&2),
            "the least recently used entry goes first"
        );
        assert!(cache.contains(&3));
        assert_eq!(cache.bytes(), 80);
    }

    #[test]
    fn replacing_an_entry_counts_its_bytes_once() {
        let mut cache = ByteBudgetCache::new(100);
        cache.insert(1, "a", 60);
        cache.insert(1, "b", 30);
        assert_eq!(cache.bytes(), 30);
        assert_eq!(cache.get(&1), Some(&"b"));
    }

    #[test]
    fn a_smaller_budget_keeps_only_the_most_recent_entries() {
        let mut cache = ByteBudgetCache::new(100);
        for key in 0..5 {
            cache.insert(key, "x", 20);
        }
        cache.set_budget(40);
        assert_eq!(cache.bytes(), 40);
        assert!(cache.contains(&3) && cache.contains(&4));
        assert!(!cache.contains(&2));
    }

    #[test]
    fn an_oversized_entry_still_stays_alone() {
        let mut cache = ByteBudgetCache::new(10);
        cache.insert(1, "a", 5);
        cache.insert(2, "huge", 50);
        assert!(!cache.contains(&1));
        assert!(cache.contains(&2));
        assert_eq!(cache.bytes(), 50);
    }
}
