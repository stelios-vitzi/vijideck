# Development and packaging

[Back to VijiDeck](../README.md)

## Build installers and packages

On each target OS, install Rust and the native build requirements above, then run from the repository root:

```sh
cargo xtask package
```

The `xtask` command is a separate Rust tool with no crate dependencies; Python is not required. It coordinates native tools such as Inno Setup, `hdiutil`, and `dpkg-deb`. It builds with the lockfile and an explicit native Rust target, reads the version from `Cargo.toml`, and writes packages and SHA-256 checksums under `dist/<version>-<os>-<architecture>/`. `cargo xtask package --skip-build` reuses the executable previously built by this command (or `cargo build --locked --release --target <rust-host-triple>`). Builds use the root `target/` directory, or `CARGO_TARGET_DIR` if set. Cross-compilation is not supported by the packager.

| Platform | Additional packaging tools | Output and installation |
| --- | --- | --- |
| Windows x64 | [Inno Setup 6](https://jrsoftware.org/isdl.php) (CI uses 6.4.0); set `ISCC` to `ISCC.exe` if installed outside the default locations | `*-setup.exe` wizard and portable `.zip`. The installer, running window, Start menu shortcut, optional desktop shortcut, and uninstaller use the app icon. Choose **Install for me** (the default, under `%LOCALAPPDATA%\Programs`, without elevation) or **Install for everyone** (under Program Files, with a Windows UAC prompt). The wizard also offers an installation folder, Start menu folder, optional desktop shortcut, and launch after installation. Remove through Windows Settings → Apps. Rerunning a newer installer upgrades the same installation in the selected scope. Silent installs can use `/CURRENTUSER` or `/ALLUSERS`. |
| macOS Apple Silicon / Intel | Xcode Command Line Tools (`hdiutil` and `codesign` are built in) | Architecture-specific `.dmg` containing `VijiDeck.app` with its app icon and an Applications shortcut. Open the DMG and drag the app into Applications; eject the DMG. Remove the app from Applications to uninstall. |
| Linux x64 (Debian/Ubuntu) | `sudo apt-get install dpkg-dev desktop-file-utils` | `.deb` with application-menu entry and hicolor app icons (16–512 px, from `packaging/linux/icons`), plus a portable `.tar.gz` containing the same icon tree. Install with `sudo apt install ./vijideck-<version>-linux-x86_64.deb`; remove with `sudo apt remove vijideck`. Extract the portable archive and run `./vijideck`; it requires the same desktop libraries as the Debian package. |

CI builds Windows x64 and Linux x64 packages on pull requests and manual runs only; pushes start no GitHub builds, and a version tag only starts the release described below. macOS builds are paused. Linux builds use Ubuntu 22.04 as the baseline; the Debian package calculates versioned linked-library dependencies and declares dynamically loaded desktop libraries. Other Linux distributions can use the portable archive when compatible libraries are available; RPM and AppImage are not supplied. The Linux packager also supports native arm64 builds, but these are not covered by the CI matrix. The `.deb` requires at least the glibc version of the machine that built it, so a package built locally on a newer distribution (for example Ubuntu 26.04) will not install on Debian 12/13; use the CI artifacts, or build on the oldest Debian/Ubuntu release you need to support.

To prepare a release, update `Cargo.toml` and `Cargo.lock` together, commit, then push a matching tag such as `v0.1.4` (`git tag v0.1.4 && git push origin v0.1.4`). Releases are built on the maintainer's own machines by a private builder repository, which the tag push starts through `.github/workflows/release.yml`. It checks that the tag is on `main` and matches `Cargo.toml`, runs the checks, tests and a RustSec `cargo audit` of both lockfiles, and packages the app for Windows and Linux. It publishes the GitHub Release with a combined `SHA256SUMS.txt` only when every step passes. Tags with a suffix, such as `v0.3.1-rc.1`, become pre-releases, which the in-app updater ignores.

Packages currently have no trusted distribution signature. macOS bundles use an ad-hoc signature, which does not provide Developer ID trust or notarization. Windows SmartScreen and macOS Gatekeeper may warn or block downloaded packages. Public distribution with trusted installation requires Windows code-signing credentials and an Apple Developer ID/notarization setup. Checksums verify file integrity, not publisher identity. The macOS bundle identifier is `app.vijideck.desktop`; choose an identifier under your control before signing a public release.

### In-app updates

Open **Settings** in the sidebar to check for updates manually or change the automatic check preference. The default is to check GitHub at startup and every 24 hours while VijiDeck is running. When a newer stable release is available, select **Download update**, then **Restart to update**. VijiDeck verifies the download against the release's `SHA256SUMS.txt` before installing it.

Windows installations use the matching Inno Setup scope. All-users installations can prompt for elevation. Portable Windows and Linux copies replace the executable in a writable folder. The macOS updater replaces an installed app bundle in a writable folder. Debian packages require `pkexec` and a graphical authentication agent to run `dpkg`. The first version with the updater must be installed using the existing manual release process.

## Checks and visual QA

See [the architecture and maintenance audit](architecture.md) for module responsibilities, refactoring decisions, and remaining limitations.

```sh
cargo fmt --check
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo test --locked --all-features
```

Tests discover a real loopback listener and its owner, verify search, reject self/system targets, reject stale identities and changed socket ownership, then force-kill only a disposable test child and check its port is released. The ignored child-listener test is an internal fixture invoked by its parent test. Cleanup tests use disposable temporary directories to check detection, byte totals, nested matches, cancellation, root boundaries, stale contents, selected deletion, mount protection, and Windows junction or Unix link rejection.

Cleanup visual previews use `VIJIDECK_PREVIEW_VIEW=cleanup`, `cleanup-disks`, `cleanup-scanning`, `cleanup-filters`, `cleanup-details`, or `cleanup-confirm`, with `VIJIDECK_PREVIEW_CLEANUP_ROOT` set to a small fixture directory for result views. Result views scan only that directory and never trigger deletion. The scanning preview simulates an in-progress timer over those results. They also support `VIJIDECK_PREVIEW_COMPACT=1`.

Drivers previews use `VIJIDECK_PREVIEW_VIEW=drivers`, `drivers-first`, `drivers-updates`, `drivers-confirm`, `drivers-confirm-one`, or `drivers-installed`. They use synthetic data and never go online. `cargo test print_real_drivers -- --ignored --nocapture` lists this computer's drivers and the updates found online, without installing anything. On Windows, `cargo test downloads_real_packages -- --ignored --nocapture` also downloads the offered ASUS and NVIDIA packages and checks them without starting them. Real installations have no automated test; try them on a computer you can restore.

Apps previews (Windows) use `apps-list` or `apps-confirm` with synthetic data, or `apps` to read this computer. `cargo test uninstalls_a_disposable -- --ignored` registers a temporary entry for the current user and uninstalls it.

The CPU trace needs an administrator terminal on Windows: `cargo test traces_a_pinned -- --ignored` pins a busy thread to one processor and checks that the trace names this process. Without permission, the regular tests check that the helper reports the refusal.

Memory cleanup previews use `cleanup-memory`, `cleanup-memory-confirm`, or `cleanup-memory-empty`. They use synthetic data and never scan or end anything. Two ignored tests work on the real system: `cargo test print_real_scan -- --ignored --nocapture` lists what a scan finds without changing anything, and `cargo test finds_and_ends -- --ignored` starts a disposable orphan and ends it (needs Python on PATH).

Registry cleanup previews (Windows) use `cleanup-registry-list`, `cleanup-registry-confirm`, `cleanup-registry-backups`, or `cleanup-registry-empty` with synthetic data, or `cleanup-registry` to read this computer. The regular tests create, remove and restore disposable keys of the current user. `cargo test print_real_registry -- --ignored --nocapture` lists what a scan finds without changing anything. Entries for all users need the administrator prompt and have no automated test.

Registry editor previews (Windows) use `registry`, `registry-new`, `registry-edit`, `registry-delete`, `registry-undo`, `registry-search`, or `registry-readonly`. They read keys of this computer and never change anything. The regular tests change disposable keys of the current user, and one of them drives the page with mouse and keyboard events. The administrator window needs the Windows prompt and has no automated test.

CI runs checks, tests, and native packaging on Windows and Linux for pull requests and uploads installable packages. Local verification on one OS does not validate the other platforms.

For visual QA with real local socket data, set `VIJIDECK_SCREENSHOT_TO` to a `.png` file path and run `cargo run --features ui-preview`. This opt-in mode preloads a scan, selects an accessible process, lets the native layout settle, captures the window, and exits. Set `VIJIDECK_PREVIEW_COMPACT=1` for the 900 × 580 minimum window size. `VIJIDECK_PREVIEW_VIEW` accepts `process`, `sockets`, `empty`, or `confirm` to inspect those UI states; the confirmation preview does not send any signal. Use `overview` for the default dashboard (waits for inventory and two telemetry samples) or `computer` for the hardware inventory page (waits for inventory) before capturing (up to 28 seconds). With a preloaded selection, the ports views open the inspector modal; `empty` shows the table without it. Normal launches load data in the background.

Sources: [eframe](https://docs.rs/eframe/0.33.3/eframe/), [netstat2](https://docs.rs/netstat2/0.11.2/netstat2/), [sysinfo](https://docs.rs/sysinfo/0.37.2/sysinfo/).


Service visual previews use `VIJIDECK_PREVIEW_VIEW=services-list`,
`services-confirm`, or `services-empty` with `VIJIDECK_SCREENSHOT_TO` and the
`ui-preview` feature. These use synthetic data and never execute service actions.
Use `services` for read-only discovery from the host service manager. All service
previews also support `VIJIDECK_PREVIEW_COMPACT=1`.

Startup apps previews (Windows) use `startup-list` with synthetic data, or `startup` to read
this computer. `cargo test print_real_startup -- --ignored --nocapture` lists the entries found.
`cargo test toggles_a_disposable -- --ignored` registers a temporary entry for the current user,
turns it off and on, and removes it.

Environment previews use `environment-list` (synthetic data) or `environment-open` (this computer), both
with every card open, or `environment` for this computer with closed cards.
`cargo test print_real_environment -- --ignored --nocapture` lists the installations found.

Use `VIJIDECK_PREVIEW_VIEW=settings` to capture the update settings with a sample release.

Profiler previews use `VIJIDECK_PREVIEW_VIEW=profiler` (a recording session),
`profiler-details` (the same session scrolled to processes, ports and containers),
or `profiler-picker` (target picker and saved sessions). They use synthetic data:
nothing is sampled, saved, or excluded. All support `VIJIDECK_PREVIEW_COMPACT=1`.
Profiler tests sample and stop a disposable sleeping child process.

## License metadata

VijiDeck is MIT licensed. Linux packages install AppStream metadata declaring `MIT`
as both the metadata and project license, plus a Debian `copyright` file with the
full terms. Windows setup displays the full license and carries publisher/copyright metadata.
macOS bundles include a human-readable copyright/license notice in Info.plist and
the full terms in Contents/Resources/LICENSE. Rebuild packages to apply these changes.
