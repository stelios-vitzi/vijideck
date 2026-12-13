use super::*;

const NOW: u64 = 1_000_000;
const HOUR: u64 = 3_600;

fn facts(pid: u32, parent: u32, exe: &str, args: &[&str]) -> Facts {
    Facts {
        pid,
        parent: Some(parent),
        start: NOW - 6 * HOUR,
        name: exe.rsplit(['/', '\\']).next().unwrap().to_owned(),
        exe: Some(exe.into()),
        cwd: Some("/work/shop".into()),
        cmd: std::iter::once(exe)
            .chain(args.iter().copied())
            .map(Into::into)
            .collect(),
        same_user: true,
        // On Unix this is a session leader that no longer exists.
        session: Some(7),
        cpu: 0.0,
    }
}

/// VijiDeck itself, PID 50, started by an open shell.
fn own() -> Vec<Facts> {
    let mut shell = facts(40, 1, "/bin/bash", &["-i"]);
    shell.session = Some(40);
    let mut own = facts(50, 40, "/opt/vijideck", &[]);
    own.session = Some(7);
    vec![shell, own]
}

struct Case {
    facts: Vec<Facts>,
    network: Option<HashMap<u32, Network>>,
    presence: HashMap<u32, Presence>,
}

impl Case {
    fn new(extra: impl IntoIterator<Item = Facts>) -> Self {
        let mut facts = own();
        facts.extend(extra);
        Self {
            facts,
            network: Some(HashMap::new()),
            presence: HashMap::new(),
        }
    }
    fn run(&self, platform: Platform) -> (Vec<Finding>, usize) {
        assess(
            &self.facts,
            50,
            NOW,
            platform,
            &Probes {
                presence: &|facts| {
                    self.presence
                        .get(&facts.pid)
                        .copied()
                        .unwrap_or(Presence::None)
                },
                memory: &|_| 100,
                project: &|folder| {
                    folder
                        .starts_with("/work/shop")
                        .then(|| PathBuf::from("/work/shop"))
                },
                network: self.network.as_ref(),
            },
        )
    }
    fn only(&self, platform: Platform) -> Finding {
        let (mut findings, _) = self.run(platform);
        assert_eq!(findings.len(), 1, "{findings:?}");
        findings.remove(0)
    }
}

const BOTH: [Platform; 2] = [Platform::Windows, Platform::Unix];

/// A parent PID that means "gone" on the platform.
fn gone(platform: Platform) -> u32 {
    match platform {
        Platform::Windows => 999,
        Platform::Unix => 1,
    }
}

#[test]
fn idle_dev_server_tree_without_a_parent_is_likely() {
    for platform in BOTH {
        let case = Case::new([
            facts(
                100,
                gone(platform),
                "/usr/bin/node",
                &["/work/shop/node_modules/vite/bin/vite.js", "--token=secret"],
            ),
            facts(101, 100, "/work/shop/node_modules/esbuild/bin/esbuild", &[]),
        ]);
        let finding = case.only(platform);
        assert!(finding.likely(), "{:?}", finding.cautions);
        assert_eq!(finding.name, "node · vite");
        assert_eq!(finding.project.as_deref(), Some(Path::new("/work/shop")));
        assert_eq!(finding.id(), (100, NOW - 6 * HOUR));
        assert_eq!((finding.members.len(), finding.memory()), (2, 200));
        assert!(finding.reasons.contains(&"running 6h 0m".to_owned()));
        assert!(!format!("{finding:?}").contains("secret"));
    }
}

#[test]
fn live_parents_are_respected_and_reused_pids_are_not() {
    let child = facts(100, 90, "/usr/bin/node", &["server.js"]);
    let mut parent = facts(90, 40, "/usr/bin/npm", &[]);
    let case = Case::new([parent.clone(), child.clone()]);
    assert!(case.run(Platform::Windows).0.is_empty());
    assert!(case.run(Platform::Unix).0.is_empty());
    parent.start = child.start + 60;
    let case = Case::new([parent, child]);
    assert_eq!(case.only(Platform::Windows).id().0, 100);
}

