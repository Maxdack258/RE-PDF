//! Byte-bounded LRU cache for rendered pages and thumbnails.
//!
//! Keeps RAM usage strictly bounded regardless of document page count. The UI
//! stores GPU `egui::TextureHandle` instances inside this cache so eviction
//! releases texture memory immediately.

use std::collections::{HashMap, VecDeque};
use std::hash::Hash;

/// Default maximum memory budget for cached full-page textures (`48 MiB`).
pub const DEFAULT_PAGE_CACHE_BYTES: usize = 48 * 1024 * 1024;

/// Default maximum memory budget for cached thumbnail textures (`8 MiB`).
pub const DEFAULT_THUMB_CACHE_BYTES: usize = 8 * 1024 * 1024;

struct CacheEntry<V> {
    value: V,
    bytes: usize,
}

/// Generic least-recently-used cache bounded by tracked byte size.
pub struct ByteBoundedLruCache<K, V> {
    entries: HashMap<K, CacheEntry<V>>,
    /// Ordered from least-recently-used (front) to most-recently-used (back).
    order: VecDeque<K>,
    total_bytes: usize,
    max_bytes: usize,
}

impl<K, V> ByteBoundedLruCache<K, V>
where
    K: Eq + Hash + Clone,
{
    /// Creates a new cache with the given byte budget.
    pub fn new(max_bytes: usize) -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
            total_bytes: 0,
            max_bytes,
        }
    }

    /// Current total tracked memory in bytes.
    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    /// Configured maximum memory budget in bytes.
    pub fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    /// Number of entries currently stored.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` when the cache stores no entries.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Returns `true` if `key` is currently cached without updating recency.
    pub fn contains_key(&self, key: &K) -> bool {
        self.entries.contains_key(key)
    }

    /// Looks up a value without altering LRU recency.
    pub fn peek(&self, key: &K) -> Option<&V> {
        self.entries.get(key).map(|entry| &entry.value)
    }

    /// Looks up a value and marks it as most-recently-used.
    pub fn get(&mut self, key: &K) -> Option<&V> {
        if !self.entries.contains_key(key) {
            return None;
        }
        self.touch(key);
        self.entries.get(key).map(|entry| &entry.value)
    }

    /// Iterates over cached `(key, value)` pairs without mutating recency.
    pub fn iter(&self) -> impl Iterator<Item = (&K, &V)> {
        self.entries.iter().map(|(k, entry)| (k, &entry.value))
    }

    /// Inserts or replaces an entry and evicts least-recently-used items until
    /// `total_bytes <= max_bytes` (always retaining the newly inserted entry so
    /// a single very-high-DPI page remains viewable).
    ///
    /// Returns evicted `(key, value)` pairs so callers can observe removals.
    pub fn insert(&mut self, key: K, value: V, bytes: usize) -> Vec<(K, V)> {
        let mut evicted = Vec::new();

        if let Some(previous) = self.entries.insert(key.clone(), CacheEntry { value, bytes }) {
            self.total_bytes = self.total_bytes.saturating_sub(previous.bytes);
            self.order.retain(|existing| existing != &key);
        }
        self.total_bytes = self.total_bytes.saturating_add(bytes);
        self.order.push_back(key.clone());

        while self.total_bytes > self.max_bytes && self.entries.len() > 1 {
            let Some(oldest_key) = self.order.pop_front() else {
                break;
            };
            if oldest_key == key {
                // Keep the just-inserted item even if it alone exceeds the budget.
                self.order.push_back(oldest_key);
                break;
            }
            if let Some(entry) = self.entries.remove(&oldest_key) {
                self.total_bytes = self.total_bytes.saturating_sub(entry.bytes);
                evicted.push((oldest_key, entry.value));
            }
        }

        evicted
    }

    /// Removes a single entry from the cache.
    pub fn remove(&mut self, key: &K) -> Option<V> {
        let entry = self.entries.remove(key)?;
        self.total_bytes = self.total_bytes.saturating_sub(entry.bytes);
        self.order.retain(|existing| existing != key);
        Some(entry.value)
    }

    /// Removes all entries from the cache and resets tracked memory to zero.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
        self.total_bytes = 0;
    }

    fn touch(&mut self, key: &K) {
        if self.order.back() == Some(key) {
            return;
        }
        self.order.retain(|existing| existing != key);
        self.order.push_back(key.clone());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evicts_least_recently_used_entries_when_over_budget() {
        let mut cache = ByteBoundedLruCache::new(100);
        assert!(cache.insert(1, "p1", 40).is_empty());
        assert!(cache.insert(2, "p2", 40).is_empty());
        assert_eq!(cache.total_bytes(), 80);

        // Touch page 1 so page 2 becomes the least-recently-used item.
        assert_eq!(cache.get(&1), Some(&"p1"));

        let evicted = cache.insert(3, "p3", 40);
        assert_eq!(evicted, vec![(2, "p2")]);
        assert_eq!(cache.total_bytes(), 80);
        assert!(cache.contains_key(&1));
        assert!(!cache.contains_key(&2));
        assert!(cache.contains_key(&3));
    }

    #[test]
    fn retains_newest_item_even_if_it_exceeds_budget() {
        let mut cache = ByteBoundedLruCache::new(50);
        cache.insert(1, "old", 30);
        let evicted = cache.insert(2, "huge_zoomed_page", 120);

        assert_eq!(evicted, vec![(1, "old")]);
        assert_eq!(cache.len(), 1);
        assert_eq!(cache.peek(&2), Some(&"huge_zoomed_page"));
        assert_eq!(cache.total_bytes(), 120);
    }

    #[test]
    fn replacing_existing_key_updates_byte_accounting() {
        let mut cache = ByteBoundedLruCache::new(100);
        cache.insert(1, "small", 20);
        cache.insert(2, "other", 50);
        assert_eq!(cache.total_bytes(), 70);

        let evicted = cache.insert(1, "larger", 60);
        assert_eq!(evicted, vec![(2, "other")]);
        assert_eq!(cache.total_bytes(), 60);
        assert_eq!(cache.peek(&1), Some(&"larger"));

        cache.clear();
        assert!(cache.is_empty());
        assert_eq!(cache.total_bytes(), 0);
    }
}
