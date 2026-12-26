//! Headless NDJSON (`stream-json`) runtime client for Google Antigravity CLI (`agy`).
//!
//! Enforces per-role permission boundaries:
//! - `planner` and `reviewer` run with `--mode plan --sandbox` (read-only).
//! - `coder`, `mobile-dev`, and `tester` run with `--mode auto --sandbox`.

use crate::{
    app_server::{
        AppServerEvent, ManagedTurnResult, ThreadStartParams, ThreadStartResult, TurnProgress,
        TurnStartParams, TurnStartResult,
    },
    runtime::{
        display_clean_path, read_bounded_lossy_line, strip_windows_verbatim_prefix,
        ProviderAvailability, StderrTail, MAX_STDIO_LINE_BYTES,
    },
};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, VecDeque},
    ffi::OsString,
    fs,
    io::{BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        Arc, Condvar, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

const MAX_EVENT_BACKLOG: usize = 2_000;
const MAX_COMPLETED_TURNS: usize = 64;

#[derive(Clone)]
struct ThreadSpec {
    cwd: String,
    role: String,
    model: Option<String>,
    effort: Option<String>,
    conversation_id: Option<String>,
}

#[derive(Default)]
struct TurnState {
    thread_id: String,
    status: Option<String>,
    structured_output: Option<Value>,
    input_tokens: u64,
    output_tokens: u64,
    error: Option<String>,
}

#[derive(Default)]
struct SharedState {
    dead: Option<String>,
    events: VecDeque<AppServerEvent>,
    threads: HashMap<String, ThreadSpec>,
    turns: HashMap<String, TurnState>,
    completed_turn_order: VecDeque<String>,
}

struct Inner {
    program: OsString,
    base_args: Vec<OsString>,
    active_children: Mutex<HashMap<String, Child>>,
    state: Mutex<SharedState>,
    changed: Condvar,
    next_id: AtomicU64,
    handles: AtomicUsize,
    shutting_down: AtomicBool,
}

/// Cloneable headless Antigravity CLI client matching `AppServerClient`'s orchestration contract.
pub struct AntigravityCliClient {
    inner: Arc<Inner>,
}

impl Clone for AntigravityCliClient {
    fn clone(&self) -> Self {
        self.inner.handles.fetch_add(1, Ordering::Relaxed);
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

impl Drop for AntigravityCliClient {
    fn drop(&mut self) {
        if self.inner.handles.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.shutdown();
        }
    }
}

struct TempSchemaGuard(PathBuf);

impl Drop for TempSchemaGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

impl AntigravityCliClient {
    pub fn new() -> Result<Self, String> {
        let bin = discover_antigravity_binary()?;
        Ok(Self::with_command(bin.into_os_string(), Vec::new()))
    }

    pub fn with_command(program: OsString, base_args: Vec<OsString>) -> Self {
        Self {
            inner: Arc::new(Inner {
                program,
                base_args,
                active_children: Mutex::new(HashMap::new()),
                state: Mutex::new(SharedState::default()),
                changed: Condvar::new(),
                next_id: AtomicU64::new(1),
                handles: AtomicUsize::new(1),
                shutting_down: AtomicBool::new(false),
            }),
        }
    }

    pub fn start_thread(&self, params: ThreadStartParams) -> Result<ThreadStartResult, String> {
        let cwd = checked_cwd(&params.cwd)?;
        let seq = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
        let thread_id = format!("agy-thread-{seq}");
        let mut state = self.inner.state.lock().map_err(lock_error)?;
        if let Some(dead) = &state.dead {
            return Err(dead.clone());
        }
        if state.threads.len() >= MAX_COMPLETED_TURNS {
            if let Some(evict) = state.threads.keys().next().cloned() {
                state.threads.remove(&evict);
            }
        }
        state.threads.insert(
            thread_id.clone(),
            ThreadSpec {
                cwd,
                role: params.role,
                model: nonempty(params.model),
                effort: nonempty(params.effort),
                conversation_id: None,
            },
        );
        Ok(ThreadStartResult { thread_id })
    }

    pub fn start_turn(&self, params: TurnStartParams) -> Result<TurnStartResult, String> {
        if params.thread_id.trim().is_empty() || params.prompt.trim().is_empty() {
            return Err("thread id and prompt are required".into());
        }
        if !params.output_schema.is_object() {
            return Err("output schema must be a JSON object".into());
        }
        let seq = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
        let turn_id = format!("agy-turn-{seq}");
        let spec = {
            let mut state = self.inner.state.lock().map_err(lock_error)?;
            if let Some(dead) = &state.dead {
                return Err(dead.clone());
            }
            let spec = state
                .threads
                .get(&params.thread_id)
                .cloned()
                .ok_or("No managed Antigravity thread registered for this thread id")?;
            state.turns.insert(
                turn_id.clone(),
                TurnState {
                    thread_id: params.thread_id.clone(),
                    ..Default::default()
                },
            );
            spec
        };

        let remove_turn = |inner: &Arc<Inner>, id: &str| {
            if let Ok(mut state) = inner.state.lock() {
                state.turns.remove(id);
            }
        };

        let schema_path = std::env::temp_dir().join(format!(
            "acc-agy-schema-{}-{seq}.json",
            std::process::id()
        ));
        let schema_bytes = match serde_json::to_vec(&params.output_schema) {
            Ok(bytes) => bytes,
            Err(e) => {
                remove_turn(&self.inner, &turn_id);
                return Err(format!("Could not serialize output schema: {e}"));
            }
        };
        if let Err(e) = fs::write(&schema_path, schema_bytes) {
            remove_turn(&self.inner, &turn_id);
            return Err(format!("Could not write temporary output schema: {e}"));
        }
        let schema_guard = TempSchemaGuard(schema_path.clone());

        let turn_args = build_turn_args(
            &spec.role,
            &schema_path,
            spec.model.as_deref(),
            spec.effort.as_deref(),
            spec.conversation_id.as_deref(),
        );
        let mut command = Command::new(&self.inner.program);
        command.current_dir(&spec.cwd);
        if !self.inner.base_args.is_empty() {
            command.args(&self.inner.base_args);
            command.arg("--");
        }
        command
            .args(&turn_args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        hide_windows_console(&mut command);

        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(e) => {
                remove_turn(&self.inner, &turn_id);
                return Err(format!("Could not start Antigravity CLI (agy): {e}"));
            }
        };
        let mut stdin = match child.stdin.take() {
            Some(stdin) => stdin,
            None => {
                let _ = child.kill();
                let _ = child.wait();
                remove_turn(&self.inner, &turn_id);
                return Err("Antigravity CLI has no stdin".into());
            }
        };
        let stdout = match child.stdout.take() {
            Some(stdout) => stdout,
            None => {
                let _ = child.kill();
                let _ = child.wait();
                remove_turn(&self.inner, &turn_id);
                return Err("Antigravity CLI has no stdout".into());
            }
        };
        let stderr = match child.stderr.take() {
            Some(stderr) => stderr,
            None => {
                let _ = child.kill();
                let _ = child.wait();
                remove_turn(&self.inner, &turn_id);
                return Err("Antigravity CLI has no stderr".into());
            }
        };

        let user_envelope = json!({
            "event": "user",
            "message": { "content": params.prompt }
        });
        let write_result = serde_json::to_writer(&mut stdin, &user_envelope)
            .map_err(|e| format!("Could not encode Antigravity prompt: {e}"))
            .and_then(|_| {
                stdin
                    .write_all(b"\n")
                    .and_then(|_| stdin.flush())
                    .map_err(|e| format!("Could not send prompt to Antigravity CLI: {e}"))
            });
        drop(stdin);
        if let Err(error) = write_result {
            let _ = child.kill();
            let _ = child.wait();
            remove_turn(&self.inner, &turn_id);
            return Err(error);
        }

        {
            let mut active = self.inner.active_children.lock().map_err(lock_error)?;
            if self.inner.shutting_down.load(Ordering::SeqCst) {
                drop(active);
                let _ = child.kill();
                let _ = child.wait();
                remove_turn(&self.inner, &turn_id);
                return Err("Antigravity CLI runtime is shutting down".into());
            }
            active.insert(turn_id.clone(), child);
        }

        let stderr_tail = StderrTail::new();
        let stderr_clone = stderr_tail.clone();
        thread::spawn(move || {
            let mut reader = BufReader::new(stderr);
            let mut sink = [0_u8; 4096];
            while let Ok(n) = reader.read(&mut sink) {
                if n == 0 {
                    break;
                }
                stderr_clone.push_bytes(&sink[..n]);
            }
        });

        let inner = Arc::clone(&self.inner);
        let thread_id_for_reader = params.thread_id.clone();
        let turn_id_for_reader = turn_id.clone();
        thread::spawn(move || {
            let _guard = schema_guard;
            let mut reader = BufReader::new(stdout);
            loop {
                match read_bounded_lossy_line(&mut reader, MAX_STDIO_LINE_BYTES) {
                    Ok(None) => break,
                    Ok(Some((line, truncated))) => {
                        if truncated {
                            push_event(
                                &inner,
                                AppServerEvent {
                                    method: "transport/warning".into(),
                                    params: json!({
                                        "threadId": thread_id_for_reader,
                                        "turnId": turn_id_for_reader,
                                        "message": format!("Truncated oversized Antigravity output line exceeding {MAX_STDIO_LINE_BYTES} bytes")
                                    }),
                                },
                            );
                            continue;
                        }
                        if line.trim().is_empty() {
                            continue;
                        }
                        match serde_json::from_str::<Value>(&line) {
                            Ok(msg) => apply_ndjson_event(
                                &inner,
                                &thread_id_for_reader,
                                &turn_id_for_reader,
                                &msg,
                            ),
                            Err(error) => push_event(
                                &inner,
                                AppServerEvent {
                                    method: "transport/warning".into(),
                                    params: json!({
                                        "threadId": thread_id_for_reader,
                                        "turnId": turn_id_for_reader,
                                        "message": format!("Invalid JSON from Antigravity CLI: {error}")
                                    }),
                                },
                            ),
                        }
                    }
                    Err(error) => {
                        finalize_turn_on_exit(
                            &inner,
                            &thread_id_for_reader,
                            &turn_id_for_reader,
                            Some(format!("Could not read Antigravity CLI output: {error}")),
                            &stderr_tail,
                        );
                        return;
                    }
                }
            }
            finalize_turn_on_exit(
                &inner,
                &thread_id_for_reader,
                &turn_id_for_reader,
                None,
                &stderr_tail,
            );
        });

        Ok(TurnStartResult {
            thread_id: params.thread_id,
            turn_id,
        })
    }

    pub fn wait_turn(&self, turn_id: &str, timeout: Duration) -> Result<ManagedTurnResult, String> {
        if timeout.is_zero() {
            return Err("turn wait timeout must be greater than zero".into());
        }
        let deadline = Instant::now() + timeout;
        let mut state = self.inner.state.lock().map_err(lock_error)?;
        loop {
            if let Some(turn) = state.turns.get(turn_id) {
                if let Some(status) = turn.status.as_deref() {
                    return Ok(turn_result(turn_id, turn, status));
                }
            }
            if let Some(dead) = &state.dead {
                return Err(dead.clone());
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(format!("Timed out waiting for Antigravity turn {turn_id}"));
            }
            let (next, wait) = self
                .inner
                .changed
                .wait_timeout(state, remaining)
                .map_err(lock_error)?;
            state = next;
            if wait.timed_out() {
                if let Some(turn) = state.turns.get(turn_id) {
                    if let Some(status) = turn.status.as_deref() {
                        return Ok(turn_result(turn_id, turn, status));
                    }
                }
                if let Some(dead) = &state.dead {
                    return Err(dead.clone());
                }
                return Err(format!("Timed out waiting for Antigravity turn {turn_id}"));
            }
        }
    }

    pub fn turn_progress(&self, turn_id: &str) -> Result<TurnProgress, String> {
        let state = self.inner.state.lock().map_err(lock_error)?;
        if let Some(error) = &state.dead {
            return Err(error.clone());
        }
        let turn = state
            .turns
            .get(turn_id)
            .ok_or_else(|| format!("Unknown managed Antigravity turn {turn_id}"))?;
        Ok(TurnProgress {
            input_tokens: turn.input_tokens,
            output_tokens: turn.output_tokens,
            terminal: turn.status.is_some(),
            status: turn.status.clone(),
            human_requests: Vec::new(),
        })
    }

    pub fn interrupt(&self, _thread_id: &str, turn_id: &str) -> Result<(), String> {
        if let Ok(mut state) = self.inner.state.lock() {
            let mut marked = false;
            if let Some(turn) = state.turns.get_mut(turn_id) {
                if turn.status.is_none() {
                    turn.status = Some("interrupted".into());
                    turn.error = Some("Antigravity turn was interrupted".into());
                    marked = true;
                }
            }
            if marked {
                record_completed_turn(&mut state, turn_id);
            }
        }
        self.inner.changed.notify_all();
        if let Ok(mut children) = self.inner.active_children.lock() {
            if let Some(mut child) = children.remove(turn_id) {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
        Ok(())
    }

    pub fn drain_events(&self) -> Vec<AppServerEvent> {
        match self.inner.state.lock() {
            Ok(mut state) => state.events.drain(..).collect(),
            Err(_) => Vec::new(),
        }
    }

    pub fn is_alive(&self) -> bool {
        if self.inner.shutting_down.load(Ordering::SeqCst) {
            return false;
        }
        self.inner
            .state
            .lock()
            .map(|state| state.dead.is_none())
            .unwrap_or(false)
    }

    pub fn shutdown(&self) {
        if self.inner.shutting_down.swap(true, Ordering::SeqCst) {
            return;
        }
        if let Ok(mut state) = self.inner.state.lock() {
            state.dead = Some("Antigravity CLI runtime was shut down".into());
            for turn in state.turns.values_mut() {
                if turn.status.is_none() {
                    turn.status = Some("interrupted".into());
                    turn.error = Some("Antigravity CLI runtime was shut down".into());
                }
            }
        }
        self.inner.changed.notify_all();
        if let Ok(mut children) = self.inner.active_children.lock() {
            for (_, mut child) in children.drain() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }
}

pub fn mode_for_role(role: &str) -> &'static str {
    match role {
        "coder" | "mobile-dev" | "tester" => "auto",
        _ => "plan",
    }
}

fn strip_effort_suffix_if_present(model: &str) -> &str {
    for suffix in ["-minimal", "-low", "-medium", "-high", "-xhigh"] {
        if let Some(base) = model.strip_suffix(suffix) {
            if !base.is_empty() {
                return base;
            }
        }
    }
    model
}

fn has_nonempty_error(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::String(text)) => !text.trim().is_empty(),
        Some(Value::Bool(flag)) => *flag,
        Some(_) => true,
    }
}

pub fn build_turn_args(
    role: &str,
    schema_path: &Path,
    model: Option<&str>,
    effort: Option<&str>,
    conversation_id: Option<&str>,
) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec![
        "--input-format".into(),
        "stream-json".into(),
        "--output-format".into(),
        "stream-json".into(),
        "--mode".into(),
        mode_for_role(role).into(),
        "--sandbox".into(),
        "--json-schema".into(),
        schema_path.as_os_str().to_os_string(),
    ];
    let clean_effort = effort.map(str::trim).filter(|e| !e.is_empty());
    if let Some(model) = model.map(str::trim).filter(|m| !m.is_empty()) {
        let effective_model = if clean_effort.is_some() {
            strip_effort_suffix_if_present(model)
        } else {
            model
        };
        args.push("--model".into());
        args.push(effective_model.into());
    }
    if let Some(effort) = clean_effort {
        args.push("--effort".into());
        args.push(effort.into());
    }
    if let Some(cid) = conversation_id.map(str::trim).filter(|c| !c.is_empty()) {
        args.push("--conversation".into());
        args.push(cid.into());
    }
    args
}

pub fn discover_antigravity_binary() -> Result<PathBuf, String> {
    if let Some(override_bin) = std::env::var_os("ANTIGRAVITY_CLI_BIN") {
        let candidate = PathBuf::from(override_bin);
        if candidate.is_file() {
            return Ok(candidate);
        }
        return Err(format!(
            "ANTIGRAVITY_CLI_BIN does not point to an existing file: {}",
            candidate.display()
        ));
    }
    let names: &[&str] = if cfg!(windows) {
        &["agy.exe", "agy.cmd", "agy"]
    } else {
        &["agy"]
    };
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            for name in names {
                let candidate = dir.join(name);
                if candidate.is_file() && is_executable(&candidate) {
                    return Ok(candidate);
                }
            }
        }
    }
    #[cfg(windows)]
    {
        if let Some(local) = dirs::data_local_dir() {
            let candidate = local.join("Programs").join("Antigravity").join("agy.exe");
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }
    Err("Antigravity CLI (agy) was not found on PATH. Install agy and sign in once with `agy login`.".into())
}

