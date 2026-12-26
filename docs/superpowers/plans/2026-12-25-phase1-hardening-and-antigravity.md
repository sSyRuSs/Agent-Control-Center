# Phase 1 Hardening & Dual-Provider (Codex + Antigravity) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Eliminate all P0/P1 reliability, concurrency, security, and repository-hygiene defects in Agent Control Center `0.3.0` while adding full dual-provider (`Codex` + `Antigravity` / `agy`) support across Monitor, Autopilot, and Model Settings.

**Architecture:** Harden the existing 4 Rust modules (`app_server.rs`, `autopilot.rs`, `settings.rs`, `lib.rs`) in place to avoid unnecessary churn, and introduce two focused modules (`runtime.rs` for `ProviderKind`/`ManagedRuntime` + shared process/path safety helpers, and `antigravity_cli.rs` for `agy` headless NDJSON streaming). Preserve 100% backward compatibility with existing v0.3.0 `autopilot.json`, `history.sqlite3`, and Tauri IPC payloads via `#[serde(default)]` and additive snapshot fields.

**Tech Stack:** Rust 2021 (Tauri v2, `serde`/`serde_json`, `rusqlite`, `walkdir`, `dirs`, `toml_edit`), TypeScript 5.7 + React 19 + Vite 6, Node `node:test`, GitHub Actions.

**Spec:** `docs/superpowers/specs/2026-12-25-phase1-hardening-and-antigravity-design.md`

## Global Constraints

- Backward compatibility: existing v0.3.0 `autopilot.json` and `history.sqlite3` must load without data loss; all new serialized fields must use `#[serde(default)]`.
- Zero startup panics: app startup must succeed in degraded mode when `~/.codex`, `~/.gemini`, `codex`, `agy`, or `autopilot.json` are missing or corrupt.
- Zero external runtime network dependencies: strict CSP in `tauri.conf.json`, no Google Fonts `@import`.
- Antigravity Autopilot permission boundary: `planner`/`reviewer` run with `--mode plan --sandbox`; `coder`/`mobile-dev`/`tester` run with `--mode auto --sandbox`; omit `--effort` when empty/unsupported.
- No Git history rewrite: remove binaries and personal backup via normal `git rm`.
- Subprocess tests must run locally without requiring real `codex` or `agy` binaries by using local mock subprocess scripts over real OS stdin/stdout pipes.

## Review Focus

1. **Corrupt or half-written `autopilot.json` with surviving `.bak` on startup:** Must automatically recover `.bak` if main file is absent, or quarantine corrupt JSON to `autopilot.corrupt.<ts>.json` and start degraded without panicking (pinned in Task 4).
2. **Non-UTF-8 bytes or multi-megabyte line in a Codex rollout, Antigravity `transcript.jsonl`, or `agy` stdout stream:** Must never stall byte offsets forever, kill the transport on stray non-UTF-8 bytes, or OOM on oversized lines (pinned in Tasks 2, 3, and 6).
3. **Antigravity models with no effort levels (e.g., `gemini-pro-orchestrator-neon`):** Must not be dropped from the catalog, must be savable in Model Settings with `effort: ""`, and must omit `--effort` when spawning `agy` (pinned in Tasks 3, 5, and 7).
4. **Simultaneous Codex + Antigravity sessions for the same role (e.g., `Planner`):** Filtering to the older provider must still display that provider's session and scoped token metrics rather than hiding it behind the newer provider (pinned in Tasks 6 and 7).
5. **Cancellation racing between `reserve_task_bound` and `attach_turn_bound`, or child death during pending `HumanRequest`:** Must resolve promptly without hitting a 5-second timeout, without freezing the main UI thread, and without permanently disabling Autopilot (pinned in Tasks 2, 4, and 6).

---

## File Structure

- **Root & CI:**
  - Modify: `.gitignore` — add `*.exe`
  - Delete: 16 root `Agent-Control-Center-*.exe` files and `smoke-evidence/autopilot-before-20261018-191947.json`
  - Create: `.github/workflows/ci.yml` — frontend (`typecheck`, `test:frontend`, `build`) + Rust (`cargo test`, `cargo clippy`) CI
  - Modify: `Agent-Control-Center/start-research-monitor.ps1` — make `-ResearchWorkspace` mandatory, remove personal path
- **Tauri Config & Security:**
  - Modify: `Agent-Control-Center/src-tauri/tauri.conf.json` — set strict CSP
  - Modify: `Agent-Control-Center/src-tauri/capabilities/default.json` — accurate capability description
