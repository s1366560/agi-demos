//! Interactive embedded PTY terminal manager (`Unix openpty` / `Windows ConPTY`
//! + broadcast stream + scrollback buffer) powering the local developer workbench terminal.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

use agistack_core::ports::{CoreError, CoreResult};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;
use uuid::Uuid;

const MAX_SCROLLBACK_BYTES: usize = 65_536;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalSessionInfo {
    pub terminal_id: String,
    pub cwd: String,
    pub shell: String,
    pub cols: u16,
    pub rows: u16,
    pub created_at_ms: i64,
    pub alive: bool,
}

/// Publish and attach share one lock so each chunk belongs to either the
/// subscriber's replay or its live stream, even during a busy reconnect.
struct TerminalOutput {
    scrollback: Mutex<Vec<u8>>,
    live: broadcast::Sender<Vec<u8>>,
}

impl TerminalOutput {
    fn new() -> Self {
        Self {
            scrollback: Mutex::new(Vec::new()),
            live: broadcast::channel(512).0,
        }
    }

    fn publish(&self, chunk: &[u8]) {
        let mut replay = self.scrollback.lock().unwrap_or_else(|e| e.into_inner());
        replay.extend_from_slice(chunk);
        if replay.len() > MAX_SCROLLBACK_BYTES {
            let drain = replay.len() - MAX_SCROLLBACK_BYTES;
            replay.drain(..drain);
        }
        let _ = self.live.send(chunk.to_vec());
    }

    fn subscribe(&self) -> (Vec<u8>, broadcast::Receiver<Vec<u8>>) {
        let replay = self.scrollback.lock().unwrap_or_else(|e| e.into_inner());
        (replay.clone(), self.live.subscribe())
    }
}

#[cfg(windows)]
mod conpty_windows;

struct TerminalInstance {
    info: RwLock<TerminalSessionInfo>,
    output: Arc<TerminalOutput>,
    #[cfg(any(unix, windows))]
    writer: Arc<Mutex<std::fs::File>>,
    #[cfg(unix)]
    master_fd: std::os::fd::RawFd,
    #[cfg(unix)]
    child: Arc<Mutex<std::process::Child>>,
    #[cfg(windows)]
    conpty: conpty_windows::WindowsConPty,
}

impl TerminalInstance {
    fn write_input(&self, data: &[u8]) -> CoreResult<()> {
        #[cfg(any(unix, windows))]
        {
            let mut f = self
                .writer
                .lock()
                .map_err(|_| CoreError::Tool("terminal writer lock poisoned".into()))?;
            f.write_all(data)
                .and_then(|_| f.flush())
                .map_err(|e| CoreError::Tool(format!("terminal write failed: {e}")))
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = data;
            Err(CoreError::Tool(
                "interactive terminal is unsupported on this platform".into(),
            ))
        }
    }

    fn resize(&self, cols: u16, rows: u16) -> CoreResult<()> {
        let cols = cols.clamp(20, 400);
        let rows = rows.clamp(5, 160);
        #[cfg(unix)]
        {
            let ws = libc::winsize {
                ws_row: rows,
                ws_col: cols,
                ws_xpixel: 0,
                ws_ypixel: 0,
            };
            // SAFETY: master_fd is owned by `self.writer` and stays open while `self` lives.
            unsafe {
                libc::ioctl(self.master_fd, libc::TIOCSWINSZ, &ws);
            }
        }
        #[cfg(windows)]
        {
            self.conpty.resize(cols, rows)?;
        }
        if let Ok(mut guard) = self.info.write() {
            guard.cols = cols;
            guard.rows = rows;
        }
        Ok(())
    }

    fn kill(&self) {
        #[cfg(unix)]
        if let Ok(mut child) = self.child.lock() {
            let _ = child.kill();
            let _ = child.wait();
        }
        #[cfg(windows)]
        self.conpty.kill();
        if let Ok(mut guard) = self.info.write() {
            guard.alive = false;
        }
    }

    fn snapshot_info(&self) -> TerminalSessionInfo {
        #[cfg(unix)]
        let still_alive = self
            .child
            .lock()
            .ok()
            .and_then(|mut c| c.try_wait().ok())
            .is_some_and(|st| st.is_none());
        #[cfg(windows)]
        let still_alive = self.conpty.is_alive();
        #[cfg(not(any(unix, windows)))]
        let still_alive = false;
        if let Ok(mut guard) = self.info.write() {
            guard.alive = still_alive;
            guard.clone()
        } else {
            TerminalSessionInfo {
                terminal_id: String::new(),
                cwd: String::new(),
                shell: String::new(),
                cols: 100,
                rows: 28,
                created_at_ms: 0,
                alive: false,
            }
        }
    }
}

