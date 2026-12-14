# User guide

[Back to VijiDeck](../README.md)

## System overview

### Background monitor and tray

The **Widget** button switches the main window to a small, semi-transparent, always-on-top CPU/RAM/GPU widget with rounded corners. Three circular gauges show current usage. Drag the widget to move it. Its controls open the full app, close VijiDeck, or minimize to the tray when available. Window size and widget position are remembered while the app is running. Missing GPU readings show a dash, and delayed telemetry is labeled.

On Windows, VijiDeck also appears in the notification area (including its overflow menu). Click the tray icon to open the app, or right-click for **Open VijiDeck**, **Show widget**, **Hide widget**, and **Quit VijiDeck**. Closing the main window or using the widget close button stops the app. If tray initialization fails, the minimize button is hidden so the app remains accessible.

Monitoring runs in the signed-in desktop session while the app is running. It does not install an operating-system service or start automatically at login. macOS/Linux support the floating widget but currently have no tray integration. Desktop transparency and always-on-top behavior depend on the window manager/compositor.

For a widget screenshot, use the existing preview feature with `VIJIDECK_PREVIEW_VIEW=widget` and `VIJIDECK_SCREENSHOT_TO=<output.png>` when running `cargo run --features ui-preview`.

The app opens on **Overview**. The numbered navigation rail on the left lists every tool (01 Overview through 08 Logs); its foot shows the host, operating system, uptime, live status, version, and the **Widget** button.

