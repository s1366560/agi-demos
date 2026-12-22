//! Windows ConPTY backend for interactive local workbench terminals.
//!
//! Connects the spawned Windows shell through `CreatePseudoConsole` rather than
//! raw standard stream pipes so xterm.js raw VT input (Backspace, arrow/delete
//! editing keys, Ctrl+C) and `ResizePseudoConsole` work with real Windows
//! console semantics.

use std::ffi::{c_void, OsStr};
use std::fs::File;
use std::io;
use std::iter;
use std::mem::{size_of, zeroed};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::FromRawHandle;
use std::path::Path;
use std::ptr::{null, null_mut};
use std::sync::{Arc, Mutex};

use agistack_core::ports::{CoreError, CoreResult};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE, WAIT_TIMEOUT};
use windows_sys::Win32::System::Console::{
    ClosePseudoConsole, CreatePseudoConsole, ResizePseudoConsole, SetConsoleCtrlHandler, COORD,
    HPCON,
};
use windows_sys::Win32::System::Pipes::CreatePipe;
use windows_sys::Win32::System::Threading::{
    CreateProcessW, DeleteProcThreadAttributeList, InitializeProcThreadAttributeList,
    TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject, CREATE_UNICODE_ENVIRONMENT,
    EXTENDED_STARTUPINFO_PRESENT, LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_INFORMATION,
    PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, STARTF_USESTDHANDLES, STARTUPINFOEXW,
};

use super::{
    build_windows_command_line, build_windows_environment_block, spawn_output_reader,
    strip_windows_verbatim_prefix, TerminalOutput,
};

const PROCESS_TERMINATE_WAIT_MS: u32 = 2_000;

struct ConPtyState {
    process: HANDLE,
    hpc: HPCON,
}

// SAFETY: Windows kernel process handles (`HANDLE`) and pseudoconsole handles
// (`HPCON`) are process-wide kernel objects safe to access across threads when
// synchronized behind a `Mutex`.
unsafe impl Send for ConPtyState {}

pub(super) struct WindowsConPty {
    state: Mutex<ConPtyState>,
}