impl Drop for TerminalInstance {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Thread-safe registry of interactive local PTY terminals.
#[derive(Clone)]
pub struct TerminalManager {
    workspace_roots: crate::mounted_roots::MountedRoots,
    sessions: Arc<RwLock<BTreeMap<String, Arc<TerminalInstance>>>>,
}

impl TerminalManager {
    pub fn new(workspace_root: impl Into<PathBuf>) -> Self {
        Self {
            workspace_roots: crate::mounted_roots::MountedRoots::new(vec![workspace_root.into()]),
            sessions: Arc::new(RwLock::new(BTreeMap::new())),
        }
    }

    pub fn set_workspace_root(&self, workspace_root: impl AsRef<Path>) {
        self.set_workspace_roots(vec![workspace_root.as_ref().to_path_buf()]);
    }

    pub fn set_workspace_roots(&self, workspace_roots: Vec<PathBuf>) {
        self.workspace_roots.replace(workspace_roots.clone());
        for terminal in self.list() {
            if !workspace_roots
                .iter()
                .any(|root| std::path::Path::new(&terminal.cwd).starts_with(root))
            {
                self.close(&terminal.terminal_id);
            }
        }
    }

    pub fn workspace_root(&self) -> PathBuf {
        self.workspace_roots()
            .into_iter()
            .next()
            .unwrap_or_default()
    }

    pub fn workspace_roots(&self) -> Vec<PathBuf> {
        self.workspace_roots.snapshot()
    }

    pub fn list(&self) -> Vec<TerminalSessionInfo> {
        self.sessions
            .read()
            .map(|g| g.values().map(|t| t.snapshot_info()).collect())
            .unwrap_or_default()
    }

    pub fn spawn(
        &self,
        cwd_override: Option<&str>,
        cols: u16,
        rows: u16,
    ) -> CoreResult<TerminalSessionInfo> {
        let roots = self.workspace_roots();
        let cwd = resolve_terminal_cwd(&roots, cwd_override)?;
        let shell = default_terminal_shell();
        let cols = cols.clamp(20, 400);
        let rows = rows.clamp(5, 160);

        let terminal_id = format!("term-{}", &Uuid::new_v4().simple().to_string()[..10]);
        let instance = spawn_pty_instance(terminal_id.clone(), cwd, shell, cols, rows)?;
        let info = instance.snapshot_info();

        if let Ok(mut guard) = self.sessions.write() {
            guard.insert(terminal_id, Arc::new(instance));
        }
        Ok(info)
    }

    pub fn subscribe(&self, terminal_id: &str) -> Option<(Vec<u8>, broadcast::Receiver<Vec<u8>>)> {
        let guard = self.sessions.read().ok()?;
        let inst = guard.get(terminal_id)?;
        Some(inst.output.subscribe())
    }

    pub fn write_input(&self, terminal_id: &str, data: &[u8]) -> CoreResult<()> {
        let inst = {
            let guard = self
                .sessions
                .read()
                .map_err(|_| CoreError::Tool("terminal lock poisoned".into()))?;
            guard
                .get(terminal_id)
                .cloned()
                .ok_or_else(|| CoreError::Tool(format!("unknown terminal '{terminal_id}'")))?
        };
        inst.write_input(data)
    }

    pub fn resize(&self, terminal_id: &str, cols: u16, rows: u16) -> CoreResult<()> {
        let inst = {
            let guard = self
                .sessions
                .read()
                .map_err(|_| CoreError::Tool("terminal lock poisoned".into()))?;
            guard
                .get(terminal_id)
                .cloned()
                .ok_or_else(|| CoreError::Tool(format!("unknown terminal '{terminal_id}'")))?
        };
        inst.resize(cols, rows)
    }

    pub fn close(&self, terminal_id: &str) -> bool {
        let removed = self
            .sessions
            .write()
            .ok()
            .and_then(|mut g| g.remove(terminal_id));
        if let Some(inst) = removed {
            inst.kill();
            true
        } else {
            false
        }
    }
}

fn resolve_terminal_cwd(roots: &[PathBuf], override_dir: Option<&str>) -> CoreResult<PathBuf> {
    let primary_canon = roots
        .first()
        .cloned()
        .ok_or_else(|| CoreError::Tool("workspace unavailable".into()))?;
    let Some(raw) = override_dir.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(primary_canon);
    };
    let candidate = if Path::new(raw).is_absolute() {
        PathBuf::from(raw)
    } else {
        primary_canon.join(raw)
    };
    let canon = candidate
        .canonicalize()
        .map_err(|e| CoreError::Tool(format!("invalid terminal cwd '{raw}': {e}")))?;
    if !roots.iter().any(|root| canon.starts_with(root)) {
        return Err(CoreError::Tool(format!(
            "terminal cwd '{raw}' escapes workspace root"
        )));
    }
    Ok(canon)
}

