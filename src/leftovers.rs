//! Finds background developer processes left running after the program or
//! terminal that started them closed, and ends them after a fresh check.
//!
//! Assessment is pure and callable without egui or platform access. Window and
//! memory probes live in [`native`]; the view lives in `memory_ui`.
mod native;

use crate::{process_control::Identity, profiler};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    ffi::OsString,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use sysinfo::{
    Pid, ProcessRefreshKind, ProcessStatus, ProcessesToUpdate, Signal, System, UpdateKind,
};

/// Time between the two CPU readings of a scan.
const CPU_SAMPLE: Duration = Duration::from_secs(2);
/// Combined CPU use of a process tree, in percent of one core, that counts as idle.
const IDLE_CPU: f32 = 1.0;
/// Newer processes may still be starting up, or belong to a running job.
const RECENT_SECONDS: u64 = 10 * 60;

/// How an operating system records that a parent has gone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Platform {
    /// Children keep the PID of their dead parent.
    Windows,
    /// Children are handed to init, launchd, or the user's systemd.
    Unix,
}

impl Platform {
    const CURRENT: Self = if cfg!(windows) {
        Self::Windows
    } else {
        Self::Unix
    };
}

/// What is known about one running process.
#[derive(Clone, Debug)]
struct Facts {
    pid: u32,
    parent: Option<u32>,
    start: u64,
    name: String,
    exe: Option<PathBuf>,
    cwd: Option<PathBuf>,
    cmd: Vec<OsString>,
    same_user: bool,
    /// Windows: login session. Unix: PID of the session leader, often a shell.
    session: Option<u32>,
    cpu: f32,
}

/// Whether a process shows something to the user. Ordered by how much it
/// argues against ending the process.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Presence {
    None,
    #[cfg_attr(not(windows), allow(dead_code))]
    Hidden,
    Unknown,
    Visible,
}

#[derive(Clone, Debug, Default)]
struct Network {
    listening: BTreeSet<u16>,
    connected: bool,
}

/// A reason to look twice. Findings with any caution are never preselected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Caution {
    Listening(Vec<u16>),
    Connected,
    NetworkUnknown,
    Busy,
    Recent,
    HiddenWindow,
    WindowsUnknown,
    Daemon,
    SessionOpen,
    ParentUncertain,
    Bundled,
    OtherPrograms(Vec<String>),
}