impl WindowsConPty {
    pub(super) fn spawn(
        terminal_id: &str,
        cwd: &Path,
        shell: &str,
        cols: u16,
        rows: u16,
        output: Arc<TerminalOutput>,
    ) -> CoreResult<(File, Self)> {
        // Processes started detached, in a new process group, or under desktop/CI
        // launchers inherit PEB `CONSOLE_IGNORE_CTRL_C`, which Windows propagates
        // into the ConPTY console host and spawned shells so `\x03` fails to
        // interrupt foreground commands. Clearing the ignore attribute preserves
        // registered host Ctrl handlers while restoring normal Ctrl+C delivery.
        // SAFETY: Passing `(None, 0)` clears only the inheritable ignore-Ctrl+C flag.
        let _ = unsafe { SetConsoleCtrlHandler(None, 0) };

        let (pty_in_read, pty_in_write) = create_pipe_pair("conpty input")?;
        let (pty_out_read, pty_out_write) = create_pipe_pair("conpty output")?;

        let size = make_coord(cols, rows);
        let mut hpc: HPCON = 0;
        // SAFETY: `pty_in_read` and `pty_out_write` are valid open pipe handles
        // and `hpc` is a valid out pointer.
        let hr = unsafe {
            CreatePseudoConsole(size, pty_in_read.raw(), pty_out_write.raw(), 0, &mut hpc)
        };
        if hr < 0 || hpc == 0 {
            return Err(CoreError::Tool(format!(
                "CreatePseudoConsole failed: HRESULT 0x{:08x}",
                hr as u32
            )));
        }
        let hpc_guard = OwnedHpcon(hpc);

        let attr_list = ProcThreadAttrList::with_pseudoconsole(hpc_guard.raw())?;

        // SAFETY: `STARTUPINFOEXW` is a plain Win32 C struct initialized with zeros.
        let mut startup: STARTUPINFOEXW = unsafe { zeroed() };
        startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        // Explicitly set STARTF_USESTDHANDLES with null hStdInput/hStdOutput/hStdError
        // so Windows does not duplicate redirected parent stdio pipes (such as when
        // Electron spawns agistack-host or under CI runners) into the child and bypass ConPTY.
        startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        startup.lpAttributeList = attr_list.as_ptr();

        let mut cmdline = build_windows_command_line(shell)?;
        let cwd_clean = strip_windows_verbatim_prefix(cwd);
        let cwd_wide = encode_wide_nul(cwd_clean.as_os_str(), "terminal cwd")?;
        let env_block = build_windows_environment_block(std::env::vars_os())?;

        // SAFETY: `PROCESS_INFORMATION` is a plain Win32 out struct.
        let mut proc_info: PROCESS_INFORMATION = unsafe { zeroed() };
        // SAFETY: All wide buffers, the attribute list, and `startup` stay live
        // across `CreateProcessW`. `bInheritHandles` is 0 so no host handles leak
        // into the shell; ConPTY attaches via `PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE`.
        let created = unsafe {
            CreateProcessW(
                null(),
                cmdline.as_mut_ptr(),
                null(),
                null(),
                0,
                EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
                env_block.as_ptr().cast::<c_void>(),
                cwd_wide.as_ptr(),
                &startup.StartupInfo,
                &mut proc_info,
            )
        };
        if created == 0 {
            return Err(CoreError::Tool(format!(
                "CreateProcessW failed for '{shell}': {}",
                io::Error::last_os_error()
            )));
        }

        if !proc_info.hThread.is_null() && proc_info.hThread != INVALID_HANDLE_VALUE {
            // SAFETY: We do not need the primary thread handle after spawn.
            unsafe {
                CloseHandle(proc_info.hThread);
            }
        }
        let process_guard = OwnedHandle(proc_info.hProcess);

        // Drop attribute list and host copies of the ConPTY slave pipe ends so
        // the reader observes EOF cleanly when the console or child closes.
        drop(attr_list);
        drop(pty_in_read);
        drop(pty_out_write);

        // SAFETY: Both handles are freshly created valid pipe handles whose
        // ownership transfers exclusively to `std::fs::File`.
        let writer_file = unsafe { File::from_raw_handle(pty_in_write.into_raw()) };
        let reader_file = unsafe { File::from_raw_handle(pty_out_read.into_raw()) };

        spawn_output_reader(format!("conpty-read-{terminal_id}"), reader_file, output)?;

        let conpty = Self {
            state: Mutex::new(ConPtyState {
                process: process_guard.into_raw(),
                hpc: hpc_guard.into_raw(),
            }),
        };
        Ok((writer_file, conpty))
    }

    pub(super) fn resize(&self, cols: u16, rows: u16) -> CoreResult<()> {
        let guard = self
            .state
            .lock()
            .map_err(|_| CoreError::Tool("terminal conpty lock poisoned".into()))?;
        if guard.hpc == 0 {
            return Err(CoreError::Tool("terminal pseudoconsole is closed".into()));
        }
        let size = make_coord(cols, rows);
        // SAFETY: `guard.hpc` is a live `HPCON` protected by `self.state`.
        let hr = unsafe { ResizePseudoConsole(guard.hpc, size) };
        if hr < 0 {
            return Err(CoreError::Tool(format!(
                "ResizePseudoConsole failed: HRESULT 0x{:08x}",
                hr as u32
            )));
        }
        Ok(())
    }

    pub(super) fn is_alive(&self) -> bool {
        let Ok(guard) = self.state.lock() else {
            return false;
        };
        if guard.process.is_null() || guard.process == INVALID_HANDLE_VALUE {
            return false;
        }
        // SAFETY: `guard.process` is a valid open process handle while held under the lock.
        unsafe { WaitForSingleObject(guard.process, 0) == WAIT_TIMEOUT }
    }

    pub(super) fn kill(&self) {
        let (process, hpc) = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let process = std::mem::replace(&mut guard.process, null_mut());
            let hpc = std::mem::replace(&mut guard.hpc, 0);
            (process, hpc)
        };

        if !process.is_null() && process != INVALID_HANDLE_VALUE {
            // SAFETY: Ownership of `process` was taken exclusively out of `self.state`.
            unsafe {
                if WaitForSingleObject(process, 0) == WAIT_TIMEOUT {
                    let _ = TerminateProcess(process, 1);
                    let _ = WaitForSingleObject(process, PROCESS_TERMINATE_WAIT_MS);
                }
                CloseHandle(process);
            }
        }