#[cfg(unix)]
fn default_terminal_shell() -> String {
    std::env::var("SHELL")
        .ok()
        .filter(|s| Path::new(s).is_file())
        .unwrap_or_else(|| "/bin/bash".to_string())
}

#[cfg(not(unix))]
fn default_terminal_shell() -> String {
    std::env::var("COMSPEC")
        .ok()
        .filter(|s| Path::new(s).is_file())
        .unwrap_or_else(|| "cmd.exe".to_string())
}

fn is_agistack_env_key(key: &std::ffi::OsStr) -> bool {
    key.to_string_lossy()
        .get(..9)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("AGISTACK_"))
}

#[cfg(unix)]
fn spawn_pty_instance(
    terminal_id: String,
    cwd: PathBuf,
    shell: String,
    cols: u16,
    rows: u16,
) -> CoreResult<TerminalInstance> {
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    let mut master_fd: libc::c_int = -1;
    let mut slave_fd: libc::c_int = -1;
    let ws = libc::winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };

    // SAFETY: standard POSIX openpty call with valid pointers.
    let rc = unsafe {
        libc::openpty(
            &mut master_fd,
            &mut slave_fd,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &ws as *const libc::winsize as *mut libc::winsize,
        )
    };
    if rc != 0 {
        return Err(CoreError::Tool(format!(
            "openpty failed: {}",
            std::io::Error::last_os_error()
        )));
    }

    // SAFETY: master_fd and slave_fd are freshly opened valid descriptors.
    let master_file = unsafe { std::fs::File::from_raw_fd(master_fd) };
    let slave_in = unsafe { std::fs::File::from_raw_fd(slave_fd) };
    let slave_out = slave_in
        .try_clone()
        .map_err(|e| CoreError::Tool(format!("clone pty slave stdout: {e}")))?;
    let slave_err = slave_in
        .try_clone()
        .map_err(|e| CoreError::Tool(format!("clone pty slave stderr: {e}")))?;
    let slave_raw = slave_in.as_raw_fd();

    let mut cmd = Command::new(&shell);
    // Preserve the user's shell environment without handing the child any
    // host-owned AGISTACK credentials (including the desktop IPC secret).
    cmd.current_dir(&cwd)
        .env_clear()
        .envs(std::env::vars_os().filter(|(key, _)| !is_agistack_env_key(key)))
        .env("TERM", "xterm-256color")
        .stdin(Stdio::from(slave_in))
        .stdout(Stdio::from(slave_out))
        .stderr(Stdio::from(slave_err));

    // SAFETY: async-signal-safe setsid + TIOCSCTTY in child before exec.
    unsafe {
        cmd.pre_exec(move || {
            libc::setsid();
            libc::ioctl(slave_raw, libc::TIOCSCTTY as _, 0);
            Ok(())
        });
    }

    let child = cmd
        .spawn()
        .map_err(|e| CoreError::Tool(format!("spawn shell '{shell}': {e}")))?;

    let reader = master_file
        .try_clone()
        .map_err(|e| CoreError::Tool(format!("clone pty master reader: {e}")))?;
    let raw_master = master_file.as_raw_fd();
    let output = Arc::new(TerminalOutput::new());
    spawn_output_reader(
        format!("pty-read-{terminal_id}"),
        reader,
        Arc::clone(&output),
    )?;

    Ok(TerminalInstance {
        info: RwLock::new(TerminalSessionInfo {
            terminal_id,
            cwd: cwd.to_string_lossy().to_string(),
            shell,
            cols,
            rows,
            created_at_ms: Utc::now().timestamp_millis(),
            alive: true,
        }),
        output,
        writer: Arc::new(Mutex::new(master_file)),
        master_fd: raw_master,
        child: Arc::new(Mutex::new(child)),
    })
}

