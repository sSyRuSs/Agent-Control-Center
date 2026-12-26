//! Shared multi-provider runtime types and subprocess I/O safety helpers.

use crate::app_server::{
    AppServerClient, AppServerEvent, HumanDecision, HumanRequest, ManagedTurnResult,
    ThreadStartParams, ThreadStartResult, TurnProgress, TurnStartParams, TurnStartResult,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::VecDeque,
    io::{self, BufRead},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

pub const MAX_STDIO_LINE_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_STDERR_TAIL_BYTES: usize = 8 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ProviderKind {
    #[default]
    Codex,
    Antigravity,
}

impl ProviderKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Antigravity => "antigravity",
        }
    }

    pub fn display_name(&self) -> &'static str {
        match self {
            Self::Codex => "Codex",
            Self::Antigravity => "Antigravity",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "codex" => Some(Self::Codex),
            "antigravity" | "agy" => Some(Self::Antigravity),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ProviderAvailability {
    pub available: bool,
    pub message: String,
}

impl ProviderAvailability {
    pub fn ready(message: impl Into<String>) -> Self {
        Self {
            available: true,
            message: message.into(),
        }
    }

    pub fn unavailable(message: impl Into<String>) -> Self {
        Self {
            available: false,
            message: message.into(),
        }
    }
}

/// Strips Windows extended verbatim path prefixes (`\\?\` and `\\?\UNC\`) that
/// `fs::canonicalize()` adds on Windows and that break many CLI tools and UI displays.
pub fn strip_windows_verbatim_prefix(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    if let Some(unc) = raw.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{unc}"))
    } else if let Some(stripped) = raw.strip_prefix(r"\\?\") {
        PathBuf::from(stripped)
    } else {
        path.to_path_buf()
    }
}

pub fn display_clean_path(path: &Path) -> String {
    strip_windows_verbatim_prefix(path)
        .to_string_lossy()
        .into_owned()
}

/// Reads a single newline-delimited line up to `max_bytes` without failing on
/// invalid UTF-8 and without unbounded allocation on gigantic lines.
/// Returns `Ok(None)` on EOF, or `Ok(Some((line_without_crlf, was_truncated)))`.
pub fn read_bounded_lossy_line<R: BufRead>(
    reader: &mut R,
    max_bytes: usize,
) -> io::Result<Option<(String, bool)>> {
    let limit = max_bytes.max(1);
    let mut kept = Vec::new();
    let mut truncated = false;
    let mut saw_any = false;

    loop {
        let available = match reader.fill_buf() {
            Ok(buf) => buf,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        if available.is_empty() {
            break;
        }
        saw_any = true;
        let newline_pos = available.iter().position(|byte| *byte == b'\n');
        let consume_len = match newline_pos {
            Some(pos) => pos + 1,
            None => available.len(),
        };
        let slice = match newline_pos {
            Some(pos) => &available[..pos],
            None => available,
        };
        if kept.len() < limit {
            let remaining = limit - kept.len();
            if slice.len() <= remaining {
                kept.extend_from_slice(slice);
            } else {
                kept.extend_from_slice(&slice[..remaining]);
                truncated = true;
            }
        } else if !slice.is_empty() {
            truncated = true;
        }
        reader.consume(consume_len);
        if newline_pos.is_some() {
            break;
        }
    }

    if !saw_any {
        return Ok(None);
    }
    if kept.last() == Some(&b'\r') {
        kept.pop();
    }
    let text = String::from_utf8_lossy(&kept).into_owned();
    Ok(Some((text, truncated)))
}

#[cfg(windows)]
pub fn hide_windows_console(command: &mut std::process::Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    command.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
pub fn hide_windows_console(_command: &mut std::process::Command) {}

/// Runs a short CLI probe or metadata command with `hide_windows_console`,
/// piped stdout/stderr drained on background threads, and a hard timeout that
/// kills and reaps the child if exceeded.
pub fn run_command_with_timeout(
    cmd: &mut std::process::Command,
    timeout: Duration,
) -> Result<std::process::Output, String> {
    use std::io::Read;
    use std::process::Stdio;
    use std::time::Instant;

    hide_windows_console(cmd);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .map_err(|error| format!("Could not spawn command: {error}"))?;
    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();

    let stdout_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut pipe) = stdout_pipe.take() {
            let _ = pipe.read_to_end(&mut buf);
        }
        buf
    });
    let stderr_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut pipe) = stderr_pipe.take() {
            let _ = pipe.read_to_end(&mut buf);
        }
        buf
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = stdout_handle.join();
                    let _ = stderr_handle.join();
                    return Err(format!(
                        "Command timed out after {}s",
                        timeout.as_secs().max(1)
                    ));
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = stdout_handle.join();
                let _ = stderr_handle.join();
                return Err(format!("Could not wait for command: {error}"));
            }
        }
    };

    let stdout = stdout_handle.join().unwrap_or_default();
    let stderr = stderr_handle.join().unwrap_or_default();
    Ok(std::process::Output {
        status,
        stdout,
        stderr,
    })
}

