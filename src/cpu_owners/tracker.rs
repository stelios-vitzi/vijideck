//! Turns context switches into CPU time per process and logical processor.
use std::collections::HashMap;

/// One second in the trace's 100 ns units.
pub const WINDOW: i64 = 10_000_000;

#[derive(Clone, Copy)]
struct Running {
    thread: u32,
    since: i64,
}

/// The busiest process of each processor as `(pid, percent)`.
pub type Busiest = Vec<Option<(u32, f32)>>;

pub struct Tracker {
    /// Thread running on each processor, once its first switch was seen.
    running: Vec<Option<Running>>,
    processes: HashMap<u32, u32>,
    /// Time used in the current window by `(processor, pid)`.
    used: HashMap<(usize, u32), i64>,
    window: Option<i64>,
}

impl Tracker {
    /// `threads` maps the threads that already exist to their processes.
    pub fn new(processors: usize, threads: HashMap<u32, u32>) -> Self {
        Self {
            running: vec![None; processors],
            processes: threads,
            used: HashMap::new(),
            window: None,
        }
    }

    pub fn thread_started(&mut self, thread: u32, process: u32) {
        self.processes.insert(thread, process);
    }

    /// Records that `processor` switched from thread `old` to `new`. Returns the
    /// finished window when this event is the first one after it.
    pub fn switched(&mut self, processor: usize, time: i64, old: u32, new: u32) -> Option<Busiest> {
        let start = *self.window.get_or_insert(time);
        let finished = (time >= start + WINDOW).then(|| self.finish(start, time));
        if processor < self.running.len() {
            if let Some(running) = self.running[processor] {
                // The event names the thread that ran until now, even if an
                // earlier event was lost.
                self.credit(processor, old, time - running.since);
            }
            self.running[processor] = Some(Running {
                thread: new,
                since: time,
            });
        }
        finished
    }

    fn credit(&mut self, processor: usize, thread: u32, time: i64) {
        // Thread 0 is the idle loop.
        if thread != 0
            && time > 0
            && let Some(&process) = self.processes.get(&thread)
        {
            *self.used.entry((processor, process)).or_default() += time;
        }
    }

    fn finish(&mut self, start: i64, time: i64) -> Busiest {
        // Threads that kept running have had no switch event yet.
        for processor in 0..self.running.len() {
            if let Some(running) = self.running[processor] {
                self.credit(processor, running.thread, time - running.since);
                self.running[processor] = Some(Running {
                    since: running.since.max(time),
                    ..running
                });
            }
        }
        self.window = Some(time);
        let length = (time - start) as f32;
        let mut busiest = vec![None; self.running.len()];
        for ((processor, process), used) in self.used.drain() {
            let usage = (used as f32 / length * 100.0).min(100.0);
            let best: &mut Option<(u32, f32)> = &mut busiest[processor];
            if best.is_none_or(|(_, highest)| usage > highest) {
                *best = Some((process, usage));
            }
        }
        busiest
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tracker() -> Tracker {
        Tracker::new(2, HashMap::from([(10, 1), (11, 1), (20, 2)]))
    }

    fn rounded(busiest: Busiest) -> Vec<Option<(u32, i32)>> {
        busiest
            .into_iter()
            .map(|owner| owner.map(|(pid, usage)| (pid, usage.round() as i32)))
            .collect()
    }

    #[test]
    fn sums_threads_of_one_process_per_processor() {
        let mut tracker = tracker();
        assert!(tracker.switched(0, 0, 0, 10).is_none());
        tracker.switched(0, WINDOW * 2 / 10, 10, 20);
        tracker.switched(0, WINDOW * 5 / 10, 20, 11);
        tracker.switched(0, WINDOW * 7 / 10, 11, 0);
        // Process 1 ran 20% + 20%, process 2 ran 30%.
        let busiest = tracker.switched(1, WINDOW, 0, 0).unwrap();
        assert_eq!(rounded(busiest), [Some((1, 40)), None]);
    }

    #[test]
    fn counts_a_thread_that_never_switches_away() {
        let mut tracker = tracker();
        tracker.switched(0, 0, 0, 20);
        tracker.switched(1, 0, 0, 0);
        for window in 1..=2 {
            let busiest = tracker.switched(1, WINDOW * window, 0, 0).unwrap();
            assert_eq!(rounded(busiest), [Some((2, 100)), None]);
        }
    }

    #[test]
    fn learns_new_threads_and_ignores_unknown_threads_and_processors() {
        let mut tracker = tracker();
        tracker.thread_started(30, 3);
        tracker.switched(0, 0, 0, 30);
        tracker.switched(1, 0, 0, 99);
        tracker.switched(7, 0, 0, 10);
        tracker.switched(0, WINDOW / 4, 30, 0);
        let busiest = tracker.switched(0, WINDOW, 0, 0).unwrap();
        assert_eq!(rounded(busiest), [Some((3, 25)), None]);
    }

    #[test]
    fn tolerates_events_out_of_order() {
        let mut tracker = tracker();
        tracker.switched(0, 100, 0, 10);
        tracker.switched(0, 50, 10, 20);
        let busiest = tracker.switched(0, 100 + WINDOW, 20, 0).unwrap();
        assert_eq!(rounded(busiest), [Some((2, 100)), None]);
    }
}
