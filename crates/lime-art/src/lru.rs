//! Byte-budgeted LRU map.

use std::collections::{BTreeMap, HashMap};
use std::hash::Hash;

pub(crate) struct ByteLru<K, V> {
    map: HashMap<K, (V, u64, usize)>,
    order: BTreeMap<u64, K>,
    tick: u64,
    used: usize,
    budget: usize,
}

impl<K: Hash + Eq + Clone, V: Clone> ByteLru<K, V> {
    pub fn new(budget: usize) -> Self {
        ByteLru { map: HashMap::new(), order: BTreeMap::new(), tick: 0, used: 0, budget }
    }

    pub fn get(&mut self, k: &K) -> Option<V> {
        self.tick += 1;
        let tick = self.tick;
        let (v, t, _) = self.map.get_mut(k)?;
        self.order.remove(t);
        *t = tick;
        self.order.insert(tick, k.clone());
        Some(v.clone())
    }

    pub fn insert(&mut self, k: K, v: V, cost: usize) {
        self.remove(&k);
        if cost > self.budget {
            return;
        }
        self.tick += 1;
        self.order.insert(self.tick, k.clone());
        self.map.insert(k, (v, self.tick, cost));
        self.used += cost;
        while self.used > self.budget {
            let Some((_, old)) = self.order.pop_first() else { break };
            if let Some((_, _, c)) = self.map.remove(&old) {
                self.used -= c;
            }
        }
    }

    pub fn remove(&mut self, k: &K) {
        if let Some((_, t, c)) = self.map.remove(k) {
            self.order.remove(&t);
            self.used -= c;
        }
    }

    pub fn clear(&mut self) {
        self.map.clear();
        self.order.clear();
        self.used = 0;
    }

    pub fn used(&self) -> usize {
        self.used
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }
}
