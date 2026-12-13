//! Shows a folder selected in the desktop's file manager.
use std::path::Path;

/// Menu and button text, named after the platform's file manager.
#[cfg(windows)]
pub const SHOW_LABEL: &str = "Show in Explorer";
#[cfg(target_os = "macos")]
pub const SHOW_LABEL: &str = "Show in Finder";
#[cfg(all(not(windows), not(target_os = "macos")))]
pub const SHOW_LABEL: &str = "Show in file manager";

/// Opens the folder containing `path` with `path` selected. Blocks on the
/// filesystem and, on Linux, on D-Bus, so call it from a background job.
pub fn show(path: &Path) -> Result<(), String> {
    path.symlink_metadata()
        .map_err(|e| format!("Could not show {}: {e}", path.display()))?;
    platform::show(path).map_err(|e| format!("Could not open the file manager: {e}"))
}

/// Starts a command and reaps it in the background. Exit codes are not
/// reported: Explorer returns 1 on success, and `xdg-open` may stay running.
fn launch(mut command: std::process::Command) -> std::io::Result<()> {
    let mut child = command.spawn()?;
    std::thread::spawn(move || child.wait());
    Ok(())
}

#[cfg(windows)]
mod platform {
    use std::{
        ffi::OsString,
        os::windows::{ffi::OsStringExt, process::CommandExt},
        path::Path,
    };

    pub fn show(path: &Path) -> std::io::Result<()> {
        let mut command = std::process::Command::new("explorer.exe");
        // Explorer parses its own command line and needs the quotes after the
        // comma, which normal argument quoting would not produce.
        command.raw_arg(select_argument(path));
        super::launch(command)
    }

    /// Windows file names cannot contain quotes. Explorer does not accept the
    /// `\\?\` prefix that canonical paths carry.
    pub(super) fn select_argument(path: &Path) -> OsString {
        use std::os::windows::ffi::OsStrExt;
        let wide: Vec<u16> = path.as_os_str().encode_wide().collect();
        let prefix = |text: &str| text.encode_utf16().collect::<Vec<_>>();
        let mut argument = OsString::from("/select,\"");
        if let Some(rest) = wide.strip_prefix(prefix(r"\\?\UNC\").as_slice()) {
            argument.push(r"\\");
            argument.push(OsString::from_wide(rest));
        } else {
            let rest = wide
                .strip_prefix(prefix(r"\\?\").as_slice())
                .unwrap_or(&wide);
            argument.push(OsString::from_wide(rest));
        }
        argument.push("\"");
        argument
    }
}

#[cfg(target_os = "macos")]
mod platform {
    pub fn show(path: &std::path::Path) -> std::io::Result<()> {
        let mut command = std::process::Command::new("open");
        command.arg("-R").arg(path);
        super::launch(command)
    }
}

#[cfg(all(not(windows), not(target_os = "macos")))]
mod platform {
    use std::{os::unix::ffi::OsStrExt, path::Path, process::Command, time::Duration};

    /// Asks the running file manager to select the folder, and falls back to
    /// opening its parent when the desktop has no `FileManager1` service.
    pub fn show(path: &Path) -> std::io::Result<()> {
        let mut select = Command::new("dbus-send");
        select.args([
            "--session",
            "--print-reply",
            "--dest=org.freedesktop.FileManager1",
            "/org/freedesktop/FileManager1",
            "org.freedesktop.FileManager1.ShowItems",
            &format!("array:string:{}", file_uri(path)),
            "string:",
        ]);
        let limits = crate::command::Limits {
            timeout: Duration::from_secs(5),
            output_bytes: 64 * 1024,
        };
        if crate::command::capture(select, limits).is_ok_and(|output| output.status.success()) {
            return Ok(());
        }
        let mut open = Command::new("xdg-open");
        open.arg(path.parent().unwrap_or(path));
        super::launch(open)
    }

    /// Escapes everything but unreserved characters and separators. That
    /// includes commas, which `dbus-send` would treat as array separators.
    pub(super) fn file_uri(path: &Path) -> String {
        let mut uri = String::from("file://");
        for &byte in path.as_os_str().as_bytes() {
            if byte.is_ascii_alphanumeric() || b"/-._~".contains(&byte) {
                uri.push(char::from(byte));
            } else {
                uri.push_str(&format!("%{byte:02X}"));
            }
        }
        uri
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_folder_is_reported_without_opening_anything() {
        let missing = std::env::temp_dir().join(format!("vijideck-missing-{}", std::process::id()));
        assert!(show(&missing).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn explorer_argument_is_quoted_without_the_verbatim_prefix() {
        for (path, expected) in [
            (r"\\?\C:\My, code\target", r#"/select,"C:\My, code\target""#),
            (r"\\?\UNC\nas\code\bin", r#"/select,"\\nas\code\bin""#),
            (r"D:\code\obj", r#"/select,"D:\code\obj""#),
        ] {
            assert_eq!(platform::select_argument(Path::new(path)), expected);
        }
    }

    #[cfg(all(not(windows), not(target_os = "macos")))]
    #[test]
    fn file_uri_escapes_spaces_commas_and_unicode() {
        assert_eq!(
            platform::file_uri(Path::new("/home/a b/x,y/é")),
            "file:///home/a%20b/x%2Cy/%C3%A9"
        );
    }
}
