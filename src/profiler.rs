//! Resource profiling for a process tree or a project folder.
//!
//! Membership, aggregation, session statistics, and persistence encoding are
//! pure and callable without egui. Sampling and platform access live in
//! [`sampler`]; the view lives in `profiler_ui`.
pub(crate) mod sampler;

use std::{
    collections::{HashMap, HashSet, VecDeque},
    ffi::OsString,
    path::{Path, PathBuf},
};

/// Retained samples per session: one hour at the one-second sampling rate.
/// Session totals keep accumulating after older samples are dropped.
pub const MAX_SAMPLES: usize = 3600;

/// Files and folders whose presence marks a directory as a project root.
const MANIFESTS: &[&str] = &[
    "Cargo.toml",
    "package.json",
    "pyproject.toml",
    "go.mod",
    "pom.xml",
    "build.gradle",
    "build.gradle.kts",
    "composer.json",
    "Gemfile",
    "deno.json",
    "mix.exs",
    "CMakeLists.txt",
];

/// What a session observes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// One process, verified by start time, and everything it spawns.
    Process { pid: u32, start: u64, name: String },
    /// Every process started from, or running files inside, a folder.
    Project { root: PathBuf },
}

impl Target {
    pub fn label(&self) -> String {
        match self {
            Self::Process { name, .. } => name.clone(),
            Self::Project { root } => root
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| root.display().to_string()),
        }
    }

    pub fn detail(&self) -> String {
        match self {
            Self::Process { pid, .. } => format!("PID {pid} and its child processes"),
            Self::Project { root } => root.display().to_string(),
        }
    }

    fn to_json(&self) -> serde_json::Value {
        match self {
            Self::Process { pid, start, name } => {
                serde_json::json!({"kind": "process", "pid": pid, "start": start, "name": name})
            }
            Self::Project { root } => {
                serde_json::json!({"kind": "project", "root": root.to_string_lossy()})
            }
        }
    }

    fn from_json(value: &serde_json::Value) -> Option<Self> {
        match value["kind"].as_str()? {
            "process" => Some(Self::Process {
                pid: u32::try_from(value["pid"].as_u64()?).ok()?,
                start: value["start"].as_u64()?,
                name: value["name"].as_str()?.to_owned(),
            }),
            "project" => Some(Self::Project {
                root: PathBuf::from(value["root"].as_str()?),
            }),
            _ => None,
        }
    }
}

/// Borrowed process facts needed to resolve membership.
pub struct Record<'a> {
    pub pid: u32,
    pub parent: Option<u32>,
    pub start: u64,
    pub exe: Option<&'a Path>,
    pub cwd: Option<&'a Path>,
    pub cmd: &'a [OsString],
}

/// Why a process belongs to a session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    Target,
    WorkingDirectory,
    Executable,
    Argument,
    Child,
}

impl Reason {
    pub fn label(self) -> &'static str {
        match self {
            Self::Target => "Selected process",
            Self::WorkingDirectory => "Working directory",
            Self::Executable => "Executable",
            Self::Argument => "Command argument",
            Self::Child => "Child process",
        }
    }
}

