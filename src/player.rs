use std::env;
#[cfg(unix)]
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, OnceLock, RwLock};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::model::Library;
use crate::paths::format_time;
use crate::platform::find_in_path;
use crate::rng::Rng;
use crate::store::SessionState;

/// Playback status does not need to be polled at the animation frame rate.
/// Keeping this independent lets the UI run at 60 fps without flooding mpv.
const STATUS_POLL_INTERVAL: Duration = Duration::from_millis(100);
const IPC_TIMEOUT: Duration = Duration::from_secs(2);
const IPC_START_TIMEOUT: Duration = Duration::from_secs(5);

/// Opt-in diagnostics. Set `GBONDS_PLAYER_LOG=1` to append to
/// `%TEMP%\gbonds-player.log`, or set it to a file path.
fn player_log(message: impl AsRef<str>) {
    let Some(path) = player_log_path() else {
        return;
    };
    let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    else {
        return;
    };
    let _ = writeln!(file, "{}", message.as_ref());
}

fn player_log_path() -> Option<&'static PathBuf> {
    static PATH: OnceLock<Option<PathBuf>> = OnceLock::new();
    PATH.get_or_init(|| {
        let value = env::var_os("GBONDS_PLAYER_LOG")?;
        if value.to_string_lossy() == "1" {
            Some(env::temp_dir().join("gbonds-player.log"))
        } else {
            Some(PathBuf::from(value))
        }
    })
    .as_ref()
}

#[derive(Clone, Debug)]
pub struct PlayerError(pub String);

impl std::fmt::Display for PlayerError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for PlayerError {}

#[derive(Clone, Debug)]
pub struct PlayerStatus {
    pub position: f64,
    pub duration: f64,
    pub error: Option<String>,
}

impl PlayerStatus {
    pub fn position_label(&self) -> String {
        format!(
            "{} / {}",
            format_time(self.position),
            format_time(self.duration)
        )
    }
}

#[derive(Clone, Debug, Default)]
struct BackendState {
    state: String,
    position: f64,
    duration: f64,
    volume: i32,
    error: Option<String>,
}

trait Backend {
    fn name(&self) -> &str;
    fn start(&mut self) -> Result<(), PlayerError>;
    fn play(&mut self, path: &Path) -> Result<(), PlayerError>;
    fn pause(&mut self) -> Result<(), PlayerError>;
    fn resume(&mut self) -> Result<(), PlayerError>;
    fn stop(&mut self) -> Result<(), PlayerError>;
    fn seek(&mut self, position: f64) -> Result<(), PlayerError>;
    fn set_volume(&mut self, volume: i32) -> Result<(), PlayerError>;
    fn snapshot(&mut self) -> Result<BackendState, PlayerError>;
    fn shutdown(&mut self);
}

struct NullBackend {
    reason: String,
    volume: i32,
    state: String,
}

impl NullBackend {
    fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
            volume: 80,
            state: "stopped".to_string(),
        }
    }
}

impl Backend for NullBackend {
    fn name(&self) -> &str {
        "disabled"
    }

    fn start(&mut self) -> Result<(), PlayerError> {
        Ok(())
    }

    fn play(&mut self, _path: &Path) -> Result<(), PlayerError> {
        Err(PlayerError(self.reason.clone()))
    }

    fn pause(&mut self) -> Result<(), PlayerError> {
        Ok(())
    }

    fn resume(&mut self) -> Result<(), PlayerError> {
        Ok(())
    }

    fn stop(&mut self) -> Result<(), PlayerError> {
        self.state = "stopped".to_string();
        Ok(())
    }

    fn seek(&mut self, _position: f64) -> Result<(), PlayerError> {
        Ok(())
    }

    fn set_volume(&mut self, volume: i32) -> Result<(), PlayerError> {
        self.volume = volume.clamp(0, 100);
        Ok(())
    }

    fn snapshot(&mut self) -> Result<BackendState, PlayerError> {
        Ok(BackendState {
            state: self.state.clone(),
            position: 0.0,
            duration: 0.0,
            volume: self.volume,
            error: Some(self.reason.clone()),
        })
    }

    fn shutdown(&mut self) {}
}

#[cfg(any(unix, windows))]
struct MpvBackend {
    volume: i32,
    audio_output: Option<String>,
    process: Option<Child>,
    ipc: Option<MpvIpc>,
    ipc_path: Option<PathBuf>,
    observed: Arc<RwLock<BackendState>>,
    started: bool,
    /// Windows kills every process in this job when the job handle closes. The
    /// handle is owned by gbonds, so closing the console window, killing the
    /// process, or crashing closes the handle and stops mpv with it.
    #[cfg(windows)]
    job: Option<win_job::KillOnClose>,
}

#[cfg(not(any(unix, windows)))]
struct MpvBackend {
    reason: String,
}

/// A duplex named-pipe client using overlapped I/O. Windows serializes
/// synchronous operations on a pipe handle: a blocking `ReadFile` prevents
/// `WriteFile` from completing, which deadlocks an IPC client that reads and
/// writes at the same time. Overlapped operations do not have that problem.
#[cfg(windows)]
mod win_pipe {
    use std::io::{self, Read, Write};
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use std::sync::Arc;

    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_BROKEN_PIPE, ERROR_IO_PENDING, ERROR_OPERATION_ABORTED,
        GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, ReadFile, WriteFile, FILE_FLAG_OVERLAPPED, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::Threading::{CreateEventW, ResetEvent, WaitForSingleObject};
    use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

    const WRITE_TIMEOUT: u32 = 2_000;

    pub struct Pipe {
        handle: HANDLE,
        read_event: HANDLE,
        write_event: HANDLE,
    }

    // The read and write halves are used from two threads at once, but each
    // half owns its event and issues only one overlapped operation at a time.
    unsafe impl Send for Pipe {}
    unsafe impl Sync for Pipe {}

