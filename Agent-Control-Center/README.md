# Agent Control Center 0.3.0

Ứng dụng desktop (Tauri v2 + React + Rust) để theo dõi đội agent **Codex** và **Google Antigravity (`agy`)**, đồng thời chạy kế hoạch Software Team qua **Autopilot**. Giao diện hỗ trợ light/dark, sidebar thu gọn, bộ lọc provider (`All / Codex / Antigravity`) và thay đổi kích thước cửa sổ. Tên **Autopilot V2** trong giao diện là tên tính năng; phiên bản ứng dụng hiện tại là **0.3.0**.

## Chức năng dùng ngay

| Trang / chức năng | Cách sử dụng |
| --- | --- |
| **Overview** | Xem role, provider (`Codex` / `Antigravity`), model, task, trạng thái quan sát, runtime, lệnh/file gần nhất và token theo bộ lọc provider. |
| **Workflow** | Xem luồng Planner → Coder/Mobile Dev → Tester → Reviewer; chọn role để xem provider, bằng chứng và sự kiện liên quan. |
| **Activity log** | Tìm kiếm nội dung, lọc theo provider/role/loại sự kiện, mở nhóm để xem từng bản ghi và tải lịch sử cũ. |
| **Autopilot** | Chọn runtime provider (`Codex` hoặc `Antigravity`), tạo task, khai báo dependency, duyệt revision rồi chạy hàng đợi theo thứ tự phụ thuộc. |
| **Human direction** | Trả lời khi agent cần hướng dẫn, xử lý yêu cầu đang chờ và duyệt kết quả tại bước human review. |
| **Run controls** | Tạm dừng giao task mới, tiếp tục hoặc yêu cầu hủy công việc do controller quản lý. |
| **Model settings** | Chuyển tab giữa **Codex** và **Antigravity** để chọn model (và reasoning/thinking effort khi model hỗ trợ) cho Planner, Coder, Mobile Dev, Tester, Reviewer; lưu riêng từng role. |
| **Research Team** | Theo dõi các role nghiên cứu và chỉ số tài liệu trong workspace phù hợp; hiện chỉ giám sát. |
| **Giao diện** | Dùng nút menu để đóng/mở sidebar; nút mặt trời/mặt trăng để đổi theme; thanh chuyển provider trên topbar để lọc nhanh. |

## Bắt đầu sử dụng

### Mở ứng dụng

1. Đóng bản Agent Control Center cũ trước khi mở bản mới.
2. Build từ mã nguồn bằng `npm run tauri build` (file `.exe` / installer không còn được lưu trong Git).
3. Mở **Overview** và kiểm tra kết nối. Monitor tự động đọc session local của cả **Codex** và **Antigravity**; nếu một trong hai chưa được cài hoặc chưa có log, ứng dụng vẫn khởi chạy bình thường và chỉ hiển thị trạng thái của provider khả dụng.
4. Chọn **Software Team** hoặc **Research Team** ở sidebar, chọn bộ lọc `All / Codex / Antigravity` trên topbar. Mở **Workflow** để xem từng role hoặc **Activity log** để tìm sự kiện.

Trên Windows cần Edge WebView2 để chạy giao diện. Để dùng Autopilot, cần CLI tương ứng đã đăng nhập và nằm trong `PATH` của tiến trình desktop (`codex` cho Codex hoặc `agy` cho Antigravity).

### Chạy một kế hoạch Autopilot

1. Mở **Autopilot**, chọn **Provider** (`Codex` hoặc `Antigravity`), nhập tên kế hoạch, đường dẫn workspace và yêu cầu có tiêu chí hoàn thành rõ ràng.
2. Dùng **Apply Software Team template** hoặc **Add task** để tạo các bước. Dependency là ID task, nhiều ID được phân cách bằng dấu phẩy.
3. Kiểm tra task, dependency, model, số lần thử và giới hạn token/thời gian. Giữ các bước Tester, Reviewer và Human final review phù hợp với quy trình.
4. Chọn **Save draft → Approve revision → Start Autopilot**. Sửa kế hoạch hoặc đổi provider sẽ làm mất hiệu lực phê duyệt cũ.
5. Theo dõi **Managed task evidence** và activity của controller (cập nhật tức thời qua Tauri event push). Khi có yêu cầu, trả lời trong **Human direction**; bước duyệt cuối cần quyết định của bạn.

