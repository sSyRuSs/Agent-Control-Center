# Design Spec: Phase 1 Hardening & Dual-Provider (Codex + Antigravity) Support

Date: 2026-12-25  
Target Repository: `sSyRuSs/Agent-Control-Center` (current version `0.3.0`)

---

## 1. Intent & Why

Agent Control Center `0.3.0` currently works exclusively with OpenAI Codex (`~/.codex/sessions`, `codex app-server`, `~/.codex/config.toml`) and carries several P0/P1 reliability, concurrency, security, and repository-hygiene issues identified during full codebase review.

The user wants to **combine** Phase 1 stability/security hardening with **first-class Google Antigravity (`agy`) support** so that the same desktop Control Center can safely monitor and orchestrate both **Codex** and **Antigravity** agents side by side without deadlocks, wedged plans, startup crashes, or leaked binaries/personal data in Git.

---

## 2. Goals, Non-Goals & Anti-Goals

### Goals
1. **Eliminate all P0/P1 defects** across `app_server.rs`, `autopilot.rs`, `lib.rs`, `settings.rs`, and the React frontend (pipe+mutex deadlock, `"interrupted"` dead-end, `cancel_autopilot` UI freeze & permanent worker outage, 300ms livelock, startup panics, `"unverified"` citation miscount, CSV comma bug, SQLite performance, crash-safe persistence, CSP & font offline safety).
2. **Clean repository hygiene** without rewriting Git history (`git rm` 16 `.exe` binaries and `smoke-evidence/autopilot-before-20261018-191947.json`, add `*.exe` to `.gitignore`, remove hardcoded personal path in `start-research-monitor.ps1`).
3. **Add Dual-Provider (`Codex` + `Antigravity`) support** across all three pillars:
   - **Monitor:** Auto-scan Codex (`~/.codex/sessions`) AND all three Antigravity data dirs (`~/.gemini/antigravity/brain`, `~/.gemini/antigravity-cli/brain`, `~/.gemini/antigravity-ide/brain`) for `transcript.jsonl`, with a provider filter (`All` / `Codex` / `Antigravity`) in the UI.
   - **Autopilot:** Introduce a clean Rust runtime abstraction (`ManagedRuntime` / `ProviderKind`) supporting both `codex` (`codex app-server`) and `antigravity` (`agy --input-format stream-json --output-format stream-json --json-schema ...`), selectable per plan (defaulting to `codex` for full backward compatibility).
   - **Model Settings:** Support switching between **Codex** global defaults (`~/.codex/config.toml` & `agents/*.toml`) and **Antigravity** defaults (`~/.gemini/antigravity-cli/settings.json` + per-role defaults persisted in `<app_data_dir>/antigravity-roles.json`), populated via `agy models` with graceful offline/missing-binary fallback.
4. **Add comprehensive tests & GitHub Actions CI** covering all P0/P1 bug fixes, Antigravity transcript parsing, Antigravity NDJSON mock-subprocess roundtrips, and frontend logic/typecheck/build.

### Non-Goals (Deferred to Later Phases)
- Parallel task execution (`maxParallel > 1`) and Git Worktree isolation.
- Multi-plan history database / simultaneous plan queues.
- Visual drag-and-drop DAG editor or AI-generated DAG from natural language.
- `agy acp` interactive JSON-RPC client (deferred until verified against a live `agy` binary on Windows).
- Git Diff Viewer, deterministic orchestrator test gates, or macOS/Linux installer bundling.
- Rewriting Git history (`git filter-repo` / force push).

### Anti-Goals (Failure Conditions)
- Breaking existing Codex `autopilot.json` or `history.sqlite3` files on upgrade.
- Panicking on startup when `~/.codex`, `~/.gemini`, `codex`, `agy`, or `autopilot.json` is missing or corrupt.
- Fabricating agent status, model, or token counts when logs do not contain direct evidence.
- Leaving orphaned/zombie subprocesses or holding global mutexes across blocking pipe writes or multi-second sleeps.

---

## 3. Constraints