    impl Pipe {
        pub fn connect(path: &Path) -> io::Result<Arc<Self>> {
            let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
            wide.push(0);
            let handle = unsafe {
                CreateFileW(
                    wide.as_ptr(),
                    GENERIC_READ | GENERIC_WRITE,
                    0,
                    std::ptr::null(),
                    OPEN_EXISTING,
                    FILE_FLAG_OVERLAPPED,
                    std::ptr::null_mut(),
                )
            };
            if handle == INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error());
            }
            let read_event = match create_event() {
                Ok(event) => event,
                Err(error) => {
                    unsafe { CloseHandle(handle) };
                    return Err(error);
                }
            };
            let write_event = match create_event() {
                Ok(event) => event,
                Err(error) => {
                    unsafe {
                        CloseHandle(read_event);
                        CloseHandle(handle);
                    }
                    return Err(error);
                }
            };
            Ok(Arc::new(Self {
                handle,
                read_event,
                write_event,
            }))
        }

        fn read(&self, buffer: &mut [u8]) -> io::Result<usize> {
            if buffer.is_empty() {
                return Ok(0);
            }
            unsafe { ResetEvent(self.read_event) };
            let mut overlapped = empty_overlapped(self.read_event);
            let mut transferred = 0u32;
            let ok = unsafe {
                ReadFile(
                    self.handle,
                    buffer.as_mut_ptr(),
                    buffer.len().min(u32::MAX as usize) as u32,
                    &mut transferred,
                    &mut overlapped,
                )
            };
            if ok != 0 {
                return Ok(transferred as usize);
            }
            let error = unsafe { GetLastError() };
            if error == ERROR_BROKEN_PIPE {
                return Ok(0);
            }
            if error != ERROR_IO_PENDING {
                return Err(io::Error::from_raw_os_error(error as i32));
            }
            match self.wait(&mut overlapped, self.read_event, u32::MAX)? {
                Some(count) => Ok(count as usize),
                None => Ok(0),
            }
        }

        fn write(&self, buffer: &[u8]) -> io::Result<usize> {
            if buffer.is_empty() {
                return Ok(0);
            }
            unsafe { ResetEvent(self.write_event) };
            let mut overlapped = empty_overlapped(self.write_event);
            let mut transferred = 0u32;
            let ok = unsafe {
                WriteFile(
                    self.handle,
                    buffer.as_ptr(),
                    buffer.len().min(u32::MAX as usize) as u32,
                    &mut transferred,
                    &mut overlapped,
                )
            };
            if ok != 0 {
                return Ok(transferred as usize);
            }
            let error = unsafe { GetLastError() };
            if error != ERROR_IO_PENDING {
                if error == ERROR_BROKEN_PIPE {
                    return Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "mpv closed the IPC pipe",
                    ));
                }
                return Err(io::Error::from_raw_os_error(error as i32));
            }
            match self.wait(&mut overlapped, self.write_event, WRITE_TIMEOUT)? {
                Some(count) => Ok(count as usize),
                None => Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "mpv is not reading the IPC pipe",
                )),
            }
        }

        /// Waits for an overlapped operation to finish. `None` means the pipe
        /// was closed while the operation was pending. The `OVERLAPPED` lives
        /// on the caller's stack, so this never returns while the kernel may
        /// still touch it.
        fn wait(
            &self,
            overlapped: &mut OVERLAPPED,
            event: HANDLE,
            timeout: u32,
        ) -> io::Result<Option<u32>> {
            let mut wait = unsafe { WaitForSingleObject(event, timeout) };
            if wait != WAIT_OBJECT_0 {
                // Cancel and wait for completion before the stack OVERLAPPED
                // goes out of scope.
                unsafe { CancelIoEx(self.handle, overlapped) };
                wait = unsafe { WaitForSingleObject(event, u32::MAX) };
                if wait != WAIT_OBJECT_0 {
                    return Err(io::Error::other(format!(
                        "named pipe I/O did not complete (wait {wait})"
                    )));
                }
                return match timeout {
                    u32::MAX => Ok(None),
                    _ => Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "named pipe I/O timed out",
                    )),
                };
            }
            let mut transferred = 0u32;
            let ok = unsafe { GetOverlappedResult(self.handle, overlapped, &mut transferred, 0) };
            if ok == 0 {
                let error = unsafe { GetLastError() };
                if error == ERROR_BROKEN_PIPE || error == ERROR_OPERATION_ABORTED {
                    return Ok(None);
                }
                return Err(io::Error::from_raw_os_error(error as i32));
            }
            Ok(Some(transferred))
        }
    }

    impl Drop for Pipe {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.handle);
                CloseHandle(self.read_event);
                CloseHandle(self.write_event);
            }
        }
    }

    fn create_event() -> io::Result<HANDLE> {
        let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        if event.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(event)
    }

    fn empty_overlapped(event: HANDLE) -> OVERLAPPED {
        let mut overlapped = unsafe { std::mem::zeroed::<OVERLAPPED>() };
        overlapped.hEvent = event;
        overlapped
    }

    pub struct Reader(pub Arc<Pipe>);

    impl Read for Reader {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            self.0.read(buffer)
        }
    }

    pub struct Writer(pub Arc<Pipe>);

    impl Write for Writer {
        fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
            self.0.write(buffer)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
}

/// A Win32 Job Object configured to terminate its processes when the handle
/// closes. gbonds assigns mpv right after spawning it, so mpv cannot outlive
/// the player even when the console window is closed abruptly and no Rust
/// destructor runs.
#[cfg(windows)]
mod win_job {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };

    pub struct KillOnClose {
        handle: HANDLE,
    }

    // The job handle is only passed to kernel calls, which accept it from any
    // thread. mpv is assigned once from the backend thread.
    unsafe impl Send for KillOnClose {}
    unsafe impl Sync for KillOnClose {}

    impl KillOnClose {
        pub fn new() -> Option<Self> {
            let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
            if handle.is_null() {
                return None;
            }
            let mut info = unsafe { std::mem::zeroed::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() };
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let configured = unsafe {
                SetInformationJobObject(
                    handle,
                    JobObjectExtendedLimitInformation,
                    &info as *const _ as *const c_void,
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                )
            };
            if configured == 0 {
                unsafe { CloseHandle(handle) };
                return None;
            }
            Some(Self { handle })
        }

        pub fn assign(&self, process: &impl AsRawHandle) -> bool {
            unsafe { AssignProcessToJobObject(self.handle, process.as_raw_handle() as HANDLE) != 0 }
        }
    }

    impl Drop for KillOnClose {
        fn drop(&mut self) {
            unsafe { CloseHandle(self.handle) };
        }
    }
}

/// mpv JSON IPC over a platform transport: a Unix socket on Unix and a named
/// pipe on Windows. mpv pushes observed properties as events, so the UI reads
/// a cached snapshot instead of polling. Writes are queued to a dedicated
/// thread and are never allowed to block the UI.
struct MpvIpc {
    writer: SyncSender<Vec<u8>>,
    lines: Receiver<String>,
    request_id: u64,
}

