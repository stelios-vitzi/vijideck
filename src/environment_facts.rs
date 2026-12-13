//! Facts read from files around an executable. Nothing here runs the executable,
//! so it is safe for files in locations that VijiDeck does not trust.
use std::path::Path;

/// Extra details of an installation, besides its version.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Facts {
    /// .NET SDK versions, newest first.
    pub sdks: Vec<String>,
    /// .NET runtime versions, newest first.
    pub runtimes: Vec<String>,
    /// A Python virtual environment, which belongs to one project.
    pub virtual_env: bool,
}

/// Reads details of a catalog tool found at `path`.
pub fn facts(tool: &str, path: &Path) -> Facts {
    let mut facts = Facts::default();
    // Links such as /usr/bin/dotnet point into the real installation.
    let real = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
    match tool {
        ".NET" => {
            if let Some(root) = real.parent() {
                facts.sdks = version_folders(&root.join("sdk"));
                facts.runtimes = version_folders(&root.join("shared/Microsoft.NETCore.App"));
            }
        }
        "Python" | "Python 3" | "pip" | "pip3" => {
            facts.virtual_env = path
                .parent()
                .and_then(Path::parent)
                .is_some_and(|root| root.join("pyvenv.cfg").is_file());
        }
        _ => {}
    }
    facts
}

/// Reads the version recorded next to or inside the executable.
pub fn recorded_version(tool: &str, path: &Path) -> Option<String> {
    let dir = path.parent()?;
    match tool {
        "npm" | "npx" | "pnpm" | "Yarn" => {
            let package = match tool {
                "npx" => "npm".to_owned(),
                tool => tool.to_lowercase(),
            };
            let file = dir.join("node_modules").join(package).join("package.json");
            let json: serde_json::Value = serde_json::from_str(&small_file(&file)?).ok()?;
            Some(json.get("version")?.as_str()?.to_owned())
        }
        "Java" | "Java compiler" => small_file(&dir.parent()?.join("release"))
            .and_then(|text| {
                text.lines().find_map(|line| {
                    let value = line.strip_prefix("JAVA_VERSION=")?;
                    Some(value.trim().trim_matches('"').to_owned())
                })
            })
            .or_else(|| file_version(path)),
        // The launcher's own version is not the version of the SDK it starts.
        ".NET" => {
            let facts = facts(tool, path);
            facts.sdks.into_iter().chain(facts.runtimes).next()
        }
        "Python" | "Python 3" => file_version(path).or_else(|| {
            let text = small_file(&dir.parent()?.join("pyvenv.cfg"))?;
            text.lines().find_map(|line| {
                let (key, value) = line.split_once('=')?;
                matches!(key.trim(), "version" | "version_info").then(|| value.trim().to_owned())
            })
        }),
        _ => file_version(path),
    }
}

fn small_file(path: &Path) -> Option<String> {
    let metadata = std::fs::metadata(path).ok()?;
    (metadata.is_file() && metadata.len() <= 1024 * 1024)
        .then(|| std::fs::read_to_string(path).ok())?
}

/// Names of subfolders that are versions, newest first.
fn version_folders(dir: &Path) -> Vec<String> {
    let mut versions: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.path().is_dir())
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| name.starts_with(|c: char| c.is_ascii_digit()) && name.contains('.'))
        .collect();
    versions.sort_by_key(|version| std::cmp::Reverse(sort_key(version)));
    versions
}

/// Orders versions by their numbers, so that 3.9 comes before 3.13.
pub fn sort_key(version: &str) -> Vec<u32> {
    version
        .split(|c: char| !c.is_ascii_digit())
        .filter_map(|part| part.parse().ok())
        .collect()
}

#[cfg(not(windows))]
fn file_version(_path: &Path) -> Option<String> {
    None
}

