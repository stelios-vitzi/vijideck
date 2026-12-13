//! Turns discovered executables into the installations people recognise.
//! One installation often holds several executables (Python, pip, the Java
//! compiler), and many executables only exist inside other apps.
use crate::environment_catalog::spec;
use crate::environment_facts::{Facts, sort_key};
use crate::environment_origin::Origin;
use std::path::{Path, PathBuf};

/// An executable found by the scan.
pub struct Entry {
    pub name: &'static str,
    pub path: PathBuf,
    pub on_path: bool,
    /// The tool's own output, a recorded version, or why there is none.
    pub version: String,
    pub origin: Origin,
    /// The user explicitly allowed running this file outside trusted locations.
    pub approved: bool,
    pub facts: Facts,
}

impl Entry {
    /// Windows places these on PATH to offer Python from the Microsoft Store.
    /// They only print a hint until the Store version is installed.
    fn is_store_placeholder(&self) -> bool {
        matches!(self.name, "Python" | "Python 3")
            && components(&self.path).iter().any(|c| c == "windowsapps")
            && version_number(&self.version).is_none()
    }
}

/// What typing the command in a terminal does with an installation.
#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    /// The first match on PATH.
    Default,
    /// On PATH, but this comes first.
    Hidden(String),
    OffPath,
}

pub struct Install<'a> {
    pub title: &'static str,
    pub version: Option<String>,
    /// How it was installed, or which app it comes with.
    pub source: Option<String>,
    /// Other tools in the same installation.
    pub includes: Vec<String>,
    pub status: Status,
    /// The main executable first.
    pub entries: Vec<&'a Entry>,
    owner: Option<String>,
    root: PathBuf,
}

impl Install<'_> {
    pub fn main(&self) -> &Entry {
        self.entries[0]
    }

    pub fn label(&self) -> String {
        match &self.version {
            Some(version) => format!("{} {version}", self.title),
            None => self.title.to_owned(),
        }
    }

    pub fn matches(&self, query: &str) -> bool {
        let found = |text: &str| text.to_lowercase().contains(query);
        found(&self.label())
            || self.source.as_deref().is_some_and(found)
            || self.owner.as_deref().is_some_and(found)
            || self.entries.iter().any(|entry| {
                found(entry.name) || found(&entry.version) || found(&entry.path.to_string_lossy())
            })
    }

    fn on_path(&self) -> bool {
        self.entries.iter().any(|entry| entry.on_path)
    }
}

/// Copies of a tool that an app or project brings for its own use.
pub struct AppCopy<'a> {
    pub owner: String,
    pub installs: Vec<Install<'a>>,
}

#[derive(Default)]
pub struct Overview<'a> {
    /// Installations for general use: the language first, then its tools, each
    /// with the terminal's default on top.
    pub installs: Vec<Install<'a>>,
    pub apps: Vec<AppCopy<'a>>,
    /// A Microsoft Store placeholder answers instead of an installation.
    pub placeholder: Option<String>,
}