impl MpvIpc {
    #[cfg(unix)]
    fn connect(path: &Path, state: Arc<RwLock<BackendState>>) -> std::io::Result<Self> {
        let writer = std::os::unix::net::UnixStream::connect(path)?;
        let reader = BufReader::new(writer.try_clone()?);
        Ok(Self::from_parts(writer, reader, state))
    }

    #[cfg(windows)]
    fn connect(path: &Path, state: Arc<RwLock<BackendState>>) -> std::io::Result<Self> {
        let pipe = win_pipe::Pipe::connect(path)?;
        let reader = BufReader::new(win_pipe::Reader(pipe.clone()));
        let writer = win_pipe::Writer(pipe);
        Ok(Self::from_parts(writer, reader, state))
    }

    fn from_parts(
        writer: impl Write + Send + 'static,
        reader: impl BufRead + Send + 'static,
        state: Arc<RwLock<BackendState>>,
    ) -> Self {
        let (queue, pending) = mpsc::sync_channel::<Vec<u8>>(64);
        let _ = thread::Builder::new()
            .name("gbonds-mpv-write".to_string())
            .spawn(move || {
                let mut writer = writer;
                for bytes in pending {
                    if let Err(error) = writer.write_all(&bytes) {
                        player_log(format!("mpv IPC write failed: {error}"));
                        break;
                    }
                }
            });

        let (sender, lines) = mpsc::channel();
        let _ = thread::Builder::new()
            .name("gbonds-mpv-read".to_string())
            .spawn(move || {
                for line in reader.lines() {
                    let line = match line {
                        Ok(line) => line,
                        Err(error) => {
                            player_log(format!("mpv IPC read failed: {error}"));
                            break;
                        }
                    };
                    let Ok(message) = serde_json::from_str::<Value>(line.trim()) else {
                        continue;
                    };
                    match message.get("event").and_then(Value::as_str) {
                        Some("property-change") => {
                            observe_property(&state, &message);
                            continue;
                        }
                        Some("start-file") => {
                            if let Ok(mut state) = state.write() {
                                state.error = None;
                            }
                        }
                        Some("end-file") => {
                            if message.get("reason").and_then(Value::as_str) == Some("error") {
                                if let Ok(mut state) = state.write() {
                                    state.state = "error".to_string();
                                    state.error =
                                        Some("mpv could not open or decode this file.".to_string());
                                }
                            }
                            continue;
                        }
                        _ => {}
                    }
                    if message.get("request_id").is_none() {
                        continue;
                    }
                    if sender.send(line).is_err() {
                        break;
                    }
                }
            });
        Self {
            writer: queue,
            lines,
            request_id: 0,
        }
    }

    fn send(&mut self, command: Vec<Value>) -> Result<(), PlayerError> {
        self.write_raw(json!({ "command": command }))
    }

    #[allow(dead_code)]
    fn request(&mut self, command: Vec<Value>) -> Result<Value, PlayerError> {
        self.request_id += 1;
        let request_id = self.request_id;
        let payload = json!({
            "command": command,
            "request_id": request_id,
        });
        self.write_raw(payload)?;

        let deadline = Instant::now() + IPC_TIMEOUT;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(PlayerError("mpv IPC request timed out.".to_string()));
            }
            let line = match self.lines.recv_timeout(remaining) {
                Ok(line) => line,
                Err(RecvTimeoutError::Timeout) => {
                    return Err(PlayerError("mpv IPC request timed out.".to_string()))
                }
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(PlayerError("mpv closed the IPC connection.".to_string()))
                }
            };
            let Ok(message) = serde_json::from_str::<Value>(line.trim()) else {
                continue;
            };
            if message.get("request_id").and_then(Value::as_u64) != Some(request_id) {
                continue;
            }
            if message.get("error").and_then(Value::as_str) != Some("success") {
                let error = message
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("mpv error");
                return Err(PlayerError(error.to_string()));
            }
            return Ok(message.get("data").cloned().unwrap_or(Value::Null));
        }
    }

    fn write_raw(&mut self, payload: Value) -> Result<(), PlayerError> {
        let mut bytes = payload.to_string().into_bytes();
        bytes.push(b'\n');
        match self.writer.try_send(bytes) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(_)) => Err(PlayerError("mpv is not responding.".to_string())),
            Err(TrySendError::Disconnected(_)) => {
                Err(PlayerError("mpv closed the IPC connection.".to_string()))
            }
        }
    }
}

/// mpv pushes observed properties as events. Keeping the latest values here
/// means the UI never has to wait for a chain of get_property requests, which
/// is what made an unresponsive mpv freeze the whole interface.
fn observe_property(state: &Arc<RwLock<BackendState>>, message: &Value) {
    let Some(name) = message.get("name").and_then(Value::as_str) else {
        return;
    };
    let data = message.get("data").unwrap_or(&Value::Null);
    let Ok(mut state) = state.write() else {
        return;
    };
    match name {
        "idle-active" => {
            player_log(format!("idle-active {data}"));
            if data.as_bool().unwrap_or(false) {
                state.state = "stopped".to_string();
                state.position = 0.0;
                state.duration = 0.0;
            } else if state.state == "stopped" {
                state.state = "playing".to_string();
            }
        }
        "pause" => {
            player_log(format!("pause {data}"));
            if data.as_bool().unwrap_or(false) {
                state.state = "paused".to_string();
            } else if state.state != "stopped" {
                state.state = "playing".to_string();
            }
        }
        "time-pos" => state.position = data.as_f64().unwrap_or(0.0).max(0.0),
        "duration" => state.duration = data.as_f64().unwrap_or(0.0).max(0.0),
        "volume" => {
            if let Some(volume) = data.as_f64() {
                state.volume = (volume.round() as i32).clamp(0, 100);
            }
        }
        _ => {}
    }
}

#[cfg(any(unix, windows))]
impl MpvBackend {
    fn new(volume: i32, audio_output: Option<String>) -> Self {
        let volume = volume.clamp(0, 100);
        Self {
            volume,
            audio_output,
            process: None,
            ipc: None,
            ipc_path: None,
            observed: Arc::new(RwLock::new(BackendState {
                state: "stopped".to_string(),
                volume,
                ..Default::default()
            })),
            started: false,
            #[cfg(windows)]
            job: None,
        }
    }