#[cfg(windows)]
fn spawn_pty_instance(
    terminal_id: String,
    cwd: PathBuf,
    shell: String,
    cols: u16,
    rows: u16,
) -> CoreResult<TerminalInstance> {
    let output = Arc::new(TerminalOutput::new());
    let (writer_file, conpty) = conpty_windows::WindowsConPty::spawn(
        &terminal_id,
        &cwd,
        &shell,
        cols,
        rows,
        Arc::clone(&output),
    )?;
    Ok(TerminalInstance {
        info: RwLock::new(TerminalSessionInfo {
            terminal_id,
            cwd: strip_windows_verbatim_prefix(&cwd)
                .to_string_lossy()
                .to_string(),
            shell,
            cols,
            rows,
            created_at_ms: Utc::now().timestamp_millis(),
            alive: true,
        }),
        output,
        writer: Arc::new(Mutex::new(writer_file)),
        conpty,
    })
}

#[cfg(not(any(unix, windows)))]
fn spawn_pty_instance(
    _terminal_id: String,
    _cwd: PathBuf,
    _shell: String,
    _cols: u16,
    _rows: u16,
) -> CoreResult<TerminalInstance> {
    Err(CoreError::Tool(
        "interactive terminal is unsupported on this platform".into(),
    ))
}

#[cfg(any(windows, test))]
fn strip_windows_verbatim_prefix(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    if let Some(unc) = raw.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{unc}"));
    }
    if let Some(local) = raw.strip_prefix(r"\\?\") {
        return PathBuf::from(local);
    }
    path.to_path_buf()
}

#[cfg(any(windows, test))]
fn os_str_to_utf16(value: &std::ffi::OsStr) -> Vec<u16> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        value.encode_wide().collect()
    }
    #[cfg(not(windows))]
    {
        value.to_string_lossy().encode_utf16().collect()
    }
}

#[cfg(any(windows, test))]
fn build_windows_command_line(shell: &str) -> CoreResult<Vec<u16>> {
    let trimmed = shell.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(CoreError::Tool(
            "invalid Windows terminal shell path".into(),
        ));
    }
    let formatted = if trimmed.chars().any(char::is_whitespace)
        && !(trimmed.starts_with('"') && trimmed.ends_with('"'))
    {
        format!("\"{trimmed}\"")
    } else {
        trimmed.to_string()
    };
    let mut wide: Vec<u16> = formatted.encode_utf16().collect();
    wide.push(0);
    Ok(wide)
}

#[cfg(any(windows, test))]
fn build_windows_environment_block<I, K, V>(vars: I) -> CoreResult<Vec<u16>>
where
    I: IntoIterator<Item = (K, V)>,
    K: AsRef<std::ffi::OsStr>,
    V: AsRef<std::ffi::OsStr>,
{
    let mut entries: Vec<(String, Vec<u16>, Vec<u16>)> = Vec::new();
    for (key, val) in vars {
        let key_os = key.as_ref();
        let val_os = val.as_ref();
        if key_os.is_empty() || is_agistack_env_key(key_os) {
            continue;
        }
        let key_w = os_str_to_utf16(key_os);
        let val_w = os_str_to_utf16(val_os);
        if key_w.contains(&0) || key_w.contains(&(b'=' as u16)) || val_w.contains(&0) {
            continue;
        }
        entries.push((key_os.to_string_lossy().to_ascii_uppercase(), key_w, val_w));
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));

    let mut block = Vec::new();
    for (_, key_w, val_w) in entries {
        block.extend_from_slice(&key_w);
        block.push(b'=' as u16);
        block.extend_from_slice(&val_w);
        block.push(0);
    }
    if block.is_empty() {
        block.push(0);
    }
    block.push(0);
    Ok(block)
}