- **Rust Backend (`Agent-Control-Center/src-tauri/src/`):**
  - Create: `runtime.rs` — `ProviderKind`, `ProviderAvailability`, `ManagedRuntime`, `strip_windows_verbatim_prefix`, bounded lossy line reader, capped stderr ring buffer
  - Modify: `app_server.rs` — deadlock-free `respond_to_human_request` & `shutdown`, child reaping, bounded line/stderr reading, JSON-RPC null/2.0 fixes, `attach_human_request` active-turn filter, `wait_turn` timeout recheck, `turns` pruning, binary discovery improvements
  - Create: `antigravity_cli.rs` — `AntigravityCliClient` (`agy` headless NDJSON `--input-format stream-json --output-format stream-json --mode <plan|auto> --sandbox --json-schema`), `agy models` / `--version` probes, mockable constructor + tests
  - Modify: `autopilot.rs` — `provider: ProviderKind`, `schema_version`, `provider_statuses`, unified `"interrupted"` recovery, multi-`needsInput`, `next_ready_task` attempt-limit guard, `save_plan` after terminal plan, active-only runtime tracking, monotonic token usage, unscoped `HumanRequest` match, crash-safe `.bak` + corrupt-file recovery, remove dead `mark_turn_started`
  - Modify: `settings.rs` — degraded Codex init without `~/.codex`, tolerant `agents/*.toml` scan, Unix mode preservation, `\\?\` stripping, optional effort when `efforts` empty, Antigravity `agy models` + static fallback + `~/.gemini/antigravity-cli/settings.json` + `<app_data_dir>/antigravity-roles.json`
  - Modify: `lib.rs` — wire `runtime` & `antigravity_cli`, non-panicking startup, dual-provider Monitor (Codex + Antigravity App/CLI/IDE `transcript.jsonl` + optional hook sink), `agentsByProvider` / `tokensByProvider` / `providers`, `Research Lead` isolation, single-pass JSON + lossy UTF-8 scan, SQLite WAL + batched transaction + `user_version` + `provider` column + composite index, `query_activity` `Some("")` & `provider` filter, `rfc3339_order_key` validation, `research_metrics` `"unverified"` + RFC-4180 CSV + mtime cache, `async cancel_autopilot` & `respond_autopilot_request`, lazy multi-provider `run_autopilot_worker` + backoff reconnect, single-run exit handler
- **Frontend (`Agent-Control-Center/src/` & `tests/`):**
  - Modify: `src/style.css`, `src/autopilot.css` — remove Google Fonts `@import`, remove dead selector, add compact provider switcher & badge styles
  - Modify: `src/main.tsx`, `src/WorkflowPage.tsx`, `src/ActivityPage.tsx` — move 1s tick to leaf `<RuntimeTicker>`, footer `v0.3.0`, provider filter `All`/`Codex`/`Antigravity`, provider badges, pass `provider` to `query_activity`
  - Modify: `src/AutopilotPage.tsx`, `src/autopilot-logic.js`, `src/autopilot-logic.d.ts` — `listen('autopilot-update')` + 5s fallback, stable task row keys, Provider selector (`Codex` / `Antigravity (agy)`), `providerStatuses` display, Antigravity permission notice
  - Modify: `src/ModelSettings.tsx` — provider switcher (`Codex` / `Antigravity`), allow empty effort when `model.efforts.length === 0`
  - Modify: `tests/autopilot-logic.test.mjs`, `tests/activity-logic.test.mjs`, `tests/agent-observation.test.mjs` — cover provider defaults, provider filtering, and optional effort logic

---

### Task 1: Repository Hygiene, Security CSP, Offline Fonts & CI Workflow

**Files:**
- Modify: `.gitignore`
- Delete: `Agent-Control-Center-0.*.exe` (all 16 files), `smoke-evidence/autopilot-before-20261018-191947.json`
- Modify: `Agent-Control-Center/start-research-monitor.ps1`
- Modify: `Agent-Control-Center/src-tauri/tauri.conf.json`
- Modify: `Agent-Control-Center/src-tauri/capabilities/default.json`
- Modify: `Agent-Control-Center/src/style.css:1-3`
- Modify: `Agent-Control-Center/src/autopilot.css:1`
- Create: `.github/workflows/ci.yml`

**Interfaces:**
- Produces: Clean repo without tracked binaries/personal paths, strict Tauri CSP, offline-safe fonts, GitHub Actions CI workflow.

- [ ] **Step 1: Remove tracked `.exe` binaries and personal backup JSON, and add `*.exe` to `.gitignore`**

Run:
```bash
git rm Agent-Control-Center-*.exe smoke-evidence/autopilot-before-20261018-191947.json
```
Append `*.exe` to root `.gitignore`.

- [ ] **Step 2: Remove personal path default in `Agent-Control-Center/start-research-monitor.ps1`**

Change `param([string]$ResearchWorkspace = 'C:\Users\ADMIN\...')` to `[Parameter(Mandatory=$true)][string]$ResearchWorkspace` so no personal machine path remains.

- [ ] **Step 3: Harden Tauri CSP, capability description, and offline fonts**

- In `Agent-Control-Center/src-tauri/tauri.conf.json`, set:
  `"csp": "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: asset: https://asset.localhost; font-src 'self' data:; connect-src 'self' ipc: http://ipc.localhost"`
- In `Agent-Control-Center/src-tauri/capabilities/default.json`, update `"description"` to `"Local monitor, model settings, and managed Autopilot execution"`.
- In `Agent-Control-Center/src/style.css`, remove line 1 `@import url('https://fonts.googleapis.com/...');` and update `:root` font stack to `'Segoe UI', system-ui, -apple-system, BlinkMacSystemFont, sans-serif`.
- In `Agent-Control-Center/src/autopilot.css`, remove the dead selector `.autopilot-connection.offline+.something{display:none}`.

- [ ] **Step 4: Create `.github/workflows/ci.yml`**

Add two jobs running on `push`/`pull_request` to `main`:
1. `frontend` (`ubuntu-latest`, Node 22, working-directory `Agent-Control-Center`): `npm ci`, `npm run typecheck`, `npm run test:frontend`, `npm run build`.
2. `rust` (matrix `ubuntu-latest` + `windows-latest`, working-directory `Agent-Control-Center/src-tauri`): install Linux GTK/WebKit2GTK dev headers on `ubuntu-latest` (`libwebkit2gtk-4.1-dev libappindicator3-dev librsvg2-dev patchelf`), then run `cargo test` and `cargo clippy --all-targets`.

- [ ] **Step 5: Verify no `.exe` or personal paths remain and commit**

Run:
```bash
git status -s && ! rg -n "C:\\\\Users\\\\ADMIN|fonts\.googleapis\.com|Eat-clean-web" Agent-Control-Center/
```
Expected: zero matches, 17 deletions + config/CI changes.
```bash
git add -A
git commit -m "chore: remove binaries and personal data, harden CSP, offline fonts, and add CI"
```

---

### Task 2: Shared Runtime Layer (`runtime.rs`) & `app_server.rs` Deadlock/Protocol Hardening

**Files:**
- Create: `Agent-Control-Center/src-tauri/src/runtime.rs`
- Modify: `Agent-Control-Center/src-tauri/src/app_server.rs`
- Modify: `Agent-Control-Center/src-tauri/src/lib.rs:1-4` (declare `mod runtime;`)

**Interfaces:**
- Produces (`runtime.rs`):
  - `pub enum ProviderKind { Codex, Antigravity }` (`#[serde(rename_all = "lowercase")]`, `Default::Codex`, `pub fn as_str(&self) -> &'static str`, `pub fn display_name(&self) -> &'static str`, `pub fn parse(raw: &str) -> Option<Self>`)
  - `pub struct ProviderAvailability { pub available: bool, pub message: String }` (`#[serde(rename_all = "camelCase")]`)
  - `pub enum ManagedRuntime { Codex(AppServerClient), Antigravity(AntigravityCliClient) }` (populated with `Antigravity` variant in Task 3; start with `Codex` + trait/delegation methods `provider`, `capability_probe`, `start_thread`, `start_turn`, `wait_turn`, `turn_progress`, `interrupt`, `respond_to_human_request`, `drain_events`, `is_alive`, `shutdown`)
  - `pub fn strip_windows_verbatim_prefix(path: &Path) -> PathBuf` and `pub fn display_clean_path(path: &Path) -> String`
  - `pub fn read_bounded_lossy_line<R: BufRead>(reader: &mut R, max_bytes: usize) -> io::Result<Option<(String, bool)>>` (returns `(line_without_crlf, was_truncated)`, handles non-UTF-8 lossily, drains remainder of oversized lines without allocating unbounded RAM)
  - `pub struct StderrTail` (`Arc<Mutex<VecDeque<u8>>>` capped at 8192 bytes, `push_bytes(&[u8])`, `snippet() -> String`)