    fn process_alive(&mut self) -> bool {
        match self.process.as_mut() {
            Some(process) => matches!(process.try_wait(), Ok(None)),
            None => false,
        }
    }

    fn command(&mut self, command: Vec<Value>) -> Result<(), PlayerError> {
        if !self.started {
            return Err(PlayerError("mpv is not running.".to_string()));
        }
        let Some(ipc) = self.ipc.as_mut() else {
            return Err(PlayerError("mpv IPC is not connected.".to_string()));
        };
        ipc.send(command)
    }
}

/// Returns the mpv IPC endpoint for this process. Unix uses a runtime socket;
/// Windows uses a named pipe with the same process-unique name.
#[cfg(unix)]
fn mpv_ipc_path() -> PathBuf {
    let runtime = env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|path| path.is_dir())
        .unwrap_or_else(env::temp_dir);
    let mut path = runtime.join(format!("gbonds-{}.sock", std::process::id()));
    if path.to_string_lossy().len() > 100 {
        path = env::temp_dir().join(format!("gbonds-{}.sock", std::process::id()));
    }
    path
}

#[cfg(windows)]
fn mpv_ipc_path() -> PathBuf {
    PathBuf::from(format!(r"\\.\pipe\gbonds-{}", std::process::id()))
}

#[cfg(unix)]
fn remove_ipc_path(path: &Path) {
    let _ = fs::remove_file(path);
}

#[cfg(windows)]
fn remove_ipc_path(_path: &Path) {}

/// `canonicalize` returns verbatim `\\?\` paths on Windows. Some mpv builds
/// handle those poorly, and the library already stores absolute paths, so
/// avoid the prefix there. On Unix canonicalization keeps symlinked files
/// working exactly as before.
fn playback_path(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
        }
    }
    #[cfg(not(windows))]
    {
        path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
    }
}

#[cfg(any(unix, windows))]
impl Backend for MpvBackend {
    fn name(&self) -> &str {
        "mpv"
    }

    fn start(&mut self) -> Result<(), PlayerError> {
        if self.started && self.process_alive() {
            return Ok(());
        }
        self.shutdown();
        let Some(mpv) = find_in_path("mpv") else {
            return Err(PlayerError(
                "mpv is not installed. Install mpv to enable playback.".to_string(),
            ));
        };

        let ipc_path = mpv_ipc_path();
        remove_ipc_path(&ipc_path);
        player_log(format!(
            "starting mpv={} ipc={}",
            mpv.display(),
            ipc_path.display()
        ));

        #[cfg(windows)]
        {
            self.job = win_job::KillOnClose::new();
        }

        let mut command = Command::new(mpv);
        command.args([
            "--no-video",
            "--no-terminal",
            "--really-quiet",
            "--idle=yes",
            "--keep-open=no",
            "--audio-display=no",
            "--force-window=no",
            &format!("--volume={}", self.volume),
            &format!("--input-ipc-server={}", ipc_path.display()),
        ]);
        if let Some(audio_output) = &self.audio_output {
            command.arg(format!("--ao={audio_output}"));
        }
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // If gbonds dies without running its shutdown path (terminal closed,
        // SIGKILL, panic), Linux should take mpv down with it instead of
        // leaving an orphaned player in the background. Windows uses the
        // kill-on-close job object above for the same guarantee.
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::process::CommandExt;
            let parent = std::process::id() as libc::pid_t;
            unsafe {
                command.pre_exec(move || {
                    if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGHUP) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    // The parent can die between fork and prctl; close that
                    // race by checking the reparented pid immediately.
                    if libc::getppid() != parent {
                        libc::_exit(1);
                    }
                    Ok(())
                });
            }
        }
        let child = command
            .spawn()
            .map_err(|error| PlayerError(format!("Cannot start mpv: {error}")))?;
        player_log(format!("mpv started (pid {})", child.id()));
        #[cfg(windows)]
        {
            match self.job.as_ref() {
                Some(job) if job.assign(&child) => player_log("mpv assigned to kill-on-close job"),
                Some(_) => player_log("could not assign mpv to the kill-on-close job"),
                None => player_log("could not create the mpv kill-on-close job"),
            }
        }
        self.process = Some(child);
        self.ipc_path = Some(ipc_path.clone());
        if let Ok(mut observed) = self.observed.write() {
            observed.state = "stopped".to_string();
            observed.position = 0.0;
            observed.duration = 0.0;
            observed.volume = self.volume;
            observed.error = None;
        }

        let deadline = Instant::now() + IPC_START_TIMEOUT;
        while Instant::now() < deadline {
            if let Some(process) = self.process.as_mut() {
                if let Ok(Some(status)) = process.try_wait() {
                    player_log(format!("mpv exited during startup: {status}"));
                    self.shutdown();
                    return Err(PlayerError(format!(
                        "mpv exited during startup ({status}). Check your audio setup."
                    )));
                }
            }
            match MpvIpc::connect(&ipc_path, self.observed.clone()) {
                Ok(mut ipc) => {
                    // Push, rather than poll: the UI reads the latest values
                    // from the shared state and never waits for mpv.
                    for (id, property) in ["idle-active", "pause", "time-pos", "duration", "volume"]
                        .into_iter()
                        .enumerate()
                    {
                        let _ =
                            ipc.send(vec![json!("observe_property"), json!(id), json!(property)]);
                    }
                    self.ipc = Some(ipc);
                    self.started = true;
                    player_log("mpv IPC connected");
                    self.set_volume(self.volume)?;
                    return Ok(());
                }
                Err(_) => thread::sleep(Duration::from_millis(30)),
            }
        }
        self.shutdown();
        player_log("mpv IPC connection timed out");
        Err(PlayerError(
            "Could not connect to mpv IPC. Check that mpv starts correctly.".to_string(),
        ))
    }

    fn play(&mut self, path: &Path) -> Result<(), PlayerError> {
        self.start()?;
        let path = playback_path(path);
        player_log(format!("loadfile {}", path.display()));
        let path = path.to_string_lossy().to_string();
        self.command(vec![json!("loadfile"), json!(path), json!("replace")])?;
        self.command(vec![json!("set_property"), json!("pause"), json!(false)])?;
        self.command(vec![json!("set_property"), json!("mute"), json!(false)])?;
        self.command(vec![
            json!("set_property"),
            json!("volume"),
            json!(self.volume),
        ])?;
        if let Ok(mut observed) = self.observed.write() {
            observed.state = "playing".to_string();
            observed.position = 0.0;
            observed.duration = 0.0;
            observed.error = None;
        }
        Ok(())
    }

    fn pause(&mut self) -> Result<(), PlayerError> {
        player_log("pause");
        self.command(vec![json!("set_property"), json!("pause"), json!(true)])
    }

    fn resume(&mut self) -> Result<(), PlayerError> {
        player_log("resume");
        self.command(vec![json!("set_property"), json!("pause"), json!(false)])
    }

    fn stop(&mut self) -> Result<(), PlayerError> {
        if self.started {
            player_log("stop");
            let _ = self.command(vec![json!("stop")]);
        }
        Ok(())
    }

    fn seek(&mut self, position: f64) -> Result<(), PlayerError> {
        player_log(format!("seek {position:.1}"));
        self.command(vec![
            json!("seek"),
            json!(position.max(0.0)),
            json!("absolute"),
        ])
    }

    fn set_volume(&mut self, volume: i32) -> Result<(), PlayerError> {
        self.volume = volume.clamp(0, 100);
        if self.started {
            let _ = self.command(vec![
                json!("set_property"),
                json!("volume"),
                json!(self.volume),
            ]);
        }
        Ok(())
    }

    fn snapshot(&mut self) -> Result<BackendState, PlayerError> {
        if !self.started {
            return Ok(BackendState {
                state: "stopped".to_string(),
                volume: self.volume,
                ..Default::default()
            });
        }
        if !self.process_alive() {
            self.started = false;
            player_log("mpv exited");
            return Ok(BackendState {
                state: "error".to_string(),
                volume: self.volume,
                error: Some("mpv exited.".to_string()),
                ..Default::default()
            });
        }
        let mut snapshot = self
            .observed
            .read()
            .map(|state| state.clone())
            .unwrap_or_default();
        if snapshot.volume == 0 {
            snapshot.volume = self.volume;
        }
        Ok(snapshot)
    }

    fn shutdown(&mut self) {
        if self.started {
            let _ = self.command(vec![json!("quit")]);
        }
        self.ipc = None;
        self.started = false;
        if let Some(child) = self.process.as_mut() {
            let deadline = Instant::now() + Duration::from_millis(1500);
            loop {
                match child.try_wait() {
                    Ok(Some(_)) => break,
                    Ok(None) if Instant::now() < deadline => {
                        thread::sleep(Duration::from_millis(20));
                    }
                    _ => {
                        let _ = child.kill();
                        let _ = child.wait();
                        break;
                    }
                }
            }
        }
        self.process = None;
        if let Some(path) = self.ipc_path.take() {
            remove_ipc_path(&path);
        }
        #[cfg(windows)]
        {
            // Dropping the handle also terminates any process still assigned
            // to the job, which is the last line of defence against orphans.
            self.job = None;
        }
    }
}