pub fn probe_binary_available() -> ProviderAvailability {
    match discover_antigravity_binary() {
        Ok(bin) => {
            let mut command = Command::new(&bin);
            command.arg("--version");
            match crate::runtime::run_command_with_timeout(&mut command, Duration::from_secs(5)) {
                Ok(output) if output.status.success() => {
                    let version = String::from_utf8_lossy(&output.stdout).trim().to_owned();
                    let label = if version.is_empty() {
                        format!("Antigravity CLI ready ({})", display_clean_path(&bin))
                    } else {
                        format!("Antigravity CLI ready ({version})")
                    };
                    ProviderAvailability::ready(label)
                }
                Ok(output) => {
                    let detail = String::from_utf8_lossy(&output.stderr).trim().to_owned();
                    ProviderAvailability::unavailable(if detail.is_empty() {
                        format!("Antigravity CLI returned exit status {}", output.status)
                    } else {
                        format!("Antigravity CLI check failed: {detail}")
                    })
                }
                Err(error) => ProviderAvailability::unavailable(format!(
                    "Could not execute Antigravity CLI: {error}"
                )),
            }
        }
        Err(error) => ProviderAvailability::unavailable(error),
    }
}

fn apply_ndjson_event(inner: &Arc<Inner>, thread_id: &str, turn_id: &str, msg: &Value) {
    let event_type = msg.get("event").and_then(Value::as_str).unwrap_or("");
    let mut state = match inner.state.lock() {
        Ok(guard) => guard,
        Err(_) => return,
    };
    match event_type {
        "init" => {
            if let Some(cid) = msg
                .get("conversation_id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                if let Some(thread) = state.threads.get_mut(thread_id) {
                    thread.conversation_id = Some(cid.to_owned());
                }
            }
            push_event_locked(
                &mut state.events,
                AppServerEvent {
                    method: "thread/started".into(),
                    params: json!({
                        "threadId": thread_id,
                        "turnId": turn_id,
                        "conversationId": msg.get("conversation_id").cloned().unwrap_or(Value::Null),
                        "init": msg.get("init").cloned().unwrap_or(Value::Null),
                    }),
                },
            );
        }
        "step_update" => {
            let update = msg.get("step_update").unwrap_or(&Value::Null);
            let step_state = update.get("state").and_then(Value::as_str).unwrap_or("");
            let step_type = update.get("step_type").and_then(Value::as_str).unwrap_or("");
            if let Some(usage) = update.get("usage") {
                if let Some(turn) = state.turns.get_mut(turn_id) {
                    if let Some(input) = usage.get("input_tokens").and_then(Value::as_u64) {
                        turn.input_tokens = turn.input_tokens.max(input);
                    }
                    if let Some(output) = usage.get("output_tokens").and_then(Value::as_u64) {
                        turn.output_tokens = turn.output_tokens.max(output);
                    }
                }
            }
            if step_type == "agent_response" {
                if let Some(delta) = update
                    .get("text_delta")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    push_event_locked(
                        &mut state.events,
                        AppServerEvent {
                            method: "item/agentMessage/delta".into(),
                            params: json!({
                                "threadId": thread_id,
                                "turnId": turn_id,
                                "itemId": format!("step-{}", update.get("step_index").and_then(Value::as_u64).unwrap_or(0)),
                                "delta": delta,
                            }),
                        },
                    );
                }
            } else if step_type == "tool" {
                let tool_info = update.get("tool_info").unwrap_or(&Value::Null);
                let tool_name = update
                    .get("tool_name")
                    .and_then(Value::as_str)
                    .or_else(|| tool_info.get("name").and_then(Value::as_str))
                    .unwrap_or("tool");
                let params_obj = tool_info.get("parameters").unwrap_or(&Value::Null);
                let tool_failed = has_nonempty_error(tool_info.get("error"));
                let item = if tool_name == "run_command" {
                    json!({
                        "type": "commandExecution",
                        "command": params_obj.get("CommandLine").and_then(Value::as_str).unwrap_or(tool_name),
                        "status": if tool_failed { "failed" } else if step_state == "DONE" { "completed" } else { "inProgress" },
                    })
                } else if matches!(tool_name, "write_file" | "edit_file" | "write_to_file" | "replace_file_content") {
                    let path = params_obj
                        .get("Path")
                        .or_else(|| params_obj.get("TargetFile"))
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    json!({
                        "type": "fileChange",
                        "changes": if path.is_empty() { json!([]) } else { json!([{"path": path}]) },
                        "status": if tool_failed { "failed" } else if step_state == "DONE" { "completed" } else { "inProgress" },
                    })
                } else {
                    json!({
                        "type": "mcpToolCall",
                        "server": "antigravity",
                        "tool": tool_name,
                        "status": if tool_failed { "failed" } else if step_state == "DONE" { "completed" } else { "inProgress" },
                    })
                };
                let method = if step_state == "DONE" {
                    "item/completed"
                } else {
                    "item/started"
                };
                push_event_locked(
                    &mut state.events,
                    AppServerEvent {
                        method: method.into(),
                        params: json!({
                            "threadId": thread_id,
                            "turnId": turn_id,
                            "item": item,
                        }),
                    },
                );
            }
        }
        "result" => {
            let result = msg.get("result").unwrap_or(&Value::Null);
            if let Some(cid) = result
                .get("conversation_id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                if let Some(thread) = state.threads.get_mut(thread_id) {
                    thread.conversation_id = Some(cid.to_owned());
                }
            }
            let raw_status = result
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("ERROR");
            let structured = result
                .get("structured_output")
                .filter(|v| v.is_object())
                .cloned()
                .or_else(|| {
                    result
                        .get("response")
                        .and_then(Value::as_str)
                        .and_then(|text| serde_json::from_str::<Value>(text.trim()).ok())
                        .filter(|v| v.is_object())
                });
            let (mapped_status, err_msg) = match raw_status {
                "SUCCESS" => {
                    if structured.is_some() {
                        ("completed".to_owned(), None)
                    } else {
                        (
                            "failed".to_owned(),
                            Some("Antigravity CLI completed without a valid structured JSON answer".into()),
                        )
                    }
                }
                "CANCELED" | "INTERRUPTED" => (
                    "interrupted".to_owned(),
                    result
                        .get("error")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                ),
                other => {
                    let message = result
                        .get("error")
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                        .map(str::to_owned)
                        .unwrap_or_else(|| format!("Antigravity CLI ended with status {other}"));
                    ("failed".to_owned(), Some(message))
                }
            };
            let mut applied = false;
            if let Some(turn) = state.turns.get_mut(turn_id) {
                if let Some(usage) = result.get("usage") {
                    if let Some(input) = usage.get("input_tokens").and_then(Value::as_u64) {
                        turn.input_tokens = turn.input_tokens.max(input);
                    }
                    if let Some(output) = usage.get("output_tokens").and_then(Value::as_u64) {
                        turn.output_tokens = turn.output_tokens.max(output);
                    }
                }
                if turn.status.is_none() {
                    turn.structured_output = structured;
                    turn.status = Some(mapped_status.clone());
                    turn.error = err_msg.clone();
                    applied = true;
                }
            }
            if applied {
                record_completed_turn(&mut state, turn_id);
                push_event_locked(
                    &mut state.events,
                    AppServerEvent {
                        method: "turn/completed".into(),
                        params: json!({
                            "threadId": thread_id,
                            "turn": {
                                "id": turn_id,
                                "status": mapped_status,
                                "error": err_msg.map(|m| json!({"message": m})),
                            }
                        }),
                    },
                );
            }
        }
        _ => {}
    }
    drop(state);
    inner.changed.notify_all();
}

