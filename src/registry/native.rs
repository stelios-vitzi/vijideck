//! Safe wrappers around the registry calls of cleanup and the registry editor.
use std::{ffi::OsStr, os::windows::ffi::OsStrExt};
use windows_sys::Win32::{
    Foundation::{ERROR_MORE_DATA, ERROR_NO_MORE_ITEMS, ERROR_SUCCESS},
    System::Registry::{
        HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, REG_CREATED_NEW_KEY,
        REG_OPTION_NON_VOLATILE, REG_OPTION_OPEN_LINK, RegCloseKey, RegCreateKeyExW,
        RegDeleteKeyValueW, RegDeleteTreeW, RegDeleteValueW, RegEnumKeyExW, RegEnumValueW,
        RegOpenKeyExW, RegQueryInfoKeyW, RegQueryValueExW, RegRenameKey, RegSetValueExW,
    },
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hive {
    /// The current user.
    User,
    /// All users. Changing it needs administrator permission.
    Machine,
}

impl Hive {
    pub fn name(self) -> &'static str {
        match self {
            Self::User => "HKEY_CURRENT_USER",
            Self::Machine => "HKEY_LOCAL_MACHINE",
        }
    }

    fn handle(self) -> HKEY {
        match self {
            Self::User => HKEY_CURRENT_USER,
            Self::Machine => HKEY_LOCAL_MACHINE,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Value {
    pub name: String,
    pub kind: u32,
    pub data: Vec<u8>,
}

impl Value {
    /// The text of a string value, up to its terminator.
    pub fn text(&self) -> Option<String> {
        use windows_sys::Win32::System::Registry::{REG_EXPAND_SZ, REG_SZ};
        if !matches!(self.kind, REG_SZ | REG_EXPAND_SZ) {
            return None;
        }
        let units: Vec<_> = self
            .data
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_le_bytes(*pair))
            .take_while(|unit| *unit != 0)
            .collect();
        String::from_utf16(&units).ok()
    }

    pub fn is_one(&self) -> bool {
        self.data == 1_u32.to_le_bytes()
    }
}

/// An open key, closed when dropped. Errors are Windows error codes.
pub struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: The handle came from RegOpenKeyExW and is closed only here.
        unsafe { RegCloseKey(self.0) };
    }
}

impl Key {
    pub fn open(hive: Hive, path: &str, access: u32) -> Result<Self, u32> {
        Self::open_at(hive.handle(), path, access, true)
    }

    /// `root` must be one of the predefined keys. Without `follow`, a key that is a
    /// link opens as itself, with its target in a value of type `REG_LINK`.
    pub fn open_at(root: HKEY, path: &str, access: u32, follow: bool) -> Result<Self, u32> {
        let path = wide(path);
        let options = if follow { 0 } else { REG_OPTION_OPEN_LINK };
        let mut key = std::ptr::null_mut();
        // SAFETY: The path is NUL-terminated and `key` is a live local.
        let error = unsafe { RegOpenKeyExW(root, path.as_ptr(), options, access, &mut key) };
        if error == ERROR_SUCCESS {
            Ok(Self(key))
        } else {
            Err(error)
        }
    }