Với **Antigravity (`agy`)**, controller chạy ở chế độ headless `--input-format stream-json --output-format stream-json --sandbox`:
- **Planner** và **Reviewer** chạy ở chế độ chỉ đọc (`--mode plan --sandbox`).
- **Coder**, **Mobile Dev** và **Tester** chạy ở chế độ tự động có sandbox (`--mode auto --sandbox`).

Ví dụ yêu cầu nhỏ để bắt đầu:

> Thêm kiểm tra trường email trong form liên hệ. Email sai định dạng phải hiện thông báo bên dưới ô nhập; email hợp lệ được chấp nhận. Giữ bố cục hiện có, bổ sung kiểm thử phù hợp và dừng tại Human final review.

Autopilot hiện chạy **một task mỗi lần**, dùng chung workspace và cần giữ app mở. **Pause after task** ngăn giao task tiếp theo; task đang chạy có thể tiếp tục. **Request cancel** yêu cầu dừng công việc đang quản lý, không hoàn tác file đã sửa. Khi phục hồi sau gián đoạn, controller cần quyết định rõ ràng trước khi tiếp tục.

### Đổi model cho agent

1. Mở **Model settings**, chọn tab **Codex** hoặc **Antigravity**, sau đó chọn model và mức reasoning/effort (nếu model hỗ trợ) cho role cần đổi.
2. Chọn **Save role**; ứng dụng tạo bản sao lưu `.bak` và báo đường dẫn khi ghi thành công.
3. Bắt đầu phiên mới để dùng mặc định đã lưu. Phiên đang chạy giữ model hiện tại; cấu hình project có thể ghi đè mặc định global.
4. Với Autopilot, kiểm tra lại model/effort đã lưu trong kế hoạch trước khi duyệt và chạy.

- **Codex**: đọc catalog cache cục bộ và lưu vào `~/.codex/config.toml` (Planner) cùng `~/.codex/agents/*.toml` (các role còn lại).
- **Antigravity**: đọc danh sách model từ `agy models` (có fallback catalog tĩnh khi `agy` chưa sẵn sàng), lưu Planner vào `~/.gemini/antigravity-cli/settings.json` (giữ nguyên các khóa JSON khác) và các role còn lại vào `<LOCALAPPDATA>/AgentControlCenter/antigravity-roles.json`. Các model không có mức thinking riêng (như `orchestrator`) có thể lưu với effort trống.

### Hiểu trạng thái agent

- **Recent**: có bằng chứng trạng thái trong hai phút gần nhất.
- **Last observed**: trạng thái được ghi nhận trước đó; chưa có bằng chứng mới đủ gần.
- **Time unknown**: chưa xác định được thời điểm trạng thái hợp lệ.
- **Tokens unavailable / Model unavailable**: nguồn log chưa cung cấp đủ thông tin để gán chính xác cho role.

Một lệnh chạy lâu có thể im lặng. Trạng thái cũ không chứng minh agent đã dừng; dispatch cũng không chứng minh subagent đang chạy. Bộ đếm **Recent working observations** chỉ tính Working được quan sát gần đây. **Observed tokens** được lọc theo provider đang chọn trên topbar (`All / Codex / Antigravity`); **Managed tokens** thuộc kế hoạch Autopilot.

### Phân biệt kết nối

| Chỉ báo | Ý nghĩa |
| --- | --- |
| **Monitor connected (`Codex · Antigravity`)** | Monitor truy cập được ít nhất một thư mục session/brain local; không xác nhận kết nối điều khiển phiên bên ngoài. |
| **Codex App Server ready / Antigravity CLI ready** trong Autopilot | Controller đã sẵn sàng chạy task cho provider tương ứng (khởi tạo lazy chỉ khi có kế hoạch sử dụng provider đó). |