fn finalize_turn_on_exit(
    inner: &Arc<Inner>,
    thread_id: &str,
    turn_id: &str,
    io_error: Option<String>,
    stderr_tail: &StderrTail,
) {
    let exit_status = inner
        .active_children
        .lock()
        .ok()
        .and_then(|mut map| map.remove(turn_id))
        .and_then(|mut child| child.wait().ok());

    let mut state = match inner.state.lock() {
        Ok(guard) => guard,
        Err(_) => return,
    };
    let already_terminal = state
        .turns
        .get(turn_id)
        .is_some_and(|turn| turn.status.is_some());
    if !already_terminal {
        let stderr_snippet = stderr_tail.snippet();
        let suffix = if stderr_snippet.is_empty() {
            String::new()
        } else {
            format!(" (stderr: {stderr_snippet})")
        };
        let message = if let Some(err) = io_error {
            format!("{err}{suffix}")
        } else if let Some(status) = exit_status {
            format!("Antigravity CLI exited ({status}) before emitting a result{suffix}")
        } else {
            format!("Antigravity CLI exited unexpectedly before emitting a result{suffix}")
        };
        if let Some(turn) = state.turns.get_mut(turn_id) {
            turn.status = Some("failed".into());
            turn.error = Some(message.clone());
        }
        record_completed_turn(&mut state, turn_id);
        push_event_locked(
            &mut state.events,
            AppServerEvent {
                method: "turn/completed".into(),
                params: json!({
                    "threadId": thread_id,
                    "turn": {
                        "id": turn_id,
                        "status": "failed",
                        "error": { "message": message },
                    }
                }),
            },
        );
    }
    drop(state);
    inner.changed.notify_all();
}

