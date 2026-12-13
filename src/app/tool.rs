//! Application navigation. Exhaustive matches keep new tools visible to the compiler.
use crate::ui::Glyph;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Tool {
    Ports,
    Cleanup,
    Overview,
    Computer,
    Drivers,
    #[cfg(windows)]
    Apps,
    #[cfg(windows)]
    Registry,
    Logs,
    Processes,
    Profiler,
    Environment,
    Docker,
}

impl Tool {
    /// Navigation order of the rail.
    pub(super) const ALL: &[Self] = &[
        Self::Overview,
        Self::Computer,
        Self::Drivers,
        #[cfg(windows)]
        Self::Apps,
        Self::Ports,
        Self::Processes,
        Self::Profiler,
        Self::Docker,
        Self::Cleanup,
        Self::Environment,
        #[cfg(windows)]
        Self::Registry,
        Self::Logs,
    ];

    /// Short rail label.
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Ports => "Ports",
            Self::Cleanup => "Cleanup",
            Self::Overview => "Overview",
            Self::Computer => "Computer",
            Self::Drivers => "Drivers",
            #[cfg(windows)]
            Self::Apps => "Apps",
            #[cfg(windows)]
            Self::Registry => "Registry",
            Self::Logs => "Logs",
            Self::Processes => "Processes",
            Self::Profiler => "Profiler",
            Self::Environment => "Environment",
            Self::Docker => "Docker",
        }
    }

    /// Descriptive title, shown as the rail tooltip.
    pub(super) fn title(self) -> &'static str {
        match self {
            Self::Ports => "Port manager",
            Self::Cleanup if cfg!(windows) => "Disk, memory and registry cleanup",
            Self::Cleanup => "Disk and memory cleanup",
            Self::Overview => "System overview",
            Self::Computer => "Hardware inventory",
            Self::Drivers => "Driver, BIOS and system updates",
            #[cfg(windows)]
            Self::Apps => "Installed apps",
            #[cfg(windows)]
            Self::Registry => "Registry browser and editor",
            Self::Logs => "System logs",
            Self::Processes if cfg!(windows) => "Processes, services and startup apps",
            Self::Processes => "Processes and services",
            Self::Profiler => "Resource profiler",
            Self::Environment => "Developer environment",
            Self::Docker => "Docker containers",
        }
    }

    /// Line icon drawn beside the rail label.
    pub(super) fn glyph(self) -> Glyph {
        match self {
            Self::Ports => Glyph::Ports,
            Self::Cleanup => Glyph::Cleanup,
            Self::Overview => Glyph::Overview,
            Self::Computer => Glyph::Computer,
            Self::Drivers => Glyph::Drivers,
            #[cfg(windows)]
            Self::Apps => Glyph::Apps,
            #[cfg(windows)]
            Self::Registry => Glyph::Registry,
            Self::Logs => Glyph::Logs,
            Self::Processes => Glyph::Processes,
            Self::Profiler => Glyph::Profiler,
            Self::Environment => Glyph::Environment,
            Self::Docker => Glyph::Docker,
        }
    }
}