/// Resolves the processes a target covers. Excluded processes and VijiDeck
/// itself are skipped along with their descendants. Parent links are only
/// followed to children that started no earlier than their parent, so a
/// reused parent PID cannot adopt unrelated processes.
pub fn members(
    target: &Target,
    records: &[Record<'_>],
    excluded: &HashSet<u32>,
    own_pid: u32,
) -> Vec<(u32, Reason)> {
    let skip = |pid: u32| pid == own_pid || excluded.contains(&pid);
    let seeds: Vec<(u32, Reason)> = match target {
        Target::Process { pid, start, .. } => records
            .iter()
            .filter(|r| r.pid == *pid && r.start == *start && *start != 0 && !skip(r.pid))
            .map(|r| (r.pid, Reason::Target))
            .collect(),
        Target::Project { root } => {
            let root = path_key(root);
            records
                .iter()
                .filter(|r| !skip(r.pid) && r.pid > 4)
                .filter_map(|r| project_reason(r, &root).map(|reason| (r.pid, reason)))
                .collect()
        }
    };
    let starts: HashMap<u32, u64> = records.iter().map(|r| (r.pid, r.start)).collect();
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    for record in records {
        if let Some(parent) = record.parent
            && parent != record.pid
            && starts
                .get(&parent)
                .is_some_and(|start| *start <= record.start)
        {
            children.entry(parent).or_default().push(record.pid);
        }
    }
    let mut found: HashMap<u32, Reason> = seeds.iter().copied().collect();
    let mut queue: VecDeque<u32> = seeds.iter().map(|(pid, _)| *pid).collect();
    while let Some(pid) = queue.pop_front() {
        for child in children.get(&pid).into_iter().flatten() {
            if !skip(*child) && !found.contains_key(child) {
                found.insert(*child, Reason::Child);
                queue.push_back(*child);
            }
        }
    }
    let mut members: Vec<_> = found.into_iter().collect();
    members.sort_unstable_by_key(|(pid, _)| *pid);
    members
}

fn project_reason(record: &Record<'_>, root: &str) -> Option<Reason> {
    if record
        .cwd
        .is_some_and(|path| is_under(&path_key(path), root))
    {
        return Some(Reason::WorkingDirectory);
    }
    if record
        .exe
        .is_some_and(|path| is_under(&path_key(path), root))
    {
        return Some(Reason::Executable);
    }
    record
        .cmd
        .iter()
        .any(|arg| {
            let arg = arg.to_string_lossy();
            let arg = arg.trim_matches('"');
            std::iter::once(arg)
                .chain(arg.split_once('=').map(|(_, value)| value))
                .any(|candidate| {
                    let path = Path::new(candidate);
                    path.is_absolute() && is_under(&path_key(path), root)
                })
        })
        .then_some(Reason::Argument)
}

/// Comparable path text: no verbatim prefix, forward slashes, no trailing
/// separator, and case-folded on case-insensitive platforms.
fn path_key(path: &Path) -> String {
    let text = path.to_string_lossy();
    let text = text.strip_prefix(r"\\?\").unwrap_or(&text);
    let mut key = text.replace('\\', "/");
    while key.len() > 1 && key.ends_with('/') {
        key.pop();
    }
    if cfg!(any(windows, target_os = "macos")) {
        key = key.to_lowercase();
    }
    key
}

fn is_under(path: &str, root: &str) -> bool {
    path.strip_prefix(root)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// Validates a typed project folder: absolute, existing, a directory, and not
/// a filesystem root (which would match every process).
pub fn validate_root(input: &str) -> Result<PathBuf, String> {
    let text = input.trim().trim_matches('"').trim();
    if text.is_empty() {
        return Err("Enter a project folder path.".into());
    }
    let path = Path::new(text);
    if !path.is_absolute() {
        return Err("Enter an absolute folder path.".into());
    }
    let resolved = std::fs::canonicalize(path)
        .map_err(|error| format!("Cannot open that folder: {error}."))?;
    if !resolved.is_dir() {
        return Err("That path is not a folder.".into());
    }
    let resolved = strip_verbatim(resolved);
    if resolved.parent().is_none() {
        return Err("Choose a project folder, not a drive or filesystem root.".into());
    }
    Ok(resolved)
}

/// Removes the Windows `\\?\` prefix from local drive paths so they compare and
/// display like the paths processes report. UNC paths are left unchanged.
fn strip_verbatim(path: PathBuf) -> PathBuf {
    let text = path.to_string_lossy();
    match text.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC\\") => PathBuf::from(rest),
        _ => path,
    }
}

/// Marker found in a directory while looking for its project root.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Marker {
    None,
    Manifest,
    Repository,
}

/// Real filesystem check for [`project_root`].
pub fn marker(dir: &Path) -> Marker {
    if dir.join(".git").exists() {
        Marker::Repository
    } else if MANIFESTS.iter().any(|name| dir.join(name).is_file()) {
        Marker::Manifest
    } else {
        Marker::None
    }
}

/// Finds the project a working directory belongs to: the nearest repository
/// root, otherwise the nearest manifest folder. The home folder, its parents,
/// and filesystem roots are never projects.
pub fn project_root(
    dir: &Path,
    home: Option<&Path>,
    marker: &mut dyn FnMut(&Path) -> Marker,
) -> Option<PathBuf> {
    let home = home.map(path_key);
    let mut manifest = None;
    for ancestor in dir.ancestors().take(12) {
        if ancestor.parent().is_none() {
            break;
        }
        let key = path_key(ancestor);
        if home.as_deref().is_some_and(|home| is_under(home, &key)) {
            break;
        }
        match marker(ancestor) {
            Marker::Repository => return Some(ancestor.to_owned()),
            Marker::Manifest if manifest.is_none() => manifest = Some(ancestor.to_owned()),
            _ => {}
        }
    }
    manifest
}

/// One aggregated observation. Byte counts cover `interval` seconds.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Sample {
    /// Seconds since the session started.
    pub at: f64,
    pub interval: f64,
    /// Summed process CPU, in percent of one logical processor.
    pub cpu: f32,
    pub memory: u64,
    pub read_bytes: u64,
    pub write_bytes: u64,
    pub processes: u32,
    pub container_cpu: f32,
    pub container_memory: u64,
}