/// Arranges everything found for one technology group.
pub fn overview<'a>(group: &str, entries: &'a [Entry]) -> Overview<'a> {
    let entries: Vec<_> = entries
        .iter()
        .filter(|entry| spec(entry.name).is_some_and(|spec| spec.group == group))
        .collect();
    let (placeholders, real): (Vec<_>, Vec<_>) = entries
        .iter()
        .copied()
        .partition(|entry| entry.is_store_placeholder());
    let mut installs = assemble(&real);
    for install in &mut installs {
        describe(group, install);
    }
    // The first executable on PATH wins, whether or not it works.
    let winners: Vec<(&str, &Entry)> =
        entries
            .iter()
            .filter(|entry| entry.on_path)
            .fold(Vec::new(), |mut winners, entry| {
                if let Some(spec) = spec(entry.name)
                    && !winners.iter().any(|(command, _)| *command == spec.exe)
                {
                    winners.push((spec.exe, *entry));
                }
                winners
            });
    let statuses: Vec<_> = installs
        .iter()
        .map(|install| status(install, &installs, &winners))
        .collect();
    for (install, status) in installs.iter_mut().zip(statuses) {
        install.status = status;
    }
    let placeholder = placeholders
        .iter()
        .any(|entry| {
            winners
                .iter()
                .any(|(command, winner)| *command == "python" && std::ptr::eq(*winner, *entry))
        })
        .then(|| {
            let hidden = installs.iter().find(|install| install.on_path());
            match hidden {
                Some(install) => format!(
                    "Typing “python” runs a Microsoft Store placeholder, because it comes before {} on PATH.",
                    install.label()
                ),
                None => "Typing “python” only runs a Microsoft Store placeholder.".to_owned(),
            }
        });

    let mut result = Overview {
        placeholder,
        ..Overview::default()
    };
    for install in installs {
        // Whatever is on PATH affects the terminal, even when an app brought it.
        let Some(owner) = install.owner.clone().filter(|_| !install.on_path()) else {
            result.installs.push(install);
            continue;
        };
        match result.apps.iter_mut().find(|app| app.owner == owner) {
            Some(app) => app.installs.push(install),
            None => result.apps.push(AppCopy {
                owner,
                installs: vec![install],
            }),
        }
    }
    result.installs.sort_by_key(|install| {
        let order = match install.status {
            Status::Default => 0,
            Status::Hidden(_) => 1,
            Status::OffPath => 2,
        };
        let version = sort_key(install.version.as_deref().unwrap_or_default());
        // The language itself comes before its package managers.
        let secondary = !spec(install.title).is_some_and(|spec| spec.primary);
        (secondary, order, install.title, std::cmp::Reverse(version))
    });
    result.apps.sort_by_key(|app| app.owner.to_lowercase());
    result
}

/// Groups executables that belong to the same installation.
fn assemble<'a>(entries: &[&'a Entry]) -> Vec<Install<'a>> {
    let mut installs: Vec<Install> = Vec::new();
    let (companions, mains): (Vec<_>, Vec<_>) = entries
        .iter()
        .copied()
        .partition(|entry| host(entry.name).is_some());
    for entry in mains.into_iter().chain(companions) {
        let root = install_root(&entry.path);
        let title = title(entry.name);
        let version = short_version(&entry.version);
        let existing = installs.iter_mut().find(|install| {
            install.root == root
                && (host(entry.name) == Some(install.title)
                    || (install.title == title
                        && (install.version == version
                            || install.version.is_none()
                            || version.is_none())))
        });
        if let Some(install) = existing {
            if install.title == title && install.version.is_none() {
                install.version = version;
            }
            install.entries.push(entry);
            continue;
        }
        installs.push(Install {
            title,
            version,
            source: None,
            includes: Vec::new(),
            status: Status::OffPath,
            entries: vec![entry],
            owner: None,
            root,
        });
    }
    // A launcher such as ~/.cargo/bin/rustc starts an installation found elsewhere.
    let mut index = 0;
    while index < installs.len() {
        let launcher = &installs[index];
        let target = (launcher.version.is_some() && is_launcher(&launcher.main().path))
            .then(|| {
                installs.iter().position(|install| {
                    install.title == launcher.title
                        && install.version == launcher.version
                        && !is_launcher(&install.main().path)
                })
            })
            .flatten();
        let Some(target) = target else {
            index += 1;
            continue;
        };
        let launcher = installs.remove(index);
        let target = if target > index { target - 1 } else { target };
        installs[target].entries.extend(launcher.entries);
    }
    installs
}

/// Fills in where an installation comes from and what else it includes.
fn describe(group: &str, install: &mut Install) {
    let main = install.entries[0];
    if main.facts.virtual_env {
        let project = install.root.parent().and_then(Path::file_name);
        install.owner = Some(match project {
            Some(name) => format!("{} (virtual environment)", name.to_string_lossy()),
            None => "Virtual environment".into(),
        });
    } else {
        match &main.origin {
            Origin::Bundled(evidence) => {
                let owner = evidence
                    .rsplit_once(" (")
                    .map_or(evidence.as_str(), |(owner, _)| owner);
                install.owner = Some(owner.to_owned());
            }
            Origin::Managed(evidence) => {
                let manager = evidence.strip_suffix(" directory").unwrap_or(evidence);
                install.source = Some(match toolchain(&main.path) {
                    Some(toolchain) => format!("rustup toolchain “{toolchain}”"),
                    None => format!("Managed by {manager}"),
                });
            }
            Origin::Standalone(evidence) => {
                install.source = Some(match evidence.split_once(": ") {
                    Some((_, app)) if !app.contains("registry registration") => {
                        format!("Installed as “{app}”")
                    }
                    _ => format!("Installed with the {} installer", install.title),
                });
            }
            Origin::Unknown => install.owner = folder_owner(group, &main.path),
        }
    }
    if let Some(owner) = &install.owner {
        install.source = Some(format!("Comes with {owner}"));
    }
    for entry in &install.entries {
        // npx always comes with npm, and python3 is another name for python.
        if title(entry.name) == install.title || entry.name == "npx" {
            continue;
        }
        let name = match entry.name {
            "Java compiler" => "the compiler",
            name => title(name),
        };
        let text = match short_version(&entry.version) {
            Some(version) if Some(&version) != install.version.as_ref() => {
                format!("{name} {version}")
            }
            _ => name.to_owned(),
        };
        if !install.includes.contains(&text) {
            install.includes.push(text);
        }
    }
}

