//! Asynchronous thumbnail loader: worker threads, a de-duplicated request
//! queue with generation-based cancellation, and a byte-budgeted LRU of
//! decoded thumbs.

use crate::lru::ByteLru;
use crate::{ArtCache, ArtError, Thumb, ThumbSize};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;

/// Worker count and memory budget.
#[derive(Debug, Clone)]
pub struct LoaderConfig {
    pub threads: usize,
    /// Byte budget of the in-memory decoded-thumb LRU. A 160 px thumb is
    /// ~100 KB, a 320 px one ~400 KB.
    pub memory_budget: usize,
}

impl Default for LoaderConfig {
    fn default() -> Self {
        let cpus = std::thread::available_parallelism().map_or(2, |n| n.get());
        LoaderConfig { threads: cpus.saturating_sub(1).clamp(1, 4), memory_budget: 96 << 20 }
    }
}

/// Immediate answer to [`ArtLoader::request`].
#[derive(Debug, Clone)]
pub enum RequestStatus {
    /// Already decoded in memory; no callback will follow.
    Ready(Arc<Thumb>),
    /// Known to have no artwork; draw the placeholder. No callback follows.
    NoArt,
    /// Queued; the callback fires when done (unless cancelled as stale).
    Queued,
    /// `generation` is older than the loader's current one; ignored.
    Stale,
}

type MemKey = (PathBuf, ThumbSize);
type Callback<K> = Box<dyn FnMut(K, Result<Arc<Thumb>, ArtError>) + Send>;

struct State<K> {
    queue: VecDeque<MemKey>,
    pending: HashMap<MemKey, (K, u64)>,
    generation: u64,
    paused: bool,
    shutdown: bool,
}

struct Shared<K> {
    state: Mutex<State<K>>,
    cv: Condvar,
    mem: Mutex<ByteLru<MemKey, Option<Arc<Thumb>>>>,
    cache: Arc<ArtCache>,
    callback: Mutex<Callback<K>>,
}

/// Thumbnail loader for the album grid / lists.
///
/// Typical GUI use: bump the generation when the visible range changes
/// (scroll, view switch, search), `request` each visible cell with it, draw
/// `Ready` results immediately, and in the callback `PostMessage` the key to
/// the UI thread, which then calls [`ArtLoader::cached`] (or uses the thumb
/// carried by the message) and invalidates the cell.
///
/// The callback runs on a worker thread, serialised (never concurrently);
/// results for requests that became stale while decoding are kept in the
/// memory cache but not reported.
pub struct ArtLoader<K: Send + 'static> {
    shared: Arc<Shared<K>>,
    workers: Vec<JoinHandle<()>>,
}

impl<K: Send + 'static> ArtLoader<K> {
    pub fn new<F>(cache: Arc<ArtCache>, config: LoaderConfig, callback: F) -> Self
    where
        F: FnMut(K, Result<Arc<Thumb>, ArtError>) + Send + 'static,
    {
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                queue: VecDeque::new(),
                pending: HashMap::new(),
                generation: 0,
                paused: false,
                shutdown: false,
            }),
            cv: Condvar::new(),
            mem: Mutex::new(ByteLru::new(config.memory_budget)),
            cache,
            callback: Mutex::new(Box::new(callback)),
        });
        let workers = (0..config.threads.max(1))
            .map(|i| {
                let s = Arc::clone(&shared);
                std::thread::Builder::new()
                    .name(format!("lime-art-{i}"))
                    .spawn(move || worker(&s))
                    .expect("spawn art worker")
            })
            .collect();
        ArtLoader { shared, workers }
    }

    pub fn cache(&self) -> &Arc<ArtCache> {
        &self.shared.cache
    }

    /// Ask for the thumb of `path` (a track or image file) at `size`.
    /// A `generation` newer than the current one becomes current and cancels
    /// all queued requests of older generations. Re-requesting an item that
    /// is still queued just updates its key/generation (no duplicates).
    pub fn request(&self, key: K, path: impl Into<PathBuf>, size: ThumbSize, generation: u64) -> RequestStatus {
        let mk: MemKey = (path.into(), size);
        if let Some(v) = self.shared.mem.lock().unwrap_or_else(|e| e.into_inner()).get(&mk) {
            return v.map_or(RequestStatus::NoArt, RequestStatus::Ready);
        }
        let mut st = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        if generation < st.generation {
            return RequestStatus::Stale;
        }
        if generation > st.generation {
            cancel_older(&mut st, generation);
        }
        if let Some(p) = st.pending.get_mut(&mk) {
            *p = (key, generation);
        } else {
            st.pending.insert(mk.clone(), (key, generation));
            st.queue.push_back(mk);
            self.shared.cv.notify_one();
        }
        RequestStatus::Queued
    }

    /// Make `generation` current, dropping queued requests of older ones.
    pub fn set_generation(&self, generation: u64) {
        let mut st = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        if generation > st.generation {
            cancel_older(&mut st, generation);
        }
    }

    pub fn generation(&self) -> u64 {
        self.shared.state.lock().unwrap_or_else(|e| e.into_inner()).generation
    }

    /// Drop every queued request (in-flight ones still complete).
    pub fn cancel_all(&self) {
        let mut st = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        st.queue.clear();
        st.pending.clear();
    }

    /// Stop/resume handing work to workers (e.g. during a fast scroll drag).
    pub fn pause(&self, paused: bool) {
        self.shared.state.lock().unwrap_or_else(|e| e.into_inner()).paused = paused;
        if !paused {
            self.shared.cv.notify_all();
        }
    }

    /// Memory-cache lookup only. `Some(None)` = known to have no art.
    pub fn cached(&self, path: &Path, size: ThumbSize) -> Option<Option<Arc<Thumb>>> {
        self.shared.mem.lock().unwrap_or_else(|e| e.into_inner()).get(&(path.to_path_buf(), size))
    }

    /// Forget memory-cached results for `path` (all sizes) and its disk
    /// index entry, e.g. after its artwork was edited.
    pub fn forget(&self, path: &Path) {
        let mut mem = self.shared.mem.lock().unwrap_or_else(|e| e.into_inner());
        for s in ThumbSize::ALL {
            mem.remove(&(path.to_path_buf(), s));
        }
        self.shared.cache.invalidate(path);
    }

    /// Queued (not yet started) requests.
    pub fn pending(&self) -> usize {
        self.shared.state.lock().unwrap_or_else(|e| e.into_inner()).pending.len()
    }

    pub fn memory_used(&self) -> usize {
        self.shared.mem.lock().unwrap_or_else(|e| e.into_inner()).used()
    }

    pub fn memory_entries(&self) -> usize {
        self.shared.mem.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    pub fn clear_memory(&self) {
        self.shared.mem.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}

impl<K: Send + 'static> Drop for ArtLoader<K> {
    fn drop(&mut self) {
        {
            let mut st = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            st.shutdown = true;
            st.queue.clear();
            st.pending.clear();
        }
        self.shared.cv.notify_all();
        for w in self.workers.drain(..) {
            let _ = w.join();
        }
    }
}