Nếu không thấy subagent hoạt động, kiểm tra **Last observed**, thread và sự kiện liên quan trong Workflow/Activity. Monitor cần log trực tiếp của subagent hoặc snapshot trạng thái có cấu trúc từ parent. App không điều khiển các phiên bên ngoài chỉ bằng việc đọc log.

## Technical reference

Cross-platform (Windows-first) Tauri v2 desktop application with **Software Team** and **Research Team** profiles supporting both **Codex** and **Google Antigravity (`agy`)**. The Overview, Workflow, and Activity pages monitor local sessions with provider filtering. The separate **Autopilot** page controls explicitly approved Software Team plans via either `codex app-server` or headless `agy` (`stream-json`). Research remains monitor-only. Model Settings updates per-provider Software Team defaults only after the user selects **Save role**.

## Software Autopilot

Open **Autopilot**, choose the target **Provider** (`Codex` or `Antigravity`), enter the target workspace and requirements, and prepare a dependency map using the Software Team template or individual tasks. Inspect every task and dependency, save the draft, approve its revision, then select **Start Autopilot**. Editing the saved plan or changing its provider invalidates its approval.

The controller supports two managed backends and spawns them lazily only when an approved plan needs them:
- **Codex (`codex app-server`)**: local stdio JSON-RPC protocol using the existing Codex sign-in.
- **Google Antigravity (`agy`)**: headless subprocess (`agy --input-format stream-json --output-format stream-json --sandbox --json-schema <schema>`) using the existing Antigravity sign-in. `Planner` and `Reviewer` run read-only (`--mode plan --sandbox`), while `Coder`, `Mobile Dev`, and `Tester` run with `--mode auto --sandbox`.

Managed tasks have their own thread/conversation and turn identifiers. Completion is based on runtime lifecycle events and validated structured results; monitor log inference never advances this queue. The connection indicator in Autopilot reflects per-provider readiness and is separate from the monitor's session-directory indicator.

V2 executes one task at a time in a shared workspace. Dependency branches are supported, but parallel writes and isolated worktrees are not implemented. Tester and Reviewer checks precede final human review. Human direction is required when a task cannot proceed or a run needs recovery. Token and time ceilings stop further work when observed; they are not prepaid billing limits.

The initial map is editable and template-based; V2 does not yet generate a dependency graph from natural language. Planner is a managed task in the approved graph. Managed execution uses the model and effort saved with the plan. Review those values before starting after changing Model Settings.

Managed state and recent controller events are stored in `%LOCALAPPDATA%\AgentControlCenter\autopilot.json` (or `<data_local_dir>/AgentControlCenter/autopilot.json`), separately from monitor SQLite history. Schema v2 files remain backward compatible with v0.3.0 plans (`provider` defaults to `"codex"`), and corrupt state files are quarantined instead of crashing startup. Do not edit that file while the application is open.

Pause stops new dispatch; review the active task status before changing files. A cancellation request enters **Cancelling** while the controller stops owned work. Cancelling does not undo file changes already made by agents. Restart recovery requires an explicit decision and does not automatically replay interrupted work; old protocol approvals are not reused on a new connection.

The app must be open for managed execution. It does not install a background service or silently start work on launch. Either `codex` or `agy` CLI must be on the desktop process PATH and already authenticated; this app does not collect API keys or edit authentication files.

## License

This project is licensed under the [MIT License](LICENSE).

## Data source

The desktop application tails local session streams every two seconds without requiring external network access:
- **Codex**: JSONL session files under `%USERPROFILE%\.codex\sessions` (or `$CODEX_HOME\sessions`).
- **Google Antigravity**: `transcript.jsonl` files under `~/.gemini/antigravity/brain`, `~/.gemini/antigravity-cli/brain`, and `~/.gemini/antigravity-ide/brain`, plus optional `<data_local_dir>/AgentControlCenter/antigravity-events.jsonl`. Override the scanned Antigravity roots with `AGENT_CONTROL_ANTIGRAVITY_HOMES` (delimited by `;` on Windows or `:` on Unix).

