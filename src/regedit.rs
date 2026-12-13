//! Reading and changing any registry key, as Windows' own editor does.
//!
//! Every change first checks that the registry still holds what the user saw, and
//! returns the change that undoes it. Deleted keys are also saved to a `.reg` file.
use crate::{
    command::{self, Limits},
    elevation::{self, Failure},
    registry::{
        from_hex,
        native::{Key, Value, wide},
        to_hex, writable,
    },
};
use std::{
    fmt,
    fs::{self, File},
    io::{BufWriter, Write},
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};
use windows_sys::Win32::{
    Foundation::{ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_KEY_DELETED},
    Storage::FileSystem::DELETE,
    System::Registry::{
        HKEY, HKEY_CLASSES_ROOT, HKEY_CURRENT_CONFIG, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE,
        HKEY_USERS, KEY_CREATE_SUB_KEY, KEY_READ, KEY_SET_VALUE, KEY_WRITE, REG_LINK,
    },
};

pub mod data;
pub mod search;

const WINDOW_ARGUMENT: &str = "--open-registry";
const HEADER: &str = "\u{feff}Windows Registry Editor Version 5.00\r\n";
const KEY_NAME_LIMIT: usize = 255;
const VALUE_NAME_LIMIT: usize = 16_383;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Root {
    Classes,
    User,
    Machine,
    Users,
    Config,
}

impl Root {
    pub const ALL: [Self; 5] = [
        Self::Classes,
        Self::User,
        Self::Machine,
        Self::Users,
        Self::Config,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Classes => "HKEY_CLASSES_ROOT",
            Self::User => "HKEY_CURRENT_USER",
            Self::Machine => "HKEY_LOCAL_MACHINE",
            Self::Users => "HKEY_USERS",
            Self::Config => "HKEY_CURRENT_CONFIG",
        }
    }

    fn short(self) -> &'static str {
        match self {
            Self::Classes => "HKCR",
            Self::User => "HKCU",
            Self::Machine => "HKLM",
            Self::Users => "HKU",
            Self::Config => "HKCC",
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            Self::Classes => "File types and components",
            Self::User => "Settings of the current user",
            Self::Machine => "Settings of this computer",
            Self::Users => "Settings of all signed-in users",
            Self::Config => "The current hardware profile",
        }
    }

    fn handle(self) -> HKEY {
        match self {
            Self::Classes => HKEY_CLASSES_ROOT,
            Self::User => HKEY_CURRENT_USER,
            Self::Machine => HKEY_LOCAL_MACHINE,
            Self::Users => HKEY_USERS,
            Self::Config => HKEY_CURRENT_CONFIG,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Location {
    pub root: Root,
    /// Empty for the root itself.
    pub path: String,
}

impl From<Root> for Location {
    fn from(root: Root) -> Self {
        let path = String::new();
        Self { root, path }
    }
}

impl fmt::Display for Location {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.root.name())?;
        if !self.path.is_empty() {
            write!(f, r"\{}", self.path)?;
        }
        Ok(())
    }
}

impl Location {
    /// Reads full and short root names, with the prefixes of `regedit` and PowerShell.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim().trim_matches('"');
        let mut parts = text.split('\\').filter(|part| !part.is_empty());
        let mut first = parts.next()?;
        if first.eq_ignore_ascii_case("Computer") {
            first = parts.next()?;
        }
        let first = first.trim_end_matches(':');
        let root = Root::ALL.into_iter().find(|root| {
            first.eq_ignore_ascii_case(root.name()) || first.eq_ignore_ascii_case(root.short())
        })?;
        let path = parts.collect::<Vec<_>>().join(r"\");
        (!path.contains('\0')).then_some(Self { root, path })
    }

    pub fn child(&self, name: &str) -> Self {
        let path = if self.path.is_empty() {
            name.into()
        } else {
            format!(r"{}\{name}", self.path)
        };
        Self {
            root: self.root,
            path,
        }
    }

    pub fn parent(&self) -> Option<Self> {
        if self.path.is_empty() {
            return None;
        }
        let path = self.path.rsplit_once('\\').map_or("", |(parent, _)| parent);
        Some(Self {
            root: self.root,
            path: path.into(),
        })
    }

