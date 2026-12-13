//! Finds which process uses most of each logical processor.
//!
//! Operating systems report CPU time per process and per processor, but not the
//! combination. Windows only reveals it through the kernel's context-switch trace,
//! which needs administrator permission, so an elevated copy of this program reads
//! the trace and sends results to the app. A thread's "ideal processor" is readable
//! without permission but rarely matches where the thread runs, so it is not used.
//! Linux reports the processor each thread last ran on, which gives an estimate.
// macOS has no source for this, so it only shows the plain usage.
#![cfg_attr(target_os = "macos", allow(dead_code))]

#[cfg(target_os = "linux")]
mod linux;
#[cfg(any(windows, test))]
mod tracker;
#[cfg(windows)]
mod windows;

use eframe::egui;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc::Receiver,
};

#[cfg(windows)]
pub use windows::{HELPER_ARGUMENT, run_helper};

/// The busiest process on one logical processor.
#[derive(Clone, Debug, PartialEq)]
pub struct Owner {
    pub pid: u32,
    /// Empty when no app can be named: the process ended, or it belongs to the kernel.
    pub name: String,
    /// Percent of the logical processor's time.
    pub usage: f32,
}

/// One entry per logical processor; idle processors have no owner.
type Owners = Vec<Option<Owner>>;

#[derive(Clone, Debug, PartialEq)]
enum State {
    /// Waiting for the user to allow the Windows trace.
    #[cfg_attr(not(windows), allow(dead_code))]
    NeedsPermission,
    Starting,
    Live,
    Failed(String),
    #[cfg_attr(any(windows, target_os = "linux"), allow(dead_code))]
    Unsupported,
}

pub struct Monitor {
    state: State,
    owners: Owners,
    rx: Option<Receiver<Result<Owners, String>>>,
    /// Sampling pauses while the Overview page is hidden.
    visible: Arc<AtomicBool>,
}

impl Monitor {
    pub fn new(ctx: &egui::Context) -> Self {
        let mut monitor = Self {
            state: State::Unsupported,
            owners: Vec::new(),
            rx: None,
            visible: Arc::default(),
        };
        #[cfg(windows)]
        if crate::elevation::is_elevated() {
            monitor.start(ctx);
        } else {
            monitor.state = State::NeedsPermission;
        }
        #[cfg(target_os = "linux")]
        monitor.start(ctx);
        #[cfg(not(any(windows, target_os = "linux")))]
        let _ = (ctx, &mut monitor);
        monitor
    }

    /// Starts sampling. On Windows this shows the system's permission prompt
    /// unless the app already runs as administrator.
    pub fn start(&mut self, ctx: &egui::Context) {
        if !self.can_start() && self.rx.is_some() {
            return;
        }
        #[cfg(any(windows, target_os = "linux"))]
        {
            let (tx, rx) = std::sync::mpsc::channel();
            self.rx = Some(rx);
            self.state = State::Starting;
            let visible = self.visible.clone();
            let ctx = ctx.clone();
            let emit = move |result| {
                let sent = tx.send(result).is_ok();
                ctx.request_repaint();
                sent
            };
            #[cfg(windows)]
            let task = move || windows::run(&visible, emit);
            #[cfg(target_os = "linux")]
            let task = move || linux::run(&visible, emit);
            if let Err(error) = std::thread::Builder::new()
                .name("cpu-owners".into())
                .spawn(task)
            {
                self.rx = None;
                self.state = State::Failed(error.to_string());
            }
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        let _ = ctx;
    }

    pub fn poll(&mut self) {
        while let Some(result) = self.rx.as_ref().and_then(crate::worker::receive) {
            match result.and_then(|owners| owners) {
                Ok(owners) => {
                    self.owners = owners;
                    self.state = State::Live;
                }
                Err(error) => {
                    self.rx = None;
                    self.owners.clear();
                    self.state = State::Failed(error);
                }
            }
        }
    }

    pub fn set_visible(&self, visible: bool) {
        self.visible.store(visible, Ordering::Relaxed);
    }

    /// Whether clicking a thread bar should call [`Self::start`].
    pub fn can_start(&self) -> bool {
        matches!(self.state, State::NeedsPermission | State::Failed(_))
    }

    /// Tooltip text for one logical processor, below its usage.
    pub fn describe(&self, processor: usize) -> Option<String> {
        Some(match &self.state {
            State::Unsupported => return None,
            State::NeedsPermission => "Click to show which process uses it most.\n\
                Windows will ask for administrator permission."
                .into(),
            State::Starting => "Looking for the busiest process…".into(),
            State::Failed(error) => format!("{error}\nClick to try again."),
            State::Live => match self.owners.get(processor).and_then(Option::as_ref) {
                Some(owner) if owner.name.is_empty() => return None,
                Some(owner) => format!(
                    "Most used by {} (PID {}): {}{:.1}%",
                    owner.name,
                    owner.pid,
                    if cfg!(target_os = "linux") {
                        "about "
                    } else {
                        ""
                    },
                    owner.usage
                ),
                None => "No process used it in the last second.".into(),
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn monitor(state: State, owners: Owners) -> Monitor {
        Monitor {
            state,
            owners,
            rx: None,
            visible: Arc::default(),
        }
    }

    #[test]
    fn describes_the_busiest_process_and_missing_data() {
        let owner = Owner {
            pid: 42,
            name: "example".into(),
            usage: 37.25,
        };
        let nameless = Owner {
            name: String::new(),
            ..owner.clone()
        };
        let live = monitor(State::Live, vec![Some(owner), None, Some(nameless)]);
        let text = live.describe(0).unwrap();
        assert!(text.contains("example (PID 42)") && text.contains("37.2%"));
        assert_eq!(
            live.describe(2),
            None,
            "a process without a name is left out"
        );
        for processor in [1, 3] {
            assert!(live.describe(processor).unwrap().contains("No process"));
        }
        assert!(!live.can_start());
        assert_eq!(monitor(State::Unsupported, vec![]).describe(0), None);
    }

    #[test]
    fn a_failed_worker_can_be_started_again() {
        let (tx, rx) = std::sync::mpsc::channel();
        let mut failed = monitor(State::Starting, vec![None]);
        failed.rx = Some(rx);
        assert!(!failed.can_start());
        tx.send(Err("fixture".to_owned())).unwrap();
        failed.poll();
        assert!(failed.can_start() && failed.owners.is_empty());
        assert!(failed.describe(0).unwrap().contains("fixture"));
    }
}
