//! Platform checks for open windows and for memory a process does not share.
use super::{Facts, Presence};

#[cfg(windows)]
pub(super) struct Windows(Option<std::collections::HashMap<u32, Presence>>);

#[cfg(windows)]
impl Windows {
    /// Lists the owners of all top-level windows once per scan.
    pub(super) fn read() -> Self {
        use std::collections::HashMap;
        use windows_sys::Win32::{
            Foundation::{HWND, LPARAM},
            UI::WindowsAndMessaging::{
                EnumWindows, GetClassNameW, GetWindowThreadProcessId, IsWindowVisible,
            },
        };
        unsafe extern "system" fn visit(window: HWND, owners: LPARAM) -> i32 {
            // SAFETY: EnumWindows runs this synchronously with the pointer passed
            // below, and the output buffers are live locals.
            unsafe {
                let owners = &mut *(owners as *mut HashMap<u32, Presence>);
                let mut pid = 0;
                GetWindowThreadProcessId(window, &mut pid);
                let mut class = [0u16; 64];
                let length = GetClassNameW(window, class.as_mut_ptr(), class.len() as i32);
                let class = String::from_utf16_lossy(&class[..length.max(0) as usize]);
                let presence = if IsWindowVisible(window) != 0 {
                    Presence::Visible
                } else if matches!(class.as_str(), "IME" | "MSCTFIME UI") {
                    // Windows adds these to any process that loads user32.
                    Presence::None
                } else {
                    Presence::Hidden
                };
                let entry = owners.entry(pid).or_insert(Presence::None);
                *entry = presence.max(*entry);
            }
            1
        }
        let mut owners: HashMap<u32, Presence> = HashMap::new();
        // SAFETY: The callback only runs during this call, while `owners` is live.
        let complete = unsafe { EnumWindows(Some(visit), &raw mut owners as LPARAM) } != 0;
        Self(complete.then_some(owners))
    }

    pub(super) fn presence(&self, facts: &Facts) -> Presence {
        match &self.0 {
            Some(owners) => owners.get(&facts.pid).copied().unwrap_or(Presence::None),
            None => Presence::Unknown,
        }
    }
}

#[cfg(target_os = "linux")]
pub(super) struct Windows;

#[cfg(target_os = "linux")]
impl Windows {
    pub(super) fn read() -> Self {
        Self
    }

    /// Wayland does not reveal who owns a window, so any process that loaded a
    /// display library counts as graphical.
    pub(super) fn presence(&self, facts: &Facts) -> Presence {
        match std::fs::read(format!("/proc/{}/maps", facts.pid)) {
            Ok(maps) => graphical(&String::from_utf8_lossy(&maps)),
            Err(_) => Presence::Unknown,
        }
    }
}

#[cfg(target_os = "linux")]
fn graphical(maps: &str) -> Presence {
    if ["/libwayland-client", "/libX11", "/libxcb"]
        .iter()
        .any(|library| maps.contains(library))
    {
        Presence::Visible
    } else {
        Presence::None
    }
}

#[cfg(target_os = "macos")]
pub(super) struct Windows(Option<std::collections::HashSet<u32>>);