fn cancel_older<K>(st: &mut State<K>, generation: u64) {
    st.generation = generation;
    st.pending.retain(|_, (_, g)| *g >= generation);
    let pending = &st.pending;
    st.queue.retain(|k| pending.contains_key(k));
}

fn worker<K: Send + 'static>(s: &Shared<K>) {
    loop {
        let (mk, key, gen) = {
            let mut st = s.state.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if st.shutdown {
                    return;
                }
                if !st.paused {
                    if let Some(mk) = st.queue.pop_front() {
                        if let Some((key, gen)) = st.pending.remove(&mk) {
                            break (mk, key, gen);
                        }
                        continue;
                    }
                }
                st = s.cv.wait(st).unwrap_or_else(|e| e.into_inner());
            }
        };
        let hit = s.mem.lock().unwrap_or_else(|e| e.into_inner()).get(&mk);
        let result = match hit {
            Some(v) => v.ok_or(ArtError::NoArt),
            None => {
                // Third-party decoders run here: a panic is this file's error.
                let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| s.cache.get_or_create(&mk.0, mk.1)))
                    .unwrap_or_else(|_| Err(ArtError::Decode("artwork decoder panicked".into())))
                    .map(Arc::new);
                let mut mem = s.mem.lock().unwrap_or_else(|e| e.into_inner());
                match &r {
                    Ok(t) => mem.insert(mk.clone(), Some(Arc::clone(t)), t.byte_len() + 64),
                    Err(ArtError::NoArt) => mem.insert(mk.clone(), None, 128),
                    Err(_) => {}
                }
                r
            }
        };
        let current = {
            let st = s.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.shutdown {
                return;
            }
            st.generation
        };
        if gen >= current {
            let mut cb = s.callback.lock().unwrap_or_else(|e| e.into_inner());
            (cb)(key, result);
        }
    }
}

#[cfg(test)]
mod poison_tests {
    use super::*;
    use std::panic::{catch_unwind, AssertUnwindSafe};

    /// Audit F14: a panic while a shared lock was held must not wedge the
    /// loader (poison-tolerant locking).
    #[test]
    fn loader_survives_poisoned_locks() {
        let dir = std::env::temp_dir().join(format!("lime-art-poison-{}", std::process::id()));
        let cache = Arc::new(ArtCache::new(&dir).unwrap());
        let (tx, rx) = std::sync::mpsc::channel();
        let loader = ArtLoader::new(cache, LoaderConfig { threads: 1, memory_budget: 1 << 20 }, move |k: u32, r| {
            let _ = tx.send((k, r.is_err()));
        });
        let _ = catch_unwind(AssertUnwindSafe(|| {
            let _a = loader.shared.mem.lock().unwrap();
            let _b = loader.shared.state.lock().unwrap();
            panic!("poison both");
        }));
        assert!(loader.shared.mem.is_poisoned() && loader.shared.state.is_poisoned());
        assert!(matches!(loader.request(7, dir.join("missing.flac"), ThumbSize::S64, 1), RequestStatus::Queued));
        assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap(), (7, true));
        drop(loader);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