- Three large 270° gauges show total CPU utilization, usable memory in use, and live GPU utilization, with the GPU memory capacity beneath the GPU gauge (hover for the model of the active adapter with the most dedicated memory). Gauges switch to the warning tone at 80% or more. If neither GPU details nor utilization readings are available after inventory completes, only the CPU and memory gauges are shown. A known GPU with unavailable utilization keeps its details and an unavailable reading. CPU is normalized to 0–100% for the entire machine.
- A status sentence under the gauges summarises the machine and calls out CPU, memory, or the fullest drive when any is at 80% or more. Below it, a row of bars shows the current usage of each CPU thread, as a percentage; on narrow windows or CPUs with many threads it splits into even rows. Under that, **This machine** lists the main hardware and **Drives** shows each mounted volume, with **Free up space →** opening Disk cleanup. When memory is at 80% or more, **Free up memory →** opens Memory cleanup.
- On Windows, GPU sampling uses native GPU Engine performance counters, sums process utilization per engine, then shows the busiest engine across graphics adapters. This follows the [busiest-engine approach described by Microsoft](https://devblogs.microsoft.com/directx/gpus-in-the-task-manager/). Sampling runs on the existing background worker and requires supported drivers. Missing or invalid counters show an unavailable state rather than zero usage.
- Background workers collect real telemetry approximately once per second, with CPU history for up to 60 samples, individual thread usage, uptime, swap, supported temperature sensors, and network receive/send rates. Hover a thread bar for its number, exact utilization, and the process that used it most in the last second. When that process has ended or is part of the operating system's kernel, only the utilization is shown.
- On Windows, only the kernel's context-switch trace shows which process ran on which thread, and reading it needs administrator permission. Click a thread bar once to allow it. Windows asks for permission for a separate, read-only VijiDeck helper; the app itself stays unelevated. The helper pauses while Overview is hidden and ends with the app. If you decline, only the usage is shown. On Linux no permission is needed, but the value is an estimate based on the processor each thread last ran on. macOS does not report this.
- Processor details show the model, physical cores, logical processors, and OS-reported frequency. Mounted volumes show their name, mount point, storage type, filesystem, capacity, and free space.
- On Windows, a separate, hidden PowerShell process makes fixed, read-only CIM queries for computer model, motherboard, graphics adapters and drivers, RAM modules, physical drives, firmware, displays, audio devices, physical network adapters, battery, keyboards, and pointing devices. Inventory is collected at launch with a 25-second timeout. These queries do not elevate permissions. Restricted or missing details are marked unavailable or not reported.
- macOS/Linux show portable telemetry and kernel/architecture details; extended device inventory and GPU utilization are currently Windows-only. VRAM usage and fan speeds are not collected. Temperature availability depends on OS and drivers. Memory totals represent usable memory. Network rates include virtual and loopback interfaces and do not measure internet connection speed.
- The overview scrolls to the complete inventory and network list, and adapts its processor/storage layout at the minimum window size. Overview and Computer send no hardware data anywhere; see [Drivers](#drivers) for what its update check sends.

## Drivers

**Drivers** lists the installed drivers, the board, and the BIOS version. The first time, select **Check now**: VijiDeck reads the drivers, then goes online and groups the updates it finds into BIOS and firmware, operating system, and drivers. The driver list is saved on this computer, so later launches show it at once with the time it was read. **Check for updates** reads the drivers again and looks online.

| Source | What it covers | What is sent |
| --- | --- | --- |
| Windows Update | Windows updates, drivers, and firmware from many laptop makers | Windows' own update request |
| ASUS (ASUS boards) | Stable BIOS versions, and LAN, Wi-Fi, Bluetooth, audio, and AMD chipset drivers | The board model |
| NVIDIA (Windows, NVIDIA cards) | The newest certified driver for the card | NVIDIA's product number for the card |
| fwupd and the package manager (Linux) | BIOS and device firmware; package updates | Nothing extra |
| Software Update (macOS) | macOS, including its drivers and firmware | Apple's own update request |

### Installing updates on Windows

**Update now** installs one update and **Update all** installs the regular ones, after a confirmation and the Windows permission prompt. VijiDeck then checks again, so the list shows what changed. It never restarts the computer, but tells you when a restart is needed.

| Update | What happens |
| --- | --- |
| Windows Update | Windows downloads, checks, and installs it |
| NVIDIA | VijiDeck downloads the driver, checks NVIDIA's signature, and installs it without further questions |
| ASUS drivers | VijiDeck downloads the package, checks it against ASUS's published checksum and the signature of its setup, and opens that setup for you to finish |

- BIOS updates from board makers are never installed, because an interrupted one can stop the computer from starting. Their button opens the maker's page.
- **Update all** leaves out firmware, and offers that are older than the installed driver or for a device that is not connected.
- ASUS files without a published checksum only have a link. **Open** always leads to the original source.
- Downloads can be cancelled; a running installation cannot. Downloaded files are removed afterwards. ASUS packages stay until the next installation after a day, because their setup can keep running.
- On Linux and macOS, rows copy a command or open Software Update.

### What to know about the results

- AMD and Intel graphics and other board or laptop makers have no list that VijiDeck can read. They appear under **Check by hand** with a link.
- ASUS lists one download for several chips. VijiDeck skips downloads that name a different chip and shows the download's name, so you can compare it with your device.
- A driver offer that is older than the installed one, or for a device that is not connected, is marked.
- If a source does not answer, a warning says so. An empty list then does not mean that everything is up to date.
- On Linux, package updates come from the lists already on the computer. The copied command refreshes them first where the package manager needs it.

## Apps

**Apps** is available on Windows. It lists the programs registered with Windows on every drive, and the Store apps of your account. Search by name, publisher, version, or folder, show one drive, or sort by a column heading or by install date from the sort menu.

On Windows, **Apps**, **Startup apps**, **Processes**, **Ports**, **Profiler**, and the **Memory** page of Cleanup show each app's icon. A letter stands in for apps that provide none or whose file is protected. Linux and macOS always show the letter.

- **Uninstall** starts the app's own uninstaller, Windows Installer, or the Store's removal. VijiDeck deletes no files itself.
- **Repair** is available for Windows Installer packages, setups that support it, and Store apps. Store apps are registered again and keep their data. **Change** opens setups that only offer a general maintenance window. Apps without either show a disabled button.
- VijiDeck reads the entry again before it starts anything and stops if it changed. While a setup is open, other actions wait; **Stop waiting** leaves the setup running.
- Some uninstallers continue in a second window. The list updates when you return to VijiDeck.
- Sizes and dates come from each app's setup and can be missing. A dash under Drive means that Windows does not record the folder.
- Portable programs that were never installed are not listed, and neither are Windows components.

## Process groups and mounted volumes

On Windows, Processes groups Explorer and its descendants separately from system and other processes. On Linux and macOS, the first section is **User processes**, based on the owner of the running VijiDeck process; it includes that user's applications and background processes. Processes owned by other accounts appear under **System**, and unavailable ownership appears under **Other**. Name, PID, CPU, Memory, and Status headers toggle sorting within each section. CPU and Memory sort application groups by their displayed totals, and expanded children remain beneath their group. Search preserves process ancestry and ownership classification. Headings work the same way in every table: click one to sort by it, and again to reverse the order.

Overview and Disk cleanup share the same volume filter. Linux hides boot/EFI, Docker/Podman/container runtime mounts, Snap images, and virtual system filesystems; ordinary root, home, data, and removable volumes remain visible. Cleanup also skips recognized container storage trees during discovery and cached-result validation. Its mount-boundary checks continue to use the complete mount list. On macOS, the writable Data volume is preferred over the paired system root when present; internal APFS service volumes are hidden and external volumes remain visible. Windows drive letters and mounted data volumes are retained.

The regression tests exercise Windows, macOS, and Linux grouping and volume rules on every CI runner. Native CI builds cover Windows x64 and Linux x64; interactive desktop behavior still requires validation on each operating system.

## Profiler

Profiler records resource use once per second for one of two targets:

- **Project folder:** every process whose working directory, executable, or an absolute path in its command line is inside the folder, plus all of their child processes. Docker Compose containers whose `com.docker.compose.project.working_dir` label is inside the folder are included when the Docker CLI is available; their statistics refresh every 5 seconds. **Running projects** lists folders that running processes were started from, using the nearest Git repository root or, failing that, the nearest project manifest (`Cargo.toml`, `package.json`, `pyproject.toml`, `go.mod`, and similar). Drive and filesystem roots cannot be profiled.
- **Process:** one process, identified by PID and start time, and every process it starts. The session ends when that process exits.

The session shows CPU, memory, and disk read/write charts with 1, 5, and 15 minute or whole-session windows, along with current, average, and peak readouts. CPU is summed across processes in percent of one logical processor, so it can exceed 100%. While recording, the member list shows why each process matched; **Exclude** removes a process and its children (for example an editor opened in the folder), and the excluded chip adds it back. Listening ports owned by members are shown too. Recording continues while other tools are open.

Charts keep the most recent hour of samples; totals and peaks cover the whole session. Stopped sessions can be saved to the local database. Saved sessions keep their time series and totals, but not process, port, or container lists; the 50 most recent are kept. Profiling only reads process information and never signals or modifies processes. Working directories of elevated or other users' processes may be unreadable, so those processes match only through their executable, arguments, or parent.

## Developer environment

Choose **Environment** in the navigation rail to inventory common languages, runtimes, package managers, and developer tools. The scan runs in the background; search filters names, versions, and paths, and Refresh rescans the current environment. Expand a technology group to see its installations. Each row is one installation with its version, how it was installed, its folder, and the tools it includes, such as pip with Python. **Terminal default** marks the one a terminal runs. **On PATH, not used** means another one comes first on PATH; hover over it to see which. Copies that belong to apps or projects are listed by owner under **Inside other apps**, and your terminal does not use them. On Windows, a warning appears when typing `python` runs the Microsoft Store placeholder instead of an installed Python. The app searches the user directory and platform-specific installation trees to a depth of seven directories, with a limit of 50,000 directories per root. It skips links and common project dependencies and caches. Search limits and inaccessible directories mean results are not exhaustive. Restart VijiDeck to pick up environment changes made after launch. Version checks execute tools in trusted install locations with a version argument and a timeout. Other files are not run unless you choose **Run to check version…** in their menu; VijiDeck reads the version recorded in or next to the file where there is one. Windows command and batch wrappers are never run. Some tools or versions may be inaccessible or absent from the supported list.
PATH actions change the directory containing an executable, so they affect every tool in that directory. On Windows they edit the current user's persistent PATH, preserving unexpanded variables; system PATH entries are not edited. On macOS and Linux they add or remove VijiDeck-managed entries in `~/.profile`. Login shells must read that file; graphical applications and other shell configurations may use a different environment. Restart applications or open a new login shell to pick up changes. The status shown in VijiDeck reflects the PATH it inherited at startup.

Installations are grouped by likely origin: standalone, managed, bundled, or unknown. VijiDeck checks known application and manager directories and, on Windows, installed-app, PythonCore, and Node.js registry locations. This is a best-effort classification, not proof of ownership; some installers provide no location, and other operating systems currently use path evidence only. Hover an origin or version pill to see its evidence. Amber version pills indicate a likely bundled runtime, and the same version may have separate pills for different origins.
## Port manager

- Enumerates real TCP/UDP sockets over IPv4/IPv6 using native OS APIs through `netstat2`.
- Defaults to listening TCP and bound UDP sockets; uncheck **Listening / bound only** to include active and closing TCP connections.
- Search port, PID, process name, executable path, arguments, working directory, user, local/remote address, protocol, or socket state. Space-separated terms are combined with AND, case-insensitively. Search matches substrings.
- Sort by port, protocol, PID, process, bind address, or state using table headings. Select any row to inspect it. The inspector is resizable.
- Flat "Glacier" interface with a numbered navigation rail, ice-violet accents, distinct TCP/UDP badges, and an adaptive socket table. The inspector groups details into **Overview**, **Process**, and **Sockets** tabs, with process controls anchored below the scrollable details.
- Inspect process name, PID, status, executable, arguments, working directory, user, parent PID/name, start time, uptime, CPU, resident/virtual memory, lifetime disk read/write totals, and all socket entries owned by that process. Selectable text and a copy-details button are provided.
- Refresh manually or every two seconds. Socket collection and process operations run on a background worker.
- **Terminate** requests SIGTERM where supported. **Force kill** forcibly ends the process. Windows exposes Force kill only. Both actions require confirmation inside the app and affect the entire process, not just one port.
- Before sending a signal, the backend refreshes process identity and verifies the selected socket still belongs to that PID. It rejects changed/missing identities and protects PID 0–4 and the app itself. There is still a small OS-level race between verification and signaling; this is not a security boundary.
- `Ctrl+F` / `Cmd+F` focuses search; `Ctrl+R` / `Cmd+R` refreshes.

## Disk cleanup

Choose **Cleanup** in the navigation rail, then the **Disk** tab. The opening screen shows mounted disks as square tiles with their names, storage types, capacity bars, and free space. Select a tile to enable **Scan [disk]**. The action stays disabled until you select a disk.

- Scanning runs off the UI thread and streams results as individual folders finish measuring. The elapsed counter includes hundredths of a second and stops when scanning finishes. Live counters show directories checked, files measured, complete matches, and recognized file bytes. **Stop scan** keeps completed results; incomplete measurements are discarded. No percentage or ETA is estimated without knowing the total work.
- Detects Cargo `target` (beside `Cargo.toml`), Maven `target` (beside `pom.xml`), .NET `bin`/`obj` (beside a project file), Node.js `node_modules`, Next.js `.next`, Nuxt `.nuxt`/`.output`, SvelteKit `.svelte-kit`, Parcel `.parcel-cache`, Turborepo `.turbo`, Gradle `.gradle`/`build`, CMake `build` (with project and cache markers), and Python `__pycache__`, `.pytest_cache`, `.mypy_cache`, and `.ruff_cache`. Node folders require a sibling `package.json`; Gradle folders require a sibling build script.
- Results lead with the folder and project path, source, size, and modified date on wide windows. Select a folder with its checkbox. Its **•••** menu has **Details**, with the full path, dates, type, file count, and share of the detected size, and **Show in Explorer** (**Show in Finder** on macOS, **Show in file manager** on Linux), which opens the containing folder with this one selected. On Linux desktops whose file manager cannot select items, the containing folder opens instead. Click the Folder, Source, Size, or Modified heading to sort, or use the sort menu, which also offers creation date and type. The search box matches space-separated terms with AND, case-insensitively; `Ctrl+F` / `Cmd+F` focuses it. Type tabs and a **Filters** popover refine source and minimum size; active filters have removable chips. **Details** can also copy the path.
- Nested matches are counted once. Links, Windows reparse points, source control metadata, known system directories, other mounted disks, and unreadable paths are skipped. A candidate containing a link, mount, special file, or read error is marked incomplete and cannot be selected.
- Select folders with the table's header checkbox or row checkboxes, then choose **Review deletion** in the fixed footer. The footer shows total selected size and includes selections hidden by filters in the review. Deletion is permanent and bypasses the Recycle Bin/Trash. Close applications and builds using these folders first. Dependencies may require another download and generated output must be rebuilt.
- Before deleting, the backend checks the root boundary, ancestors, and a fresh inventory against the scanned file types, lengths, and modification/creation timestamps. Changed contents are rejected. Files are removed individually, followed by empty directories; no recursive delete command is used. Locked files or changes during deletion can leave partial results, which are reported. Rescan after any deletion attempt.

Detection is limited to recognized development artifacts; this is not a general browser, operating-system, or arbitrary `cache`/`build`/`dist` folder cleaner. Sizes are logical bytes, not allocated disk space: compression, sparse files, and hard links mean actual space recovered can differ. Checks reduce accidental deletion but are not an OS-level security boundary against concurrent adversarial filesystem changes; file contents are not hashed. The app does not elevate permissions or automatically delete anything.

### Memory cleanup

The **Memory** tab finds developer processes that kept running after the program or terminal that started them closed, such as a dev server whose terminal is gone. The system already frees the memory of a process that exits, and cached memory is available to other programs, so VijiDeck does not offer to "clear" either.

- A scan starts when the tab is first opened and takes a few seconds. It only reads. It covers language runtimes (Node.js, Bun, Deno, Python, Ruby, PHP, Java, .NET), common build tools, and programs built inside a project folder.
- **Likely leftovers** are idle, have no window, use no network, and have run for at least 10 minutes. They are selected for you. **Check first** lists processes with a sign that they may still be in use, such as an open port or a hidden window. These are never selected for you, and each one says why.
- Normal apps, processes with a window, open terminals, services, other users' processes, and whatever started VijiDeck are never listed. The number of programs left out is shown below the results.
- Sizes are private memory, which is what ending the process frees, so they can differ from the Processes view.
- **Review selected** lists every process that would end. After you confirm, everything is scanned again. A leftover that started a new process or shows a new sign of use is left running. Linux and macOS first ask the process to stop and force it after three seconds. Windows ends it directly. The result counts only processes confirmed to have exited.
- **Ignore** hides a program and script from now on; **Restore ignored** brings all of them back. The ignore list stores program and script paths in the local database, never other command arguments.

A program without a window can still be in use by something VijiDeck cannot see, for example a helper talking to an editor through a pipe. Check the list before confirming. On Linux, any process that loaded a display library counts as having a window, because Wayland does not reveal window owners.

### Registry cleanup

On Windows, the **Registry** tab of **Cleanup** lists registry entries that point to files that no longer exist:

- **Uninstall entries, startup entries, app paths** and **Open with programs** of deleted programs.
- **Shared files** and **Remembered app names**: counts and names that Windows kept for deleted files.
- **COM components**, which apps use to work with each other. They are never selected for you. An app that is being repaired or updated may still need them.

Choose **Show** to see the entries of a group, and hover a name for its place in the registry. Apps whose folder or program still exists carry a warning and are not selected either. Removing these entries tidies up lists in Windows. It frees almost no space and does not make the computer faster.

Nothing else in the registry is read or changed. VijiDeck skips entries it cannot judge for certain: files on network, removable, or disconnected drives, files it has no permission to see, and everything in the Windows folder. Apps installed by Windows Installer are left to Windows.

**Review selected** shows the list before anything is removed. VijiDeck then checks each entry again, saves a backup, and removes only what still matches it. Entries for all users need administrator permission; if you refuse, nothing is removed.

**Backups** lists every removal with a **Restore** button. The `.reg` files are stored in `%LOCALAPPDATA%\VijiDeck\registry-backups` and stay there until you delete them. Restoring brings back the entries and their data, but not special permissions that a key may have had.

### Scan performance

The scanner uses a directory-at-a-time work queue with a bounded pool: up to eight workers on SSD/unknown storage, limited by available CPU parallelism, and one worker on recognized rotational disks to avoid excessive seeks. Discovery skips ordinary files using directory-entry types, retains only relevant project marker names, and prunes recognized generated folders from further discovery. Measurement consumes directory-entry metadata instead of making an extra filesystem metadata request for each file. [Rust documents that directory-entry metadata is cached on Windows and file types are usually available without extra system calls.](https://doc.rust-lang.org/std/fs/struct.DirEntry.html) Directory-level parallelism overlaps independent reads; it does not accelerate enumeration of a single flat directory in the same way. [See the parallel traversal discussion in jwalk.](https://docs.rs/jwalk/latest/jwalk/enum.Parallelism.html)

File inventories use relative-path hash maps with shared ownership, reducing path storage, insertion cost, and copying while preserving deletion validation. Progress callbacks are coalesced to roughly ten per second; UI event draining has a frame time budget. Search text is normalized once per candidate, query terms once per edit, and matching/sorting is cached until data or filters change. Only visible table rows are drawn.

A local Windows SSD release-build measurement on 48 projects with 49,152 data files (plus project marker files), using four warm-cache passes, decreased from **4.46–5.62 seconds** before these changes to **0.043–0.054 seconds** afterward. This synthetic fixture is not a whole-disk guarantee; permissions, storage type, cold caches, and directory layout affect results. Rerun the optimized benchmark with:

```sh
cargo test --locked --release cleanup::tests::benchmark_scan -- --ignored --nocapture
```

The benchmark creates its reusable fixture under `target/cleanup-benchmark-data` and verifies folder counts and byte totals. Fixture creation is excluded from timing.

## Platform and data limitations

Socket/process visibility depends on OS permissions. Restricted fields are marked unavailable; socket enumeration errors are shown alongside the scan time. Running as administrator/root may expose more data and allow stopping processes owned by other users. The app never elevates itself automatically.

CPU values need two samples and are per-core, so multithreaded processes can exceed 100%. Each socket owner produces a row; unknown owners remain visible but cannot be stopped. UDP has no TCP connection state. A wildcard bind means all interfaces, not necessarily internet exposure. Remote names, process environment variables, open files, service control, process-tree termination, and firewall editing are not collected or implemented. No process data is sent anywhere.

Process identity uses PID plus the OS-reported start timestamp, whose precision varies by platform. A successful signal request does not guarantee termination; the next scan shows whether sockets remain. A service supervisor may restart a killed process.

## Services

The **Services** tab of **Processes** opens the local service manager. Search matches names,
identifiers, descriptions, state, startup mode, and configuration/command. State
and startup filters work together. Select a service to inspect its identifier,
scope, process ID (when available), and configuration. Hover or focus the icon
buttons for their action names. Auto refresh runs every ten seconds; the refresh
icon retries discovery immediately.

- **Windows:** Lists installed services, including stopped and disabled services.
  Start, stop, restart, pause, and resume depend on each service's capabilities.
  Startup can be Automatic, Manual, or Disabled. Enable sets Automatic; Manual is
  available in the inspector.
- **Linux:** Requires systemd and `systemctl`. System and Current user query their
  respective managers, combining installed service files with loaded/transient
  units. Static, masked, generated, and template units retain their native startup
  states; unsupported startup actions stay disabled. Uninstantiated templates
  cannot be started. Pause/resume is unavailable.
- **macOS:** System lists launch daemons; Current user lists the signed-in GUI
  session's launch agents. Discovery includes standard Apple, local, and user
  plist directories plus jobs loaded into the chosen domain. Start bootstraps an
  unloaded configured job and kickstarts it. Stop unloads it from that domain;
  it may load again at the next login or boot. Restart uses launchd's kickstart
  restart. Enable/disable changes launchd's persistent override. Pause/resume is
  unavailable. A stopped on-demand job is normal. If macOS changes its diagnostic
  inventory format, discovery reports an error and actions remain unavailable.

Startup changes do not immediately start or stop a service. Stop, restart, pause,
and startup changes show a confirmation with the exact service and scope.
VijiDeck re-reads the service before dispatching an action and rejects stale
selections. Actions run in the background and refresh inventory afterward, even
when the action fails. A timeout can leave completion uncertain; refresh and
review the current state before retrying.

System changes often require administrator/root privileges. Windows users can
launch VijiDeck as administrator. Linux uses the current desktop's systemd
authorization policy without a terminal password prompt. macOS system changes
require a process with sufficient privileges. VijiDeck reports access errors;
it does not silently elevate or force operations against protected services.
Other applications and operating-system features can depend on these services.

## Startup apps

On Windows, the **Startup apps** tab of **Processes** lists what starts when you sign in: the
Run registry keys, the Startup folders, and startup tasks of Store apps. Hover a name for its
full command. An entry whose program no longer exists shows **File not found**.

- **Disable** and **Enable** use the same switches as Task Manager and Windows Settings, so
  nothing is deleted and changes also show up there. They apply at the next sign-in and do
  not close or start the app now.
- Entries for **All users** need administrator permission. Windows asks for it on each change.
- VijiDeck reads the entry again before changing it and stops if it changed. Entries managed
  by a policy cannot be changed.
- Scheduled tasks and services can also start programs and are not listed here. Use the
  **Services** tab for services.

## Registry

On Windows, **Registry** shows and edits the whole registry, like Windows' own Registry Editor. Linux and macOS have no registry; their settings are in files.

- Open keys in the tree on the left and see their values on the right. Paste a path into the address field to go there. Short names such as `HKCU\Software` work too.
- Double-click a value to edit it. **New** creates a key or a value. Right-click a key or value for everything else, or use the arrow keys, `Enter`, `F2`, `Delete`, and `F5`.
- **Search** looks through the selected key and everything below it, in key names, value names, and data. It stops after 2,000 results.
- **Undo** takes back the last change. It is offered until your next change, and not for new keys and imports.
- **Export** saves the selected key to a `.reg` file. **Import** adds such a file to the registry after a confirmation. An import can change anything and cannot be undone, so use only files that you trust.

Deleting a key first saves it to `%LOCALAPPDATA%\VijiDeck\registry-edits`. These files stay there until you delete them, and importing one brings the key back. Nothing is deleted when the key cannot be saved completely. Special permissions that a key had are not saved.

Most keys outside `HKEY_CURRENT_USER` are read only without administrator permission. **Open as administrator** opens the same key in a separate window after Windows asks you. Some keys are protected even from administrators.

Before changing or deleting a value, VijiDeck checks that it is still the one you saw, and leaves it alone if another program changed it. Wrong changes can stop Windows or apps from working, so change only what you know.

## System logs

Choose **Logs** in the tool rail to open recent operating system events.

- Windows opens Application logs by default; choose System or Security when needed. Linux opens the current user's journal by default, with system and kernel journals available on systemd. macOS opens unified logs by default, with kernel events available separately.
- Restricted sources show an access prompt with **Grant log access** and **Show accessible logs**. Windows opens a separate, logs-only administrator window after the user accepts the UAC prompt. Linux uses PolicyKit (`pkexec`); macOS uses its administrator authentication dialog for that log query. Cancelling keeps the regular log view available. The app never requests elevation automatically.
- Choose the last 15 minutes, hour, or 24 hours, then refresh. Displays up to 2,000 newest events. Search matches space-separated terms with AND, case-insensitively, across loaded event fields; severity filters also apply to loaded events. Search does not query the entire log history.
- Choose **Calendar range…** to select start and end dates from a calendar and choose each hour. The selected start hour begins at `:00`; the end hour includes events through `:59`. Apply the range to query those local times. **Clear range** removes the calendar filter and returns to the last quick time preset. Choosing any quick time preset also removes the calendar filter.
- Select an event for its full message and raw fields; **Copy event** copies the full event. `Ctrl+F` / `Cmd+F` focuses search and `Ctrl+R` / `Cmd+R` refreshes.
- Reads run in a background worker with a 30-second timeout and 32 MiB output limit; an explicitly approved access request allows up to 120 seconds for authentication. If a busy macOS log exceeds the output limit, choose a shorter time range. The app never modifies logs. macOS private values may be redacted. Empty results can reflect restricted visibility.

Native macOS and Linux runtime verification requires those operating systems; the Windows reader and platform record parsers can be tested locally with `cargo test`. To explicitly query real host logs, run `cargo test logs::tests::reads_host_logs -- --ignored --nocapture`.

## Local preferences

VijiDeck stores port-manager auto-refresh, listening-only filter, protocol, and sorting preferences in a local SQLite database. On Windows it is located at `%LOCALAPPDATA%\VijiDeck\vijideck.sqlite3`; on macOS at `~/Library/Application Support/VijiDeck/vijideck.sqlite3`; and on Linux at `$XDG_DATA_HOME/vijideck/vijideck.sqlite3` (or `~/.local/share/vijideck/vijideck.sqlite3`). The database is created on first launch. If it cannot be opened, the app uses defaults for that session. Screenshot previews do not use the database. Saved profiler sessions are stored in the same database.

Developer tool locations and the most recently completed cleanup disk scan are cached in SQLite. When the corresponding view is first opened, cached tool paths are checked and versions refreshed; cached cleanup folders are revalidated and reclassified, then shown immediately with their previously measured sizes until the background scan remeasures them. A background sync then searches for new results, with a syncing indicator in each view. The first cleanup scan still requires choosing a disk; subsequent sessions rescan that disk when Cleanup is first opened. The dashboard and floating widget do not start port, developer-tool, or cleanup scans. Port scanning starts when Ports is opened, including when auto refresh is paused. Cancelled cleanup scans do not replace the last completed cache. Cleanup selections remain disabled during scanning, and deletion still performs its own fresh validation.

### Docker

Horizontal **Containers**, **Images**, and **Volumes** tabs show inventories from the current Docker context. Images lists repository, tag, full image ID, creation date, and size, including untagged images. An image with several tags can appear in several rows. Volumes lists name, driver, scope, and the daemon's mount point. Images and Volumes each have independent search and auto-refresh controls; Refresh retries the active tab. Switching tabs preserves container filters and Compose expansion and closes any container log stream.

The Containers tab lists running and stopped containers from the Docker CLI's current
context/environment. Docker must be installed on PATH, with a running daemon that
your account can access. The view refreshes every three seconds while open; auto
refresh can be paused, and Refresh retries connection errors.

Compose projects appear as expandable rows with their containers underneath.
Search by project, service, container name, image, status, ID, or port, or select
Running only. Start and Stop work on individual containers or eligible containers
in a whole project. Project actions include all its containers even when a search
hides some children. Start operates on existing containers; it does not recreate
containers or apply Compose dependency ordering.

Delete asks for confirmation and removes the listed containers, including running
ones. Container writable data is lost; images, volumes, and networks are kept.
After deleting a Compose project's containers, use `docker compose up` from the
project directory to recreate them. Command errors are shown in the tool and the
inventory is refreshed after actions, including partially successful actions.

Container rows include a **Logs** button. It opens a resizable bottom drawer with
live stdout and stderr, starting with the last 200 timestamped lines. Toggle
Follow to read older output, Clear to clear the visible buffer, or Close to stop
the stream. History is capped at 2,000 lines; very long lines are split into
bounded chunks. Switching containers or leaving the Docker tool closes the
previous stream. Click Logs again to reconnect an ended stream.

Background inventory refreshes preserve the table, expansion state, scroll
position and enabled controls. Start, Stop and Delete temporarily disable only
mutation actions while their command runs; an action requested during an inventory
scan is queued until that scan completes.

Container actions use egui's bundled play, stop and trash symbols and a classic `>_` terminal icon with
hover tooltips. Compose rows use egui's built-in disclosure arrow. The terminal
button is enabled for running containers and opens `docker exec -it <id> sh` in
a desktop terminal (Konsole/system terminal on Linux, Windows Terminal or
PowerShell on Windows, Terminal on macOS). Exit the shell to leave the session.
Containers without `sh` report that error in the terminal.