impl Sample {
    pub fn total_cpu(&self) -> f32 {
        self.cpu + self.container_cpu
    }
    pub fn total_memory(&self) -> u64 {
        self.memory + self.container_memory
    }
    pub fn read_rate(&self) -> f64 {
        self.read_bytes as f64 / self.interval.max(0.001)
    }
    pub fn write_rate(&self) -> f64 {
        self.write_bytes as f64 / self.interval.max(0.001)
    }
}

/// Whole-session statistics, independent of how many samples are retained.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Summary {
    pub duration: f64,
    pub samples: u64,
    pub cpu_sum: f64,
    pub peak_cpu: f32,
    pub memory_sum: f64,
    pub peak_memory: u64,
    pub read_bytes: u64,
    pub write_bytes: u64,
    pub peak_processes: u32,
}

impl Summary {
    pub fn average_cpu(&self) -> f32 {
        if self.samples == 0 {
            0.0
        } else {
            (self.cpu_sum / self.samples as f64) as f32
        }
    }

    fn add(&mut self, sample: &Sample) {
        self.duration = sample.at;
        self.samples += 1;
        self.cpu_sum += f64::from(sample.total_cpu());
        self.peak_cpu = self.peak_cpu.max(sample.total_cpu());
        self.memory_sum += sample.total_memory() as f64;
        self.peak_memory = self.peak_memory.max(sample.total_memory());
        self.read_bytes = self.read_bytes.saturating_add(sample.read_bytes);
        self.write_bytes = self.write_bytes.saturating_add(sample.write_bytes);
        self.peak_processes = self.peak_processes.max(sample.processes);
    }

    fn to_json(self) -> serde_json::Value {
        serde_json::json!({
            "duration": self.duration,
            "samples": self.samples,
            "cpu_sum": self.cpu_sum,
            "peak_cpu": self.peak_cpu,
            "memory_sum": self.memory_sum,
            "peak_memory": self.peak_memory,
            "read_bytes": self.read_bytes,
            "write_bytes": self.write_bytes,
            "peak_processes": self.peak_processes,
        })
    }

    fn from_json(value: &serde_json::Value) -> Option<Self> {
        Some(Self {
            duration: value["duration"].as_f64()?,
            samples: value["samples"].as_u64()?,
            cpu_sum: value["cpu_sum"].as_f64()?,
            peak_cpu: value["peak_cpu"].as_f64()? as f32,
            memory_sum: value["memory_sum"].as_f64()?,
            peak_memory: value["peak_memory"].as_u64()?,
            read_bytes: value["read_bytes"].as_u64()?,
            write_bytes: value["write_bytes"].as_u64()?,
            peak_processes: u32::try_from(value["peak_processes"].as_u64()?).ok()?,
        })
    }
}

