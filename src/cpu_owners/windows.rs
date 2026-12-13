//! Reads the Windows context-switch trace in an elevated helper process.
//!
//! The helper connects back to the app over loopback, proves itself with a token,
//! and then only sends readings. It takes no commands except "pause" and "resume",
//! writes no files, and exits when the app closes the connection.
use super::{
    Owner, Owners,
    tracker::{Busiest, Tracker},
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    hash::{BuildHasher, Hasher},
    io::{BufRead, BufReader, ErrorKind, Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, RecvTimeoutError, Sender},
    },
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{
        CloseHandle, ERROR_ALREADY_EXISTS, ERROR_SUCCESS, INVALID_HANDLE_VALUE, WIN32_ERROR,
    },
    System::{
        Diagnostics::{
            Etw::*,
            ToolHelp::{
                CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First,
                Thread32Next,
            },
        },
        Threading::{ALL_PROCESSOR_GROUPS, GetActiveProcessorCount},
    },
};

pub const HELPER_ARGUMENT: &str = "--vijideck-cpu-trace";
const SESSION: &str = "VijiDeck CPU threads";
const MAX_MESSAGE: usize = 1024 * 1024;
const PAUSE: u8 = b'0';
const RESUME: u8 = b'1';

/// App side: starts the helper and forwards its readings until either side stops.
pub(super) fn run(visible: &AtomicBool, emit: impl Fn(Result<Owners, String>) -> bool) {
    if let Err(error) = receive(visible, &emit) {
        emit(Err(error));
    }
}

fn receive(
    visible: &AtomicBool,
    emit: &impl Fn(Result<Owners, String>) -> bool,
) -> Result<(), String> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(|e| e.to_string())?;
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let token = token();
    launch(port, &token)?;
    let stream = accept(&listener, &token)?;
    drop(listener);
    let mut commands = stream.try_clone().map_err(|e| e.to_string())?;
    let mut reader = BufReader::new(stream);
    let mut sent = None;
    let mut line = Vec::new();
    loop {
        let wanted = visible.load(Ordering::Relaxed);
        if sent != Some(wanted) {
            commands
                .write_all(&[if wanted { RESUME } else { PAUSE }])
                .map_err(|_| stopped())?;
            sent = Some(wanted);
        }
        // A timeout keeps the part of the line that already arrived.
        match read_line(&mut reader, &mut line) {
            Ok(true) => {
                let owners = decode(&line)?;
                line.clear();
                if !emit(Ok(owners)) {
                    return Ok(());
                }
            }
            Ok(false) => return Err(stopped()),
            Err(error) if timed_out(&error) => {}
            Err(_) => return Err(stopped()),
        }
    }
}

fn stopped() -> String {
    "Thread details stopped.".into()
}

fn timed_out(error: &std::io::Error) -> bool {
    matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut)
}

/// Returns `false` when the other side closed the connection.
fn read_line(reader: &mut impl BufRead, line: &mut Vec<u8>) -> std::io::Result<bool> {
    let room = (MAX_MESSAGE.saturating_sub(line.len())) as u64;
    reader.take(room).read_until(b'\n', line)?;
    if line.len() >= MAX_MESSAGE {
        return Err(ErrorKind::InvalidData.into());
    }
    Ok(line.ends_with(b"\n"))
}

/// The standard library seeds each state from the system's random source.
fn token() -> String {
    let part = || {
        std::collections::hash_map::RandomState::new()
            .build_hasher()
            .finish()
    };
    format!("{:016x}{:016x}", part(), part())
}

fn launch(port: u16, token: &str) -> Result<(), String> {
    use crate::elevation::{Failure, is_elevated, run_self};
    if is_elevated() {
        return std::env::current_exe()
            .and_then(|executable| {
                std::process::Command::new(executable)
                    .args([HELPER_ARGUMENT, &port.to_string(), token])
                    .spawn()
            })
            .map(|_| ())
            .map_err(|error| format!("Could not start thread details: {error}"));
    }
    run_self(&format!("{HELPER_ARGUMENT} {port} {token}")).map_err(|failure| match failure {
        Failure::Cancelled => "Administrator permission was not given.".into(),
        Failure::Other(error) => format!("Could not start thread details: {error}"),
    })
}