#[cfg(any(unix, windows))]
fn spawn_output_reader<R: Read + Send + 'static>(
    thread_name: String,
    mut reader: R,
    output: Arc<TerminalOutput>,
) -> CoreResult<()> {
    std::thread::Builder::new()
        .name(thread_name)
        .spawn(move || {
            let mut buf = [0u8; 4096];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => output.publish(&buf[..n]),
                    Err(_) => break,
                }
            }
        })
        .map(|_| ())
        .map_err(|e| CoreError::Tool(format!("spawn terminal reader thread: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconnect_during_output_replays_and_streams_every_chunk_once() {
        let output = TerminalOutput::new();
        output.publish(&[0]);
        let readers = std::thread::scope(|scope| {
            scope.spawn(|| {
                for n in 1..255 {
                    output.publish(&[n]);
                }
            });
            (0..32).map(|_| output.subscribe()).collect::<Vec<_>>()
        });
        output.publish(&[255]);
        for (mut bytes, mut live) in readers {
            while let Ok(chunk) = live.try_recv() {
                bytes.extend(chunk);
            }
            assert_eq!(bytes, (0..=255).collect::<Vec<_>>());
        }
    }

    #[test]
    fn env_key_scrub_matches_agistack_prefix_case_insensitively() {
        assert!(is_agistack_env_key(std::ffi::OsStr::new(
            "AGISTACK_IPC_SECRET"
        )));
        assert!(is_agistack_env_key(std::ffi::OsStr::new("agistack_token")));
        assert!(!is_agistack_env_key(std::ffi::OsStr::new("PATH")));
        assert!(!is_agistack_env_key(std::ffi::OsStr::new("AGISTACK")));
    }

    #[test]
    fn windows_helpers_scrub_env_quote_shell_and_strip_verbatim_prefix() {
        assert_eq!(
            strip_windows_verbatim_prefix(Path::new(r"\\?\C:\Users\dev\repo")),
            PathBuf::from(r"C:\Users\dev\repo")
        );
        assert_eq!(
            strip_windows_verbatim_prefix(Path::new(r"\\?\UNC\server\share\repo")),
            PathBuf::from(r"\\server\share\repo")
        );

        let cmd = build_windows_command_line(r"C:\Program Files\PowerShell\7\pwsh.exe").unwrap();
        assert_eq!(
            String::from_utf16_lossy(&cmd[..cmd.len() - 1]),
            r#""C:\Program Files\PowerShell\7\pwsh.exe""#
        );
        assert_eq!(*cmd.last().unwrap(), 0);

        let block = build_windows_environment_block([
            ("z_var", "last"),
            ("AGISTACK_IPC_SECRET", "top-secret"),
            ("agistack_browser_bridge_token", "also-secret"),
            ("Alpha", "first"),
        ])
        .unwrap();
        assert!(block.ends_with(&[0, 0]));
        let decoded: Vec<String> = block[..block.len() - 2]
            .split(|&u| u == 0)
            .map(String::from_utf16_lossy)
            .collect();
        assert_eq!(decoded, vec!["Alpha=first", "z_var=last"]);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn unix_pty_spawns_runs_command_and_closes_cleanly() {
        let dir = std::env::temp_dir();
        let mgr = TerminalManager::new(&dir);
        let info = mgr.spawn(None, 80, 24).expect("spawn pty");
        let (_, mut rx) = mgr.subscribe(&info.terminal_id).expect("subscribe");

        // Split the marker so echoed input cannot satisfy the output assertion.
        let probe = concat!(
            "sh -c 'if test -z \"${AGISTACK_IPC_SECRET+x}${AGISTACK_BROWSER_BRIDGE_TOKEN+x}\"; ",
            "then result=OK; else result=UNSAFE; fi; printf \"AGI_PTY_%s\\n\" \"$result\"'\n",
        );
        mgr.write_input(&info.terminal_id, probe.as_bytes())
            .expect("write input");

        let mut collected = String::new();
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
        while tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(std::time::Duration::from_millis(200), rx.recv()).await {
                Ok(Ok(bytes)) => {
                    collected.push_str(&String::from_utf8_lossy(&bytes));
                    if collected.contains("AGI_PTY_OK") || collected.contains("AGI_PTY_UNSAFE") {
                        break;
                    }
                }
                _ => continue,
            }
        }
        assert!(
            !collected.contains("AGI_PTY_UNSAFE"),
            "PTY inherited host credentials"
        );
        assert!(
            collected.contains("AGI_PTY_OK"),
            "PTY output marker missing"
        );
        mgr.resize(&info.terminal_id, 120, 40).expect("resize");
        assert!(mgr.close(&info.terminal_id));
    }

    #[test]
    fn resolve_terminal_cwd_allows_secondary_folder_and_blocks_outside() {
        let base =
            std::env::temp_dir().join(format!("agistack-term-multi-{}", uuid::Uuid::new_v4()));
        let primary = base.join("primary");
        let extra = base.join("extra");
        let outside = base.join("outside");
        std::fs::create_dir_all(&primary).unwrap();
        std::fs::create_dir_all(&extra).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        let roots = crate::mounted_roots::MountedRoots::new(vec![primary.clone(), extra.clone()])
            .snapshot();
        let resolved = resolve_terminal_cwd(&roots, extra.to_str()).unwrap();
        assert_eq!(resolved, extra.canonicalize().unwrap());

        let err = resolve_terminal_cwd(&roots, outside.to_str()).unwrap_err();
        assert!(err.to_string().contains("escapes"));

        let _ = std::fs::remove_dir_all(&base);
    }
}