/// A recorded time series for one target.
#[derive(Clone, Debug, PartialEq)]
pub struct Session {
    pub target: Target,
    /// Unix seconds.
    pub started: i64,
    pub samples: VecDeque<Sample>,
    pub summary: Summary,
}

impl Session {
    pub fn new(target: Target, started: i64) -> Self {
        Self {
            target,
            started,
            samples: VecDeque::new(),
            summary: Summary::default(),
        }
    }

    pub fn push(&mut self, sample: Sample) {
        self.summary.add(&sample);
        self.samples.push_back(sample);
        while self.samples.len() > MAX_SAMPLES {
            self.samples.pop_front();
        }
    }

    pub fn latest(&self) -> Option<&Sample> {
        self.samples.back()
    }

    /// Samples within the last `seconds` of the session, or all retained ones.
    pub fn window(&self, seconds: Option<f64>) -> Vec<&Sample> {
        let end = self.latest().map_or(0.0, |sample| sample.at);
        self.samples
            .iter()
            .filter(|sample| seconds.is_none_or(|span| sample.at >= end - span))
            .collect()
    }

    /// Storage encoding: target, summary, and compact sample rows.
    pub fn encode(&self) -> (serde_json::Value, serde_json::Value, serde_json::Value) {
        let samples = self
            .samples
            .iter()
            .map(|s| {
                serde_json::json!([
                    s.at,
                    s.interval,
                    s.cpu,
                    s.memory,
                    s.read_bytes,
                    s.write_bytes,
                    s.processes,
                    s.container_cpu,
                    s.container_memory
                ])
            })
            .collect();
        (
            self.target.to_json(),
            self.summary.to_json(),
            serde_json::Value::Array(samples),
        )
    }

    pub fn decode(
        started: i64,
        target: &serde_json::Value,
        summary: &serde_json::Value,
        samples: &serde_json::Value,
    ) -> Option<Self> {
        let rows = samples.as_array()?;
        let samples = rows
            .iter()
            .map(|row| {
                let row = row.as_array().filter(|row| row.len() == 9)?;
                Some(Sample {
                    at: row[0].as_f64()?,
                    interval: row[1].as_f64()?,
                    cpu: row[2].as_f64()? as f32,
                    memory: row[3].as_u64()?,
                    read_bytes: row[4].as_u64()?,
                    write_bytes: row[5].as_u64()?,
                    processes: u32::try_from(row[6].as_u64()?).ok()?,
                    container_cpu: row[7].as_f64()? as f32,
                    container_memory: row[8].as_u64()?,
                })
            })
            .collect::<Option<VecDeque<_>>>()?;
        Some(Self {
            target: Target::from_json(target)?,
            started,
            samples,
            summary: Summary::from_json(summary)?,
        })
    }
}

/// A saved session as listed, without its samples.
#[derive(Clone, Debug, PartialEq)]
pub struct Saved {
    pub id: i64,
    pub target: Target,
    pub started: i64,
    pub summary: Summary,
}

impl Saved {
    pub fn decode(
        id: i64,
        started: i64,
        target: &serde_json::Value,
        summary: &serde_json::Value,
    ) -> Option<Self> {
        Some(Self {
            id,
            target: Target::from_json(target)?,
            started,
            summary: Summary::from_json(summary)?,
        })
    }
}

/// A Compose container whose working directory lies inside the project.
#[derive(Clone, Debug, PartialEq)]
pub struct Container {
    pub id: String,
    pub name: String,
    pub service: String,
    pub state: String,
    pub cpu: Option<f32>,
    pub memory: Option<u64>,
}

/// Docker CLI template for Compose containers and their working directory.
pub(crate) const CONTAINER_FORMAT: &str = r#"{"id":{{json .ID}},"name":{{json .Names}},"state":{{json .State}},"service":{{json (.Label "com.docker.compose.service")}},"dir":{{json (.Label "com.docker.compose.project.working_dir")}}}"#;
/// Docker CLI template for one-shot container statistics.
pub(crate) const STATS_FORMAT: &str =
    r#"{"id":{{json .ID}},"cpu":{{json .CPUPerc}},"memory":{{json .MemUsage}}}"#;