- Produces (`app_server.rs` additions):
  - `pub fn is_alive(&self) -> bool`
  - `pub fn probe_binary_available() -> ProviderAvailability` (lightweight binary/version check without keeping an app-server running)

- [ ] **Step 1: Ensure Rust compilation/test environment works locally**

Check whether `cargo test --manifest-path Agent-Control-Center/src-tauri/Cargo.toml --no-run` succeeds; if Linux `webkit2gtk-4.1` dev headers are missing, install them once via `sudo apt-get update && sudo apt-get install -y libwebkit2gtk-4.1-dev libgtk-3-dev libayatana-appindicator3-dev librsvg2-dev pkg-config` (VM-only, not committed). Verify existing 65 Rust tests pass as baseline.

- [ ] **Step 2: Write failing unit tests in `runtime.rs` and `app_server.rs`**

Add tests asserting:
1. `runtime::tests::strip_windows_verbatim_prefix_handles_drive_and_unc`: `\\?\C:\repo` -> `C:\repo`, `\\?\UNC\srv\share` -> `\\srv\share`, `/home/user` unchanged.
2. `runtime::tests::read_bounded_lossy_line_handles_non_utf8_and_oversized_lines`: reads a line containing `[0xff, 0xfe]` without error, truncates a 1024-byte line with `max_bytes = 64` returning `was_truncated == true`, and cleanly reads the following line.
3. `app_server::tests::jsonrpc_null_error_and_null_id_are_handled_safely`: response with `{"id": 1, "result": {"ok": true}, "error": null}` succeeds; notification with `{"id": null, "method": "turn/diff/updated", "params": {}}` is NOT queued as a `HumanRequest`.
4. `app_server::tests::attach_human_request_ignores_completed_turns_on_same_thread`: completed turn on `thread-1` does not steal an incoming request when an active turn is also on `thread-1`.
5. `app_server::tests::respond_to_human_request_does_not_hold_state_lock_while_writing`: a custom/blocked writer or concurrent `process_message` during `respond_to_human_request` does not deadlock with `state.lock()`.
6. `app_server::tests::shutdown_and_stdout_eof_reap_mock_subprocess_and_capture_stderr`: spawn a real mock subprocess script (`python3 -c ...` or `node -e ...`) that writes a message to stderr and exits; confirm `is_alive()` turns `false`, child is reaped, and dead error contains stderr snippet.

- [ ] **Step 3: Run the new tests to confirm they fail**

Run: `cargo test --manifest-path Agent-Control-Center/src-tauri/Cargo.toml app_server::tests runtime::tests`
Expected: FAIL (missing `runtime` module / failing assertions on null error, null id, completed turn match).

- [ ] **Step 4: Implement `runtime.rs` and harden `app_server.rs`**