    pub fn name(&self) -> &str {
        if self.path.is_empty() {
            return self.root.name();
        }
        self.path.rsplit('\\').next().unwrap_or(&self.path)
    }

    /// Roots, and the hives below some of them, belong to Windows.
    pub fn is_fixed(&self) -> bool {
        self.path.is_empty()
            || matches!(self.root, Root::Machine | Root::Users) && !self.path.contains('\\')
    }

    /// `HKEY_CLASSES_ROOT` merges two other places, with the user's own one on top.
    /// Deleting and restoring must work on the place that really holds the key.
    fn actual(&self) -> Self {
        if self.root != Root::Classes || self.path.is_empty() {
            return self.clone();
        }
        [Root::User, Root::Machine]
            .map(|root| Self {
                root,
                path: format!(r"SOFTWARE\Classes\{}", self.path),
            })
            .into_iter()
            .find(|place| !place.is_missing())
            .unwrap_or_else(|| self.clone())
    }

    fn open(&self, access: u32) -> Result<Key, u32> {
        Key::open_at(self.root.handle(), &self.path, access, true)
    }

    fn is_missing(&self) -> bool {
        matches!(
            self.open(KEY_READ),
            Err(ERROR_FILE_NOT_FOUND | ERROR_KEY_DELETED)
        )
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Child {
    pub name: String,
    pub has_children: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Contents {
    /// In name order, which puts the default value first.
    pub values: Vec<Value>,
    pub writable: bool,
}

pub type Children = Result<Vec<Child>, String>;

pub fn children(location: &Location) -> Children {
    let key = location.open(KEY_READ).map_err(describe)?;
    let mut names = key.subkeys().map_err(describe)?;
    names.sort_by_cached_key(|name| name.to_lowercase());
    Ok(names
        .into_iter()
        .map(|name| Child {
            has_children: location
                .child(&name)
                .open(KEY_READ)
                .is_ok_and(|key| key.has_subkeys()),
            name,
        })
        .collect())
}

pub fn contents(location: &Location) -> Result<Contents, String> {
    let key = location.open(KEY_READ).map_err(describe)?;
    let mut values = key.values().map_err(describe)?;
    values.sort_by_cached_key(|value| value.name.to_lowercase());
    let writable = location.open(KEY_SET_VALUE | KEY_CREATE_SUB_KEY).is_ok();
    Ok(Contents { values, writable })
}

/// What the tree needs to show one key.
pub struct Reveal {
    /// The key and everything above it, from the root down.
    pub levels: Vec<(Location, Children)>,
    /// With the spelling that the registry uses.
    pub key: Location,
    pub contents: Result<Contents, String>,
    /// The wanted key does not exist, so `key` is the nearest one above it.
    pub missing: bool,
}

pub fn reveal(target: &Location) -> Reveal {
    let mut key = Location::from(target.root);
    let mut levels = vec![(key.clone(), children(&key))];
    let mut missing = false;
    for part in target.path.split('\\').filter(|part| !part.is_empty()) {
        let listed = levels.last().and_then(|(_, children)| {
            let mut children = children.iter().flatten();
            children.find(|child| child.name.to_lowercase() == part.to_lowercase())
        });
        let next = key.child(listed.map_or(part, |child| &child.name));
        if next.is_missing() {
            missing = true;
            break;
        }
        levels.push((next.clone(), children(&next)));
        key = next;
    }
    Reveal {
        levels,
        contents: contents(&key),
        key,
        missing,
    }
}

/// A key with everything in it.
#[derive(Clone, Debug, PartialEq)]
pub struct Tree {
    values: Vec<Value>,
    subkeys: Vec<(String, Tree)>,
}

impl Tree {
    /// Fails unless everything can be read, deleted, and written again.
    fn read(location: &Location) -> Result<Self, String> {
        let problem = |text: &str| format!("{location}: {text}");
        let access = KEY_READ | KEY_SET_VALUE | KEY_CREATE_SUB_KEY | DELETE;
        let key = Key::open_at(location.root.handle(), &location.path, access, false);
        let read = key.and_then(|key| Ok((key.values()?, key.subkeys()?)));
        let (values, names) = read.map_err(|error| problem(&describe(error)))?;
        if values.iter().any(|value| value.kind == REG_LINK) {
            return Err(problem("This is a link to another key."));
        }
        let mut all = names.iter().chain(values.iter().map(|value| &value.name));
        if !all.all(|name| writable(name).is_ok()) {
            return Err(problem("It contains a name that cannot be saved."));
        }
        let subkeys = names
            .into_iter()
            .map(|name| Self::read(&location.child(&name)).map(|tree| (name, tree)))
            .collect::<Result<_, _>>()?;
        Ok(Self { values, subkeys })
    }

    fn write(&self, parent: &Key, name: &str) -> Result<(), u32> {
        let (key, _) = parent.create(name, KEY_WRITE)?;
        for value in &self.values {
            key.set(value)?;
        }
        for (name, tree) in &self.subkeys {
            tree.write(&key, name)?;
        }
        Ok(())
    }

    fn export(&self, location: &Location, out: &mut impl Write) -> std::io::Result<()> {
        write_section(location, &self.values, out)?;
        for (name, tree) in &self.subkeys {
            tree.export(&location.child(name), out)?;
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    CreateKey {
        parent: Location,
        name: String,
    },
    RenameKey {
        key: Location,
        name: String,
    },
    DeleteKey(Location),
    /// Brings back a deleted key.
    RestoreKey {
        key: Location,
        tree: Tree,
    },
    /// Creates the value when there is nothing `before`.
    SetValue {
        key: Location,
        before: Option<Value>,
        after: Value,
    },
    RenameValue {
        key: Location,
        value: Value,
        name: String,
    },
    DeleteValue {
        key: Location,
        value: Value,
    },
}

#[derive(Debug)]
pub struct Done {
    pub text: String,
    pub undo: Option<Change>,
    /// What to show afterwards.
    pub key: Location,
    pub value: Option<String>,
}

pub fn apply(change: Change) -> Result<Done, String> {
    let folder = crate::storage::data_dir()
        .map(|folder| folder.join("registry-edits"))
        .ok_or("The folder for backups is unavailable.")?;
    apply_in(&folder, change)
}

/// `folder` receives the backups of deleted keys.
fn apply_in(folder: &Path, change: Change) -> Result<Done, String> {
    match change {
        Change::CreateKey { parent, name } => create_key(parent, name),
        Change::RenameKey { key, name } => rename_key(key, name),
        Change::DeleteKey(key) => delete_key(folder, key),
        Change::RestoreKey { key, tree } => restore_key(key, &tree),
        Change::SetValue { key, before, after } => set_value(key, before, after),
        Change::RenameValue { key, value, name } => rename_value(key, value, name),
        Change::DeleteValue { key, value } => delete_value(key, value),
    }
}

fn create_key(parent: Location, name: String) -> Result<Done, String> {
    check_key_name(&name)?;
    let (_, new) = parent
        .open(KEY_CREATE_SUB_KEY)
        .and_then(|key| key.create(&name, 0))
        .map_err(describe)?;
    if !new {
        return Err(format!("A key named {name} already exists here."));
    }
    Ok(Done {
        text: format!("Created the key {name}."),
        undo: None,
        key: parent.child(&name),
        value: None,
    })
}

fn rename_key(key: Location, name: String) -> Result<Done, String> {
    check_key_name(&name)?;
    let parent = changeable_parent(&key)?;
    let old = key.name().to_owned();
    let target = parent.child(&name);
    if old.to_lowercase() != name.to_lowercase() && !target.is_missing() {
        return Err(format!("A key named {name} already exists here."));
    }
    changeable_parent(&key.actual())?
        .open(KEY_READ | KEY_WRITE)
        .and_then(|parent| parent.rename_subkey(&old, &name))
        .map_err(describe)?;
    Ok(Done {
        text: format!("Renamed {old} to {name}."),
        undo: Some(Change::RenameKey {
            key: target.clone(),
            name: old,
        }),
        key: target,
        value: None,
    })
}

fn delete_key(folder: &Path, key: Location) -> Result<Done, String> {
    let nothing = |error: String| format!("Nothing was deleted. {error}");
    let shown = changeable_parent(&key)?;
    let key = key.actual();
    let parent = changeable_parent(&key)?;
    let tree = Tree::read(&key).map_err(nothing)?;
    let open = parent
        .open(KEY_READ | KEY_WRITE)
        .map_err(|error| nothing(describe(error)))?;
    let file = back_up(folder, &key, &tree)
        .map_err(|error| nothing(format!("The backup could not be saved: {error}")))?;
    if let Err(error) = open.delete_subkey(key.name()) {
        // Windows may have stopped half way.
        let error = describe(error);
        return Err(match tree.write(&open, key.name()) {
            Ok(()) => nothing(error),
            Err(_) => format!(
                "Only a part was deleted. {error} The backup is {}",
                file.display()
            ),
        });
    }
    Ok(Done {
        text: format!("Deleted the key {}. A backup was saved.", key.name()),
        undo: Some(Change::RestoreKey { key, tree }),
        key: shown,
        value: None,
    })
}

fn restore_key(key: Location, tree: &Tree) -> Result<Done, String> {
    let parent = changeable_parent(&key)?;
    if !key.is_missing() {
        return Err(format!("A key named {} exists again.", key.name()));
    }
    parent
        .open(KEY_READ | KEY_WRITE)
        .and_then(|parent| tree.write(&parent, key.name()))
        .map_err(describe)?;
    Ok(Done {
        text: format!("Brought back the key {}.", key.name()),
        undo: None,
        key,
        value: None,
    })
}

fn set_value(key: Location, before: Option<Value>, after: Value) -> Result<Done, String> {
    check_value_name(&after.name)?;
    let name = after.name.clone();
    let open = key.open(KEY_READ | KEY_SET_VALUE).map_err(describe)?;
    let current = open.value(&name);
    if before.is_none() && current.is_ok() {
        return Err(format!("A value named {} already exists.", title(&name)));
    }
    expect(current, before.as_ref())?;
    open.set(&after).map_err(describe)?;
    let (verb, undo) = match before {
        Some(before) => (
            "Changed",
            Change::SetValue {
                key: key.clone(),
                before: Some(after),
                after: before,
            },
        ),
        None => (
            "Created",
            Change::DeleteValue {
                key: key.clone(),
                value: after,
            },
        ),
    };
    Ok(Done {
        text: format!("{verb} {}.", title(&name)),
        undo: Some(undo),
        key,
        value: Some(name),
    })
}

fn rename_value(key: Location, value: Value, name: String) -> Result<Done, String> {
    check_value_name(&value.name)?;
    check_value_name(&name)?;
    if value.name.is_empty() || name.is_empty() {
        return Err("Enter a name.".into());
    }
    let open = key.open(KEY_READ | KEY_SET_VALUE).map_err(describe)?;
    expect(open.value(&value.name), Some(&value))?;
    let renamed = Value {
        name: name.clone(),
        ..value.clone()
    };
    if value.name.to_lowercase() == name.to_lowercase() {
        // Both are the same name to the registry.
        open.delete_value(&value.name).map_err(describe)?;
        if let Err(error) = open.set(&renamed) {
            open.set(&value).map_err(describe)?;
            return Err(describe(error));
        }
    } else {
        if open.value(&name) != Err(ERROR_FILE_NOT_FOUND) {
            return Err(format!("A value named {name} already exists."));
        }
        open.set(&renamed).map_err(describe)?;
        open.delete_value(&value.name).map_err(describe)?;
    }
    Ok(Done {
        text: format!("Renamed {} to {name}.", value.name),
        undo: Some(Change::RenameValue {
            key: key.clone(),
            value: renamed,
            name: value.name,
        }),
        key,
        value: Some(name),
    })
}

fn delete_value(key: Location, value: Value) -> Result<Done, String> {
    check_value_name(&value.name)?;
    let open = key.open(KEY_READ | KEY_SET_VALUE).map_err(describe)?;
    expect(open.value(&value.name), Some(&value))?;
    open.delete_value(&value.name).map_err(describe)?;
    Ok(Done {
        text: format!("Deleted {}.", title(&value.name)),
        undo: Some(Change::SetValue {
            key: key.clone(),
            before: None,
            after: value,
        }),
        key,
        value: None,
    })
}

fn changeable_parent(key: &Location) -> Result<Location, String> {
    key.parent()
        .filter(|_| !key.is_fixed())
        .ok_or_else(|| "Windows needs this key, so it cannot be changed.".into())
}

/// Refuses to touch a value that is not what the user saw.
fn expect(current: Result<Value, u32>, seen: Option<&Value>) -> Result<(), String> {
    let same = match (&current, seen) {
        (Ok(current), Some(seen)) => current.kind == seen.kind && current.data == seen.data,
        (Err(ERROR_FILE_NOT_FOUND), seen) => seen.is_none(),
        (Err(error), _) => return Err(describe(*error)),
        (Ok(_), None) => false,
    };
    same.then_some(()).ok_or_else(|| {
        "Another program changed this value, so it was left alone. Refresh to see it.".into()
    })
}

/// Windows would cut a name at a NUL and use another key or value.
fn check_key_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        Err("Enter a name.".into())
    } else if name.contains('\\') {
        Err(r"A key name cannot contain \.".into())
    } else if writable(name).is_err() {
        Err("The name contains a character that cannot be used.".into())
    } else if name.encode_utf16().count() > KEY_NAME_LIMIT {
        Err(format!(
            "A key name can have up to {KEY_NAME_LIMIT} characters."
        ))
    } else {
        Ok(())
    }
}

fn check_value_name(name: &str) -> Result<(), String> {
    if writable(name).is_err() {
        Err("The name contains a character that cannot be used.".into())
    } else if name.encode_utf16().count() > VALUE_NAME_LIMIT {
        Err("The name is too long.".into())
    } else {
        Ok(())
    }
}

/// How a value name is shown.
pub fn title(name: &str) -> &str {
    if name.is_empty() { "(Default)" } else { name }
}

fn describe(error: u32) -> String {
    match error {
        ERROR_ACCESS_DENIED => "Windows does not allow this with your permissions.".into(),
        ERROR_FILE_NOT_FOUND | ERROR_KEY_DELETED => "It no longer exists.".into(),
        error => std::io::Error::from_raw_os_error(error as i32).to_string(),
    }
}

/// Writes text as UTF-16, which `.reg` files use.
fn write_text(text: &str, out: &mut impl Write) -> std::io::Result<()> {
    let bytes: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
    out.write_all(&bytes)
}

fn write_section(
    location: &Location,
    values: &[Value],
    out: &mut impl Write,
) -> std::io::Result<()> {
    let mut text = format!("\r\n[{location}]\r\n");
    text.extend(values.iter().filter_map(data::reg_line));
    write_text(&text, out)
}

fn back_up(folder: &Path, key: &Location, tree: &Tree) -> std::io::Result<PathBuf> {
    fs::create_dir_all(folder)?;
    let name = chrono::Local::now().format("%Y-%m-%d %H.%M.%S%.3f.reg");
    let path = folder.join(name.to_string());
    let mut out = BufWriter::new(File::create_new(&path)?);
    write_text(HEADER, &mut out)?;
    tree.export(key, &mut out)?;
    out.into_inner()?.sync_all()?;
    Ok(path)
}

/// Saves a key with everything in it. Returns how many keys and values were left out.
pub fn export(location: &Location, file: &Path) -> Result<usize, String> {
    location.open(KEY_READ).map_err(describe)?;
    let save = || {
        let mut out = BufWriter::new(File::create(file)?);
        write_text(HEADER, &mut out)?;
        let skipped = export_keys(location, true, &mut out)?;
        out.flush()?;
        Ok(skipped)
    };
    save().map_err(|error: std::io::Error| format!("The file could not be saved: {error}"))
}

fn export_keys(location: &Location, start: bool, out: &mut impl Write) -> std::io::Result<usize> {
    let key = Key::open_at(location.root.handle(), &location.path, KEY_READ, start);
    let read = key.and_then(|key| Ok((key.values()?, key.subkeys()?)));
    let Ok((values, subkeys)) = read else {
        return Ok(1);
    };
    if writable(location.name()).is_err() {
        return Ok(1);
    }
    // Links lead to keys that have their own place in the registry.
    if values.iter().any(|value| value.kind == REG_LINK) {
        return Ok(0);
    }
    write_section(location, &values, out)?;
    let broken = values.iter().filter(|value| writable(&value.name).is_err());
    let mut skipped = broken.count();
    for subkey in subkeys {
        skipped += export_keys(&location.child(&subkey), false, out)?;
    }
    Ok(skipped)
}

/// Merges a `.reg` file that the user chose into the registry.
pub fn import(file: &Path) -> Result<(), String> {
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    let mut command = Command::new(Path::new(&root).join(r"System32\reg.exe"));
    command.arg("import").arg(file);
    let limits = Limits {
        timeout: Duration::from_secs(300),
        output_bytes: 64 * 1024,
    };
    match command::capture(command, limits) {
        Ok(output) if output.status.success() => Ok(()),
        _ => Err(
            "Windows could not import everything in this file. Some entries may need \
             administrator permission, or it is not a registry file."
                .into(),
        ),
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Pick {
    Open,
    Save,
}

/// Asks for a `.reg` file. Blocks until the user chooses; `None` when they cancel.
pub fn pick_file(pick: Pick, name: &str) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::UI::Controls::Dialogs::{
        GetOpenFileNameW, GetSaveFileNameW, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_HIDEREADONLY,
        OFN_NOCHANGEDIR, OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST, OPENFILENAMEW,
    };
    // Characters that file names cannot hold.
    let name = name.replace(['<', '>', ':', '"', '/', '\\', '|', '?', '*'], "_");
    let mut file = vec![0_u16; 32 * 1024];
    for (slot, unit) in file.iter_mut().zip(name.encode_utf16().take(200)) {
        *slot = unit;
    }
    let filter = wide("Registry files (*.reg)\0*.reg\0All files\0*.*\0");
    let extension = wide("reg");
    // SAFETY: All strings are NUL-terminated and, like the buffer, outlive the call.
    // The other fields may be zero.
    let chosen = unsafe {
        let mut request: OPENFILENAMEW = std::mem::zeroed();
        request.lStructSize = size_of::<OPENFILENAMEW>() as u32;
        request.lpstrFilter = filter.as_ptr();
        request.lpstrFile = file.as_mut_ptr();
        request.nMaxFile = file.len() as u32;
        request.lpstrDefExt = extension.as_ptr();
        request.Flags = OFN_EXPLORER | OFN_NOCHANGEDIR | OFN_PATHMUSTEXIST | OFN_HIDEREADONLY;
        if pick == Pick::Open {
            request.Flags |= OFN_FILEMUSTEXIST;
            GetOpenFileNameW(&mut request)
        } else {
            request.Flags |= OFN_OVERWRITEPROMPT;
            GetSaveFileNameW(&mut request)
        }
    };
    let length = file.iter().position(|unit| *unit == 0)?;
    let file = std::ffi::OsString::from_wide(&file[..length]);
    (chosen != 0 && length > 0).then(|| file.into())
}

/// The key to show when this window was opened for the registry only.
pub fn startup_request() -> Option<Location> {
    parse_request(&std::env::args().skip(1).collect::<Vec<_>>())
}

fn parse_request(arguments: &[String]) -> Option<Location> {
    match arguments {
        [argument, key] if argument == WINDOW_ARGUMENT => Location::parse(&from_hex(key)?),
        _ => None,
    }
}

/// Opens a separate window with administrator permission, on the user's request.
pub fn open_administrator_window(key: &Location) -> Result<(), String> {
    let parameters = format!("{WINDOW_ARGUMENT} {}", to_hex(&key.to_string()));
    elevation::run_self(&parameters).map_err(Failure::text)
}

#[cfg(test)]
mod tests;