/// Accepts the first local connection that presents the token.
fn accept(listener: &TcpListener, token: &str) -> Result<TcpStream, String> {
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        match listener.accept() {
            Ok((mut stream, _)) => {
                let mut received = vec![0; token.len()];
                let ready = stream.set_nonblocking(false).is_ok()
                    && stream
                        .set_read_timeout(Some(Duration::from_millis(500)))
                        .is_ok();
                if ready
                    && stream.read_exact(&mut received).is_ok()
                    && received == token.as_bytes()
                    && stream
                        .set_read_timeout(Some(Duration::from_millis(200)))
                        .is_ok()
                {
                    return Ok(stream);
                }
            }
            Err(_) => std::thread::sleep(Duration::from_millis(50)),
        }
    }
    Err("Thread details did not start.".into())
}

fn encode(owners: &Owners) -> String {
    let rows: Vec<_> = owners
        .iter()
        .map(|owner| {
            owner
                .as_ref()
                .map_or(Value::Null, |o| json!([o.pid, o.usage, o.name]))
        })
        .collect();
    format!("{}\n", json!({ "owners": rows }))
}

fn decode(line: &[u8]) -> Result<Owners, String> {
    let invalid = || "Thread details could not be read.".to_owned();
    let value: Value = serde_json::from_slice(line).map_err(|_| invalid())?;
    if let Some(error) = value["error"].as_str() {
        return Err(error.into());
    }
    value["owners"]
        .as_array()
        .ok_or_else(invalid)?
        .iter()
        .map(|row| {
            if row.is_null() {
                return Ok(None);
            }
            let pid = row[0].as_u64().and_then(|pid| u32::try_from(pid).ok());
            match (pid, row[1].as_f64(), row[2].as_str()) {
                (Some(pid), Some(usage), Some(name)) => Ok(Some(Owner {
                    pid,
                    usage: usage as f32,
                    name: name.into(),
                })),
                _ => Err(invalid()),
            }
        })
        .collect()
}

/// Helper side: `arguments` are the ones after [`HELPER_ARGUMENT`].
pub fn run_helper(arguments: &[std::ffi::OsString]) {
    let Some((port, token)) = parse(arguments) else {
        return;
    };
    let Ok(mut stream) = TcpStream::connect((Ipv4Addr::LOCALHOST, port)) else {
        return;
    };
    let Ok(mut commands) = stream.try_clone() else {
        return;
    };
    if stream.write_all(token.as_bytes()).is_err() {
        return;
    }
    let visible = Arc::new(AtomicBool::new(false));
    let quit = Arc::new(AtomicBool::new(false));
    let (shown, closed) = (visible.clone(), quit.clone());
    std::thread::spawn(move || {
        let mut command = [0];
        while matches!(commands.read(&mut command), Ok(1)) {
            shown.store(command[0] == RESUME, Ordering::Relaxed);
        }
        closed.store(true, Ordering::Relaxed);
    });
    while !quit.load(Ordering::Relaxed) {
        if !visible.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(100));
            continue;
        }
        let active = || visible.load(Ordering::Relaxed) && !quit.load(Ordering::Relaxed);
        let result = trace(active, |owners| {
            stream.write_all(encode(owners).as_bytes()).is_ok()
        });
        if let Err(error) = result {
            let _ = stream.write_all(format!("{}\n", json!({ "error": error })).as_bytes());
            return;
        }
    }
}