- **Wire & storage compatibility:** Existing `autopilot.json` and `history.sqlite3` created by v0.3.0 MUST load cleanly without data loss. All new JSON fields use `#[serde(default)]`.
- **Verification environment:** This Linux VM has Node 22 + Rust/Cargo (`1.100.0`) and `sudo apt-get` for Linux system packages if needed to compile/run `cargo test`, but does **not** have `codex` or `agy` CLIs installed. Therefore, subprocess protocol tests MUST use real local mock subprocess scripts (e.g., Python/Node/Rust helper scripts) over actual OS stdin/stdout pipes.
- **No external network runtime dependencies:** CSP must disallow remote script/style loading; no `@import` from Google Fonts.

---

## 4. Approaches Considered & Decisions

### 4.1 Hardening + Multi-Provider Architecture
- **Approach A (Chosen — Targeted Hardening + Minimal Provider Modules):** Keep `lib.rs`, `autopilot.rs`, `app_server.rs`, `settings.rs` intact (avoiding giant file-move churn), fix all P0/P1 defects in place, and add only two clean new Rust modules:
  - `src-tauri/src/runtime.rs`: shared `ProviderKind` (`codex` | `antigravity`), `ManagedRuntime` enum/trait abstraction (`Codex(AppServerClient)` | `Antigravity(AntigravityCliClient)`), and shared subprocess safety helpers.
  - `src-tauri/src/antigravity_cli.rs`: `agy` headless NDJSON streaming client (`--input-format stream-json --output-format stream-json --json-schema`).
  - *Trade-off:* `lib.rs` and `autopilot.rs` remain larger files until Phase 2 refactoring, but diffs stay surgical, reviewable, and low-risk while delivering full dual-provider functionality.
- **Approach B (Rejected for this phase — Full Submodule Rewrite First):** Refactoring all 7,800 lines into 15 submodules before fixing bugs mixes structural churn with sensitive concurrency fixes and overlaps with deferred Phase 2.

### 4.2 Antigravity Autopilot Protocol
- **Approach 1 (Chosen — `agy` Headless NDJSON `stream-json`):**
  - Spawn `agy --input-format stream-json --output-format stream-json` (per turn or per managed session with `--model`, `--effort`, `--json-schema <temp_schema_file>`, optional `--sandbox` / `--mode`).
  - Official schema verified from `antigravity.google/docs/cli/headless/`:
    - Input on stdin: `{"event":"user","message":{"content":"..."}}`
    - Output NDJSON on stdout: `init`, `step_update` (`state`: `ACTIVE`|`DONE`, `step_type`, `tool_name`, `text_delta`, `tool_info`, `subagent_info`, `usage`), and `result` (`conversation_id`, `status`: `SUCCESS`|`ERROR`|`CANCELED`|`INTERRUPTED`|`WAITING`|..., `response`, `error`, `structured_output`, `usage`: `{input_tokens, output_tokens, thinking_tokens, cache_read_tokens, total_tokens}`).
  - *Trade-off:* No mid-turn interactive permission popups; tools requiring approval outside configured `permissions.allow` / `--mode auto` are soft-denied by `agy` and surfaced clearly in task summary/events. Structured `outcome` (`pass` / `needs_input` / `fail`) + `Human final review` gates still work identically to Codex.
- **Approach 2 (Deferred — `agy acp`):** Provides interactive permission prompts, but wire-format details cannot be smoke-tested against a live `agy` binary in this VM. Kept cleanly pluggable behind `ManagedRuntime` for a follow-up.

---

## 5. Detailed Design

### 5.1 Repository Hygiene, Security & Packaging
1. **Git cleanup:**
   - `git rm` all 16 root `Agent-Control-Center-*.exe` files and `smoke-evidence/autopilot-before-20261018-191947.json`.
   - Add `*.exe` to root `.gitignore`.
   - Update `Agent-Control-Center/start-research-monitor.ps1` so `-ResearchWorkspace` is `[Parameter(Mandatory=$true)][string]$ResearchWorkspace` (removing the hardcoded `C:\Users\ADMIN\...` default).
   - Remove references to the deleted personal backup file from `smoke-evidence/SMOKE-REPORT-20261019.md` if needed, or leave historical report noting backup was purged from Git.