#[test]
fn unix_services_and_launchd_apps_are_not_orphans() {
    // Services lead their own session; launchd children share session 1.
    for session in [Some(100), Some(1), None] {
        let mut service = facts(100, 1, "/usr/bin/node", &["server.js"]);
        service.session = session;
        assert!(Case::new([service]).run(Platform::Unix).0.is_empty());
    }
    // systemd --user adopts orphans instead of PID 1 on most Linux desktops.
    let mut manager = facts(60, 1, "/usr/lib/systemd/systemd", &["--user"]);
    manager.session = Some(60);
    let orphan = facts(100, 60, "/usr/bin/node", &["server.js"]);
    assert!(Case::new([manager, orphan]).only(Platform::Unix).likely());
    let mut open = facts(100, 1, "/usr/bin/node", &["server.js"]);
    open.session = Some(40);
    let finding = Case::new([open]).only(Platform::Unix);
    assert_eq!(finding.cautions, [Caution::SessionOpen]);
}

#[test]
fn apps_windows_and_terminals_are_never_offered() {
    for platform in BOTH {
        let parent = gone(platform);
        // Not a developer tool.
        let case = Case::new([facts(100, parent, "/opt/blender/blender", &["scene.blend"])]);
        let (findings, skipped) = case.run(platform);
        assert!(findings.is_empty() && skipped == 1);
        // A window anywhere in the tree.
        let mut case = Case::new([
            facts(100, parent, "/usr/bin/python3.12", &["tool.py"]),
            facts(101, 100, "/usr/bin/python3.12", &["window.py"]),
        ]);
        case.presence.insert(101, Presence::Visible);
        assert!(case.run(platform).0.is_empty());
        // An interactive shell hosting a running tool.
        let case = Case::new([
            facts(100, parent, "C:\\Windows\\powershell.exe", &[]),
            facts(101, 100, "/usr/bin/node", &["server.js"]),
        ]);
        assert!(case.run(platform).0.is_empty());
        // Inside a macOS app bundle.
        let bundled = "/Applications/Editor.app/Contents/Resources/node";
        assert!(
            Case::new([facts(100, parent, bundled, &["host.js"])])
                .run(platform)
                .0
                .is_empty()
        );
        // Another user's process, directly or as a child.
        let mut other = facts(101, 100, "/usr/bin/node", &["server.js"]);
        other.same_user = false;
        let case = Case::new([facts(100, parent, "/usr/bin/node", &["a.js"]), other]);
        assert!(case.run(platform).0.is_empty());
    }
}

#[test]
fn vijideck_and_whatever_started_it_are_never_offered() {
    for platform in BOTH {
        let mut case = Case::new([]);
        case.facts[0] = facts(40, gone(platform), "/usr/bin/cargo", &["run"]);
        assert!(case.run(platform).0.is_empty());
    }
}

#[test]
fn other_windows_login_sessions_are_ignored() {
    let mut service = facts(100, 999, "C:\\node.exe", &["service.js"]);
    service.session = Some(0);
    assert!(Case::new([service]).run(Platform::Windows).0.is_empty());
}

#[test]
fn signs_of_use_prevent_preselection() {
    let server = || facts(100, 999, "C:\\nodejs\\node.exe", &["server.js"]);
    let cautions = |case: Case| case.only(Platform::Windows).cautions;

    let mut case = Case::new([server(), facts(101, 100, "C:\\nodejs\\node.exe", &[])]);
    let listening = Network {
        listening: [8000, 3000].into(),
        connected: true,
    };
    case.network = Some([(101, listening)].into());
    assert_eq!(cautions(case), [Caution::Listening(vec![3000, 8000])]);

    let mut case = Case::new([server()]);
    case.network = Some(
        [(
            100,
            Network {
                connected: true,
                ..Default::default()
            },
        )]
        .into(),
    );
    assert_eq!(cautions(case), [Caution::Connected]);

    let mut case = Case::new([server()]);
    case.network = None;
    assert_eq!(cautions(case), [Caution::NetworkUnknown]);

    let mut busy = server();
    busy.cpu = 40.0;
    assert_eq!(cautions(Case::new([busy])), [Caution::Busy]);

    let mut recent = facts(101, 100, "C:\\nodejs\\node.exe", &["worker.js"]);
    recent.start = NOW - 30;
    assert_eq!(cautions(Case::new([server(), recent])), [Caution::Recent]);

    for (presence, caution) in [
        (Presence::Hidden, Caution::HiddenWindow),
        (Presence::Unknown, Caution::WindowsUnknown),
    ] {
        let mut case = Case::new([server()]);
        case.presence.insert(100, presence);
        assert_eq!(cautions(case), [caution]);
    }

    let daemon = facts(100, 999, "C:\\nodejs\\node.exe", &["pm2\\Daemon.js"]);
    assert_eq!(cautions(Case::new([daemon])), [Caution::Daemon]);

    let other = facts(101, 100, "C:\\pg\\postgres.exe", &[]);
    let console = facts(102, 100, "C:\\Windows\\System32\\conhost.exe", &[]);
    assert_eq!(
        cautions(Case::new([server(), other, console])),
        [Caution::OtherPrograms(vec!["postgres".into()])]
    );

    let msys = facts(100, 999, "C:\\Program Files\\Git\\usr\\bin\\env.exe", &[]);
    let child = facts(101, 100, "C:\\cargo\\cargo.exe", &["test"]);
    assert_eq!(
        cautions(Case::new([msys, child])),
        [Caution::ParentUncertain]
    );

    let store = "C:\\Program Files\\WindowsApps\\Some.App\\node.exe";
    assert_eq!(
        cautions(Case::new([facts(100, 999, store, &["x.js"])])),
        [Caution::Bundled]
    );
}