fn parse(arguments: &[std::ffi::OsString]) -> Option<(u16, String)> {
    let [port, token] = arguments else {
        return None;
    };
    let port = port.to_str()?.parse().ok().filter(|port| *port > 0)?;
    let token = token.to_str()?;
    (token.len() == 32 && token.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then(|| (port, token.to_owned()))
}

/// A running kernel trace. Windows keeps it alive after the process ends, so it
/// must be stopped explicitly.
struct Session(CONTROLTRACE_HANDLE);

#[repr(C)]
struct Properties {
    trace: EVENT_TRACE_PROPERTIES,
    name: [u16; 64],
}

fn properties() -> Properties {
    // SAFETY: Both fields are plain data for which zero is valid.
    let mut properties: Properties = unsafe { std::mem::zeroed() };
    let trace = &mut properties.trace;
    trace.Wnode.BufferSize = std::mem::size_of::<Properties>() as u32;
    trace.Wnode.Flags = WNODE_FLAG_TRACED_GUID;
    trace.Wnode.ClientContext = 1;
    trace.BufferSize = 64;
    trace.MinimumBuffers = 64;
    trace.MaximumBuffers = 256;
    trace.FlushTimer = 1;
    trace.LogFileMode = EVENT_TRACE_REAL_TIME_MODE | EVENT_TRACE_SYSTEM_LOGGER_MODE;
    trace.EnableFlags = EVENT_TRACE_FLAG_CSWITCH | EVENT_TRACE_FLAG_THREAD;
    trace.LoggerNameOffset = std::mem::offset_of!(Properties, name) as u32;
    properties
}

fn session_name() -> Vec<u16> {
    SESSION.encode_utf16().chain(Some(0)).collect()
}

impl Session {
    fn start() -> Result<Self, String> {
        let name = session_name();
        let start = || {
            let mut handle = CONTROLTRACE_HANDLE::default();
            let mut properties = properties();
            // SAFETY: The buffer declares its full size, including room for the name.
            let status =
                unsafe { StartTraceW(&mut handle, name.as_ptr(), &raw mut properties.trace) };
            (status, handle)
        };
        let (mut status, mut handle) = start();
        if status == ERROR_ALREADY_EXISTS {
            // Left behind by a helper that was ended, or used by another VijiDeck.
            stop(CONTROLTRACE_HANDLE::default());
            (status, handle) = start();
        }
        check(status).map(|()| Self(handle))
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        stop(self.0);
    }
}

/// Stops a session by its handle, or by name when the handle is zero.
fn stop(handle: CONTROLTRACE_HANDLE) {
    let session = session_name();
    let name = if handle.Value == 0 {
        session.as_ptr()
    } else {
        std::ptr::null()
    };
    let mut properties = properties();
    // SAFETY: The buffer declares its full size, and a name is NUL-terminated.
    unsafe {
        ControlTraceW(
            handle,
            name,
            &raw mut properties.trace,
            EVENT_TRACE_CONTROL_STOP,
        );
    }
}

fn check(status: WIN32_ERROR) -> Result<(), String> {
    if status == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(format!(
            "Windows could not trace CPU threads: {}",
            std::io::Error::from_raw_os_error(status as i32)
        ))
    }
}

struct Context {
    tracker: Tracker,
    windows: Sender<Busiest>,
}

/// Traces until `active` returns `false` or `emit` fails.
fn trace(active: impl Fn() -> bool, mut emit: impl FnMut(&Owners) -> bool) -> Result<(), String> {
    let session = Session::start()?;
    // Threads that start from here on are reported by the trace itself.
    let threads = threads()?;
    // SAFETY: The function has no preconditions.
    let processors = unsafe { GetActiveProcessorCount(ALL_PROCESSOR_GROUPS) } as usize;
    let (windows, rx) = mpsc::channel();
    let mut context = Box::new(Context {
        tracker: Tracker::new(processors, threads),
        windows,
    });
    let consumer = std::thread::spawn(move || consume(&mut context));
    let mut system = sysinfo::System::new();
    let mut ended = false;
    while active() {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(busiest) => {
                if !emit(&named(&mut system, busiest)) {
                    break;
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                ended = true;
                break;
            }
        }
    }
    // Stopping the session makes the consumer return.
    drop(session);
    let result = consumer.join().map_err(|_| stopped())?;
    if ended {
        result.and(Err(stopped()))
    } else {
        Ok(())
    }
}

/// Blocks while the session runs.
fn consume(context: &mut Context) -> Result<(), String> {
    let mut name = session_name();
    let mut logfile = EVENT_TRACE_LOGFILEW {
        LoggerName: name.as_mut_ptr(),
        Context: (&raw mut *context).cast(),
        ..Default::default()
    };
    logfile.Anonymous1.ProcessTraceMode =
        PROCESS_TRACE_MODE_REAL_TIME | PROCESS_TRACE_MODE_EVENT_RECORD;
    logfile.Anonymous2.EventRecordCallback = Some(record);
    // SAFETY: `name`, `logfile` and `context` outlive ProcessTrace, which runs the
    // callback on this thread only. The handle is closed once.
    unsafe {
        let handle = OpenTraceW(&mut logfile);
        if handle.Value == u64::MAX {
            return Err(format!(
                "Windows could not read CPU threads: {}",
                std::io::Error::last_os_error()
            ));
        }
        let status = ProcessTrace(&handle, 1, std::ptr::null(), std::ptr::null());
        CloseTrace(handle);
        check(status)
    }
}