#[cfg(target_os = "macos")]
impl Windows {
    /// Reads window owners from the window server. Owner PIDs need no
    /// screen-recording permission.
    pub(super) fn read() -> Self {
        use std::ffi::c_void;
        type Ref = *const c_void;
        #[link(name = "CoreGraphics", kind = "framework")]
        unsafe extern "C" {
            static kCGWindowOwnerPID: Ref;
            fn CGWindowListCopyWindowInfo(option: u32, relative_to: u32) -> Ref;
        }
        #[link(name = "CoreFoundation", kind = "framework")]
        unsafe extern "C" {
            fn CFArrayGetCount(array: Ref) -> isize;
            fn CFArrayGetValueAtIndex(array: Ref, index: isize) -> Ref;
            fn CFDictionaryGetValue(dictionary: Ref, key: Ref) -> Ref;
            fn CFNumberGetValue(number: Ref, kind: isize, value: *mut c_void) -> u8;
            fn CFRelease(value: Ref);
        }
        const ALL_WINDOWS: u32 = 0;
        const SINT32: isize = 3;
        // SAFETY: The returned array is owned here and released once. Its items are
        // borrowed only while it is live, null results are checked, and the number
        // is written to an i32 that matches the requested type.
        unsafe {
            let windows = CGWindowListCopyWindowInfo(ALL_WINDOWS, 0);
            if windows.is_null() {
                return Self(None);
            }
            let mut owners = std::collections::HashSet::new();
            for index in 0..CFArrayGetCount(windows) {
                let window = CFArrayGetValueAtIndex(windows, index);
                if window.is_null() {
                    continue;
                }
                let owner = CFDictionaryGetValue(window, kCGWindowOwnerPID);
                let mut pid = 0i32;
                if !owner.is_null()
                    && CFNumberGetValue(owner, SINT32, (&raw mut pid).cast()) != 0
                    && let Ok(pid) = u32::try_from(pid)
                {
                    owners.insert(pid);
                }
            }
            CFRelease(windows);
            // The window server always owns windows; none at all means no access.
            Self((!owners.is_empty()).then_some(owners))
        }
    }

    pub(super) fn presence(&self, facts: &Facts) -> Presence {
        match &self.0 {
            Some(owners) if owners.contains(&facts.pid) => Presence::Visible,
            Some(_) => Presence::None,
            None => Presence::Unknown,
        }
    }
}

/// Memory that is freed when the process exits. Resident size would also count
/// libraries that other processes share.
#[cfg(windows)]
pub(super) fn private_memory(process: &sysinfo::Process) -> u64 {
    // sysinfo reports PrivateUsage here on Windows.
    process.virtual_memory()
}

#[cfg(target_os = "linux")]
pub(super) fn private_memory(process: &sysinfo::Process) -> u64 {
    std::fs::read_to_string(format!("/proc/{}/status", process.pid()))
        .ok()
        .and_then(|status| anonymous_memory(&status))
        .unwrap_or_else(|| process.memory())
}

/// Anonymous and swapped memory from `/proc/<pid>/status`, in bytes.
#[cfg(target_os = "linux")]
fn anonymous_memory(status: &str) -> Option<u64> {
    let field = |name: &str| {
        let line = status.lines().find_map(|line| line.strip_prefix(name))?;
        let kilobytes: u64 = line.split_whitespace().next()?.parse().ok()?;
        Some(kilobytes * 1024)
    };
    Some(field("RssAnon:")? + field("VmSwap:").unwrap_or(0))
}

#[cfg(target_os = "macos")]
pub(super) fn private_memory(process: &sysinfo::Process) -> u64 {
    // SAFETY: The structure is plain integers, matches the requested flavor, and
    // stays live for the call.
    unsafe {
        let mut usage: libc::rusage_info_v2 = std::mem::zeroed();
        let result = libc::proc_pid_rusage(
            process.pid().as_u32() as libc::c_int,
            libc::RUSAGE_INFO_V2,
            (&raw mut usage).cast(),
        );
        if result == 0 {
            usage.ri_phys_footprint
        } else {
            process.memory()
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn reads_private_memory_and_display_libraries() {
        let status = "Name:\tnode\nRssAnon:\t    2048 kB\nRssFile:\t 900 kB\nVmSwap:\t 1024 kB\n";
        assert_eq!(anonymous_memory(status), Some(3 * 1024 * 1024));
        assert_eq!(anonymous_memory("Name:\tkthread\n"), None);
        let maps = "7f00-7f01 r-xp 0 08:01 1 /usr/lib/x86_64-linux-gnu/libX11.so.6.4.0";
        assert_eq!(graphical(maps), Presence::Visible);
        let maps = "7f00-7f01 r-xp 0 08:01 1 /usr/lib/libc.so.6";
        assert_eq!(graphical(maps), Presence::None);
    }
}
