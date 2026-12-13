//! Long-lived sampling worker. It owns the `sysinfo` state, resolves session
//! membership once per second, and sends owned results to the view.
use super::{Container, Reason, Record, Sample, Target};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, RecvTimeoutError, Sender},
    time::{Duration, Instant},
};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

const TICK: Duration = Duration::from_secs(1);
/// Working directories and command lines are re-read every few ticks; new
/// descendants are still found every tick through their parent links.
const PATH_REFRESH_TICKS: u64 = 3;
const PORT_REFRESH_TICKS: u64 = 2;
const DOCKER_INTERVAL: Duration = Duration::from_secs(5);
const DOCKER_RETRY: Duration = Duration::from_secs(30);
const MAX_CANDIDATES: usize = 400;

pub enum Command {
    /// List processes and detected projects for the picker.
    Scan,
    Start(Request),
    Stop,
    Exclude(u32),
    Include(u32),
}

pub enum Request {
    Process { pid: u32, start: u64, name: String },
    Folder(String),
}

pub enum Event {
    Candidates(Candidates),
    Started(Target),
    Rejected(String),
    Tick(Box<Tick>),
    Ended(String),
}

#[derive(Default)]
pub struct Candidates {
    pub processes: Vec<Candidate>,
    pub projects: Vec<Project>,
}

#[derive(Clone)]
pub struct Candidate {
    pub pid: u32,
    pub start: u64,
    pub name: String,
    pub exe: Option<PathBuf>,
    pub cpu: f32,
    pub memory: u64,
    pub descendants: usize,
}

#[derive(Clone)]
pub struct Project {
    pub root: PathBuf,
    pub processes: usize,
    pub names: Vec<String>,
}