/// The kernel's thread events, `3d6fa8d1-fe05-11d0-9dda-00c04fd7ba7c`.
const THREAD_EVENTS: u32 = 0x3d6f_a8d1;
const THREAD_START: u8 = 1;
const THREAD_ALREADY_RUNNING: u8 = 3;
const CONTEXT_SWITCH: u8 = 36;

unsafe extern "system" fn record(event: *mut EVENT_RECORD) {
    // SAFETY: Windows passes a valid event whose UserContext is the `Context` given
    // to OpenTraceW. The two values are read only after checking the data length.
    unsafe {
        let event = &*event;
        if event.EventHeader.ProviderId.data1 != THREAD_EVENTS || event.UserDataLength < 8 {
            return;
        }
        let data = event.UserData.cast::<u32>();
        let (first, second) = (data.read_unaligned(), data.add(1).read_unaligned());
        let context = &mut *event.UserContext.cast::<Context>();
        match event.EventHeader.EventDescriptor.Opcode {
            CONTEXT_SWITCH => {
                let flags = u32::from(event.EventHeader.Flags);
                let processor = if flags & EVENT_HEADER_FLAG_PROCESSOR_INDEX != 0 {
                    usize::from(event.BufferContext.Anonymous.ProcessorIndex)
                } else {
                    usize::from(event.BufferContext.Anonymous.Anonymous.ProcessorNumber)
                };
                let time = event.EventHeader.TimeStamp;
                if let Some(busiest) = context.tracker.switched(processor, time, second, first) {
                    let _ = context.windows.send(busiest);
                }
            }
            THREAD_START | THREAD_ALREADY_RUNNING => context.tracker.thread_started(second, first),
            _ => {}
        }
    }
}

/// Maps every thread to its process.
fn threads() -> Result<HashMap<u32, u32>, String> {
    let mut threads = HashMap::new();
    // SAFETY: The entry declares its size and the snapshot is closed once.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return Err(std::io::Error::last_os_error().to_string());
        }
        let mut entry: THREADENTRY32 = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
        let mut more = Thread32First(snapshot, &mut entry);
        while more != 0 {
            threads.insert(entry.th32ThreadID, entry.th32OwnerProcessID);
            more = Thread32Next(snapshot, &mut entry);
        }
        CloseHandle(snapshot);
    }
    Ok(threads)
}

fn named(system: &mut sysinfo::System, busiest: Busiest) -> Owners {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate};
    let pids: Vec<_> = busiest
        .iter()
        .flatten()
        .map(|(pid, _)| Pid::from_u32(*pid))
        .collect();
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&pids),
        true,
        ProcessRefreshKind::nothing(),
    );
    busiest
        .into_iter()
        .map(|owner| {
            owner.map(|(pid, usage)| Owner {
                pid,
                usage,
                name: system
                    .process(Pid::from_u32(pid))
                    .map(|process| process.name().to_string_lossy().into_owned())
                    .filter(|name| is_app(name))
                    .unwrap_or_default(),
            })
        })
        .collect()
}