#[cfg(any(unix, windows))]
impl Drop for MpvBackend {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(not(any(unix, windows)))]
impl Backend for MpvBackend {
    fn name(&self) -> &str {
        "unavailable"
    }
    fn start(&mut self) -> Result<(), PlayerError> {
        Err(PlayerError(self.reason.clone()))
    }
    fn play(&mut self, _path: &Path) -> Result<(), PlayerError> {
        Err(PlayerError(self.reason.clone()))
    }
    fn pause(&mut self) -> Result<(), PlayerError> {
        Ok(())
    }
    fn resume(&mut self) -> Result<(), PlayerError> {
        Ok(())
    }
    fn stop(&mut self) -> Result<(), PlayerError> {
        Ok(())
    }
    fn seek(&mut self, _position: f64) -> Result<(), PlayerError> {
        Ok(())
    }
    fn set_volume(&mut self, _volume: i32) -> Result<(), PlayerError> {
        Ok(())
    }
    fn snapshot(&mut self) -> Result<BackendState, PlayerError> {
        Ok(BackendState::default())
    }
    fn shutdown(&mut self) {}
}

enum BackendImpl {
    Mpv(MpvBackend),
    Null(NullBackend),
}

impl BackendImpl {
    fn name(&self) -> &str {
        match self {
            BackendImpl::Mpv(backend) => backend.name(),
            BackendImpl::Null(backend) => backend.name(),
        }
    }

    fn start(&mut self) -> Result<(), PlayerError> {
        match self {
            BackendImpl::Mpv(backend) => backend.start(),
            BackendImpl::Null(backend) => backend.start(),
        }
    }

    fn play(&mut self, path: &Path) -> Result<(), PlayerError> {
        match self {
            BackendImpl::Mpv(backend) => backend.play(path),
            BackendImpl::Null(backend) => backend.play(path),
        }
    }

    fn pause(&mut self) -> Result<(), PlayerError> {
        match self {
            BackendImpl::Mpv(backend) => backend.pause(),
            BackendImpl::Null(backend) => backend.pause(),
        }
    }

    fn resume(&mut self) -> Result<(), PlayerError> {
        match self {
            BackendImpl::Mpv(backend) => backend.resume(),
            BackendImpl::Null(backend) => backend.resume(),
        }
    }

    fn stop(&mut self) -> Result<(), PlayerError> {
        match self {
            BackendImpl::Mpv(backend) => backend.stop(),
            BackendImpl::Null(backend) => backend.stop(),
        }
    }

    fn seek(&mut self, position: f64) -> Result<(), PlayerError> {
        match self {
            BackendImpl::Mpv(backend) => backend.seek(position),
            BackendImpl::Null(backend) => backend.seek(position),
        }
    }

    fn set_volume(&mut self, volume: i32) -> Result<(), PlayerError> {
        match self {
            BackendImpl::Mpv(backend) => backend.set_volume(volume),
            BackendImpl::Null(backend) => backend.set_volume(volume),
        }
    }

    fn snapshot(&mut self) -> Result<BackendState, PlayerError> {
        match self {
            BackendImpl::Mpv(backend) => backend.snapshot(),
            BackendImpl::Null(backend) => backend.snapshot(),
        }
    }

    fn shutdown(&mut self) {
        match self {
            BackendImpl::Mpv(backend) => backend.shutdown(),
            BackendImpl::Null(backend) => backend.shutdown(),
        }
    }
}