/// Keeps Compose containers whose working directory is inside `root`.
pub fn project_containers(text: &str, root: &Path) -> Result<Vec<Container>, String> {
    let root = path_key(root);
    let mut containers = Vec::new();
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        let value: serde_json::Value = serde_json::from_str(line)
            .map_err(|error| format!("Invalid Docker response: {error}"))?;
        let get = |key: &str| value[key].as_str().unwrap_or_default().to_owned();
        let dir = get("dir");
        let id = get("id");
        if dir.is_empty() || id.is_empty() || !is_under(&path_key(Path::new(&dir)), &root) {
            continue;
        }
        if !id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err("Docker returned an invalid container ID".into());
        }
        containers.push(Container {
            id,
            name: get("name"),
            service: get("service"),
            state: get("state"),
            cpu: None,
            memory: None,
        });
    }
    containers.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(containers)
}

/// Applies `docker stats` rows to matching containers. IDs may be truncated.
pub fn apply_stats(containers: &mut [Container], text: &str) {
    for line in text.lines() {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let id = value["id"].as_str().unwrap_or_default();
        if id.len() < 12 {
            continue;
        }
        if let Some(container) = containers.iter_mut().find(|c| c.id.starts_with(id)) {
            container.cpu = value["cpu"].as_str().and_then(parse_percent);
            container.memory = value["memory"].as_str().and_then(parse_usage);
        }
    }
}

fn parse_percent(text: &str) -> Option<f32> {
    text.trim()
        .strip_suffix('%')?
        .trim()
        .parse()
        .ok()
        .filter(|value: &f32| value.is_finite() && *value >= 0.0)
}

