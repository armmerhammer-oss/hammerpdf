use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use crate::types::{ScanBackend, ScanBackendKind, ScanDevice, ScanError, ScanEvent, ScanRequest};

/// Environment variable overriding the location of `hammerpdf-twain32.exe`.
pub const HELPER_PATH_ENV: &str = "HAMMERPDF_TWAIN32_PATH";

#[cfg(windows)]
const HELPER_EXE_NAME: &str = "hammerpdf-twain32.exe";
#[cfg(not(windows))]
const HELPER_EXE_NAME: &str = "hammerpdf-twain32";

/// 32-bit Windows TWAIN 1.9/2.x scanner backend bridged via `hammerpdf-twain32.exe`.
#[derive(Debug, Clone, Default)]
pub struct Twain32Backend {
    helper_path: Option<PathBuf>,
    #[cfg(test)]
    helper_args: Vec<String>,
    #[cfg(test)]
    helper_envs: Vec<(String, String)>,
}

impl Twain32Backend {
    /// Creates a TWAIN-32 backend using `HAMMERPDF_TWAIN32_PATH` or the sibling helper executable.
    pub const fn new() -> Self {
        Self {
            helper_path: None,
            #[cfg(test)]
            helper_args: Vec::new(),
            #[cfg(test)]
            helper_envs: Vec::new(),
        }
    }

    /// Creates a TWAIN-32 backend pointing explicitly at `path`.
    pub fn with_helper_path(path: PathBuf) -> Self {
        Self {
            helper_path: Some(path),
            #[cfg(test)]
            helper_args: Vec::new(),
            #[cfg(test)]
            helper_envs: Vec::new(),
        }
    }

    /// Resolves the helper executable path if available on disk.
    pub fn resolve_helper_path(&self) -> Option<PathBuf> {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = &self.helper_path;
            None
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            native::resolve_helper_path(self.helper_path.as_deref())
        }
    }
}

impl ScanBackend for Twain32Backend {
    fn kind(&self) -> ScanBackendKind {
        ScanBackendKind::Twain32
    }

    fn discover(&self) -> Result<Vec<ScanDevice>, ScanError> {
        #[cfg(target_arch = "wasm32")]
        {
            Ok(Vec::new())
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            native::discover(self)
        }
    }

    fn scan(&self, req: &ScanRequest, cancel: Arc<AtomicBool>, sink: &dyn Fn(ScanEvent)) -> Result<(), ScanError> {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (req, cancel);
            let err = ScanError::UnsupportedBackend(ScanBackendKind::Twain32);
            sink(ScanEvent::Error(err.to_string()));
            Err(err)
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            native::scan(self, req, cancel, sink)
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::path::{Path, PathBuf};
    use std::process::{Child, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::mpsc;
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant};

    use serde::{Deserialize, Serialize};

    use super::{HELPER_EXE_NAME, HELPER_PATH_ENV, Twain32Backend};
    use crate::pdf::{DEFAULT_FALLBACK_DPI, MAX_PAGE_SIDE_PX, MAX_TOTAL_PIXELS, clamp_dpi};
    use crate::types::{ColorMode, PaperSize, ScanBackendKind, ScanDevice, ScanError, ScanEvent, ScanRequest, ScanSource, ScannedPage};

    const CANCEL_KILL_TIMEOUT: Duration = Duration::from_millis(1500);
    const DISCOVER_TIMEOUT: Duration = Duration::from_secs(15);
    const POLL_INTERVAL: Duration = Duration::from_millis(50);
    const MAX_STDERR_BYTES: usize = 64 * 1024;
    #[cfg(windows)]
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    fn default_true() -> bool {
        true
    }

    #[derive(Debug, Clone, Copy, Serialize)]
    #[serde(rename_all = "snake_case")]
    enum HelperColorMode {
        Color,
        Gray,
        Bw,
    }

    #[derive(Debug, Clone, Copy, Serialize)]
    #[serde(rename_all = "snake_case")]
    enum HelperPaperSize {
        A4,
        Letter,
        Legal,
        Auto,
    }

    #[derive(Debug, Clone, Copy, Serialize)]
    #[serde(rename_all = "snake_case")]
    enum HelperScanSource {
        Flatbed,
        Adf,
        Duplex,
    }

    #[derive(Debug, Serialize)]
    #[serde(tag = "cmd", rename_all = "snake_case")]
    enum HelperCommand<'a> {
        ListSources,
        Scan {
            source_name: &'a str,
            dpi: u32,
            color: HelperColorMode,
            paper: HelperPaperSize,
            source: HelperScanSource,
            show_vendor_ui: bool,
            out_dir: &'a str,
        },
        Cancel,
    }

