//! Non-interactive, AI-Agent-friendly command execution backend.
//!
//! Reused by both:
//! - `28118/tcp` P2P `ConnType::TERMINAL` (`TerminalAction::Exec` -> `TerminalResponse::ExecResult`)
//! - `28117/tcp` Web Admin (`POST /api/terminal/exec`)
//!
//! Executes commands without allocating an interactive PTY, cleanly separating `stdout` and
//! `stderr`, preventing pager/prompt hangs via non-interactive environment defaults, capping
//! output buffers without deadlocking child pipes, and killing the entire child process group
//! if `timeout_secs` expires.

use base::message_proto::{ExecTerminal, TerminalExecResult};
use bytes::Bytes;
#[cfg(unix)]
use hbb_common::libc;
use hbb_common::log;
use std::{
    io::{Read, Write},
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

#[cfg(target_os = "windows")]
use hbb_common::protobuf::Message as _;

const DEFAULT_EXEC_TIMEOUT_SECS: u32 = 120;
const MAX_EXEC_TIMEOUT_SECS: u32 = 3600;
const DEFAULT_MAX_OUTPUT_BYTES: usize = 4 * 1024 * 1024; // 4 MiB per stream
const HARD_MAX_OUTPUT_BYTES: usize = 32 * 1024 * 1024; // 32 MiB hard ceiling

fn read_capped_stream<R: Read>(mut reader: R, max_bytes: usize) -> (Vec<u8>, bool) {
    let mut out = Vec::new();
    let mut truncated = false;
    let mut chunk = [0u8; 8192];
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                if out.len() < max_bytes {
                    let take = (max_bytes - out.len()).min(n);
                    out.extend_from_slice(&chunk[..take]);
                    if take < n {
                        truncated = true;
                    }
                } else {
                    truncated = true;
                }
            }
            Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    (out, truncated)
}

#[cfg(not(target_os = "windows"))]
fn default_posix_shell() -> String {
    if let Ok(sh) = std::env::var("SHELL") {
        if !sh.trim().is_empty() && Path::new(&sh).exists() {
            return sh;
        }
    }
    for cand in ["/bin/bash", "/usr/bin/bash", "/bin/zsh", "/bin/sh"] {
        if Path::new(cand).exists() {
            return cand.to_owned();
        }
    }
    "sh".to_owned()
}

fn apply_ai_noninteractive_env(cmd: &mut Command) {
    cmd.env("TERM", "dumb")
        .env("PAGER", "cat")
        .env("GIT_PAGER", "cat")
        .env("SYSTEMD_PAGER", "cat")
        .env("MANPAGER", "cat")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("DEBIAN_FRONTEND", "noninteractive");
}

pub fn execute_command(
    exec: ExecTerminal,
    _user_token: Option<super::terminal_service::UserToken>,
) -> TerminalExecResult {
    #[cfg(target_os = "windows")]
    if let Some(tok) = _user_token {
        return execute_via_windows_user_token(&exec, tok);
    }
    execute_command_as_current_user(&exec)
}

