use super::*;
use windows_sys::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_BINARY, REG_DWORD, REG_EXPAND_SZ, REG_MULTI_SZ, REG_SZ, RegSetKeyValueW,
};

const GONE: &str = r"C:\vijideck-missing\app.exe";

/// A disposable key of the current user and a folder for backups.
struct Fixture {
    root: String,
    folder: PathBuf,
}

impl Fixture {
    fn new(name: &str) -> Self {
        let id = format!("VijiDeck fixture {name} {}", std::process::id());
        Self {
            folder: std::env::temp_dir().join(&id),
            root: format!(r"SOFTWARE\{id}"),
        }
    }

    fn area(&self, category: Category) -> Area {
        user(
            category,
            Box::leak(format!(r"{}\{category:?}", self.root).into()),
        )
    }

    fn set(&self, key: &str, name: &str, kind: u32, data: &[u8]) {
        let key = native::wide(&format!(r"{}\{key}", self.root));
        let name = native::wide(name);
        // SAFETY: The strings are NUL-terminated, and the length belongs to `data`.
        let error = unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                name.as_ptr(),
                kind,
                data.as_ptr().cast(),
                data.len() as u32,
            )
        };
        assert_eq!(error, 0);
    }

    fn text(&self, key: &str, name: &str, text: &str) {
        self.set(key, name, REG_SZ, &utf16(text));
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        native::delete_key(Hive::User, &self.root);
        fs::remove_dir_all(&self.folder).ok();
    }
}

fn utf16(text: &str) -> Vec<u8> {
    let units = native::wide(text);
    units.into_iter().flat_map(u16::to_le_bytes).collect()
}

fn names(findings: &[Finding]) -> Vec<&str> {
    let mut names: Vec<_> = findings.iter().map(|f| f.name.as_str()).collect();
    names.sort();
    names
}