fn record_completed_turn(state: &mut SharedState, turn_id: &str) {
    state.completed_turn_order.push_back(turn_id.to_owned());
    while state.completed_turn_order.len() > MAX_COMPLETED_TURNS {
        if let Some(evict) = state.completed_turn_order.pop_front() {
            if state
                .turns
                .get(&evict)
                .is_some_and(|turn| turn.status.is_some())
            {
                state.turns.remove(&evict);
            }
        }
    }
}

fn push_event(inner: &Arc<Inner>, event: AppServerEvent) {
    if let Ok(mut state) = inner.state.lock() {
        push_event_locked(&mut state.events, event);
    }
    inner.changed.notify_all();
}

fn push_event_locked(events: &mut VecDeque<AppServerEvent>, event: AppServerEvent) {
    if events.len() >= MAX_EVENT_BACKLOG {
        events.pop_front();
    }
    events.push_back(event);
}

fn turn_result(turn_id: &str, turn: &TurnState, status: &str) -> ManagedTurnResult {
    ManagedTurnResult {
        thread_id: turn.thread_id.clone(),
        turn_id: turn_id.to_owned(),
        status: status.to_owned(),
        structured_output: turn.structured_output.clone(),
        input_tokens: turn.input_tokens,
        output_tokens: turn.output_tokens,
        error: turn.error.clone(),
        human_requests: Vec::new(),
    }
}