2. **Tauri security & offline assets:**
   - Set strict CSP in `src-tauri/tauri.conf.json`:
     `"csp": "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: asset: https://asset.localhost; font-src 'self' data:; connect-src 'self' ipc: http://ipc.localhost"`
   - Remove `@import url('https://fonts.googleapis.com/...')` from `src/style.css`; use crisp local system font stacks (`'Segoe UI', system-ui, -apple-system, sans-serif` and `'Cascadia Mono', 'Consolas', ui-monospace, monospace`).
   - Update `src-tauri/capabilities/default.json` description to accurately reflect local monitoring, settings writes, and managed Autopilot execution.

### 5.2 Protocol & Subprocess Safety (`app_server.rs` + `antigravity_cli.rs` + `runtime.rs`)

#### Shared `ProviderKind` & `ManagedRuntime` (`runtime.rs`)
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)] #[serde(rename_all = "lowercase")] pub enum ProviderKind { Codex, Antigravity }` with `Default` = `Codex`.
- `ManagedRuntime` wraps `Codex(AppServerClient)` and `Antigravity(AntigravityCliClient)` exposing a uniform interface for the Autopilot worker:
  - `provider(&self) -> ProviderKind`
  - `capability_probe(&self) -> Result<String, String>`
  - `start_thread(&self, role: &str, cwd: &str, model: Option<&str>, effort: Option<&str>) -> Result<String, String>`
  - `start_turn(&self, thread_id: &str, prompt: &str, output_schema: Value, model: Option<&str>, effort: Option<&str>) -> Result<String, String>`
  - `wait_turn(&self, turn_id: &str, timeout: Duration) -> Result<TurnProgress, String>`
  - `turn_progress(&self, turn_id: &str) -> Result<TurnProgress, String>`
  - `interrupt(&self, thread_id: &str, turn_id: &str) -> Result<(), String>`
  - `respond_to_human_request(&self, request: &HumanRequest, decision: HumanDecision) -> Result<(), String>` (returns explicit unsupported error for Antigravity headless mode, which never emits protocol approval requests)
  - `drain_events(&self) -> Vec<AppServerEvent>`
  - `is_alive(&self) -> bool`
  - `shutdown(&self)`
