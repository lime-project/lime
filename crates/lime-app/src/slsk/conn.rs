//! Connection owner: one background thread per connection attempt chain
//! logs in (blocking `Client::connect`), then pumps the client's events
//! into a queue and wakes the UI through the event loop. On `Disconnected` it
//! drops the client and reconnects with a new one after a back-off (the
//! crate's design: one `Client` per server session). The UI thread never
//! blocks on the network; it only calls the client's cheap methods.

use lime_slsk::{Client, ClientConfig, Event};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq)]
pub enum Status {
    Disconnected,
    Connecting,
    Connected { user: String },
    /// Lost the connection; next attempt at `retry_at`.
    Waiting { reason: String, retry_at: Instant },
    /// Gave up (wrong password, logged in elsewhere, …).
    Error(String),
}

impl Status {
    pub fn is_connected(&self) -> bool {
        matches!(self, Status::Connected { .. })
    }
    /// Short header text.
    pub fn text(&self) -> String {
        match self {
            Status::Disconnected => "Disconnected".into(),
            Status::Connecting => "Connecting\u{2026}".into(),
            Status::Connected { user } => format!("Connected as {user}"),
            Status::Waiting { reason, retry_at } => {
                let s = retry_at.saturating_duration_since(Instant::now()).as_secs();
                format!("Connection lost ({reason}). Reconnecting in {s}s")
            }
            Status::Error(e) => e.clone(),
        }
    }
}

static STATUS: Mutex<Status> = Mutex::new(Status::Disconnected);
static CLIENT: Mutex<Option<Arc<Client>>> = Mutex::new(None);
static EVENTS: Mutex<VecDeque<Event>> = Mutex::new(VecDeque::new());
/// Bumped to stop the running connection thread.
static GEN: AtomicU64 = AtomicU64::new(0);
/// Wakes the UI thread (set once by the UI).
static WAKE: Mutex<Option<lime_ui::Proxy>> = Mutex::new(None);
/// A plain wake-up is already on its way (wake-ups coalesce: the UI drains
/// everything at once).
static WAKING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Threads still shutting a client down (joined on exit).
static CLOSING: Mutex<Vec<std::thread::JoinHandle<()>>> = Mutex::new(Vec::new());

/// UI thread: where wake-ups go.
pub fn set_wake() {
    *WAKE.lock().unwrap() = lime_ui::proxy();
}

/// UI thread: a plain wake-up arrived (later events post again).
pub fn woke() {
    WAKING.store(false, Ordering::SeqCst);
}

fn wake() {
    if !WAKING.swap(true, Ordering::SeqCst) {
        post(0);
    }
}

/// Wake the UI with `wparam` 1 (a missing-tracks request is waiting).
pub fn post_request() {
    post(1);
}

/// Wake the UI with `wparam` (0 = events / status, 1 = missing-tracks
/// request, 2 = download checks finished, 3 = a folder was delivered).
pub fn post(wparam: usize) {
    if let Some(p) = WAKE.lock().unwrap().as_ref() {
        p.post(Box::new(crate::ui::Msg::Slsk(wparam)));
    }
}

fn set_status(s: Status) {
    *STATUS.lock().unwrap() = s;
    wake();
}

/// Debug/screenshots: show a connection state without a connection.
pub fn debug_status(s: Status) {
    set_status(s);
}

pub fn status() -> Status {
    STATUS.lock().unwrap().clone()
}

/// The live client, if logged in.
pub fn client() -> Option<Arc<Client>> {
    CLIENT.lock().unwrap().clone()
}

/// Take queued events (UI thread).
pub fn drain() -> Vec<Event> {
    EVENTS.lock().unwrap().drain(..).collect()
}

fn push(e: Event) {
    let was_empty = {
        let mut q = EVENTS.lock().unwrap();
        let empty = q.is_empty();
        q.push_back(e);
        empty
    };
    // One wake-up per batch: the UI drains everything at once.
    if was_empty {
        wake();
    }
}

/// Back-off before reconnect attempt `n` (1-based): 5 s, 10 s, 20 s … 5 min.
pub fn backoff(n: u32) -> Duration {
    Duration::from_secs((5u64 << (n.saturating_sub(1)).min(6)).min(300))
}