        if hpc != 0 {
            // SAFETY: Ownership of `hpc` was taken exclusively out of `self.state`.
            // The background reader thread drains `pty_out_read` outside the mutex
            // so `ClosePseudoConsole` cannot deadlock waiting on output drain.
            unsafe {
                ClosePseudoConsole(hpc);
            }
        }
    }
}

impl Drop for WindowsConPty {
    fn drop(&mut self) {
        self.kill();
    }
}

fn make_coord(cols: u16, rows: u16) -> COORD {
    COORD {
        X: cols.min(i16::MAX as u16) as i16,
        Y: rows.min(i16::MAX as u16) as i16,
    }
}

struct OwnedHandle(HANDLE);

impl OwnedHandle {
    fn raw(&self) -> HANDLE {
        self.0
    }

    fn into_raw(mut self) -> HANDLE {
        std::mem::replace(&mut self.0, null_mut())
    }
}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
            // SAFETY: This guard owns the Win32 handle exclusively.
            unsafe {
                CloseHandle(self.0);
            }
            self.0 = null_mut();
        }
    }
}

struct OwnedHpcon(HPCON);

impl OwnedHpcon {
    fn raw(&self) -> HPCON {
        self.0
    }

    fn into_raw(mut self) -> HPCON {
        std::mem::replace(&mut self.0, 0)
    }
}

impl Drop for OwnedHpcon {
    fn drop(&mut self) {
        if self.0 != 0 {
            // SAFETY: This guard owns the pseudoconsole handle exclusively.
            unsafe {
                ClosePseudoConsole(self.0);
            }
            self.0 = 0;
        }
    }
}

struct ProcThreadAttrList {
    _storage: Vec<usize>,
    ptr: LPPROC_THREAD_ATTRIBUTE_LIST,
}

impl ProcThreadAttrList {
    fn with_pseudoconsole(hpc: HPCON) -> CoreResult<Self> {
        let mut required_bytes: usize = 0;
        // SAFETY: Probing with null attribute list and count=1 is the documented
        // Win32 pattern to compute the required buffer size.
        unsafe {
            InitializeProcThreadAttributeList(null_mut(), 1, 0, &mut required_bytes);
        }
        if required_bytes == 0 {
            return Err(CoreError::Tool(format!(
                "InitializeProcThreadAttributeList size probe failed: {}",
                io::Error::last_os_error()
            )));
        }

        let mut storage = vec![0usize; required_bytes.div_ceil(size_of::<usize>())];
        let ptr: LPPROC_THREAD_ATTRIBUTE_LIST = storage.as_mut_ptr().cast::<c_void>();
        // SAFETY: `storage` is pointer-aligned and at least `required_bytes` long.
        if unsafe { InitializeProcThreadAttributeList(ptr, 1, 0, &mut required_bytes) } == 0 {
            return Err(CoreError::Tool(format!(
                "InitializeProcThreadAttributeList failed: {}",
                io::Error::last_os_error()
            )));
        }

        let guard = Self {
            _storage: storage,
            ptr,
        };

        // SAFETY: Per Microsoft ConPTY documentation, `lpValue` for
        // `PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE` is the `HPCON` value cast directly
        // to `*const c_void` (not a pointer to the variable), with `cbSize = size_of::<HPCON>()`.
        if unsafe {
            UpdateProcThreadAttribute(
                guard.ptr,
                0,
                PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize,
                hpc as *const c_void,
                size_of::<HPCON>(),
                null_mut(),
                null(),
            )
        } == 0
        {
            return Err(CoreError::Tool(format!(
                "UpdateProcThreadAttribute(PSEUDOCONSOLE) failed: {}",
                io::Error::last_os_error()
            )));
        }

        Ok(guard)
    }

    fn as_ptr(&self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
        self.ptr
    }
}

impl Drop for ProcThreadAttrList {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            // SAFETY: `self.ptr` was initialized by `InitializeProcThreadAttributeList`
            // and its backing `Vec<usize>` remains alive until after this drop finishes.
            unsafe {
                DeleteProcThreadAttributeList(self.ptr);
            }
            self.ptr = null_mut();
        }
    }
}