- **Windows path normalization helper:** Strip Windows verbatim prefix `\\?\UNC\` -> `\\` and `\\?\` -> `""` after `fs::canonicalize()` before passing `cwd`/`writableRoots` to subprocesses or displaying paths in UI.
- **Bounded line reader helper:** Custom reader reading into `Vec<u8>` up to a hard cap (e.g., 2 MiB per line), decoding via `String::from_utf8_lossy` (emitting a warning event rather than killing the transport on stray non-UTF-8 bytes; truncating/draining oversized lines instead of OOM).
- **Bounded `stderr` ring buffer:** Drain child `stderr` into a capped ring buffer (e.g., last 8 KiB) shared with `mark_dead` so unexpected exits include the last stderr lines in the error message.
- **Process cleanup:** On unexpected EOF in stdout reader, reap the child (`child.wait()`) so zombies never accumulate. On `shutdown()`, close `stdin` first, kill child without deadlocking on `state`, then reap with bounded wait.

#### `app_server.rs` Specific Fixes
- **Eliminate pipe+mutex deadlock in `respond_to_human_request`:**
  1. Lock `state`, verify not dead, remove the pending request from `state` (claiming it atomically), then **drop `state` lock**.
  2. Write JSON-RPC response via `self.write_message_unchecked(...)` (acquires only `writer`).
  3. If write fails, re-lock `state` and re-attach the request only if the turn is still non-terminal; otherwise notify `changed` condvar.
- **Eliminate `shutdown()` deadlock:** Swap `shutting_down = true`, drop `writer`, kill/reap `child` *before* calling `mark_dead()` (or acquire `state` after killing child so blocked stdout reader exits).
- **JSON-RPC edge cases:**
  - Treat `"error": null` as no error (`message.get("error").filter(|v| !v.is_null())`).
  - Treat `"id": null` on messages with `"method"` as notification, never as `HumanRequest`.
  - Include `"jsonrpc": "2.0"` on outbound requests/notifications/responses.
  - In `attach_human_request` thread fallback, only match turns where `turn.status.is_none()`.
  - In `wait_turn`, re-check terminal/dead/human-request state once after `wait_timeout` returns `timed_out() == true` before returning timeout error.
  - Prune terminal entries from `state.turns` (keeping recent bounded window, e.g., last 64) and prune stale `thread_policies`.
- **Binary discovery:** Extend `resolve_codex_binary` on Windows to also search hoisted `npm`/`pnpm`/`yarn` paths and match host `cfg!(target_arch)` first (`aarch64` vs `x86_64`); on Unix check executable permission bit (`0o111`) when validating candidate paths.

#### `antigravity_cli.rs` Design
- **Binary discovery:** Respect `ANTIGRAVITY_CLI_BIN` env override if set; otherwise resolve `agy` / `agy.exe` / `agy.cmd` on `PATH` (with common Windows install paths fallback).
- **Probe (`capability_probe`):** Run `agy --version` (bounded timeout, e.g., 5s) to verify installation without requiring a live prompt turn.
- **Role-based permission & sandbox policy (User-Approved):**
  - Read-only roles (`planner`, `reviewer`): pass `--mode plan --sandbox`.
  - Write/verification roles (`coder`, `mobile-dev`, `tester`): pass `--mode auto --sandbox` (auto-approves workspace edits and safe sandboxed commands while blocking outside-workspace writes and irreversible actions; note that on accounts/OSes where `auto` is unavailable, `agy` falls back to `default` mode and relies on `permissions.allow` in `~/.gemini/antigravity-cli/settings.json`, surfacing soft-denials in stderr/events).
- **Execution model per turn:**
  - `start_thread` creates a logical thread descriptor (`thread_id`, `cwd`, `role`, `model`, `effort`, optional `conversation_id` for resuming within the same task thread).
  - `start_turn` writes the `output_schema` JSON to a temp file (Windows PowerShell/CMD safe, cleaned up on turn completion/drop) and spawns:
    `agy --input-format stream-json --output-format stream-json --mode <plan|auto> --sandbox --json-schema <schema_file> [--model <m>] [--effort <e>] [--conversation <cid>]`
    with `.current_dir(cwd)` (verbatim prefix stripped). If `effort` is `None` or empty (e.g., Orchestrator models), omit `--effort`.
  - Sends `{"event":"user","message":{"content": prompt}}\n` on `stdin` and closes `stdin` so the process exits cleanly after emitting `result`.
  - Background reader thread parses NDJSON lines into `TurnProgress` + `AppServerEvent`:
    - `init` -> captures `conversation_id`, records `thread/started`.
    - `step_update` -> maps `tool` (`tool_info.name`, `parameters`, `output`/`error`), `subagent_info`, `agent_response` (`text_delta`), and `usage` (`input_tokens`, `output_tokens`) into live `AppServerEvent`s and running token counters.
    - `result` -> extracts `structured_output` (falling back to parsing `response` as JSON), cumulative `usage`, and terminal `status` (`SUCCESS` -> `"completed"`, `CANCELED`/`INTERRUPTED` -> `"interrupted"`, `ERROR`/`WAITING`/other -> `"failed"` with `error` text).
  - `interrupt` kills the active turn's child process cleanly and marks the turn `"interrupted"`.
  - **Mockability:** Provide `AntigravityCliClient::with_command(program, base_args)` (same pattern as `AppServerClient`) so Rust unit tests execute real mock subprocess scripts emitting genuine NDJSON streams (success, `needs_input`, `fail`, malformed line, process crash, interrupt/cancel).

### 5.3 Autopilot State Machine, Cancellation & Persistence (`autopilot.rs` & `lib.rs`)
1. **Plan provider field & per-provider availability (Our Call):**
   - Add `#[serde(default)] pub provider: ProviderKind` to `AutopilotPlanInput` and `AutopilotPlan` (serializes as `"codex"` | `"antigravity"`, defaults to `Codex` when absent in existing `autopilot.json`).
   - Add `#[serde(default = "default_schema_version")] pub schema_version: u32` (current = `2`) to `PersistedAutopilot`.
   - Extend `AutopilotSnapshot` while preserving existing fields: keep `executionAvailable` and `connectionMessage` (reflecting the active plan's provider, or `Codex` if no plan exists) AND add `providerStatuses: { codex: { available: bool, message: String }, antigravity: { available: bool, message: String } }` so the Plan editor shows live readiness for whichever provider the user selects in the dropdown even before saving.
2. **State-machine bug fixes (keeping wire JSON compatible):**
   - **Shutdown & crash recovery unification:**
     - `interrupt_for_shutdown()` marks `"running" | "ready"` tasks as `"interrupted"` AND clears `task.human_requests`.
     - `AutopilotController::new()` recovers ANY task with `status` in `["running", "interrupted"]` or non-empty `human_requests` into `status = "needsInput"` (clearing `human_requests`, setting recovery summary, setting `plan.status = "interrupted"`), enforcing `MAX_EVENTS` on the recovery event.
     - `approve_plan()` rejects approving a plan that still has unresolved `"needsInput"` tasks (user must resolve/retry/reject them via `respond_gate` or save a new revision).
     - `respond_gate()` only transitions `plan.status` back to `"running"` if NO other task in the plan remains in `"needsInput"`; otherwise keeps `plan.status = "needsInput"`.
     - `resume()` and `respond_gate(retry=true)` check `!self.persistence_blocked` and the plan provider's availability (consistent with `start()`).
   - **Fix 300ms livelock:** `next_ready_task()` checks `task.attempts < plan.limits.max_attempts`; if all ready tasks have exhausted attempts, mark them `"needsInput"` with an explicit limit message (transitioning plan to `"needsInput"`) instead of looping forever.
   - **Fix `save_plan` for new plans:** When the current stored plan is in a terminal state (`completed` | `cancelled` | `failed`), `save_plan` accepts `plan_id: None` (or a new `plan_id`) to start a fresh plan cleanly.
   - **Active runtime accounting:** Add `#[serde(default)] pub active_runtime_secs: u64` and `#[serde(default)] pub active_slice_started_at: Option<u64>` on `AutopilotPlan` so `caps_exceeded` counts active execution time rather than wall-clock time spent paused or waiting for humans. (Backward compatible fallback to `run_started_at` only if migrating an active old plan.)
   - **Token monotonicity:** In `update_turn_usage`, guard against non-monotonic per-call snapshots by tracking high-water marks cleanly within an active turn (never dropping `active_*_tokens` backwards and double-counting).
   - **Unscoped `HumanRequest` matching:** Allow `pending_request_exact` to match an unscoped server request (`request.thread_id.is_none() && request.turn_id.is_none()`) when attached to the active `(thread_id, turn_id)`.
   - **Dead-code & visibility cleanup:** Remove unused `mark_turn_started` (migrating tests to `reserve_task_bound` + `attach_turn_bound`), and keep `AutopilotController` free of compiler warnings.
3. **Crash-safe persistence:**
   - On startup, if `autopilot.json` does not exist but `autopilot.json.bak` exists, automatically recover from `.bak`.
   - If `autopilot.json` exists but fails JSON parsing, rename it to `autopilot.corrupt.<ts>.json` (preserving evidence), initialize an empty state with `connection_message` warning the user, and **never panic** on app startup.
   - On Unix, use atomic single-syscall `fs::rename(&tmp, &self.path)` directly without moving `self.path` out of the way first. On Windows, keep `.bak` copy-first + replace strategy (and startup `.bak` recovery covers the narrow rename window).
   - Skip `persist()` in `record_transport_events` when all incoming events were `Drop` (no state change).
4. **Async cancellation & lazy multi-provider worker (`lib.rs` — Our Call):**
   - Make `cancel_autopilot` and `respond_autopilot_request` `async fn` using `tauri::async_runtime::spawn_blocking` so they never freeze the Tauri main/UI thread.
   - Resolve the `cancel_autopilot` vs `attach_turn_bound` contradiction: track a cancellation flag on `AutopilotRuntime` and allow `attach_turn_bound` (or the worker) to record the newly-created `turn_id` and immediately interrupt it instead of forcing a 5-second timeout.
   - Fix `wait_for_managed_turn` to check `should_stop` **before** entering the `human_requests` wait loop, AND check `!client.is_alive()` inside the wait loop so a dead subprocess never hangs `needsInput`.
   - Upgrade `run_autopilot_worker`:
     - **Lightweight probing, lazy spawning:** On startup (and periodically when idle, e.g., every 15s), probe both `codex` (binary discovery / `--version`) and `agy` (`--version`) without keeping an idle `codex app-server` running when no Codex plan is active.
     - Spawn `codex app-server` lazily when dispatching a `Codex` plan task (reusing it while alive and respawning with exponential backoff 1s → 2s → 5s if it dies during an active Codex run). Spawn `agy` per turn when dispatching an `Antigravity` plan task.
     - Emit `"autopilot-update"` only when state or provider status actually changes (avoiding redundant 1s full-snapshot spam).
     - On `ExitRequested` / `Exit`: guard with an `AtomicBool` so shutdown runs **once**, clone/take the client handle and **drop the `runtime.client` mutex before** calling `client.shutdown()`.

### 5.4 Multi-Provider Monitor, SQLite & Research Metrics (`lib.rs`)
1. **Non-panicking startup:** `Monitor::new()`, `SettingsService::new()`, and `AutopilotController::new_default()` must NEVER panic the app if `~/.codex`, `~/.gemini`, or data files are absent. Degrade cleanly with clear status/warning text.
2. **Dual-provider session monitoring (Our Call on schema & roster aggregation):**
   - Add `#[serde(default = "default_codex_provider")] pub provider: String` (`"codex"` | `"antigravity"`) to `AgentState` and `Activity` (and `provider TEXT NOT NULL DEFAULT 'codex'` column in SQLite `events`).
   - **Codex source:** Existing `~/.codex/sessions` (or `$CODEX_HOME/sessions`).
   - **Antigravity sources:** Auto-discover and tail `transcript.jsonl` under:
     - `~/.gemini/antigravity/brain/**/.system_generated/logs/transcript.jsonl` (App)
     - `~/.gemini/antigravity-cli/brain/**/.system_generated/logs/transcript.jsonl` (CLI)
     - `~/.gemini/antigravity-ide/brain/**/.system_generated/logs/transcript.jsonl` (IDE)
     - Plus optional `<app_data_dir>/antigravity-events.jsonl` hook event sink (if present) and env override `AGENT_CONTROL_ANTIGRAVITY_HOMES` (for custom roots and deterministic unit tests).
   - **Defensive multi-shape Antigravity JSONL parser & role mapping:**
     - Supports both Antigravity CLI `stream-json` records (`event: "init" | "step_update" | "result"`) and on-disk `transcript.jsonl` trajectory records (`type`/`step_type`/`kind`, `role`, `timestamp`/`created_at`/`at`, `cwd`/`workspacePaths`, `model`/`modelName`, `tool_name`/`toolCall`/`tool_info`, `subagent_info`/`invoke_subagent`, `usage`).
     - **Role attribution (matching Codex rules):** Root Antigravity conversations map to `Planner` (or `Research Lead` if `cwd`/workspace contains `research-team`). Subagent invocations (`invoke_subagent` / `subagent_info`) map recognized Software/Research role names (`coder`, `mobile-dev`, `tester`, `reviewer`, research roles) onto their respective delegated cards; unrecognized internal subagents (e.g., `browser`, `self`, `research`) are ignored rather than polluting `Planner`. Missing model/token fields stay explicitly unavailable (`tokensObserved: false`, `model: ""`).
   - **Dual-provider `Snapshot` contract (backward compatible):**
     - `Snapshot` keeps `agents` (12 freshest merged cards across providers for the `"All"` view, each carrying `provider`), `totalInput`, `totalOutput`, `connection`, `source`, `activity`, `research`, `updatedAt`.
     - `Snapshot` adds:
       - `providers: Vec<ProviderStatus>` (`{ id, label, connected, source }`)
       - `agentsByProvider: HashMap<String, Vec<AgentState>>` (`"codex"` and `"antigravity"`, each with its own full 12-role roster so an older provider's session is never shadowed by a newer session from the other provider when filtering!)
       - `tokensByProvider: HashMap<String, TokenTotals>` (`{ input, output }` per provider)
     - Switching the UI filter to `Codex` or `Antigravity` displays that provider's 12-role roster, workflow stages, activity events, and scoped metrics (`RECENT WORKING OBSERVATIONS`, `OBSERVED TOKENS`, `SESSIONS DETECTED`); `All` shows the merged 12-role view with provider badges and combined totals.
   - **Monitor performance & bug fixes:**
     - Eliminate double JSON parse (`Value -> String -> Value`) in `Monitor::scan` by passing `(&Value, &str)`.
     - Handle invalid UTF-8 lines in rollout/transcript files without stalling byte offset forever (read bytes with `read_until(b'\n', ...)`, cap line size, decode lossy, advance offset).
     - Enable SQLite `PRAGMA journal_mode = WAL;`, `PRAGMA synchronous = NORMAL;`, `PRAGMA busy_timeout = 5000;`, track schema migrations via `PRAGMA user_version`, add `provider TEXT NOT NULL DEFAULT 'codex'` column, add composite index `(role, kind, id DESC)`, and wrap each `scan()` batch of inserts in a single SQLite transaction.
     - Only emit `"monitor-update"` when a scan observes changes (or periodically on heartbeat) rather than cloning everything blindly when idle.
     - Apply the same root-session model/token isolation guard used for `"Planner"` to `"Research Lead"`.
     - Fix `query_activity` so `role: Some("")` is normalized to `None` before team validation, and support optional `provider: Option<String>` filter (`"codex"` | `"antigravity"`).
     - Fix `rfc3339_order_key` to reject negative components and impossible calendar days (e.g., Feb 31).
3. **Research Metrics fixes:**
   - Fix `"unverified"` citation miscount by checking `unverified` / `not_verified` BEFORE `verified`.
   - Replace naive `split(',')` with an RFC-4180-compatible quoted CSV row parser helper.
   - Cache `research_metrics()` by directory/file mtimes so it doesn't re-read every `.tex` and CSV file every 2 seconds when unchanged.

### 5.5 Multi-Provider Model Settings (`settings.rs` — Our Call on formats & optional effort)
1. **Codex fixes:**
   - Allow `SettingsService` to initialize even if `~/.codex` does not exist (returning `editable: false` + clear warning instead of `Err`/panic).
   - In `role_path` / `agents/*.toml` scan, skip individual malformed or non-local `.toml` files with a warning instead of failing all 4 subagent roles.
   - Preserve original Unix file mode bits (e.g., `0600`) on `config.toml` and its `.bak` files when writing.
   - Strip Windows `\\?\` prefix from displayed paths.
2. **Antigravity settings support:**
   - Extend `get_model_settings(provider: Option<String>)` and `save_agent_model(provider: Option<String>, ...)` (defaulting to `"codex"` for full backward compatibility).
   - **Model catalog discovery (`agy models`):** Run `agy models` (5s timeout), parsing lines of `<slug>  <Display Label>` (per official CLI docs: e.g., `gemini-4-neon-xhigh  Gemini Neon (XHigh)` -> base slug or exact CLI slug + supported efforts `["low","medium","high","xhigh"]`, and `gemini-pro-orchestrator-neon  Orchestrator (Neon)` with `efforts: []`). If `agy` is unavailable, fall back to a documented static catalog using exact official slugs (`gemini-4-neon-high`, `gemini-helium-high`, `gemini-4-carbon-high`, `gemini-4-hydrogen-high`, `gemini-4-argon-high`, `gemini-pro-orchestrator-neon`, `gemini-pro-orchestrator`) with a clear warning banner.
   - **Optional reasoning effort:** Update both `settings.rs` and `ModelSettings.tsx` so models with `efforts: []` (like Orchestrator) are allowed and save cleanly with `effort: ""` instead of being dropped or blocked by the UI.
   - **Persistence targets for Antigravity:**
     - **Planner role:** reads/writes top-level `"model"` (string, saved by display label per official `settings.json` schema) in `~/.gemini/antigravity-cli/settings.json` (creating the directory/file if needed, preserving all unrelated JSON keys, writing a `.bak` backup with revision check) AND mirrors `(model slug, effort)` into `<app_data_dir>/antigravity-roles.json`.
     - **Coder / Mobile Dev / Tester / Reviewer roles:** read/write `<app_data_dir>/antigravity-roles.json` (with `.bak` backup and revision check), which Autopilot automatically uses as per-role defaults when `plan.provider == "antigravity"`.

### 5.6 Frontend Fixes & Dual-Provider UI (`src/`)
1. **Performance & correctness fixes:**
   - Remove the root 1-second `setInterval(tick, 1000)` from `App` in `src/main.tsx`; move live runtime ticking into a small leaf `<RuntimeTicker>` component used only on cards/detail views that are actively working.
   - Update sidebar footer badge from `V2.0` to `v0.3.0` (consistent with `package.json` / `tauri.conf.json`).
   - In `src/AutopilotPage.tsx`:
     - Subscribe to Tauri `listen<AutopilotSnapshot>('autopilot-update')` and slow fallback polling (5s) instead of hammering IPC every 1s.
     - Replace `key={index}` in the task editor with a stable client-side key so deleting/reordering tasks never corrupts `DependencyEditor` state.
     - Add a **Provider selector** (`Codex` / `Antigravity (agy)`) in the Plan form (disabled while running, persisted on `PlanInput.provider`), showing live readiness from `snapshot.providerStatuses[draft.provider]` and a clear permission-boundary note when `Antigravity` is selected (`--mode plan --sandbox` for Planner/Reviewer; `--mode auto --sandbox` for Coder/Mobile Dev/Tester; human final review enforced).
   - Remove dead CSS selector `.autopilot-connection.offline+.something` from `src/autopilot.css`.
2. **Multi-provider UI controls:**
   - **Overview / Workflow / Activity:** Add a clean provider filter pill (`All` / `Codex` / `Antigravity`) in the topbar/controls; use `agentsByProvider` & `tokensByProvider` when filtered to a single provider, and show a subtle provider badge (`Codex` / `Antigravity`) on agent cards and activity rows.
   - **Model Settings:** Add a provider switcher (`Codex` / `Antigravity`) at the top of `src/ModelSettings.tsx`, allow saving models with empty `efforts` (such as Orchestrator), and display accurate scope notices for each provider.

### 5.7 Testing & GitHub Actions CI
- **Rust unit tests (`cargo test`):**
  - `app_server.rs`: deadlock regression test (concurrent `respond_to_human_request` + stdout flood), `"error": null` & `"id": null`, `attach_human_request` ignoring completed turns, `wait_turn` timeout race, `\\?\` stripping, mock subprocess roundtrip.
  - `antigravity_cli.rs`: mock subprocess NDJSON tests covering `init` + `step_update` (tool/subagent/delta/usage) + `result` (`SUCCESS` with `structured_output`, `ERROR`, `CANCELED`), non-UTF-8 resilience, oversized line truncation, `interrupt` killing child cleanly, and `agy models` parser.
  - `autopilot.rs`: `interrupt_for_shutdown()` + restart recovery, `approve_plan()` rejecting unresolved `needsInput`, multi-`needsInput` resolution, `next_ready_task()` attempt-limit exhaustion (no livelock), `caps_exceeded` ignoring paused/human-wait time, `save_plan` with `plan_id: None` after terminal plan, `.bak` crash recovery, corrupt JSON non-panicking startup, `provider: Antigravity` persistence/backward-compat deserialization.
  - `lib.rs`: `research_metrics()` (`"unverified"` vs `"verified"`, quoted CSV commas), Antigravity `transcript.jsonl` ingestion & role mapping, `query_activity` with `role: Some("")` & `provider` filter, SQLite V1→V2→V3 migration (`user_version` + `provider` column), `rfc3339_order_key` negative/invalid date rejection, non-UTF-8 rollout line advance.
  - `settings.rs`: missing `~/.codex` degraded init, malformed `.toml` in `agents/` tolerated, Antigravity `settings.json` + `antigravity-roles.json` roundtrip and backup.
- **Frontend tests (`npm run test:frontend`):**
  - Extend `tests/autopilot-logic.test.mjs`, `tests/activity-logic.test.mjs`, `tests/agent-observation.test.mjs` for provider defaults, provider filtering, and stable task row keys.
- **CI (`.github/workflows/ci.yml`):**
  - Run on push & PR to `main`:
    - Frontend job: `npm ci`, `npm run typecheck`, `npm run test:frontend`, `npm run build`.
    - Rust job (Linux + Windows matrix): `cargo test` (and `cargo clippy --all-targets`).

---

## 6. Left to the Builder

- Exact helper function names, internal module private structs, and error phrasing (provided they remain clear and non-technical for end users).
- Exact CSS styling details for the provider switcher pills and provider badges (matching existing light/dark CSS variables in `style.css`).
- Exact Linux apt packages installed inside the devbox VM solely to compile and verify `cargo test` locally (not committed to the repo).
- Formatting improvements on touched files (without doing unrelated massive reformatting diffs across untouched CSS lines).