    /// Names that are not valid text come back with U+FFFD in them.
    pub fn subkeys(&self) -> Result<Vec<String>, u32> {
        let mut names = Vec::new();
        let mut buffer = [0_u16; 256];
        loop {
            let mut length = buffer.len() as u32;
            // SAFETY: `length` is the capacity of the buffer, and the optional
            // outputs are null.
            let error = unsafe {
                RegEnumKeyExW(
                    self.0,
                    names.len() as u32,
                    buffer.as_mut_ptr(),
                    &mut length,
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            };
            match error {
                ERROR_SUCCESS => names.push(String::from_utf16_lossy(&buffer[..length as usize])),
                ERROR_NO_MORE_ITEMS => return Ok(names),
                error => return Err(error),
            }
        }
    }

    pub fn has_subkeys(&self) -> bool {
        let mut count = 0;
        // SAFETY: The output is a live local and the others are null.
        let error = unsafe {
            RegQueryInfoKeyW(
                self.0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
                &mut count,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        error == ERROR_SUCCESS && count > 0
    }

    /// Creates or opens a subkey, and returns whether it is new.
    pub fn create(&self, name: &str, access: u32) -> Result<(Self, bool), u32> {
        let name = wide(name);
        let (mut key, mut disposition) = (std::ptr::null_mut(), 0);
        // SAFETY: The name is NUL-terminated and both outputs are live locals.
        let error = unsafe {
            RegCreateKeyExW(
                self.0,
                name.as_ptr(),
                0,
                std::ptr::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_READ | access,
                std::ptr::null(),
                &mut key,
                &mut disposition,
            )
        };
        check(error).map(|()| (Self(key), disposition == REG_CREATED_NEW_KEY))
    }

    pub fn set(&self, value: &Value) -> Result<(), u32> {
        let name = wide(&value.name);
        // Windows looks behind text without a terminator, and adds a zero found there.
        let padded = [value.data.as_slice(), &[0xff; 2]].concat();
        // SAFETY: The name is NUL-terminated, and the buffer is longer than the length.
        check(unsafe {
            RegSetValueExW(
                self.0,
                name.as_ptr(),
                0,
                value.kind,
                padded.as_ptr(),
                value.data.len() as u32,
            )
        })
    }

    pub fn delete_value(&self, name: &str) -> Result<(), u32> {
        let name = wide(name);
        // SAFETY: The name is NUL-terminated and outlives the call.
        check(unsafe { RegDeleteValueW(self.0, name.as_ptr()) })
    }

    /// Deletes a subkey with everything in it.
    pub fn delete_subkey(&self, name: &str) -> Result<(), u32> {
        // An empty name would empty this key instead.
        assert!(!name.is_empty(), "refusing to empty a key");
        let name = wide(name);
        // SAFETY: The name is NUL-terminated and outlives the call.
        check(unsafe { RegDeleteTreeW(self.0, name.as_ptr()) })
    }

    pub fn rename_subkey(&self, name: &str, new: &str) -> Result<(), u32> {
        assert!(!name.is_empty(), "refusing to rename the key itself");
        let (name, new) = (wide(name), wide(new));
        // SAFETY: Both names are NUL-terminated and outlive the call.
        check(unsafe { RegRenameKey(self.0, name.as_ptr(), new.as_ptr()) })
    }

    pub fn value(&self, name: &str) -> Result<Value, u32> {
        let wide_name = wide(name);
        let mut data = vec![0_u8; 512];
        loop {
            let (mut kind, mut length) = (0, data.len() as u32);
            // SAFETY: The name is NUL-terminated, and `length` is the capacity of
            // the buffer.
            let error = unsafe {
                RegQueryValueExW(
                    self.0,
                    wide_name.as_ptr(),
                    std::ptr::null(),
                    &mut kind,
                    data.as_mut_ptr(),
                    &mut length,
                )
            };
            match error {
                ERROR_SUCCESS => {
                    data.truncate(length as usize);
                    let name = name.to_owned();
                    return Ok(Value { name, kind, data });
                }
                ERROR_MORE_DATA => data.resize(length as usize, 0),
                error => return Err(error),
            }
        }
    }

    pub fn values(&self) -> Result<Vec<Value>, u32> {
        let (mut name_length, mut data_length) = (0, 0);
        // SAFETY: Both outputs are live locals and the others are null.
        let error = unsafe {
            RegQueryInfoKeyW(
                self.0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut name_length,
                &mut data_length,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if error != ERROR_SUCCESS {
            return Err(error);
        }
        let mut name = vec![0_u16; name_length as usize + 1];
        let mut data = vec![0_u8; data_length as usize + 2];
        let mut values = Vec::new();
        loop {
            let (mut name_length, mut data_length) = (name.len() as u32, data.len() as u32);
            let mut kind = 0;
            // SAFETY: Both lengths are the capacities of their buffers.
            let error = unsafe {
                RegEnumValueW(
                    self.0,
                    values.len() as u32,
                    name.as_mut_ptr(),
                    &mut name_length,
                    std::ptr::null(),
                    &mut kind,
                    data.as_mut_ptr(),
                    &mut data_length,
                )
            };
            match error {
                ERROR_SUCCESS => values.push(Value {
                    name: String::from_utf16_lossy(&name[..name_length as usize]),
                    kind,
                    data: data[..data_length as usize].to_vec(),
                }),
                ERROR_NO_MORE_ITEMS => return Ok(values),
                error => return Err(error),
            }
        }
    }
}

fn check(error: u32) -> Result<(), u32> {
    if error == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(error)
    }
}

pub fn delete_value(hive: Hive, path: &str, name: &str) -> u32 {
    let (path, name) = (wide(path), wide(name));
    // SAFETY: Both strings are NUL-terminated and outlive the call.
    unsafe { RegDeleteKeyValueW(hive.handle(), path.as_ptr(), name.as_ptr()) }
}

/// Deletes the key with everything in it.
pub fn delete_key(hive: Hive, path: &str) -> u32 {
    // An empty path would empty the whole hive.
    assert!(path.contains('\\'), "refusing to delete a top-level key");
    let path = wide(path);
    // SAFETY: The path is NUL-terminated and outlives the call.
    unsafe { RegDeleteTreeW(hive.handle(), path.as_ptr()) }
}

pub(crate) fn wide(text: &str) -> Vec<u16> {
    OsStr::new(text).encode_wide().chain(Some(0)).collect()
}
