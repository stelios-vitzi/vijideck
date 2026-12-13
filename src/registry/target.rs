//! Decides whether the file that a registry entry names is really gone. Anything that
//! cannot be told for sure counts as still there.
use std::{io::ErrorKind, path::Path};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    File,
    Folder,
    Gone,
    /// Relative, on another kind of drive, part of Windows, or not readable.
    Unknown,
}

pub fn state(path: &str) -> State {
    let path = expand(path.trim());
    let path = path.trim_matches('"');
    if !local(path) || in_windows(path) {
        return State::Unknown;
    }
    match probe(path) {
        // 32-bit programs see the other folder under the same name.
        State::Gone => match other_program_files(path).map(|other| probe(&other)) {
            Some(State::Gone) | None => State::Gone,
            Some(state) => state,
        },
        state => state,
    }
}

/// The program a command starts, when that file is gone.
pub fn missing_program(command: &str) -> Option<String> {
    let command = expand(command.trim());
    if let Some(rest) = command.strip_prefix('"') {
        let program = rest.split('"').next()?;
        return gone_as_program(program).then(|| program.to_owned());
    }
    // Windows tries every space of an unquoted path, so one program that exists at
    // any of them means the command may still work.
    let mut missing = None;
    let ends = command.match_indices(' ').map(|(index, _)| index);
    for end in ends.chain([command.len()]) {
        let program = &command[..end];
        let named = [".exe", ".com", ".bat", ".cmd", ".scr"]
            .iter()
            .any(|extension| program.to_ascii_lowercase().ends_with(extension));
        if state(program) == State::File || state(&format!("{program}.exe")) == State::File {
            return None;
        }
        if named && missing.is_none() {
            missing = Some(program);
        }
    }
    missing
        .filter(|program| state(program) == State::Gone)
        .map(str::to_owned)
}

/// Windows also tries the name with `.exe` added.
fn gone_as_program(program: &str) -> bool {
    state(program) == State::Gone && state(&format!("{program}.exe")) == State::Gone
}

/// `C:\…` on a built-in drive that is present now.
fn local(path: &str) -> bool {
    use windows_sys::Win32::{
        Storage::FileSystem::GetDriveTypeW, System::WindowsProgramming::DRIVE_FIXED,
    };
    let bytes = path.as_bytes();
    let absolute =
        bytes.len() > 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'\\';
    if !absolute || path[3..].contains([':', '*', '?', '"', '<', '>', '|', '%', '/']) {
        return false;
    }
    let root = super::native::wide(&path[..3]);
    // SAFETY: The root is NUL-terminated and outlives the call.
    unsafe { GetDriveTypeW(root.as_ptr()) == DRIVE_FIXED }
}

/// Windows registers files of features that are not installed, and needs the entries
/// once they are.
fn in_windows(path: &str) -> bool {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    strip_folder(path, &root).is_some()
}

fn other_program_files(path: &str) -> Option<String> {
    let native = std::env::var("ProgramFiles").ok()?;
    let x86 = std::env::var("ProgramFiles(x86)").ok()?;
    [(&native, &x86), (&x86, &native)]
        .into_iter()
        .find_map(|(from, to)| Some(format!(r"{to}\{}", strip_folder(path, from)?)))
}

fn strip_folder<'a>(path: &'a str, folder: &str) -> Option<&'a str> {
    let start = path.get(..folder.len())?;
    let rest = path[folder.len()..].strip_prefix('\\')?;
    start.eq_ignore_ascii_case(folder).then_some(rest)
}

fn probe(path: &str) -> State {
    let path = Path::new(path);
    match path.metadata() {
        Ok(data) if data.is_dir() => return State::Folder,
        Ok(_) => return State::File,
        Err(error) if error.kind() != ErrorKind::NotFound => return State::Unknown,
        Err(_) => {}
    }
    // "Not found" is also what a link to an unplugged drive reports, so every folder
    // up to the first existing one must really be missing.
    for ancestor in path.ancestors() {
        match ancestor.metadata() {
            Ok(_) => return State::Gone,
            Err(error) if error.kind() != ErrorKind::NotFound => return State::Unknown,
            Err(_) if ancestor.symlink_metadata().is_ok() => return State::Unknown,
            Err(_) => {}
        }
    }
    State::Unknown
}