/// Parts of the Windows kernel appear as processes but have no program behind them.
fn is_app(name: &str) -> bool {
    ![
        "",
        "Idle",
        "System Idle Process",
        "System",
        "Secure System",
        "Registry",
        "Memory Compression",
        "Interrupts",
    ]
    .contains(&name.trim())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readings_survive_the_connection_and_errors_are_reported() {
        let owners = vec![
            Some(Owner {
                pid: 7,
                name: "quote \" and\nline".into(),
                usage: 12.5,
            }),
            None,
        ];
        let line = encode(&owners);
        assert_eq!(line.matches('\n').count(), 1);
        assert_eq!(decode(line.as_bytes()), Ok(owners));
        assert_eq!(decode(br#"{"error":"fixture"}"#), Err("fixture".into()));
        assert!(decode(br#"{"owners":[[1]]}"#).is_err());
        assert!(decode(b"junk").is_err());
    }

    #[test]
    fn accepts_only_the_helper_that_knows_the_token() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let token = token();
        let expected = token.clone();
        let helper = std::thread::spawn(move || {
            let mut stranger = TcpStream::connect(address).unwrap();
            stranger.write_all(&[b'0'; 32]).unwrap();
            let mut helper = TcpStream::connect(address).unwrap();
            helper.write_all(token.as_bytes()).unwrap();
            helper.write_all(b"hello\n").unwrap();
            (stranger, helper)
        });
        let mut reader = BufReader::new(accept(&listener, &expected).unwrap());
        let mut line = Vec::new();
        assert!(read_line(&mut reader, &mut line).unwrap());
        assert_eq!(line, b"hello\n");
        helper.join().unwrap();
    }

    #[test]
    fn helper_arguments_are_validated() {
        let parse = |arguments: &[&str]| {
            let arguments: Vec<_> = arguments.iter().map(Into::into).collect();
            super::parse(&arguments)
        };
        let token = token();
        assert_eq!(token.len(), 32);
        assert!(parse(&["5000", &token]).is_some());
        for invalid in [
            vec!["0", &token],
            vec!["5000", "short"],
            vec!["5000", "zz345678901234567890123456789012"],
            vec!["5000", &token, "extra"],
            vec![],
        ] {
            assert!(parse(&invalid).is_none());
        }
    }

    #[test]
    fn only_real_programs_are_named() {
        let mut system = sysinfo::System::new();
        // PID 4 is the kernel, and the last one is not a valid PID.
        let busiest = vec![
            Some((std::process::id(), 10.0)),
            Some((4, 20.0)),
            Some((u32::MAX - 1, 30.0)),
            None,
        ];
        let owners = named(&mut system, busiest);
        let names: Vec<_> = owners
            .iter()
            .map(|owner| owner.as_ref().map(|owner| !owner.name.is_empty()))
            .collect();
        assert_eq!(names, [Some(true), Some(false), Some(false), None]);
        assert!(is_app("chrome.exe") && !is_app("System") && !is_app(" "));
    }

    #[test]
    fn lists_the_threads_of_this_process() {
        let pid = std::process::id();
        assert!(threads().unwrap().values().any(|owner| *owner == pid));
    }

    /// Runs the whole exchange. Without administrator permission Windows refuses
    /// the trace, and the helper must pass that on.
    #[test]
    fn helper_sends_readings_or_the_reason_it_cannot() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let token = token();
        let arguments = [port.to_string().into(), token.clone().into()];
        let helper = std::thread::spawn(move || run_helper(&arguments));
        let mut stream = accept(&listener, &token).unwrap();
        stream.write_all(&[RESUME]).unwrap();
        let mut reader = BufReader::new(stream);
        let mut line = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(20);
        while !line.ends_with(b"\n") {
            assert!(Instant::now() < deadline, "no answer from the helper");
            match read_line(&mut reader, &mut line) {
                Ok(open) => assert!(open),
                Err(error) => assert!(timed_out(&error), "{error}"),
            }
        }
        let answer = decode(&line);
        if crate::elevation::is_elevated() {
            assert!(answer.unwrap().iter().any(Option::is_some));
        } else {
            assert!(answer.unwrap_err().contains("could not trace"));
        }
        drop(reader);
        helper.join().unwrap();
    }

    /// Needs an administrator terminal: `cargo test traces_a_pinned -- --ignored`.
    #[test]
    #[ignore = "requires administrator permission"]
    fn traces_a_pinned_busy_thread() {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadAffinityMask};
        const PROCESSOR: usize = 1;
        let done = Arc::new(AtomicBool::new(false));
        let stop = done.clone();
        let busy = std::thread::spawn(move || {
            // SAFETY: The pseudo handle refers to this thread.
            unsafe { SetThreadAffinityMask(GetCurrentThread(), 1 << PROCESSOR) };
            while !stop.load(Ordering::Relaxed) {
                std::hint::spin_loop();
            }
        });
        let mut readings = Vec::new();
        trace(
            || true,
            |owners| {
                readings.push(owners[PROCESSOR].clone());
                readings.len() < 4
            },
        )
        .unwrap();
        done.store(true, Ordering::Relaxed);
        busy.join().unwrap();
        println!("{readings:?}");
        let last = readings.last().unwrap().as_ref().unwrap();
        assert_eq!(last.pid, std::process::id());
        assert!(last.usage > 50.0, "{last:?}");
    }
}