- Create `src-tauri/src/runtime.rs` with `ProviderKind`, `ProviderAvailability`, `strip_windows_verbatim_prefix`, `display_clean_path`, `read_bounded_lossy_line`, `StderrTail`, and `ManagedRuntime` (initially wrapping `Codex(AppServerClient)`).
- In `src-tauri/src/app_server.rs`:
  - Fix `respond_to_human_request`: acquire `state`, verify not dead, atomically `take_pending_human_request`, **drop `state`**, write JSON-RPC response (`"jsonrpc": "2.0"`), re-lock `state` on error to re-attach only if turn is still active, notify `changed`.
  - Fix `shutdown()`: set `shutting_down`, drop `writer`, kill & reap `child` **before** calling `mark_dead()`.
  - Fix `spawn_stdout_reader`: use `read_bounded_lossy_line(&mut reader, 2 * 1024 * 1024)`, emit `transport/warning` on truncated lines, reap child on EOF, include `stderr_tail.snippet()` in `mark_dead()`.
  - Pipe child `stderr` into `StderrTail` instead of discarding to `/dev/null`.
  - Fix `process_message`: check `message.get("error").filter(|v| !v.is_null())`; treat `"id"` as a request ID only when `!id.is_null()`. Include `"jsonrpc": "2.0"` in `notify` and `request`.
  - Fix `attach_human_request` thread fallback: require `turn.status.is_none()`.
  - Fix `wait_turn`: re-check terminal/dead/human_requests state after `wait_timeout` returns `timed_out() == true`.
  - Prune terminal turns from `state.turns` beyond 64 entries and stale `thread_policies` on terminal completion.
  - Strip Windows `\\?\` prefix in `checked_cwd` via `runtime::strip_windows_verbatim_prefix`.
  - Improve `resolve_codex_binary` (host-arch-first on Windows + hoisted npm/pnpm/yarn paths; `+x` mode bit check on Unix) and add `is_alive()` + `probe_binary_available()`.

- [ ] **Step 5: Run Rust tests and verify PASS**

Run: `cargo test --manifest-path Agent-Control-Center/src-tauri/Cargo.toml`
Expected: all `runtime::tests`, `app_server::tests`, and existing tests PASS.

- [ ] **Step 6: Commit**

```bash
git add Agent-Control-Center/src-tauri/src/runtime.rs Agent-Control-Center/src-tauri/src/app_server.rs Agent-Control-Center/src-tauri/src/lib.rs
git commit -m "fix(runtime): add ProviderKind/runtime helpers and fix app_server deadlocks and protocol edge cases"
```

---

### Task 3: Antigravity Headless NDJSON Runtime (`antigravity_cli.rs`)

**Files:**
- Create: `Agent-Control-Center/src-tauri/src/antigravity_cli.rs`
- Modify: `Agent-Control-Center/src-tauri/src/runtime.rs` (add `ManagedRuntime::Antigravity(AntigravityCliClient)`)
- Modify: `Agent-Control-Center/src-tauri/src/lib.rs:1-4` (declare `mod antigravity_cli;`)

**Interfaces:**
- Consumes: `runtime::{ProviderAvailability, strip_windows_verbatim_prefix, read_bounded_lossy_line, StderrTail}`, `app_server::{AppServerEvent, TurnProgress, HumanRequest, HumanDecision}`.
- Produces (`antigravity_cli.rs`):
  - `pub struct AntigravityCliClient` (`Clone`)
  - `pub fn new() -> Result<Self, String>` and `pub fn with_command(program: OsString, base_args: Vec<OsString>) -> Self`
  - `pub fn probe_binary_available() -> ProviderAvailability`
  - `pub fn mode_for_role(role: &str) -> &'static str` (`"plan"` for `"planner" | "reviewer"`, `"auto"` for `"coder" | "mobile-dev" | "tester"`)
  - `pub fn build_turn_args(role: &str, schema_path: &Path, model: Option<&str>, effort: Option<&str>, conversation_id: Option<&str>) -> Vec<OsString>`
  - Methods matching `ManagedRuntime`: `capability_probe`, `start_thread`, `start_turn`, `wait_turn`, `turn_progress`, `interrupt`, `drain_events`, `is_alive`, `shutdown`.

- [ ] **Step 1: Write failing tests in `antigravity_cli.rs`**

Add tests asserting:
1. `mode_for_role_enforces_plan_for_readonly_and_auto_for_write_roles`: `"planner"` / `"reviewer"` -> `"plan"`, `"coder"` / `"mobile-dev"` / `"tester"` -> `"auto"`.
2. `build_turn_args_omits_effort_when_empty_and_sets_sandbox_and_schema`: with `effort: Some("")` or `None` (e.g., `gemini-pro-orchestrator-neon`), `--effort` is absent; `--input-format stream-json`, `--output-format stream-json`, `--mode`, `--sandbox`, `--json-schema` are present.
3. `mock_subprocess_streams_init_step_updates_and_structured_result`: spawn a real mock `node` script emitting `init`, `step_update` (tool `run_command` + `agent_response` `text_delta` + `usage`), and `result` (`status: "SUCCESS"`, `structured_output: {"outcome":"pass","summary":"verified"}`); assert `wait_turn` returns `terminal: true`, `status: Some("completed")`, parsed `structured_output`, accumulated tokens, and drained `AppServerEvent`s.
4. `mock_subprocess_handles_error_non_utf8_and_interrupt`: verify `status: "ERROR"` maps to `"failed"`, stray non-UTF-8 bytes don't crash the stream, and `interrupt()` terminates a sleeping mock child promptly and marks turn `"interrupted"`.

- [ ] **Step 2: Run tests to verify failure**

Run: `cargo test --manifest-path Agent-Control-Center/src-tauri/Cargo.toml antigravity_cli::tests`
Expected: FAIL (module does not exist yet).

- [ ] **Step 3: Implement `antigravity_cli.rs` and wire into `ManagedRuntime`**