fn create_pipe_pair(label: &str) -> CoreResult<(OwnedHandle, OwnedHandle)> {
    let mut read_handle: HANDLE = null_mut();
    let mut write_handle: HANDLE = null_mut();
    // SAFETY: Valid out pointers; null security attributes create non-inheritable pipes.
    if unsafe { CreatePipe(&mut read_handle, &mut write_handle, null(), 0) } == 0 {
        return Err(CoreError::Tool(format!(
            "CreatePipe failed for {label}: {}",
            io::Error::last_os_error()
        )));
    }
    Ok((OwnedHandle(read_handle), OwnedHandle(write_handle)))
}

fn encode_wide_nul(value: &OsStr, label: &str) -> CoreResult<Vec<u16>> {
    let encoded: Vec<u16> = value.encode_wide().chain(iter::once(0)).collect();
    if encoded.len() == 1 || encoded[..encoded.len() - 1].contains(&0) {
        return Err(CoreError::Tool(format!(
            "invalid {label}: empty or embedded NUL"
        )));
    }
    Ok(encoded)
}

#[cfg(test)]
mod tests {
    use std::mem::zeroed;
    use std::time::{Duration, Instant};

    use tokio::sync::broadcast;
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::System::Console::{
        GetConsoleScreenBufferInfo, GetStdHandle, CONSOLE_SCREEN_BUFFER_INFO, STD_OUTPUT_HANDLE,
    };

    use super::strip_windows_verbatim_prefix;
    use crate::TerminalManager;