    #[derive(Debug, Deserialize)]
    struct HelperDevice {
        id: String,
        name: String,
        #[serde(default)]
        supports_adf: bool,
        #[serde(default = "default_true")]
        supports_vendor_ui: bool,
    }

    #[derive(Debug, Deserialize)]
    #[serde(tag = "event", rename_all = "snake_case")]
    enum HelperEvent {
        Sources { devices: Vec<HelperDevice> },
        Progress { message: String },
        Page { path: String, width: u32, height: u32, dpi: f64 },
        Done { pages: usize },
        Cancelled,
        Error { message: String },
    }

    enum StdoutMsg {
        Line(String),
        Eof,
        IoErr(String),
    }

    struct TempSessionDir(PathBuf);

    impl TempSessionDir {
        fn create() -> Result<Self, ScanError> {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let seq = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!("hammerpdf-scan-{}-{seq}", std::process::id()));
            std::fs::create_dir_all(&path).map_err(|e| ScanError::Io(e.to_string()))?;
            Ok(Self(path))
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempSessionDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    struct ChildGuard {
        child: Option<Child>,
    }

    impl ChildGuard {
        fn new(child: Child) -> Self {
            Self { child: Some(child) }
        }

        fn kill_and_wait(&mut self) -> Option<ExitStatus> {
            let mut child = self.child.take()?;
            let _ = child.kill();
            child.wait().ok()
        }

        fn wait_with_timeout(&mut self, timeout: Duration) -> Result<ExitStatus, ScanError> {
            let Some(mut child) = self.child.take() else {
                return Err(ScanError::HelperCrashed("helper process handle already consumed".into()));
            };
            let deadline = Instant::now() + timeout;
            loop {
                match child.try_wait() {
                    Ok(Some(status)) => return Ok(status),
                    Ok(None) => {
                        if Instant::now() >= deadline {
                            let _ = child.kill();
                            let _ = child.wait();
                            return Err(ScanError::HelperCrashed("32-bit TWAIN helper timed out during shutdown".into()));
                        }
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    Err(err) => return Err(ScanError::Io(err.to_string())),
                }
            }
        }
    }

    impl Drop for ChildGuard {
        fn drop(&mut self) {
            if let Some(mut child) = self.child.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }

    fn resolve_candidate(path: &Path) -> Option<PathBuf> {
        if path.is_file() {
            return Some(path.to_path_buf());
        }
        if path.is_relative()
            && let Ok(cwd) = std::env::current_dir()
        {
            for ancestor in cwd.ancestors().take(4) {
                let candidate = ancestor.join(path);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
        None
    }

    pub(super) fn resolve_helper_path(explicit: Option<&Path>) -> Option<PathBuf> {
        if let Some(path) = explicit {
            return resolve_candidate(path);
        }
        if let Some(env_val) = std::env::var_os(HELPER_PATH_ENV).filter(|v| !v.is_empty()) {
            return resolve_candidate(Path::new(&env_val));
        }
        let exe = std::env::current_exe().ok()?;
        let sibling = exe.parent()?.join(HELPER_EXE_NAME);
        sibling.is_file().then_some(sibling)
    }

    fn build_command(backend: &Twain32Backend, helper_path: &Path) -> Command {
        let mut cmd = Command::new(helper_path);
        #[cfg(test)]
        {
            if !backend.helper_args.is_empty() {
                cmd.args(&backend.helper_args);
            }
            for (k, v) in &backend.helper_envs {
                cmd.env(k, v);
            }
        }
        #[cfg(not(test))]
        {
            let _ = backend;
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        cmd
    }

    fn spawn_stdout_reader(stdout: ChildStdout) -> (mpsc::Receiver<StdoutMsg>, JoinHandle<()>) {
        let (tx, rx) = mpsc::channel();
        let handle = std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut buf = String::new();
            loop {
                buf.clear();
                match reader.read_line(&mut buf) {
                    Ok(0) => {
                        let _ = tx.send(StdoutMsg::Eof);
                        break;
                    }
                    Ok(_) => {
                        let line = std::mem::take(&mut buf);
                        if tx.send(StdoutMsg::Line(line)).is_err() {
                            break;
                        }
                    }
                    Err(err) => {
                        let _ = tx.send(StdoutMsg::IoErr(err.to_string()));
                        break;
                    }
                }
            }
        });
        (rx, handle)
    }

    fn spawn_stderr_reader(stderr: std::process::ChildStderr) -> JoinHandle<String> {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let mut limited = stderr.take(MAX_STDERR_BYTES as u64);
            let _ = limited.read_to_end(&mut buf);
            String::from_utf8_lossy(&buf).trim().to_owned()
        })
    }

