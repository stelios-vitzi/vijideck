//! Estimates processor owners from the processor each thread last ran on.
use super::{Owner, Owners};
use std::{
    collections::HashMap,
    fs,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

/// Threads by process and thread ID.
type Threads = HashMap<(u32, u32), Thread>;

struct Thread {
    ticks: u64,
    processor: usize,
    started: u64,
}

pub(super) fn run(visible: &AtomicBool, emit: impl Fn(Result<Owners, String>) -> bool) {
    // SAFETY: sysconf only reads a system constant.
    let per_second = unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as f32;
    let mut previous: Option<(Instant, Threads)> = None;
    loop {
        if !visible.load(Ordering::Relaxed) {
            previous = None;
            std::thread::sleep(Duration::from_millis(200));
            continue;
        }
        let processors = processors(&fs::read_to_string("/proc/stat").unwrap_or_default());
        let now = Instant::now();
        let threads = snapshot();
        if let Some((then, before)) = &previous {
            let elapsed = now.duration_since(*then).as_secs_f32().max(0.001);
            let mut used: HashMap<(usize, u32), u64> = HashMap::new();
            for (&(pid, tid), thread) in &threads {
                let ticks = match before.get(&(pid, tid)) {
                    Some(old) if old.started == thread.started => {
                        thread.ticks.saturating_sub(old.ticks)
                    }
                    _ => thread.ticks,
                };
                if ticks > 0 {
                    *used.entry((thread.processor, pid)).or_default() += ticks;
                }
            }
            let owners = processors
                .iter()
                .map(|processor| {
                    let (pid, ticks) = used
                        .iter()
                        .filter(|((used, _), _)| used == processor)
                        .map(|((_, pid), ticks)| (*pid, *ticks))
                        .max_by_key(|(_, ticks)| *ticks)?;
                    Some(Owner {
                        pid,
                        name: name(pid),
                        usage: (ticks as f32 / per_second / elapsed * 100.0).min(100.0),
                    })
                })
                .collect();
            if !emit(Ok(owners)) {
                return;
            }
        }
        previous = Some((now, threads));
        std::thread::sleep(Duration::from_secs(1));
    }
}

/// Empty for ended processes and for kernel threads, which have no command line.
fn name(pid: u32) -> String {
    let read = |file: &str| fs::read(format!("/proc/{pid}/{file}")).unwrap_or_default();
    if read("cmdline").is_empty() {
        return String::new();
    }
    String::from_utf8_lossy(&read("comm")).trim().to_owned()
}

/// Numbers of the online processors, in the order other readings use.
fn processors(stat: &str) -> Vec<usize> {
    stat.lines()
        .filter_map(|line| {
            let name = line.split_whitespace().next()?;
            name.strip_prefix("cpu")?.parse().ok()
        })
        .collect()
}

fn snapshot() -> Threads {
    let numbers = |path: String| {
        fs::read_dir(path)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| entry.file_name().to_str()?.parse::<u32>().ok())
    };
    let mut threads = HashMap::new();
    for pid in numbers("/proc".into()) {
        for tid in numbers(format!("/proc/{pid}/task")) {
            if let Some(thread) = fs::read_to_string(format!("/proc/{pid}/task/{tid}/stat"))
                .ok()
                .and_then(|stat| parse(&stat))
            {
                threads.insert((pid, tid), thread);
            }
        }
    }
    threads
}

/// The command name may contain spaces and parentheses, so fields are counted
/// from its closing parenthesis. The first one after it is field 3.
fn parse(stat: &str) -> Option<Thread> {
    let fields: Vec<_> = stat.rsplit_once(')')?.1.split_whitespace().collect();
    let field = |number: usize| fields.get(number - 3)?.parse::<u64>().ok();
    Some(Thread {
        ticks: field(14)? + field(15)?,
        started: field(22)?,
        processor: field(39)? as usize,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_threads_with_unusual_names_and_offline_processors() {
        let stat = "294 (a) b) R 293 294 294 34816 294 4194560 813 1080 0 1 3 4 0 4 20 0 1 0 2925953 3358720 399 1 2 3 4 5 6 0 0 0 0 0 0 0 17 8 0 0";
        let thread = parse(stat).unwrap();
        assert_eq!(
            (thread.ticks, thread.started, thread.processor),
            (7, 2925953, 8)
        );
        assert!(parse("294 (short) R 1").is_none());
        assert_eq!(processors("cpu  1 2\ncpu0 1\ncpu2 1\nintr 5\n"), [0, 2]);
    }

    #[test]
    fn names_the_process_that_keeps_a_processor_busy() {
        use std::sync::{Arc, mpsc};
        let done = Arc::new(AtomicBool::new(false));
        let stop = done.clone();
        let (ready, pinned) = mpsc::channel();
        let busy = std::thread::spawn(move || {
            // SAFETY: The set is a live local, and 0 means the calling thread. Staying
            // on the current processor respects limits set by containers.
            unsafe {
                let processor = libc::sched_getcpu() as usize;
                let mut set: libc::cpu_set_t = std::mem::zeroed();
                libc::CPU_SET(processor, &mut set);
                libc::sched_setaffinity(0, std::mem::size_of_val(&set), &set);
                ready.send(processor).unwrap();
            }
            while !stop.load(Ordering::Relaxed) {
                std::hint::spin_loop();
            }
        });
        let processor = pinned.recv().unwrap();
        let (tx, rx) = mpsc::channel();
        run(&AtomicBool::new(true), |owners| {
            tx.send(owners).unwrap();
            false
        });
        done.store(true, Ordering::Relaxed);
        busy.join().unwrap();
        let index = processors(&fs::read_to_string("/proc/stat").unwrap())
            .iter()
            .position(|number| *number == processor)
            .unwrap();
        let owners = rx.recv().unwrap().unwrap();
        let owner = owners[index].as_ref().unwrap();
        assert_eq!(owner.pid, std::process::id());
        assert!(owner.usage > 30.0, "{owner:?}");
    }

    #[test]
    fn finds_this_process() {
        let pid = std::process::id();
        assert!(!name(pid).is_empty() && name(u32::MAX).is_empty());
        assert!(snapshot().keys().any(|(process, _)| *process == pid));
    }
}
