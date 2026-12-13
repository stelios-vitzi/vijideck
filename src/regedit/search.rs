//! Searching a key and everything below it, on a thread of its own.
use super::{Location, data};
use crate::registry::native::Key;
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    time::{Duration, Instant},
};
use windows_sys::Win32::System::Registry::KEY_READ;

/// More results than this are not useful, so the search ends.
pub const LIMIT: usize = 2000;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Scope {
    #[default]
    All,
    Keys,
    Names,
    Data,
}

impl Scope {
    pub const ALL: [Self; 4] = [Self::All, Self::Keys, Self::Names, Self::Data];

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "Everything",
            Self::Keys => "Key names",
            Self::Names => "Value names",
            Self::Data => "Data",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Match {
    pub key: Location,
    /// The name and data of the value, unless the key itself matches.
    pub value: Option<(String, String)>,
}

#[derive(Debug, Default)]
pub struct Update {
    /// Matches since the last update.
    pub matches: Vec<Match>,
    /// Keys read so far.
    pub keys: usize,
    /// Keys that this account may not read.
    pub denied: usize,
    pub finished: bool,
}

/// A running search. Dropping it ends the search.
pub struct Search {
    updates: Receiver<Update>,
    stop: Arc<AtomicBool>,
}

impl Drop for Search {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Search {
    pub fn start(key: Location, text: &str, scope: Scope) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, updates) = mpsc::channel();
        let mut walk = Walk {
            text: text.to_lowercase(),
            scope,
            stop: stop.clone(),
            tx,
            sent: Instant::now(),
            found: 0,
            update: Update::default(),
        };
        // When no thread starts, polling reports a stopped worker.
        let _ = std::thread::Builder::new()
            .name("registry-search".into())
            .spawn(move || {
                walk.visit(&key, true);
                walk.update.finished = true;
                walk.send();
            });
        Self { updates, stop }
    }

    /// `None` while there is nothing new.
    pub fn poll(&self) -> Option<Result<Update, String>> {
        crate::worker::receive(&self.updates)
    }
}

struct Walk {
    text: String,
    scope: Scope,
    stop: Arc<AtomicBool>,
    tx: Sender<Update>,
    sent: Instant,
    found: usize,
    update: Update,
}

impl Walk {
    fn send(&mut self) {
        let next = Update {
            keys: self.update.keys,
            denied: self.update.denied,
            ..Default::default()
        };
        // Nobody listens any more once the search was dropped, which also sets `stop`.
        let _ = self.tx.send(std::mem::replace(&mut self.update, next));
        self.sent = Instant::now();
    }

    fn matches(&self, scope: Scope, text: &str) -> bool {
        (self.scope == Scope::All || self.scope == scope)
            && text.to_lowercase().contains(&self.text)
    }

    fn add(&mut self, key: &Location, value: Option<(String, String)>) {
        if self.found < LIMIT {
            self.found += 1;
            let key = key.clone();
            self.update.matches.push(Match { key, value });
        }
    }

    fn visit(&mut self, location: &Location, start: bool) {
        if self.found >= LIMIT || self.stop.load(Ordering::Relaxed) {
            return;
        }
        if self.sent.elapsed() > Duration::from_millis(100) {
            self.send();
        }
        self.update.keys += 1;
        if !start && self.matches(Scope::Keys, location.name()) {
            self.add(location, None);
        }
        // Links below the start lead to keys found elsewhere, or in circles.
        let root = location.root.handle();
        let Ok(key) = Key::open_at(root, &location.path, KEY_READ, start) else {
            self.update.denied += 1;
            return;
        };
        if self.scope != Scope::Keys {
            for value in key.values().unwrap_or_default() {
                if self.matches(Scope::Names, &value.name)
                    || self.matches(Scope::Data, &data::full_text(&value))
                {
                    let preview = data::preview(&value);
                    self.add(location, Some((value.name, preview)));
                }
            }
        }
        for subkey in key.subkeys().unwrap_or_default() {
            self.visit(&location.child(&subkey), false);
        }
    }
}