/// The product version in the file's version resource.
#[cfg(windows)]
fn file_version(path: &Path) -> Option<String> {
    use std::{ffi::c_void, os::windows::ffi::OsStrExt, ptr::null_mut};
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
    };
    let file: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: `file` is NUL-terminated and outlives both calls, and `data` has the
    // size passed to the second one.
    let data = unsafe {
        let size = GetFileVersionInfoSizeW(file.as_ptr(), null_mut());
        if size == 0 {
            return None;
        }
        let mut data = vec![0u8; size as usize];
        if GetFileVersionInfoW(file.as_ptr(), 0, size, data.as_mut_ptr().cast()) == 0 {
            return None;
        }
        data
    };
    let query = |name: &str, unit: usize| -> Option<Vec<u16>> {
        let name: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
        let mut value: *mut c_void = null_mut();
        let mut length = 0u32;
        // SAFETY: `data` holds a version resource and `name` is NUL-terminated.
        let found =
            unsafe { VerQueryValueW(data.as_ptr().cast(), name.as_ptr(), &mut value, &mut length) };
        if found == 0 || value.is_null() {
            return None;
        }
        let units = length as usize / unit;
        let start = (value as usize).checked_sub(data.as_ptr() as usize)?;
        let bytes = data.get(start..start.checked_add(units * 2)?)?;
        Some(
            bytes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| u16::from_le_bytes(*pair))
                .collect(),
        )
    };
    // Translations are measured in bytes, strings in characters.
    let translation = query(r"\VarFileInfo\Translation", 2)?;
    let (language, page) = (translation.first()?, translation.get(1)?);
    let name = format!(r"\StringFileInfo\{language:04x}{page:04x}\ProductVersion");
    let text = String::from_utf16_lossy(&query(&name, 1)?);
    let text = text.trim_matches(|c: char| c == '\0' || c.is_whitespace());
    (!text.is_empty()).then(|| text.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_versions_and_facts_from_neighbouring_files() {
        let root = std::env::temp_dir().join(format!("vijideck-facts-{}", std::process::id()));
        let write = |file: &str, text: &str| {
            let file = root.join(file);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, text).unwrap();
        };
        write("node/npm.cmd", "");
        write(
            "node/node_modules/npm/package.json",
            r#"{"version": "11.2.0"}"#,
        );
        write("jdk/bin/java", "");
        write(
            "jdk/release",
            "IMPLEMENTOR=\"X\"\nJAVA_VERSION=\"17.0.6\"\n",
        );
        write("dotnet/dotnet", "");
        for version in ["9.0.203", "10.0.201"] {
            write(&format!("dotnet/sdk/{version}/dotnet.dll"), "");
        }
        write("dotnet/shared/Microsoft.NETCore.App/8.0.22/x.dll", "");
        write("project/.venv/pyvenv.cfg", "version = 3.12.1");
        write("project/.venv/Scripts/python.exe", "");

        let version = |tool, file: &str| recorded_version(tool, &root.join(file));
        assert_eq!(version("npm", "node/npm.cmd").unwrap(), "11.2.0");
        assert_eq!(version("npx", "node/npm.cmd").unwrap(), "11.2.0");
        assert_eq!(version("Java", "jdk/bin/java").unwrap(), "17.0.6");
        assert_eq!(version(".NET", "dotnet/dotnet").unwrap(), "10.0.201");
        assert_eq!(
            version("Python", "project/.venv/Scripts/python.exe").unwrap(),
            "3.12.1"
        );
        let dotnet = facts(".NET", &root.join("dotnet/dotnet"));
        assert_eq!(dotnet.sdks, ["10.0.201", "9.0.203"]);
        assert_eq!(dotnet.runtimes, ["8.0.22"]);
        assert!(facts("Python", &root.join("project/.venv/Scripts/python.exe")).virtual_env);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn reads_the_version_resource_of_a_system_file() {
        let system = std::env::var_os("SystemRoot").unwrap();
        let file = Path::new(&system).join("System32").join("cmd.exe");
        assert!(file_version(&file).unwrap().starts_with("10."));
    }
}