fn status(install: &Install, installs: &[Install], winners: &[(&str, &Entry)]) -> Status {
    let mut hidden = None;
    for entry in &install.entries {
        // pip on PATH does not make its Python the default one.
        if !entry.on_path || title(entry.name) != install.title {
            continue;
        }
        let command = spec(entry.name).map_or("", |spec| spec.exe);
        let Some((_, winner)) = winners.iter().find(|(name, _)| *name == command) else {
            continue;
        };
        let owner = installs
            .iter()
            .find(|other| other.entries.iter().any(|e| std::ptr::eq(*e, *winner)));
        match owner {
            Some(owner) if std::ptr::eq(owner, install) => return Status::Default,
            Some(owner) => hidden = Some(owner.label()),
            None => hidden = Some("the Microsoft Store placeholder".into()),
        }
    }
    hidden.map_or(Status::OffPath, Status::Hidden)
}

/// Commands that are names of the same tool share a title.
fn title(name: &'static str) -> &'static str {
    match name {
        "Python 3" => "Python",
        "pip3" => "pip",
        "npx" => "npm",
        name => name,
    }
}

/// The tool whose installation normally includes this one.
fn host(name: &str) -> Option<&'static str> {
    match name {
        "pip" | "pip3" => Some("Python"),
        "npm" | "npx" => Some("Node.js"),
        "Java compiler" => Some("Java"),
        "Cargo" => Some("Rust"),
        _ => None,
    }
}