It parses session metadata, turn and item events, user messages, tool calls, model, and token usage with bounded UTF-8-safe line reading. Profile cards show the latest observed session for each configured role per provider filter. Root sessions are assigned to Planner; internal Codex subagents such as `guardian` are ignored. Activity metadata is saved in `<data_local_dir>/AgentControlCenter/history.sqlite3` (WAL mode) with a stable event key and `provider` column so rescans and later launches do not add duplicate rows.

The Research Team profile recognizes `literature_researcher`, `data_evidence`, `methodology_scientist`, `experiment_engineer`, `paper_writer`, and `academic_reviewer`, plus a root session whose workspace path contains `Research-Team`. It reads the research workspace matrices (using an RFC-4180-compliant CSV parser), experiment configs, paper sections, and review status to calculate the research indicators. Set `AGENT_CONTROL_RESEARCH_WORKSPACE` when starting the app to show artifact metrics before the first Research Team session is detected.

When Codex records collaboration only in the parent rollout, V1 reads the structured `spawn_agent` arguments to show an exact delegated role and its dispatched task. A subsequent structured `list_agents` result updates that card from the reported agent status. The parent rollout does not provide per-child token counters, so those cards show `Tokens unavailable` and are excluded from the observed-token total until a child session supplies its own usage records.

Delegated status changes require a structured `list_agents` snapshot or a direct child session. A spawn or follow-up proves dispatch only; it cannot prove that the child is currently running. Each card shows the freshest observed parent cohort, so an absent later lifecycle event remains a last observed state rather than a live execution guarantee.

The parent rollout can also multiplex child turn context and usage under the root session. V1 therefore leaves the Planner model and tokens unavailable when that association cannot be proven, rather than attributing a child model or token count to Planner. The `Observed tokens` metric counts the deduplicated token stream scoped to the active topbar provider filter (`All / Codex / Antigravity`).

## Run

