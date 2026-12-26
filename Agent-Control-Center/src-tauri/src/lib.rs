mod antigravity_cli;
mod app_server;
mod autopilot;
mod runtime;
mod settings;

use rusqlite::{params, params_from_iter, types::Value as SqlValue, Connection};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::{self, BufRead, BufReader, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tauri::{Emitter, Manager};
use walkdir::WalkDir;

const MAX_MONITOR_LINE_BYTES: usize = 2 * 1024 * 1024;

#[derive(Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
struct AgentState {
    team: String,
    role: String,
    provider: String,
    thread_id: String,
    model: String,
    status: String,
    task: String,
    detail: String,
    current_file: String,
    command: String,
    started_at: String,
    updated_at: String,
    // Timestamp and source of the event that directly established `status`.
    // `updated_at` tracks any source activity and must not be used to imply that
    // an old working/waiting observation is still current.
    status_observed_at: String,
    status_source: String,
    input_tokens: u64,
    output_tokens: u64,
    tokens_observed: bool,
    workspace: String,
    // Empty for direct sessions. Delegated states from the same parent are a
    // cohort, so a stale working sibling from another parent cannot win a card.
    parent_id: String,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Activity {
    id: i64,
    at: String,
    thread_id: String,
    role: String,
    kind: String,
    text: String,
    provider: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ActivityFilter {
    team: String,
    role: Option<String>,
    kind: Option<String>,
    query: Option<String>,
    #[serde(default)]
    provider: Option<String>,
    before_id: Option<i64>,
    limit: Option<i64>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ActivityPage {
    events: Vec<Activity>,
    has_more: bool,
}

#[derive(Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
struct ResearchMetrics {
    workspace: String,
    papers_found: u64,
    papers_screened: u64,
    papers_included: u64,
    datasets: u64,
    experiments_complete: u64,
    sections_complete: u64,
    sections_total: u64,
    citations_verified: u64,
    citations_unverified: u64,
    citations_broken: u64,
    review_status: String,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ProviderStatus {
    provider: String,
    label: String,
    connected: bool,
    source: String,
}

#[derive(Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
struct TokenTotals {
    input: u64,
    output: u64,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Snapshot {
    connection: String,
    source: String,
    providers: Vec<ProviderStatus>,
    agents: Vec<AgentState>,
    agents_by_provider: HashMap<String, Vec<AgentState>>,
    activity: Vec<Activity>,
    research: ResearchMetrics,
    total_input: u64,
    total_output: u64,
    tokens_by_provider: HashMap<String, TokenTotals>,
    updated_at: u64,
}

struct Monitor {
    files: HashMap<PathBuf, u64>,
    ignored: HashSet<PathBuf>,
    agents: HashMap<String, AgentState>,
    session_aliases: HashMap<String, String>,
    list_agent_calls: HashSet<String>,
    seen_token_records: HashSet<String>,
    agent_token_records: HashSet<String>,
    observed_input_tokens: u64,
    observed_output_tokens: u64,
    observed_tokens_by_provider: HashMap<String, TokenTotals>,
    activity: Vec<Activity>,
    db: Connection,
    source_dir: PathBuf,
    antigravity_dirs: Vec<PathBuf>,
    antigravity_events_file: Option<PathBuf>,
    research_cache: Mutex<Option<(PathBuf, u64, ResearchMetrics)>>,
}

fn timestamp() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
fn short(s: &str, n: usize) -> String {
    s.chars().filter(|c| !c.is_control()).take(n).collect()
}
fn roles_for_team(team: &str) -> Result<Vec<&'static str>, String> {
    match team {
        "software" => Ok(vec!["Planner", "Coder", "Mobile Dev", "Tester", "Reviewer"]),
        "research" => Ok(vec![
            "Research Lead",
            "Literature Researcher",
            "Data & Evidence",
            "Methodology Scientist",
            "Experiment Engineer",
            "Paper Writer",
            "Academic Reviewer",
        ]),
        _ => Err("Unknown activity team".into()),
    }
}
fn escape_like(query: &str) -> String {
    query
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}
fn field<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or("")
}
fn normalized_item_type(item: &Value) -> String {
    field(item, "type")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}
fn normalize_role(raw: &str) -> String {
    let s = raw.to_ascii_lowercase();
    if s.contains("literature") {
        "Literature Researcher"
    } else if s.contains("data_evidence") || s.contains("data-evidence") {
        "Data & Evidence"
    } else if s.contains("methodology") {
        "Methodology Scientist"
    } else if s.contains("experiment") {
        "Experiment Engineer"
    } else if s.contains("paper_writer") || s.contains("paper-writer") {
        "Paper Writer"
    } else if s.contains("academic_reviewer") || s.contains("academic-reviewer") {
        "Academic Reviewer"
    } else if s == "mobile-dev" || s == "mobile_dev" || s.contains("mobile") {
        "Mobile Dev"
    } else if s.contains("coder") || s.contains("implement") {
        "Coder"
    } else if s.contains("tester") || s.contains("test") {
        "Tester"
    } else if s.contains("reviewer") || s.contains("review") {
        "Reviewer"
    } else {
        "Planner"
    }
    .into()
}
fn subagent_role(meta: &Value) -> &str {
    let direct = field(meta, "agent_role");
    if !direct.is_empty() {
        return direct;
    }
    let nested = field(&meta["source"]["subagent"]["thread_spawn"], "agent_role");
    if !nested.is_empty() {
        return nested;
    }
    let legacy = field(&meta["source"]["subagent"], "other");
    if !legacy.is_empty() {
        return legacy;
    }
    if meta["source"].get("subagent").is_some() {
        return "unknown_subagent";
    }
    ""
}
fn is_research_role(raw: &str) -> bool {
    let s = raw.to_ascii_lowercase();
    [
        "literature",
        "data_evidence",
        "data-evidence",
        "methodology",
        "experiment",
        "paper_writer",
        "paper-writer",
        "academic_reviewer",
        "academic-reviewer",
    ]
    .iter()
    .any(|x| s.contains(x))
}
fn is_monitored_subagent(raw: &str) -> bool {
    raw.is_empty()
        || [
            "planner",
            "coder",
            "mobile-dev",
            "mobile_dev",
            "tester",
            "reviewer",
        ]
        .contains(&raw.to_ascii_lowercase().as_str())
        || is_research_role(raw)
}
fn is_research_workspace(raw: &str) -> bool {
    raw.to_ascii_lowercase()
        .replace('\\', "/")
        .contains("research-team")
}
fn text_content(v: &Value) -> String {
    v.as_array()
        .and_then(|a| a.iter().find_map(|x| x.get("text").and_then(Value::as_str)))
        .unwrap_or("")
        .to_owned()
}

fn delegated_role(value: &Value) -> Option<String> {
    for field_name in [
        "agent_type",
        "agent_role",
        "role",
        "Role",
        "TypeName",
        "task_name",
        "agent_name",
        "target",
    ] {
        let raw = field(value, field_name);
        if raw.is_empty() {
            continue;
        }
        let leaf = raw.rsplit(['/', '\\']).next().unwrap_or(raw);
        let normalized = leaf.to_ascii_lowercase().replace('_', "-");
        let role = match normalized.as_str() {
            "planner" => "Planner",
            "coder" => "Coder",
            "mobile-dev" => "Mobile Dev",
            "tester" => "Tester",
            "reviewer" => "Reviewer",
            "literature-researcher" => "Literature Researcher",
            "data-evidence" => "Data & Evidence",
            "methodology-scientist" => "Methodology Scientist",
            "experiment-engineer" => "Experiment Engineer",
            "paper-writer" => "Paper Writer",
            "academic-reviewer" => "Academic Reviewer",
            _ => continue,
        };
        return Some(role.into());
    }
    None
}

fn delegated_identity(value: &Value) -> Option<String> {
    for field_name in [
        "task_name",
        "agent_name",
        "target",
        "agent_role",
        "role",
        "Role",
        "agent_type",
        "TypeName",
    ] {
        let raw = field(value, field_name);
        if raw.is_empty() {
            continue;
        }
        let path = raw.trim().replace('\\', "/").to_ascii_lowercase();
        return Some(if path.starts_with('/') {
            path
        } else {
            format!("/root/{path}")
        });
    }
    None
}

fn task_text(value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.starts_with("gAAAA") {
        "Task text unavailable in local log".into()
    } else {
        short(trimmed, 130)
    }
}

fn normalize_agent_status(value: &Value) -> Option<&'static str> {
    let raw = value.as_str().or_else(|| {
        if value.get("errored").is_some_and(|v| !v.is_null()) {
            Some("failed")
        } else if value.get("completed").is_some_and(|v| !v.is_null()) {
            Some("done")
        } else {
            value.get("status").and_then(Value::as_str)
        }
    })?;
    match raw.to_ascii_lowercase().as_str() {
        "idle" => Some("idle"),
        "working" | "running" | "active" => Some("working"),
        "waiting" | "pending" => Some("waiting"),
        "blocked" | "canceled" | "cancelled" | "interrupted" => Some("blocked"),
        "failed" | "error" | "errored" => Some("failed"),
        "done" | "complete" | "completed" | "finished" | "success" => Some("done"),
        _ => None,
    }
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

fn rfc3339_order_key(value: &str) -> Option<i128> {
    fn unsigned_digits(bytes: &[u8]) -> Option<i64> {
        if bytes.is_empty() || !bytes.iter().all(u8::is_ascii_digit) {
            return None;
        }
        std::str::from_utf8(bytes).ok()?.parse().ok()
    }
    let bytes = value.as_bytes();
    if bytes.len() < 20
        || bytes.get(4) != Some(&b'-')
        || bytes.get(7) != Some(&b'-')
        || !matches!(bytes.get(10), Some(b'T' | b't' | b' '))
        || bytes.get(13) != Some(&b':')
        || bytes.get(16) != Some(&b':')
    {
        return None;
    }
    let raw_year = unsigned_digits(&bytes[0..4])?;
    let month = unsigned_digits(&bytes[5..7])?;
    let day = unsigned_digits(&bytes[8..10])?;
    let hour = unsigned_digits(&bytes[11..13])?;
    let minute = unsigned_digits(&bytes[14..16])?;
    let second = unsigned_digits(&bytes[17..19])?;
    if !(1..=12).contains(&month)
        || day < 1
        || day > days_in_month(raw_year, month)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    let mut cursor = 19;
    let mut nanos = 0i128;
    if bytes.get(cursor) == Some(&b'.') {
        cursor += 1;
        let start = cursor;
        while bytes.get(cursor).is_some_and(u8::is_ascii_digit) {
            cursor += 1;
        }
        if cursor == start {
            return None;
        }
        let fraction = &value[start..cursor];
        let digits = &fraction[..fraction.len().min(9)];
        nanos = digits.parse::<i128>().ok()? * 10i128.pow((9 - digits.len()) as u32);
    }
    let offset_seconds = match bytes.get(cursor) {
        Some(b'Z' | b'z') if cursor + 1 == bytes.len() => 0i64,
        Some(sign @ (b'+' | b'-'))
            if cursor + 6 == bytes.len() && bytes.get(cursor + 3) == Some(&b':') =>
        {
            let hours = unsigned_digits(&bytes[cursor + 1..cursor + 3])?;
            let minutes = unsigned_digits(&bytes[cursor + 4..cursor + 6])?;
            if hours > 23 || minutes > 59 {
                return None;
            }
            let offset = hours * 3600 + minutes * 60;
            if *sign == b'-' {
                -offset
            } else {
                offset
            }
        }
        _ => return None,
    };
    let mut year = raw_year;
    year -= i64::from(month <= 2);
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let shifted_month = month + if month > 2 { -3 } else { 9 };
    let day_of_year = (153 * shifted_month + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days_since_epoch = era * 146_097 + day_of_era - 719_468;
    let seconds = days_since_epoch * 86_400 + hour * 3600 + minute * 60 + second - offset_seconds;
    Some(seconds as i128 * 1_000_000_000 + nanos)
}

fn source_time_is_older(candidate: &str, current: &str) -> bool {
    source_time_cmp(candidate, current).is_lt()
}

fn source_time_cmp(left: &str, right: &str) -> std::cmp::Ordering {
    match (rfc3339_order_key(left), rfc3339_order_key(right)) {
        (Some(left), Some(right)) => left.cmp(&right),
        _ => left.cmp(right),
    }
}

fn observe_activity(agent: &mut AgentState, at: &str) {
    if !at.is_empty()
        && (agent.updated_at.is_empty() || !source_time_is_older(at, &agent.updated_at))
    {
        agent.updated_at = at.into();
    }
}

fn status_evidence_time(agent: &AgentState) -> &str {
    if agent.status_observed_at.is_empty() {
        &agent.updated_at
    } else {
        &agent.status_observed_at
    }
}

/// Applies lifecycle evidence without allowing an older record encountered during
/// a rescan to replace a newer observation.
fn observe_status(agent: &mut AgentState, status: &str, at: &str, source: &str) -> bool {
    if at.is_empty()
        || (!agent.status_observed_at.is_empty()
            && source_time_is_older(at, &agent.status_observed_at))
    {
        return false;
    }
    agent.status = status.into();
    agent.status_observed_at = at.into();
    agent.status_source = source.into();
    observe_activity(agent, at);
    true
}

fn paths_to_scan(paths: Vec<PathBuf>, tracked: &HashMap<PathBuf, u64>) -> Vec<PathBuf> {
    let recent_start = paths.len().saturating_sub(80);
    paths
        .into_iter()
        .enumerate()
        .filter(|(index, path)| *index >= recent_start || tracked.contains_key(path))
        .map(|(_, path)| path)
        .collect()
}

/// Reads one complete newline-terminated line up to `max_bytes` without failing on
/// invalid UTF-8. Returns `Ok(None)` at EOF or if the trailing bytes lack `\n`
/// (a partial line still being written). Returns `Ok(Some((raw_bytes, lossy_text)))`.
fn read_complete_lossy_line<R: BufRead>(
    reader: &mut R,
    max_bytes: usize,
) -> io::Result<Option<(usize, String)>> {
    let limit = max_bytes.max(1);
    let mut kept = Vec::new();
    let mut total_consumed = 0usize;
    let mut saw_newline = false;

    loop {
        let available = match reader.fill_buf() {
            Ok(buf) => buf,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        if available.is_empty() {
            break;
        }
        let newline_pos = available.iter().position(|b| *b == b'\n');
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
            let take = slice.len().min(remaining);
            kept.extend_from_slice(&slice[..take]);
        }
        reader.consume(consume_len);
        total_consumed += consume_len;
        if newline_pos.is_some() {
            saw_newline = true;
            break;
        }
    }

    if !saw_newline {
        return Ok(None);
    }
    if kept.last() == Some(&b'\r') {
        kept.pop();
    }
    Ok(Some((
        total_consumed,
        String::from_utf8_lossy(&kept).into_owned(),
    )))
}

/// Produces a deterministic, non-sensitive identifier for one stored activity row.
/// The source log has no universal event id, so this lets rescans and app restarts
/// preserve history without adding the same metadata event again.
fn event_key(at: &str, thread: &str, role: &str, kind: &str, message: &str) -> String {
    let mut hash = 0xcbf29ce484222325u64;
    for byte in [at, thread, role, kind, message].join("\u{1f}").bytes() {
        hash ^= byte as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:016x}")
}

fn default_antigravity_brain_dirs() -> Vec<PathBuf> {
    if let Some(raw) = std::env::var_os("AGENT_CONTROL_ANTIGRAVITY_HOMES") {
        let mut dirs = Vec::new();
        for entry in std::env::split_paths(&raw) {
            if !entry.as_os_str().is_empty() {
                dirs.push(entry);
            }
        }
        if !dirs.is_empty() {
            return dirs;
        }
    }
    let Some(home) = dirs::home_dir() else {
        return Vec::new();
    };
    let gemini = home.join(".gemini");
    vec![
        gemini.join("antigravity").join("brain"),
        gemini.join("antigravity-cli").join("brain"),
        gemini.join("antigravity-ide").join("brain"),
    ]
}

fn init_sqlite_schema(db: &Connection) -> Result<(), String> {
    db.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA busy_timeout = 5000;",
    )
    .map_err(|e| e.to_string())?;
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS events (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            at TEXT NOT NULL,
            thread_id TEXT NOT NULL,
            role TEXT NOT NULL,
            kind TEXT NOT NULL,
            text TEXT NOT NULL,
            event_key TEXT,
            provider TEXT NOT NULL DEFAULT 'codex'
        );
        CREATE INDEX IF NOT EXISTS events_at ON events(at);",
    )
    .map_err(|e| e.to_string())?;
    let user_version: i64 = db
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap_or(0);
    if user_version < 2 {
        let _ = db.execute_batch("ALTER TABLE events ADD COLUMN event_key TEXT");
        db.execute_batch(
            "CREATE UNIQUE INDEX IF NOT EXISTS events_event_key ON events(event_key) WHERE event_key IS NOT NULL;",
        )
        .map_err(|e| e.to_string())?;
    }
    if user_version < 3 {
        let _ = db.execute_batch(
            "ALTER TABLE events ADD COLUMN provider TEXT NOT NULL DEFAULT 'codex'",
        );
        db.execute_batch(
            "CREATE UNIQUE INDEX IF NOT EXISTS events_event_key ON events(event_key) WHERE event_key IS NOT NULL;
             CREATE INDEX IF NOT EXISTS events_role_kind_id ON events(role, kind, id DESC);
             CREATE INDEX IF NOT EXISTS events_provider_id ON events(provider, id DESC);
             PRAGMA user_version = 3;",
        )
        .map_err(|e| e.to_string())?;
    }
    Ok(())
}

impl Monitor {
    fn new_lenient() -> Self {
        let codex_sessions = std::env::var_os("CODEX_HOME")
            .map(PathBuf::from)
            .or_else(|| dirs::home_dir().map(|p| p.join(".codex")))
            .unwrap_or_else(|| PathBuf::from(".codex"))
            .join("sessions");
        let app_dir = dirs::data_local_dir()
            .unwrap_or_else(std::env::temp_dir)
            .join("AgentControlCenter");
        let _ = fs::create_dir_all(&app_dir);
        let agy_dirs = default_antigravity_brain_dirs();
        let agy_events_file = Some(app_dir.join("antigravity-events.jsonl"));
        Self::open_with_sources(
            codex_sessions.clone(),
            agy_dirs.clone(),
            agy_events_file.clone(),
            app_dir.join("history.sqlite3"),
        )
        .unwrap_or_else(|_| {
            let db = Connection::open_in_memory().expect("in-memory SQLite unavailable");
            let _ = init_sqlite_schema(&db);
            Self::from_connection(codex_sessions, agy_dirs, agy_events_file, db)
        })
    }

    #[cfg(test)]
    fn open(source_dir: PathBuf, db_path: PathBuf) -> Result<Self, String> {
        Self::open_with_sources(source_dir, Vec::new(), None, db_path)
    }

    fn open_with_sources(
        source_dir: PathBuf,
        antigravity_dirs: Vec<PathBuf>,
        antigravity_events_file: Option<PathBuf>,
        db_path: PathBuf,
    ) -> Result<Self, String> {
        let db = Connection::open(db_path).map_err(|e| e.to_string())?;
        init_sqlite_schema(&db)?;
        Ok(Self::from_connection(
            source_dir,
            antigravity_dirs,
            antigravity_events_file,
            db,
        ))
    }

    fn from_connection(
        source_dir: PathBuf,
        antigravity_dirs: Vec<PathBuf>,
        antigravity_events_file: Option<PathBuf>,
        db: Connection,
    ) -> Self {
        let activity = db
            .prepare(
                "SELECT id, at, thread_id, role, kind, text, provider FROM (
                    SELECT id, at, thread_id, role, kind, text, provider
                    FROM events ORDER BY id DESC LIMIT 120
                 ) ORDER BY id ASC",
            )
            .and_then(|mut statement| {
                let rows = statement.query_map([], |row| {
                    Ok(Activity {
                        id: row.get(0)?,
                        at: row.get(1)?,
                        thread_id: row.get(2)?,
                        role: row.get(3)?,
                        kind: row.get(4)?,
                        text: row.get(5)?,
                        provider: row.get(6)?,
                    })
                })?;
                rows.collect::<Result<Vec<_>, _>>()
            })
            .unwrap_or_default();
        Self {
            files: HashMap::new(),
            ignored: HashSet::new(),
            agents: HashMap::new(),
            session_aliases: HashMap::new(),
            list_agent_calls: HashSet::new(),
            seen_token_records: HashSet::new(),
            agent_token_records: HashSet::new(),
            observed_input_tokens: 0,
            observed_output_tokens: 0,
            observed_tokens_by_provider: HashMap::new(),
            activity,
            db,
            source_dir,
            antigravity_dirs,
            antigravity_events_file,
            research_cache: Mutex::new(None),
        }
    }

    #[cfg(test)]
    fn record(&mut self, at: &str, thread: &str, role: &str, kind: &str, message: &str) {
        self.record_with_provider(at, thread, role, kind, message, "codex");
    }

    fn record_with_provider(
        &mut self,
        at: &str,
        thread: &str,
        role: &str,
        kind: &str,
        message: &str,
        provider: &str,
    ) {
        let msg = short(message, 180);
        if msg.is_empty() {
            return;
        }
        let key = event_key(at, thread, role, kind, &msg);
        let inserted = self.db.execute(
            "INSERT OR IGNORE INTO events(at,thread_id,role,kind,text,event_key,provider) VALUES (?1,?2,?3,?4,?5,?6,?7)",
            params![at, thread, role, kind, msg, key, provider],
        );
        if inserted.unwrap_or(0) == 0 {
            return;
        }
        let row_id = self.db.last_insert_rowid();
        self.activity.push(Activity {
            id: row_id,
            at: at.into(),
            thread_id: thread.into(),
            role: role.into(),
            kind: kind.into(),
            text: msg,
            provider: provider.into(),
        });
        if self.activity.len() > 120 {
            self.activity.drain(..self.activity.len() - 120);
        }
    }

    fn query_activity(&self, filter: ActivityFilter) -> Result<ActivityPage, String> {
        let permitted_roles = roles_for_team(&filter.team)?;
        let requested_role = filter
            .role
            .as_deref()
            .map(str::trim)
            .filter(|role| !role.is_empty());
        if let Some(role) = requested_role {
            if !permitted_roles.contains(&role) {
                return Err("The selected role does not belong to the selected team".into());
            }
        }
        let requested_provider = filter
            .provider
            .as_deref()
            .map(|provider| provider.trim().to_ascii_lowercase())
            .filter(|provider| !provider.is_empty() && provider != "all");
        if let Some(provider) = requested_provider.as_deref() {
            if !matches!(provider, "codex" | "antigravity") {
                return Err("Unsupported provider filter".into());
            }
        }
        let limit = filter.limit.unwrap_or(50).clamp(1, 100);
        let mut predicates = vec![format!(
            "role IN ({})",
            std::iter::repeat_n("?", permitted_roles.len())
                .collect::<Vec<_>>()
                .join(",")
        )];
        let mut values: Vec<SqlValue> = permitted_roles
            .into_iter()
            .map(|role| SqlValue::Text(role.into()))
            .collect();
        if let Some(role) = requested_role {
            predicates.push("role = ?".into());
            values.push(SqlValue::Text(role.into()));
        }
        if let Some(provider) = requested_provider {
            predicates.push("provider = ?".into());
            values.push(SqlValue::Text(provider));
        }
        if let Some(kind) = filter
            .kind
            .as_deref()
            .map(str::trim)
            .filter(|kind| !kind.is_empty())
        {
            predicates.push("kind = ?".into());
            values.push(SqlValue::Text(kind.into()));
        }
        if let Some(query) = filter.query.filter(|query| !query.is_empty()) {
            predicates.push("LOWER(text) LIKE LOWER(?) ESCAPE '\\'".into());
            values.push(SqlValue::Text(format!("%{}%", escape_like(&query))));
        }
        if let Some(before_id) = filter.before_id.filter(|id| *id > 0) {
            predicates.push("id < ?".into());
            values.push(SqlValue::Integer(before_id));
        }
        values.push(SqlValue::Integer(limit + 1));
        let sql = format!(
            "SELECT id, at, thread_id, role, kind, text, provider FROM events WHERE {} ORDER BY id DESC LIMIT ?",
            predicates.join(" AND ")
        );
        let mut statement = self.db.prepare(&sql).map_err(|e| e.to_string())?;
        let mut events = statement
            .query_map(params_from_iter(values.iter()), |row| {
                Ok(Activity {
                    id: row.get(0)?,
                    at: row.get(1)?,
                    thread_id: row.get(2)?,
                    role: row.get(3)?,
                    kind: row.get(4)?,
                    text: row.get(5)?,
                    provider: row.get(6)?,
                })
            })
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        let has_more = events.len() > limit as usize;
        events.truncate(limit as usize);
        for event in &mut events {
            event.thread_id = self.visible_thread_id(&event.thread_id);
        }
        Ok(ActivityPage { events, has_more })
    }

    /// Event rows retain their internal ingestion key for stable deduplication. Resolve
    /// it only when returning a response, so activity and workflow cards share the
    /// public session id without rewriting historical SQLite rows.
    fn visible_thread_id(&self, raw_thread_id: &str) -> String {
        self.agents
            .get(raw_thread_id)
            .or_else(|| {
                self.session_aliases
                    .get(raw_thread_id)
                    .and_then(|internal| self.agents.get(internal))
            })
            .map(|agent| agent.thread_id.clone())
            .filter(|thread_id| !thread_id.is_empty())
            .unwrap_or_else(|| raw_thread_id.into())
    }

    fn observe_delegation(
        &mut self,
        parent_id: &str,
        identity: &str,
        role: &str,
        at: &str,
        task: &str,
        detail: &str,
    ) {
        let Some(parent) = self.agents.get(parent_id) else {
            return;
        };
        let key = format!("{parent_id}::delegated::{identity}");
        let team = parent.team.clone();
        let workspace = parent.workspace.clone();
        let provider = if parent.provider.is_empty() {
            "codex".to_owned()
        } else {
            parent.provider.clone()
        };
        let child = self
            .agents
            .entry(key.clone())
            .or_insert_with(|| AgentState {
                team,
                role: role.into(),
                provider: provider.clone(),
                status: "waiting".into(),
                workspace,
                parent_id: parent_id.into(),
                ..Default::default()
            });
        child.parent_id = parent_id.into();
        if child.provider.is_empty() {
            child.provider = provider.clone();
        }
        // A dispatch confirms that a child was requested, but it does not prove the
        // child is still running. list_agents is the authoritative lifecycle source.
        let status_applied = observe_status(child, "waiting", at, "delegation");
        if status_applied && (child.started_at.is_empty() || detail.starts_with("Follow-up")) {
            child.started_at = at.into();
        }
        if status_applied {
            if !task.is_empty() {
                child.task = task_text(task);
            }
            child.detail = detail.into();
        }
        self.record_with_provider(
            at,
            &key,
            role,
            "delegation",
            "Delegated agent observed",
            &provider,
        );
    }

    fn observe_agent_statuses(&mut self, parent_id: &str, value: &Value, at: &str) {
        let Some(agents) = value.get("agents").and_then(Value::as_array) else {
            return;
        };
        for item in agents {
            let Some(identity) = delegated_identity(item) else {
                continue;
            };
            let status = item.get("agent_status").and_then(normalize_agent_status);
            let Some(status) = status else {
                continue;
            };
            let key = format!("{parent_id}::delegated::{identity}");
            let Some(child) = self.agents.get_mut(&key) else {
                continue;
            };
            if !observe_status(child, status, at, "list_agents") {
                continue;
            }
            child.detail = "Observed by list_agents".into();
            let role = child.role.clone();
            let provider = if child.provider.is_empty() {
                "codex".to_owned()
            } else {
                child.provider.clone()
            };
            self.record_with_provider(
                at,
                &key,
                &role,
                "status",
                &format!("Agent status: {status}"),
                &provider,
            );
        }
    }

    fn credit_tokens(&mut self, provider: &str, record_key: &str, agent_id: Option<&str>, role: &str, input: u64, output: u64) {
        if self.seen_token_records.insert(record_key.to_owned()) {
            self.observed_input_tokens = self.observed_input_tokens.saturating_add(input);
            self.observed_output_tokens = self.observed_output_tokens.saturating_add(output);
            let entry = self
                .observed_tokens_by_provider
                .entry(provider.to_owned())
                .or_default();
            entry.input = entry.input.saturating_add(input);
            entry.output = entry.output.saturating_add(output);
        }
        if let Some(id) = agent_id {
            let is_codex_root = provider == "codex" && matches!(role, "Planner" | "Research Lead");
            let agent_key = format!("{id}\u{1e}{record_key}");
            if !is_codex_root && self.agent_token_records.insert(agent_key) {
                if let Some(agent) = self.agents.get_mut(id) {
                    agent.input_tokens = agent.input_tokens.saturating_add(input);
                    agent.output_tokens = agent.output_tokens.saturating_add(output);
                    agent.tokens_observed = true;
                }
            }
        }
    }

    #[cfg(test)]
    fn ingest(&mut self, line: &str) {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            return;
        };
        self.ingest_codex_value(&v, "");
    }

    fn ingest_codex_value(&mut self, v: &Value, fallback_thread: &str) {
        let at = field(v, "timestamp").to_owned();
        let typ = field(v, "type");
        let p = &v["payload"];
        let monitor_thread = {
            let from_val = field(v, "_monitor_thread");
            if from_val.is_empty() {
                fallback_thread
            } else {
                from_val
            }
        };
        if typ == "session_meta" {
            let session_id = field(p, "id");
            let key = monitor_thread;
            if session_id.is_empty() && key.is_empty() {
                return;
            }
            let subagent = subagent_role(p);
            if !is_monitored_subagent(subagent) {
                return;
            }
            let workspace = field(p, "cwd");
            let team = if is_research_role(subagent) || is_research_workspace(workspace) {
                "research"
            } else {
                "software"
            };
            let role = if subagent.is_empty() && team == "research" {
                "Research Lead".into()
            } else {
                normalize_role(subagent)
            };
            // Rollout records often omit thread_id after session_meta. Use the file UUID
            // as the internal key so those later records update this same explicit role.
            let key = if key.is_empty() { session_id } else { key };
            if !session_id.is_empty() {
                self.session_aliases.insert(session_id.into(), key.into());
            }
            let a = self.agents.entry(key.to_owned()).or_default();
            a.provider = "codex".into();
            a.thread_id = if session_id.is_empty() {
                key
            } else {
                session_id
            }
            .into();
            a.team = team.into();
            a.role = role.clone();
            a.workspace = workspace.into();
            a.started_at = at.clone();
            if a.status.is_empty() {
                a.status = "idle".into();
                if !at.is_empty() {
                    observe_status(a, "idle", &at, "session");
                }
            } else {
                observe_activity(a, &at);
            }
            self.record_with_provider(&at, key, &role, "session", "Session discovered", "codex");
            return;
        }
        let thread = field(p, "thread_id");
        let id = if thread.is_empty() {
            field(p, "session_id")
        } else {
            thread
        };
        // Most rollout entries omit thread_id; the caller supplies a synthetic file context.
        let id = if id.is_empty() { monitor_thread } else { id };
        if id.is_empty() {
            return;
        }
        let id = self
            .session_aliases
            .get(id)
            .cloned()
            .unwrap_or_else(|| id.into());
        // A session meta record is required before an event is assigned to a role. Root
        // sessions intentionally become Planner / Research Lead; internal subagent roles
        // are filtered above, so guardian events never occupy the root card.
        let Some(role) = self.agents.get(&id).map(|a| a.role.clone()) else {
            return;
        };
        let Some(a) = self.agents.get_mut(&id) else {
            return;
        };
        if a.provider.is_empty() {
            a.provider = "codex".into();
        }
        observe_activity(a, &at);
        let mut event: Option<(&str, String)> = None;
        let mut delegated: Option<(String, Option<String>, String, String)> = None;
        let mut list_agent_call_id: Option<String> = None;
        let mut agent_status_output: Option<(String, Value)> = None;
        let mut token_record: Option<(String, u64, u64)> = None;
        match typ {
            "turn_context" => {
                let m = field(p, "model");
                // Parent rollouts multiplex child turns but do not identify the owner of
                // turn_context. Do not overwrite root Planner / Research Lead with a child model.
                if !matches!(a.role.as_str(), "Planner" | "Research Lead") && !m.is_empty() {
                    a.model = m.into();
                }
            }
            "token_usage_record" => {
                let u = &p["usage"];
                let response_id = field(p, "response_id");
                let record_key = if !response_id.is_empty() {
                    format!("response\u{1f}{response_id}")
                } else {
                    let session = field(p, "session_id");
                    let session = if session.is_empty() { &id } else { session };
                    format!(
                        "stream\u{1f}{session}\u{1f}{}\u{1f}{at}\u{1f}{}\u{1f}{}",
                        field(p, "turn_id"),
                        u["input_tokens"],
                        u["output_tokens"]
                    )
                };
                token_record = Some((
                    record_key,
                    u["input_tokens"].as_u64().unwrap_or(0),
                    u["output_tokens"].as_u64().unwrap_or(0),
                ));
            }
            "event_msg" => match field(p, "type") {
                "task_started" => {
                    if observe_status(a, "working", &at, "turn") {
                        a.started_at = at.clone();
                    }
                    event = Some(("turn", "Turn started".into()));
                }
                "task_complete" | "turn_complete" => {
                    observe_status(a, "done", &at, "turn");
                    event = Some(("turn", "Turn completed".into()));
                }
                "task_failed" => {
                    observe_status(a, "failed", &at, "turn");
                    event = Some(("error", "Turn failed".into()));
                }
                "turn_aborted" => {
                    observe_status(a, "blocked", &at, "turn");
                    event = Some(("turn", "Turn interrupted".into()));
                }
                "request_user_input" | "approval_requested" => {
                    observe_status(a, "blocked", &at, "approval");
                    event = Some(("approval", "Waiting for user action".into()));
                }
                "agent_message" => {
                    let msg = field(p, "message");
                    if !msg.is_empty() {
                        a.detail = short(msg, 100);
                        event = Some(("message", "Agent update".into()));
                    }
                }
                "user_message" => {
                    let msg = field(p, "message");
                    if !msg.is_empty() {
                        a.task = short(msg, 130);
                    }
                }
                "item_started" | "item_completed" => {
                    let item = &p["item"];
                    let kind = field(item, "type");
                    let normalized_kind = normalized_item_type(item);
                    if field(p, "type") == "item_started" {
                        observe_status(a, "working", &at, "turn");
                    }
                    if normalized_kind == "commandexecution" {
                        a.command = short(field(item, "command"), 100);
                        a.detail = a.command.clone();
                    }
                    if normalized_kind == "filechange" {
                        let path = field(item, "path");
                        let path = if path.is_empty() {
                            item["changes"]
                                .as_array()
                                .and_then(|x| x.first())
                                .map(|x| field(x, "path"))
                                .unwrap_or("")
                        } else {
                            path
                        };
                        a.current_file = short(path, 120);
                        a.detail = a.current_file.clone();
                    }
                    if normalized_kind == "agentmessage" {
                        a.detail = "Agent message".into();
                    }
                    if field(p, "type") == "item_started" && !kind.is_empty() {
                        event = Some(("item", format!("{} started", kind)));
                    }
                }
                "token_count" => {}
                _ => {}
            },
            "response_item" => match field(p, "type") {
                "message" if field(p, "role") == "user" => {
                    let t = text_content(&p["content"]);
                    if !t.is_empty() {
                        a.task = short(&t, 130);
                    }
                }
                "custom_tool_call" | "function_call" => {
                    let name = field(p, "name");
                    observe_status(a, "working", &at, "turn");
                    a.detail = short(name, 100);
                    if name == "spawn_agent" || name == "followup_task" {
                        if let Ok(args) = serde_json::from_str::<Value>(field(p, "arguments")) {
                            if let Some(identity) = delegated_identity(&args) {
                                let detail = if name == "followup_task" {
                                    "Follow-up dispatched · status unavailable"
                                } else {
                                    "Dispatched · status unavailable"
                                };
                                delegated = Some((
                                    identity,
                                    delegated_role(&args),
                                    field(&args, "message").into(),
                                    detail.into(),
                                ));
                            }
                        }
                    }
                    if name == "list_agents" {
                        let call_id = field(p, "call_id");
                        if !call_id.is_empty() {
                            list_agent_call_id = Some(call_id.into());
                        }
                    }
                    if name.contains("wait_agent") || name.contains("wait_threads") {
                        observe_status(a, "waiting", &at, "wait");
                    }
                    event = Some(("tool", format!("Tool: {}", name)));
                }
                "custom_tool_call_output" | "function_call_output" => {
                    if a.status == "waiting" {
                        observe_status(a, "working", &at, "wait");
                    }
                    let call_id = field(p, "call_id");
                    if !call_id.is_empty() {
                        if let Ok(output) = serde_json::from_str(field(p, "output")) {
                            agent_status_output = Some((call_id.into(), output));
                        }
                    }
                }
                _ => {}
            },
            _ => {}
        }
        if let Some((kind, message)) = event {
            self.record_with_provider(&at, &id, &role, kind, &message, "codex");
        }
        if let Some(call_id) = list_agent_call_id {
            self.list_agent_calls.insert(format!("{id}\u{1f}{call_id}"));
        }
        if let Some((identity, child_role, task, detail)) = delegated {
            let child_role = child_role.or_else(|| {
                self.agents
                    .get(&format!("{id}::delegated::{identity}"))
                    .map(|child| child.role.clone())
            });
            if let Some(child_role) = child_role {
                self.observe_delegation(&id, &identity, &child_role, &at, &task, &detail);
            }
        }
        if let Some((call_id, statuses)) = agent_status_output {
            if self
                .list_agent_calls
                .contains(&format!("{id}\u{1f}{call_id}"))
            {
                self.observe_agent_statuses(&id, &statuses, &at);
            }
        }
        if let Some((record_key, input, output)) = token_record {
            self.credit_tokens("codex", &record_key, Some(&id), &role, input, output);
        }
    }

    fn ingest_antigravity_value(&mut self, v: &Value, fallback_conv_id: &str) {
        let at = ["timestamp", "at", "created_at", "createdAt", "time"]
            .into_iter()
            .map(|k| field(v, k))
            .find(|s| !s.is_empty())
            .unwrap_or("")
            .to_owned();
        let conv_id = [
            field(v, "conversation_id"),
            field(v, "conversationId"),
            field(v, "session_id"),
            field(v, "thread_id"),
            field(&v["step_update"], "conversation_id"),
            field(&v["result"], "conversation_id"),
            field(&v["init"], "conversation_id"),
            fallback_conv_id,
        ]
        .into_iter()
        .find(|s| !s.is_empty())
        .unwrap_or("");
        if conv_id.is_empty() {
            return;
        }
        let internal_key = format!("agy::{conv_id}");
        let workspace = [
            field(&v["init"], "cwd"),
            field(v, "cwd"),
            field(v, "workspace"),
            field(&v["metadata"], "workspace"),
            v.get("workspacePaths")
                .and_then(Value::as_array)
                .and_then(|arr| arr.first())
                .and_then(Value::as_str)
                .unwrap_or(""),
            v.pointer("/init/workspacePaths/0")
                .and_then(Value::as_str)
                .unwrap_or(""),
        ]
        .into_iter()
        .find(|s| !s.is_empty())
        .unwrap_or("");
        let model = [
            field(&v["init"], "model"),
            field(&v["init"], "modelName"),
            field(v, "model"),
            field(v, "modelName"),
            field(&v["metadata"], "model"),
            field(&v["metadata"], "modelName"),
        ]
        .into_iter()
        .find(|s| !s.is_empty())
        .unwrap_or("");

        let existing_team = self
            .agents
            .get(&internal_key)
            .map(|a| a.team.clone())
            .filter(|t| !t.is_empty());
        let team = existing_team.unwrap_or_else(|| {
            if is_research_workspace(workspace) {
                "research".into()
            } else {
                "software".into()
            }
        });
        let root_role = if team == "research" {
            "Research Lead".to_owned()
        } else {
            "Planner".to_owned()
        };

        let is_new = !self.agents.contains_key(&internal_key);
        let agent = self
            .agents
            .entry(internal_key.clone())
            .or_insert_with(|| AgentState {
                team: team.clone(),
                role: root_role.clone(),
                provider: "antigravity".into(),
                thread_id: conv_id.into(),
                status: "idle".into(),
                started_at: at.clone(),
                workspace: workspace.into(),
                ..Default::default()
            });
        agent.provider = "antigravity".into();
        if agent.thread_id.is_empty() {
            agent.thread_id = conv_id.into();
        }
        if !workspace.is_empty() {
            agent.workspace = workspace.into();
            if is_research_workspace(workspace) {
                agent.team = "research".into();
                agent.role = "Research Lead".into();
            }
        }
        if !model.is_empty() {
            agent.model = model.into();
        }
        if is_new && !at.is_empty() {
            observe_status(agent, "idle", &at, "session");
        }
        observe_activity(agent, &at);
        let role = agent.role.clone();

        let mut events: Vec<(&str, String)> = Vec::new();
        let mut delegations: Vec<(String, String, String, String)> = Vec::new();
        let mut token_record: Option<(String, u64, u64)> = None;

        let ev = field(v, "event");
        let typ = field(v, "type");
        let msg_role = field(v, "role");

        if ev == "init" || typ == "init" || typ == "session_start" {
            if !at.is_empty() && agent.status.is_empty() {
                observe_status(agent, "idle", &at, "session");
            }
            events.push(("session", "Antigravity session discovered".into()));
        } else if ev == "step_update" || v.get("step_update").is_some() {
            let step = if v.get("step_update").is_some() {
                &v["step_update"]
            } else {
                v
            };
            let step_index = step
                .get("step_index")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let step_type = field(step, "step_type");
            let state = field(step, "state");
            let tool_info = &step["tool_info"];
            let tool_name = {
                let direct = field(step, "tool_name");
                if !direct.is_empty() {
                    direct
                } else {
                    field(tool_info, "name")
                }
            };
            let params = if tool_info.get("parameters").is_some() {
                &tool_info["parameters"]
            } else {
                &step["parameters"]
            };

            match state.to_ascii_uppercase().as_str() {
                "ACTIVE" | "RUNNING" | "WORKING" => {
                    observe_status(agent, "working", &at, "turn");
                }
                "WAITING" => {
                    observe_status(agent, "waiting", &at, "turn");
                }
                "ERROR" | "FAILED" => {
                    observe_status(agent, "failed", &at, "turn");
                }
                _ => {
                    if !tool_name.is_empty() || step_type == "tool" {
                        observe_status(agent, "working", &at, "turn");
                    }
                }
            }

            if let Some(sub_info) = step.get("subagent_info").filter(|s| s.is_object()) {
                if let Some(sub_role) = delegated_role(sub_info) {
                    let identity = delegated_identity(sub_info).unwrap_or_else(|| {
                        format!("/root/{}", sub_role.to_ascii_lowercase().replace(' ', "-"))
                    });
                    let prompt = [
                        field(sub_info, "prompt"),
                        field(sub_info, "task"),
                        field(sub_info, "description"),
                    ]
                    .into_iter()
                    .find(|s| !s.is_empty())
                    .unwrap_or("");
                    delegations.push((
                        identity,
                        sub_role,
                        prompt.to_owned(),
                        "Observed via Antigravity subagent".into(),
                    ));
                }
            }

            if !tool_name.is_empty() {
                extract_antigravity_tool_effect(
                    agent,
                    tool_name,
                    params,
                    &mut events,
                    &mut delegations,
                );
            } else if step_type == "user_input" || step_type == "user" {
                let text = [
                    field(step, "text"),
                    field(step, "content"),
                    field(&step["message"], "content"),
                ]
                .into_iter()
                .find(|s| !s.is_empty())
                .unwrap_or("");
                if !text.is_empty() {
                    agent.task = short(text, 130);
                    observe_status(agent, "working", &at, "turn");
                }
            } else {
                let text = [
                    field(step, "text_delta"),
                    field(step, "text"),
                    field(step, "message"),
                ]
                .into_iter()
                .find(|s| !s.is_empty())
                .unwrap_or("");
                if !text.is_empty() {
                    agent.detail = short(text, 100);
                }
            }

            if let Some((input, output)) = extract_usage_pair(&step["usage"]) {
                token_record = Some((
                    format!("agy\u{1f}{conv_id}\u{1f}step-{step_index}\u{1f}{at}\u{1f}{input}\u{1f}{output}"),
                    input,
                    output,
                ));
            }
        } else if ev == "result" || v.get("result").is_some() {
            let res = if v.get("result").is_some() {
                &v["result"]
            } else {
                v
            };
            let status_raw = field(res, "status");
            let mapped = match status_raw.to_ascii_uppercase().as_str() {
                "SUCCESS" | "COMPLETED" | "DONE" | "" => "done",
                "ERROR" | "FAILED" => "failed",
                "CANCELED" | "CANCELLED" | "INTERRUPTED" | "WAITING" => "blocked",
                _ => "done",
            };
            observe_status(agent, mapped, &at, "turn");
            let err = field(res, "error");
            if !err.is_empty() {
                agent.detail = short(err, 100);
                events.push(("error", format!("Antigravity turn failed: {}", short(err, 120))));
            } else {
                events.push(("turn", format!("Antigravity turn {mapped}")));
            }
            if let Some((input, output)) = extract_usage_pair(&res["usage"]) {
                // `result.usage` is cumulative for the conversation; credit only any positive delta
                // beyond tokens already credited by `step_update.usage` to avoid double-counting.
                let delta_in = input.saturating_sub(agent.input_tokens);
                let delta_out = output.saturating_sub(agent.output_tokens);
                if delta_in > 0 || delta_out > 0 {
                    token_record = Some((
                        format!("agy\u{1f}{conv_id}\u{1f}result\u{1f}{at}\u{1f}{input}\u{1f}{output}"),
                        delta_in,
                        delta_out,
                    ));
                }
            }
        } else if !msg_role.is_empty() {
            // Trajectory transcript format (`transcript.jsonl` from Antigravity App/IDE/CLI)
            match msg_role {
                "user" => {
                    let text = field(v, "content");
                    let text = if text.is_empty() {
                        text_content(&v["content"])
                    } else {
                        text.to_owned()
                    };
                    if !text.is_empty() {
                        agent.task = short(&text, 130);
                        observe_status(agent, "working", &at, "turn");
                    }
                }
                "assistant" | "model" => {
                    let tool_calls = v
                        .get("tool_calls")
                        .or_else(|| v.get("toolCalls"))
                        .and_then(Value::as_array);
                    if let Some(calls) = tool_calls {
                        if !calls.is_empty() {
                            observe_status(agent, "working", &at, "turn");
                        }
                        for call in calls {
                            let name = [
                                field(call, "name"),
                                field(&call["function"], "name"),
                            ]
                            .into_iter()
                            .find(|s| !s.is_empty())
                            .unwrap_or("");
                            if name.is_empty() {
                                continue;
                            }
                            let parsed_args: Value = call
                                .get("arguments")
                                .or_else(|| call.get("args"))
                                .or_else(|| call.pointer("/function/arguments"))
                                .map(|raw| {
                                    raw.as_str()
                                        .and_then(|s| serde_json::from_str::<Value>(s).ok())
                                        .unwrap_or_else(|| raw.clone())
                                })
                                .unwrap_or(Value::Null);
                            extract_antigravity_tool_effect(
                                agent,
                                name,
                                &parsed_args,
                                &mut events,
                                &mut delegations,
                            );
                        }
                    } else {
                        let finish = [field(v, "finish_reason"), field(v, "stop_reason")]
                            .into_iter()
                            .find(|s| !s.is_empty())
                            .unwrap_or("");
                        if matches!(finish, "end_turn" | "stop" | "STOP") {
                            observe_status(agent, "done", &at, "turn");
                        } else {
                            observe_status(agent, "working", &at, "turn");
                        }
                        let text = field(v, "content");
                        if !text.is_empty() {
                            agent.detail = short(text, 100);
                        }
                    }
                    if let Some((input, output)) = extract_usage_pair(&v["usage"]) {
                        token_record = Some((
                            format!("agy\u{1f}{conv_id}\u{1f}msg\u{1f}{at}\u{1f}{input}\u{1f}{output}"),
                            input,
                            output,
                        ));
                    }
                }
                _ => {}
            }
        }

        for (kind, message) in events {
            self.record_with_provider(&at, &internal_key, &role, kind, &message, "antigravity");
        }
        for (identity, child_role, task, detail) in delegations {
            self.observe_delegation(&internal_key, &identity, &child_role, &at, &task, &detail);
        }
        if let Some((record_key, input, output)) = token_record {
            self.credit_tokens(
                "antigravity",
                &record_key,
                Some(&internal_key),
                &role,
                input,
                output,
            );
        }
    }

    fn scan(&mut self) -> bool {
        let mut changed = false;
        let mut tx_open = false;

        let codex_paths = if self.source_dir.exists() {
            let mut paths: Vec<_> = WalkDir::new(&self.source_dir)
                .max_depth(4)
                .into_iter()
                .filter_map(Result::ok)
                .filter(|e| {
                    e.file_type().is_file() && e.path().extension().is_some_and(|x| x == "jsonl")
                })
                .map(|e| e.path().to_path_buf())
                .collect();
            paths.sort_by_key(|p| {
                fs::metadata(p)
                    .and_then(|m| m.modified())
                    .unwrap_or(UNIX_EPOCH)
            });
            paths_to_scan(paths, &self.files)
        } else {
            Vec::new()
        };

        for path in codex_paths {
            if self.ignored.contains(&path) {
                continue;
            }
            let Ok(mut f) = File::open(&path) else {
                continue;
            };
            let context = path
                .file_stem()
                .and_then(|x| x.to_str())
                .and_then(|stem| stem.get(stem.len().saturating_sub(36)..))
                .filter(|id| id.len() == 36)
                .unwrap_or("")
                .to_owned();
            let offset = *self.files.get(&path).unwrap_or(&0);
            let Ok(len) = f.metadata().map(|m| m.len()) else {
                continue;
            };
            if len < offset {
                self.files.insert(path.clone(), 0);
                self.agents.remove(&context);
                self.session_aliases.retain(|_, key| key != &context);
                let token_prefix = format!("{context}\u{1e}");
                self.agent_token_records
                    .retain(|key| !key.starts_with(&token_prefix));
                let list_calls_prefix = format!("{context}\u{1f}");
                self.list_agent_calls
                    .retain(|key| !key.starts_with(&list_calls_prefix));
                changed = true;
            }
            let pos = *self.files.get(&path).unwrap_or(&0);
            if pos == len {
                continue;
            }
            if f.seek(SeekFrom::Start(pos)).is_err() {
                continue;
            }
            let mut reader = BufReader::new(f);
            let mut position = pos;
            // Classify from the first record before processing any other events.
            if pos == 0 {
                if let Ok(Some((_, first))) =
                    read_complete_lossy_line(&mut reader, MAX_MONITOR_LINE_BYTES)
                {
                    if let Ok(meta) = serde_json::from_str::<Value>(&first) {
                        let sub = subagent_role(&meta["payload"]).to_ascii_lowercase();
                        if !is_monitored_subagent(&sub) {
                            self.ignored.insert(path);
                            continue;
                        }
                    }
                }
                let _ = reader.seek(SeekFrom::Start(0));
            }
            while let Ok(Some((bytes, line))) =
                read_complete_lossy_line(&mut reader, MAX_MONITOR_LINE_BYTES)
            {
                position += bytes as u64;
                changed = true;
                if !tx_open {
                    tx_open = self.db.execute_batch("BEGIN").is_ok();
                }
                if let Ok(v) = serde_json::from_str::<Value>(&line) {
                    self.ingest_codex_value(&v, &context);
                }
            }
            self.files.insert(path, position);
        }

        // Antigravity transcript.jsonl + optional antigravity-events.jsonl scanning.
        let mut agy_paths: Vec<PathBuf> = Vec::new();
        for dir in &self.antigravity_dirs {
            if !dir.exists() {
                continue;
            }
            for entry in WalkDir::new(dir)
                .max_depth(4)
                .into_iter()
                .filter_map(Result::ok)
                .filter(|e| {
                    e.file_type().is_file()
                        && e.file_name().to_str() == Some("transcript.jsonl")
                })
            {
                agy_paths.push(entry.path().to_path_buf());
            }
        }
        agy_paths.sort_by_key(|p| {
            fs::metadata(p)
                .and_then(|m| m.modified())
                .unwrap_or(UNIX_EPOCH)
        });
        let mut agy_scan_list = paths_to_scan(agy_paths, &self.files);
        if let Some(sink) = self.antigravity_events_file.as_ref() {
            if sink.is_file() {
                agy_scan_list.push(sink.clone());
            }
        }

        for path in agy_scan_list {
            let Ok(mut f) = File::open(&path) else {
                continue;
            };
            let conv_id = derive_antigravity_conversation_id(&path);
            let offset = *self.files.get(&path).unwrap_or(&0);
            let Ok(len) = f.metadata().map(|m| m.len()) else {
                continue;
            };
            if len < offset {
                self.files.insert(path.clone(), 0);
                let internal_key = format!("agy::{conv_id}");
                self.agents.remove(&internal_key);
                let token_prefix = format!("{internal_key}\u{1e}");
                self.agent_token_records
                    .retain(|key| !key.starts_with(&token_prefix));
                changed = true;
            }
            let pos = *self.files.get(&path).unwrap_or(&0);
            if pos == len {
                continue;
            }
            if f.seek(SeekFrom::Start(pos)).is_err() {
                continue;
            }
            let mut reader = BufReader::new(f);
            let mut position = pos;
            while let Ok(Some((bytes, line))) =
                read_complete_lossy_line(&mut reader, MAX_MONITOR_LINE_BYTES)
            {
                position += bytes as u64;
                changed = true;
                if !tx_open {
                    tx_open = self.db.execute_batch("BEGIN").is_ok();
                }
                if let Ok(v) = serde_json::from_str::<Value>(&line) {
                    self.ingest_antigravity_value(&v, &conv_id);
                }
            }
            self.files.insert(path, position);
        }

        if tx_open {
            let _ = self.db.execute_batch("COMMIT");
        }
        changed
    }

    fn snapshot(&self) -> Snapshot {
        let mut all_agents: Vec<_> = self.agents.values().cloned().collect();
        all_agents.sort_by(|a, b| source_time_cmp(&b.updated_at, &a.updated_at));
        let cards = build_role_cards(&all_agents);

        let codex_agents: Vec<_> = all_agents
            .iter()
            .filter(|a| a.provider.is_empty() || a.provider == "codex")
            .cloned()
            .collect();
        let agy_agents: Vec<_> = all_agents
            .iter()
            .filter(|a| a.provider == "antigravity")
            .cloned()
            .collect();
        let mut agents_by_provider = HashMap::new();
        agents_by_provider.insert("codex".into(), build_role_cards(&codex_agents));
        agents_by_provider.insert("antigravity".into(), build_role_cards(&agy_agents));

        let mut tokens_by_provider = HashMap::new();
        tokens_by_provider.insert(
            "codex".into(),
            self.observed_tokens_by_provider
                .get("codex")
                .cloned()
                .unwrap_or_default(),
        );
        tokens_by_provider.insert(
            "antigravity".into(),
            self.observed_tokens_by_provider
                .get("antigravity")
                .cloned()
                .unwrap_or_default(),
        );

        let total_input = self.observed_input_tokens;
        let total_output = self.observed_output_tokens;
        let research_root = std::env::var_os("AGENT_CONTROL_RESEARCH_WORKSPACE")
            .map(PathBuf::from)
            .or_else(|| {
                all_agents
                    .iter()
                    .find(|a| a.team == "research" && !a.workspace.is_empty())
                    .map(|a| PathBuf::from(&a.workspace))
            });
        let research = research_root
            .map(|root| self.cached_research_metrics(root))
            .unwrap_or_default();

        let codex_available = self.source_dir.is_dir();
        let agy_available = self.antigravity_dirs.iter().any(|d| d.is_dir())
            || self
                .antigravity_events_file
                .as_ref()
                .is_some_and(|p| p.is_file());
        let any_available = codex_available || agy_available;

        let providers = vec![
            ProviderStatus {
                provider: "codex".into(),
                label: "Codex".into(),
                connected: codex_available,
                source: if codex_available {
                    "Codex local session events (read only)".into()
                } else {
                    format!(
                        "Codex session directory is unavailable: {}",
                        runtime::display_clean_path(&self.source_dir)
                    )
                },
            },
            ProviderStatus {
                provider: "antigravity".into(),
                label: "Antigravity".into(),
                connected: agy_available,
                source: if agy_available {
                    "Antigravity local transcripts (read only)".into()
                } else {
                    "No Antigravity transcript directory detected under ~/.gemini".into()
                },
            },
        ];

        let source = match (codex_available, agy_available) {
            (true, true) => "Codex + Antigravity local session events (read only)".into(),
            (true, false) => "Codex local session events (read only)".into(),
            (false, true) => "Antigravity local transcripts (read only)".into(),
            (false, false) => format!(
                "No Codex ({}) or Antigravity session directories detected",
                runtime::display_clean_path(&self.source_dir)
            ),
        };

        Snapshot {
            connection: if any_available {
                "connected"
            } else {
                "disconnected"
            }
            .into(),
            source,
            providers,
            agents: cards,
            agents_by_provider,
            activity: self
                .activity
                .iter()
                .rev()
                .take(80)
                .cloned()
                .map(|mut event| {
                    event.thread_id = self.visible_thread_id(&event.thread_id);
                    event
                })
                .collect(),
            research,
            total_input,
            total_output,
            tokens_by_provider,
            updated_at: timestamp(),
        }
    }

    fn cached_research_metrics(&self, root: PathBuf) -> ResearchMetrics {
        let stamp = research_workspace_mtime_fingerprint(&root);
        if let Ok(cache) = self.research_cache.lock() {
            if let Some((cached_root, cached_stamp, metrics)) = cache.as_ref() {
                if cached_root == &root && *cached_stamp == stamp {
                    return metrics.clone();
                }
            }
        }
        let metrics = research_metrics(root.clone());
        if let Ok(mut cache) = self.research_cache.lock() {
            *cache = Some((root, stamp, metrics.clone()));
        }
        metrics
    }
}

fn build_role_cards(agents: &[AgentState]) -> Vec<AgentState> {
    let mut cards = Vec::new();
    for (team, role) in [
        ("software", "Planner"),
        ("software", "Coder"),
        ("software", "Mobile Dev"),
        ("software", "Tester"),
        ("software", "Reviewer"),
        ("research", "Research Lead"),
        ("research", "Literature Researcher"),
        ("research", "Data & Evidence"),
        ("research", "Methodology Scientist"),
        ("research", "Experiment Engineer"),
        ("research", "Paper Writer"),
        ("research", "Academic Reviewer"),
    ] {
        let role_agents: Vec<_> = agents
            .iter()
            .filter(|a| a.team == team && a.role == role)
            .collect();
        let newest = role_agents.iter().copied().max_by(|a, b| {
            source_time_cmp(status_evidence_time(a), status_evidence_time(b))
                .then_with(|| source_time_cmp(&a.updated_at, &b.updated_at))
                .then_with(|| (!a.thread_id.is_empty()).cmp(&(!b.thread_id.is_empty())))
        });
        let Some(newest) = newest else {
            cards.push(AgentState {
                team: team.into(),
                role: role.into(),
                status: "idle".into(),
                ..Default::default()
            });
            continue;
        };
        let cohort: Vec<_> = if newest.parent_id.is_empty() {
            vec![newest]
        } else {
            role_agents
                .iter()
                .copied()
                .filter(|a| a.parent_id == newest.parent_id)
                .collect()
        };
        let active_agents: Vec<_> = cohort
            .iter()
            .copied()
            .filter(|a| a.status == "working")
            .collect();
        let selection = if active_agents.is_empty() {
            &cohort
        } else {
            &active_agents
        };
        if let Some(a) = selection.iter().copied().max_by(|a, b| {
            source_time_cmp(status_evidence_time(a), status_evidence_time(b))
                .then_with(|| source_time_cmp(&a.updated_at, &b.updated_at))
                .then_with(|| (!a.thread_id.is_empty()).cmp(&(!b.thread_id.is_empty())))
        }) {
            let mut card = a.clone();
            let delegated: Vec<_> = cohort.iter().filter(|a| !a.parent_id.is_empty()).collect();
            if delegated.len() > 1 {
                let working = delegated.iter().filter(|a| a.status == "working").count();
                let summary = format!("{working} working / {} observed tasks", delegated.len());
                card.detail = if card.detail.is_empty() {
                    summary
                } else {
                    format!("{summary} · {}", card.detail)
                };
            }
            cards.push(card);
        }
    }
    cards
}

fn derive_antigravity_conversation_id(path: &Path) -> String {
    // Expected layout: .../<conversation_id>/.system_generated/logs/transcript.jsonl
    let mut current = path.parent();
    while let Some(dir) = current {
        if dir.file_name().and_then(|n| n.to_str()) == Some(".system_generated") {
            if let Some(conv) = dir
                .parent()
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str())
                .filter(|s| !s.is_empty())
            {
                return conv.to_owned();
            }
        }
        current = dir.parent();
    }
    path.file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("antigravity-session")
        .to_owned()
}