    fn send_json_line(stdin: &mut ChildStdin, cmd: &HelperCommand<'_>) -> Result<(), ScanError> {
        let json = serde_json::to_string(cmd).map_err(|e| ScanError::Protocol(e.to_string()))?;
        writeln!(stdin, "{json}").map_err(|e| ScanError::Io(e.to_string()))?;
        stdin.flush().map_err(|e| ScanError::Io(e.to_string()))
    }

    fn parse_helper_event(line: &str) -> Option<HelperEvent> {
        let trimmed = line.trim();
        if !trimmed.starts_with('{') {
            return None;
        }
        serde_json::from_str::<HelperEvent>(trimmed).ok()
    }

    fn crash_error(status: Option<ExitStatus>, stderr_text: &str, reason: &str) -> ScanError {
        let code_info = match status.and_then(|s| s.code()) {
            Some(c) => format!("exit code {c}"),
            None => "terminated by signal".to_owned(),
        };
        if stderr_text.is_empty() {
            ScanError::HelperCrashed(format!("{reason} ({code_info})"))
        } else {
            ScanError::HelperCrashed(format!("{reason} ({code_info}): {stderr_text}"))
        }
    }

    pub(super) fn discover(backend: &Twain32Backend) -> Result<Vec<ScanDevice>, ScanError> {
        let Some(helper_path) = resolve_helper_path(backend.helper_path.as_deref()) else {
            return Ok(Vec::new());
        };

        let mut child =
            build_command(backend, &helper_path).spawn().map_err(|e| ScanError::Backend(format!("failed to start TWAIN-32 helper: {e}")))?;
        let mut stdin = child.stdin.take().ok_or_else(|| ScanError::Io("failed to capture helper stdin".into()))?;
        let stdout = child.stdout.take().ok_or_else(|| ScanError::Io("failed to capture helper stdout".into()))?;
        let stderr = child.stderr.take().ok_or_else(|| ScanError::Io("failed to capture helper stderr".into()))?;

        let mut guard = ChildGuard::new(child);
        send_json_line(&mut stdin, &HelperCommand::ListSources)?;
        drop(stdin);

        let (rx, out_handle) = spawn_stdout_reader(stdout);
        let err_handle = spawn_stderr_reader(stderr);

        let deadline = Instant::now() + DISCOVER_TIMEOUT;
        let mut found_devices: Option<Vec<ScanDevice>> = None;
        let mut helper_err: Option<String> = None;

        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                let _ = guard.kill_and_wait();
                let _ = out_handle.join();
                let _ = err_handle.join();
                return Err(ScanError::Backend("32-bit TWAIN helper timed out during source discovery".into()));
            }
            match rx.recv_timeout(remaining) {
                Ok(StdoutMsg::Line(line)) => match parse_helper_event(&line) {
                    Some(HelperEvent::Sources { devices }) => {
                        found_devices = Some(
                            devices
                                .into_iter()
                                .map(|d| ScanDevice {
                                    id: d.id,
                                    name: d.name,
                                    backend: ScanBackendKind::Twain32,
                                    supports_adf: d.supports_adf,
                                    supports_vendor_ui: d.supports_vendor_ui,
                                })
                                .collect(),
                        );
                        break;
                    }
                    Some(HelperEvent::Error { message }) => {
                        helper_err = Some(message);
                        break;
                    }
                    _ => {}
                },
                Ok(StdoutMsg::Eof) => break,
                Ok(StdoutMsg::IoErr(e)) => {
                    helper_err = Some(e);
                    break;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }

        let status = guard.wait_with_timeout(CANCEL_KILL_TIMEOUT);
        let _ = out_handle.join();
        let stderr_text = err_handle.join().unwrap_or_default();

        if let Some(msg) = helper_err {
            return Err(ScanError::Backend(msg));
        }
        if let Some(devices) = found_devices {
            return Ok(devices);
        }
        let exit_status = status?;
        Err(crash_error(Some(exit_status), &stderr_text, "32-bit TWAIN helper exited without returning sources"))
    }