fn make_backend(volume: i32) -> BackendImpl {
    let name = env::var("GBONDS_BACKEND")
        .or_else(|_| env::var("TUI_PLAYER_BACKEND"))
        .unwrap_or_else(|_| "mpv".to_string())
        .to_lowercase();
    if matches!(name.as_str(), "none" | "null" | "dummy" | "off") {
        return BackendImpl::Null(NullBackend::new(
            "Audio backend disabled (GBONDS_BACKEND/TUI_PLAYER_BACKEND).",
        ));
    }
    if name != "mpv" {
        return BackendImpl::Null(NullBackend::new(format!("Unknown audio backend: {name}")));
    }
    #[cfg(any(unix, windows))]
    {
        let audio_output = env::var("GBONDS_MPV_AO")
            .or_else(|_| env::var("TUI_MPV_AO"))
            .ok();
        BackendImpl::Mpv(MpvBackend::new(volume, audio_output))
    }
    #[cfg(not(any(unix, windows)))]
    {
        BackendImpl::Null(NullBackend::new(
            "mpv playback is supported on Unix and Windows in this build.",
        ))
    }
}

pub struct Player {
    library: Arc<RwLock<Library>>,
    backend: BackendImpl,
    pub queue: Vec<String>,
    pub queue_index: i64,
    pub current_id: Option<String>,
    pub shuffle: bool,
    pub repeat: String,
    pub volume: i32,
    state: String,
    position: f64,
    duration: f64,
    resume_position: Option<f64>,
    pending_seek: Option<f64>,
    started: bool,
    saw_playing: bool,
    idle_since: Option<Instant>,
    last_poll: Instant,
    pub last_error: Option<String>,
    rng: Rng,
}

impl Player {
    pub fn new(library: Arc<RwLock<Library>>, volume: i32) -> Self {
        let mut rng = Rng::from_time();
        let mut queue = Vec::new();
        rng.shuffle(&mut queue);
        Self {
            library,
            backend: make_backend(volume),
            queue,
            queue_index: -1,
            current_id: None,
            shuffle: false,
            repeat: "off".to_string(),
            volume: volume.clamp(0, 100),
            state: "stopped".to_string(),
            position: 0.0,
            duration: 0.0,
            resume_position: None,
            pending_seek: None,
            started: false,
            saw_playing: false,
            idle_since: None,
            last_poll: Instant::now() - STATUS_POLL_INTERVAL,
            last_error: None,
            rng,
        }
    }

    pub fn backend_name(&self) -> &str {
        self.backend.name()
    }

    pub fn status(&self) -> PlayerStatus {
        PlayerStatus {
            position: self.position,
            duration: self.duration,
            error: self.last_error.clone(),
        }
    }

    pub fn state(&self) -> &str {
        &self.state
    }

    pub fn position(&self) -> f64 {
        self.position
    }

    pub fn duration(&self) -> f64 {
        self.duration
    }

    pub fn current_track(&self) -> Option<crate::model::Track> {
        let id = self.current_id.as_ref()?;
        self.library.read().ok()?.find(id).cloned()
    }

    fn track_path(&self, id: &str) -> Result<(PathBuf, f64), PlayerError> {
        let library = self
            .library
            .read()
            .map_err(|_| PlayerError("Library lock is poisoned.".to_string()))?;
        let track = library
            .find(id)
            .ok_or_else(|| PlayerError(format!("Track {id} was not found.")))?;
        let filepath = track
            .filepath
            .as_ref()
            .ok_or_else(|| PlayerError("This track has no file path.".to_string()))?;
        let path = PathBuf::from(filepath);
        if !path.is_file() {
            return Err(PlayerError(format!("File not found: {}", path.display())));
        }
        Ok((path, track.duration_seconds()))
    }

    fn ensure_started(&mut self) -> Result<(), PlayerError> {
        if self.started {
            return Ok(());
        }
        self.backend.start()?;
        self.started = true;
        self.backend.set_volume(self.volume)?;
        Ok(())
    }

    fn play_current(&mut self) -> Result<(), PlayerError> {
        let Some(current_id) = self.current_id.clone() else {
            return Err(PlayerError("There is no current track.".to_string()));
        };
        let (path, duration) = self.track_path(&current_id)?;
        self.ensure_started()?;
        self.backend.play(&path)?;
        self.state = "playing".to_string();
        self.duration = duration;
        let resume = self.resume_position.take().unwrap_or(0.0);
        if resume > 0.25 {
            let target = if duration > 0.0 {
                resume.min((duration - 0.25).max(0.0))
            } else {
                resume
            };
            // mpv rejects seek immediately after loadfile, before the file is
            // ready. Keep the target here and apply it from `tick` once mpv
            // reports a duration (meaning the file is loaded).
            self.pending_seek = Some(target);
            self.position = target;
        } else {
            self.pending_seek = None;
            self.position = 0.0;
        }
        self.saw_playing = false;
        self.idle_since = None;
        self.last_error = None;
        Ok(())
    }

    /// Restore queue, modes and a paused position without starting mpv. The
    /// first press of pause/resume loads the track at `position`; until then
    /// the process stays absent and the UI can still show the last track.
    pub fn restore_session(&mut self, session: &SessionState) {
        self.queue = {
            let library = self.library.read();
            session
                .queue
                .iter()
                .filter(|id| {
                    library
                        .as_ref()
                        .ok()
                        .and_then(|library| library.find(id))
                        .map(|track| track.playable())
                        .unwrap_or(false)
                })
                .cloned()
                .collect()
        };
        self.volume = session.volume.clamp(0, 100);
        self.shuffle = session.shuffle;
        self.repeat = match session.repeat.as_str() {
            "all" | "one" => session.repeat.clone(),
            _ => "off".to_string(),
        };
        self.started = false;
        self.saw_playing = false;
        self.idle_since = None;
        self.last_error = None;
        self.pending_seek = None;
        self.queue_index = if self.queue.is_empty() {
            -1
        } else {
            session.queue_index.clamp(0, self.queue.len() as i64 - 1)
        };
        self.current_id = session
            .last_track
            .clone()
            .filter(|id| {
                self.library
                    .read()
                    .map(|library| library.contains(id))
                    .unwrap_or(false)
            })
            .or_else(|| self.queue.get(self.queue_index.max(0) as usize).cloned());
        if let Some(id) = self.current_id.as_deref() {
            if let Some(index) = self.queue.iter().position(|item| item == id) {
                self.queue_index = index as i64;
            } else {
                self.queue.insert(0, id.to_string());
                self.queue_index = 0;
            }
            let duration = self
                .library
                .read()
                .ok()
                .and_then(|library| library.find(id).map(|track| track.duration_seconds()))
                .unwrap_or(0.0);
            self.duration = duration;
            let position = session.position.max(0.0);
            self.position = if duration > 0.0 {
                position.min((duration - 0.25).max(0.0))
            } else {
                position
            };
            self.resume_position = Some(self.position);
            self.state = "paused".to_string();
        } else {
            self.queue_index = -1;
            self.duration = 0.0;
            self.position = 0.0;
            self.resume_position = None;
            self.state = "stopped".to_string();
        }
    }