#[test]
fn programs_built_in_a_project_count_only_inside_a_project() {
    let built = facts(100, 999, "/work/shop/target/debug/server", &[]);
    let finding = Case::new([built]).only(Platform::Windows);
    assert!(finding.likely());
    assert_eq!(finding.name, "server");
    assert_eq!(finding.project.as_deref(), Some(Path::new("/work/shop")));
    let elsewhere = facts(100, 999, "/srv/build/agent", &[]);
    assert!(Case::new([elsewhere]).run(Platform::Windows).0.is_empty());
}

#[test]
fn shells_are_interactive_unless_they_run_something() {
    let check = |program: &str, args: &[&str]| {
        let cmd: Vec<OsString> = std::iter::once(program)
            .chain(args.iter().copied())
            .map(Into::into)
            .collect();
        interactive_shell(program, &cmd)
    };
    assert!(check("powershell", &[]));
    assert!(check("powershell", &["-ExecutionPolicy", "Bypass"]));
    assert!(check("pwsh", &["-NoExit", "-Command", "x"]));
    assert!(!check("powershell", &["-NoProfile", "-Command", "x"]));
    assert!(!check("powershell", &["-EncodedCommand", "eA=="]));
    assert!(check("cmd", &["/K", "vcvars.bat"]));
    assert!(!check("cmd", &["/d", "/s", "/c", "npm start"]));
    assert!(check("bash", &["--login", "-i"]));
    assert!(check("bash", &["--init-file", "/code/shell.sh"]));
    assert!(!check("bash", &["-lc", "npm start"]));
    assert!(!check("sh", &["run.sh"]));
    // The command line could not be read at all.
    assert!(interactive_shell("bash", &[]));
}

#[test]
fn names_come_from_the_executable_and_script() {
    let mut node = facts(100, 1, "/usr/bin/node", &[]);
    node.name = "MainThread".into();
    assert_eq!(program(&node), "node");
    node.exe = Some("/usr/bin/python3.12 (deleted)".into());
    assert_eq!(program(&node), "python");
    let cmd = |args: &[&str]| -> Vec<OsString> { args.iter().map(Into::into).collect() };
    let label = |args: &[&str]| script("python", &cmd(args)).map(|script| script_label(&script));
    assert_eq!(
        label(&["python", "-u", "-m", "http.server"]).as_deref(),
        Some("http.server")
    );
    assert_eq!(label(&["python", "-c", "password = 1"]), None);
    assert_eq!(
        script_label("C:\\a\\node_modules\\@scope\\pkg\\cli.js"),
        "@scope/pkg"
    );
    assert_eq!(script_label("/a/node_modules/.bin/next"), "next");
}