/// Replaces `%NAME%` like Windows does; unknown names stay as they are.
fn expand(text: &str) -> String {
    let mut result = String::new();
    let mut rest = text;
    while let Some(start) = rest.find('%') {
        let Some(length) = rest[start + 1..].find('%') else {
            break;
        };
        let end = start + 1 + length;
        let name = &rest[start + 1..end];
        match std::env::var(name).ok().filter(|_| !name.is_empty()) {
            Some(value) => {
                result.push_str(&rest[..start]);
                result.push_str(&value);
                rest = &rest[end + 1..];
            }
            None => {
                result.push_str(&rest[..end]);
                rest = &rest[end..];
            }
        }
    }
    result + rest
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Folder(std::path::PathBuf);
    impl Folder {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!("vijideck {name} {}", std::process::id()));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
        fn path(&self, name: &str) -> String {
            self.0.join(name).to_str().unwrap().to_owned()
        }
    }
    impl Drop for Folder {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).ok();
        }
    }

    #[test]
    fn only_certain_absence_counts_as_gone() {
        let folder = Folder::new("state");
        std::fs::write(folder.path("here.exe"), "").unwrap();
        assert_eq!(state(&folder.path("here.exe")), State::File);
        assert_eq!(state(&folder.path("")), State::Folder);
        assert_eq!(state(&folder.path("gone.exe")), State::Gone);
        assert_eq!(state(&folder.path(r"no\such\gone.exe")), State::Gone);
        let windows = std::env::var("SystemRoot").unwrap() + r"\vijideck-missing.dll";
        for unknown in [
            "",
            "gone.exe",
            "C:",
            r"\\server\share\gone.exe",
            r"\\?\C:\vijideck-missing.exe",
            r"%VIJIDECK_UNSET%\gone.exe",
            &windows,
        ] {
            assert_eq!(state(unknown), State::Unknown, "{unknown}");
        }
    }

    #[test]
    fn a_link_to_a_missing_place_is_not_gone() {
        let folder = Folder::new("link");
        std::fs::create_dir(folder.path("target")).unwrap();
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([folder.path("link"), folder.path("target")])
            .output()
            .unwrap();
        assert!(made.status.success());
        assert_eq!(state(&folder.path(r"link\gone.exe")), State::Gone);
        std::fs::remove_dir(folder.path("target")).unwrap();
        assert_eq!(state(&folder.path(r"link\gone.exe")), State::Unknown);
    }

    #[test]
    fn finds_the_program_of_a_command() {
        let folder = Folder::new("command");
        std::fs::write(folder.path("my app.exe"), "").unwrap();
        let (here, gone) = (folder.path("my app.exe"), folder.path("old app.exe"));
        let bare = folder.path("my app");
        for works in [
            format!(r#""{here}" /x"#),
            format!("{here} /x"),
            format!(r#""{bare}" /x"#),
            format!("{bare} /x"),
            format!(r#"rundll32.exe "{gone}",Run"#),
            "MsiExec.exe /X{0}".into(),
            String::new(),
        ] {
            assert_eq!(missing_program(&works), None, "{works}");
        }
        for broken in [format!(r#""{gone}" /x"#), format!("{gone} /x C:\\y.exe")] {
            assert_eq!(missing_program(&broken), Some(gone.clone()), "{broken}");
        }
    }

    #[test]
    fn expands_known_variables_only() {
        let root = std::env::var("SystemRoot").unwrap();
        assert_eq!(expand(r"%SystemRoot%\a"), format!(r"{root}\a"));
        for text in ["100%", "%VIJIDECK_UNSET%", "%%", "a%b"] {
            assert_eq!(expand(text), text);
        }
    }
}