fn checked_cwd(raw: &str) -> Result<String, String> {
    let path = PathBuf::from(raw);
    if !path.is_absolute() || !path.is_dir() {
        return Err("Autopilot working directory must be an existing absolute directory".into());
    }
    path.canonicalize()
        .map(|p| strip_windows_verbatim_prefix(&p).to_string_lossy().into_owned())
        .map_err(|e| format!("Could not resolve Autopilot working directory: {e}"))
}

fn nonempty(value: Option<String>) -> Option<String> {
    value.filter(|v| !v.trim().is_empty())
}

fn lock_error<T>(_: std::sync::PoisonError<T>) -> String {
    "Antigravity CLI runtime lock is poisoned".into()
}

#[cfg(windows)]
fn is_executable(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe") || ext.eq_ignore_ascii_case("cmd"))
}

#[cfg(not(windows))]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path)
        .map(|meta| meta.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(windows)]
fn hide_windows_console(command: &mut Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    command.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
fn hide_windows_console(_: &mut Command) {}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn mode_for_role_enforces_plan_for_readonly_and_auto_for_write_roles() {
        assert_eq!(mode_for_role("planner"), "plan");
        assert_eq!(mode_for_role("reviewer"), "plan");
        assert_eq!(mode_for_role("coder"), "auto");
        assert_eq!(mode_for_role("mobile-dev"), "auto");
        assert_eq!(mode_for_role("tester"), "auto");
    }

    #[test]
    fn build_turn_args_omits_effort_when_empty_and_sets_sandbox_and_schema() {
        let args: Vec<String> = build_turn_args(
            "planner",
            Path::new("/tmp/schema.json"),
            Some("gemini-pro-orchestrator-neon"),
            Some(""),
            None,
        )
        .into_iter()
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
        assert!(args.windows(2).any(|w| w == ["--input-format", "stream-json"]));
        assert!(args.windows(2).any(|w| w == ["--output-format", "stream-json"]));
        assert!(args.windows(2).any(|w| w == ["--mode", "plan"]));
        assert!(args.iter().any(|a| a == "--sandbox"));
        assert!(args.windows(2).any(|w| w == ["--json-schema", "/tmp/schema.json"]));
        assert!(args.windows(2).any(|w| w == ["--model", "gemini-pro-orchestrator-neon"]));
        assert!(!args.iter().any(|a| a == "--effort"));

        let coder_args: Vec<String> = build_turn_args(
            "coder",
            Path::new("/tmp/schema.json"),
            Some("gemini-helium-high"),
            Some("high"),
            Some("conv-42"),
        )
        .into_iter()
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
        assert!(coder_args.windows(2).any(|w| w == ["--mode", "auto"]));
        assert!(coder_args.windows(2).any(|w| w == ["--effort", "high"]));
        assert!(coder_args.windows(2).any(|w| w == ["--conversation", "conv-42"]));
    }

    #[test]
    fn mock_subprocess_streams_init_step_updates_and_structured_result() {
        let script = r#"
const readline = require('readline');
const rl = readline.createInterface({ input: process.stdin });
rl.on('line', (line) => {
  const msg = JSON.parse(line);
  if (msg.event === 'user') {
    process.stdout.write(JSON.stringify({event:'init',conversation_id:'agy-conv-1',init:{cwd:process.cwd(),permission_mode:'auto'}}) + '\n');
    process.stdout.write(JSON.stringify({event:'step_update',step_update:{conversation_id:'agy-conv-1',step_index:1,state:'DONE',step_type:'tool',tool_name:'run_command',tool_info:{name:'run_command',parameters:{CommandLine:'npm test'},output:'ok'}}}) + '\n');
    process.stdout.write(JSON.stringify({event:'step_update',step_update:{conversation_id:'agy-conv-1',step_index:2,state:'ACTIVE',step_type:'agent_response',text_delta:'All checks passed',usage:{input_tokens:300,output_tokens:45}}}) + '\n');
    process.stdout.write(JSON.stringify({event:'result',result:{conversation_id:'agy-conv-1',status:'SUCCESS',response:'{"outcome":"pass","summary":"verified"}',structured_output:{outcome:'pass',summary:'verified'},usage:{input_tokens:500,output_tokens:80,total_tokens:580}}}) + '\n');
    process.exit(0);
  }
});
"#;
        let client = AntigravityCliClient::with_command(
            OsString::from("node"),
            vec![OsString::from("-e"), OsString::from(script)],
        );
        let cwd = std::env::temp_dir().to_string_lossy().into_owned();
        let thread = client
            .start_thread(ThreadStartParams {
                cwd,
                model: Some("gemini-helium-high".into()),
                effort: Some("high".into()),
                role: "tester".into(),
            })
            .unwrap();
        let turn = client
            .start_turn(TurnStartParams {
                thread_id: thread.thread_id.clone(),
                prompt: "Run tests".into(),
                output_schema: json!({"type": "object"}),
            })
            .unwrap();
        let result = client
            .wait_turn(&turn.turn_id, Duration::from_secs(5))
            .unwrap();
        assert_eq!(result.status, "completed");
        assert_eq!(result.input_tokens, 500);
        assert_eq!(result.output_tokens, 80);
        assert_eq!(
            result.structured_output,
            Some(json!({"outcome": "pass", "summary": "verified"}))
        );
        let events = client.drain_events();
        assert!(events.iter().any(|e| e.method == "item/completed"));
        assert!(events.iter().any(|e| e.method == "turn/completed"));
    }

    #[test]
    fn mock_subprocess_handles_error_non_utf8_and_interrupt() {
        let err_script = r#"
const readline = require('readline');
const rl = readline.createInterface({ input: process.stdin });
rl.on('line', () => {
  process.stdout.write(Buffer.from([0x62, 0x61, 0x64, 0xff, 0xfe, 0x0a]));
  process.stdout.write(JSON.stringify({event:'result',result:{conversation_id:'agy-err',status:'ERROR',response:'',error:'model not available',usage:{input_tokens:10,output_tokens:0}}}) + '\n');
  process.exit(1);
});
"#;
        let client = AntigravityCliClient::with_command(
            OsString::from("node"),
            vec![OsString::from("-e"), OsString::from(err_script)],
        );
        let cwd = std::env::temp_dir().to_string_lossy().into_owned();
        let thread = client
            .start_thread(ThreadStartParams {
                cwd: cwd.clone(),
                model: None,
                effort: None,
                role: "planner".into(),
            })
            .unwrap();
        let turn = client
            .start_turn(TurnStartParams {
                thread_id: thread.thread_id,
                prompt: "Plan".into(),
                output_schema: json!({"type": "object"}),
            })
            .unwrap();
        let res = client
            .wait_turn(&turn.turn_id, Duration::from_secs(5))
            .unwrap();
        assert_eq!(res.status, "failed");
        assert!(res.error.unwrap_or_default().contains("model not available"));

        let sleep_script = r#"
setInterval(() => {}, 1000);
"#;
        let sleeper = AntigravityCliClient::with_command(
            OsString::from("node"),
            vec![OsString::from("-e"), OsString::from(sleep_script)],
        );
        let th2 = sleeper
            .start_thread(ThreadStartParams {
                cwd,
                model: None,
                effort: None,
                role: "coder".into(),
            })
            .unwrap();
        let tu2 = sleeper
            .start_turn(TurnStartParams {
                thread_id: th2.thread_id.clone(),
                prompt: "Sleep".into(),
                output_schema: json!({"type": "object"}),
            })
            .unwrap();
        sleeper.interrupt(&th2.thread_id, &tu2.turn_id).unwrap();
        let res2 = sleeper
            .wait_turn(&tu2.turn_id, Duration::from_secs(3))
            .unwrap();
        assert_eq!(res2.status, "interrupted");
    }

    #[test]
    fn build_turn_args_normalizes_effort_suffix_and_null_tool_errors_are_not_failures() {
        let args: Vec<String> = build_turn_args(
            "coder",
            Path::new("/tmp/schema.json"),
            Some("gemini-4-neon-high"),
            Some("xhigh"),
            None,
        )
        .into_iter()
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
        let model_idx = args.iter().position(|a| a == "--model").unwrap();
        let effort_idx = args.iter().position(|a| a == "--effort").unwrap();
        assert_eq!(args[model_idx + 1], "gemini-4-neon");
        assert_eq!(args[effort_idx + 1], "xhigh");

        assert!(!has_nonempty_error(None));
        assert!(!has_nonempty_error(Some(&Value::Null)));
        assert!(!has_nonempty_error(Some(&json!(""))));
        assert!(!has_nonempty_error(Some(&json!("   "))));
        assert!(has_nonempty_error(Some(&json!("boom"))));
    }
}