- Implement binary discovery (`ANTIGRAVITY_CLI_BIN` env override -> `agy` / `agy.exe` / `agy.cmd` on `PATH`).
- Implement `start_thread` (stores logical thread metadata: `cwd` with `strip_windows_verbatim_prefix`, `role`, `model`, `effort`, `conversation_id`).
- Implement `start_turn`: write `output_schema` to a unique temp `.json` file (RAII cleanup when turn thread finishes), spawn `agy` with `build_turn_args`, write `{"event":"user","message":{"content": prompt}}\n` to `stdin` and close `stdin`, stream NDJSON via `read_bounded_lossy_line` + `StderrTail` into `TurnProgress` + `AppServerEvent`, reap child on exit.
- Implement `interrupt` (kills active turn's child process and marks `"interrupted"`) and `shutdown` (kills all active turn children).
- Wire `ManagedRuntime::Antigravity(AntigravityCliClient)` in `runtime.rs` (`respond_to_human_request` returns an explicit unsupported error).

- [ ] **Step 4: Run Rust tests and verify PASS**

Run: `cargo test --manifest-path Agent-Control-Center/src-tauri/Cargo.toml antigravity_cli::tests runtime::tests`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add Agent-Control-Center/src-tauri/src/antigravity_cli.rs Agent-Control-Center/src-tauri/src/runtime.rs Agent-Control-Center/src-tauri/src/lib.rs
git commit -m "feat(antigravity): add headless stream-json runtime client with role sandboxing and mock subprocess tests"
```

---

### Task 4: Autopilot State Machine & Crash-Safe Persistence Hardening (`autopilot.rs`)

**Files:**
- Modify: `Agent-Control-Center/src-tauri/src/autopilot.rs`

**Interfaces:**
- Consumes: `runtime::{ProviderKind, ProviderAvailability}`, `app_server::{AppServerEvent, HumanRequest}`.
- Produces (additions/updates on `autopilot.rs`, backward-compatible JSON):
  - `AutopilotPlanInput.provider: ProviderKind` (`#[serde(default)]`)
  - `AutopilotPlan.provider: ProviderKind` (`#[serde(default)]`), `active_runtime_secs: u64` (`#[serde(default)]`), `active_slice_started_at: Option<u64>` (`#[serde(default)]`)
  - `PersistedAutopilot.schema_version: u32` (`#[serde(default = "default_schema_version")]`)
  - `AutopilotSnapshot.provider_statuses: HashMap<String, ProviderAvailability>` (`#[serde(rename_all = "camelCase")]`)
  - `AutopilotController::set_provider_status(&mut self, provider: ProviderKind, available: bool, message: impl Into<String>) -> bool` (returns `true` if changed)
  - `AutopilotController::active_provider(&self) -> ProviderKind`
  - `AutopilotController::new_lenient(path: PathBuf) -> Self` (quarantines corrupt JSON instead of failing startup; recovers `.bak` if main file missing)
  - `AutopilotController::attach_turn_for_cancel(&mut self, identity: &TaskRunIdentity, turn_id: &str) -> bool` (allows recording turn_id during `"cancelling"` so cancellation can immediately interrupt it instead of timing out 5s)

- [ ] **Step 1: Write failing unit tests in `autopilot.rs`**

Add tests asserting:
1. `interrupt_for_shutdown_then_restart_recovers_interrupted_tasks_as_needs_input`: call `interrupt_for_shutdown()`, reopen `AutopilotController::new(path)`, assert previously `"running"`/`"interrupted"` task becomes `"needsInput"` with cleared `human_requests` and can be retried via `respond_gate`.
2. `approve_plan_rejects_interrupted_plan_with_unresolved_needs_input_tasks`: approving while a task is `"needsInput"` returns `Err`.
3. `multi_needs_input_stays_in_needs_input_until_last_gate_resolved`: two tasks in `"needsInput"`; resolving the first leaves `plan.status == "needsInput"` so the second can still be answered.
4. `next_ready_task_does_not_livelock_when_ready_task_exhausted_attempts`: a `"ready"` task at `attempts == max_attempts` transitions cleanly to `"needsInput"` and `next_ready_task()` returns `None`.
5. `save_plan_allows_new_plan_id_after_terminal_plan`: after `"completed"` or `"cancelled"`, `save_plan` with `plan_id: None` succeeds with a new plan ID.
6. `caps_exceeded_ignores_paused_and_human_wait_time`: plan runs 10s, pauses 2 hours, resumes -> `caps_exceeded` is `false` for `max_runtime_minutes: 1`.
7. `startup_recovers_from_bak_when_main_missing_and_quarantines_corrupt_json`: (a) `.json` absent + `.json.bak` present -> loads plan from `.bak`; (b) corrupt `.json` -> `new_lenient` renames to `autopilot.corrupt.*.json`, does not panic, exposes warning in `connection_message`.
8. `provider_defaults_to_codex_for_v030_json_and_persists_antigravity`: old JSON without `"provider"` deserializes as `ProviderKind::Codex`; saving with `ProviderKind::Antigravity` persists `"provider": "antigravity"`.
9. `update_turn_usage_is_monotonic_and_unscoped_human_request_matches`: decreasing per-call token snapshot never shrinks `active_output_tokens` or double-counts; unscoped `HumanRequest` (`thread_id: None, turn_id: None`) matches `pending_request_exact` on the active turn.

- [ ] **Step 2: Run new tests to verify failure**

Run: `cargo test --manifest-path Agent-Control-Center/src-tauri/Cargo.toml autopilot::tests`
Expected: FAIL on all 9 new tests.

- [ ] **Step 3: Implement state-machine & persistence fixes in `autopilot.rs`**

- Add `provider`, `schema_version`, `active_runtime_secs`, `active_slice_started_at`, and `provider_statuses` (keeping `execution_available` and `connection_message` synced with `active_provider()`).
- Fix `interrupt_for_shutdown`, `AutopilotController::new` / `new_lenient`, `approve_plan`, `respond_gate`, `resume`, `next_ready_task`, `save_plan`, `caps_exceeded` / `remaining_runtime`, `update_turn_usage`, `pending_request_exact`, and `attach_turn_for_cancel`.
- Fix `persist_inner`: direct atomic `fs::rename(&tmp, &self.path)` on `#[cfg(unix)]`; `.bak` copy-first + rename on Windows; skip `persist()` in `record_transport_events` when all events are `NormalizedTransportEvent::Drop`.
- Remove unused `mark_turn_started` (updating existing tests that called it to use `reserve_task_bound` + `attach_turn_bound`).

- [ ] **Step 4: Run all `autopilot::tests` and verify PASS**

Run: `cargo test --manifest-path Agent-Control-Center/src-tauri/Cargo.toml autopilot::tests`
Expected: PASS with zero dead-code warnings in `autopilot.rs`.

- [ ] **Step 5: Commit**

```bash
git add Agent-Control-Center/src-tauri/src/autopilot.rs
git commit -m "fix(autopilot): fix interrupted recovery, livelock, runtime caps, crash-safe persistence, and provider field"
```

---

### Task 5: Dual-Provider Model Settings & Tolerant Config Parsing (`settings.rs`)

**Files:**
- Modify: `Agent-Control-Center/src-tauri/src/settings.rs`

**Interfaces:**
- Consumes: `runtime::{ProviderKind, display_clean_path}`.
- Produces (`settings.rs`):
  - `ModelSettings.provider: String` (`"codex"` | `"antigravity"`)
  - `SettingsService::new_lenient() -> Self` (never fails if `~/.codex` or `~/.gemini` is missing)
  - `SettingsService::get_for_provider(&self, provider: ProviderKind) -> ModelSettings` (keep `get(&self)` delegating to `ProviderKind::Codex`)
  - `SettingsService::save_for_provider(&self, provider: ProviderKind, role_key: &str, model: &str, effort: &str, revision: &str) -> Result<SaveModelResult, String>` (keep `save(&self, ...)` delegating to `ProviderKind::Codex`)
  - `pub fn parse_agy_models_output(stdout: &str) -> Vec<ModelOption>`

- [ ] **Step 1: Write failing tests in `settings.rs`**

Add tests asserting:
1. `missing_codex_home_degrades_gracefully_without_error`: `SettingsService::with_paths(missing_dir, agy_dir, roles_path)` succeeds; `get_for_provider(Codex)` returns `roles` with `editable: false` and non-empty `warning`.
2. `malformed_agent_toml_does_not_break_other_roles`: corrupt `agents/broken.toml` alongside valid `agents/coder.toml` still discovers and saves `coder`.
3. `parse_agy_models_output_groups_thinking_levels_and_keeps_effortless_orchestrator`: parses `gemini-4-neon-xhigh  Gemini Neon (XHigh)`, `gemini-4-neon-high  Gemini Neon (High)`, and `gemini-pro-orchestrator-neon  Orchestrator (Neon)` into `ModelOption`s where Orchestrator has `efforts: []`.
4. `antigravity_save_planner_updates_settings_json_and_roles_json_preserving_other_keys_and_optional_effort`: saving `planner` with `gemini-pro-orchestrator-neon` and `effort: ""` writes `"model": "Orchestrator (Neon)"` into `settings.json` while preserving `"agentMode": "auto"`, creates a `.bak`, and mirrors role selection into `antigravity-roles.json`; saving `coder` writes only `antigravity-roles.json`.
5. `unix_save_preserves_0600_permissions` (`#[cfg(unix)]`): `config.toml` with mode `0o600` retains `0o600` on both replaced file and `.bak` backup.

- [ ] **Step 2: Run tests to verify failure**

Run: `cargo test --manifest-path Agent-Control-Center/src-tauri/Cargo.toml settings::tests`
Expected: FAIL.

- [ ] **Step 3: Implement Codex fixes & Antigravity settings in `settings.rs`**

- Allow optional `codex_home` (missing directory -> degraded mode) and add `antigravity_cli_dir` (`~/.gemini/antigravity-cli`) + `antigravity_roles_path` (`<data_local_dir>/AgentControlCenter/antigravity-roles.json`).
- Skip malformed or out-of-home `.toml` files in `role_path` instead of aborting via `?`.
- On Unix (`#[cfg(unix)]`), read original file mode before writing and apply `PermissionsExt::from_mode(mode)` to `.tmp` and `.bak` files before rename.
- Clean all displayed paths using `runtime::display_clean_path`.
- Allow empty `effort` when `selected.efforts.is_empty()`.
- Implement `parse_agy_models_output` + static fallback catalog (`gemini-4-neon-high`, `gemini-helium-high`, `gemini-4-carbon-high`, `gemini-4-hydrogen-high`, `gemini-4-argon-high`, `gemini-pro-orchestrator-neon`, `gemini-pro-orchestrator`) + JSON read/write with revision hash and `.bak` backup for Antigravity.

- [ ] **Step 4: Run `settings::tests` and verify PASS**

Run: `cargo test --manifest-path Agent-Control-Center/src-tauri/Cargo.toml settings::tests`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add Agent-Control-Center/src-tauri/src/settings.rs
git commit -m "feat(settings): add Antigravity model settings, tolerate missing/corrupt configs, preserve Unix permissions"
```

---

### Task 6: Dual-Provider Monitor, SQLite WAL, Research Metrics & Async Worker (`lib.rs`)

**Files:**
- Modify: `Agent-Control-Center/src-tauri/src/lib.rs`

**Interfaces:**
- Consumes: `runtime::{ProviderKind, ProviderAvailability, ManagedRuntime, strip_windows_verbatim_prefix, read_bounded_lossy_line}`, `app_server::AppServerClient`, `antigravity_cli::AntigravityCliClient`, `autopilot::AutopilotController`, `settings::SettingsService`.
- Produces (Tauri IPC additions — all backward-compatible):
  - `AgentState.provider: String` (`"codex"` | `"antigravity"`)
  - `Activity.provider: String` (`"codex"` | `"antigravity"`)
  - `ActivityFilter.provider: Option<String>`
  - `Snapshot`: adds `providers: Vec<ProviderStatus>`, `agents_by_provider: HashMap<String, Vec<AgentState>>`, `tokens_by_provider: HashMap<String, TokenTotals>`
  - `get_model_settings(provider: Option<String>, ...)` and `save_agent_model(provider: Option<String>, ...)`
  - `async fn cancel_autopilot(...)` and `async fn respond_autopilot_request(...)`

- [ ] **Step 1: Write failing tests in `lib.rs`**

Add tests asserting:
1. `research_metrics_distinguishes_unverified_from_verified_and_handles_quoted_csv_commas`: CSV row `"Smith, J.",included,unverified` increments `citations_unverified` (NOT `citations_verified`), and `"Doe, A.",included,verified` increments `citations_verified`.
2. `antigravity_transcript_ingestion_maps_root_subagents_tools_and_keeps_providers_separate`: ingest both a Codex `Planner` session (newer) and an Antigravity `Planner` + delegated `coder` `transcript.jsonl` session (older) -> `snapshot.agents` shows the newer Codex `Planner`, while `snapshot.agents_by_provider["antigravity"]` still shows the Antigravity `Planner` and `Coder`, and `tokens_by_provider` tracks each provider separately.
3. `query_activity_normalizes_empty_role_and_filters_by_provider`: `role: Some("")` succeeds instead of returning an error; `provider: Some("antigravity")` returns only Antigravity events.
4. `sqlite_migration_from_v1_adds_event_key_provider_wal_and_composite_index`: open an old V1 schema DB, run `Monitor::open`, verify `PRAGMA user_version >= 3`, `provider` defaults to `'codex'`, and queries succeed.
5. `rfc3339_order_key_rejects_negative_components_and_feb_31`: `2026-02-31T00:00:00Z` and `2026-01-01T-1:00:00Z` return `None`.
6. `scan_advances_past_invalid_utf8_line_without_stalling`: rollout containing invalid UTF-8 line followed by a valid JSONL line ingests the valid line on first scan.
7. `research_lead_root_session_does_not_inherit_child_model_or_tokens`: mirrors existing `planner_ignores_child_model_and_tokens` test for `Research Lead`.

- [ ] **Step 2: Run new tests to verify failure**

Run: `cargo test --manifest-path Agent-Control-Center/src-tauri/Cargo.toml --lib`
Expected: FAIL on the 7 new tests.

- [ ] **Step 3: Implement Monitor, SQLite, Research Metrics, IPC & Worker upgrades in `lib.rs`**

- **Startup:** Switch `run()` to non-panicking `Monitor::new_lenient()`, `SettingsService::new_lenient()`, and `AutopilotController::new_lenient(...)`.
- **SQLite:** Enable `PRAGMA journal_mode = WAL;`, `PRAGMA synchronous = NORMAL;`, `PRAGMA busy_timeout = 5000;`, versioned migrations via `PRAGMA user_version` (adding `event_key`, `provider TEXT NOT NULL DEFAULT 'codex'`, composite index `CREATE INDEX IF NOT EXISTS events_role_kind_id ON events(role, kind, id DESC)`), and wrap `scan()` DB writes in a transaction. Remove unused `Monitor.next_id`.
- **Monitor dual-provider & perf:**
  - Discover Codex `*.jsonl` + Antigravity App/CLI/IDE `transcript.jsonl` (plus optional `antigravity-events.jsonl` and `AGENT_CONTROL_ANTIGRAVITY_HOMES` override).
  - Read lines with `runtime::read_bounded_lossy_line` (cap 2 MiB), parse JSON **once** (no `Value -> String -> Value`), add defensive Antigravity JSONL ingestion (`ingest_antigravity`), guard `Research Lead` like `Planner`, populate `providers`, `agents_by_provider`, `tokens_by_provider`, and emit `"monitor-update"` only when scan observed new data (or periodic heartbeat).
  - Fix `query_activity` (`role: Some("")` -> `None`, add `provider` filter), fix `rfc3339_order_key`, fix `research_metrics` (`"unverified"` check order + RFC-4180 CSV parser + mtime cache).
- **Autopilot commands & worker:**
  - Update `get_model_settings` & `save_agent_model` to accept `provider: Option<String>`.
  - Convert `cancel_autopilot` and `respond_autopilot_request` to `async fn` using `tauri::async_runtime::spawn_blocking`.
  - Fix `cancel_autopilot` + `attach_turn_for_cancel` race; fix `wait_for_managed_turn` (`should_stop` before `human_requests` loop + `!client.is_alive()` check inside loop).
  - Upgrade `run_autopilot_worker`: lightweight probe of both `codex` and `agy` on startup and idle interval; lazy-spawn `ManagedRuntime::Codex` or `ManagedRuntime::Antigravity` matching `controller.active_provider()`; auto-reconnect with 1s → 2s → 5s backoff if dead during active run; emit `"autopilot-update"` only on state change.
  - Guard `ExitRequested | Exit` with an `AtomicBool` so shutdown runs once, taking/cloning the client and dropping `runtime.client` mutex before calling `client.shutdown()`.

- [ ] **Step 4: Run full Rust test suite and clippy**

Run:
```bash
cargo test --manifest-path Agent-Control-Center/src-tauri/Cargo.toml
cargo clippy --manifest-path Agent-Control-Center/src-tauri/Cargo.toml --all-targets
```
Expected: All Rust tests PASS, zero new warnings.

- [ ] **Step 5: Commit**

```bash
git add Agent-Control-Center/src-tauri/src/lib.rs
git commit -m "feat(monitor,worker): add Antigravity monitoring, SQLite WAL, research_metrics fixes, and async lazy worker"
```

---

### Task 7: Frontend Hardening & Dual-Provider UI (`src/` & `tests/`)

**Files:**
- Modify: `Agent-Control-Center/src/autopilot-logic.js`, `Agent-Control-Center/src/autopilot-logic.d.ts`
- Modify: `Agent-Control-Center/src/activity-logic.js`, `Agent-Control-Center/src/activity-logic.d.ts`
- Modify: `Agent-Control-Center/src/main.tsx`
- Modify: `Agent-Control-Center/src/WorkflowPage.tsx`
- Modify: `Agent-Control-Center/src/ActivityPage.tsx`
- Modify: `Agent-Control-Center/src/AutopilotPage.tsx`
- Modify: `Agent-Control-Center/src/ModelSettings.tsx`
- Modify: `Agent-Control-Center/src/style.css`, `Agent-Control-Center/src/autopilot.css`, `Agent-Control-Center/src/model-settings.css`
- Modify: `Agent-Control-Center/tests/autopilot-logic.test.mjs`, `Agent-Control-Center/tests/activity-logic.test.mjs`

**Interfaces:**
- Consumes: Tauri IPC types from Tasks 4, 5, and 6 (`Snapshot.providers`, `agentsByProvider`, `tokensByProvider`, `AutopilotPlan.provider`, `AutopilotSnapshot.providerStatuses`, `get_model_settings({ provider })`, `save_agent_model({ provider, ... })`, `query_activity({ filter: { ..., provider } })`).
- Produces: Clean dual-provider UX across all 5 views + expanded pure-JS unit tests.

- [ ] **Step 1: Write failing frontend logic tests**

In `tests/autopilot-logic.test.mjs`:
- `validateAutopilotInput` accepts `provider: 'codex'` and `provider: 'antigravity'`, defaults/rejects unknown provider values.
- `effectiveProviderStatus(snapshot, provider)` returns `snapshot.providerStatuses[provider]` when present and falls back to `{ available: snapshot.executionAvailable, message: snapshot.connectionMessage }`.
- `canSaveRoleModel(role, draft, selectedModel)` returns `true` when `selectedModel.efforts.length === 0` and `draft.effort === ''`, and `false` when `selectedModel.efforts.length > 0` and `draft.effort` is unsupported.

In `tests/activity-logic.test.mjs`:
- `providerLabel('antigravity') === 'Antigravity'`, `providerLabel('codex') === 'Codex'`.

- [ ] **Step 2: Run frontend tests to verify failure**

Run: `node --test Agent-Control-Center/tests/*.test.mjs`
Expected: FAIL on newly added exports/assertions.

- [ ] **Step 3: Implement frontend logic & UI updates**

- Update `src/autopilot-logic.js` + `.d.ts` (`planProviders`, `effectiveProviderStatus`, `canSaveRoleModel`, provider validation) and `src/activity-logic.js` + `.d.ts` (`providerLabel`).
- In `src/main.tsx`:
  - Remove root `setInterval(tick, 1000)` from `App`; extract a tiny `<RuntimeTicker agent={agent} />` component that runs a 1s interval ONLY when `agent.status === 'working'` and fresh.
  - Update sidebar footer to `v0.3.0`.
  - Add `providerFilter` state (`'all' | 'codex' | 'antigravity'`) in topbar/controls; resolve active roster and token totals from `data.agentsByProvider[providerFilter]` / `data.tokensByProvider[providerFilter]` when filtered; render subtle provider badge (`Codex` / `Antigravity`) on cards & recent activity; pass `providerFilter` to `WorkflowPage` and `ActivityPage`.
- In `src/WorkflowPage.tsx` & `src/ActivityPage.tsx`:
  - Show provider badge on selected role/events; pass `provider` (when not `'all'`) into `query_activity`.
- In `src/AutopilotPage.tsx`:
  - Subscribe to `listen<AutopilotSnapshot>('autopilot-update')` and slow fallback poll to 5000ms.
  - Assign a stable client-side key (e.g., `_rowKey` ref counter) per editable task row instead of `key={index}`.
  - Add **Provider** `<select>` (`Codex` / `Antigravity (agy)`) in the Plan form, wire `providerStatuses` into connection indicator & `Start Autopilot` disabled check, and display a clear sandbox/permission notice when `Antigravity` is selected.
- In `src/ModelSettings.tsx`:
  - Add provider switcher (`Codex` / `Antigravity`), pass `{ provider }` to `get_model_settings` and `save_agent_model`, use `canSaveRoleModel` so effort-less models (Orchestrator) can be saved with `effort: ""`, and adjust scope notices accurately per provider.
- Add minimal matching CSS rules for `.provider-switch` and `.provider-badge` in `style.css` / `model-settings.css`.

- [ ] **Step 4: Run frontend tests, typecheck, and production build**

Run (in `Agent-Control-Center/`):
```bash
npm ci
npm run typecheck
npm run test:frontend
npm run build
```
Expected: 0 TypeScript errors, all frontend tests PASS, Vite production build succeeds.

- [ ] **Step 5: Commit**

```bash
git add Agent-Control-Center/src Agent-Control-Center/tests
git commit -m "feat(ui): add dual-provider Codex/Antigravity controls, event push, stable task keys, and leaf runtime ticker"
```

---

### Task 8: Final Verification & Release Readiness Check

**Files:**
- Modify: `Agent-Control-Center/README.md` (document dual-provider Antigravity support, CLI prerequisites, and role permission modes concisely)

- [ ] **Step 1: Update `Agent-Control-Center/README.md`**

Add a concise section explaining dual-provider support (Codex + Antigravity Monitor paths, `agy` Autopilot headless mode & per-role `--mode plan/auto --sandbox`, Antigravity Model Settings) and update binary note cleanly.

- [ ] **Step 2: Run full end-to-end verification suite**

Run:
```bash
cd Agent-Control-Center && npm run typecheck && npm run test:frontend && npm run build
cargo test --manifest-path Agent-Control-Center/src-tauri/Cargo.toml
cargo clippy --manifest-path Agent-Control-Center/src-tauri/Cargo.toml --all-targets
```
Expected: Every test, typecheck, build, and clippy check exits 0 with clean output.

- [ ] **Step 3: Audit `git status` and `git diff --stat main~8..HEAD`**

Verify zero untracked temp files, zero `.exe` files, zero personal paths, and clean commit history.

- [ ] **Step 4: Commit documentation update**

```bash
git add Agent-Control-Center/README.md
git commit -m "docs: document dual-provider Codex and Antigravity support"
```