#[derive(Clone, Default)]
pub struct StderrTail {
    buf: Arc<Mutex<VecDeque<u8>>>,
}

impl StderrTail {
    pub fn new() -> Self {
        Self {
            buf: Arc::new(Mutex::new(VecDeque::with_capacity(MAX_STDERR_TAIL_BYTES))),
        }
    }

    pub fn push_bytes(&self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        if let Ok(mut guard) = self.buf.lock() {
            let take = if bytes.len() > MAX_STDERR_TAIL_BYTES {
                &bytes[bytes.len() - MAX_STDERR_TAIL_BYTES..]
            } else {
                bytes
            };
            let overflow = guard
                .len()
                .saturating_add(take.len())
                .saturating_sub(MAX_STDERR_TAIL_BYTES);
            for _ in 0..overflow {
                guard.pop_front();
            }
            guard.extend(take.iter().copied());
        }
    }

    pub fn snippet(&self) -> String {
        let bytes = match self.buf.lock() {
            Ok(guard) => guard.iter().copied().collect::<Vec<u8>>(),
            Err(_) => return String::new(),
        };
        let text = String::from_utf8_lossy(&bytes);
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return String::new();
        }
        let mut lines: Vec<&str> = trimmed
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .collect();
        if lines.len() > 6 {
            lines = lines.split_off(lines.len() - 6);
        }
        let joined = lines.join(" | ");
        let chars: Vec<char> = joined.chars().collect();
        if chars.len() > 400 {
            chars[chars.len() - 400..].iter().collect()
        } else {
            joined
        }
    }
}

#[derive(Clone)]
pub enum ManagedRuntime {
    Codex(AppServerClient),
    Antigravity(crate::antigravity_cli::AntigravityCliClient),
}

impl ManagedRuntime {
    pub fn provider(&self) -> ProviderKind {
        match self {
            Self::Codex(_) => ProviderKind::Codex,
            Self::Antigravity(_) => ProviderKind::Antigravity,
        }
    }

    pub fn start_thread(&self, params: ThreadStartParams) -> Result<ThreadStartResult, String> {
        match self {
            Self::Codex(client) => client.start_thread(params),
            Self::Antigravity(client) => client.start_thread(params),
        }
    }

    pub fn start_turn(&self, params: TurnStartParams) -> Result<TurnStartResult, String> {
        match self {
            Self::Codex(client) => client.start_turn(params),
            Self::Antigravity(client) => client.start_turn(params),
        }
    }

    pub fn wait_turn(&self, turn_id: &str, timeout: Duration) -> Result<ManagedTurnResult, String> {
        match self {
            Self::Codex(client) => client.wait_turn(turn_id, timeout),
            Self::Antigravity(client) => client.wait_turn(turn_id, timeout),
        }
    }

    pub fn turn_progress(&self, turn_id: &str) -> Result<TurnProgress, String> {
        match self {
            Self::Codex(client) => client.turn_progress(turn_id),
            Self::Antigravity(client) => client.turn_progress(turn_id),
        }
    }

    pub fn interrupt(&self, thread_id: &str, turn_id: &str) -> Result<(), String> {
        match self {
            Self::Codex(client) => client.interrupt(thread_id, turn_id),
            Self::Antigravity(client) => client.interrupt(thread_id, turn_id),
        }
    }

