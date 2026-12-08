//! The connection to the server, made again when it is lost.
//!
//! A `Link` hands out the current client with its generation, a number that grows with each
//! new connection: server handles belong to one generation and are reopened in the next.
//! When the client is found closed, a background thread connects again, waiting 1 s, 2 s,
//! 4 s... up to 30 s between attempts, for as long as it takes.
//!
//! Callers meanwhile wait, but only through a grace period counted from when the loss was
//! noticed: a server restart costs a stall, while a server that stays away makes calls
//! fail at once, so cached files and listings go on working without a wait each time.

use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use xs_fs::{Client, Error};

/// Makes a new connection.
pub type Connect = Box<dyn Fn() -> Result<Client, Error> + Send + Sync>;

/// The longest wait between attempts to connect.
const MAX_BACKOFF: Duration = Duration::from_secs(30);

struct State {
    client: Option<Arc<Client>>,
    generation: u64,
    /// When the loss was noticed; `None` while connected.
    down_since: Option<Instant>,
    reconnecting: bool,
    /// Whether a connection was ever made.
    connected_once: bool,
    /// Why the last connection ended or the last attempt failed.
    why: String,
}

struct Inner {
    connect: Option<Connect>,
    grace: Duration,
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Clone)]
pub struct Link(Arc<Inner>);

impl From<Client> for Link {
    /// A link that never reconnects: once the client closes, calls fail.
    fn from(client: Client) -> Link {
        Link::new(Some(client), None, Duration::ZERO)
    }
}

impl Link {
    /// A link that reconnects with `connect`. Without a first client it starts down, past
    /// its grace period: calls fail at once until a connection is made.
    pub fn reconnecting(client: Option<Client>, connect: Connect, grace: Duration) -> Link {
        Link::new(client, Some(connect), grace)
    }

    fn new(client: Option<Client>, connect: Option<Connect>, grace: Duration) -> Link {
        let connected_once = client.is_some();
        let down_since = client.is_none().then(|| Instant::now().checked_sub(grace).unwrap_or_else(Instant::now));
        let link = Link(Arc::new(Inner {
            connect,
            grace,
            state: Mutex::new(State {
                client: client.map(Arc::new),
                generation: 1,
                down_since,
                reconnecting: false,
                connected_once,
                why: "not connected yet".into(),
            }),
            changed: Condvar::new(),
        }));
        if down_since.is_some() {
            let mut state = link.0.state.lock().unwrap_or_else(|e| e.into_inner());
            link.start_reconnecting(&mut state);
        }
        link
    }

    /// The current client and its generation, waiting for a new connection if the last was
    /// lost within the grace period.
    pub fn current(&self) -> Result<(Arc<Client>, u64), Error> {
        let mut state = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(found) = self.check(&mut state) {
                return Ok(found);
            }
            let deadline = state.down_since.expect("down") + self.0.grace;
            let now = Instant::now();
            if now >= deadline || self.0.connect.is_none() {
                return Err(Error::Closed(state.why.clone()));
            }
            state = self.0.changed.wait_timeout(state, deadline - now).unwrap_or_else(|e| e.into_inner()).0;
        }
    }

    /// The current client without waiting; noticing a lost one starts reconnecting.
    pub fn now(&self) -> Option<(Arc<Client>, u64)> {
        let mut state = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
        self.check(&mut state)
    }

    /// Whether connected, as far as is known.
    pub fn is_up(&self) -> bool {
        self.now().is_some()
    }

    /// Grows with each new connection.
    pub fn generation(&self) -> u64 {
        self.0.state.lock().unwrap_or_else(|e| e.into_inner()).generation
    }

    /// How long the link has been down, if it is.
    pub fn down_for(&self) -> Option<Duration> {
        let mut state = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
        self.check(&mut state);
        state.down_since.map(|since| since.elapsed())
    }

    /// Whether it makes new connections when one is lost.
    pub fn reconnects(&self) -> bool {
        self.0.connect.is_some()
    }

    /// Whether a connection was ever made.
    pub fn connected_once(&self) -> bool {
        self.0.state.lock().unwrap_or_else(|e| e.into_inner()).connected_once
    }

    /// Why the link is down, or last went down.
    pub fn why(&self) -> String {
        self.0.state.lock().unwrap_or_else(|e| e.into_inner()).why.clone()
    }

    /// The live client, or `None` after noting the loss and starting to reconnect.
    fn check(&self, state: &mut State) -> Option<(Arc<Client>, u64)> {
        if let Some(client) = &state.client {
            match client.closed() {
                None => return Some((client.clone(), state.generation)),
                Some(why) => {
                    state.why = why;
                    state.client = None;
                    state.down_since = Some(Instant::now());
                }
            }
        }
        self.start_reconnecting(state);
        None
    }

    fn start_reconnecting(&self, state: &mut State) {
        if state.reconnecting || self.0.connect.is_none() {
            return;
        }
        state.reconnecting = true;
        let inner = Arc::downgrade(&self.0);
        let started = std::thread::Builder::new().name("xs-mount reconnect".into()).spawn(move || {
            let mut backoff = Duration::from_secs(1);
            loop {
                // Stop once nothing else holds the link.
                let Some(inner) = inner.upgrade() else { return };
                let result = (inner.connect.as_ref().expect("a reconnecting link"))();
                let mut state = inner.state.lock().unwrap_or_else(|e| e.into_inner());
                match result {
                    Ok(client) => {
                        state.client = Some(Arc::new(client));
                        state.generation += 1;
                        state.down_since = None;
                        state.reconnecting = false;
                        state.connected_once = true;
                        inner.changed.notify_all();
                        return;
                    }
                    Err(error) => state.why = error.to_string(),
                }
                drop(state);
                drop(inner);
                std::thread::sleep(backoff);
                backoff = (backoff * 2).min(MAX_BACKOFF);
            }
        });
        if started.is_err() {
            state.reconnecting = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn a_link_without_a_way_to_connect_fails_at_once() {
        let link = Link::new(None, None, Duration::from_secs(60));
        let started = Instant::now();
        assert!(link.current().is_err());
        assert!(!link.is_up());
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn a_link_that_starts_down_keeps_trying_without_making_callers_wait() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let counted = attempts.clone();
        let connect: Connect = Box::new(move || {
            counted.fetch_add(1, Ordering::Relaxed);
            Err(Error::Closed("host unreachable".into()))
        });
        let link = Link::reconnecting(None, connect, Duration::from_secs(60));
        let started = Instant::now();
        let error = link.current().err().unwrap();
        assert!(started.elapsed() < Duration::from_secs(1), "past the grace period from the start");
        assert!(matches!(error, Error::Closed(_)));
        while attempts.load(Ordering::Relaxed) == 0 {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(link.why().contains("host unreachable") || link.why() == "not connected yet");
    }
}