    fn load_validated_page(
        session_dir: &Path,
        raw_path: &str,
        declared_w: u32,
        declared_h: u32,
        declared_dpi: f64,
        fallback_dpi: f64,
    ) -> Result<ScannedPage, ScanError> {
        let canon_session = std::fs::canonicalize(session_dir).map_err(|e| ScanError::Io(e.to_string()))?;
        let canon_page = std::fs::canonicalize(Path::new(raw_path)).map_err(|e| ScanError::Io(format!("reading scanned page '{raw_path}': {e}")))?;
        if !canon_page.starts_with(&canon_session) {
            return Err(ScanError::Protocol(format!("TWAIN helper returned page path outside session directory: {raw_path}")));
        }
        let png_bytes = std::fs::read(&canon_page).map_err(|e| ScanError::Io(e.to_string()))?;
        if craft_image_codecs::detect(&png_bytes) != Some(craft_image_codecs::Format::Png) {
            return Err(ScanError::Image("TWAIN helper emitted non-PNG page file".into()));
        }
        let (width, height) = craft_image_codecs::probe_size(&png_bytes).map_err(|e| ScanError::Image(e.to_string()))?;
        if width == 0
            || height == 0
            || width > MAX_PAGE_SIDE_PX
            || height > MAX_PAGE_SIDE_PX
            || u64::from(width) * u64::from(height) > MAX_TOTAL_PIXELS
        {
            return Err(ScanError::Image(format!("TWAIN page dimensions {width}x{height} are invalid or exceed limits")));
        }
        if declared_w > 0 && declared_h > 0 && (declared_w != width || declared_h != height) {
            return Err(ScanError::Image(format!(
                "TWAIN page dimensions mismatch: helper reported {declared_w}x{declared_h}, PNG is {width}x{height}"
            )));
        }
        let dpi = if declared_dpi.is_finite() && declared_dpi > 0.0 {
            clamp_dpi(declared_dpi, fallback_dpi)
        } else if let Some((dx, _)) = craft_image_codecs::resolution_probe::file_resolution(&png_bytes) {
            clamp_dpi(f64::from(dx), fallback_dpi)
        } else {
            fallback_dpi
        };
        Ok(ScannedPage { png_bytes, width, height, dpi, rotation_deg: 0 })
    }

    fn map_scan_command<'a>(req: &'a ScanRequest, out_dir: &'a str) -> HelperCommand<'a> {
        let color = match req.color {
            ColorMode::Color => HelperColorMode::Color,
            ColorMode::Grayscale => HelperColorMode::Gray,
            ColorMode::BlackWhite => HelperColorMode::Bw,
        };
        let paper = match req.paper {
            PaperSize::A4 => HelperPaperSize::A4,
            PaperSize::Letter => HelperPaperSize::Letter,
            PaperSize::Legal => HelperPaperSize::Legal,
            PaperSize::Auto => HelperPaperSize::Auto,
        };
        let source = match req.source {
            ScanSource::Flatbed => HelperScanSource::Flatbed,
            ScanSource::Adf => HelperScanSource::Adf,
            ScanSource::Duplex => HelperScanSource::Duplex,
        };
        let eff_dpi = if req.dpi == 0 { DEFAULT_FALLBACK_DPI as u32 } else { req.dpi.clamp(72, 1200) };
        HelperCommand::Scan { source_name: &req.device_id, dpi: eff_dpi, color, paper, source, show_vendor_ui: req.show_vendor_ui, out_dir }
    }

    struct ScanLoopOutcome {
        pages_emitted: usize,
        saw_done: Option<usize>,
        saw_cancelled: bool,
        saw_error: Option<String>,
        page_err: Option<ScanError>,
    }