/// Parses the used side of a Docker memory column such as `12.5MiB / 7.6GiB`.
fn parse_usage(text: &str) -> Option<u64> {
    let used = text.split('/').next()?.trim();
    let split = used.find(|c: char| c.is_ascii_alphabetic())?;
    let (number, unit) = used.split_at(split);
    let number: f64 = number.trim().parse().ok()?;
    let scale = match unit.trim() {
        "B" => 1.0,
        "KiB" => 1024.0,
        "MiB" => 1024.0_f64.powi(2),
        "GiB" => 1024.0_f64.powi(3),
        "TiB" => 1024.0_f64.powi(4),
        "kB" | "KB" => 1e3,
        "MB" => 1e6,
        "GB" => 1e9,
        "TB" => 1e12,
        _ => return None,
    };
    (number.is_finite() && number >= 0.0).then_some((number * scale) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture {
        pid: u32,
        parent: Option<u32>,
        start: u64,
        exe: Option<PathBuf>,
        cwd: Option<PathBuf>,
        cmd: Vec<OsString>,
    }

    fn fixture(pid: u32, parent: Option<u32>, start: u64) -> Fixture {
        Fixture {
            pid,
            parent,
            start,
            exe: None,
            cwd: None,
            cmd: Vec::new(),
        }
    }

    fn records(fixtures: &[Fixture]) -> Vec<Record<'_>> {
        fixtures
            .iter()
            .map(|f| Record {
                pid: f.pid,
                parent: f.parent,
                start: f.start,
                exe: f.exe.as_deref(),
                cwd: f.cwd.as_deref(),
                cmd: &f.cmd,
            })
            .collect()
    }

    fn base() -> PathBuf {
        std::env::temp_dir().join("vijideck-profiler-fixture")
    }

    #[test]
    fn process_target_follows_descendants_and_rejects_stale_identity() {
        let fixtures = [
            fixture(100, None, 50),
            fixture(200, Some(100), 60),
            fixture(300, Some(200), 70),
            fixture(400, Some(1), 10),
        ];
        let target = Target::Process {
            pid: 100,
            start: 50,
            name: "app".into(),
        };
        let found = members(&target, &records(&fixtures), &HashSet::new(), 1);
        assert_eq!(
            found,
            vec![
                (100, Reason::Target),
                (200, Reason::Child),
                (300, Reason::Child)
            ]
        );
        let stale = Target::Process {
            pid: 100,
            start: 49,
            name: "app".into(),
        };
        assert!(members(&stale, &records(&fixtures), &HashSet::new(), 1).is_empty());
    }

    #[test]
    fn reused_parent_pid_does_not_adopt_older_processes() {
        // PID 100 was reused after 200 started, so 200 is not its child.
        let fixtures = [fixture(100, None, 90), fixture(200, Some(100), 60)];
        let target = Target::Process {
            pid: 100,
            start: 90,
            name: "new".into(),
        };
        let found = members(&target, &records(&fixtures), &HashSet::new(), 1);
        assert_eq!(found, vec![(100, Reason::Target)]);
    }

    #[test]
    fn exclusions_and_own_process_prune_whole_subtrees() {
        let fixtures = [
            fixture(100, None, 1),
            fixture(200, Some(100), 2),
            fixture(300, Some(200), 3),
            fixture(400, Some(100), 4),
            fixture(500, Some(400), 5),
        ];
        let target = Target::Process {
            pid: 100,
            start: 1,
            name: "app".into(),
        };
        let excluded = HashSet::from([200]);
        let found = members(&target, &records(&fixtures), &excluded, 400);
        assert_eq!(found, vec![(100, Reason::Target)]);
    }

    #[test]
    fn project_matches_paths_inside_the_root_only() {
        let root = base().join("app");
        let mut by_cwd = fixture(10, None, 1);
        by_cwd.cwd = Some(root.join("src"));
        let mut by_exe = fixture(11, None, 1);
        by_exe.exe = Some(root.join("target").join("debug").join("app"));
        let mut by_arg = fixture(12, None, 1);
        by_arg.cmd = vec![
            "node".into(),
            format!("--config={}", root.join("cfg.json").display()).into(),
        ];
        let mut sibling = fixture(13, None, 1);
        // A sibling folder sharing the root's name as a prefix is not inside it.
        sibling.cwd = Some(base().join("app-other"));
        let mut child = fixture(14, Some(10), 2);
        child.cwd = Some(base());
        let target = Target::Project { root };
        let found = members(
            &target,
            &records(&[by_cwd, by_exe, by_arg, sibling, child]),
            &HashSet::new(),
            1,
        );
        assert_eq!(
            found,
            vec![
                (10, Reason::WorkingDirectory),
                (11, Reason::Executable),
                (12, Reason::Argument),
                (14, Reason::Child)
            ]
        );
    }

    #[test]
    fn path_keys_ignore_trailing_separators_and_verbatim_prefixes() {
        let root = base().join("app");
        let trailing = PathBuf::from(format!("{}{}", root.display(), std::path::MAIN_SEPARATOR));
        assert_eq!(path_key(&trailing), path_key(&root));
        #[cfg(windows)]
        assert_eq!(
            path_key(Path::new(r"\\?\C:\Work\App")),
            path_key(Path::new(r"c:\work\app\"))
        );
    }

    #[test]
    fn project_root_prefers_repository_and_stops_at_home() {
        let home = base().join("home");
        let repo = home.join("code").join("repo");
        let package = repo.join("packages").join("web");
        let mut check = |dir: &Path| {
            if dir == repo {
                Marker::Repository
            } else if dir == package || dir == home {
                Marker::Manifest
            } else {
                Marker::None
            }
        };
        assert_eq!(
            project_root(&package.join("src"), Some(&home), &mut check),
            Some(repo.clone())
        );
        assert_eq!(
            project_root(&home.join("Downloads"), Some(&home), &mut check),
            None
        );
        let mut manifests_only = |dir: &Path| {
            if dir == package {
                Marker::Manifest
            } else {
                Marker::None
            }
        };
        assert_eq!(
            project_root(&package, Some(&home), &mut manifests_only),
            Some(package.clone())
        );
    }

    #[test]
    fn validate_root_rejects_missing_relative_files_and_roots() {
        assert!(validate_root("").is_err());
        assert!(validate_root("relative/path").is_err());
        let dir = std::env::temp_dir().join(format!("vijideck-root-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("file.txt");
        std::fs::write(&file, "x").unwrap();
        assert!(validate_root(&file.to_string_lossy()).is_err());
        assert!(validate_root(&dir.join("missing").to_string_lossy()).is_err());
        let resolved = validate_root(&format!("\"{}\"", dir.display())).unwrap();
        assert!(resolved.is_dir());
        assert!(!resolved.to_string_lossy().starts_with(r"\\?\"));
        let root = dir.ancestors().last().unwrap();
        assert!(validate_root(&root.to_string_lossy()).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn sample(at: f64, cpu: f32, memory: u64) -> Sample {
        Sample {
            at,
            interval: 1.0,
            cpu,
            memory,
            read_bytes: 100,
            write_bytes: 50,
            processes: 2,
            container_cpu: 1.0,
            container_memory: 10,
        }
    }

    #[test]
    fn summary_survives_sample_retention_limit() {
        let mut session = Session::new(
            Target::Project {
                root: base().join("app"),
            },
            0,
        );
        for i in 0..(MAX_SAMPLES + 10) {
            session.push(sample(
                i as f64 + 1.0,
                if i == 0 { 99.0 } else { 9.0 },
                1000,
            ));
        }
        assert_eq!(session.samples.len(), MAX_SAMPLES);
        assert_eq!(session.summary.samples, (MAX_SAMPLES + 10) as u64);
        assert_eq!(session.summary.peak_cpu, 100.0);
        assert_eq!(session.summary.peak_memory, 1010);
        assert_eq!(session.summary.read_bytes, 100 * (MAX_SAMPLES as u64 + 10));
        assert!((session.summary.average_cpu() - 10.0).abs() < 0.1);
        assert_eq!(session.window(Some(9.5)).len(), 10);
    }

    #[test]
    fn sessions_round_trip_through_storage_encoding() {
        let mut session = Session::new(
            Target::Process {
                pid: 7,
                start: 42,
                name: "server".into(),
            },
            1_700_000_000,
        );
        session.push(sample(1.0, 12.5, 2048));
        session.push(sample(2.0, 25.0, 4096));
        let (target, summary, samples) = session.encode();
        let decoded = Session::decode(session.started, &target, &summary, &samples).unwrap();
        assert_eq!(decoded, session);
        let saved = Saved::decode(3, session.started, &target, &summary).unwrap();
        assert_eq!(saved.summary, session.summary);
        assert!(Session::decode(0, &target, &summary, &serde_json::json!([[1.0]])).is_none());
    }

    #[test]
    fn docker_rows_filter_by_working_directory_and_parse_stats() {
        let root = base().join("app");
        let inside = serde_json::json!({"id": "a".repeat(64), "name": "app-web-1", "state": "running", "service": "web", "dir": root.display().to_string()});
        let outside = serde_json::json!({"id": "b".repeat(64), "name": "other", "state": "running", "service": "db", "dir": base().join("other").display().to_string()});
        let plain = serde_json::json!({"id": "c".repeat(64), "name": "plain", "state": "running", "service": "", "dir": ""});
        let text = format!("{inside}\n{outside}\n{plain}\n");
        let mut containers = project_containers(&text, &root).unwrap();
        assert_eq!(containers.len(), 1);
        assert_eq!(containers[0].service, "web");
        let stats = format!(
            "{}\n",
            serde_json::json!({"id": "a".repeat(12), "cpu": "12.50%", "memory": "64MiB / 7.6GiB"})
        );
        apply_stats(&mut containers, &stats);
        assert_eq!(containers[0].cpu, Some(12.5));
        assert_eq!(containers[0].memory, Some(64 * 1024 * 1024));
        assert!(project_containers("{\"id\":\"zz\",\"dir\":\"/\"}", Path::new("/")).is_err());
    }

    #[test]
    fn docker_usage_units() {
        assert_eq!(parse_usage("1.5GiB / 8GiB"), Some(1_610_612_736));
        assert_eq!(parse_usage("512kB / 1GB"), Some(512_000));
        assert_eq!(parse_usage("0B / 0B"), Some(0));
        assert_eq!(parse_usage("--"), None);
        assert_eq!(parse_percent("--"), None);
        assert_eq!(parse_percent("-1%"), None);
    }
}