#[derive(Clone)]
pub struct Member {
    pub pid: u32,
    pub name: String,
    pub exe: Option<PathBuf>,
    pub reason: Reason,
    pub cpu: f32,
    pub memory: u64,
    pub read_rate: f64,
    pub write_rate: f64,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Listener {
    pub protocol: &'static str,
    pub address: std::net::SocketAddr,
    pub pid: u32,
    pub name: String,
}

#[derive(Clone, PartialEq)]
pub enum Docker {
    /// The target is a process, so containers do not apply.
    NotApplicable,
    Pending,
    Ready,
    Unavailable(String),
}

pub struct Tick {
    pub sample: Sample,
    pub members: Vec<Member>,
    pub listeners: Vec<Listener>,
    pub containers: Vec<Container>,
    pub docker: Docker,
}

pub fn spawn(ctx: eframe::egui::Context) -> (Sender<Command>, Receiver<Event>) {
    let (tx, commands) = mpsc::channel();
    let (events, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("profiler-worker".into())
        .spawn(move || {
            let mut worker = Worker::new();
            loop {
                let command = match worker.active.as_ref() {
                    Some(active) => {
                        let wait = active.next.saturating_duration_since(Instant::now());
                        match commands.recv_timeout(wait) {
                            Ok(command) => Some(command),
                            Err(RecvTimeoutError::Timeout) => None,
                            Err(RecvTimeoutError::Disconnected) => break,
                        }
                    }
                    None => match commands.recv() {
                        Ok(command) => Some(command),
                        Err(_) => break,
                    },
                };
                let mut out = Vec::new();
                if let Some(command) = command {
                    worker.handle(command, &mut out);
                }
                if worker
                    .active
                    .as_ref()
                    .is_some_and(|active| Instant::now() >= active.next)
                {
                    out.extend(worker.tick());
                }
                if out.is_empty() {
                    continue;
                }
                for event in out {
                    if events.send(event).is_err() {
                        return;
                    }
                }
                ctx.request_repaint();
            }
        })
        .expect("start profiler worker");
    (tx, rx)
}

struct Active {
    target: Target,
    excluded: HashSet<u32>,
    started: Instant,
    last: Instant,
    next: Instant,
    ticks: u64,
    /// Members refreshed on the previous tick. Disk counters of newly joined
    /// processes cover an unknown span and are skipped for one tick.
    seen: HashSet<u32>,
    listeners: Vec<Listener>,
    containers: Vec<Container>,
    docker: Docker,
    docker_job: Option<Receiver<Result<Vec<Container>, String>>>,
    docker_due: Instant,
}

struct Worker {
    system: System,
    active: Option<Active>,
    home: Option<PathBuf>,
    roots: HashMap<PathBuf, Option<PathBuf>>,
}

impl Worker {
    fn new() -> Self {
        Self {
            system: System::new(),
            active: None,
            home: home_dir(),
            roots: HashMap::new(),
        }
    }

    fn handle(&mut self, command: Command, out: &mut Vec<Event>) {
        match command {
            // Refreshing every process mid-session would split members'
            // counter intervals, so the picker pauses while recording.
            Command::Scan if self.active.is_none() => out.push(Event::Candidates(self.scan())),
            Command::Scan => {}
            Command::Start(request) => {
                let target = match request {
                    Request::Process { pid, start, name } => {
                        if pid <= 4 || pid == std::process::id() || start == 0 {
                            out.push(Event::Rejected(
                                "This process cannot be profiled by VijiDeck.".into(),
                            ));
                            return;
                        }
                        Target::Process { pid, start, name }
                    }
                    Request::Folder(text) => match super::validate_root(&text) {
                        Ok(root) => Target::Project { root },
                        Err(error) => {
                            out.push(Event::Rejected(error));
                            return;
                        }
                    },
                };
                self.start(target.clone());
                out.push(Event::Started(target));
            }
            Command::Stop => self.active = None,
            Command::Exclude(pid) => {
                if let Some(active) = &mut self.active {
                    active.excluded.insert(pid);
                }
            }
            Command::Include(pid) => {
                if let Some(active) = &mut self.active {
                    active.excluded.remove(&pid);
                }
            }
        }
    }

    fn start(&mut self, target: Target) {
        let now = Instant::now();
        let project = matches!(target, Target::Project { .. });
        let mut active = Active {
            target,
            excluded: HashSet::new(),
            started: now,
            last: now,
            next: now + TICK,
            ticks: 0,
            seen: HashSet::new(),
            listeners: Vec::new(),
            containers: Vec::new(),
            docker: if project {
                Docker::Pending
            } else {
                Docker::NotApplicable
            },
            docker_job: None,
            docker_due: now,
        };
        // Prime CPU and disk counters so the first sample covers one tick.
        let members = self.resolve(&active, true);
        self.refresh_members(&members);
        active.seen = members.iter().map(|(pid, _)| *pid).collect();
        self.active = Some(active);
    }

    fn resolve(&mut self, active: &Active, paths: bool) -> Vec<(u32, Reason)> {
        let project = matches!(active.target, Target::Project { .. });
        let mut kind = ProcessRefreshKind::nothing();
        if paths {
            kind = kind.with_exe(UpdateKind::OnlyIfNotSet);
        }
        if project && paths {
            kind = kind
                .with_cwd(UpdateKind::OnlyIfNotSet)
                .with_cmd(UpdateKind::OnlyIfNotSet);
        }
        self.system
            .refresh_processes_specifics(ProcessesToUpdate::All, true, kind);
        let records: Vec<_> = self
            .system
            .processes()
            .iter()
            .map(|(pid, p)| Record {
                pid: pid.as_u32(),
                parent: p.parent().map(Pid::as_u32),
                start: p.start_time(),
                exe: p.exe(),
                cwd: p.cwd(),
                cmd: p.cmd(),
            })
            .collect();
        super::members(
            &active.target,
            &records,
            &active.excluded,
            std::process::id(),
        )
    }

    fn refresh_members(&mut self, members: &[(u32, Reason)]) {
        let pids: Vec<_> = members.iter().map(|(pid, _)| Pid::from_u32(*pid)).collect();
        if pids.is_empty() {
            return;
        }
        self.system.refresh_processes_specifics(
            ProcessesToUpdate::Some(&pids),
            true,
            ProcessRefreshKind::nothing()
                .with_cpu()
                .with_memory()
                .with_disk_usage(),
        );
    }

    fn tick(&mut self) -> Option<Event> {
        let mut active = self.active.take()?;
        active.ticks += 1;
        let members = self.resolve(&active, active.ticks % PATH_REFRESH_TICKS == 0);
        if members.is_empty() && matches!(active.target, Target::Process { .. }) {
            return Some(Event::Ended("The process exited.".into()));
        }
        self.refresh_members(&members);
        let now = Instant::now();
        let interval = now.duration_since(active.last).as_secs_f64().max(0.001);
        let mut sample = Sample {
            at: now.duration_since(active.started).as_secs_f64(),
            interval,
            processes: members.len() as u32,
            ..Default::default()
        };
        let mut rows = Vec::with_capacity(members.len());
        for (pid, reason) in &members {
            let Some(process) = self.system.process(Pid::from_u32(*pid)) else {
                continue;
            };
            let disk = process.disk_usage();
            let (read, written) = if active.seen.contains(pid) {
                (disk.read_bytes, disk.written_bytes)
            } else {
                (0, 0)
            };
            sample.cpu += process.cpu_usage();
            sample.memory += process.memory();
            sample.read_bytes += read;
            sample.write_bytes += written;
            rows.push(Member {
                pid: *pid,
                name: process.name().to_string_lossy().into_owned(),
                exe: process.exe().map(ToOwned::to_owned),
                reason: *reason,
                cpu: process.cpu_usage(),
                memory: process.memory(),
                read_rate: read as f64 / interval,
                write_rate: written as f64 / interval,
            });
        }
        if active.ticks % PORT_REFRESH_TICKS == 1 {
            active.listeners = self.listeners(&rows);
        }
        self.poll_docker(&mut active, now);
        for container in &active.containers {
            sample.container_cpu += container.cpu.unwrap_or(0.0);
            sample.container_memory += container.memory.unwrap_or(0);
        }
        active.seen = members.iter().map(|(pid, _)| *pid).collect();
        active.last = now;
        active.next = (active.next + TICK).max(now + TICK / 2);
        let tick = Tick {
            sample,
            members: rows,
            listeners: active.listeners.clone(),
            containers: active.containers.clone(),
            docker: active.docker.clone(),
        };
        self.active = Some(active);
        Some(Event::Tick(Box::new(tick)))
    }

    fn listeners(&self, members: &[Member]) -> Vec<Listener> {
        let names: HashMap<u32, &str> = members.iter().map(|m| (m.pid, m.name.as_str())).collect();
        let (ports, _) = crate::ports::sockets();
        let mut listeners: Vec<_> = ports
            .into_iter()
            .filter(|port| port.state == "Listen" || port.key.protocol == "UDP")
            .filter_map(|port| {
                let pid = port.key.pid?;
                Some(Listener {
                    protocol: port.key.protocol,
                    address: port.key.local,
                    pid,
                    name: (*names.get(&pid)?).to_owned(),
                })
            })
            .collect();
        listeners.sort_by_key(|l| (l.address.port(), l.protocol, l.pid, l.address));
        listeners.dedup_by(|a, b| {
            a.address.port() == b.address.port() && a.protocol == b.protocol && a.pid == b.pid
        });
        listeners
    }

    fn poll_docker(&self, active: &mut Active, now: Instant) {
        let Target::Project { root } = &active.target else {
            return;
        };
        if let Some(job) = &active.docker_job
            && let Some(result) = crate::worker::poll(job)
        {
            active.docker_job = None;
            match result {
                Ok(containers) => {
                    active.containers = containers;
                    active.docker = Docker::Ready;
                    active.docker_due = now + DOCKER_INTERVAL;
                }
                Err(error) => {
                    active.containers.clear();
                    active.docker = Docker::Unavailable(error);
                    active.docker_due = now + DOCKER_RETRY;
                }
            }
        }
        if active.docker_job.is_none() && now >= active.docker_due {
            let root = root.clone();
            active.docker_job = Some(crate::worker::spawn(move || docker_containers(&root)));
        }
    }

    fn scan(&mut self) -> Candidates {
        self.system.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing()
                .with_cpu()
                .with_memory()
                .with_exe(UpdateKind::OnlyIfNotSet)
                .with_cwd(UpdateKind::OnlyIfNotSet),
        );
        let own = std::process::id();
        let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
        for (pid, process) in self.system.processes() {
            if let Some(parent) = process.parent()
                && parent != *pid
                && self
                    .system
                    .process(parent)
                    .is_some_and(|p| p.start_time() <= process.start_time())
            {
                children
                    .entry(parent.as_u32())
                    .or_default()
                    .push(pid.as_u32());
            }
        }
        let descendants = |pid: u32| {
            let mut stack = vec![pid];
            let mut seen = HashSet::new();
            while let Some(next) = stack.pop() {
                for child in children.get(&next).into_iter().flatten() {
                    if seen.insert(*child) {
                        stack.push(*child);
                    }
                }
            }
            seen.len()
        };
        let mut processes: Vec<_> = self
            .system
            .processes()
            .iter()
            .filter(|(pid, p)| pid.as_u32() > 4 && pid.as_u32() != own && p.start_time() != 0)
            .map(|(pid, p)| Candidate {
                pid: pid.as_u32(),
                start: p.start_time(),
                name: p.name().to_string_lossy().into_owned(),
                exe: p.exe().map(ToOwned::to_owned),
                cpu: p.cpu_usage(),
                memory: p.memory(),
                descendants: descendants(pid.as_u32()),
            })
            .collect();
        processes.sort_by(|a, b| {
            b.cpu
                .total_cmp(&a.cpu)
                .then(b.memory.cmp(&a.memory))
                .then(a.pid.cmp(&b.pid))
        });
        processes.truncate(MAX_CANDIDATES);

        if self.roots.len() > 4096 {
            self.roots.clear();
        }
        let mut projects: HashMap<PathBuf, Project> = HashMap::new();
        for (pid, process) in self.system.processes() {
            if pid.as_u32() == own || pid.as_u32() <= 4 {
                continue;
            }
            let Some(cwd) = process.cwd() else { continue };
            let home = self.home.as_deref();
            let root = self
                .roots
                .entry(cwd.to_owned())
                .or_insert_with(|| super::project_root(cwd, home, &mut super::marker))
                .clone();
            if let Some(root) = root {
                let project = projects.entry(root.clone()).or_insert_with(|| Project {
                    root,
                    processes: 0,
                    names: Vec::new(),
                });
                project.processes += 1;
                let name = process.name().to_string_lossy().into_owned();
                if project.names.len() < 4 && !project.names.contains(&name) {
                    project.names.push(name);
                }
            }
        }
        let mut projects: Vec<_> = projects.into_values().collect();
        projects.sort_by(|a, b| b.processes.cmp(&a.processes).then(a.root.cmp(&b.root)));
        Candidates {
            processes,
            projects,
        }
    }
}

fn docker_containers(root: &Path) -> Result<Vec<Container>, String> {
    let text = crate::docker::client::docker(&[
        "ps".into(),
        "--all".into(),
        "--no-trunc".into(),
        "--filter".into(),
        "label=com.docker.compose.project.working_dir".into(),
        "--format".into(),
        super::CONTAINER_FORMAT.into(),
    ])?;
    let mut containers = super::project_containers(&text, root)?;
    let running: Vec<String> = containers
        .iter()
        .filter(|c| c.state == "running")
        .map(|c| c.id.clone())
        .collect();
    if !running.is_empty() {
        let mut args = vec![
            "stats".into(),
            "--no-stream".into(),
            "--no-trunc".into(),
            "--format".into(),
            super::STATS_FORMAT.into(),
        ];
        args.extend(running);
        let stats = crate::docker::client::docker(&args)?;
        super::apply_stats(&mut containers, &stats);
    }
    Ok(containers)
}

fn home_dir() -> Option<PathBuf> {
    let name = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Disposable sleeping child, killed and reaped on drop.
    struct Sleeper(std::process::Child);

    impl Drop for Sleeper {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn spawn_sleeper(dir: Option<&Path>) -> Sleeper {
        #[cfg(windows)]
        let mut command = {
            let mut command = std::process::Command::new("powershell.exe");
            command.args(["-NoProfile", "-Command", "Start-Sleep -Seconds 30"]);
            command
        };
        #[cfg(not(windows))]
        let mut command = {
            let mut command = std::process::Command::new("sleep");
            command.arg("30");
            command
        };
        if let Some(dir) = dir {
            command.current_dir(dir);
        }
        Sleeper(
            command
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .expect("spawn disposable fixture"),
        )
    }

    fn start_time(pid: u32) -> u64 {
        let mut system = System::new();
        system.refresh_processes(ProcessesToUpdate::Some(&[Pid::from_u32(pid)]), true);
        system.process(Pid::from_u32(pid)).unwrap().start_time()
    }

    /// Profiles a disposable child process and checks that it is sampled and
    /// that the session ends when the child exits.
    #[test]
    fn samples_a_disposable_child_until_it_exits() {
        let mut child = spawn_sleeper(None);
        let pid = child.0.id();
        let mut worker = Worker::new();
        let mut out = Vec::new();
        worker.handle(
            Command::Start(Request::Process {
                pid,
                start: start_time(pid),
                name: "fixture".into(),
            }),
            &mut out,
        );
        assert!(matches!(out.as_slice(), [Event::Started(_)]));
        let Some(Event::Tick(tick)) = worker.tick() else {
            panic!("expected a sample while the child runs");
        };
        let member = tick.members.iter().find(|m| m.pid == pid).unwrap();
        assert_eq!(member.reason, Reason::Target);
        assert!(tick.sample.processes >= 1);
        assert!(tick.sample.memory > 0);
        assert!(tick.docker == Docker::NotApplicable);
        child.0.kill().unwrap();
        child.0.wait().unwrap();
        assert!(matches!(worker.tick(), Some(Event::Ended(_))));
        assert!(worker.active.is_none());
    }

    /// A child started inside a disposable folder joins that folder's project
    /// through the working directory the operating system reports.
    #[test]
    fn project_includes_a_child_started_in_the_folder() {
        let dir = std::env::temp_dir().join(format!("vijideck-profiler-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let child = spawn_sleeper(Some(&dir));
        let pid = child.0.id();
        let mut worker = Worker::new();
        let mut out = Vec::new();
        worker.handle(
            Command::Start(Request::Folder(dir.to_string_lossy().into_owned())),
            &mut out,
        );
        assert!(matches!(
            out.as_slice(),
            [Event::Started(Target::Project { .. })]
        ));
        let Some(Event::Tick(tick)) = worker.tick() else {
            panic!("expected a project sample");
        };
        let member = tick.members.iter().find(|m| m.pid == pid);
        assert_eq!(
            member.map(|m| m.reason),
            Some(Reason::WorkingDirectory),
            "child in {} was not matched",
            dir.display()
        );
        assert!(tick.members.iter().all(|m| m.pid != std::process::id()));
        // Excluding the child removes it and its descendants on the next tick.
        worker.handle(Command::Exclude(pid), &mut out);
        let Some(Event::Tick(tick)) = worker.tick() else {
            panic!("project sessions continue without members");
        };
        assert!(tick.members.iter().all(|m| m.pid != pid));
        worker.handle(Command::Stop, &mut out);
        assert!(worker.active.is_none());
        drop(child);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_protected_targets_and_invalid_folders() {
        let mut worker = Worker::new();
        let mut out = Vec::new();
        for request in [
            Request::Process {
                pid: std::process::id(),
                start: 1,
                name: "self".into(),
            },
            Request::Process {
                pid: 4,
                start: 1,
                name: "system".into(),
            },
            Request::Folder("relative".into()),
        ] {
            worker.handle(Command::Start(request), &mut out);
        }
        assert_eq!(out.len(), 3);
        assert!(out.iter().all(|event| matches!(event, Event::Rejected(_))));
        assert!(worker.active.is_none());
    }
}