impl Caution {
    pub fn text(&self) -> String {
        match self {
            Self::Listening(ports) => {
                let shown: Vec<_> = ports.iter().take(3).map(u16::to_string).collect();
                let more = if ports.len() > 3 { " and more" } else { "" };
                format!(
                    "Still listening on port{} {}{more}",
                    if ports.len() == 1 { "" } else { "s" },
                    shown.join(", ")
                )
            }
            Self::Connected => "Still using the network".into(),
            Self::NetworkUnknown => "Network use could not be checked".into(),
            Self::Busy => "Using the CPU right now".into(),
            Self::Recent => "Started less than 10 minutes ago".into(),
            Self::HiddenWindow => "Has a hidden window, so it may run on purpose".into(),
            Self::WindowsUnknown => "Open windows could not be checked".into(),
            Self::Daemon => "Started as a background daemon".into(),
            Self::SessionOpen => "The terminal it started in is still open".into(),
            Self::ParentUncertain => "Git Bash tool, so its parent cannot be confirmed".into(),
            Self::Bundled => "Belongs to an installed app".into(),
            Self::OtherPrograms(names) => format!("Also started {}", names.join(", ")),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Member {
    pub pid: u32,
    pub start: u64,
    pub name: String,
    /// Memory that only this process uses, freed when it exits.
    pub memory: u64,
}

/// A leftover process and everything it started.
#[derive(Clone, Debug)]
pub struct Finding {
    pub name: String,
    /// The program that `name` refers to.
    pub exe: Option<PathBuf>,
    pub project: Option<PathBuf>,
    /// The root process comes first, then its descendants in start order.
    pub members: Vec<Member>,
    pub reasons: Vec<String>,
    pub cautions: Vec<Caution>,
    /// Program and script, used to remember ignored entries across restarts.
    pub signature: String,
}

impl Finding {
    pub fn id(&self) -> (u32, u64) {
        (self.members[0].pid, self.members[0].start)
    }
    pub fn memory(&self) -> u64 {
        self.members.iter().map(|member| member.memory).sum()
    }
    pub fn likely(&self) -> bool {
        self.cautions.is_empty()
    }
}

#[derive(Clone, Debug, Default)]
pub struct Scan {
    pub findings: Vec<Finding>,
    /// Detached programs left out because they look like normal apps.
    pub skipped: usize,
    pub used_memory: u64,
    pub total_memory: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// Language runtimes, which run dev servers and scripts.
    Runtime,
    /// Compilers, caches, and helpers that start again when a build needs them.
    Builder,
    Shell,
    /// Small launchers that only matter for what they started.
    Wrapper,
    /// A program compiled inside a project folder.
    Built,
}

/// Program name without folder, `.exe`, version suffix, or letter case. The
/// executable is preferred: Linux truncates names, and Node renames its main thread.
fn program(facts: &Facts) -> String {
    let file = facts
        .exe
        .as_deref()
        .map(|exe| {
            let text = exe.to_string_lossy();
            let text = text.strip_suffix(" (deleted)").unwrap_or(&text);
            text.rsplit(['/', '\\']).next().unwrap_or(text).to_owned()
        })
        .unwrap_or_else(|| facts.name.clone())
        .to_lowercase();
    let file = file.strip_suffix(".exe").unwrap_or(&file);
    // python3.12 is the same tool as python.
    if file.starts_with("python") {
        return file
            .trim_end_matches(|c: char| c.is_ascii_digit() || c == '.')
            .to_owned();
    }
    file.to_owned()
}

fn kind(program: &str) -> Option<Kind> {
    Some(match program {
        "node" | "bun" | "deno" | "python" | "pythonw" | "ruby" | "php" | "java" | "javaw"
        | "dotnet" => Kind::Runtime,
        "esbuild"
        | "msbuild"
        | "vbcscompiler"
        | "vctip"
        | "mspdbsrv"
        | "cl"
        | "link"
        | "cargo"
        | "rustc"
        | "rust-analyzer"
        | "rust-analyzer-proc-macro-srv"
        | "sccache"
        | "go"
        | "gopls"
        | "clangd"
        | "ninja"
        | "cmake"
        | "make"
        | "cc1"
        | "cc1plus"
        | "turbo"
        | "watchman"
        | "sourcekit-lsp"
        | "chromedriver"
        | "geckodriver"
        | "msedgedriver"
        | "chrome-headless-shell" => Kind::Builder,
        "sh" | "bash" | "dash" | "zsh" | "fish" | "nu" | "cmd" | "powershell" | "pwsh" => {
            Kind::Shell
        }
        "env" | "timeout" | "nohup" | "uv" | "uvx" | "npm" | "npx" | "pnpm" | "yarn" => {
            Kind::Wrapper
        }
        _ => return None,
    })
}

/// True when the program sits in a build or dependency folder.
fn in_build_folder(exe: &Path) -> bool {
    let text = exe.to_string_lossy().replace('\\', "/").to_lowercase();
    [
        "/target/",
        "/node_modules/",
        "/build/",
        "/bin/debug/",
        "/bin/release/",
        "/cmake-build-",
    ]
    .iter()
    .any(|folder| text.contains(folder))
}

/// A shell without a command or script is a terminal someone may be typing in.
/// An unreadable command line is treated the same way.
fn interactive_shell(program: &str, cmd: &[OsString]) -> bool {
    let args: Vec<_> = cmd
        .iter()
        .skip(1)
        .map(|arg| arg.to_string_lossy().to_lowercase())
        .collect();
    let any = |test: &dyn Fn(&str) -> bool| args.iter().any(|arg| test(arg));
    match program {
        "cmd" => any(&|arg| arg.starts_with("/k")) || !any(&|arg| arg.starts_with("/c")),
        "powershell" | "pwsh" => {
            let script = |arg: &str| {
                // -ExecutionPolicy shares its first letter with -EncodedCommand.
                ["-c", "-f", "-e", "-noni"]
                    .iter()
                    .any(|flag| arg.starts_with(flag) && !arg.starts_with("-ex"))
                    || arg.ends_with(".ps1")
            };
            any(&|arg| arg == "-noexit") || !any(&script)
        }
        _ => {
            // Editors open terminals with a start-up file that is not a script.
            let terminal = |arg: &str| {
                arg == "-i"
                    || ["--init-file", "--rcfile", "--init-command"]
                        .iter()
                        .any(|flag| arg.starts_with(flag))
            };
            let script = |arg: &str| {
                !arg.starts_with('-')
                    || arg == "--command"
                    || (!arg.starts_with("--") && arg.contains('c'))
            };
            any(&terminal) || !any(&script)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Orphan {
    ParentClosed,
    SessionClosed,
    SessionOpen,
}

fn orphan(facts: &Facts, by_pid: &HashMap<u32, &Facts>, platform: Platform) -> Option<Orphan> {
    match platform {
        Platform::Windows => {
            let parent = facts.parent.filter(|parent| *parent != 0)?;
            // A parent that started later is an unrelated process reusing the PID.
            by_pid
                .get(&parent)
                .is_none_or(|parent| parent.start > facts.start)
                .then_some(Orphan::ParentClosed)
        }
        Platform::Unix => {
            let adopted = match facts.parent {
                None | Some(0 | 1) => true,
                Some(parent) => by_pid.get(&parent).is_some_and(|parent| {
                    matches!(parent.name.as_str(), "systemd" | "launchd" | "init")
                        || parent.name.starts_with("Relay(")
                }),
            };
            // Services and apps started by init lead their own session or share
            // its session. Anything else was adopted after its parent exited.
            let session = facts.session.filter(|id| *id > 1 && *id != facts.pid)?;
            adopted.then(|| {
                if by_pid.contains_key(&session) {
                    Orphan::SessionOpen
                } else {
                    Orphan::SessionClosed
                }
            })
        }
    }
}

/// The script or module a runtime is running, as given on its command line.
fn script(program: &str, cmd: &[OsString]) -> Option<String> {
    if kind(program) != Some(Kind::Runtime) {
        return None;
    }
    let mut args = cmd.iter().skip(1).map(|arg| arg.to_string_lossy());
    while let Some(arg) = args.next() {
        match arg.as_ref() {
            "-m" | "-jar" => return args.next().map(|value| value.into_owned()),
            // Inline code can be long or contain secrets.
            "-c" | "-e" | "-p" | "--eval" | "--print" => return None,
            _ if arg.starts_with('-') || arg.is_empty() => {}
            _ => return Some(arg.into_owned()),
        }
    }
    None
}

/// Short name of a script: the npm package it belongs to, or its file name.
fn script_label(script: &str) -> String {
    let path = script.replace('\\', "/");
    let label = match path.rsplit_once("node_modules/") {
        Some((_, rest)) => {
            let rest = rest.strip_prefix(".bin/").unwrap_or(rest);
            let parts = if rest.starts_with('@') { 2 } else { 1 };
            rest.split('/').take(parts).collect::<Vec<_>>().join("/")
        }
        None => path.rsplit('/').next().unwrap_or(&path).to_owned(),
    };
    label.chars().take(48).collect()
}

fn duration(seconds: u64) -> String {
    match seconds {
        0..60 => "under a minute".into(),
        60..3_600 => format!("{}m", seconds / 60),
        3_600..86_400 => format!("{}h {}m", seconds / 3_600, seconds / 60 % 60),
        _ => format!("{}d {}h", seconds / 86_400, seconds / 3_600 % 24),
    }
}

/// Lookups that need the operating system, replaced by fixtures in tests.
struct Probes<'a> {
    presence: &'a dyn Fn(&Facts) -> Presence,
    memory: &'a dyn Fn(&Facts) -> u64,
    project: &'a dyn Fn(&Path) -> Option<PathBuf>,
    /// `None` when the socket list is incomplete.
    network: Option<&'a HashMap<u32, Network>>,
}

/// Returns the leftovers, and how many other detached programs were left out.
fn assess(
    facts: &[Facts],
    own_pid: u32,
    now: u64,
    platform: Platform,
    probes: &Probes<'_>,
) -> (Vec<Finding>, usize) {
    let by_pid: HashMap<u32, &Facts> = facts.iter().map(|facts| (facts.pid, facts)).collect();
    let own = by_pid.get(&own_pid);
    let own_session = own.and_then(|own| own.session);
    // Whatever started VijiDeck must never be offered, or ending it ends us.
    let mut ancestors = HashSet::from([own_pid]);
    let mut parent = own.and_then(|own| own.parent);
    while let Some(pid) = parent
        && ancestors.insert(pid)
    {
        parent = by_pid.get(&pid).and_then(|facts| facts.parent);
    }
    let records: Vec<_> = facts
        .iter()
        .map(|facts| profiler::Record {
            pid: facts.pid,
            parent: facts.parent,
            start: facts.start,
            exe: facts.exe.as_deref(),
            cwd: facts.cwd.as_deref(),
            cmd: &facts.cmd,
        })
        .collect();
    let mut findings = Vec::new();
    let mut skipped = 0;
    for root in facts {
        if root.pid <= 4 || root.start == 0 || !root.same_user || ancestors.contains(&root.pid) {
            continue;
        }
        if platform == Platform::Windows && root.session != own_session {
            continue;
        }
        let Some(orphan) = orphan(root, &by_pid, platform) else {
            continue;
        };
        let target = profiler::Target::Process {
            pid: root.pid,
            start: root.start,
            name: String::new(),
        };
        let mut tree: Vec<&Facts> = profiler::members(&target, &records, &HashSet::new(), own_pid)
            .into_iter()
            .filter_map(|(pid, _)| by_pid.get(&pid).copied())
            .collect();
        tree.sort_by_key(|member| (member.pid != root.pid, member.start, member.pid));
        match describe(root, orphan, &tree, now, probes) {
            Some(finding) => findings.push(finding),
            None => skipped += 1,
        }
    }
    findings.sort_by_key(|finding| (!finding.likely(), std::cmp::Reverse(finding.memory())));
    (findings, skipped)
}

/// Describes an orphaned process tree, or returns `None` when it looks like a
/// normal app or an open terminal and must not be offered at all.
fn describe(
    root: &Facts,
    orphan: Orphan,
    tree: &[&Facts],
    now: u64,
    probes: &Probes<'_>,
) -> Option<Finding> {
    let classify = |facts: &Facts| {
        kind(&program(facts)).or_else(|| {
            let exe = facts.exe.as_deref()?;
            (in_build_folder(exe) && (probes.project)(exe.parent()?).is_some())
                .then_some(Kind::Built)
        })
    };
    let kinds: Vec<_> = tree.iter().map(|facts| classify(facts)).collect();
    (*kinds.first()?)?;
    // Shells and wrappers only matter for the tool they started.
    let (main, main_kind) = tree.iter().zip(&kinds).find_map(|(facts, kind)| {
        kind.filter(|kind| !matches!(kind, Kind::Shell | Kind::Wrapper))
            .map(|kind| (*facts, kind))
    })?;
    let path = |facts: &Facts| {
        facts
            .exe
            .as_ref()
            .map(|exe| exe.to_string_lossy().replace('\\', "/").to_lowercase())
            .unwrap_or_default()
    };
    let protected = tree.iter().zip(&kinds).any(|(facts, kind)| {
        !facts.same_user
            || (*kind == Some(Kind::Shell) && interactive_shell(&program(facts), &facts.cmd))
            // The framework build of Python on macOS is itself an app bundle.
            || path(facts).replace("/python.app/", "/").contains(".app/contents/")
    });
    let presence = tree
        .iter()
        .map(|facts| (probes.presence)(facts))
        .max()
        .unwrap_or(Presence::Unknown);
    if protected || presence == Presence::Visible {
        return None;
    }

    let mut cautions = Vec::new();
    match probes.network {
        None => cautions.push(Caution::NetworkUnknown),
        Some(network) => {
            let used: Vec<_> = tree
                .iter()
                .filter_map(|facts| network.get(&facts.pid))
                .collect();
            let ports: BTreeSet<u16> = used
                .iter()
                .flat_map(|network| network.listening.iter().copied())
                .collect();
            if !ports.is_empty() {
                cautions.push(Caution::Listening(ports.into_iter().collect()));
            } else if used.iter().any(|network| network.connected) {
                cautions.push(Caution::Connected);
            }
        }
    }
    let idle = tree.iter().map(|facts| facts.cpu).sum::<f32>() < IDLE_CPU;
    if !idle {
        cautions.push(Caution::Busy);
    }
    let newest = tree.iter().map(|facts| facts.start).max().unwrap_or(now);
    if now.saturating_sub(newest) < RECENT_SECONDS {
        cautions.push(Caution::Recent);
    }
    match presence {
        Presence::Hidden => cautions.push(Caution::HiddenWindow),
        Presence::Unknown => cautions.push(Caution::WindowsUnknown),
        Presence::None | Presence::Visible => {}
    }
    if tree.iter().any(|facts| {
        facts
            .cmd
            .iter()
            .any(|arg| arg.to_string_lossy().to_lowercase().contains("daemon"))
    }) {
        cautions.push(Caution::Daemon);
    }
    if orphan == Orphan::SessionOpen {
        cautions.push(Caution::SessionOpen);
    }
    // MSYS emulates exec by starting a new process and exiting the old one, so
    // a missing parent is normal there.
    if ["/git/usr/bin/", "/msys64/", "/cygwin"]
        .iter()
        .any(|folder| path(root).contains(folder))
    {
        cautions.push(Caution::ParentUncertain);
    }
    if tree.iter().any(|facts| {
        let path = path(facts);
        path.contains("/windowsapps/") && !path.contains("pythonsoftwarefoundation")
    }) {
        cautions.push(Caution::Bundled);
    }
    let others: BTreeSet<String> = tree
        .iter()
        .zip(&kinds)
        .filter(|(_, kind)| kind.is_none())
        .map(|(facts, _)| program(facts))
        .filter(|name| !matches!(name.as_str(), "conhost" | "openconsole"))
        .collect();
    if !others.is_empty() {
        cautions.push(Caution::OtherPrograms(others.into_iter().take(3).collect()));
    }

    let mut reasons = vec![
        match orphan {
            Orphan::SessionClosed => "Its terminal session has closed",
            Orphan::ParentClosed | Orphan::SessionOpen => "The program that started it has closed",
        }
        .to_owned(),
    ];
    if idle {
        reasons.push("idle".into());
    }
    if presence == Presence::None {
        reasons.push("no window".into());
    }
    reasons.push(format!(
        "running {}",
        duration(now.saturating_sub(root.start))
    ));
    if main_kind == Kind::Builder {
        reasons.push("starts again when needed".into());
    }

    let tool = program(main);
    let script = script(&tool, &main.cmd);
    let folder = match main_kind {
        Kind::Built => main.exe.as_deref().and_then(Path::parent),
        _ => main.cwd.as_deref(),
    };
    Some(Finding {
        name: match &script {
            Some(script) => format!("{tool} · {}", script_label(script)),
            None => tool.clone(),
        },
        exe: main.exe.clone(),
        project: folder.and_then(|folder| (probes.project)(folder)),
        members: tree
            .iter()
            .map(|facts| Member {
                pid: facts.pid,
                start: facts.start,
                name: program(facts),
                memory: (probes.memory)(facts),
            })
            .collect(),
        reasons,
        cautions,
        signature: format!("{}|{}", path(main), script.unwrap_or_default()),
    })
}

/// Sockets per process, or `None` when the system could not list all of them.
fn network() -> Option<HashMap<u32, Network>> {
    let (ports, warnings) = crate::ports::sockets();
    if !warnings.is_empty() {
        return None;
    }
    let mut network: HashMap<u32, Network> = HashMap::new();
    for port in ports {
        let Some(pid) = port.key.pid else { continue };
        match port.state.as_str() {
            "Listen" => {
                let entry = network.entry(pid).or_default();
                entry.listening.insert(port.key.local.port());
            }
            "Established" | "Bound" => network.entry(pid).or_default().connected = true,
            _ => {}
        }
    }
    Some(network)
}

/// Reads every process twice to measure CPU use. Takes a little over
/// [`CPU_SAMPLE`] and changes nothing.
pub fn scan() -> Result<Scan, String> {
    let own_pid = std::process::id();
    let mut system = System::new();
    let details = ProcessRefreshKind::nothing()
        .with_cpu()
        .with_memory()
        .with_user(UpdateKind::OnlyIfNotSet)
        .with_exe(UpdateKind::OnlyIfNotSet)
        .with_cwd(UpdateKind::OnlyIfNotSet)
        .with_cmd(UpdateKind::OnlyIfNotSet)
        .without_tasks();
    system.refresh_processes_specifics(ProcessesToUpdate::All, true, details);
    std::thread::sleep(CPU_SAMPLE);
    system.refresh_processes_specifics(ProcessesToUpdate::All, true, details);
    system.refresh_memory();
    let own_user = system
        .process(Pid::from_u32(own_pid))
        .and_then(|own| own.user_id())
        .cloned()
        .ok_or("Could not read which user is running VijiDeck.")?;
    let facts: Vec<_> = system
        .processes()
        .iter()
        .filter(|(_, p)| !matches!(p.status(), ProcessStatus::Zombie | ProcessStatus::Dead))
        .map(|(pid, p)| Facts {
            pid: pid.as_u32(),
            parent: p.parent().map(Pid::as_u32),
            start: p.start_time(),
            name: p.name().to_string_lossy().into_owned(),
            exe: p.exe().map(Path::to_owned),
            cwd: p.cwd().map(Path::to_owned),
            cmd: p.cmd().to_vec(),
            same_user: p.user_id() == Some(&own_user),
            session: p.session_id().map(Pid::as_u32),
            cpu: p.cpu_usage(),
        })
        .collect();
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .filter(|home| !home.is_empty())
        .map(PathBuf::from);
    let windows = native::Windows::read();
    let network = network();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    let (findings, skipped) = assess(
        &facts,
        own_pid,
        now,
        Platform::CURRENT,
        &Probes {
            presence: &|facts| windows.presence(facts),
            memory: &|facts| {
                system
                    .process(Pid::from_u32(facts.pid))
                    .map_or(0, native::private_memory)
            },
            project: &|folder| {
                profiler::project_root(folder, home.as_deref(), &mut profiler::marker)
            },
            network: network.as_ref(),
        },
    );
    Ok(Scan {
        findings,
        skipped,
        used_memory: system.used_memory(),
        total_memory: system.total_memory(),
    })
}

#[derive(Debug, Default)]
pub struct Outcome {
    pub ended: usize,
    /// Private memory of the processes that were confirmed to have exited.
    pub released: u64,
    pub failures: Vec<String>,
}

/// Ends reviewed findings. Everything is scanned again first; a finding that no
/// longer matches what the user reviewed is left running.
pub fn end(reviewed: &[Finding]) -> Result<Outcome, String> {
    let current = scan()?;
    let mut outcome = Outcome::default();
    for finding in reviewed {
        let fresh = current.findings.iter().find(|f| f.id() == finding.id());
        match unchanged(finding, fresh) {
            Err(error) => outcome.failures.push(error),
            Ok(fresh) => {
                let (released, errors) = terminate(&fresh.members);
                outcome.released += released;
                if errors.is_empty() {
                    outcome.ended += 1;
                }
                outcome.failures.extend(errors);
            }
        }
    }
    Ok(outcome)
}

/// Accepts the fresh finding only if it adds nothing the user has not seen.
fn unchanged<'a>(reviewed: &Finding, fresh: Option<&'a Finding>) -> Result<&'a Finding, String> {
    let name = &reviewed.name;
    let fresh =
        fresh.ok_or_else(|| format!("{name}: exited, or no longer looks like a leftover."))?;
    let known = |member: &Member| {
        reviewed
            .members
            .iter()
            .any(|old| (old.pid, old.start) == (member.pid, member.start))
    };
    if !fresh.members.iter().all(known) {
        return Err(format!(
            "{name}: left running because it started new processes."
        ));
    }
    if let Some(caution) = fresh
        .cautions
        .iter()
        .find(|caution| !reviewed.cautions.contains(caution))
    {
        return Err(format!(
            "{name}: left running because it changed. {}.",
            caution.text()
        ));
    }
    Ok(fresh)
}

/// Stops a process tree, root first so a supervisor cannot restart its children.
/// Returns the memory of processes that exited and one message per survivor.
fn terminate(members: &[Member]) -> (u64, Vec<String>) {
    let mut errors: HashMap<u32, String> = HashMap::new();
    let mut signal = |member: &Member, force: bool| {
        let identity = Identity {
            pid: member.pid,
            start: member.start,
        };
        let result = crate::process_control::with_verified(identity, |process| {
            let sent = if force {
                crate::process_control::force_kill(process, member.start)?
            } else {
                process.kill_with(Signal::Term).unwrap_or(false)
            };
            if sent {
                Ok(())
            } else {
                Err("The system refused the request.".into())
            }
        });
        match result {
            Ok(()) => errors.remove(&member.pid),
            Err(error) => errors.insert(member.pid, error),
        };
    };
    // Windows has no polite request for processes without a window.
    if cfg!(not(windows)) {
        members.iter().for_each(|member| signal(member, false));
        wait_for_exit(members, Duration::from_secs(3));
    }
    let alive = running(members);
    members
        .iter()
        .filter(|member| alive.contains(&member.pid))
        .for_each(|member| signal(member, true));
    wait_for_exit(members, Duration::from_secs(3));
    let alive = running(members);
    let (survivors, exited): (Vec<&Member>, Vec<&Member>) = members
        .iter()
        .partition(|member| alive.contains(&member.pid));
    let failures = survivors
        .into_iter()
        .map(|member| {
            let reason = errors
                .get(&member.pid)
                .map_or("It did not exit in time.", String::as_str);
            format!(
                "{} (PID {}) is still running. {reason}",
                member.name, member.pid
            )
        })
        .collect();
    (
        exited.into_iter().map(|member| member.memory).sum(),
        failures,
    )
}

/// PIDs of the given processes that have not exited. Reused PIDs do not count.
fn running(members: &[Member]) -> HashSet<u32> {
    let pids: Vec<_> = members.iter().map(|m| Pid::from_u32(m.pid)).collect();
    let mut system = System::new();
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&pids),
        true,
        ProcessRefreshKind::nothing().without_tasks(),
    );
    members
        .iter()
        .filter(|member| {
            system
                .process(Pid::from_u32(member.pid))
                .is_some_and(|process| {
                    process.start_time() == member.start
                        && !matches!(
                            process.status(),
                            ProcessStatus::Zombie | ProcessStatus::Dead
                        )
                })
        })
        .map(|member| member.pid)
        .collect()
}

fn wait_for_exit(members: &[Member], limit: Duration) {
    let deadline = Instant::now() + limit;
    while Instant::now() < deadline && !running(members).is_empty() {
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[cfg(test)]
mod tests;