#[test]
fn lists_only_entries_whose_files_are_all_gone() {
    let fixture = Fixture::new("scan");
    let here = std::env::current_exe().unwrap();
    let here_folder = here.parent().unwrap().to_str().unwrap();
    let here = here.to_str().unwrap();
    let find = |category| find(&[fixture.area(category)]);

    for (key, value, data) in [
        ("gone", "UninstallString", GONE),
        ("gone", "DisplayName", "Old app"),
        ("works", "UninstallString", here),
        ("no command", "DisplayName", "x"),
        ("folder left", "UninstallString", GONE),
        ("folder left", "InstallLocation", here_folder),
        ("icon left", "UninstallString", GONE),
        ("icon left", "DisplayIcon", &format!("{here},0")),
        ("msi", "UninstallString", GONE),
        ("part", "UninstallString", GONE),
        ("part", "ParentKeyName", "works"),
    ] {
        fixture.text(&format!(r"Uninstall\{key}"), value, data);
    }
    let one = [1, 0, 0, 0];
    fixture.set(r"Uninstall\msi", "WindowsInstaller", REG_DWORD, &one);
    let found = find(Category::Uninstall);
    assert_eq!(names(&found), ["Old app", "folder left", "icon left"]);
    for finding in &found {
        assert_eq!(finding.likely(), finding.name == "Old app");
    }

    fixture.text("Startup", "gone", &format!(r#""{GONE}" /x"#));
    fixture.text("Startup", "works", here);
    fixture.text("Startup", "", GONE);
    assert_eq!(names(&find(Category::Startup)), ["gone"]);

    fixture.text(r"AppPaths\gone.exe", "", GONE);
    fixture.text(r"AppPaths\works.exe", "", here);
    assert_eq!(names(&find(Category::AppPaths)), ["gone.exe"]);

    for (app, verb, command) in [
        ("gone.exe", "open", GONE),
        ("gone.exe", "edit", GONE),
        ("mixed.exe", "open", GONE),
        ("mixed.exe", "edit", here),
        ("handler.exe", "open", GONE),
    ] {
        let key = format!(r"OpenWith\{app}\shell\{verb}\command");
        fixture.text(&key, "", command);
    }
    let handler = r"OpenWith\handler.exe\shell\open\command";
    fixture.text(handler, "DelegateExecute", "{0}");
    fixture.text(r"OpenWith\empty.exe", "FriendlyAppName", "x");
    assert_eq!(names(&find(Category::OpenWith)), ["gone.exe"]);

    fixture.set("SharedFiles", GONE, REG_DWORD, &one);
    fixture.set("SharedFiles", here, REG_DWORD, &one);
    assert_eq!(names(&find(Category::SharedFiles)), ["app.exe"]);

    fixture.text("MuiCache", &format!("{GONE}.FriendlyAppName"), "x");
    fixture.text("MuiCache", &format!("{here}.FriendlyAppName"), "x");
    fixture.text("MuiCache", "LangID", "x");
    assert_eq!(names(&find(Category::MuiCache)), ["app.exe"]);

    fixture.text(r"Com\{gone}\InprocServer32", "", GONE);
    fixture.text(r"Com\{works}\InprocServer32", "", GONE);
    fixture.text(r"Com\{works}\LocalServer32", "", here);
    fixture.text(r"Com\{system}\InprocServer32", "", "combase.dll");
    fixture.text(r"Com\{none}\ProgID", "", "x");
    let found = find(Category::Com);
    assert_eq!(names(&found), ["{gone}"]);
    assert!(!found[0].likely());
}

#[test]
fn cleaning_saves_a_backup_that_restores_everything() {
    let fixture = Fixture::new("clean");
    let areas = [Category::Uninstall, Category::Startup].map(|c| fixture.area(c));
    let key = r#"Uninstall\Ελληνικά [a] "q""#;
    fixture.text(key, "UninstallString", GONE);
    fixture.text(key, "", "default");
    fixture.text(key, r#"a\b "c"=hex(1):"#, "line\r\n\r\nbreak");
    fixture.set(key, "expand", REG_EXPAND_SZ, &utf16(r"%TEMP%\x"));
    fixture.set(key, "multi", REG_MULTI_SZ, &utf16("a\0b\0"));
    fixture.set(key, "empty", REG_BINARY, &[]);
    fixture.set(key, "odd", 0x1234, &[1, 2, 3]);
    fixture.set(key, "long", REG_BINARY, &vec![0xab; 70_000]);
    fixture.text(&format!(r"{key}\deep\er"), "x", "y");
    for name in ["gone", "changes", "not chosen"] {
        fixture.text("Startup", name, GONE);
    }

    let mut before = find(&areas);
    assert_eq!(before.len(), 4);
    let mut chosen = before.clone();
    chosen.retain(|finding| finding.name != "not chosen");
    fixture.text("Startup", "changes", r"C:\vijideck-missing\other.exe");

    let outcome = clean_in(&areas, &fixture.folder, "one", &chosen).unwrap();
    assert_eq!(outcome.removed, 2);
    assert_eq!(outcome.failures.len(), 1, "{:?}", outcome.failures);
    assert_eq!(names(&find(&areas)), ["changes", "not chosen"]);

    let saved = backups(&fixture.folder);
    assert_eq!(saved.len(), 1);
    assert_eq!((saved[0].name.as_str(), saved[0].entries), ("one", 2));
    let [(Hive::User, file)] = saved[0].files.as_slice() else {
        panic!("{saved:?}");
    };
    assert_eq!(import(&areas, Hive::User, file), DONE);
    fixture.text("Startup", "changes", GONE);
    let mut after = find(&areas);
    after.sort_by_key(Finding::location);
    before.sort_by_key(Finding::location);
    assert_eq!(after.len(), before.len());
    for (after, before) in after.iter().zip(&before) {
        // Windows may list values in another order.
        let lines = |finding: &Finding| -> Vec<String> {
            let mut lines: Vec<_> = finding.export.lines().map(str::to_owned).collect();
            lines.sort();
            lines
        };
        assert_eq!(after.location(), before.location());
        assert!(lines(after) == lines(before), "{}", before.location());
    }

    // A backup never replaces another one, and nothing is removed without it.
    assert!(clean_in(&areas, &fixture.folder, "one", &after).is_err());
    assert_eq!(find(&areas).len(), 4);
}

#[test]
fn an_entry_that_no_longer_matches_its_backup_is_kept() {
    let fixture = Fixture::new("race");
    let areas = [fixture.area(Category::Uninstall)];
    fixture.text(r"Uninstall\a", "UninstallString", GONE);
    let found = find(&areas);
    fixture.text(r"Uninstall\a\new", "x", "y");
    assert_ne!(found[0].remove(), 0);
    assert_eq!(find(&areas).len(), 1);
}

#[test]
fn only_backups_of_known_places_are_imported() {
    let run = format!(r"HKEY_CURRENT_USER\{RUN}");
    let accepted = |text: &str| only_adds_to(&AREAS, Hive::User, text);
    assert!(accepted(&format!("[{run}]\r\n\"a\"=hex(1):61,00\r\n")));
    assert!(accepted(&format!("[{run}\\deep]\r\n@=hex(3):\r\n")));
    for refused in [
        String::new(),
        format!("[-{run}]"),
        format!("[{run}Once]"),
        format!("[{run}]\r\n\"a\"=-"),
        format!("[{run}]\r\n\"a\"=\"calc.exe\""),
        format!("[{run}]\r\n\"=hex(1):61\"=-"),
        format!("[{run}]\r\n; note"),
        r"[HKEY_CURRENT_USER\SOFTWARE]".into(),
        format!(r"[HKEY_LOCAL_MACHINE\{RUN}]"),
    ] {
        assert!(!accepted(&refused), "{refused}");
    }
}

#[test]
fn helper_rejects_anything_but_an_action_with_a_full_path() {
    let request = |arguments: &[&str]| {
        let arguments: Vec<OsString> = arguments.iter().map(Into::into).collect();
        helper_request(&arguments)
    };
    let hex = |text: &str| -> String { text.bytes().map(|b| format!("{b:02x}")).collect() };
    let file = r"C:\Χρήστης a\b.reg";
    assert_eq!(
        request(&["clean", &hex(file)]),
        Some((Action::Clean, file.into()))
    );
    for invalid in [
        vec![],
        vec!["clean"],
        vec!["other", &hex(file)],
        vec!["restore", &hex("b.reg")],
        vec!["restore", "6"],
        vec!["restore", "zz"],
        vec!["restore", "é1"],
    ] {
        assert_eq!(request(&invalid), None, "{invalid:?}");
    }
    assert_eq!(run_helper(&[]), INVALID);
    let missing = hex(r"C:\vijideck-missing\b.reg");
    for action in ["clean", "restore"] {
        let arguments = [action.into(), missing.clone().into()];
        assert_eq!(run_helper(&arguments), INVALID);
    }
}

#[test]
#[ignore = "reads this computer's registry"]
fn print_real_registry_leftovers() {
    let started = std::time::Instant::now();
    let scan = scan().unwrap();
    for finding in &scan.findings {
        let (category, location) = (finding.category, finding.location());
        println!("{category:?} | {} | {location}", finding.file);
        if let Some(caution) = &finding.caution {
            println!("    {caution}");
        }
    }
    println!("{} in {:?}", scan.findings.len(), started.elapsed());
}