fn extract_usage_pair(usage: &Value) -> Option<(u64, u64)> {
    let obj = usage.as_object()?;
    let input = obj
        .get("input_tokens")
        .or_else(|| obj.get("prompt_tokens"))
        .or_else(|| obj.get("inputTokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let output = obj
        .get("output_tokens")
        .or_else(|| obj.get("completion_tokens"))
        .or_else(|| obj.get("outputTokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if input == 0 && output == 0 {
        None
    } else {
        Some((input, output))
    }
}

fn extract_antigravity_tool_effect(
    agent: &mut AgentState,
    tool_name: &str,
    params: &Value,
    events: &mut Vec<(&'static str, String)>,
    delegations: &mut Vec<(String, String, String, String)>,
) {
    let lower = tool_name.to_ascii_lowercase();
    if lower == "invoke_subagent" || lower == "spawn_agent" {
        let mut items: Vec<&Value> = Vec::new();
        if let Some(arr) = params
            .get("Subagents")
            .or_else(|| params.get("subagents"))
            .and_then(Value::as_array)
        {
            items.extend(arr.iter());
        } else if params.is_object() {
            items.push(params);
        }
        for sub in items {
            let Some(role) = delegated_role(sub) else {
                continue;
            };
            let identity = delegated_identity(sub)
                .unwrap_or_else(|| format!("/root/{}", role.to_ascii_lowercase().replace(' ', "-")));
            let prompt = [field(sub, "Prompt"), field(sub, "prompt"), field(sub, "message")]
                .into_iter()
                .find(|s| !s.is_empty())
                .unwrap_or("");
            delegations.push((
                identity,
                role,
                prompt.to_owned(),
                "Dispatched via Antigravity subagent".into(),
            ));
        }
        agent.detail = short(tool_name, 100);
        events.push(("tool", format!("Tool: {tool_name}")));
        return;
    }

    if matches!(
        lower.as_str(),
        "run_command" | "bash" | "shell" | "execute_command"
    ) {
        let cmd = [
            field(params, "CommandLine"),
            field(params, "command"),
            field(params, "cmd"),
        ]
        .into_iter()
        .find(|s| !s.is_empty())
        .unwrap_or("");
        if !cmd.is_empty() {
            agent.command = short(cmd, 100);
            agent.detail = agent.command.clone();
        } else {
            agent.detail = short(tool_name, 100);
        }
        events.push(("tool", format!("Tool: {tool_name}")));
        return;
    }

    if matches!(
        lower.as_str(),
        "replace_file_content"
            | "multi_replace_file_content"
            | "write_to_file"
            | "edit_file"
            | "view_file"
    ) {
        let path = [
            field(params, "TargetFile"),
            field(params, "AbsolutePath"),
            field(params, "path"),
            field(params, "file"),
        ]
        .into_iter()
        .find(|s| !s.is_empty())
        .unwrap_or("");
        if !path.is_empty() {
            agent.current_file = short(path, 120);
            agent.detail = agent.current_file.clone();
        } else {
            agent.detail = short(tool_name, 100);
        }
        events.push(("item", format!("{tool_name} started")));
        return;
    }

    agent.detail = short(tool_name, 100);
    events.push(("tool", format!("Tool: {tool_name}")));
}

fn research_workspace_mtime_fingerprint(root: &Path) -> u64 {
    let mut hash = 0xcbf29ce484222325u64;
    let mut mix = |path: &Path| {
        if let Ok(meta) = fs::metadata(path) {
            let secs = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_nanos() as u64)
                .unwrap_or(0);
            hash ^= secs ^ meta.len();
            hash = hash.wrapping_mul(0x100000001b3);
        }
    };
    mix(&root.join("literature/literature_matrix.csv"));
    mix(&root.join("data/provenance.md"));
    mix(&root.join("paper/review_status.md"));
    let cfg = root.join("experiments/configs");
    if cfg.exists() {
        for e in WalkDir::new(cfg)
            .max_depth(2)
            .into_iter()
            .filter_map(Result::ok)
            .filter(|e| e.file_type().is_file())
        {
            mix(e.path());
        }
    }
    let sections = root.join("paper/sections");
    if sections.exists() {
        for e in WalkDir::new(sections)
            .max_depth(1)
            .into_iter()
            .filter_map(Result::ok)
            .filter(|e| e.file_type().is_file() && e.path().extension().is_some_and(|x| x == "tex"))
        {
            mix(e.path());
        }
    }
    hash
}

fn parse_csv_line(line: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut current = String::new();
    let mut chars = line.chars().peekable();
    let mut in_quotes = false;
    while let Some(c) = chars.next() {
        if in_quotes {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    current.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                current.push(c);
            }
        } else {
            match c {
                '"' if current.trim().is_empty() => {
                    current.clear();
                    in_quotes = true;
                }
                ',' => {
                    fields.push(current.trim().to_owned());
                    current.clear();
                }
                _ => current.push(c),
            }
        }
    }
    fields.push(current.trim().to_owned());
    fields
}

fn research_metrics(root: PathBuf) -> ResearchMetrics {
    let mut m = ResearchMetrics {
        workspace: runtime::display_clean_path(&root),
        review_status: "NOT_REVIEWED".into(),
        ..Default::default()
    };
    if let Ok(s) = fs::read_to_string(root.join("literature/literature_matrix.csv")) {
        let mut lines = s.lines();
        let headers = parse_csv_line(lines.next().unwrap_or(""));
        let screen = headers
            .iter()
            .position(|x| x == "screening_status")
            .unwrap_or(12);
        let verify = headers
            .iter()
            .position(|x| x == "verification_status")
            .unwrap_or(13);
        for row in lines.map(parse_csv_line).filter(|r| {
            r.first()
                .is_some_and(|id| !id.is_empty() && id != "LIT-000")
        }) {
            m.papers_found += 1;
            let status = row
                .get(screen)
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_default();
            if status != "found" && !status.is_empty() {
                m.papers_screened += 1;
            }
            if status == "included" {
                m.papers_included += 1;
            }
            let v = row
                .get(verify)
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_default();
            if v.contains("broken") {
                m.citations_broken += 1;
            } else if v.contains("unverified") || v.contains("not_verified") {
                m.citations_unverified += 1;
            } else if v.contains("verified") {
                m.citations_verified += 1;
            } else {
                m.citations_unverified += 1;
            }
        }
    }
    if let Ok(s) = fs::read_to_string(root.join("data/provenance.md")) {
        m.datasets = s
            .lines()
            .filter(|x| x.contains("| DATA-") && !x.contains("DATA-000"))
            .count() as u64;
    }
    let cfg = root.join("experiments/configs");
    if cfg.exists() {
        m.experiments_complete = WalkDir::new(cfg)
            .max_depth(2)
            .into_iter()
            .filter_map(Result::ok)
            .filter(|e| e.file_type().is_file())
            .filter(|e| {
                fs::read_to_string(e.path()).is_ok_and(|s| s.contains("status = \"complete\""))
            })
            .count() as u64;
    }
    let sections = root.join("paper/sections");
    if sections.exists() {
        for e in WalkDir::new(sections)
            .max_depth(1)
            .into_iter()
            .filter_map(Result::ok)
            .filter(|e| e.file_type().is_file() && e.path().extension().is_some_and(|x| x == "tex"))
        {
            m.sections_total += 1;
            if fs::read_to_string(e.path()).is_ok_and(|s| {
                !s.contains("NEED_SOURCE:")
                    && !s.contains("NEED_EXPERIMENT:")
                    && !s.contains("SOURCE_NOT_VERIFIED")
            }) {
                m.sections_complete += 1;
            }
        }
    }
    if let Ok(s) = fs::read_to_string(root.join("paper/review_status.md")) {
        if let Some(x) = s.lines().find(|x| x.starts_with("- Status:")) {
            m.review_status = x.trim_start_matches("- Status:").trim().into();
        }
    }
    m
}

#[tauri::command]
fn get_snapshot(state: tauri::State<'_, Mutex<Monitor>>) -> Result<Snapshot, String> {
    let monitor = state.lock().map_err(|e| e.to_string())?;
    Ok(monitor.snapshot())
}

#[tauri::command]
fn query_activity(
    filter: ActivityFilter,
    state: tauri::State<'_, Mutex<Monitor>>,
) -> Result<ActivityPage, String> {
    state
        .lock()
        .map_err(|e| e.to_string())?
        .query_activity(filter)
}

fn parse_provider_opt(provider: Option<&str>) -> Result<runtime::ProviderKind, String> {
    match provider.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(runtime::ProviderKind::Codex),
        Some(raw) => runtime::ProviderKind::parse(raw)
            .ok_or_else(|| format!("Unsupported provider: {raw}")),
    }
}

#[tauri::command]
fn get_model_settings(
    provider: Option<String>,
    state: tauri::State<'_, Mutex<settings::SettingsService>>,
) -> Result<settings::ModelSettings, String> {
    let kind = parse_provider_opt(provider.as_deref())?;
    Ok(state
        .lock()
        .map_err(|e| e.to_string())?
        .get_for_provider(kind))
}

#[tauri::command]
fn save_agent_model(
    provider: Option<String>,
    role_key: String,
    model: String,
    effort: String,
    revision: String,
    state: tauri::State<'_, Mutex<settings::SettingsService>>,
) -> Result<settings::SaveModelResult, String> {
    let kind = parse_provider_opt(provider.as_deref())?;
    state
        .lock()
        .map_err(|e| e.to_string())?
        .save_for_provider(kind, &role_key, &model, &effort, &revision)
}

struct AutopilotRuntime {
    client: Mutex<Option<runtime::ManagedRuntime>>,
    control: Mutex<()>,
    stopping: AtomicBool,
    shutdown_ran: AtomicBool,
}

#[tauri::command]
fn get_autopilot_snapshot(
    state: tauri::State<'_, Mutex<autopilot::AutopilotController>>,
) -> Result<autopilot::AutopilotSnapshot, String> {
    Ok(state.lock().map_err(|e| e.to_string())?.snapshot())
}

#[tauri::command]
fn save_autopilot_plan(
    mut input: autopilot::AutopilotPlanInput,
    state: tauri::State<'_, Mutex<autopilot::AutopilotController>>,
    settings_state: tauri::State<'_, Mutex<settings::SettingsService>>,
    handle: tauri::AppHandle,
) -> Result<autopilot::AutopilotSnapshot, String> {
    // Resolve current role defaults for the plan's selected provider while still a draft.
    // Persisting them on each task freezes the exact reviewed model and effort.
    let current = settings_state
        .lock()
        .map_err(|e| e.to_string())?
        .get_for_provider(input.provider);
    for task in &mut input.tasks {
        if task.role == "human" {
            continue;
        }
        if let Some(role) = current.roles.iter().find(|role| role.key == task.role) {
            let model_inherited = task
                .model
                .as_deref()
                .is_none_or(|value| value.trim().is_empty());
            if model_inherited {
                task.model = Some(role.model.clone());
            }
            let effective_model = task.model.as_deref().map(str::trim).unwrap_or("");
            let catalog_model = current.models.iter().find(|m| m.id == effective_model);
            let supports_effort = catalog_model.map(|m| !m.efforts.is_empty()).unwrap_or(true);
            if task
                .effort
                .as_deref()
                .is_none_or(|value| value.trim().is_empty())
            {
                if !supports_effort {
                    task.effort = Some(String::new());
                } else if model_inherited || effective_model == role.model {
                    task.effort = Some(role.effort.clone());
                } else if let Some(model_opt) = catalog_model {
                    task.effort = Some(model_opt.default_effort.clone());
                }
            } else if !supports_effort {
                task.effort = Some(String::new());
            }
        }
    }
    let snapshot = state.lock().map_err(|e| e.to_string())?.save_plan(input)?;
    let _ = handle.emit("autopilot-update", snapshot.clone());
    Ok(snapshot)
}

#[tauri::command]
fn approve_autopilot_plan(
    plan_id: String,
    revision: u64,
    state: tauri::State<'_, Mutex<autopilot::AutopilotController>>,
    handle: tauri::AppHandle,
) -> Result<autopilot::AutopilotSnapshot, String> {
    let snapshot = state
        .lock()
        .map_err(|e| e.to_string())?
        .approve_plan(&plan_id, revision)?;
    let _ = handle.emit("autopilot-update", snapshot.clone());
    Ok(snapshot)
}

#[tauri::command]
fn start_autopilot(
    plan_id: String,
    revision: u64,
    state: tauri::State<'_, Mutex<autopilot::AutopilotController>>,
    handle: tauri::AppHandle,
) -> Result<autopilot::AutopilotSnapshot, String> {
    let snapshot = state
        .lock()
        .map_err(|e| e.to_string())?
        .start(&plan_id, revision)?;
    let _ = handle.emit("autopilot-update", snapshot.clone());
    Ok(snapshot)
}

#[tauri::command]
fn pause_autopilot(
    plan_id: String,
    state: tauri::State<'_, Mutex<autopilot::AutopilotController>>,
    handle: tauri::AppHandle,
) -> Result<autopilot::AutopilotSnapshot, String> {
    let snapshot = state.lock().map_err(|e| e.to_string())?.pause(&plan_id)?;
    let _ = handle.emit("autopilot-update", snapshot.clone());
    Ok(snapshot)
}

#[tauri::command]
fn resume_autopilot(
    plan_id: String,
    state: tauri::State<'_, Mutex<autopilot::AutopilotController>>,
    handle: tauri::AppHandle,
) -> Result<autopilot::AutopilotSnapshot, String> {
    let snapshot = state.lock().map_err(|e| e.to_string())?.resume(&plan_id)?;
    let _ = handle.emit("autopilot-update", snapshot.clone());
    Ok(snapshot)
}

#[tauri::command]
async fn cancel_autopilot(
    plan_id: String,
    handle: tauri::AppHandle,
) -> Result<autopilot::AutopilotSnapshot, String> {
    tauri::async_runtime::spawn_blocking(move || cancel_autopilot_blocking(&plan_id, &handle))
        .await
        .map_err(|e| format!("Cancel task panicked: {e}"))?
}

fn cancel_autopilot_blocking(
    plan_id: &str,
    handle: &tauri::AppHandle,
) -> Result<autopilot::AutopilotSnapshot, String> {
    let runtime = handle
        .try_state::<AutopilotRuntime>()
        .ok_or("Autopilot runtime unavailable")?;
    let state = handle
        .try_state::<Mutex<autopilot::AutopilotController>>()
        .ok_or("Autopilot controller unavailable")?;
    let _control = runtime.control.lock().map_err(|e| e.to_string())?;
    let active = {
        let mut controller = state.lock().map_err(|e| e.to_string())?;
        controller.begin_cancel(plan_id)?
    };
    let client = runtime.client.lock().map_err(|e| e.to_string())?.clone();
    let mut force_shutdown = false;
    for original in active {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut identity = original.clone();
        let mut dispatch_aborted = false;
        while identity.turn_id.is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
            let (current, still_running) = {
                let controller = state.lock().map_err(|e| e.to_string())?;
                let current = controller.identity_for(&identity.task_id);
                let still_running = controller
                    .task_status_bound(&identity)
                    .map(|status| status == "running")
                    .unwrap_or(false);
                (current, still_running)
            };
            if !still_running {
                dispatch_aborted = true;
                break;
            }
            let Some(current) = current else { break };
            if current.plan_id != identity.plan_id || current.revision != identity.revision {
                dispatch_aborted = true;
                break;
            }
            identity = current;
        }
        if dispatch_aborted {
            continue;
        }
        if identity.turn_id.is_empty() {
            force_shutdown = true;
            continue;
        }
        let Some(client) = client.as_ref() else {
            force_shutdown = true;
            continue;
        };
        if client
            .interrupt(&identity.thread_id, &identity.turn_id)
            .is_err()
        {
            force_shutdown = true;
            continue;
        }
        let mut terminal = false;
        while Instant::now() < deadline {
            match client.turn_progress(&identity.turn_id) {
                Ok(progress) if progress.terminal => {
                    terminal = true;
                    break;
                }
                Ok(_) => std::thread::sleep(Duration::from_millis(50)),
                Err(_) => {
                    force_shutdown = true;
                    break;
                }
            }
        }
        if !terminal {
            force_shutdown = true;
        }
    }
    if force_shutdown {
        let removed = runtime
            .client
            .lock()
            .map_err(|e| e.to_string())?
            .take()
            .or(client);
        if let Some(client) = removed {
            let provider = client.provider();
            client.shutdown();
            if let Ok(mut controller) = state.lock() {
                controller.set_provider_status(
                    provider,
                    false,
                    format!(
                        "{} runtime was stopped because turn cancellation could not be confirmed",
                        provider.display_name()
                    ),
                );
            }
        }
    }
    let snapshot = state
        .lock()
        .map_err(|e| e.to_string())?
        .finish_cancel(plan_id)?;
    let _ = handle.emit("autopilot-update", snapshot.clone());
    Ok(snapshot)
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
fn respond_autopilot_gate(
    plan_id: String,
    task_id: String,
    response: String,
    approve: bool,
    retry: bool,
    state: tauri::State<'_, Mutex<autopilot::AutopilotController>>,
    runtime: tauri::State<'_, AutopilotRuntime>,
    handle: tauri::AppHandle,
) -> Result<autopilot::AutopilotSnapshot, String> {
    let _control = runtime.control.lock().map_err(|e| e.to_string())?;
    let snapshot = state
        .lock()
        .map_err(|e| e.to_string())?
        .respond_gate(&plan_id, &task_id, &response, approve, retry)?;
    let _ = handle.emit("autopilot-update", snapshot.clone());
    Ok(snapshot)
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
async fn respond_autopilot_request(
    plan_id: String,
    plan_revision: u64,
    task_id: String,
    request_id: Value,
    thread_id: String,
    turn_id: String,
    decision: String,
    input: Option<Value>,
    handle: tauri::AppHandle,
) -> Result<autopilot::AutopilotSnapshot, String> {
    tauri::async_runtime::spawn_blocking(move || {
        respond_autopilot_request_blocking(
            &plan_id,
            plan_revision,
            &task_id,
            &request_id,
            &thread_id,
            &turn_id,
            &decision,
            input,
            &handle,
        )
    })
    .await
    .map_err(|e| format!("Request response task panicked: {e}"))?
}

#[allow(clippy::too_many_arguments)]
fn respond_autopilot_request_blocking(
    plan_id: &str,
    plan_revision: u64,
    task_id: &str,
    request_id: &Value,
    thread_id: &str,
    turn_id: &str,
    decision: &str,
    input: Option<Value>,
    handle: &tauri::AppHandle,
) -> Result<autopilot::AutopilotSnapshot, String> {
    let runtime = handle
        .try_state::<AutopilotRuntime>()
        .ok_or("Autopilot runtime unavailable")?;
    let state = handle
        .try_state::<Mutex<autopilot::AutopilotController>>()
        .ok_or("Autopilot controller unavailable")?;
    let _control = runtime.control.lock().map_err(|e| e.to_string())?;
    let (identity, request) = {
        let controller = state.lock().map_err(|e| e.to_string())?;
        controller.pending_request_exact(
            plan_id,
            plan_revision,
            task_id,
            request_id,
            thread_id,
            turn_id,
        )?
    };
    let human_decision = match decision {
        "accept" => app_server::HumanDecision::Accept,
        "decline" => app_server::HumanDecision::Decline,
        "cancel" => app_server::HumanDecision::Cancel,
        "submit" => app_server::HumanDecision::Submit {
            value: input.ok_or("Submit requires input")?,
        },
        _ => return Err("Unsupported human decision".into()),
    };
    let client = runtime
        .client
        .lock()
        .map_err(|e| e.to_string())?
        .clone()
        .ok_or("Active runtime is unavailable")?;
    client.respond_to_human_request(&request, human_decision)?;
    let resolved = {
        let mut controller = state.lock().map_err(|e| e.to_string())?;
        match controller.pending_request_exact(
            plan_id,
            plan_revision,
            task_id,
            request_id,
            thread_id,
            turn_id,
        ) {
            Ok(_) => controller.resolve_pending_request_bound(&identity, &request.request_id),
            Err(error) => Err(error),
        }
    };
    if let Err(error) = resolved {
        let provider = client.provider();
        if let Ok(mut slot) = runtime.client.lock() {
            *slot = None;
        }
        client.shutdown();
        if let Ok(mut controller) = state.lock() {
            controller.set_provider_status(
                provider,
                false,
                format!(
                    "{} runtime was stopped after a human-response identity race",
                    provider.display_name()
                ),
            );
        }
        return Err(error);
    }
    let snapshot = {
        let controller = state.lock().map_err(|e| e.to_string())?;
        controller.snapshot()
    };
    let _ = handle.emit("autopilot-update", snapshot.clone());
    Ok(snapshot)
}

fn wait_for_human_gate_resolution(
    handle: &tauri::AppHandle,
    client: &runtime::ManagedRuntime,
    identity: &autopilot::TaskRunIdentity,
) -> bool {
    loop {
        if handle
            .try_state::<AutopilotRuntime>()
            .is_some_and(|runtime| runtime.stopping.load(Ordering::SeqCst))
        {
            return false;
        }
        if !client.is_alive() {
            if let Some(runtime) = handle.try_state::<AutopilotRuntime>() {
                let stale = runtime.client.lock().ok().and_then(|mut slot| slot.take());
                if let Some(stale) = stale {
                    stale.shutdown();
                }
            }
            if let Some(state) = handle.try_state::<Mutex<autopilot::AutopilotController>>() {
                if let Ok(mut controller) = state.lock() {
                    let msg = format!(
                        "{} runtime exited while waiting for human input",
                        client.provider().display_name()
                    );
                    let _ = controller.fail_dispatch_bound(identity, &msg);
                    controller.set_provider_status(client.provider(), false, msg);
                    let _ = handle.emit("autopilot-update", controller.snapshot());
                }
            }
            return false;
        }
        let status = handle
            .try_state::<Mutex<autopilot::AutopilotController>>()
            .and_then(|state| {
                state
                    .lock()
                    .ok()
                    .and_then(|controller| controller.task_status_bound(identity).ok())
            });
        match status.as_deref() {
            Some("needsInput") => std::thread::sleep(Duration::from_millis(100)),
            Some("running") => return true,
            _ => return false,
        }
    }
}

fn wait_for_managed_turn(
    handle: tauri::AppHandle,
    client: runtime::ManagedRuntime,
    identity: autopilot::TaskRunIdentity,
) {
    let provider = client.provider();
    loop {
        let stopping = handle
            .try_state::<AutopilotRuntime>()
            .is_some_and(|runtime| runtime.stopping.load(Ordering::SeqCst));
        if stopping {
            return;
        }
        let progress = match client.turn_progress(&identity.turn_id) {
            Ok(progress) => progress,
            Err(error) => {
                if let Some(state) = handle.try_state::<Mutex<autopilot::AutopilotController>>() {
                    if let Ok(mut controller) = state.lock() {
                        if controller.is_task_running_bound(&identity) {
                            let _ = controller.fail_dispatch_bound(&identity, &error);
                            controller.set_provider_status(provider, false, error);
                            let _ = handle.emit("autopilot-update", controller.snapshot());
                        }
                    }
                }
                return;
            }
        };
        let events = client.drain_events();
        let mut should_stop = false;
        let mut remaining = Duration::from_secs(1);
        let mut wait_for_human = false;
        if let Some(state) = handle.try_state::<Mutex<autopilot::AutopilotController>>() {
            if let Ok(mut controller) = state.lock() {
                if !controller.is_task_running_bound(&identity) {
                    should_stop = true;
                }
                if !should_stop {
                    let had_events = !events.is_empty();
                    if had_events {
                        let _ = controller.record_transport_events_bound(&identity, events);
                    }
                    if controller
                        .update_turn_usage_bound(
                            &identity,
                            progress.input_tokens,
                            progress.output_tokens,
                        )
                        .unwrap_or(true)
                    {
                        let _ = controller.fail_dispatch_bound(
                            &identity,
                            "Token or runtime limit reached during this turn",
                        );
                        should_stop = true;
                    }
                    remaining = controller.remaining_runtime();
                    if !should_stop && remaining.is_zero() {
                        let _ = controller.fail_dispatch_bound(
                            &identity,
                            "Runtime limit reached during this turn",
                        );
                        should_stop = true;
                    }
                    if !should_stop && !progress.human_requests.is_empty() {
                        let _ = controller
                            .set_human_requests_bound(&identity, progress.human_requests.clone());
                        let _ = handle.emit("autopilot-update", controller.snapshot());
                        wait_for_human = true;
                    } else if had_events || should_stop {
                        let _ = handle.emit("autopilot-update", controller.snapshot());
                    }
                }
            }
        }
        if wait_for_human {
            if !wait_for_human_gate_resolution(&handle, &client, &identity) {
                return;
            }
            continue;
        }
        if should_stop {
            if client
                .interrupt(&identity.thread_id, &identity.turn_id)
                .is_err()
            {
                if let Some(runtime) = handle.try_state::<AutopilotRuntime>() {
                    if let Ok(mut stored) = runtime.client.lock() {
                        *stored = None;
                    }
                }
                client.shutdown();
                if let Some(state) = handle.try_state::<Mutex<autopilot::AutopilotController>>() {
                    if let Ok(mut controller) = state.lock() {
                        controller.set_provider_status(
                            provider,
                            false,
                            format!(
                                "{} runtime was stopped because the active turn could not be interrupted",
                                provider.display_name()
                            ),
                        );
                        let _ = handle.emit("autopilot-update", controller.snapshot());
                    }
                }
            }
            return;
        }
        let result = client.wait_turn(&identity.turn_id, remaining.min(Duration::from_secs(1)));
        match result {
            Ok(result) if result.status == "needs_input" => {
                if let Some(state) = handle.try_state::<Mutex<autopilot::AutopilotController>>() {
                    if let Ok(mut controller) = state.lock() {
                        let _ =
                            controller.set_human_requests_bound(&identity, result.human_requests);
                        let _ = handle.emit("autopilot-update", controller.snapshot());
                    }
                }
                if !wait_for_human_gate_resolution(&handle, &client, &identity) {
                    return;
                }
                continue;
            }
            Ok(result) => {
                if let Some(state) = handle.try_state::<Mutex<autopilot::AutopilotController>>() {
                    if let Ok(mut controller) = state.lock() {
                        if controller.is_task_running_bound(&identity) {
                            if let Err(error) = controller.complete_turn_bound(
                                &identity,
                                &result.status,
                                result.structured_output.as_ref(),
                                result.input_tokens,
                                result.output_tokens,
                                result.error.as_deref(),
                            ) {
                                let _ = controller.fail_dispatch_bound(&identity, &error);
                            }
                            let _ = handle.emit("autopilot-update", controller.snapshot());
                        }
                    }
                }
                return;
            }
            Err(error) if error.starts_with("Timed out waiting for") => continue,
            Err(error) => {
                if let Some(state) = handle.try_state::<Mutex<autopilot::AutopilotController>>() {
                    if let Ok(mut controller) = state.lock() {
                        if controller.is_task_running_bound(&identity) {
                            let _ = controller.fail_dispatch_bound(&identity, &error);
                            controller.set_provider_status(provider, false, error);
                            let _ = handle.emit("autopilot-update", controller.snapshot());
                        }
                    }
                }
                return;
            }
        }
    }
}

fn probe_and_publish_providers(handle: &tauri::AppHandle) {
    let alive_provider = handle.try_state::<AutopilotRuntime>().and_then(|rt| {
        rt.client
            .lock()
            .ok()
            .and_then(|slot| slot.as_ref().filter(|c| c.is_alive()).map(|c| c.provider()))
    });

    let codex_status = if alive_provider == Some(runtime::ProviderKind::Codex) {
        None
    } else {
        Some(app_server::probe_binary_available())
    };
    let agy_status = if alive_provider == Some(runtime::ProviderKind::Antigravity) {
        None
    } else {
        Some(antigravity_cli::probe_binary_available())
    };

    if let Some(state) = handle.try_state::<Mutex<autopilot::AutopilotController>>() {
        if let Ok(mut controller) = state.lock() {
            let mut changed = false;
            if let Some(status) = codex_status {
                changed |= controller.set_provider_status(
                    runtime::ProviderKind::Codex,
                    status.available,
                    status.message,
                );
            }
            if let Some(status) = agy_status {
                changed |= controller.set_provider_status(
                    runtime::ProviderKind::Antigravity,
                    status.available,
                    status.message,
                );
            }
            if changed {
                let _ = handle.emit("autopilot-update", controller.snapshot());
            }
        }
    }
}

fn ensure_runtime_for_provider(
    handle: &tauri::AppHandle,
    provider: runtime::ProviderKind,
) -> Result<runtime::ManagedRuntime, String> {
    if let Some(rt) = handle.try_state::<AutopilotRuntime>() {
        if let Ok(slot) = rt.client.lock() {
            if let Some(existing) = slot.as_ref() {
                if existing.provider() == provider && existing.is_alive() {
                    return Ok(existing.clone());
                }
            }
        }
        // Replace dead or different-provider client cleanly outside the mutex.
        let stale = rt.client.lock().ok().and_then(|mut slot| slot.take());
        if let Some(stale) = stale {
            stale.shutdown();
        }
    }

    let (client, ready_message) = match provider {
        runtime::ProviderKind::Codex => {
            let codex_binary = app_server::discover_codex_binary()?;
            let app_client =
                app_server::AppServerClient::spawn(codex_binary, Duration::from_secs(20))?;
            let capability = match app_client.capability_probe() {
                Ok(cap) => cap,
                Err(error) => {
                    app_client.shutdown();
                    return Err(error);
                }
            };
            (
                runtime::ManagedRuntime::Codex(app_client),
                format!(
                    "Codex App Server ready ({} models)",
                    capability.models.len()
                ),
            )
        }
        runtime::ProviderKind::Antigravity => {
            let agy_client = antigravity_cli::AntigravityCliClient::new()?;
            (
                runtime::ManagedRuntime::Antigravity(agy_client),
                "Antigravity CLI (agy) ready".into(),
            )
        }
    };

    if let Some(rt) = handle.try_state::<AutopilotRuntime>() {
        if let Ok(mut slot) = rt.client.lock() {
            *slot = Some(client.clone());
        }
    }
    if let Some(state) = handle.try_state::<Mutex<autopilot::AutopilotController>>() {
        if let Ok(mut controller) = state.lock() {
            controller.set_provider_status(provider, true, ready_message);
            let _ = handle.emit("autopilot-update", controller.snapshot());
        }
    }
    Ok(client)
}

fn run_autopilot_worker(handle: tauri::AppHandle) {
    probe_and_publish_providers(&handle);
    let mut last_probe = Instant::now();
    let mut backoff_secs = 1u64;

    loop {
        if handle
            .try_state::<AutopilotRuntime>()
            .is_some_and(|runtime| runtime.stopping.load(Ordering::SeqCst))
        {
            break;
        }
        let task = handle
            .try_state::<Mutex<autopilot::AutopilotController>>()
            .and_then(|state| {
                state
                    .lock()
                    .ok()
                    .and_then(|controller| controller.next_ready_task())
            });
        let Some(task) = task else {
            if let Some(state) = handle.try_state::<Mutex<autopilot::AutopilotController>>() {
                if let Ok(mut controller) = state.lock() {
                    if controller.activate_human_gate().unwrap_or(false) {
                        let _ = handle.emit("autopilot-update", controller.snapshot());
                    }
                }
            }
            if last_probe.elapsed() >= Duration::from_secs(5) {
                probe_and_publish_providers(&handle);
                last_probe = Instant::now();
            }
            std::thread::sleep(Duration::from_millis(300));
            continue;
        };

        let provider = handle
            .try_state::<Mutex<autopilot::AutopilotController>>()
            .and_then(|state| state.lock().ok().map(|c| c.active_provider()))
            .unwrap_or(runtime::ProviderKind::Codex);

        let client = match ensure_runtime_for_provider(&handle, provider) {
            Ok(client) => {
                backoff_secs = 1;
                client
            }
            Err(error) => {
                if let Some(state) = handle.try_state::<Mutex<autopilot::AutopilotController>>() {
                    if let Ok(mut controller) = state.lock() {
                        controller.set_provider_status(provider, false, error);
                        let _ = handle.emit("autopilot-update", controller.snapshot());
                    }
                }
                std::thread::sleep(Duration::from_secs(backoff_secs));
                backoff_secs = match backoff_secs {
                    1 => 2,
                    _ => 5,
                };
                continue;
            }
        };

        let (workspace, prompt, reserved) = match handle
            .try_state::<Mutex<autopilot::AutopilotController>>()
            .and_then(|state| {
                state.lock().ok().and_then(|mut controller| {
                    let workspace = controller.snapshot().plan.map(|plan| plan.workspace)?;
                    let prompt = controller.plan_prompt(&task).ok()?;
                    let identity = controller.reserve_task_bound(&task.id).ok()?;
                    Some((workspace, prompt, identity))
                })
            }) {
            Some(value) => value,
            None => {
                std::thread::sleep(Duration::from_millis(300));
                continue;
            }
        };

        let dispatched = client
            .start_thread(app_server::ThreadStartParams {
                cwd: workspace,
                model: task.model.clone(),
                effort: task.effort.clone(),
                role: task.role.clone(),
            })
            .and_then(|thread| {
                client.start_turn(app_server::TurnStartParams {
                    thread_id: thread.thread_id,
                    prompt,
                    output_schema: autopilot::outcome_schema(),
                })
            });
        let turn = match dispatched {
            Ok(turn) => turn,
            Err(error) => {
                if let Some(state) = handle.try_state::<Mutex<autopilot::AutopilotController>>() {
                    if let Ok(mut controller) = state.lock() {
                        let _ = controller.fail_dispatch_bound(&reserved, &error);
                        let _ = handle.emit("autopilot-update", controller.snapshot());
                    }
                }
                continue;
            }
        };

        let (attached, handed_to_cancel) = handle
            .try_state::<Mutex<autopilot::AutopilotController>>()
            .and_then(|state| {
                state.lock().ok().map(|mut controller| {
                    match controller.attach_turn_bound(&reserved, &turn.thread_id, &turn.turn_id) {
                        Ok(identity) => (Some(identity), false),
                        Err(_) => {
                            // If a concurrent cancel_autopilot started while dispatch was in-flight,
                            // publish the turn_id so cancel_autopilot performs the single interrupt.
                            let handed = controller.attach_turn_for_cancel(
                                &reserved,
                                &turn.thread_id,
                                &turn.turn_id,
                            );
                            (None, handed)
                        }
                    }
                })
            })
            .unwrap_or((None, false));
        let Some(attached) = attached else {
            if !handed_to_cancel && client.interrupt(&turn.thread_id, &turn.turn_id).is_err() {
                if let Some(rt) = handle.try_state::<AutopilotRuntime>() {
                    if let Ok(mut slot) = rt.client.lock() {
                        *slot = None;
                    }
                }
                client.shutdown();
                if let Some(state) = handle.try_state::<Mutex<autopilot::AutopilotController>>() {
                    if let Ok(mut controller) = state.lock() {
                        controller.set_provider_status(
                            provider,
                            false,
                            format!(
                                "{} runtime was stopped after an untracked dispatch could not be interrupted",
                                provider.display_name()
                            ),
                        );
                        let _ = handle.emit("autopilot-update", controller.snapshot());
                    }
                }
            }
            continue;
        };
        if let Some(state) = handle.try_state::<Mutex<autopilot::AutopilotController>>() {
            if let Ok(controller) = state.lock() {
                let _ = handle.emit("autopilot-update", controller.snapshot());
            }
        }
        wait_for_managed_turn(handle.clone(), client, attached);
    }

    if let Some(rt) = handle.try_state::<AutopilotRuntime>() {
        let client = rt.client.lock().ok().and_then(|mut slot| slot.take());
        if let Some(client) = client {
            client.shutdown();
        }
    }
}

pub fn run() {
    let monitor = Monitor::new_lenient();
    let model_settings = settings::SettingsService::new_lenient();
    let autopilot = autopilot::AutopilotController::new_default_lenient();
    tauri::Builder::default()
        .manage(Mutex::new(monitor))
        .manage(Mutex::new(model_settings))
        .manage(Mutex::new(autopilot))
        .manage(AutopilotRuntime {
            client: Mutex::new(None),
            control: Mutex::new(()),
            stopping: AtomicBool::new(false),
            shutdown_ran: AtomicBool::new(false),
        })
        .invoke_handler(tauri::generate_handler![
            get_snapshot,
            query_activity,
            get_model_settings,
            save_agent_model,
            get_autopilot_snapshot,
            save_autopilot_plan,
            approve_autopilot_plan,
            start_autopilot,
            pause_autopilot,
            resume_autopilot,
            cancel_autopilot,
            respond_autopilot_gate,
            respond_autopilot_request
        ])
        .setup(|app| {
            let handle = app.handle().clone();
            std::thread::spawn(move || {
                let mut first = true;
                let mut last_emit = Instant::now();
                loop {
                    if let Some(state) = handle.try_state::<Mutex<Monitor>>() {
                        if let Ok(mut m) = state.lock() {
                            let changed = m.scan();
                            if first || changed || last_emit.elapsed() >= Duration::from_secs(10) {
                                let _ = handle.emit("monitor-update", m.snapshot());
                                first = false;
                                last_emit = Instant::now();
                            }
                        }
                    }
                    std::thread::sleep(Duration::from_secs(2));
                }
            });
            let autopilot_handle = app.handle().clone();
            std::thread::spawn(move || run_autopilot_worker(autopilot_handle));
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("Tauri application failed")
        .run(|handle, event| {
            if matches!(
                event,
                tauri::RunEvent::ExitRequested { .. } | tauri::RunEvent::Exit
            ) {
                if let Some(runtime) = handle.try_state::<AutopilotRuntime>() {
                    if runtime.shutdown_ran.swap(true, Ordering::SeqCst) {
                        return;
                    }
                    runtime.stopping.store(true, Ordering::SeqCst);
                    let client = runtime.client.lock().ok().and_then(|mut slot| slot.take());
                    if let Some(client) = client {
                        client.shutdown();
                    }
                }
                if let Some(state) = handle.try_state::<Mutex<autopilot::AutopilotController>>() {
                    if let Ok(mut controller) = state.lock() {
                        let _ = controller.interrupt_for_shutdown();
                    }
                }
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn activity_monitor() -> Monitor {
        let db = Connection::open_in_memory().unwrap();
        init_sqlite_schema(&db).unwrap();
        Monitor::from_connection(PathBuf::new(), Vec::new(), None, db)
    }

    #[test]
    fn activity_query_is_team_scoped_paginated_and_escapes_literal_search() {
        let mut monitor = activity_monitor();
        monitor.record(
            "2026-10-07T00:00:00Z",
            "software-1",
            "Coder",
            "command",
            "100% ready",
        );
        monitor.record(
            "2026-10-07T00:00:01Z",
            "research-1",
            "Paper Writer",
            "command",
            "100% research",
        );
        monitor.record(
            "2026-10-07T00:00:02Z",
            "software-2",
            "Tester",
            "test",
            "100x ready",
        );
        monitor.record(
            "2026-10-07T00:00:03Z",
            "software-3",
            "Coder",
            "command",
            "compile complete",
        );

        let first = monitor
            .query_activity(ActivityFilter {
                team: "software".into(),
                role: None,
                kind: None,
                query: None,
                provider: None,
                before_id: None,
                limit: Some(2),
            })
            .unwrap();
        assert_eq!(
            first
                .events
                .iter()
                .map(|event| event.id)
                .collect::<Vec<_>>(),
            vec![4, 3]
        );
        assert!(first.has_more);
        assert_eq!(first.events[0].thread_id, "software-3");

        let second = monitor
            .query_activity(ActivityFilter {
                team: "software".into(),
                role: None,
                kind: None,
                query: None,
                provider: None,
                before_id: Some(3),
                limit: Some(2),
            })
            .unwrap();
        assert_eq!(
            second
                .events
                .iter()
                .map(|event| event.id)
                .collect::<Vec<_>>(),
            vec![1]
        );
        assert!(!second.has_more);

        let literal = monitor
            .query_activity(ActivityFilter {
                team: "software".into(),
                role: Some("Coder".into()),
                kind: Some("command".into()),
                query: Some("100%".into()),
                provider: None,
                before_id: None,
                limit: None,
            })
            .unwrap();
        assert_eq!(literal.events.len(), 1);
        assert_eq!(literal.events[0].text, "100% ready");
        assert!(monitor
            .query_activity(ActivityFilter {
                team: "software".into(),
                role: Some("Paper Writer".into()),
                kind: None,
                query: None,
                provider: None,
                before_id: None,
                limit: None
            })
            .is_err());
    }

    #[test]
    fn activity_visible_thread_matches_workflow_card_for_rollout_file_context() {
        let mut monitor = activity_monitor();
        monitor.ingest(
            &json!({
                "type":"session_meta", "timestamp":"2026-10-07T00:00:00Z",
                "_monitor_thread":"rollout-file-id",
                "payload":{"id":"actual-session-id", "cwd":"C:/project", "agent_role":"coder"}
            })
            .to_string(),
        );
        monitor.ingest(
            &json!({
                "type":"event_msg", "timestamp":"2026-10-07T00:00:01Z",
                "_monitor_thread":"rollout-file-id", "payload":{"type":"task_started"}
            })
            .to_string(),
        );

        let snapshot = monitor.snapshot();
        let card = snapshot
            .agents
            .into_iter()
            .find(|agent| agent.role == "Coder")
            .unwrap();
        assert_eq!(card.thread_id, "actual-session-id");
        assert!(!snapshot.activity.is_empty());
        assert!(snapshot
            .activity
            .iter()
            .all(|event| event.thread_id == "actual-session-id"));
        let page = monitor
            .query_activity(ActivityFilter {
                team: "software".into(),
                role: Some("Coder".into()),
                kind: None,
                query: None,
                provider: None,
                before_id: None,
                limit: None,
            })
            .unwrap();
        assert!(!page.events.is_empty());
        assert!(page
            .events
            .iter()
            .all(|event| event.thread_id == "actual-session-id"));
    }
    #[test]
    fn roles_accept_current_and_legacy_metadata() {
        for role in [
            "planner",
            "coder",
            "mobile-dev",
            "tester",
            "reviewer",
            "academic_reviewer",
        ] {
            for meta in [
                json!({"agent_role":role}),
                json!({"source":{"subagent":{"thread_spawn":{"agent_role":role}}}}),
                json!({"source":{"subagent":{"other":role}}}),
            ] {
                assert_eq!(subagent_role(&meta), role);
                assert!(is_monitored_subagent(subagent_role(&meta)));
            }
        }
        assert_eq!(normalize_role("mobile-dev"), "Mobile Dev");
        assert_eq!(normalize_role("mobile_dev"), "Mobile Dev");
        assert_eq!(normalize_role("academic_reviewer"), "Academic Reviewer");
        assert_eq!(
            delegated_role(&json!({"task_name":"tester","agent_type":"coder"})),
            Some("Coder".into())
        );
        assert!(!is_monitored_subagent(subagent_role(
            &json!({"source":{"subagent":{"other":"guardian"}}})
        )));
        assert!(!is_monitored_subagent(subagent_role(
            &json!({"source":{"subagent":{"thread_spawn":{}}}})
        )));
        assert_eq!(subagent_role(&json!({"source":"cli"})), "");
        assert!(is_monitored_subagent(""));
    }
    #[test]
    fn mobile_events_reach_software_card_without_changing_research_roster() {
        let mut m = activity_monitor();
        m.ingest(&json!({"type":"session_meta","timestamp":"2026-09-24T00:00:00Z","payload":{"id":"mobile-test","cwd":"C:/mobile","agent_role":"mobile-dev","source":{"subagent":{"thread_spawn":{"agent_role":"mobile-dev"}}}}}).to_string());
        for (typ, payload) in [
            ("turn_context", json!({"model":"gpt-6-sol"})),
            ("event_msg", json!({"type":"task_started"})),
            (
                "event_msg",
                json!({"type":"user_message","message":"Fix Flutter navigation"}),
            ),
            (
                "token_usage_record",
                json!({"usage":{"input_tokens":12,"output_tokens":7}}),
            ),
        ] {
            m.ingest(&json!({"type":typ,"timestamp":"2026-09-24T00:01:00Z","_monitor_thread":"mobile-test","payload":payload}).to_string());
        }
        let snap = m.snapshot();
        assert_eq!(
            snap.agents.iter().filter(|a| a.team == "software").count(),
            5
        );
        assert_eq!(
            snap.agents.iter().filter(|a| a.team == "research").count(),
            7
        );
        let a = snap.agents.iter().find(|a| a.role == "Mobile Dev").unwrap();
        assert_eq!(
            (&*a.model, &*a.status, &*a.task),
            ("gpt-6-sol", "working", "Fix Flutter navigation")
        );
        assert_eq!((a.input_tokens, a.output_tokens), (12, 7));
        assert_eq!(a.started_at, "2026-09-24T00:01:00Z");
    }
    #[test]
    fn pascal_case_item_events_update_mobile_command_and_file() {
        let mut m = activity_monitor();
        m.ingest(&json!({"type":"session_meta","timestamp":"2026-09-24T00:00:00Z","payload":{"id":"mobile-events","cwd":"C:/mobile","agent_role":"mobile-dev"}}).to_string());
        for item in [
            json!({"type":"CommandExecution","command":"flutter test test/navigation_test.dart"}),
            json!({"type":"FileChange","changes":[{"path":"lib/navigation/router.dart"}]}),
        ] {
            m.ingest(&json!({"type":"event_msg","timestamp":"2026-09-24T00:01:00Z","_monitor_thread":"mobile-events","payload":{"type":"item_started","item":item}}).to_string());
        }
        let a = m
            .snapshot()
            .agents
            .into_iter()
            .find(|a| a.role == "Mobile Dev")
            .unwrap();
        assert_eq!(a.command, "flutter test test/navigation_test.dart");
        assert_eq!(a.current_file, "lib/navigation/router.dart");
        assert_eq!(a.detail, "lib/navigation/router.dart");
    }

    #[test]
    fn root_sessions_are_planner_and_guardian_sessions_are_ignored() {
        let mut m = activity_monitor();
        m.ingest(&json!({"type":"session_meta","timestamp":"2026-09-30T00:00:00Z","_monitor_thread":"root-file","payload":{"id":"root-session","cwd":"C:/project","source":"cli"}}).to_string());
        m.ingest(&json!({"type":"turn_context","timestamp":"2026-09-30T00:00:00Z","_monitor_thread":"root-file","payload":{"model":"child-model"}}).to_string());
        m.ingest(&json!({"type":"token_usage_record","timestamp":"2026-09-30T00:00:00Z","_monitor_thread":"root-file","payload":{"usage":{"input_tokens":20,"output_tokens":5}}}).to_string());
        m.ingest(&json!({"type":"session_meta","timestamp":"2026-09-30T00:00:01Z","_monitor_thread":"guardian-file","payload":{"id":"guardian-session","cwd":"C:/project","source":{"subagent":{"other":"guardian"}}}}).to_string());
        assert_eq!(m.agents.len(), 1);
        let planner = m.agents.get("root-file").unwrap();
        assert_eq!(planner.role, "Planner");
        assert_eq!(
            (
                &*planner.model,
                planner.input_tokens,
                planner.tokens_observed
            ),
            ("", 0, false)
        );
        let snapshot = m.snapshot();
        assert_eq!((snapshot.total_input, snapshot.total_output), (20, 5));
    }

    #[test]
    fn session_aliases_and_event_keys_keep_token_state_and_history_correct() {
        let mut m = activity_monitor();
        m.ingest(&json!({"type":"session_meta","timestamp":"2026-09-30T00:00:00Z","_monitor_thread":"rollout-file-id","payload":{"id":"actual-session-id","cwd":"C:/project","agent_role":"coder"}}).to_string());
        m.ingest(&json!({"type":"token_usage_record","timestamp":"2026-09-30T00:00:01Z","_monitor_thread":"rollout-file-id","payload":{"thread_id":"actual-session-id","usage":{"input_tokens":12,"output_tokens":7}}}).to_string());
        let coder = m.agents.get("rollout-file-id").unwrap();
        assert_eq!((coder.input_tokens, coder.output_tokens), (12, 7));
        m.record(
            "2026-09-30T00:00:02Z",
            "actual-session-id",
            "Coder",
            "turn",
            "Turn started",
        );
        m.record(
            "2026-09-30T00:00:02Z",
            "actual-session-id",
            "Coder",
            "turn",
            "Turn started",
        );
        assert_eq!(
            m.activity
                .iter()
                .filter(|x| x.text == "Turn started")
                .count(),
            1
        );
    }

    #[test]
    fn truncated_rollout_resets_session_before_replay() {
        let root = std::env::temp_dir().join(format!(
            "agent-control-center-test-{}-{}",
            std::process::id(),
            timestamp()
        ));
        fs::create_dir_all(&root).unwrap();
        let session = "11111111-1111-1111-1111-111111111111";
        let path = root.join(format!("rollout-{session}.jsonl"));
        let meta = json!({"type":"session_meta","timestamp":"2026-09-30T00:00:00Z","payload":{"id":"actual-session","cwd":"C:/project","agent_role":"coder"}});
        let tokens = json!({"type":"token_usage_record","timestamp":"2026-09-30T00:00:01Z","payload":{"usage":{"input_tokens":10,"output_tokens":4}}});
        let extra = json!({"type":"event_msg","timestamp":"2026-09-30T00:00:02Z","payload":{"type":"task_started"}});
        fs::write(&path, format!("{meta}\n{tokens}\n{extra}\n")).unwrap();
        let mut m = activity_monitor();
        m.source_dir = root.clone();
        m.scan();
        m.list_agent_calls
            .insert(format!("{session}\u{1f}stale-list-call"));
        fs::write(&path, format!("{meta}\n{tokens}\n")).unwrap();
        m.scan();
        let agent = m.agents.get(session).unwrap();
        assert_eq!((agent.input_tokens, agent.output_tokens), (10, 4));
        assert!(m.list_agent_calls.is_empty());
        m.agents.insert(
            format!("{session}::delegated::/root/coder"),
            AgentState {
                team: "software".into(),
                role: "Coder".into(),
                parent_id: session.into(),
                status: "waiting".into(),
                ..Default::default()
            },
        );
        m.ingest(&json!({
            "type":"response_item", "timestamp":"2026-09-30T00:00:03Z", "_monitor_thread":session,
            "payload":{"type":"function_call_output", "call_id":"stale-list-call", "output":"{\"agents\":[{\"agent_name\":\"/root/coder\",\"agent_status\":\"done\"}]}"}
        }).to_string());
        assert_eq!(
            m.agents
                .get(&format!("{session}::delegated::/root/coder"))
                .unwrap()
                .status,
            "waiting"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reopening_sqlite_rehydrates_recent_activity_without_replay_duplicates() {
        let root = std::env::temp_dir().join(format!(
            "agent-control-center-history-{}-{}",
            std::process::id(),
            timestamp()
        ));
        fs::create_dir_all(&root).unwrap();
        let db_path = root.join("history.sqlite3");
        {
            let mut first = Monitor::open(root.join("sessions"), db_path.clone()).unwrap();
            first.record(
                "2026-09-30T00:00:00Z",
                "thread-1",
                "Coder",
                "turn",
                "Turn started",
            );
            assert_eq!(first.activity.len(), 1);
        }
        let mut reopened = Monitor::open(root.join("sessions"), db_path).unwrap();
        assert_eq!(reopened.activity.len(), 1);
        assert_eq!(reopened.activity[0].text, "Turn started");
        reopened.record(
            "2026-09-30T00:00:00Z",
            "thread-1",
            "Coder",
            "turn",
            "Turn started",
        );
        assert_eq!(reopened.activity.len(), 1);
        drop(reopened);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn tracked_rollout_is_not_lost_when_more_than_eighty_newer_files_exist() {
        let paths: Vec<PathBuf> = (0..81)
            .map(|index| PathBuf::from(format!("rollout-{index:03}.jsonl")))
            .collect();
        let tracked = HashMap::from([(paths[0].clone(), 42)]);
        let selected = paths_to_scan(paths, &tracked);
        assert_eq!(selected.len(), 81);
        assert!(selected
            .iter()
            .any(|path| path == &PathBuf::from("rollout-000.jsonl")));
    }

    #[test]
    fn structured_spawn_agent_call_creates_a_real_delegated_role_state() {
        let mut m = activity_monitor();
        m.ingest(&json!({"type":"session_meta","timestamp":"2026-09-30T00:00:00Z","_monitor_thread":"planner-file","payload":{"id":"planner-session","cwd":"C:/project","source":"cli"}}).to_string());
        m.ingest(&json!({
            "type":"response_item", "timestamp":"2026-09-30T00:00:01Z", "_monitor_thread":"planner-file",
            "payload":{"type":"function_call","name":"spawn_agent","arguments":"{\"task_name\":\"/root/model_backend\",\"agent_type\":\"coder\",\"message\":\"gAAAAEncryptedLocalBlob\"}"}
        }).to_string());
        let coder = m
            .agents
            .get("planner-file::delegated::/root/model_backend")
            .unwrap();
        assert_eq!(
            (&*coder.role, &*coder.status, &*coder.task),
            ("Coder", "waiting", "Task text unavailable in local log")
        );
        assert_eq!(
            (&*coder.status_observed_at, &*coder.status_source),
            ("2026-09-30T00:00:01Z", "delegation")
        );
        assert_eq!(coder.workspace, "C:/project");
        m.ingest(&json!({
            "type":"response_item", "timestamp":"2026-09-30T00:00:02Z", "_monitor_thread":"planner-file",
            "payload":{"type":"function_call_output","call_id":"unrelated","output":"{\"agents\":[{\"agent_name\":\"/root/model_backend\",\"agent_status\":{\"completed\":\"completed\"}}]}"}
        }).to_string());
        assert_eq!(
            m.agents
                .get("planner-file::delegated::/root/model_backend")
                .unwrap()
                .status,
            "waiting"
        );
        m.ingest(&json!({
            "type":"response_item", "timestamp":"2026-09-30T00:00:03Z", "_monitor_thread":"planner-file",
            "payload":{"type":"function_call","name":"list_agents","call_id":"agents-1","arguments":"{}"}
        }).to_string());
        m.ingest(&json!({
            "type":"response_item", "timestamp":"2026-09-30T00:00:04Z", "_monitor_thread":"planner-file",
            "payload":{"type":"function_call_output","call_id":"agents-1","output":"{\"agents\":[{\"agent_name\":\"/root/model_backend\",\"agent_status\":{\"completed\":\"completed\"}}]}"}
        }).to_string());
        assert_eq!(
            m.agents
                .get("planner-file::delegated::/root/model_backend")
                .unwrap()
                .status,
            "done"
        );
        assert_eq!(
            m.agents
                .get("planner-file::delegated::/root/model_backend")
                .unwrap()
                .status_source,
            "list_agents"
        );
        m.ingest(&json!({
            "type":"response_item", "timestamp":"2026-09-30T00:00:05Z", "_monitor_thread":"planner-file",
            "payload":{"type":"function_call","name":"followup_task","arguments":"{\"target\":\"/root/model_backend\",\"message\":\"retry\"}"}
        }).to_string());
        let coder = m
            .agents
            .get("planner-file::delegated::/root/model_backend")
            .unwrap();
        assert_eq!(
            (&*coder.status, &*coder.started_at),
            ("waiting", "2026-09-30T00:00:05Z")
        );
    }

    #[test]
    fn older_lifecycle_observation_cannot_replace_newer_completion() {
        let mut agent = AgentState::default();
        assert!(observe_status(
            &mut agent,
            "done",
            "2026-10-01T00:02:00Z",
            "list_agents"
        ));
        assert!(!observe_status(
            &mut agent,
            "working",
            "2026-10-01T00:01:00Z",
            "turn"
        ));
        assert_eq!(
            (
                &*agent.status,
                &*agent.status_observed_at,
                &*agent.status_source
            ),
            ("done", "2026-10-01T00:02:00Z", "list_agents")
        );
    }

    #[test]
    fn lifecycle_ordering_compares_rfc3339_offsets_as_instants() {
        let mut agent = AgentState::default();
        assert!(observe_status(
            &mut agent,
            "done",
            "2026-10-01T00:30:00Z",
            "turn"
        ));
        assert!(!observe_status(
            &mut agent,
            "working",
            "2026-10-01T01:00:00+02:00",
            "list_agents"
        ));
        assert_eq!(agent.status, "done");
    }

    #[test]
    fn ordinary_activity_does_not_refresh_lifecycle_evidence() {
        let mut agent = AgentState::default();
        assert!(observe_status(
            &mut agent,
            "working",
            "2026-10-01T00:01:00Z",
            "turn"
        ));
        observe_activity(&mut agent, "2026-10-01T00:03:00Z");
        assert_eq!(agent.updated_at, "2026-10-01T00:03:00Z");
        assert_eq!(agent.status_observed_at, "2026-10-01T00:01:00Z");
    }

    #[test]
    fn status_without_a_source_timestamp_is_not_treated_as_fresh_evidence() {
        let mut agent = AgentState {
            status: "idle".into(),
            ..Default::default()
        };
        assert!(!observe_status(&mut agent, "working", "", "turn"));
        assert_eq!(agent.status, "idle");
        assert!(agent.status_observed_at.is_empty());
        assert!(agent.status_source.is_empty());
    }

    #[test]
    fn placeholder_card_has_no_fabricated_status_evidence() {
        let m = activity_monitor();
        let coder = m
            .snapshot()
            .agents
            .into_iter()
            .find(|a| a.role == "Coder")
            .unwrap();
        assert_eq!(coder.status, "idle");
        assert!(coder.status_observed_at.is_empty());
        assert!(coder.status_source.is_empty());
    }

    #[test]
    fn newer_delegated_state_replaces_an_old_explicit_role_session() {
        let mut m = activity_monitor();
        m.agents.insert(
            "explicit".into(),
            AgentState {
                team: "software".into(),
                role: "Coder".into(),
                thread_id: "coder-session".into(),
                updated_at: "2026-09-30T00:00:00Z".into(),
                status: "done".into(),
                ..Default::default()
            },
        );
        m.agents.insert(
            "fallback".into(),
            AgentState {
                team: "software".into(),
                role: "Coder".into(),
                updated_at: "2026-09-30T00:01:00Z".into(),
                status: "waiting".into(),
                ..Default::default()
            },
        );
        let coder = m
            .snapshot()
            .agents
            .into_iter()
            .find(|a| a.role == "Coder")
            .unwrap();
        assert_eq!(coder.thread_id, "");
    }

    #[test]
    fn direct_child_completion_beats_stale_parent_list_observation() {
        let mut m = activity_monitor();
        m.agents.insert(
            "parent::delegated::/root/coder".into(),
            AgentState {
                team: "software".into(),
                role: "Coder".into(),
                parent_id: "parent".into(),
                // Later non-lifecycle activity must not make this old working snapshot
                // supersede a newer direct completion.
                status: "working".into(),
                updated_at: "2026-10-01T00:45:00Z".into(),
                status_observed_at: "2026-10-01T01:00:00+02:00".into(),
                status_source: "list_agents".into(),
                ..Default::default()
            },
        );
        m.agents.insert(
            "coder-session".into(),
            AgentState {
                team: "software".into(),
                role: "Coder".into(),
                thread_id: "coder-session".into(),
                status: "done".into(),
                updated_at: "2026-10-01T00:30:00Z".into(),
                status_observed_at: "2026-10-01T00:30:00Z".into(),
                status_source: "turn".into(),
                ..Default::default()
            },
        );
        let coder = m
            .snapshot()
            .agents
            .into_iter()
            .find(|a| a.role == "Coder")
            .unwrap();
        assert_eq!(
            (&*coder.status, &*coder.thread_id),
            ("done", "coder-session")
        );
        assert_eq!(coder.status_source, "turn");
    }

    #[test]
    fn newest_delegated_cohort_beats_stale_working_parent() {
        let mut m = activity_monitor();
        m.agents.insert(
            "parent-a::delegated::/root/old".into(),
            AgentState {
                team: "software".into(),
                role: "Coder".into(),
                parent_id: "parent-a".into(),
                status: "working".into(),
                updated_at: "2026-10-01T00:00:00Z".into(),
                ..Default::default()
            },
        );
        m.agents.insert(
            "parent-b::delegated::/root/new".into(),
            AgentState {
                team: "software".into(),
                role: "Coder".into(),
                parent_id: "parent-b".into(),
                status: "done".into(),
                updated_at: "2026-10-01T00:01:00Z".into(),
                ..Default::default()
            },
        );
        let coder = m
            .snapshot()
            .agents
            .into_iter()
            .find(|a| a.role == "Coder")
            .unwrap();
        assert_eq!(coder.status, "done");
        assert_eq!(coder.parent_id, "parent-b");
    }

    #[test]
    fn working_sibling_is_preferred_within_newest_delegated_cohort() {
        let mut m = activity_monitor();
        for (identity, status, at) in [
            ("/root/done", "done", "2026-10-01T00:01:01Z"),
            ("/root/working", "working", "2026-10-01T00:01:00Z"),
        ] {
            m.agents.insert(
                format!("parent-b::delegated::{identity}"),
                AgentState {
                    team: "software".into(),
                    role: "Coder".into(),
                    parent_id: "parent-b".into(),
                    status: status.into(),
                    updated_at: at.into(),
                    status_observed_at: at.into(),
                    status_source: "list_agents".into(),
                    ..Default::default()
                },
            );
        }
        let coder = m
            .snapshot()
            .agents
            .into_iter()
            .find(|a| a.role == "Coder")
            .unwrap();
        assert_eq!(coder.status, "working");
        assert!(coder.detail.starts_with("1 working / 2 observed tasks"));
        assert_eq!(coder.status_observed_at, "2026-10-01T00:01:00Z");
    }

    #[test]
    fn distinct_usage_records_in_one_turn_count_once_each_and_replay_is_ignored() {
        let mut m = activity_monitor();
        m.ingest(&json!({"type":"session_meta","timestamp":"2026-09-30T00:00:00Z","_monitor_thread":"coder-file","payload":{"id":"coder-session","cwd":"C:/project","agent_role":"coder"}}).to_string());
        for (at, input, output) in [
            ("2026-09-30T00:00:01Z", 10, 2),
            ("2026-09-30T00:00:02Z", 15, 3),
        ] {
            let record = json!({"type":"token_usage_record","timestamp":at,"_monitor_thread":"coder-file","payload":{"session_id":"coder-session","turn_id":"one-turn","usage":{"input_tokens":input,"output_tokens":output}}}).to_string();
            m.ingest(&record);
            if input == 10 {
                m.ingest(&record);
            }
        }
        let snapshot = m.snapshot();
        assert_eq!((snapshot.total_input, snapshot.total_output), (25, 5));
        let coder = snapshot
            .agents
            .into_iter()
            .find(|a| a.role == "Coder")
            .unwrap();
        assert_eq!((coder.input_tokens, coder.output_tokens), (25, 5));
    }

    #[test]
    fn research_metrics_distinguishes_unverified_from_verified_and_handles_quoted_csv_commas() {
        let root = std::env::temp_dir().join(format!(
            "acc-research-metrics-{}-{}",
            std::process::id(),
            timestamp()
        ));
        fs::create_dir_all(root.join("literature")).unwrap();
        let csv = "\
id,author,screening_status,verification_status
LIT-001,\"Smith, J.\",included,unverified
LIT-002,\"Doe, A.\",included,verified
LIT-003,\"Lee, K.\",screened,not_verified
LIT-004,\"Ray, M.\",excluded,broken_doi
";
        fs::write(root.join("literature/literature_matrix.csv"), csv).unwrap();
        let metrics = research_metrics(root.clone());
        assert_eq!(metrics.papers_found, 4);
        assert_eq!(metrics.papers_screened, 4);
        assert_eq!(metrics.papers_included, 2);
        assert_eq!(metrics.citations_verified, 1);
        assert_eq!(metrics.citations_unverified, 2);
        assert_eq!(metrics.citations_broken, 1);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn antigravity_transcript_ingestion_maps_root_subagents_tools_and_keeps_providers_separate() {
        let root = std::env::temp_dir().join(format!(
            "acc-agy-monitor-{}-{}",
            std::process::id(),
            timestamp()
        ));
        let codex_dir = root.join("codex-sessions");
        let agy_brain = root.join("agy-brain");
        let agy_log_dir = agy_brain
            .join("conv-agy-1")
            .join(".system_generated")
            .join("logs");
        fs::create_dir_all(&codex_dir).unwrap();
        fs::create_dir_all(&agy_log_dir).unwrap();

        // Newer Codex Planner session (02:00Z)
        let codex_rollout = codex_dir.join("rollout-22222222-2222-2222-2222-222222222222.jsonl");
        let codex_lines = [
            json!({"type":"session_meta","timestamp":"2026-10-08T02:00:00Z","payload":{"id":"codex-root","cwd":"/workspace/app","source":"cli"}}),
            json!({"type":"event_msg","timestamp":"2026-10-08T02:00:01Z","payload":{"type":"task_started"}}),
            json!({"type":"token_usage_record","timestamp":"2026-10-08T02:00:02Z","payload":{"response_id":"r-codex-1","usage":{"input_tokens":100,"output_tokens":20}}}),
        ];
        fs::write(
            &codex_rollout,
            codex_lines
                .iter()
                .map(|v| v.to_string())
                .collect::<Vec<_>>()
                .join("\n")
                + "\n",
        )
        .unwrap();

        // Older Antigravity transcript (01:00Z) with root Planner + delegated Coder + tool + usage
        let agy_lines = [
            json!({"timestamp":"2026-10-08T01:00:00Z","event":"init","conversation_id":"conv-agy-1","init":{"cwd":"/workspace/app","model":"gemini-4-neon-high"}}),
            json!({"timestamp":"2026-10-08T01:00:01Z","event":"step_update","step_update":{"conversation_id":"conv-agy-1","step_index":1,"state":"ACTIVE","step_type":"tool","tool_name":"invoke_subagent","tool_info":{"name":"invoke_subagent","parameters":{"Role":"coder","Prompt":"Implement API"}}}}),
            json!({"timestamp":"2026-10-08T01:00:02Z","event":"step_update","step_update":{"conversation_id":"conv-agy-1","step_index":2,"state":"DONE","step_type":"tool","tool_name":"run_command","tool_info":{"name":"run_command","parameters":{"CommandLine":"cargo test"}}}}),
            json!({"timestamp":"2026-10-08T01:00:03Z","event":"result","result":{"conversation_id":"conv-agy-1","status":"SUCCESS","usage":{"input_tokens":300,"output_tokens":75}}}),
        ];
        fs::write(
            agy_log_dir.join("transcript.jsonl"),
            agy_lines
                .iter()
                .map(|v| v.to_string())
                .collect::<Vec<_>>()
                .join("\n")
                + "\n",
        )
        .unwrap();

        let mut monitor = Monitor::open_with_sources(
            codex_dir,
            vec![agy_brain],
            None,
            root.join("history.sqlite3"),
        )
        .unwrap();
        assert!(monitor.scan());

        let snap = monitor.snapshot();
        // Combined view shows newer Codex Planner
        let combined_planner = snap.agents.iter().find(|a| a.role == "Planner").unwrap();
        assert_eq!(combined_planner.provider, "codex");

        // Per-provider view still exposes Antigravity Planner + delegated Coder
        let agy_agents = snap.agents_by_provider.get("antigravity").unwrap();
        let agy_planner = agy_agents.iter().find(|a| a.role == "Planner").unwrap();
        assert_eq!(agy_planner.provider, "antigravity");
        assert_eq!(agy_planner.status, "done");
        assert_eq!(agy_planner.command, "cargo test");
        let agy_coder = agy_agents.iter().find(|a| a.role == "Coder").unwrap();
        assert_eq!(agy_coder.provider, "antigravity");
        assert_eq!(agy_coder.status, "waiting");

        // Tokens tracked separately by provider
        let codex_tokens = snap.tokens_by_provider.get("codex").unwrap();
        assert_eq!((codex_tokens.input, codex_tokens.output), (100, 20));
        let agy_tokens = snap.tokens_by_provider.get("antigravity").unwrap();
        assert_eq!((agy_tokens.input, agy_tokens.output), (300, 75));
        assert_eq!((snap.total_input, snap.total_output), (400, 95));

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn query_activity_normalizes_empty_role_and_filters_by_provider() {
        let mut monitor = activity_monitor();
        monitor.record_with_provider(
            "2026-10-08T01:00:00Z",
            "t-codex",
            "Coder",
            "tool",
            "codex work",
            "codex",
        );
        monitor.record_with_provider(
            "2026-10-08T01:00:01Z",
            "t-agy",
            "Coder",
            "tool",
            "antigravity work",
            "antigravity",
        );

        let all = monitor
            .query_activity(ActivityFilter {
                team: "software".into(),
                role: Some("".into()),
                kind: None,
                query: None,
                provider: None,
                before_id: None,
                limit: None,
            })
            .unwrap();
        assert_eq!(all.events.len(), 2);

        let only_agy = monitor
            .query_activity(ActivityFilter {
                team: "software".into(),
                role: Some("".into()),
                kind: None,
                query: None,
                provider: Some("antigravity".into()),
                before_id: None,
                limit: None,
            })
            .unwrap();
        assert_eq!(only_agy.events.len(), 1);
        assert_eq!(only_agy.events[0].provider, "antigravity");
        assert_eq!(only_agy.events[0].text, "antigravity work");
    }

    #[test]
    fn sqlite_migration_from_v1_adds_event_key_provider_wal_and_composite_index() {
        let root = std::env::temp_dir().join(format!(
            "acc-sqlite-mig-{}-{}",
            std::process::id(),
            timestamp()
        ));
        fs::create_dir_all(&root).unwrap();
        let db_path = root.join("history.sqlite3");
        {
            let db = Connection::open(&db_path).unwrap();
            db.execute_batch(
                "CREATE TABLE events (id INTEGER PRIMARY KEY AUTOINCREMENT, at TEXT NOT NULL, thread_id TEXT NOT NULL, role TEXT NOT NULL, kind TEXT NOT NULL, text TEXT NOT NULL);
                 INSERT INTO events(at, thread_id, role, kind, text) VALUES ('2026-09-01T00:00:00Z', 'old-1', 'Coder', 'turn', 'legacy row');",
            )
            .unwrap();
        }
        let monitor = Monitor::open(root.join("sessions"), db_path.clone()).unwrap();
        let user_version: i64 = monitor
            .db
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert!(user_version >= 3);
        let journal_mode: String = monitor
            .db
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))
            .unwrap();
        assert_eq!(journal_mode.to_ascii_lowercase(), "wal");
        let page = monitor
            .query_activity(ActivityFilter {
                team: "software".into(),
                role: None,
                kind: None,
                query: None,
                provider: Some("codex".into()),
                before_id: None,
                limit: None,
            })
            .unwrap();
        assert_eq!(page.events.len(), 1);
        assert_eq!(page.events[0].provider, "codex");
        assert_eq!(page.events[0].text, "legacy row");
        drop(monitor);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rfc3339_order_key_rejects_negative_components_and_feb_31() {
        assert!(rfc3339_order_key("2026-02-31T00:00:00Z").is_none());
        assert!(rfc3339_order_key("2026-02-29T00:00:00Z").is_none());
        assert!(rfc3339_order_key("2024-02-29T00:00:00Z").is_some());
        assert!(rfc3339_order_key("2026-01-01T-1:00:00Z").is_none());
        assert!(rfc3339_order_key("2026-01-01T00:-5:00Z").is_none());
        assert!(rfc3339_order_key("2026-04-31T00:00:00Z").is_none());
    }

    #[test]
    fn scan_advances_past_invalid_utf8_line_without_stalling() {
        let root = std::env::temp_dir().join(format!(
            "acc-utf8-scan-{}-{}",
            std::process::id(),
            timestamp()
        ));
        fs::create_dir_all(&root).unwrap();
        let session = "33333333-3333-3333-3333-333333333333";
        let path = root.join(format!("rollout-{session}.jsonl"));
        let meta = json!({"type":"session_meta","timestamp":"2026-10-08T00:00:00Z","payload":{"id":"utf8-session","cwd":"/work","agent_role":"coder"}}).to_string();
        let started = json!({"type":"event_msg","timestamp":"2026-10-08T00:00:02Z","payload":{"type":"task_started"}}).to_string();
        let mut bytes = Vec::new();
        bytes.extend_from_slice(meta.as_bytes());
        bytes.push(b'\n');
        bytes.extend_from_slice(&[0xff, 0xfe, b'{', b'b', b'a', b'd', b'\n']);
        bytes.extend_from_slice(started.as_bytes());
        bytes.push(b'\n');
        fs::write(&path, bytes).unwrap();

        let mut monitor = Monitor::open(root.clone(), root.join("history.sqlite3")).unwrap();
        assert!(monitor.scan());
        let coder = monitor
            .snapshot()
            .agents
            .into_iter()
            .find(|a| a.role == "Coder")
            .unwrap();
        assert_eq!(coder.status, "working");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn research_lead_root_session_does_not_inherit_child_model_or_tokens() {
        let mut m = activity_monitor();
        m.ingest(&json!({"type":"session_meta","timestamp":"2026-10-08T00:00:00Z","_monitor_thread":"res-root","payload":{"id":"res-root-session","cwd":"/work/research-team","source":"cli"}}).to_string());
        m.ingest(&json!({"type":"turn_context","timestamp":"2026-10-08T00:00:01Z","_monitor_thread":"res-root","payload":{"model":"child-model"}}).to_string());
        m.ingest(&json!({"type":"token_usage_record","timestamp":"2026-10-08T00:00:02Z","_monitor_thread":"res-root","payload":{"usage":{"input_tokens":40,"output_tokens":10}}}).to_string());
        let lead = m.agents.get("res-root").unwrap();
        assert_eq!(lead.role, "Research Lead");
        assert_eq!((&*lead.model, lead.input_tokens, lead.tokens_observed), ("", 0, false));
        let snap = m.snapshot();
        assert_eq!((snap.total_input, snap.total_output), (40, 10));
    }

    #[test]
    fn antigravity_ignores_unrecognized_internal_subagents_and_avoids_double_counting_result_usage() {
        let mut m = activity_monitor();
        m.ingest_antigravity_value(
            &json!({
                "event": "init",
                "conversation_id": "conv-usage-1",
                "timestamp": "2026-10-08T00:00:00Z",
                "init": { "workspacePaths": ["/work/app"], "modelName": "gemini-4-neon" }
            }),
            "conv-usage-1",
        );
        // Unrecognized internal subagents (`browser`, `self`, `research`) must be ignored.
        m.ingest_antigravity_value(
            &json!({
                "event": "step_update",
                "conversation_id": "conv-usage-1",
                "timestamp": "2026-10-08T00:00:01Z",
                "step_update": {
                    "step_index": 1,
                    "step_type": "tool",
                    "state": "ACTIVE",
                    "tool_name": "invoke_subagent",
                    "tool_info": {
                        "parameters": {
                            "Subagents": [
                                { "TypeName": "browser", "Role": "Web Inspector", "Prompt": "Open page" },
                                { "TypeName": "self", "Role": "Helper", "Prompt": "Think" },
                                { "TypeName": "research", "Role": "Codebase Researcher", "Prompt": "Read" }
                            ]
                        }
                    },
                    "usage": { "input_tokens": 100, "output_tokens": 40 }
                }
            }),
            "conv-usage-1",
        );
        // Cumulative result.usage equals already-credited step usage -> must NOT double-count.
        m.ingest_antigravity_value(
            &json!({
                "event": "result",
                "conversation_id": "conv-usage-1",
                "timestamp": "2026-10-08T00:00:02Z",
                "result": {
                    "status": "SUCCESS",
                    "usage": { "input_tokens": 100, "output_tokens": 40 }
                }
            }),
            "conv-usage-1",
        );

        let snap = m.snapshot();
        let agy_agents = snap.agents_by_provider.get("antigravity").unwrap();
        let planner = agy_agents.iter().find(|a| a.role == "Planner").unwrap();
        let coder = agy_agents.iter().find(|a| a.role == "Coder").unwrap();
        assert_eq!(planner.workspace, "/work/app");
        assert_eq!(planner.model, "gemini-4-neon");
        assert_eq!((planner.input_tokens, planner.output_tokens), (100, 40));
        assert!(coder.thread_id.is_empty(), "internal subagents must not fabricate Coder");
        assert!(coder.task.is_empty());
        let agy_tokens = snap.tokens_by_provider.get("antigravity").unwrap();
        assert_eq!((agy_tokens.input, agy_tokens.output), (100, 40));
    }
}