Requirements: Node.js 20+, Rust toolchain, and platform Tauri prerequisites (on Windows: MSVC toolchain, Microsoft C++ Build Tools, and Edge WebView2; on Linux: GTK/WebKit2GTK dev libraries). See [Tauri prerequisites](https://v2.tauri.app/start/prerequisites/).

```powershell
npm ci
npm run tauri dev
```

After a release build, launch the Research profile with the supplied Windows helper (`-ResearchWorkspace` is mandatory):

```powershell
.\start-research-monitor.ps1 -ResearchWorkspace 'C:\path\to\Research-Team'
```

Build an installer (prebuilt `.exe` binaries are not tracked in Git):

```powershell
npm run tauri build
```

Frontend & Rust verification checks:

```powershell
npm run typecheck
npm run test:frontend
npm run build
cargo test --manifest-path src-tauri/Cargo.toml
cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets
```

Opening the Vite frontend alone will show a connecting state because the live monitor runs in the Tauri Rust process.

## Model settings

Open **Model settings** from the sidebar and switch between **Codex** and **Antigravity** to set per-role defaults for Planner, Coder, Mobile Dev, Tester, and Reviewer.
- **Codex** reads the locally cached model catalog and writes `~/.codex/config.toml` (Planner) and `~/.codex/agents/*.toml` (other roles).
- **Antigravity** queries `agy models` (with a built-in static fallback catalog when `agy` is unavailable) and writes `~/.gemini/antigravity-cli/settings.json` (Planner, preserving unrelated keys) and `<data_local_dir>/AgentControlCenter/antigravity-roles.json` (other roles). Effortless models (such as Orchestrator) can be saved without a reasoning effort value.

Changing a selection only creates an in-app draft. Save each role separately to write its default; each successful change creates a `.bak` backup and reports its path. Existing sessions keep their current model. Start a new session to use a saved default. Project configuration or an explicit task setting can override a global default.

The Research Team remains monitor-only. Reload discards unsaved drafts and reads the current settings again.

## Workflow and activity history

**Workflow** is a live role view. For Software Team it shows Planner → Coder/Mobile Dev → Tester → Reviewer; Research Team shows its monitored research sequence and keeps approval gates manual. Select a role to inspect its provider, latest observed task, model, status, runtime, file or command, workspace, thread, token availability, and related stored events. Role cards can reflect different sessions or workspaces and workflow arrows do not prove that one role handed work to another.

**Activity log** reads retained SQLite event summaries. It supports provider, text, role, and event-type filters and loads older pages. Adjacent events with the same provider, role, thread, and kind are grouped when consecutive timestamps are at most 30 seconds apart. Expand a group to inspect every retained summary, provider, thread, and database record ID. Distinct errors, approvals, and lifecycle milestones remain separate. The list is newest recorded first, by database insertion order rather than event timestamp. New monitor updates refresh the newest page after a short delay. When browsing older pages, automatic refresh pauses until **Refresh** is selected.

Agent cards and Workflow show the latest available command, file, event, or dispatch evidence. Status remains the last lifecycle state observed in local logs. Status evidence has its own source timestamp, separate from general activity. **Recent working observations** counts only Working observations within the last two minutes. Older evidence is labelled **last observed** and missing or invalid status timestamps are labelled **time unknown**. Only recently observed Working roles have a ticking runtime (rendered in an isolated leaf ticker component). Silence can mean a long-running command; the freshness label does not prove that an agent stopped. Missing sessions are labelled **No session observed**.

## Key files

- `src/main.tsx`: dashboard, topbar provider filter, leaf runtime ticker, and live update subscription
- `src/style.css`, `src/autopilot.css`, `src/workflow-activity.css`, `src/model-settings.css`: dark/light responsive visual design (no external font fetches)
- `src/AutopilotPage.tsx`: dual-provider plan editor, execution controls, event push subscription, human queue, and managed activity
- `src/ModelSettings.tsx`: Codex and Antigravity per-role model & effort configuration UI
- `src-tauri/src/lib.rs`: dual-provider event monitor, AgentState normalization, SQLite WAL history + migrations, Tauri commands/events
- `src-tauri/src/runtime.rs`: provider abstraction (`ProviderKind`, `ManagedRuntime`, bounded lossy line reader, stderr ring buffer)
- `src-tauri/src/app_server.rs`: Codex App Server stdio protocol client
- `src-tauri/src/antigravity_cli.rs`: Google Antigravity (`agy`) headless stream-json subprocess client
- `src-tauri/src/autopilot.rs`: persistent schema-v2 DAG state machine, quality gates, and retry limits
- `src-tauri/src/settings.rs`: dual-provider Codex + Antigravity model catalog & atomic config persistence
- `src-tauri/tauri.conf.json`: Tauri desktop configuration with strict Content Security Policy

## Current limits

- Role matching uses Codex subagent metadata, Antigravity transcript metadata, and root-session Planner attribution. The Software/Research and provider selectors separate profiles, but several projects using the same role can still resolve to the most recently active session.
- History is stored in SQLite as deduplicated activity metadata and the latest 120 entries are restored when the app opens. The dashboard rebuilds its live card state from recent local logs when it starts.
- Activity events are sanitized stored summaries, not raw session payloads. The role history in Workflow matches a selected thread where an event recorded one; otherwise it can span sessions.
- Model Settings manages global defaults only; it does not change a running agent, select project overrides, or make account access claims.

## Mobile Dev integration

Software Team has five roles: Planner, Coder, Mobile Dev, Tester, Reviewer.
Planner routes web/backend/general tasks to Coder; Flutter/Dart/Android/iOS tasks
to `mobile-dev`; cross-platform work can use both with separate ownership.
Both implementation branches converge at Tester, then independent Reviewer.
Use Model Settings to inspect or update the current global default for either Codex or Antigravity. Difficult architecture,
security, concurrency and native-platform issues escalate through Planner only.
The monitor recognizes `mobile-dev` and `mobile_dev` session metadata, using the same
live status, task, runtime and token fields as other roles. Cards show an observed
session model only when the local event stream provides one.
Monitoring is read-only and is not an enforcement engine for review gates.
Restart the rebuilt desktop executable to load the updated dashboard.