/// Start connecting (stops any running connection first).
pub fn connect(cfg: ClientConfig) {
    disconnect();
    let gen = GEN.fetch_add(1, Ordering::SeqCst) + 1;
    set_status(Status::Connecting);
    std::thread::Builder::new()
        .name("lime slsk".into())
        .spawn(move || run(cfg, gen))
        .expect("spawn slsk thread");
}

fn alive(gen: u64) -> bool {
    GEN.load(Ordering::SeqCst) == gen
}

/// Sleep until `until`, returning false early if stopped.
fn wait(gen: u64, until: Instant) -> bool {
    while Instant::now() < until {
        if !alive(gen) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    alive(gen)
}

fn run(mut cfg: ClientConfig, gen: u64) {
    if super::mock::enabled() {
        // Debug: loopback mock server and peers instead of the network.
        super::mock::apply(&mut cfg);
    }
    let mut attempt = 0u32;
    loop {
        if !alive(gen) {
            return;
        }
        set_status(Status::Connecting);
        let reason = match Client::connect(cfg.clone()) {
            Ok(c) => {
                let c = Arc::new(c);
                if !alive(gen) {
                    c.shutdown();
                    return;
                }
                *CLIENT.lock().unwrap() = Some(c.clone());
                set_status(Status::Connected { user: c.username().to_string() });
                let since = Instant::now();
                let mut why = None;
                while alive(gen) {
                    let Some(e) = c.next_event(Duration::from_millis(200)) else {
                        if !c.is_connected() {
                            // Closed by `disconnect` (a newer connection
                            // may already be up): leave the status alone.
                            if alive(gen) {
                                why = Some("server closed the connection".to_string());
                            }
                            break;
                        }
                        continue;
                    };
                    match e {
                        Event::Disconnected { reason } => {
                            why = Some(reason);
                            break;
                        }
                        Event::Relogged => {
                            why = Some(String::new());
                            break;
                        }
                        e => push(e),
                    }
                }
                {
                    let mut cl = CLIENT.lock().unwrap();
                    if cl.as_ref().is_some_and(|x| Arc::ptr_eq(x, &c)) {
                        *cl = None;
                    }
                }
                // Tell the UI the client is gone (jobs keep their files).
                push(Event::Disconnected { reason: why.clone().unwrap_or_default() });
                c.shutdown();
                drop(c);
                match why {
                    None => return, // stopped by the UI
                    Some(r) if r.is_empty() => {
                        set_status(Status::Error("Your account logged in from another place; disconnected.".into()));
                        return;
                    }
                    Some(r) => {
                        if since.elapsed() > Duration::from_secs(60) {
                            attempt = 0;
                        }
                        r
                    }
                }
            }
            Err(lime_slsk::Error::LoginRejected(r)) => {
                let msg = match r.as_str() {
                    "INVALIDPASS" => "Login failed: wrong password for this username.".to_string(),
                    "INVALIDUSERNAME" => "Login failed: the server does not accept this username.".to_string(),
                    _ => format!("Login failed: {r}"),
                };
                set_status(Status::Error(msg));
                return;
            }
            Err(e) => e.to_string(),
        };
        attempt += 1;
        let retry_at = Instant::now() + backoff(attempt);
        set_status(Status::Waiting { reason, retry_at });
        if !wait(gen, retry_at) {
            return;
        }
    }
}

/// Stop the connection thread and close the client in the background.
pub fn disconnect() {
    GEN.fetch_add(1, Ordering::SeqCst);
    let c = CLIENT.lock().unwrap().take();
    if let Some(c) = c {
        let h = std::thread::spawn(move || c.shutdown());
        CLOSING.lock().unwrap().push(h);
    }
    let cur = status();
    if !matches!(cur, Status::Error(_)) {
        set_status(Status::Disconnected);
    }
}

/// On exit: disconnect cleanly, waiting up to `max` for the threads.
pub fn shutdown(max: Duration) {
    disconnect();
    let end = Instant::now() + max;
    let hs: Vec<_> = std::mem::take(&mut *CLOSING.lock().unwrap());
    for h in hs {
        while !h.is_finished() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(20));
        }
        if h.is_finished() {
            let _ = h.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_grows_and_caps() {
        assert_eq!(backoff(1), Duration::from_secs(5));
        assert_eq!(backoff(2), Duration::from_secs(10));
        assert_eq!(backoff(4), Duration::from_secs(40));
        assert_eq!(backoff(30), Duration::from_secs(300));
    }
}