fn components(path: &Path) -> Vec<String> {
    // Windows paths are also matched in tests on other systems.
    path.to_string_lossy()
        .replace('\\', "/")
        .to_lowercase()
        .split('/')
        .filter(|part| !part.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The installation folder, above subfolders that only hold executables.
fn install_root(path: &Path) -> PathBuf {
    let mut root = path.parent().unwrap_or(path);
    while let Some(name) = root.file_name().and_then(|name| name.to_str())
        && matches!(
            name.to_ascii_lowercase().as_str(),
            "bin" | "cmd" | "scripts" | "mingw32" | "mingw64" | "ucrt64" | "clang64"
        )
        && let Some(parent) = root.parent()
    {
        root = parent;
    }
    root.to_owned()
}

fn is_launcher(path: &Path) -> bool {
    let parts = components(path);
    parts.windows(2).any(|pair| {
        matches!(
            (pair[0].as_str(), pair[1].as_str()),
            ("oracle", "java")
                | (".cargo", "bin")
                | ("scoop", "shims")
                | ("chocolatey", "bin")
                | ("winget", "links")
                | (".pyenv", "shims")
                | (".asdf", "shims")
        )
    })
}

/// The rustup toolchain holding an executable, without the platform suffix.
fn toolchain(path: &Path) -> Option<String> {
    let parts = components(path);
    let index = parts.iter().position(|part| part == "toolchains")?;
    let name = parts.get(index + 1)?;
    let architecture = ["-x86_64-", "-aarch64-", "-i686-"]
        .iter()
        .find_map(|architecture| name.find(architecture));
    Some(name[..architecture.unwrap_or(name.len())].to_owned())
}

/// Names the app whose folder contains an executable, unless that folder is
/// the tool's own installation.
fn folder_owner(group: &str, path: &Path) -> Option<String> {
    let text = path.to_string_lossy().replace('\\', "/");
    let parts: Vec<&str> = text.split('/').filter(|part| !part.is_empty()).collect();
    let folders = parts.split_last()?.1;
    if let Some(app) = folders.iter().find_map(|part| part.strip_suffix(".app")) {
        return Some(app.to_owned());
    }
    let start = folders.iter().position(|part| {
        matches!(
            part.to_lowercase().as_str(),
            "program files" | "program files (x86)" | "programdata" | "appdata" | "opt"
        )
    });
    let rest = match start {
        Some(start) => &folders[start + 1..],
        // Hidden folders in the home directory hold the data of one app.
        None => {
            let hidden = folders
                .iter()
                .position(|part| part.len() > 1 && part.starts_with('.') && *part != ".local")?;
            &folders[hidden..]
        }
    };
    // Publishers and shared folders say less than the app folder inside them.
    let folder = rest.iter().find(|part| {
        !matches!(
            part.to_lowercase().as_str(),
            "local"
                | "locallow"
                | "roaming"
                | "programs"
                | "common files"
                | "adobe"
                | "google"
                | "microsoft"
                | "nvidia corporation"
                | "openai"
        )
    })?;
    let name = folder.trim_start_matches('.');
    (!is_own_folder(group, &name.to_lowercase())).then(|| name.to_owned())
}

/// Whether a folder is where the tool's own installer or package manager puts it.
fn is_own_folder(group: &str, folder: &str) -> bool {
    let names: &[&str] = match group {
        "Python" => &["python", "pip", "uv", "pypoetry", "poetry"],
        "Node.js" => &["nodejs", "node", "npm", "pnpm", "yarn"],
        ".NET" => &["dotnet"],
        "Java" => &[
            "java",
            "jdk",
            "jre",
            "eclipse adoptium",
            "zulu",
            "amazon corretto",
            "bellsoft",
            "maven",
            "apache-maven",
            "gradle",
        ],
        "Rust" => &["rust", "cargo", "rustup"],
        "Go" => &["go"],
        "Ruby" => &["ruby"],
        "PHP" => &["php"],
        "Deno" => &["deno"],
        "Bun" => &["bun"],
        "Git" => &["git"],
        "Containers" => &["docker", "podman", "redhat", "rancher desktop", "kube"],
        "Build tools" => &["cmake", "llvm", "mingw", "mingw64", "msys", "gnuwin32"],
        "System package managers" => &["homebrew", "chocolatey", "scoop"],
        _ => &["terraform", "hashicorp"],
    };
    // Windows app aliases and WinGet packages were installed by the user.
    matches!(folder, "windowsapps" | "winget")
        || names.iter().any(|name| {
            folder
                .strip_prefix(name)
                .is_some_and(|rest| !rest.starts_with(|c: char| c.is_alphabetic()))
        })
}

/// Files with a catalog name that are not an installation of the tool.
pub fn is_unrelated(exe: &str, path: &Path) -> bool {
    let parts = components(path);
    let has = |run: &[&str]| parts.windows(run.len()).any(|part| part == run);
    // Package folders repeat the aliases in WindowsApps itself.
    let alias_copy = parts
        .iter()
        .position(|part| part == "windowsapps")
        .is_some_and(|index| index + 2 < parts.len() && has(&["appdata", "local", "microsoft"]));
    // Other Windows programs are called GCC.exe. A compiler has a preprocessor.
    let not_a_compiler = cfg!(windows)
        && exe == "gcc"
        && !path
            .parent()
            .is_some_and(|dir| ["cpp.exe", "g++.exe"].iter().any(|f| dir.join(f).is_file()));
    alias_copy
        || not_a_compiler
        // Visual Studio scripts that only prepare a command prompt.
        || has(&["vsdevcmd"])
        // Templates that Python copies into new virtual environments.
        || has(&["lib", "venv", "scripts"])
        // Git's internal commands.
        || has(&["libexec", "git-core"])
}

pub fn version_number(output: &str) -> Option<&str> {
    output.split_whitespace().find_map(|word| {
        let word = word.trim_matches(|c: char| matches!(c, '"' | '\'' | '(' | ')' | ',' | ';'));
        let word = word
            .strip_prefix("go")
            .or_else(|| word.strip_prefix('v'))
            .unwrap_or(word);
        let mut parts = word.split('.');
        let first = parts.next()?;
        let second = parts.next()?;
        (!first.is_empty()
            && first.bytes().all(|c| c.is_ascii_digit())
            && second.as_bytes().first().is_some_and(u8::is_ascii_digit))
        .then_some(word)
    })
}

/// The version without build labels, as in 2.46.2 for 2.46.2.windows.1.
fn short_version(output: &str) -> Option<String> {
    let parts: Vec<_> = version_number(output)?
        .split('.')
        .take_while(|part| part.starts_with(|c: char| c.is_ascii_digit()))
        .collect();
    Some(parts.join("."))
}

#[cfg(test)]
mod tests {
    use super::*;

    const UNKNOWN: &str = "Version unavailable";

    fn entry(name: &'static str, path: &str, version: &str, on_path: bool) -> Entry {
        Entry {
            name,
            path: PathBuf::from(path),
            on_path,
            version: version.into(),
            origin: Origin::Unknown,
            approved: false,
            facts: Facts::default(),
        }
    }

    #[test]
    fn one_installation_holds_its_tools() {
        let entries = [
            entry("Python", "C:/Python312/python.exe", "Python 3.12.3", true),
            entry(
                "Python 3",
                "C:/Python312/python3.exe",
                "Python 3.12.3",
                true,
            ),
            entry(
                "pip",
                "C:/Python312/Scripts/pip.exe",
                "pip 25.3 from x",
                true,
            ),
            entry(
                "pip3",
                "C:/Python312/Scripts/pip3.exe",
                "pip 25.3 from x",
                true,
            ),
            entry("uv", "C:/tools/uv.exe", "uv 0.9.1 (abc)", false),
        ];
        let found = overview("Python", &entries);
        assert_eq!(found.installs.len(), 2);
        let python = &found.installs[0];
        assert_eq!(python.label(), "Python 3.12.3");
        assert_eq!(python.includes, ["pip 25.3"]);
        assert_eq!(python.status, Status::Default);
        assert_eq!(found.installs[1].label(), "uv 0.9.1");
        assert!(found.placeholder.is_none());
    }

    #[test]
    fn launchers_join_the_installation_they_start() {
        let toolchain = |name: &str, tool: &str| {
            format!("C:/Users/a/.rustup/toolchains/{name}-x86_64-pc-windows-msvc/bin/{tool}.exe")
        };
        let mut entries = vec![
            entry(
                "Rust",
                "C:/Users/a/.cargo/bin/rustc.exe",
                "rustc 1.90.0 (a)",
                true,
            ),
            entry("Rust", &toolchain("stable", "rustc"), "1.91.0 (b)", false),
            entry("Rust", &toolchain("1.90.0", "rustc"), "1.90.0 (a)", false),
            entry(
                "Cargo",
                "C:/Users/a/.cargo/bin/cargo.exe",
                "cargo 1.90.0",
                true,
            ),
            entry("Cargo", &toolchain("1.90.0", "cargo"), UNKNOWN, false),
        ];
        for entry in &mut entries {
            entry.origin = Origin::Managed("rustup directory".into());
        }
        let found = overview("Rust", &entries);
        let rows: Vec<_> = found
            .installs
            .iter()
            .map(|i| (i.label(), i.source.clone().unwrap(), i.status.clone()))
            .collect();
        assert_eq!(
            rows,
            [
                (
                    "Rust 1.90.0".into(),
                    "rustup toolchain “1.90.0”".into(),
                    Status::Default
                ),
                (
                    "Rust 1.91.0".into(),
                    "rustup toolchain “stable”".into(),
                    Status::OffPath
                ),
            ]
        );
        assert_eq!(found.installs[0].includes, ["Cargo"]);
    }

    #[test]
    fn the_first_match_on_path_hides_later_ones() {
        let entries = [
            entry(
                "Java",
                "C:/Java/jdk-21/bin/java.exe",
                "openjdk \"21.0.4\"",
                true,
            ),
            entry(
                "Java",
                "C:/Java/jre8/bin/java.exe",
                "java \"1.8.0_491\"",
                true,
            ),
            entry(
                "Java",
                "C:/Java/jdk-17/bin/java.exe",
                "java \"17.0.1\"",
                false,
            ),
        ];
        let found = overview("Java", &entries);
        let statuses: Vec<_> = found.installs.iter().map(|i| i.status.clone()).collect();
        assert_eq!(
            statuses,
            [
                Status::Default,
                Status::Hidden("Java 21.0.4".into()),
                Status::OffPath
            ]
        );
    }

    #[test]
    fn store_placeholder_is_a_warning_and_not_an_installation() {
        let entries = [
            entry(
                "Python",
                "C:/Users/a/AppData/Local/Microsoft/WindowsApps/python.exe",
                "Python was not found; run without arguments",
                true,
            ),
            entry("Python", "C:/Python311/python.exe", "Python 3.11.9", true),
        ];
        let found = overview("Python", &entries);
        assert_eq!(found.installs.len(), 1);
        assert!(matches!(&found.installs[0].status, Status::Hidden(by) if by.contains("Store")));
        assert!(found.placeholder.unwrap().contains("Python 3.11.9"));
        assert!(
            overview("Python", &entries[..1])
                .placeholder
                .unwrap()
                .contains("only")
        );
    }

    #[test]
    fn copies_inside_apps_are_kept_apart_and_named() {
        let node = |path: &str, on_path| entry("Node.js", path, "v22.1.0", on_path);
        let entries = [
            node("C:/Program Files/nodejs/node.exe", true),
            node("C:/Program Files/Adobe/Creative Cloud/libs/node.exe", false),
            node("C:/Users/a/.lmstudio/utils/node.exe", false),
            node("C:/Users/a/AppData/Local/OpenAI/Codex/bin/node.exe", false),
            node("C:/Users/a/AppData/Local/OpenAI/Codex/old/node.exe", false),
            node("/Applications/Editor.app/Contents/node", false),
        ];
        let found = overview("Node.js", &entries);
        assert_eq!(found.installs.len(), 1);
        let owners: Vec<_> = found
            .apps
            .iter()
            .map(|app| (app.owner.as_str(), app.installs.len()))
            .collect();
        assert_eq!(
            owners,
            [
                ("Codex", 2),
                ("Creative Cloud", 1),
                ("Editor", 1),
                ("lmstudio", 1)
            ]
        );
        let on_path = [node("C:/Program Files/Some App/node.exe", true)];
        let found = overview("Node.js", &on_path);
        assert!(found.apps.is_empty());
        assert_eq!(
            found.installs[0].source.as_deref(),
            Some("Comes with Some App")
        );
    }

    #[test]
    fn own_folders_are_not_mistaken_for_apps() {
        for (group, path) in [
            ("Java", "C:/Program Files/Java/jdk-17/bin/java.exe"),
            ("Java", "C:/Program Files/Microsoft/jdk-21/bin/java.exe"),
            (
                "Python",
                "C:/Users/a/AppData/Local/Programs/Python/Python313/python.exe",
            ),
            ("Node.js", "C:/Users/a/AppData/Roaming/npm/npm.cmd"),
            ("Python", "/usr/bin/python3"),
            ("Python", "/home/a/.local/bin/uv"),
        ] {
            assert_eq!(folder_owner(group, Path::new(path)), None, "{path}");
        }
        assert!(folder_owner("Git", Path::new("C:/Program Files/GitHub CLI/git.exe")).is_some());
        assert!(folder_owner("Go", Path::new("C:/Program Files/GOG Galaxy/go.exe")).is_some());
    }

    #[test]
    fn unrelated_files_are_skipped() {
        let apps = "C:/Users/a/AppData/Local/Microsoft/WindowsApps";
        assert!(!is_unrelated(
            "python",
            Path::new(&format!("{apps}/python.exe"))
        ));
        for path in [
            format!("{apps}/Microsoft.DesktopAppInstaller_8wekyb3d8bbwe/python.exe"),
            "C:/Python311/Lib/venv/scripts/nt/python.exe".into(),
            "C:/VS/Common7/Tools/vsdevcmd/core/dotnet.bat".into(),
            "C:/Program Files/Git/mingw64/libexec/git-core/git.exe".into(),
        ] {
            assert!(is_unrelated("python", Path::new(&path)), "{path}");
        }
    }

    #[test]
    fn reads_version_numbers_from_tool_output() {
        for (output, version) in [
            ("git version 2.46.2.windows.1", Some("2.46.2")),
            ("java version \"1.8.0_491\"", Some("1.8.0_491")),
            ("go version go1.23.3 windows/amd64", Some("1.23.3")),
            ("rustc 1.90.0 (58cf8f9c3 2026-10-13)", Some("1.90.0")),
            ("Version unavailable (timed out)", None),
        ] {
            assert_eq!(short_version(output).as_deref(), version);
        }
    }
}