    pub fn respond_to_human_request(
        &self,
        request: &HumanRequest,
        decision: HumanDecision,
    ) -> Result<(), String> {
        match self {
            Self::Codex(client) => client.respond_to_human_request(request, decision),
            Self::Antigravity(_) => Err(
                "Antigravity headless mode does not emit interactive protocol approval requests"
                    .into(),
            ),
        }
    }

    pub fn drain_events(&self) -> Vec<AppServerEvent> {
        match self {
            Self::Codex(client) => client.drain_events(),
            Self::Antigravity(client) => client.drain_events(),
        }
    }

    pub fn is_alive(&self) -> bool {
        match self {
            Self::Codex(client) => client.is_alive(),
            Self::Antigravity(client) => client.is_alive(),
        }
    }

    pub fn shutdown(&self) {
        match self {
            Self::Codex(client) => client.shutdown(),
            Self::Antigravity(client) => client.shutdown(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn strip_windows_verbatim_prefix_handles_drive_and_unc() {
        assert_eq!(
            strip_windows_verbatim_prefix(Path::new(r"\\?\C:\repo\app")),
            PathBuf::from(r"C:\repo\app")
        );
        assert_eq!(
            strip_windows_verbatim_prefix(Path::new(r"\\?\UNC\server\share\dir")),
            PathBuf::from(r"\\server\share\dir")
        );
        assert_eq!(
            strip_windows_verbatim_prefix(Path::new("/home/user/repo")),
            PathBuf::from("/home/user/repo")
        );
    }

    #[test]
    fn read_bounded_lossy_line_handles_non_utf8_and_oversized_lines() {
        let mut data = Vec::new();
        data.extend_from_slice(b"hello ");
        data.extend_from_slice(&[0xff, 0xfe]);
        data.extend_from_slice(b"\r\n");
        data.extend_from_slice(&vec![b'a'; 1024]);
        data.push(b'\n');
        data.extend_from_slice(b"next-line\n");

        let mut reader = Cursor::new(data);
        let (first, trunc1) = read_bounded_lossy_line(&mut reader, 64).unwrap().unwrap();
        assert!(!trunc1);
        assert!(first.starts_with("hello "));

        let (second, trunc2) = read_bounded_lossy_line(&mut reader, 64).unwrap().unwrap();
        assert!(trunc2);
        assert_eq!(second.len(), 64);

        let (third, trunc3) = read_bounded_lossy_line(&mut reader, 64).unwrap().unwrap();
        assert!(!trunc3);
        assert_eq!(third, "next-line");
        assert!(read_bounded_lossy_line(&mut reader, 64).unwrap().is_none());
    }

    #[test]
    fn stderr_tail_caps_size_and_formats_recent_lines() {
        let tail = StderrTail::new();
        tail.push_bytes(&vec![b'x'; MAX_STDERR_TAIL_BYTES + 128]);
        tail.push_bytes(b"\nline-a\nline-b\n");
        let snippet = tail.snippet();
        assert!(snippet.contains("line-a | line-b"));
        assert!(snippet.len() <= 400);
    }

    #[test]
    fn provider_kind_defaults_to_codex_and_parses_aliases() {
        assert_eq!(ProviderKind::default(), ProviderKind::Codex);
        assert_eq!(ProviderKind::parse("codex"), Some(ProviderKind::Codex));
        assert_eq!(
            ProviderKind::parse("Antigravity"),
            Some(ProviderKind::Antigravity)
        );
        assert_eq!(ProviderKind::parse("agy"), Some(ProviderKind::Antigravity));
        assert_eq!(ProviderKind::parse("unknown"), None);
    }

    #[cfg(unix)]
    #[test]
    fn run_command_with_timeout_returns_output_and_kills_hung_children() {
        let mut ok_cmd = std::process::Command::new("sh");
        ok_cmd.args(["-c", "printf 'hello'"]);
        let out = run_command_with_timeout(&mut ok_cmd, Duration::from_secs(2)).unwrap();
        assert!(out.status.success());
        assert_eq!(String::from_utf8_lossy(&out.stdout), "hello");

        let mut slow_cmd = std::process::Command::new("sh");
        slow_cmd.args(["-c", "sleep 5"]);
        let err = run_command_with_timeout(&mut slow_cmd, Duration::from_millis(120)).unwrap_err();
        assert!(err.contains("timed out"));
    }
}