    pub fn play_queue_index(&mut self, index: i64) -> Result<(), PlayerError> {
        if index < 0 || index as usize >= self.queue.len() {
            return Err(PlayerError("No such queue item.".to_string()));
        }
        self.resume_position = None;
        self.pending_seek = None;
        self.queue_index = index;
        self.current_id = self.queue.get(index as usize).cloned();
        self.play_current()
    }

    pub fn set_queue(&mut self, ids: &[String], autoplay: bool) -> Result<(), PlayerError> {
        self.stop();
        self.resume_position = None;
        self.pending_seek = None;
        self.queue = ids.to_vec();
        self.queue_index = if autoplay && !ids.is_empty() { 0 } else { -1 };
        self.current_id = if autoplay { ids.first().cloned() } else { None };
        if autoplay && !ids.is_empty() {
            self.play_current()?;
        }
        Ok(())
    }

    pub fn enqueue(&mut self, ids: &[String], play_next: bool) -> usize {
        if ids.is_empty() {
            return 0;
        }
        if play_next && self.current_id.is_some() {
            let position = (self.queue_index + 1).max(0) as usize;
            for (offset, id) in ids.iter().enumerate() {
                self.queue.insert(position + offset, id.clone());
            }
        } else {
            self.queue.extend_from_slice(ids);
        }
        ids.len()
    }

    pub fn enqueue_track(&mut self, id: &str, play_next: bool) -> usize {
        self.enqueue(&[id.to_string()], play_next)
    }

    pub fn remove_queue_index(&mut self, index: i64) -> Result<(), PlayerError> {
        let index = index.max(0) as usize;
        if index >= self.queue.len() {
            return Err(PlayerError("No such queue item.".to_string()));
        }
        let was_current = index as i64 == self.queue_index;
        if was_current {
            let _ = self.backend.stop();
            self.state = "stopped".to_string();
            self.saw_playing = false;
        }
        self.queue.remove(index);
        if self.queue.is_empty() {
            self.queue_index = -1;
            self.current_id = None;
            self.position = 0.0;
            self.duration = 0.0;
            return Ok(());
        }
        if was_current {
            self.queue_index = index.min(self.queue.len() - 1) as i64;
            self.current_id = self.queue.get(self.queue_index as usize).cloned();
            if let Err(error) = self.play_current() {
                self.last_error = Some(error.0);
            }
        } else if index < self.queue_index.max(0) as usize {
            self.queue_index -= 1;
        }
        Ok(())
    }

    pub fn move_queue(&mut self, from: i64, to: i64) -> Result<(), PlayerError> {
        if from < 0 || from as usize >= self.queue.len() {
            return Err(PlayerError("No such queue item.".to_string()));
        }
        let to = to.max(0).min(self.queue.len() as i64 - 1) as usize;
        let from = from as usize;
        if from == to {
            return Ok(());
        }
        let item = self.queue.remove(from);
        self.queue.insert(to, item);
        if let Some(current) = &self.current_id {
            if let Some(position) = self.queue.iter().position(|id| id == current) {
                self.queue_index = position as i64;
            }
        }
        Ok(())
    }

    pub fn remove_track(&mut self, id: &str) {
        if self.current_id.as_deref() == Some(id) {
            self.stop();
        }
        self.queue.retain(|item| item != id);
        if let Some(current) = &self.current_id {
            if let Some(position) = self.queue.iter().position(|item| item == current) {
                self.queue_index = position as i64;
            } else {
                self.current_id = None;
                self.queue_index = -1;
                self.state = "stopped".to_string();
                self.position = 0.0;
                self.duration = 0.0;
            }
        }
    }

    pub fn clear_queue(&mut self) {
        self.stop();
        self.queue.clear();
        self.queue_index = -1;
        self.current_id = None;
        self.position = 0.0;
        self.duration = 0.0;
    }

    pub fn toggle(&mut self) -> Result<(), PlayerError> {
        if self.current_id.is_none() {
            if let Some(index) = if self.queue.is_empty() {
                None
            } else {
                Some(self.queue_index.max(0))
            } {
                return self.play_queue_index(index);
            }
            return Err(PlayerError("The queue is empty.".to_string()));
        }
        if !self.started {
            return self.play_current();
        }
        match self.state.as_str() {
            "playing" => {
                self.backend.pause()?;
                self.state = "paused".to_string();
            }
            "paused" => {
                self.backend.resume()?;
                self.state = "playing".to_string();
            }
            _ => self.play_current()?,
        }
        Ok(())
    }

    pub fn stop(&mut self) {
        if self.started {
            let _ = self.backend.stop();
        }
        self.state = "stopped".to_string();
        self.position = 0.0;
        self.resume_position = None;
        self.pending_seek = None;
        self.saw_playing = false;
        self.idle_since = None;
    }

    fn next_index(&mut self, automatic: bool) -> Option<usize> {
        if self.queue.is_empty() {
            return None;
        }
        if self.shuffle && self.queue.len() > 1 {
            let choices: Vec<usize> = (0..self.queue.len())
                .filter(|index| *index as i64 != self.queue_index)
                .collect();
            if choices.is_empty() {
                return None;
            }
            let choice = choices[self.rng.below(choices.len())];
            return Some(choice);
        }
        let index = self.queue_index + 1;
        if index >= 0 && (index as usize) < self.queue.len() {
            return Some(index as usize);
        }
        if automatic && self.repeat == "all" {
            return Some(0);
        }
        if !automatic && self.repeat == "all" {
            return Some(0);
        }
        None
    }

    pub fn next(&mut self) -> bool {
        self.resume_position = None;
        self.pending_seek = None;
        let Some(index) = self.next_index(false) else {
            self.stop();
            return false;
        };
        self.queue_index = index as i64;
        self.current_id = self.queue.get(index).cloned();
        if let Err(error) = self.play_current() {
            self.last_error = Some(error.0);
            self.state = "stopped".to_string();
            return false;
        }
        true
    }