pub fn execute_command_as_current_user(exec: &ExecTerminal) -> TerminalExecResult {
    let started = Instant::now();
    let mut res = TerminalExecResult::new();
    res.request_id = exec.request_id.clone();

    let cmd_trimmed = exec.command.trim();
    if cmd_trimmed.is_empty() {
        res.exit_code = -1;
        res.error = "Empty command".to_owned();
        return res;
    }

    let timeout_secs = if exec.timeout_secs == 0 {
        DEFAULT_EXEC_TIMEOUT_SECS
    } else {
        exec.timeout_secs.min(MAX_EXEC_TIMEOUT_SECS)
    };
    let max_output = if exec.max_output_bytes == 0 {
        DEFAULT_MAX_OUTPUT_BYTES
    } else {
        (exec.max_output_bytes as usize).clamp(4096, HARD_MAX_OUTPUT_BYTES)
    };

    #[cfg(not(target_os = "windows"))]
    let mut cmd = {
        use std::os::unix::process::CommandExt;
        let mut c = if !exec.args.is_empty() {
            let mut c = Command::new(cmd_trimmed);
            c.args(&exec.args);
            c
        } else {
            let mut c = Command::new(default_posix_shell());
            c.arg("-c").arg(&exec.command);
            c
        };
        c.process_group(0);
        c
    };

    #[cfg(target_os = "windows")]
    let mut cmd = {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW_FLAG: u32 = 0x08000000;
        let mut c = if !exec.args.is_empty() {
            let mut c = Command::new(cmd_trimmed);
            c.args(&exec.args);
            c
        } else {
            let ps = super::terminal_helper::get_default_shell();
            let mut c = Command::new(&ps);
            if ps.to_ascii_lowercase().contains("cmd.exe") {
                c.args(["/D", "/S", "/C", &exec.command]);
            } else {
                c.args([
                    "-NoLogo",
                    "-NoProfile",
                    "-NonInteractive",
                    "-Command",
                    &exec.command,
                ]);
            }
            c
        };
        c.creation_flags(CREATE_NO_WINDOW_FLAG);
        c
    };

    apply_ai_noninteractive_env(&mut cmd);
    for (k, v) in &exec.env {
        if !k.trim().is_empty() {
            cmd.env(k, v);
        }
    }
    if !exec.cwd.trim().is_empty() {
        let cwd_path = Path::new(exec.cwd.trim());
        if !cwd_path.is_dir() {
            res.exit_code = -1;
            res.error = format!("Working directory does not exist: {}", exec.cwd.trim());
            return res;
        }
        cmd.current_dir(cwd_path);
    }

    let has_stdin = !exec.stdin_data.is_empty();
    cmd.stdin(if has_stdin {
        Stdio::piped()
    } else {
        Stdio::null()
    })
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            res.exit_code = -1;
            res.error = format!("Failed to spawn command: {}", e);
            return res;
        }
    };

    let child_pid = child.id();

    if let Some(mut stdin_pipe) = child.stdin.take() {
        let input_bytes = exec.stdin_data.clone();
        thread::spawn(move || {
            let _ = stdin_pipe.write_all(&input_bytes);
            let _ = stdin_pipe.flush();
        });
    }

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let out_handle = thread::spawn(move || match stdout_pipe {
        Some(r) => read_capped_stream(r, max_output),
        None => (Vec::new(), false),
    });
    let err_handle = thread::spawn(move || match stderr_pipe {
        Some(r) => read_capped_stream(r, max_output),
        None => (Vec::new(), false),
    });

    let deadline = started + Duration::from_secs(timeout_secs as u64);
    let mut timed_out = false;
    let exit_code = loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                break status.code().unwrap_or_else(|| {
                    #[cfg(unix)]
                    {
                        use std::os::unix::process::ExitStatusExt;
                        status.signal().map(|sig| 128 + sig).unwrap_or(-1)
                    }
                    #[cfg(not(unix))]
                    {
                        -1
                    }
                });
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    timed_out = true;
                    kill_process_tree(child_pid);
                    let _ = child.kill();
                    let _ = child.wait();
                    break 124;
                }
                thread::sleep(Duration::from_millis(12));
            }
            Err(e) => {
                log::warn!("Wait error on command pid {}: {}", child_pid, e);
                let _ = child.kill();
                let _ = child.wait();
                break -1;
            }
        }
    };

    let (stdout_vec, out_trunc) = out_handle.join().unwrap_or_default();
    let (stderr_vec, err_trunc) = err_handle.join().unwrap_or_default();

    res.exit_code = exit_code;
    res.stdout_data = Bytes::from(stdout_vec);
    res.stderr_data = Bytes::from(stderr_vec);
    res.timed_out = timed_out;
    res.truncated = out_trunc || err_trunc;
    res.duration_ms = started.elapsed().as_millis() as u64;
    res
}