    fn strip_vt_sequences(input: &str) -> String {
        let bytes = input.as_bytes();
        let mut out = String::with_capacity(input.len());
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == 0x1b {
                i += 1;
                if i >= bytes.len() {
                    break;
                }
                match bytes[i] {
                    b'[' => {
                        i += 1;
                        while i < bytes.len() && !(0x40..=0x7e).contains(&bytes[i]) {
                            i += 1;
                        }
                        if i < bytes.len() {
                            i += 1;
                        }
                    }
                    b']' => {
                        i += 1;
                        while i < bytes.len() {
                            if bytes[i] == 0x07 {
                                i += 1;
                                break;
                            }
                            if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'\\' {
                                i += 2;
                                break;
                            }
                            i += 1;
                        }
                    }
                    _ => {
                        i += 1;
                    }
                }
                continue;
            }
            if let Some(ch) = input[i..].chars().next() {
                out.push(ch);
                i += ch.len_utf8();
            } else {
                i += 1;
            }
        }
        out
    }

    async fn wait_for_marker(
        rx: &mut broadcast::Receiver<Vec<u8>>,
        raw: &mut String,
        timeout: Duration,
        predicate: impl Fn(&str) -> bool,
    ) -> String {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let cleaned = strip_vt_sequences(raw);
            if predicate(&cleaned) {
                return cleaned;
            }
            let now = tokio::time::Instant::now();
            if now >= deadline {
                return cleaned;
            }
            let remaining = (deadline - now).min(Duration::from_millis(200));
            match tokio::time::timeout(remaining, rx.recv()).await {
                Ok(Ok(bytes)) => raw.push_str(&String::from_utf8_lossy(&bytes)),
                Ok(Err(broadcast::error::RecvError::Lagged(_))) => continue,
                Ok(Err(broadcast::error::RecvError::Closed)) => return strip_vt_sequences(raw),
                Err(_) => continue,
            }
        }
    }

    #[test]
    #[ignore = "conpty probe helper invoked inside the pseudoconsole by resize test"]
    fn conpty_dim_probe_helper() {
        let Ok(tag) = std::env::var("AGI_DIM_TAG") else {
            return;
        };
        // SAFETY: `STD_OUTPUT_HANDLE` is a standard Win32 handle selector.
        let stdout = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) };
        assert!(
            !stdout.is_null() && stdout != INVALID_HANDLE_VALUE,
            "invalid ConPTY stdout handle"
        );
        // SAFETY: `CONSOLE_SCREEN_BUFFER_INFO` is a plain Win32 C struct.
        let mut csbi: CONSOLE_SCREEN_BUFFER_INFO = unsafe { zeroed() };
        // SAFETY: `stdout` is an open console output handle and `csbi` is a valid out pointer.
        let ok = unsafe { GetConsoleScreenBufferInfo(stdout, &mut csbi) };
        assert_ne!(
            ok,
            0,
            "GetConsoleScreenBufferInfo failed inside ConPTY: {}",
            std::io::Error::last_os_error()
        );
        let width = csbi.srWindow.Right - csbi.srWindow.Left + 1;
        let height = csbi.srWindow.Bottom - csbi.srWindow.Top + 1;
        println!("\nAGI_DIM_{tag}={width}x{height}");
    }

    #[tokio::test]
    async fn windows_conpty_processes_editing_keys_cwd_and_env_scrubbing() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let expected_leaf = tmp
            .path()
            .file_name()
            .and_then(|n| n.to_str())
            .expect("tempdir leaf");
        let expected_prompt = format!("{expected_leaf}>");

        let mgr = TerminalManager::new(tmp.path());
        let info = mgr.spawn(None, 80, 24).expect("spawn Windows ConPTY");
        let (replay, mut rx) = mgr.subscribe(&info.terminal_id).expect("subscribe");
        let mut raw = String::from_utf8_lossy(&replay).into_owned();

        let boot = wait_for_marker(&mut rx, &mut raw, Duration::from_secs(10), |s| {
            s.contains(&expected_prompt)
        })
        .await;
        assert!(
            boot.contains(&expected_prompt),
            "initial cmd prompt missing expected workspace leaf ({expected_prompt}): {boot:?}"
        );
        let mut pos = boot.len();

        // 1. Real Backspace (\x7f sent by xterm.js) deletes typed characters before Enter.
        // Separate assignment and echo lines ensure echoed command input cannot satisfy the marker.
        mgr.write_input(&info.terminal_id, b"set P=AGI_BKXX\x7f\x7fSP\r")
            .expect("write backspace sequence");
        let after_set_p = wait_for_marker(&mut rx, &mut raw, Duration::from_secs(10), |s| {
            s.get(pos..).is_some_and(|t| t.contains(&expected_prompt))
        })
        .await;
        pos = after_set_p.len();

        mgr.write_input(&info.terminal_id, b"echo %P%_OK\r")
            .expect("echo edited P");
        let after_bs = wait_for_marker(&mut rx, &mut raw, Duration::from_secs(10), |s| {
            s.get(pos..)
                .is_some_and(|t| t.contains("AGI_BKSP_OK") && t.contains(&expected_prompt))
        })
        .await;
        assert!(
            after_bs
                .get(pos..)
                .is_some_and(|t| t.contains("AGI_BKSP_OK")),
            "ConPTY Backspace editing failed; output: {after_bs:?}"
        );
        pos = after_bs.len();

        // 2. Real VT Left-Arrow (\x1b[D) + Delete (\x1b[3~) + Right-Arrow (\x1b[C) edits mid-line
        // and appends 'W' at the end (works identically in both insert and overstrike modes).
        mgr.write_input(
            &info.terminal_id,
            b"set Q=AGI_ARZRO\x1b[D\x1b[D\x1b[D\x1b[3~\x1b[C\x1b[CW\r",
        )
        .expect("write arrow+delete sequence");
        let after_set_q = wait_for_marker(&mut rx, &mut raw, Duration::from_secs(10), |s| {
            s.get(pos..).is_some_and(|t| t.contains(&expected_prompt))
        })
        .await;
        pos = after_set_q.len();

        mgr.write_input(&info.terminal_id, b"echo %Q%_OK\r")
            .expect("echo edited Q");
        let after_arrow = wait_for_marker(&mut rx, &mut raw, Duration::from_secs(10), |s| {
            s.get(pos..)
                .is_some_and(|t| t.contains("AGI_ARROW_OK") && t.contains(&expected_prompt))
        })
        .await;
        assert!(
            after_arrow
                .get(pos..)
                .is_some_and(|t| t.contains("AGI_ARROW_OK")),
            "ConPTY Left-Arrow + Delete + Right-Arrow editing failed; output: {after_arrow:?}"
        );
        pos = after_arrow.len();

        // 3. Verify cwd started inside isolated temp workspace (not C:\Windows) and AGISTACK_* secrets are scrubbed.
        let expected_cwd_suffix = format!("\\{expected_leaf}").to_ascii_lowercase();
        mgr.write_input(&info.terminal_id, b"echo AGI_CWD_VAL=%CD%\r")
            .expect("write cwd probe");
        let after_cwd = wait_for_marker(&mut rx, &mut raw, Duration::from_secs(10), |s| {
            s.get(pos..).is_some_and(|t| {
                t.match_indices("AGI_CWD_VAL=").any(|(idx, _)| {
                    let rest = &t[idx + 12..];
                    !rest.starts_with("%CD%")
                        && rest.to_ascii_lowercase().contains(&expected_cwd_suffix)
                }) && t.contains(&expected_prompt)
            })
        })
        .await;
        assert!(
            after_cwd.get(pos..).is_some_and(|t| {
                t.match_indices("AGI_CWD_VAL=").any(|(idx, _)| {
                    let rest = &t[idx + 12..];
                    !rest.starts_with("%CD%")
                        && rest.to_ascii_lowercase().contains(&expected_cwd_suffix)
                })
            }),
            "ConPTY cwd did not preserve isolated temp workspace ({expected_leaf}); output: {after_cwd:?}"
        );
        pos = after_cwd.len();

        mgr.write_input(
            &info.terminal_id,
            b"if defined AGISTACK_IPC_SECRET (echo AGI_ENV=LEAK_%OS%) else (echo AGI_ENV=CLEAN_%OS%)\r",
        )
        .expect("write env probe");
        let after_env = wait_for_marker(&mut rx, &mut raw, Duration::from_secs(10), |s| {
            s.get(pos..).is_some_and(|t| {
                t.contains("AGI_ENV=CLEAN_Windows_NT") || t.contains("AGI_ENV=LEAK_Windows_NT")
            })
        })
        .await;
        assert!(
            after_env.get(pos..).is_some_and(|t| {
                t.contains("AGI_ENV=CLEAN_Windows_NT") && !t.contains("AGI_ENV=LEAK_Windows_NT")
            }),
            "ConPTY env scrubbing check failed; output: {after_env:?}"
        );

        assert!(mgr.close(&info.terminal_id));
    }

    #[tokio::test]
    async fn windows_conpty_ctrl_c_interrupts_bounded_wait_and_keeps_prompt_usable() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let expected_leaf = tmp
            .path()
            .file_name()
            .and_then(|n| n.to_str())
            .expect("tempdir leaf");
        let expected_prompt = format!("{expected_leaf}>");

        let mgr = TerminalManager::new(tmp.path());
        let info = mgr.spawn(None, 80, 24).expect("spawn Windows ConPTY");
        let (replay, mut rx) = mgr.subscribe(&info.terminal_id).expect("subscribe");
        let mut raw = String::from_utf8_lossy(&replay).into_owned();

        let boot = wait_for_marker(&mut rx, &mut raw, Duration::from_secs(10), |s| {
            s.contains(&expected_prompt)
        })
        .await;
        assert!(
            boot.contains(&expected_prompt),
            "initial cmd prompt missing: {boot:?}"
        );

        // Bounded 20-second ping wait; wait for real `Reply from ` output (not echoed command)
        // before sending Ctrl+C so ping.exe is actively in its wait loop.
        mgr.write_input(
            &info.terminal_id,
            b"ping -n 20 127.0.0.1 && echo AGI_WAIT_DONE_%OS%\r",
        )
        .expect("start bounded ping");
        let started = wait_for_marker(&mut rx, &mut raw, Duration::from_secs(10), |s| {
            s.contains("Reply from ")
        })
        .await;
        assert!(
            started.contains("Reply from "),
            "bounded ping did not emit first reply; output: {started:?}"
        );

        let interrupt_start = Instant::now();
        mgr.write_input(&info.terminal_id, b"\x03")
            .expect("send Ctrl+C");

        let after_ctrl_c = wait_for_marker(&mut rx, &mut raw, Duration::from_secs(8), |s| {
            s.split_once("Reply from ")
                .is_some_and(|(_, tail)| tail.contains(&expected_prompt))
        })
        .await;
        assert!(
            after_ctrl_c
                .split_once("Reply from ")
                .is_some_and(|(_, tail)| tail.contains(&expected_prompt)),
            "Ctrl+C did not interrupt ping back to cmd prompt; output: {after_ctrl_c:?}"
        );
        let pos = after_ctrl_c.len();

        mgr.write_input(&info.terminal_id, b"echo AGI_AFTER_CTRL_C=%OS%\r")
            .expect("write post-interrupt command");
        let recovered = wait_for_marker(&mut rx, &mut raw, Duration::from_secs(10), |s| {
            s.get(pos..)
                .is_some_and(|t| t.contains("AGI_AFTER_CTRL_C=Windows_NT"))
        })
        .await;
        let elapsed = interrupt_start.elapsed();
        assert!(
            recovered
                .get(pos..)
                .is_some_and(|t| t.contains("AGI_AFTER_CTRL_C=Windows_NT")),
            "prompt did not execute command after Ctrl+C; output: {recovered:?}"
        );
        assert!(
            !recovered.contains("AGI_WAIT_DONE_Windows_NT"),
            "bounded wait finished instead of being interrupted; output: {recovered:?}"
        );
        assert!(
            elapsed < Duration::from_secs(10),
            "Ctrl+C recovery took too long ({elapsed:?}), wait likely was not interrupted"
        );
        assert!(mgr.close(&info.terminal_id));
    }

    #[tokio::test]
    async fn windows_conpty_resize_updates_actual_console_dimensions() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let expected_leaf = tmp
            .path()
            .file_name()
            .and_then(|n| n.to_str())
            .expect("tempdir leaf");
        let expected_prompt = format!("{expected_leaf}>");
        let exe = strip_windows_verbatim_prefix(&std::env::current_exe().expect("current_exe"));
        let probe_cmd = format!(
            "\"{}\" --exact terminal::conpty_windows::tests::conpty_dim_probe_helper --ignored --nocapture\r",
            exe.display()
        );

        let mgr = TerminalManager::new(tmp.path());
        let info = mgr.spawn(None, 80, 24).expect("spawn Windows ConPTY");
        let (replay, mut rx) = mgr.subscribe(&info.terminal_id).expect("subscribe");
        let mut raw = String::from_utf8_lossy(&replay).into_owned();

        let boot = wait_for_marker(&mut rx, &mut raw, Duration::from_secs(10), |s| {
            s.contains(&expected_prompt)
        })
        .await;
        assert!(
            boot.contains(&expected_prompt),
            "initial cmd prompt missing: {boot:?}"
        );
        let mut pos = boot.len();

        mgr.write_input(&info.terminal_id, b"set AGI_DIM_TAG=INIT\r")
            .expect("set init dim tag");
        let after_tag1 = wait_for_marker(&mut rx, &mut raw, Duration::from_secs(10), |s| {
            s.get(pos..).is_some_and(|t| t.contains(&expected_prompt))
        })
        .await;
        pos = after_tag1.len();

        mgr.write_input(&info.terminal_id, probe_cmd.as_bytes())
            .expect("probe initial size");
        let init_out = wait_for_marker(&mut rx, &mut raw, Duration::from_secs(15), |s| {
            s.get(pos..)
                .is_some_and(|t| t.contains("AGI_DIM_INIT=80x24") && t.contains(&expected_prompt))
        })
        .await;
        assert!(
            init_out
                .get(pos..)
                .is_some_and(|t| t.contains("AGI_DIM_INIT=80x24")),
            "expected initial 80x24 ConPTY window size; output: {init_out:?}"
        );
        pos = init_out.len();

        mgr.resize(&info.terminal_id, 132, 41)
            .expect("resize ConPTY to 132x41");
        tokio::time::sleep(Duration::from_millis(200)).await;

        mgr.write_input(&info.terminal_id, b"set AGI_DIM_TAG=NEXT\r")
            .expect("set next dim tag");
        let after_tag2 = wait_for_marker(&mut rx, &mut raw, Duration::from_secs(10), |s| {
            s.get(pos..).is_some_and(|t| t.contains(&expected_prompt))
        })
        .await;
        pos = after_tag2.len();

        mgr.write_input(&info.terminal_id, probe_cmd.as_bytes())
            .expect("probe resized size");
        let next_out = wait_for_marker(&mut rx, &mut raw, Duration::from_secs(15), |s| {
            s.get(pos..)
                .is_some_and(|t| t.contains("AGI_DIM_NEXT=132x41") && t.contains(&expected_prompt))
        })
        .await;
        assert!(
            next_out
                .get(pos..)
                .is_some_and(|t| t.contains("AGI_DIM_NEXT=132x41")),
            "expected resized 132x41 ConPTY window size; output: {next_out:?}"
        );

        let listed = mgr.list();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].cols, 132);
        assert_eq!(listed[0].rows, 41);
        assert!(listed[0].alive);

        assert!(mgr.close(&info.terminal_id));
    }
}