    fn drive_scan_loop(
        rx: &mpsc::Receiver<StdoutMsg>,
        stdin: &mut Option<ChildStdin>,
        guard: &mut ChildGuard,
        cancel: &AtomicBool,
        session_dir: &Path,
        fallback_dpi: f64,
        sink: &dyn Fn(ScanEvent),
    ) -> ScanLoopOutcome {
        let mut out = ScanLoopOutcome { pages_emitted: 0, saw_done: None, saw_cancelled: false, saw_error: None, page_err: None };
        let mut cancel_sent_at: Option<Instant> = None;

        loop {
            if cancel.load(Ordering::Acquire) {
                if cancel_sent_at.is_none() {
                    if let Some(mut s) = stdin.take() {
                        let _ = send_json_line(&mut s, &HelperCommand::Cancel);
                    }
                    cancel_sent_at = Some(Instant::now());
                } else if let Some(sent_at) = cancel_sent_at
                    && sent_at.elapsed() >= CANCEL_KILL_TIMEOUT
                {
                    let _ = guard.kill_and_wait();
                    out.saw_cancelled = true;
                    break;
                }
            }

            match rx.recv_timeout(POLL_INTERVAL) {
                Ok(StdoutMsg::Line(line)) => match parse_helper_event(&line) {
                    Some(HelperEvent::Progress { message }) => {
                        sink(ScanEvent::Progress { message, fraction: None });
                    }
                    Some(HelperEvent::Page { path, width, height, dpi }) => {
                        if cancel.load(Ordering::Acquire) {
                            continue;
                        }
                        match load_validated_page(session_dir, &path, width, height, dpi, fallback_dpi) {
                            Ok(page) => {
                                out.pages_emitted = out.pages_emitted.saturating_add(1);
                                sink(ScanEvent::Page(page));
                            }
                            Err(err) => {
                                out.page_err = Some(err);
                                let _ = guard.kill_and_wait();
                                break;
                            }
                        }
                    }
                    Some(HelperEvent::Done { pages }) => {
                        out.saw_done = Some(pages);
                        break;
                    }
                    Some(HelperEvent::Cancelled) => {
                        out.saw_cancelled = true;
                        break;
                    }
                    Some(HelperEvent::Error { message }) => {
                        out.saw_error = Some(message);
                        break;
                    }
                    Some(HelperEvent::Sources { .. }) | None => {}
                },
                Ok(StdoutMsg::Eof) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Ok(StdoutMsg::IoErr(msg)) => {
                    out.saw_error = Some(msg);
                    break;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        }
        out
    }

    pub(super) fn scan(backend: &Twain32Backend, req: &ScanRequest, cancel: Arc<AtomicBool>, sink: &dyn Fn(ScanEvent)) -> Result<(), ScanError> {
        if cancel.load(Ordering::Acquire) {
            sink(ScanEvent::Cancelled);
            return Err(ScanError::Cancelled);
        }
        if req.backend != ScanBackendKind::Twain32 {
            let err = ScanError::UnsupportedBackend(req.backend);
            sink(ScanEvent::Error(err.to_string()));
            return Err(err);
        }
        if req.device_id.trim().is_empty() {
            let err = ScanError::DeviceNotFound(req.device_id.clone());
            sink(ScanEvent::Error(err.to_string()));
            return Err(err);
        }

        let Some(helper_path) = resolve_helper_path(backend.helper_path.as_deref()) else {
            let msg = match backend.helper_path.as_deref() {
                Some(p) => format!("32-bit TWAIN helper not found at {}", p.display()),
                None => format!("32-bit TWAIN helper {HELPER_EXE_NAME} was not found next to executable or via {HELPER_PATH_ENV}"),
            };
            let err = ScanError::Backend(msg);
            sink(ScanEvent::Error(err.to_string()));
            return Err(err);
        };

        let session_dir = TempSessionDir::create()?;
        let out_dir_str = session_dir.path().to_string_lossy().into_owned();
        let fallback_dpi = clamp_dpi(f64::from(req.dpi), DEFAULT_FALLBACK_DPI);
        sink(ScanEvent::Progress { message: format!("Starting TWAIN-32 scan on {}...", req.device_id), fraction: None });

        let mut child =
            build_command(backend, &helper_path).spawn().map_err(|e| ScanError::Backend(format!("failed to start TWAIN-32 helper: {e}")))?;
        let mut stdin = child.stdin.take();
        let stdout = child.stdout.take().ok_or_else(|| ScanError::Io("failed to capture helper stdout".into()))?;
        let stderr = child.stderr.take().ok_or_else(|| ScanError::Io("failed to capture helper stderr".into()))?;
        let mut guard = ChildGuard::new(child);

        if let Some(ref mut s) = stdin {
            let cmd = map_scan_command(req, &out_dir_str);
            if let Err(err) = send_json_line(s, &cmd) {
                sink(ScanEvent::Error(err.to_string()));
                return Err(err);
            }
        }

        let (rx, out_handle) = spawn_stdout_reader(stdout);
        let err_handle = spawn_stderr_reader(stderr);

        let loop_res = drive_scan_loop(&rx, &mut stdin, &mut guard, &cancel, session_dir.path(), fallback_dpi, sink);
        drop(stdin);

        let wait_res = guard.wait_with_timeout(CANCEL_KILL_TIMEOUT);
        let _ = out_handle.join();
        let stderr_text = err_handle.join().unwrap_or_default();
        // Ensure child handles are completely closed before dropping `session_dir`.
        drop(guard);
        drop(session_dir);

        finalize_scan_result(loop_res, wait_res, &cancel, &stderr_text, sink)
    }

    fn finalize_scan_result(
        loop_res: ScanLoopOutcome,
        wait_res: Result<ExitStatus, ScanError>,
        cancel: &AtomicBool,
        stderr_text: &str,
        sink: &dyn Fn(ScanEvent),
    ) -> Result<(), ScanError> {
        if cancel.load(Ordering::Acquire) || loop_res.saw_cancelled {
            sink(ScanEvent::Cancelled);
            return Err(ScanError::Cancelled);
        }
        if let Some(err) = loop_res.page_err {
            sink(ScanEvent::Error(err.to_string()));
            return Err(err);
        }
        if let Some(msg) = loop_res.saw_error {
            let err = ScanError::Backend(msg);
            sink(ScanEvent::Error(err.to_string()));
            return Err(err);
        }
        let status = match wait_res {
            Ok(s) => s,
            Err(err) => {
                sink(ScanEvent::Error(err.to_string()));
                return Err(err);
            }
        };
        if loop_res.saw_done.is_some() && status.success() {
            sink(ScanEvent::Done { pages: loop_res.pages_emitted });
            return Ok(());
        }
        let err = crash_error(Some(status), stderr_text, "32-bit TWAIN helper exited without completion");
        sink(ScanEvent::Error(err.to_string()));
        Err(err)
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, Write};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::AtomicBool;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use super::Twain32Backend;
    use crate::types::{ColorMode, PaperSize, ScanBackend, ScanBackendKind, ScanError, ScanEvent, ScanRequest, ScanSource};

    const MOCK_MODE_ENV: &str = "HAMMERPDF_TWAIN32_MOCK_MODE";
    const MOCK_OUTDIR_ENV: &str = "HAMMERPDF_TWAIN32_MOCK_OUTDIR_FILE";

    fn sample_png_bytes(width: u32, height: u32, dpi: f32) -> Vec<u8> {
        let pixels = vec![235u8; (width as usize) * (height as usize)];
        let mut img = craft_image_codecs::Image::from_u8(width, height, craft_image_codecs::ChannelLayout::Gray, pixels).unwrap();
        img.meta.dpi = Some((dpi, dpi));
        let opts = craft_image_codecs::EncodeOptions {
            png_compression: craft_image_codecs::PngCompression::Fast,
            embed_metadata: true,
            ..Default::default()
        };
        craft_image_codecs::encode(&img, craft_image_codecs::Format::Png, &opts).unwrap()
    }

    fn mock_backend(mode: &str, outdir_record: Option<&Path>) -> Twain32Backend {
        let mut backend = Twain32Backend::with_helper_path(std::env::current_exe().unwrap());
        backend.helper_args = vec!["--exact".into(), "twain32::tests::mock_helper_entrypoint".into(), "--nocapture".into()];
        backend.helper_envs = vec![(MOCK_MODE_ENV.into(), mode.into())];
        if let Some(p) = outdir_record {
            backend.helper_envs.push((MOCK_OUTDIR_ENV.into(), p.to_string_lossy().into_owned()));
        }
        backend
    }

    fn parse_out_dir_from_stdin() -> Option<String> {
        let stdin = std::io::stdin();
        for line in stdin.lock().lines().map_while(Result::ok) {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(trimmed)
                && let Some(dir) = v.get("out_dir").and_then(|d| d.as_str())
            {
                return Some(dir.to_owned());
            }
        }
        None
    }

    #[test]
    fn mock_helper_entrypoint() {
        let Ok(mode) = std::env::var(MOCK_MODE_ENV) else {
            return;
        };
        let Some(out_dir) = parse_out_dir_from_stdin() else {
            std::process::exit(2);
        };
        if let Ok(rec_path) = std::env::var(MOCK_OUTDIR_ENV) {
            let _ = std::fs::write(rec_path, &out_dir);
        }
        let page_path = Path::new(&out_dir).join("page-0001.png");
        let png = sample_png_bytes(18, 26, 300.0);
        std::fs::write(&page_path, &png).unwrap();

        let mut stdout = std::io::stdout().lock();
        match mode.as_str() {
            "noise_and_pages" => {
                let _ = writeln!(stdout, "[Canon SG20] driver trace line without JSON");
                let _ = writeln!(stdout, r#"{{"event":"progress","message":"Acquiring page 1"}}"#);
                let _ = writeln!(stdout, "{{not valid json at all");
                let page_ev = serde_json::json!({
                    "event": "page",
                    "path": page_path.to_string_lossy(),
                    "width": 18,
                    "height": 26,
                    "dpi": 300.0
                });
                let _ = writeln!(stdout, "{page_ev}");
                let _ = writeln!(stdout, "trailing debug chatter");
                let _ = writeln!(stdout, r#"{{"event":"done","pages":1}}"#);
                let _ = stdout.flush();
                std::process::exit(0);
            }
            "crash_after_page" => {
                let page_ev = serde_json::json!({
                    "event": "page",
                    "path": page_path.to_string_lossy(),
                    "width": 18,
                    "height": 26,
                    "dpi": 300.0
                });
                let _ = writeln!(stdout, "{page_ev}");
                let _ = stdout.flush();
                std::process::exit(17);
            }
            "hang_ignore_cancel" => {
                let _ = writeln!(stdout, r#"{{"event":"progress","message":"Waiting on hardware..."}}"#);
                let _ = stdout.flush();
                std::thread::sleep(Duration::from_secs(30));
                std::process::exit(0);
            }
            "outside_path" => {
                let outside = std::env::current_exe().unwrap();
                let page_ev = serde_json::json!({
                    "event": "page",
                    "path": outside.to_string_lossy(),
                    "width": 18,
                    "height": 26,
                    "dpi": 300.0
                });
                let _ = writeln!(stdout, "{page_ev}");
                let _ = writeln!(stdout, r#"{{"event":"done","pages":1}}"#);
                let _ = stdout.flush();
                std::process::exit(0);
            }
            _ => std::process::exit(3),
        }
    }

    #[test]
    fn test_twain32_ignores_non_json_stdout_noise_and_reads_pages() {
        let backend = mock_backend("noise_and_pages", None);
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&events);
        let req = ScanRequest {
            device_id: "Canon G2010 series".into(),
            backend: ScanBackendKind::Twain32,
            source: ScanSource::Flatbed,
            color: ColorMode::Color,
            dpi: 300,
            paper: PaperSize::A4,
            show_vendor_ui: false,
            fast: false,
        };
        backend.scan(&req, Arc::new(AtomicBool::new(false)), &|ev| sink.lock().unwrap().push(ev)).unwrap();

        let captured = events.lock().unwrap();
        let pages: Vec<_> = captured
            .iter()
            .filter_map(|e| match e {
                ScanEvent::Page(p) => Some(p.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(pages.len(), 1);
        assert_eq!((pages[0].width, pages[0].height, pages[0].dpi), (18, 26, 300.0));
        assert!(matches!(captured.last(), Some(ScanEvent::Done { pages: 1 })));
    }

    #[test]
    fn test_twain32_helper_crash_returns_error_and_cleans_temp_dir() {
        let marker = std::env::temp_dir().join(format!("hammerpdf-twain32-test-rec-{}.txt", std::process::id()));
        let _ = std::fs::remove_file(&marker);
        let backend = mock_backend("crash_after_page", Some(&marker));
        let req = ScanRequest { device_id: "Canon G2010 series".into(), backend: ScanBackendKind::Twain32, ..Default::default() };
        let res = backend.scan(&req, Arc::new(AtomicBool::new(false)), &|_| {});
        assert!(matches!(res, Err(ScanError::HelperCrashed(_))), "expected HelperCrashed, got {res:?}");

        let recorded_dir = std::fs::read_to_string(&marker).unwrap();
        let _ = std::fs::remove_file(&marker);
        let session_path = PathBuf::from(recorded_dir.trim());
        assert!(
            session_path.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("hammerpdf-scan-")),
            "expected %TEMP%\\hammerpdf-scan-* directory, got {}",
            session_path.display()
        );
        assert!(!session_path.exists(), "temp session dir must be cleaned up after helper crash: {}", session_path.display());
    }

    #[test]
    fn test_twain32_missing_helper_discover_empty_and_scan_errors() {
        let missing = PathBuf::from("hammerpdf-twain32-does-not-exist-anywhere.exe");
        let backend = Twain32Backend::with_helper_path(missing);
        assert_eq!(backend.discover().unwrap(), Vec::new());

        let req = ScanRequest { device_id: "Canon G2010".into(), backend: ScanBackendKind::Twain32, ..Default::default() };
        let res = backend.scan(&req, Arc::new(AtomicBool::new(false)), &|_| {});
        assert!(matches!(res, Err(ScanError::Backend(_))), "expected Backend error for missing helper, got {res:?}");
    }

    #[test]
    fn test_twain32_cancel_kills_stalled_helper_within_timeout() {
        let marker = std::env::temp_dir().join(format!("hammerpdf-twain32-cancel-rec-{}.txt", std::process::id()));
        let _ = std::fs::remove_file(&marker);
        let backend = mock_backend("hang_ignore_cancel", Some(&marker));
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_trigger = Arc::clone(&cancel);

        let started = Instant::now();
        let req = ScanRequest { device_id: "Canon G2010".into(), backend: ScanBackendKind::Twain32, ..Default::default() };
        let res = backend.scan(&req, cancel, &move |ev| {
            if let ScanEvent::Progress { message, .. } = ev
                && message.contains("Waiting on hardware")
            {
                cancel_trigger.store(true, std::sync::atomic::Ordering::Release);
            }
        });
        assert_eq!(res, Err(ScanError::Cancelled));
        assert!(started.elapsed() < Duration::from_secs(6), "cancel timeout kill took too long: {:?}", started.elapsed());

        let recorded_dir = std::fs::read_to_string(&marker).unwrap();
        let _ = std::fs::remove_file(&marker);
        assert!(!Path::new(recorded_dir.trim()).exists(), "session dir must be cleaned up on cancel");
    }

    #[test]
    fn test_twain32_rejects_page_path_outside_session_dir() {
        let backend = mock_backend("outside_path", None);
        let req = ScanRequest { device_id: "Canon G2010".into(), backend: ScanBackendKind::Twain32, ..Default::default() };
        let res = backend.scan(&req, Arc::new(AtomicBool::new(false)), &|_| {});
        assert!(matches!(res, Err(ScanError::Protocol(_))), "expected Protocol error for outside path, got {res:?}");
    }

    #[cfg(windows)]
    #[test]
    fn test_twain32_real_list_sources_on_host() {
        let default_backend = Twain32Backend::default();
        let helper_path = default_backend.resolve_helper_path().or_else(|| {
            let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent()?.parent()?;
            let debug = root.join(r"tools\hammerpdf-twain32\target\i686-pc-windows-msvc\debug\hammerpdf-twain32.exe");
            if debug.is_file() {
                return Some(debug);
            }
            let release = root.join(r"tools\hammerpdf-twain32\target\i686-pc-windows-msvc\release\hammerpdf-twain32.exe");
            release.is_file().then_some(release)
        });
        let path = helper_path.expect("hammerpdf-twain32.exe must be built or pointed to by HAMMERPDF_TWAIN32_PATH");
        let backend = Twain32Backend::with_helper_path(path);
        let devices = backend.discover().expect("list_sources against Windows twain_32.dll must succeed");
        for dev in &devices {
            assert_eq!(dev.backend, ScanBackendKind::Twain32);
            assert!(!dev.id.trim().is_empty());
        }
    }
}
