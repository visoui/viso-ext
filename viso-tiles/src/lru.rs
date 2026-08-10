//! A small least-recently-used map for directory and page caches, bounded
//! by the total cost of what it holds.

use std::collections::HashMap;
use std::hash::Hash;

pub(crate) struct Lru<K, V> {
    map: HashMap<K, Slot<V>>,
    budget: usize,
    cost: usize,
    clock: u64,
}

struct Slot<V> {
    value: V,
    cost: usize,
    used: u64,
}

impl<K: Hash + Eq + Clone, V: Clone> Lru<K, V> {
    /// A cache holding entries whose costs add up to at most `budget`.
    pub fn new(budget: usize) -> Lru<K, V> {
        Lru {
            map: HashMap::new(),
            budget: budget.max(1),
            cost: 0,
            clock: 0,
        }
    }

    pub fn get(&mut self, key: &K) -> Option<V> {
        self.clock += 1;
        let clock = self.clock;
        self.map.get_mut(key).map(|slot| {
            slot.used = clock;
            slot.value.clone()
        })
    }

    /// Keeps `value` at `cost`, letting the least recently used go while
    /// over budget. A value costing more than the whole budget is not kept.
    pub fn insert(&mut self, key: K, value: V, cost: usize) {
        self.clock += 1;
        if let Some(old) = self.map.remove(&key) {
            self.cost -= old.cost;
        }
        if cost > self.budget {
            return;
        }
        if self.cost + cost > self.budget {
            self.evict(self.cost + cost - self.budget);
        }
        self.cost += cost;
        self.map.insert(
            key,
            Slot {
                value,
                cost,
                used: self.clock,
            },
        );
    }

    /// Changes the budget, evicting down to it.
    pub fn set_budget(&mut self, budget: usize) {
        self.budget = budget.max(1);
        if self.cost > self.budget {
            self.evict(self.cost - self.budget);
        }
    }

    /// Frees at least `need`, oldest first, and an eighth of the budget at
    /// least, so a full cache does not scan on every insert.
    fn evict(&mut self, need: usize) {
        let need = need.max(self.budget / 8);
        let mut ages: Vec<(u64, usize)> = self.map.values().map(|s| (s.used, s.cost)).collect();
        ages.sort_unstable_by_key(|&(used, _)| used);
        let mut freed = 0;
        let mut threshold = 0;
        for (used, cost) in ages {
            if freed >= need {
                break;
            }
            freed += cost;
            threshold = used;
        }
        let mut released = 0;
        self.map.retain(|_, slot| {
            let keep = slot.used > threshold;
            if !keep {
                released += slot.cost;
            }
            keep
        });
        self.cost -= released;
    }

    pub fn clear(&mut self) {
        self.map.clear();
        self.cost = 0;
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.map.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_least_recent_entries_go_first() {
        let mut lru = Lru::new(16);
        for i in 0..16 {
            lru.insert(i, i * 10, 1);
        }
        assert_eq!(lru.get(&0), Some(0));
        lru.insert(100, 1000, 1);
        assert!(lru.len() <= 16);
        assert_eq!(lru.get(&0), Some(0));
        assert_eq!(lru.get(&100), Some(1000));
        assert_eq!(lru.get(&1), None);
    }

    #[test]
    fn costs_bound_the_cache() {
        let mut lru = Lru::new(100);
        lru.insert(1, 'a', 60);
        lru.insert(2, 'b', 30);
        lru.get(&1);
        lru.insert(3, 'c', 30);
        assert_eq!(lru.get(&2), None);
        assert_eq!(lru.get(&1), Some('a'));
        lru.insert(4, 'd', 500);
        assert_eq!(lru.get(&4), None);
        lru.get(&3);
        lru.set_budget(40);
        assert_eq!(lru.get(&1), None);
        assert_eq!(lru.get(&3), Some('c'));
    }
}