    pub fn previous(&mut self) -> bool {
        if self.position > 3.0 {
            let _ = self.seek_to(0.0);
            return true;
        }
        self.resume_position = None;
        self.pending_seek = None;
        if self.queue.is_empty() {
            return false;
        }
        let mut index = self.queue_index - 1;
        if index < 0 {
            index = if self.repeat == "all" {
                self.queue.len() as i64 - 1
            } else {
                0
            };
        }
        self.queue_index = index;
        self.current_id = self.queue.get(index as usize).cloned();
        if let Err(error) = self.play_current() {
            self.last_error = Some(error.0);
            return false;
        }
        true
    }

    fn after_end(&mut self) {
        self.saw_playing = false;
        self.idle_since = None;
        self.resume_position = None;
        self.pending_seek = None;
        if self.repeat == "one" && self.current_id.is_some() {
            if let Err(error) = self.play_current() {
                self.last_error = Some(error.0);
            }
            return;
        }
        let Some(index) = self.next_index(true) else {
            self.state = "stopped".to_string();
            self.position = 0.0;
            return;
        };
        self.queue_index = index as i64;
        self.current_id = self.queue.get(index).cloned();
        if let Err(error) = self.play_current() {
            self.last_error = Some(error.0);
            self.state = "stopped".to_string();
        }
    }

    pub fn tick(&mut self) {
        if !self.started || self.current_id.is_none() {
            return;
        }
        let now = Instant::now();
        if now.duration_since(self.last_poll) < STATUS_POLL_INTERVAL {
            return;
        }
        self.last_poll = now;
        let mut state = match self.backend.snapshot() {
            Ok(state) => state,
            Err(error) => {
                self.last_error = Some(error.0);
                self.state = "error".to_string();
                return;
            }
        };
        if let Some(target) = self.pending_seek {
            if state.duration > 0.0 {
                self.pending_seek = None;
                match self.backend.seek(target) {
                    Ok(()) => {
                        player_log(format!("resume seek {target:.1}"));
                        state.position = target;
                    }
                    Err(error) => self.last_error = Some(error.0),
                }
            } else {
                // Keep the restored position visible while mpv loads. The
                // seek is retried on the next poll.
                state.position = target;
            }
        }
        if state.volume > 0 {
            self.volume = state.volume;
        }
        self.position = state.position.max(0.0);
        if state.duration > 0.0 {
            self.duration = state.duration;
        }
        if state.state != self.state {
            player_log(format!("playback {} -> {}", self.state, state.state));
        }
        self.state = state.state;
        if let Some(error) = state.error {
            self.last_error = Some(error);
        }
        match self.state.as_str() {
            "playing" => {
                self.saw_playing = true;
                self.idle_since = None;
            }
            "stopped" if self.saw_playing => {
                let now = Instant::now();
                match self.idle_since {
                    None => self.idle_since = Some(now),
                    Some(since) if now.duration_since(since) >= Duration::from_millis(700) => {
                        self.after_end();
                    }
                    _ => {}
                }
            }
            "paused" => self.idle_since = None,
            _ => {}
        }
    }

    pub fn seek_to(&mut self, position: f64) -> Result<(), PlayerError> {
        if self.current_id.is_none() {
            return Err(PlayerError("There is no current track.".to_string()));
        }
        let mut target = position.max(0.0);
        if self.duration > 0.0 {
            target = target.min((self.duration - 0.25).max(0.0));
        }
        if self.started {
            if self.pending_seek.is_some() {
                self.pending_seek = Some(target);
            } else {
                self.backend.seek(target)?;
            }
        } else {
            self.resume_position = Some(target);
        }
        self.position = target;
        Ok(())
    }

    pub fn seek_relative(&mut self, delta: f64) -> Result<(), PlayerError> {
        self.seek_to(self.position + delta)
    }

    pub fn set_volume(&mut self, volume: i32) {
        self.volume = volume.clamp(0, 100);
        if self.started {
            let _ = self.backend.set_volume(self.volume);
        }
    }

    pub fn change_volume(&mut self, delta: i32) {
        self.set_volume(self.volume + delta);
    }

    pub fn toggle_shuffle(&mut self) -> bool {
        self.shuffle = !self.shuffle;
        self.shuffle
    }

    pub fn cycle_repeat(&mut self) -> String {
        self.repeat = match self.repeat.as_str() {
            "off" => "all".to_string(),
            "all" => "one".to_string(),
            _ => "off".to_string(),
        };
        self.repeat.clone()
    }

    pub fn shutdown(&mut self) {
        self.backend.shutdown();
        self.started = false;
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::net::UnixListener;

    use super::*;

    #[test]
    fn property_events_update_backend_state() {
        let state = Arc::new(RwLock::new(BackendState::default()));
        observe_property(
            &state,
            &json!({"event": "property-change", "name": "time-pos", "data": 12.5}),
        );
        observe_property(
            &state,
            &json!({"event": "property-change", "name": "duration", "data": 200}),
        );
        observe_property(
            &state,
            &json!({"event": "property-change", "name": "pause", "data": true}),
        );
        let state = state.read().expect("state lock");
        assert_eq!(state.position, 12.5);
        assert_eq!(state.duration, 200.0);
        assert_eq!(state.state, "paused");
    }

    #[test]
    fn ipc_round_trip() {
        let path = env::temp_dir().join(format!("gbonds-ipc-test-{}.sock", std::process::id()));
        let _ = fs::remove_file(&path);
        let listener = UnixListener::bind(&path).expect("bind test socket");
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept client");
            let mut line = String::new();
            BufReader::new(stream.try_clone().expect("clone stream"))
                .read_line(&mut line)
                .expect("read request");
            let request: Value = serde_json::from_str(line.trim()).expect("parse request");
            let request_id = request.get("request_id").cloned().expect("request id");
            let reply = json!({
                "request_id": request_id,
                "error": "success",
                "data": 42,
            });
            stream
                .write_all(format!("{reply}\n").as_bytes())
                .expect("write reply");
        });

        let state = Arc::new(RwLock::new(BackendState::default()));
        let mut ipc = MpvIpc::connect(&path, state).expect("connect to test socket");
        let value = ipc.request(vec![json!("ping")]).expect("request");
        assert_eq!(value, json!(42));
        server.join().expect("server thread");
        let _ = fs::remove_file(&path);
    }
}