fn kill_process_tree(pid: u32) {
    #[cfg(unix)]
    unsafe {
        // Negative PID sends SIGKILL to the entire process group created via process_group(0)
        if pid > 1 {
            let _ = libc::kill(-(pid as i32), libc::SIGKILL);
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = Command::new("taskkill")
            .args(["/F", "/T", "/PID", &pid.to_string()])
            .creation_flags(0x08000000)
            .status();
    }
}

#[cfg(target_os = "windows")]
fn execute_via_windows_user_token(
    exec: &ExecTerminal,
    user_token: super::terminal_service::UserToken,
) -> TerminalExecResult {
    use std::{ffi::OsStr, os::windows::ffi::OsStrExt, ptr};
    use windows::{
        core::{PCWSTR, PWSTR},
        Win32::{
            Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0},
            System::{
                Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock},
                Threading::{
                    CreateProcessAsUserW, TerminateProcess, WaitForSingleObject, CREATE_NO_WINDOW,
                    CREATE_UNICODE_ENVIRONMENT, PROCESS_CREATION_FLAGS, PROCESS_INFORMATION,
                    STARTUPINFOW,
                },
            },
        },
    };

    let mut fallback_err = TerminalExecResult::new();
    fallback_err.request_id = exec.request_id.clone();
    fallback_err.exit_code = -1;

    let Ok(exe_path) = std::env::current_exe() else {
        fallback_err.error = "Failed to resolve current executable path".to_owned();
        return fallback_err;
    };
    let nonce = uuid::Uuid::new_v4().to_string();
    let tmp_dir = std::env::temp_dir();
    let req_path = tmp_dir.join(format!("lld_exec_req_{}.pb", nonce));
    let res_path = tmp_dir.join(format!("lld_exec_res_{}.pb", nonce));

    struct TempCleanup(std::path::PathBuf, std::path::PathBuf);
    impl Drop for TempCleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
            let _ = std::fs::remove_file(&self.1);
        }
    }
    let _cleanup = TempCleanup(req_path.clone(), res_path.clone());

    let Ok(req_bytes) = exec.write_to_bytes() else {
        fallback_err.error = "Failed to serialize ExecTerminal".to_owned();
        return fallback_err;
    };
    if let Err(e) = std::fs::write(&req_path, req_bytes) {
        fallback_err.error = format!("Failed to stage exec request: {}", e);
        return fallback_err;
    }

    let exe_wide: Vec<u16> = OsStr::new(exe_path.as_os_str())
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let cmd_line = format!(
        "\"{}\" --exec-helper \"{}\" \"{}\"",
        exe_path.display(),
        req_path.display(),
        res_path.display()
    );
    let mut cmd_wide: Vec<u16> = OsStr::new(&cmd_line)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    let mut si: STARTUPINFOW = unsafe { std::mem::zeroed() };
    si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
    let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };

    let mut env_ptr: *mut std::ffi::c_void = ptr::null_mut();
    let env_ok = unsafe {
        CreateEnvironmentBlock(
            &mut env_ptr,
            Some(HANDLE(user_token.as_raw() as _)),
            true,
        )
    }
    .is_ok();
    let flags = CREATE_NO_WINDOW
        | if env_ok {
            CREATE_UNICODE_ENVIRONMENT
        } else {
            PROCESS_CREATION_FLAGS(0)
        };

    let spawned = unsafe {
        CreateProcessAsUserW(
            Some(HANDLE(user_token.as_raw() as _)),
            PCWSTR(exe_wide.as_ptr()),
            Some(PWSTR(cmd_wide.as_mut_ptr())),
            None,
            None,
            false,
            flags,
            if env_ok { Some(env_ptr) } else { None },
            PCWSTR::null(),
            &si,
            &mut pi,
        )
    };
    if env_ok && !env_ptr.is_null() {
        unsafe {
            let _ = DestroyEnvironmentBlock(env_ptr);
        }
    }
    if let Err(e) = spawned {
        fallback_err.error = format!("CreateProcessAsUserW failed: {}", e);
        return fallback_err;
    }

    let timeout_ms = exec
        .timeout_secs
        .max(1)
        .min(MAX_EXEC_TIMEOUT_SECS)
        .saturating_add(5)
        * 1000;
    let wait_rc = unsafe { WaitForSingleObject(pi.hProcess, timeout_ms) };
    if wait_rc != WAIT_OBJECT_0 {
        unsafe {
            let _ = TerminateProcess(pi.hProcess, 124);
        }
    }
    unsafe {
        let _ = CloseHandle(pi.hProcess);
        let _ = CloseHandle(pi.hThread);
    }

    match std::fs::read(&res_path)
        .ok()
        .and_then(|b| TerminalExecResult::parse_from_bytes(&b).ok())
    {
        Some(r) => r,
        None => {
            fallback_err.error = "Exec helper did not produce result".to_owned();
            fallback_err
        }
    }
}

#[cfg(target_os = "windows")]
pub fn run_windows_exec_helper_cli(args: &[String]) {
    if args.len() < 2 {
        return;
    }
    let req_path = &args[0];
    let res_path = &args[1];
    let Ok(bytes) = std::fs::read(req_path) else {
        return;
    };
    let Ok(req) = ExecTerminal::parse_from_bytes(&bytes) else {
        return;
    };
    let res = execute_command_as_current_user(&req);
    if let Ok(out) = res.write_to_bytes() {
        let _ = std::fs::write(res_path, out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_interactive_exec_separates_stdout_stderr_and_exit_code() {
        let mut req = ExecTerminal::new();
        req.request_id = "req-1".to_owned();
        #[cfg(not(target_os = "windows"))]
        {
            req.command = "printf 'hello-out'; printf 'hello-err' >&2; exit 7".to_owned();
        }
        #[cfg(target_os = "windows")]
        {
            req.command = "cmd.exe".to_owned();
            req.args = vec![
                "/C".to_owned(),
                "echo hello-out& echo hello-err 1>&2& exit /b 7".to_owned(),
            ];
        }
        let res = execute_command_as_current_user(&req);
        assert_eq!(res.request_id, "req-1");
        assert_eq!(res.exit_code, 7);
        assert!(!res.timed_out);
        assert!(res.error.is_empty());
        assert!(String::from_utf8_lossy(&res.stdout_data).contains("hello-out"));
        assert!(String::from_utf8_lossy(&res.stderr_data).contains("hello-err"));
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn non_interactive_exec_supports_stdin_env_cwd_and_timeout_killpg() {
        let mut req = ExecTerminal::new();
        req.command = "cat && printf ':%s:%s' \"$AI_TEST_VAR\" \"$(pwd)\"".to_owned();
        req.cwd = "/tmp".to_owned();
        req.env.insert("AI_TEST_VAR".to_owned(), "ok42".to_owned());
        req.stdin_data = Bytes::from_static(b"piped-in");
        let res = execute_command_as_current_user(&req);
        assert_eq!(res.exit_code, 0);
        let out = String::from_utf8_lossy(&res.stdout_data);
        assert!(out.starts_with("piped-in:ok42:"), "unexpected out={}", out);

        // Verify hard timeout kills child process group promptly
        let mut hang = ExecTerminal::new();
        hang.command = "sleep 30".to_owned();
        hang.timeout_secs = 1;
        let t0 = Instant::now();
        let hang_res = execute_command_as_current_user(&hang);
        assert!(hang_res.timed_out);
        assert_eq!(hang_res.exit_code, 124);
        assert!(t0.elapsed() < Duration::from_secs(5));
    }
}