#[test]
fn changed_findings_are_left_running() {
    let case = Case::new([facts(100, 999, "C:\\node.exe", &["server.js"])]);
    let reviewed = case.only(Platform::Windows);
    assert!(unchanged(&reviewed, Some(&reviewed)).is_ok());
    assert!(unchanged(&reviewed, None).is_err());
    let mut listening = reviewed.clone();
    listening.cautions.push(Caution::Listening(vec![8000]));
    assert!(
        unchanged(&reviewed, Some(&listening))
            .unwrap_err()
            .contains("port 8000")
    );
    // Losing a caution or a child is fine; gaining a child is not.
    assert!(unchanged(&listening, Some(&reviewed)).is_ok());
    let mut grown = reviewed.clone();
    grown.members.push(Member {
        pid: 101,
        start: NOW,
        name: "node".into(),
        memory: 1,
    });
    assert!(unchanged(&reviewed, Some(&grown)).is_err());
    assert!(unchanged(&grown, Some(&reviewed)).is_ok());
}

#[test]
fn termination_rejects_a_stale_identity_and_releases_nothing() {
    let mut child = sleeper();
    let pid = child.id();
    let member = |start| Member {
        pid,
        start,
        name: "sleeper".into(),
        memory: 5,
    };
    // A different start time means the PID now belongs to someone else.
    assert_eq!(terminate(&[member(1)]).1.len(), 0);
    assert!(child.try_wait().unwrap().is_none(), "wrong process ended");
    let mut system = System::new();
    system.refresh_processes(ProcessesToUpdate::Some(&[Pid::from_u32(pid)]), true);
    let start = system.process(Pid::from_u32(pid)).unwrap().start_time();
    let (released, failures) = terminate(&[member(start)]);
    assert_eq!((released, failures), (5, vec![]));
    child.wait().unwrap();
}

/// Disposable process that does nothing for a minute.
fn sleeper() -> std::process::Child {
    let mut command = if cfg!(windows) {
        let mut command = std::process::Command::new("ping");
        command.args(["-n", "60", "127.0.0.1"]);
        command
    } else {
        let mut command = std::process::Command::new("sleep");
        command.arg("60");
        command
    };
    command.stdout(std::process::Stdio::null()).spawn().unwrap()
}

/// Run as the middle process of the test below: starts a leftover and exits.
#[test]
#[ignore]
#[allow(clippy::zombie_processes)] // Leaving the child behind is the point.
fn orphan_launcher() {
    let Some(file) = std::env::var_os("VIJIDECK_TEST_ORPHAN_FILE") else {
        return;
    };
    let python = if cfg!(windows) { "python" } else { "python3" };
    let child = std::process::Command::new(python)
        .args(["-c", "import time; time.sleep(60)"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    std::fs::write(file, child.id().to_string()).unwrap();
}

/// Needs Python. Run with `cargo test finds_and_ends -- --ignored`.
#[test]
#[ignore]
fn finds_and_ends_a_real_orphan() {
    let file = std::env::temp_dir().join(format!("vijideck-orphan-{}", std::process::id()));
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["leftovers::tests::orphan_launcher", "--exact", "--ignored"])
        .env("VIJIDECK_TEST_ORPHAN_FILE", &file)
        .stdout(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
    let pid: u32 = std::fs::read_to_string(&file).unwrap().parse().unwrap();
    std::fs::remove_file(&file).unwrap();
    let before = scan().unwrap();
    let finding = before
        .findings
        .iter()
        .find(|finding| finding.members.iter().any(|member| member.pid == pid))
        .expect("the orphan is found")
        .clone();
    println!("{finding:#?}");
    assert!(finding.name.starts_with("python"));
    assert!(finding.cautions.contains(&Caution::Recent));
    assert!(finding.memory() > 0);
    let outcome = end(std::slice::from_ref(&finding)).unwrap();
    assert_eq!(
        (outcome.ended, outcome.failures.len()),
        (1, 0),
        "{outcome:?}"
    );
    assert!(outcome.released > 0);
    assert!(running(&finding.members).is_empty());
}

/// Prints what a scan of this computer would show. Changes nothing.
#[test]
#[ignore]
fn print_real_scan() {
    let scan = scan().unwrap();
    for finding in &scan.findings {
        println!(
            "{} {} | {:?} | {} MiB | {} | {:?}",
            if finding.likely() { "LIKELY" } else { "CHECK " },
            finding.name,
            finding.project,
            finding.memory() >> 20,
            finding.reasons.join(", "),
            finding.cautions
        );
        for member in &finding.members {
            println!("    {} {}", member.pid, member.name);
        }
    }
    println!("{} other detached programs left out", scan.skipped);
}
