//! SQLite persistence for AlwaysDesk: settings, conversation messages, tasks,
//! runs, journal/memory, approval rules, approvals, audit log and notifications.

use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, bail, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const SCHEMA_VERSION: i64 = 2;

const MIGRATION_V1: &str = r#"
CREATE TABLE settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE messages (
    id INTEGER PRIMARY KEY,
    thread_id TEXT NOT NULL,
    role TEXT NOT NULL,
    content TEXT,
    tool_calls TEXT,
    tool_call_id TEXT,
    created_at INTEGER NOT NULL
);
CREATE INDEX idx_messages_thread ON messages(thread_id, id);

CREATE TABLE tasks (
    id INTEGER PRIMARY KEY,
    title TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    schedule TEXT NOT NULL DEFAULT 'manual',
    status TEXT NOT NULL DEFAULT 'active',
    next_run_at INTEGER,
    last_run_at INTEGER,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE TABLE journal (
    id INTEGER PRIMARY KEY,
    kind TEXT NOT NULL DEFAULT 'note',
    content TEXT NOT NULL,
    tags TEXT NOT NULL DEFAULT '',
    created_at INTEGER NOT NULL
);
CREATE VIRTUAL TABLE journal_fts USING fts5(
    content,
    tags,
    content='journal',
    content_rowid='id'
);
CREATE TRIGGER journal_ai AFTER INSERT ON journal BEGIN
    INSERT INTO journal_fts(rowid, content, tags)
    VALUES (new.id, new.content, coalesce(new.tags, ''));
END;
CREATE TRIGGER journal_ad AFTER DELETE ON journal BEGIN
    INSERT INTO journal_fts(journal_fts, rowid, content, tags)
    VALUES ('delete', old.id, old.content, coalesce(old.tags, ''));
END;
CREATE TRIGGER journal_au AFTER UPDATE ON journal BEGIN
    INSERT INTO journal_fts(journal_fts, rowid, content, tags)
    VALUES ('delete', old.id, old.content, coalesce(old.tags, ''));
    INSERT INTO journal_fts(rowid, content, tags)
    VALUES (new.id, new.content, coalesce(new.tags, ''));
END;

CREATE TABLE runs (
    id INTEGER PRIMARY KEY,
    kind TEXT NOT NULL,
    status TEXT NOT NULL,
    thread_id TEXT,
    task_id INTEGER,
    parent_run_id INTEGER,
    model TEXT NOT NULL DEFAULT '',
    summary TEXT,
    tokens_in INTEGER NOT NULL DEFAULT 0,
    tokens_out INTEGER NOT NULL DEFAULT 0,
    error TEXT,
    started_at INTEGER NOT NULL,
    finished_at INTEGER
);
CREATE INDEX idx_runs_started ON runs(started_at);

CREATE TABLE approvals (
    id INTEGER PRIMARY KEY,
    run_id INTEGER,
    thread_id TEXT NOT NULL,
    task_id INTEGER,
    tool_call_id TEXT NOT NULL,
    tool_name TEXT NOT NULL,
    args TEXT NOT NULL,
    target TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL DEFAULT 'pending',
    created_at INTEGER NOT NULL,
    decided_at INTEGER,
    result TEXT
);

CREATE TABLE rules (
    id INTEGER PRIMARY KEY,
    tool TEXT NOT NULL,
    pattern TEXT NOT NULL,
    decision TEXT NOT NULL,
    note TEXT NOT NULL DEFAULT '',
    created_at INTEGER NOT NULL,
    UNIQUE(tool, pattern)
);

CREATE TABLE audit_log (
    id INTEGER PRIMARY KEY,
    run_id INTEGER,
    thread_id TEXT,
    tool TEXT NOT NULL,
    args TEXT NOT NULL,
    target TEXT NOT NULL DEFAULT '',
    decision TEXT NOT NULL,
    result TEXT,
    created_at INTEGER NOT NULL
);

CREATE TABLE notifications (
    id INTEGER PRIMARY KEY,
    kind TEXT NOT NULL DEFAULT 'info',
    title TEXT NOT NULL,
    body TEXT NOT NULL DEFAULT '',
    read INTEGER NOT NULL DEFAULT 0,
    run_id INTEGER,
    task_id INTEGER,
    created_at INTEGER NOT NULL
);
"#;

const MIGRATION_V2: &str = r#"
CREATE TABLE tasks_v2 (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    title TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    schedule TEXT NOT NULL DEFAULT 'manual',
    status TEXT NOT NULL DEFAULT 'active',
    next_run_at INTEGER,
    last_run_at INTEGER,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
INSERT INTO tasks_v2 SELECT id, title, description, schedule, status, next_run_at,
                            last_run_at, created_at, updated_at FROM tasks;
DROP TABLE tasks;
ALTER TABLE tasks_v2 RENAME TO tasks;

-- A deleted task may survive only as a thread or a historical task_id.
-- Round-trip the numeric suffix to ignore unrelated threads like task-42-notes.
INSERT INTO sqlite_sequence(name, seq)
SELECT 'tasks', 0 WHERE NOT EXISTS (SELECT 1 FROM sqlite_sequence WHERE name = 'tasks');
WITH threads(thread_id) AS (
    SELECT thread_id FROM messages UNION ALL
    SELECT thread_id FROM runs UNION ALL
    SELECT thread_id FROM approvals UNION ALL
    SELECT thread_id FROM audit_log
), history(task_id) AS (
    SELECT task_id FROM runs UNION ALL
    SELECT task_id FROM approvals UNION ALL
    SELECT task_id FROM notifications UNION ALL
    SELECT CASE WHEN json_valid(args) THEN
        CASE WHEN json_type(args, '$.id') = 'integer' THEN json_extract(args, '$.id') END
    END FROM approvals WHERE tool_name IN ('update_task', 'delete_task') UNION ALL
    SELECT CAST(substr(thread_id, 6) AS INTEGER) FROM threads
    WHERE thread_id = 'task-' || CAST(substr(thread_id, 6) AS INTEGER)
)
UPDATE sqlite_sequence SET seq = max(seq, coalesce((SELECT max(task_id) FROM history), 0))
WHERE name = 'tasks';
"#;

pub fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

pub fn normalize_schedule(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("manual") {
        return Ok("manual".to_string());
    }
    if let Some(rest) = trimmed.strip_prefix("every:") {
        let seconds: i64 = rest.trim().parse().map_err(|_| {
            anyhow!("invalid schedule interval in {raw:?}; expected every:<seconds>")
        })?;
        if !(1..=2_592_000).contains(&seconds) {
            bail!("schedule interval must be between 1 and 2592000 seconds");
        }
        return Ok(format!("every:{seconds}"));
    }
    bail!("invalid schedule {raw:?}; expected 'manual' or 'every:<seconds>'")
}

pub fn schedule_interval(schedule: &str) -> Option<i64> {
    schedule
        .strip_prefix("every:")
        .and_then(|rest| rest.trim().parse::<i64>().ok())
        .filter(|seconds| *seconds > 0)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Settings {
    pub dot_name: String,
    pub persona: String,
    pub proactive_enabled: bool,
    pub proactive_interval_secs: i64,
    pub daily_token_budget: i64,
    pub max_tool_steps: i64,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            dot_name: "Aster".to_string(),
            persona: "You are Aster, a proactive and careful personal assistant. You keep the user's goals moving, ask before risky actions, and explain what you did.".to_string(),
            proactive_enabled: true,
            proactive_interval_secs: 3600,
            daily_token_budget: 200_000,
            max_tool_steps: 8,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct SettingsPatch {
    pub dot_name: Option<String>,
    pub persona: Option<String>,
    pub proactive_enabled: Option<bool>,
    pub proactive_interval_secs: Option<i64>,
    pub daily_token_budget: Option<i64>,
    pub max_tool_steps: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Task {
    pub id: i64,
    pub title: String,
    pub description: String,
    pub schedule: String,
    pub status: String,
    pub next_run_at: Option<i64>,
    pub last_run_at: Option<i64>,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct TaskPatch {
    pub title: Option<String>,
    pub description: Option<String>,
    pub schedule: Option<String>,
    pub status: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Message {
    pub id: i64,
    pub thread_id: String,
    pub role: String,
    pub content: Option<String>,
    pub tool_calls: Option<Value>,
    pub tool_call_id: Option<String>,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct JournalEntry {
    pub id: i64,
    pub kind: String,
    pub content: String,
    pub tags: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Run {
    pub id: i64,
    pub kind: String,
    pub status: String,
    pub thread_id: Option<String>,
    pub task_id: Option<i64>,
    pub parent_run_id: Option<i64>,
    pub model: String,
    pub summary: Option<String>,
    pub tokens_in: i64,
    pub tokens_out: i64,
    pub error: Option<String>,
    pub started_at: i64,
    pub finished_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Rule {
    pub id: i64,
    pub tool: String,
    pub pattern: String,
    pub decision: String,
    pub note: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Approval {
    pub id: i64,
    pub run_id: Option<i64>,
    pub thread_id: String,
    pub task_id: Option<i64>,
    pub tool_call_id: String,
    pub tool_name: String,
    pub args: Value,
    pub target: String,
    pub status: String,
    pub created_at: i64,
    pub decided_at: Option<i64>,
    pub result: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AuditEntry {
    pub id: i64,
    pub run_id: Option<i64>,
    pub thread_id: Option<String>,
    pub tool: String,
    pub args: Value,
    pub target: String,
    pub decision: String,
    pub result: Option<String>,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Notification {
    pub id: i64,
    pub kind: String,
    pub title: String,
    pub body: String,
    pub read: bool,
    pub run_id: Option<i64>,
    pub task_id: Option<i64>,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StatusCounts {
    pub active_tasks: i64,
    pub pending_approvals: i64,
    pub unread_notifications: i64,
}

pub struct Database {
    conn: Connection,
    run_lock: tokio::sync::Mutex<()>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct RunBusy;

impl std::fmt::Display for RunBusy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("another agent run is active for this database; retry when it finishes")
    }
}

impl std::error::Error for RunBusy {}

impl Database {
    fn new(conn: Connection) -> Self {
        Self {
            conn,
            run_lock: tokio::sync::Mutex::new(()),
        }
    }

    /// Serialize turns across CLI processes without holding a SQLite transaction
    /// while awaiting a model or tool. The OS releases the lock on process exit.
    pub(crate) fn try_run_lock(
        &self,
    ) -> Result<(tokio::sync::MutexGuard<'_, ()>, Option<std::fs::File>)> {
        let local = self.run_lock.try_lock().map_err(|_| RunBusy)?;
        let Some(path) = self.conn.path().filter(|path| !path.is_empty()) else {
            return Ok((local, None));
        };
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(format!("{path}-run.lock"))
            .context("failed to open agent run lock")?;
        match file.try_lock() {
            Ok(()) => Ok((local, Some(file))),
            Err(std::fs::TryLockError::WouldBlock) => Err(RunBusy.into()),
            Err(std::fs::TryLockError::Error(err)) => Err(err).context("failed to lock agent run"),
        }
    }

    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .with_context(|| format!("failed to create directory {}", parent.display()))?;
            }
        }
        let conn = Connection::open(path)
            .with_context(|| format!("failed to open database {}", path.display()))?;
        let mut db = Self::new(conn);
        db.configure()?;
        db.migrate()?;
        db.seed_defaults()?;
        Ok(db)
    }

    /// Inspect history and journal data without initializing or upgrading the database.
    pub fn open_read_only(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let conn = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .with_context(|| {
                format!(
                    "failed to open existing database {} for reading",
                    path.display()
                )
            })?;
        conn.busy_timeout(Duration::from_secs(5))?;
        let db = Self::new(conn);
        let version = db.schema_version()?;
        if !(1..=SCHEMA_VERSION).contains(&version) {
            bail!("unsupported database schema version {version}");
        }
        Ok(db)
    }

    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory().context("failed to open in-memory database")?;
        let mut db = Self::new(conn);
        db.configure()?;
        db.migrate()?;
        db.seed_defaults()?;
        Ok(db)
    }

    fn configure(&self) -> Result<()> {
        self.conn
            .busy_timeout(Duration::from_secs(5))
            .context("failed to set SQLite busy timeout")?;
        self.conn
            .execute_batch(
                "PRAGMA foreign_keys = ON;
                 PRAGMA journal_mode = WAL;
                 PRAGMA synchronous = NORMAL;",
            )
            .context("failed to configure SQLite pragmas")?;
        Ok(())
    }

    pub fn migrate(&mut self) -> Result<()> {
        if self.schema_version()? == SCHEMA_VERSION {
            return Ok(());
        }
        // Rebuilding tasks with FK enforcement on could cascade DROP TABLE to
        // child rows. Change the pragma outside the transaction, even on failure.
        let foreign_keys: bool = self
            .conn
            .query_row("PRAGMA foreign_keys", [], |row| row.get(0))?;
        self.conn.pragma_update(None, "foreign_keys", false)?;
        let result = self.apply_migrations();
        self.conn
            .pragma_update(None, "foreign_keys", foreign_keys)?;
        result
    }

    fn apply_migrations(&mut self) -> Result<()> {
        let tx = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        // Another process may have migrated while we waited for the writer lock.
        let version: i64 = tx.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if version > SCHEMA_VERSION {
            bail!(
                "database schema version {version} is newer than supported version {SCHEMA_VERSION}"
            );
        }
        if version < 1 {
            tx.execute_batch(MIGRATION_V1)
                .context("failed to apply schema migration v1")?;
        }
        if version < 2 {
            tx.execute_batch(MIGRATION_V2)
                .context("failed to apply schema migration v2")?;
        }
        if tx.prepare("PRAGMA foreign_key_check")?.exists([])? {
            bail!("foreign key check failed after migration");
        }
        tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        tx.commit()?;
        Ok(())
    }

    pub fn schema_version(&self) -> Result<i64> {
        Ok(self
            .conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))?)
    }

    pub fn integrity_check(&self) -> Result<String> {
        Ok(self
            .conn
            .query_row("PRAGMA integrity_check", [], |row| row.get(0))?)
    }

    fn seed_defaults(&self) -> Result<()> {
        let defaults = Settings::default();
        let defaults_pairs = [
            ("dot_name", defaults.dot_name.clone()),
            ("persona", defaults.persona.clone()),
            ("proactive_enabled", defaults.proactive_enabled.to_string()),
            (
                "proactive_interval_secs",
                defaults.proactive_interval_secs.to_string(),
            ),
            (
                "daily_token_budget",
                defaults.daily_token_budget.to_string(),
            ),
            ("max_tool_steps", defaults.max_tool_steps.to_string()),
        ];
        for (key, value) in defaults_pairs {
            self.conn.execute(
                "INSERT OR IGNORE INTO settings (key, value) VALUES (?1, ?2)",
                params![key, value],
            )?;
        }
        let now = now_unix();
        let rules: [(&str, &str, &str, &str); 24] = [
            ("search_journal", "*", "allow", "Read local journal"),
            ("remember", "*", "allow", "Save a note to the local journal"),
            ("list_tasks", "*", "allow", "Read tasks"),
            ("create_task", "*", "allow", "Create a task"),
            ("update_task", "*", "allow", "Update a task"),
            ("list_files", "*", "allow", "List workspace files"),
            ("read_file", "*", "allow", "Read workspace files"),
            ("fetch_url", "*", "allow", "Fetch a public HTTP(S) URL"),
            (
                "spawn_subagent",
                "*",
                "allow",
                "Run a read-only specialist subagent",
            ),
            (
                "notify",
                "*",
                "allow",
                "Send the user an in-app notification",
            ),
            ("shell", "*", "ask", "Run a shell command in the workspace"),
            ("write_file", "*", "ask", "Write or modify a workspace file"),
            ("delete_file", "*", "ask", "Delete a workspace file"),
            ("delete_task", "*", "ask", "Delete a task"),
            ("shell", "rm -rf *", "block", "Destructive recursive delete"),
            ("shell", "rm -fr *", "block", "Destructive recursive delete"),
            ("shell", "rm -r /*", "block", "Destructive recursive delete"),
            (
                "shell",
                "rm -rf /*",
                "block",
                "Destructive recursive delete",
            ),
            ("shell", "format *", "block", "Disk format"),
            ("shell", "shutdown*", "block", "Machine shutdown"),
            ("shell", "reboot*", "block", "Machine reboot"),
            (
                "shell",
                "del /f /s /q *",
                "block",
                "Destructive Windows delete",
            ),
            (
                "shell",
                "rmdir /s /q *",
                "block",
                "Destructive Windows directory delete",
            ),
            ("shell", "mkfs*", "block", "Filesystem creation"),
        ];
        for (tool, pattern, decision, note) in rules {
            self.conn.execute(
                "INSERT OR IGNORE INTO rules (tool, pattern, decision, note, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![tool, pattern, decision, note, now],
            )?;
        }
        Ok(())
    }

    // ----- settings -----

    pub fn get_setting(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row("SELECT value FROM settings WHERE key = ?1", [key], |row| {
                row.get(0)
            })
            .optional()?)
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    pub fn settings(&self) -> Result<Settings> {
        let defaults = Settings::default();
        let bool_value = |key: &str, default: bool| -> bool {
            self.get_setting(key)
                .ok()
                .flatten()
                .map(|value| matches!(value.to_ascii_lowercase().as_str(), "true" | "1" | "yes"))
                .unwrap_or(default)
        };
        let int_value = |key: &str, default: i64| -> i64 {
            self.get_setting(key)
                .ok()
                .flatten()
                .and_then(|value| value.parse::<i64>().ok())
                .unwrap_or(default)
        };
        Ok(Settings {
            dot_name: self
                .get_setting("dot_name")?
                .filter(|value| !value.trim().is_empty())
                .unwrap_or(defaults.dot_name),
            persona: self
                .get_setting("persona")?
                .filter(|value| !value.trim().is_empty())
                .unwrap_or(defaults.persona),
            proactive_enabled: bool_value("proactive_enabled", defaults.proactive_enabled),
            proactive_interval_secs: int_value(
                "proactive_interval_secs",
                defaults.proactive_interval_secs,
            )
            .clamp(1, 30 * 86_400),
            daily_token_budget: int_value("daily_token_budget", defaults.daily_token_budget).max(0),
            max_tool_steps: int_value("max_tool_steps", defaults.max_tool_steps).clamp(1, 20),
        })
    }

    pub fn update_settings(&self, patch: &SettingsPatch) -> Result<Settings> {
        let tx = rusqlite::Transaction::new_unchecked(
            &self.conn,
            rusqlite::TransactionBehavior::Immediate,
        )?;
        if let Some(name) = &patch.dot_name {
            let name = name.trim();
            if name.is_empty() || name.chars().count() > 80 {
                bail!("dot_name must be 1..=80 characters");
            }
            self.set_setting("dot_name", name)?;
        }
        if let Some(persona) = &patch.persona {
            let persona = persona.trim();
            if persona.is_empty() || persona.len() > 8000 {
                bail!("persona must be 1..=8000 bytes");
            }
            self.set_setting("persona", persona)?;
        }
        if let Some(enabled) = patch.proactive_enabled {
            self.set_setting("proactive_enabled", if enabled { "true" } else { "false" })?;
        }
        if let Some(interval) = patch.proactive_interval_secs {
            if !(1..=30 * 86_400).contains(&interval) {
                bail!("proactive_interval_secs must be between 1 and 2592000");
            }
            if interval != self.settings()?.proactive_interval_secs {
                self.set_setting("proactive_interval_secs", &interval.to_string())?;
                self.set_setting("next_proactive_at", "0")?;
            }
        }
        if let Some(budget) = patch.daily_token_budget {
            if !(0..=100_000_000).contains(&budget) {
                bail!("daily_token_budget must be between 0 and 100000000 (0 = unlimited)");
            }
            self.set_setting("daily_token_budget", &budget.to_string())?;
        }
        if let Some(steps) = patch.max_tool_steps {
            if !(1..=20).contains(&steps) {
                bail!("max_tool_steps must be between 1 and 20");
            }
            self.set_setting("max_tool_steps", &steps.to_string())?;
        }
        let settings = self.settings()?;
        tx.commit()?;
        Ok(settings)
    }

    /// Return the next heartbeat and whether this tick claimed a due run.
    /// Load the interval only after acquiring the same writer lock as settings updates.
    pub(crate) fn reserve_heartbeat(&self, now: i64) -> Result<Option<(i64, bool)>> {
        let tx = rusqlite::Transaction::new_unchecked(
            &self.conn,
            rusqlite::TransactionBehavior::Immediate,
        )?;
        let settings = self.settings()?;
        if !settings.proactive_enabled {
            return Ok(None);
        }
        let next = self
            .get_setting("next_proactive_at")?
            .and_then(|value| value.parse::<i64>().ok())
            .unwrap_or(0);
        if next > now {
            return Ok(Some((next, false)));
        }
        let scheduled = now.saturating_add(settings.proactive_interval_secs);
        self.set_setting("next_proactive_at", &scheduled.to_string())?;
        tx.commit()?;
        Ok(Some((scheduled, next > 0)))
    }

    // ----- messages -----

    #[allow(clippy::too_many_arguments)]
    pub fn add_message(
        &self,
        thread_id: &str,
        role: &str,
        content: Option<&str>,
        tool_calls: Option<&Value>,
        tool_call_id: Option<&str>,
    ) -> Result<i64> {
        let tool_calls_text = match tool_calls {
            Some(value) => Some(serde_json::to_string(value)?),
            None => None,
        };
        self.conn.execute(
            "INSERT INTO messages (thread_id, role, content, tool_calls, tool_call_id, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                thread_id,
                role,
                content,
                tool_calls_text,
                tool_call_id,
                now_unix()
            ],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn thread_messages(&self, thread_id: &str, limit: usize) -> Result<Vec<Message>> {
        let limit = limit.clamp(1, 500) as i64;
        let mut stmt = self.conn.prepare(
            "SELECT id, thread_id, role, content, tool_calls, tool_call_id, created_at
             FROM (SELECT * FROM messages WHERE thread_id = ?1 ORDER BY id DESC LIMIT ?2)
             ORDER BY id ASC",
        )?;
        let rows = stmt.query_map(params![thread_id, limit], |row| {
            let tool_calls: Option<String> = row.get(4)?;
            let tool_calls = tool_calls
                .as_deref()
                .and_then(|text| serde_json::from_str::<Value>(text).ok());
            Ok(Message {
                id: row.get(0)?,
                thread_id: row.get(1)?,
                role: row.get(2)?,
                content: row.get(3)?,
                tool_calls,
                tool_call_id: row.get(5)?,
                created_at: row.get(6)?,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .context("failed to load thread messages")
    }

    // ----- tasks -----

    pub fn create_task(&self, title: &str, description: &str, schedule: &str) -> Result<Task> {
        let title = title.trim();
        if title.is_empty() || title.chars().count() > 200 {
            bail!("task title must be 1..=200 characters");
        }
        let schedule = normalize_schedule(schedule)?;
        let now = now_unix();
        let next_run_at = schedule_interval(&schedule).map(|seconds| now + seconds);
        self.conn.execute(
            "INSERT INTO tasks (title, description, schedule, status, next_run_at, created_at, updated_at)
             VALUES (?1, ?2, ?3, 'active', ?4, ?5, ?5)",
            params![title, description.trim(), schedule, next_run_at, now],
        )?;
        let id = self.conn.last_insert_rowid();
        self.get_task(id)?
            .ok_or_else(|| anyhow!("task {id} disappeared after insert"))
    }

    pub fn get_task(&self, id: i64) -> Result<Option<Task>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id, title, description, schedule, status, next_run_at, last_run_at,
                        created_at, updated_at
                 FROM tasks WHERE id = ?1",
                [id],
                task_from_row,
            )
            .optional()?)
    }

    pub fn list_tasks(&self, status: Option<&str>) -> Result<Vec<Task>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, title, description, schedule, status, next_run_at, last_run_at,
                    created_at, updated_at
             FROM tasks
             WHERE (?1 IS NULL OR status = ?1)
             ORDER BY CASE status WHEN 'active' THEN 0 WHEN 'waiting_approval' THEN 1
                      WHEN 'paused' THEN 2 ELSE 3 END, id DESC",
        )?;
        let rows = stmt.query_map(params![status], task_from_row)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .context("failed to list tasks")
    }

    pub fn update_task(&self, id: i64, patch: &TaskPatch) -> Result<Option<Task>> {
        let Some(current) = self.get_task(id)? else {
            return Ok(None);
        };
        let title = match &patch.title {
            Some(title) => {
                let title = title.trim();
                if title.is_empty() || title.chars().count() > 200 {
                    bail!("task title must be 1..=200 characters");
                }
                title.to_string()
            }
            None => current.title.clone(),
        };
        let description = patch
            .description
            .as_deref()
            .map(str::trim)
            .unwrap_or(&current.description)
            .to_string();
        let schedule = match &patch.schedule {
            Some(schedule) => normalize_schedule(schedule)?,
            None => current.schedule.clone(),
        };
        let status = patch
            .status
            .as_deref()
            .unwrap_or(&current.status)
            .to_string();
        if !matches!(
            status.as_str(),
            "active" | "paused" | "done" | "waiting_approval"
        ) {
            bail!(
                "invalid task status {status:?}; expected active, paused, done or waiting_approval"
            );
        }
        let schedule_changed = schedule != current.schedule;
        let now = now_unix();
        let next_run_at = if status == "active" {
            if let Some(seconds) = schedule_interval(&schedule) {
                if schedule_changed || current.next_run_at.is_none() || current.status != "active" {
                    Some(now + seconds)
                } else {
                    current.next_run_at
                }
            } else {
                None
            }
        } else {
            None
        };
        self.conn.execute(
            "UPDATE tasks SET title = ?1, description = ?2, schedule = ?3, status = ?4,
                    next_run_at = ?5, updated_at = ?6
             WHERE id = ?7",
            params![title, description, schedule, status, next_run_at, now, id],
        )?;
        self.get_task(id)
    }

    pub fn delete_task(&self, id: i64) -> Result<bool> {
        Ok(self.conn.execute("DELETE FROM tasks WHERE id = ?1", [id])? > 0)
    }

    pub fn due_tasks(&self, now: i64) -> Result<Vec<Task>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, title, description, schedule, status, next_run_at, last_run_at,
                    created_at, updated_at
             FROM tasks
             WHERE status = 'active' AND next_run_at IS NOT NULL AND next_run_at <= ?1
             ORDER BY next_run_at ASC, id ASC",
        )?;
        let rows = stmt.query_map([now], task_from_row)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .context("failed to find due tasks")
    }

    pub fn mark_task_run(&self, id: i64, now: i64, next_run_at: Option<i64>) -> Result<()> {
        self.conn.execute(
            "UPDATE tasks SET last_run_at = ?1, next_run_at = ?2, updated_at = ?3 WHERE id = ?4",
            params![now, next_run_at, now, id],
        )?;
        Ok(())
    }

    pub fn set_task_next_run(&self, id: i64, next_run_at: Option<i64>) -> Result<()> {
        self.conn.execute(
            "UPDATE tasks SET next_run_at = ?1, updated_at = ?2 WHERE id = ?3",
            params![next_run_at, now_unix(), id],
        )?;
        Ok(())
    }

    // ----- journal / memory -----

    pub fn add_journal(&self, kind: &str, content: &str, tags: &[String]) -> Result<JournalEntry> {
        let content = content.trim();
        if content.is_empty() || content.len() > 32_000 {
            bail!("journal content must be 1..=32000 bytes");
        }
        let kind = kind.trim();
        let kind = if matches!(kind, "note" | "preference" | "fact" | "observation") {
            kind
        } else {
            "note"
        };
        let tags: Vec<String> = tags
            .iter()
            .map(|tag| tag.trim().to_ascii_lowercase())
            .filter(|tag| !tag.is_empty())
            .take(16)
            .collect();
        let tags_text = tags.join(",");
        let now = now_unix();
        self.conn.execute(
            "INSERT INTO journal (kind, content, tags, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![kind, content, tags_text, now],
        )?;
        let id = self.conn.last_insert_rowid();
        Ok(JournalEntry {
            id,
            kind: kind.to_string(),
            content: content.to_string(),
            tags: tags_text,
            created_at: now,
        })
    }

    pub fn list_journal(&self, limit: usize) -> Result<Vec<JournalEntry>> {
        let limit = limit.clamp(1, 200) as i64;
        let mut stmt = self.conn.prepare(
            "SELECT id, kind, content, tags, created_at FROM journal
             ORDER BY id DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map([limit], journal_from_row)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .context("failed to list journal")
    }

    pub fn search_journal(&self, query: &str, limit: usize) -> Result<Vec<JournalEntry>> {
        let limit = limit.clamp(1, 100) as i64;
        let Some(fts_query) = build_fts_query(query) else {
            return self.list_journal(limit as usize);
        };
        let mut stmt = self.conn.prepare(
            "SELECT j.id, j.kind, j.content, j.tags, j.created_at
             FROM journal_fts
             JOIN journal j ON j.id = journal_fts.rowid
             WHERE journal_fts MATCH ?1
             ORDER BY bm25(journal_fts), j.id DESC
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![fts_query, limit], journal_from_row)?;
        let entries = rows
            .collect::<rusqlite::Result<Vec<_>>>()
            .context("journal search failed")?;
        if entries.is_empty() {
            // Fallback for queries that FTS tokenization cannot match directly.
            let like = format!("%{}%", escape_like(query.trim()));
            let mut stmt = self.conn.prepare(
                "SELECT id, kind, content, tags, created_at FROM journal
                 WHERE content LIKE ?1 ESCAPE '\\' OR tags LIKE ?1 ESCAPE '\\'
                 ORDER BY id DESC LIMIT ?2",
            )?;
            let rows = stmt.query_map(params![like, limit], journal_from_row)?;
            return Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?);
        }
        Ok(entries)
    }

    pub fn delete_journal(&self, id: i64) -> Result<bool> {
        Ok(self
            .conn
            .execute("DELETE FROM journal WHERE id = ?1", [id])?
            > 0)
    }

    // ----- rules -----

    pub fn list_rules(&self) -> Result<Vec<Rule>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, tool, pattern, decision, note, created_at FROM rules
             ORDER BY tool, length(pattern) DESC, id",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(Rule {
                id: row.get(0)?,
                tool: row.get(1)?,
                pattern: row.get(2)?,
                decision: row.get(3)?,
                note: row.get(4)?,
                created_at: row.get(5)?,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .context("failed to list rules")
    }

    pub fn upsert_rule(
        &self,
        tool: &str,
        pattern: &str,
        decision: &str,
        note: &str,
    ) -> Result<Rule> {
        let tool = tool.trim();
        let pattern = pattern.trim();
        let note = note.trim();
        if tool.is_empty() || tool.len() > 64 {
            bail!("rule tool must be 1..=64 characters");
        }
        if pattern.is_empty() || pattern.len() > 500 {
            bail!("rule pattern must be 1..=500 characters");
        }
        if !matches!(decision, "allow" | "ask" | "block") {
            bail!("rule decision must be allow, ask or block");
        }
        let now = now_unix();
        self.conn.execute(
            "INSERT INTO rules (tool, pattern, decision, note, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(tool, pattern) DO UPDATE SET
                decision = excluded.decision,
                note = excluded.note",
            params![tool, pattern, decision, note, now],
        )?;
        let id: i64 = self.conn.query_row(
            "SELECT id FROM rules WHERE tool = ?1 AND pattern = ?2",
            params![tool, pattern],
            |row| row.get(0),
        )?;
        Ok(Rule {
            id,
            tool: tool.to_string(),
            pattern: pattern.to_string(),
            decision: decision.to_string(),
            note: note.to_string(),
            created_at: now,
        })
    }

    pub fn delete_rule(&self, id: i64) -> Result<bool> {
        Ok(self.conn.execute("DELETE FROM rules WHERE id = ?1", [id])? > 0)
    }

    // ----- runs -----

    pub fn start_run(
        &self,
        kind: &str,
        thread_id: Option<&str>,
        task_id: Option<i64>,
        parent_run_id: Option<i64>,
        model: &str,
    ) -> Result<i64> {
        let now = now_unix();
        self.conn.execute(
            "INSERT INTO runs (kind, status, thread_id, task_id, parent_run_id, model, started_at)
             VALUES (?1, 'running', ?2, ?3, ?4, ?5, ?6)",
            params![kind, thread_id, task_id, parent_run_id, model, now],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn set_run_thread(&self, run_id: i64, thread_id: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE runs SET thread_id = ?1 WHERE id = ?2",
            params![thread_id, run_id],
        )?;
        Ok(())
    }

    pub fn add_run_tokens(&self, run_id: i64, tokens_in: i64, tokens_out: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE runs SET tokens_in = tokens_in + ?1, tokens_out = tokens_out + ?2 WHERE id = ?3",
            params![tokens_in.max(0), tokens_out.max(0), run_id],
        )?;
        Ok(())
    }

    pub fn finish_run(
        &self,
        run_id: i64,
        status: &str,
        summary: Option<&str>,
        error: Option<&str>,
    ) -> Result<()> {
        self.conn.execute(
            "UPDATE runs SET status = ?1, summary = ?2, error = ?3, finished_at = ?4 WHERE id = ?5",
            params![status, summary, error, now_unix(), run_id],
        )?;
        Ok(())
    }

    pub fn get_run(&self, id: i64) -> Result<Option<Run>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id, kind, status, thread_id, task_id, parent_run_id, model, summary,
                        tokens_in, tokens_out, error, started_at, finished_at
                 FROM runs WHERE id = ?1",
                [id],
                run_from_row,
            )
            .optional()?)
    }

    pub fn list_runs(&self, limit: usize) -> Result<Vec<Run>> {
        let limit = limit.clamp(1, 200) as i64;
        let mut stmt = self.conn.prepare(
            "SELECT id, kind, status, thread_id, task_id, parent_run_id, model, summary,
                    tokens_in, tokens_out, error, started_at, finished_at
             FROM runs ORDER BY id DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map([limit], run_from_row)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .context("failed to list runs")
    }

    pub fn tokens_today(&self, now: i64) -> Result<i64> {
        let day_start = now - now.rem_euclid(86_400);
        let total: Option<i64> = self.conn.query_row(
            "SELECT SUM(tokens_in + tokens_out) FROM runs WHERE started_at >= ?1",
            [day_start],
            |row| row.get(0),
        )?;
        Ok(total.unwrap_or(0))
    }

    // ----- approvals -----

    #[allow(clippy::too_many_arguments)]
    pub fn create_approval(
        &self,
        run_id: Option<i64>,
        thread_id: &str,
        task_id: Option<i64>,
        tool_call_id: &str,
        tool_name: &str,
        args: &Value,
        target: &str,
    ) -> Result<i64> {
        let inserted = self.conn.execute(
            "INSERT INTO approvals (run_id, thread_id, task_id, tool_call_id, tool_name, args,
                                    target, status, created_at)
             SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, 'pending', ?8
             WHERE NOT EXISTS (SELECT 1 FROM approvals
                               WHERE thread_id = ?2 AND status IN ('pending', 'executing'))",
            params![
                run_id,
                thread_id,
                task_id,
                tool_call_id,
                tool_name,
                serde_json::to_string(args)?,
                target,
                now_unix()
            ],
        )?;
        if inserted == 0 {
            bail!("thread '{thread_id}' already has an unresolved approval");
        }
        Ok(self.conn.last_insert_rowid())
    }

    pub fn get_approval(&self, id: i64) -> Result<Option<Approval>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id, run_id, thread_id, task_id, tool_call_id, tool_name, args, target,
                        status, created_at, decided_at, result
                 FROM approvals WHERE id = ?1",
                [id],
                approval_from_row,
            )
            .optional()?)
    }

    pub fn list_approvals(&self, status: Option<&str>) -> Result<Vec<Approval>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, run_id, thread_id, task_id, tool_call_id, tool_name, args, target,
                    status, created_at, decided_at, result
             FROM approvals
             WHERE (?1 IS NULL OR status = ?1)
             ORDER BY id DESC LIMIT 200",
        )?;
        let rows = stmt.query_map(params![status], approval_from_row)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .context("failed to list approvals")
    }

    /// Commit before executing the tool. A crash or cancellation must not make
    /// an action with an unknown outcome eligible for another attempt.
    pub(crate) fn claim_approval(&self, id: i64) -> Result<bool> {
        Ok(self.conn.execute(
            "UPDATE approvals SET status = 'executing' WHERE id = ?1 AND status = 'pending'",
            [id],
        )? == 1)
    }

    pub fn decide_approval(&self, id: i64, status: &str, result: Option<&str>) -> Result<bool> {
        if !matches!(status, "approved" | "rejected" | "expired") {
            bail!("invalid approval status {status:?}");
        }
        self.transition_approval(id, "pending", status, result)
    }

    fn transition_approval(
        &self,
        id: i64,
        expected: &str,
        status: &str,
        result: Option<&str>,
    ) -> Result<bool> {
        let changed = self.conn.execute(
            "UPDATE approvals SET status = ?1, result = ?2, decided_at = ?3
             WHERE id = ?4 AND status = ?5",
            params![status, result, now_unix(), id, expected],
        )?;
        Ok(changed > 0)
    }

    pub(crate) fn finish_approval(
        &self,
        approval: &Approval,
        approve: bool,
        result: &str,
    ) -> Result<Option<Approval>> {
        let (expected, status) = if approve {
            ("executing", "approved")
        } else {
            ("pending", "rejected")
        };
        let tx = self.conn.unchecked_transaction()?;
        if !self.transition_approval(approval.id, expected, status, Some(result))? {
            bail!("approval {} is no longer {expected}", approval.id);
        }
        self.add_audit(
            approval.run_id,
            Some(&approval.thread_id),
            &approval.tool_name,
            &approval.args,
            &approval.target,
            status,
            Some(result),
        )?;
        self.add_message(
            &approval.thread_id,
            "tool",
            Some(result),
            None,
            Some(&approval.tool_call_id),
        )?;
        // Legacy threads can have multiple requests. Only the final decision resumes the model.
        let remaining = self.pending_approval_for_thread(&approval.thread_id)?;
        tx.commit()?;
        Ok(remaining)
    }

    /// A thread cannot resume while its tool call has no recorded result.
    pub fn pending_approval_for_thread(&self, thread_id: &str) -> Result<Option<Approval>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id, run_id, thread_id, task_id, tool_call_id, tool_name, args, target,
                        status, created_at, decided_at, result
                 FROM approvals WHERE thread_id = ?1 AND status IN ('pending', 'executing')
                 ORDER BY id DESC LIMIT 1",
                [thread_id],
                approval_from_row,
            )
            .optional()?)
    }

    // ----- audit -----

    #[allow(clippy::too_many_arguments)]
    pub fn add_audit(
        &self,
        run_id: Option<i64>,
        thread_id: Option<&str>,
        tool: &str,
        args: &Value,
        target: &str,
        decision: &str,
        result: Option<&str>,
    ) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO audit_log (run_id, thread_id, tool, args, target, decision, result, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                run_id,
                thread_id,
                tool,
                serde_json::to_string(args)?,
                target,
                decision,
                result,
                now_unix()
            ],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn list_audit(&self, limit: usize) -> Result<Vec<AuditEntry>> {
        let limit = limit.clamp(1, 300) as i64;
        let mut stmt = self.conn.prepare(
            "SELECT id, run_id, thread_id, tool, args, target, decision, result, created_at
             FROM audit_log ORDER BY id DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map([limit], |row| {
            let args_text: String = row.get(4)?;
            let args = serde_json::from_str(&args_text).unwrap_or(Value::Null);
            Ok(AuditEntry {
                id: row.get(0)?,
                run_id: row.get(1)?,
                thread_id: row.get(2)?,
                tool: row.get(3)?,
                args,
                target: row.get(5)?,
                decision: row.get(6)?,
                result: row.get(7)?,
                created_at: row.get(8)?,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .context("failed to list audit log")
    }

    // ----- notifications -----

    pub fn add_notification(
        &self,
        kind: &str,
        title: &str,
        body: &str,
        run_id: Option<i64>,
        task_id: Option<i64>,
    ) -> Result<i64> {
        let title = title.trim();
        if title.is_empty() {
            bail!("notification title must not be empty");
        }
        self.conn.execute(
            "INSERT INTO notifications (kind, title, body, run_id, task_id, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![kind, title, body.trim(), run_id, task_id, now_unix()],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn list_notifications(&self, unread_only: bool, limit: usize) -> Result<Vec<Notification>> {
        let limit = limit.clamp(1, 200) as i64;
        let mut stmt = self.conn.prepare(
            "SELECT id, kind, title, body, read, run_id, task_id, created_at
             FROM notifications
             WHERE (?1 = 0 OR read = 0)
             ORDER BY id DESC LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![i64::from(unread_only), limit], |row| {
            Ok(Notification {
                id: row.get(0)?,
                kind: row.get(1)?,
                title: row.get(2)?,
                body: row.get(3)?,
                read: row.get::<_, i64>(4)? != 0,
                run_id: row.get(5)?,
                task_id: row.get(6)?,
                created_at: row.get(7)?,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .context("failed to list notifications")
    }

    pub fn mark_notification_read(&self, id: i64) -> Result<bool> {
        Ok(self
            .conn
            .execute("UPDATE notifications SET read = 1 WHERE id = ?1", [id])?
            > 0)
    }

    pub fn mark_all_notifications_read(&self) -> Result<usize> {
        Ok(self
            .conn
            .execute("UPDATE notifications SET read = 1 WHERE read = 0", [])?)
    }

    pub fn status_counts(&self) -> Result<StatusCounts> {
        let active_tasks: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM tasks WHERE status = 'active'",
            [],
            |row| row.get(0),
        )?;
        let pending_approvals: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM approvals WHERE status = 'pending'",
            [],
            |row| row.get(0),
        )?;
        let unread_notifications: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM notifications WHERE read = 0",
            [],
            |row| row.get(0),
        )?;
        Ok(StatusCounts {
            active_tasks,
            pending_approvals,
            unread_notifications,
        })
    }
}

fn task_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Task> {
    Ok(Task {
        id: row.get(0)?,
        title: row.get(1)?,
        description: row.get(2)?,
        schedule: row.get(3)?,
        status: row.get(4)?,
        next_run_at: row.get(5)?,
        last_run_at: row.get(6)?,
        created_at: row.get(7)?,
        updated_at: row.get(8)?,
    })
}

fn journal_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<JournalEntry> {
    Ok(JournalEntry {
        id: row.get(0)?,
        kind: row.get(1)?,
        content: row.get(2)?,
        tags: row.get(3)?,
        created_at: row.get(4)?,
    })
}

fn run_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Run> {
    Ok(Run {
        id: row.get(0)?,
        kind: row.get(1)?,
        status: row.get(2)?,
        thread_id: row.get(3)?,
        task_id: row.get(4)?,
        parent_run_id: row.get(5)?,
        model: row.get(6)?,
        summary: row.get(7)?,
        tokens_in: row.get(8)?,
        tokens_out: row.get(9)?,
        error: row.get(10)?,
        started_at: row.get(11)?,
        finished_at: row.get(12)?,
    })
}

fn approval_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Approval> {
    let args_text: String = row.get(6)?;
    let args = serde_json::from_str(&args_text).unwrap_or(Value::Null);
    Ok(Approval {
        id: row.get(0)?,
        run_id: row.get(1)?,
        thread_id: row.get(2)?,
        task_id: row.get(3)?,
        tool_call_id: row.get(4)?,
        tool_name: row.get(5)?,
        args,
        target: row.get(7)?,
        status: row.get(8)?,
        created_at: row.get(9)?,
        decided_at: row.get(10)?,
        result: row.get(11)?,
    })
}

/// Converts free-form user query text into a safe FTS5 MATCH expression.
pub fn build_fts_query(input: &str) -> Option<String> {
    let mut tokens: Vec<String> = Vec::new();
    let mut chars = input.chars().peekable();
    while let Some(&ch) = chars.peek() {
        if ch.is_whitespace() {
            chars.next();
            continue;
        }
        if ch == '"' {
            chars.next();
            let mut phrase = String::new();
            for c in chars.by_ref() {
                if c == '"' {
                    break;
                }
                phrase.push(c);
            }
            let phrase = phrase.trim();
            if !phrase.is_empty() {
                tokens.push(format!("\"{}\"", phrase.replace('"', "\"\"")));
            }
            continue;
        }
        let mut word = String::new();
        while let Some(&c) = chars.peek() {
            if c.is_whitespace() || c == '"' {
                break;
            }
            word.push(c);
            chars.next();
        }
        let prefix = word.ends_with('*');
        let word = word.trim_end_matches('*');
        if word.is_empty() {
            continue;
        }
        let escaped = word.replace('"', "\"\"");
        if prefix {
            tokens.push(format!("\"{escaped}\"*"));
        } else {
            tokens.push(format!("\"{escaped}\""));
        }
    }
    if tokens.is_empty() {
        None
    } else {
        Some(tokens.join(" "))
    }
}

fn escape_like(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

/// Convenience JSON value used by API handlers to describe a run or task.
pub fn json_string(value: &str) -> Value {
    json!(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrations_and_defaults_are_seeded() {
        let db = Database::open_in_memory().unwrap();
        assert_eq!(db.schema_version().unwrap(), SCHEMA_VERSION);
        assert_eq!(db.integrity_check().unwrap(), "ok");
        let settings = db.settings().unwrap();
        assert_eq!(settings.dot_name, "Aster");
        assert!(settings.proactive_enabled);
        assert_eq!(settings.max_tool_steps, 8);
        let rules = db.list_rules().unwrap();
        assert!(rules
            .iter()
            .any(|rule| rule.tool == "shell" && rule.decision == "ask"));
        assert!(rules.iter().any(|rule| rule.tool == "shell"
            && rule.pattern == "rm -rf *"
            && rule.decision == "block"));
        assert!(rules
            .iter()
            .any(|rule| rule.tool == "read_file" && rule.decision == "allow"));
    }

    #[test]
    fn v1_migration_preserves_history_and_reserves_old_task_ids() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("legacy.sqlite");
        let legacy = Database::new(Connection::open(&path).unwrap());
        legacy.configure().unwrap();
        legacy.conn.execute_batch(MIGRATION_V1).unwrap();
        legacy.conn.pragma_update(None, "user_version", 1).unwrap();
        let task = legacy.create_task("keep", "details", "every:60").unwrap();
        legacy
            .conn
            .execute_batch(
                "CREATE TABLE task_child (task_id INTEGER REFERENCES tasks(id) ON DELETE CASCADE);
             INSERT INTO task_child VALUES (1);",
            )
            .unwrap();
        legacy
            .add_message("task-48", "user", Some("legacy"), None, None)
            .unwrap();
        legacy
            .add_message("task-999-extra", "user", Some("unrelated"), None, None)
            .unwrap();
        let run = legacy
            .start_run("task", Some("task-17"), Some(17), None, "test")
            .unwrap();
        let approval = legacy
            .create_approval(
                Some(run),
                "task-33",
                Some(33),
                "call",
                "notify",
                &json!({}),
                "old",
            )
            .unwrap();
        drop(legacy);

        let db = Database::open(&path).unwrap();
        assert_eq!(db.schema_version().unwrap(), 2);
        assert_eq!(db.get_task(task.id).unwrap(), Some(task));
        assert_eq!(
            db.conn
                .query_row("SELECT task_id FROM task_child", [], |row| row
                    .get::<_, i64>(0))
                .unwrap(),
            1
        );
        assert!(db
            .conn
            .execute("INSERT INTO task_child VALUES (404)", [])
            .is_err());
        assert_eq!(
            db.thread_messages("task-48", 1).unwrap()[0]
                .content
                .as_deref(),
            Some("legacy")
        );
        assert_eq!(db.get_run(run).unwrap().unwrap().task_id, Some(17));
        assert_eq!(
            db.get_approval(approval).unwrap().unwrap().task_id,
            Some(33)
        );
        let fresh = db.create_task("fresh", "", "manual").unwrap();
        assert_eq!(fresh.id, 49);
        db.delete_task(fresh.id).unwrap();
        drop(db);
        let reopened = Database::open(&path).unwrap();
        assert!(reopened.create_task("new", "", "manual").unwrap().id > fresh.id);
    }

    #[test]
    fn v1_migration_reserves_orphaned_references_without_live_tasks() {
        for origin in [
            "runs",
            "approvals",
            "run thread",
            "approval thread",
            "notifications",
            "audit",
        ] {
            let mut db = Database::new(Connection::open_in_memory().unwrap());
            db.configure().unwrap();
            db.conn.execute_batch(MIGRATION_V1).unwrap();
            db.conn.pragma_update(None, "user_version", 1).unwrap();
            match origin {
                "runs" => db.start_run("task", None, Some(42), None, "test"),
                "approvals" => {
                    db.create_approval(None, "main", Some(42), "call", "notify", &json!({}), "")
                }
                "run thread" => db.start_run("chat", Some("task-42"), None, None, "test"),
                "approval thread" => {
                    db.create_approval(None, "task-42", None, "call", "notify", &json!({}), "")
                }
                "notifications" => db.add_notification("info", "old", "", None, Some(42)),
                _ => db.add_audit(
                    None,
                    Some("task-42"),
                    "notify",
                    &json!({}),
                    "",
                    "allow",
                    None,
                ),
            }
            .unwrap();
            db.migrate().unwrap();
            assert_eq!(
                db.create_task("new", "", "manual").unwrap().id,
                43,
                "{origin}"
            );
        }
    }

    #[test]
    fn v1_chat_approvals_reserve_their_target_ids() {
        for tool in ["delete_task", "update_task"] {
            let mut db = Database::new(Connection::open_in_memory().unwrap());
            db.conn.execute_batch(MIGRATION_V1).unwrap();
            db.conn.pragma_update(None, "user_version", 1).unwrap();
            let task = db.create_task("old", "", "manual").unwrap();
            db.create_approval(
                None,
                "main",
                None,
                "call",
                tool,
                &json!({"id":task.id}),
                "old",
            )
            .unwrap();
            db.delete_task(task.id).unwrap();
            db.migrate().unwrap();
            let fresh = db.create_task("new", "", "manual").unwrap();
            assert!(fresh.id > task.id, "{tool} reused the deleted task ID");
        }
    }

    #[test]
    fn a_second_writer_cannot_queue_another_unresolved_action() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent.sqlite");
        let first = Database::open(&path).unwrap();
        let second = Database::open(&path).unwrap();
        let queue = |db: &Database, thread| {
            db.create_approval(None, thread, None, "call", "notify", &json!({}), "test")
        };
        let action = queue(&first, "main").unwrap();
        assert!(queue(&second, "main").is_err());
        first.claim_approval(action).unwrap();
        assert!(queue(&second, "main").is_err());
        assert!(queue(&second, "other").is_ok());
        first
            .finish_approval(&first.get_approval(action).unwrap().unwrap(), true, "done")
            .unwrap();
        assert!(queue(&second, "main").is_ok());
    }

    #[tokio::test]
    async fn heartbeat_uses_the_interval_committed_while_waiting_for_a_writer() {
        thread_local! {
            static WRITER: std::cell::RefCell<Option<Database>> = const { std::cell::RefCell::new(None) };
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent.sqlite");
        let mut db = Database::open(&path).unwrap();
        let writer = Database::open(&path).unwrap();
        writer.conn.execute_batch("BEGIN IMMEDIATE").unwrap();
        writer.set_setting("proactive_interval_secs", "60").unwrap();
        writer.set_setting("next_proactive_at", "0").unwrap();
        WRITER.replace(Some(writer));
        db.conn
            .busy_handler(Some(|_| {
                WRITER
                    .take()
                    .is_some_and(|writer| writer.conn.execute_batch("COMMIT").is_ok())
            }))
            .unwrap();
        let model = crate::model::ModelClient::new(crate::model::ModelConfig {
            base_url: "http://127.0.0.1:0/v1".into(),
            model: "test".into(),
            api_key_env: "ALWAYSDESK_TEST_SURELY_UNSET".into(),
            timeout_secs: 1,
        })
        .unwrap();
        let report = crate::scheduler::tick(&db, &model, dir.path(), 1000)
            .await
            .unwrap();
        assert!(!report.ran_proactive);
        assert_eq!(report.next_proactive_at, Some(1060));
        assert_eq!(
            db.get_setting("next_proactive_at").unwrap().as_deref(),
            Some("1060")
        );
    }

    #[test]
    fn deleted_task_ids_are_not_reused_even_without_history() {
        let db = Database::open_in_memory().unwrap();
        let first = db.create_task("first", "", "manual").unwrap();
        db.delete_task(first.id).unwrap();
        assert!(db.create_task("second", "", "manual").unwrap().id > first.id);
    }

    #[test]
    fn settings_validation_failure_leaves_schedule_and_other_fields_intact() {
        let db = Database::open_in_memory().unwrap();
        db.set_setting("next_proactive_at", "12345").unwrap();
        let before = db.settings().unwrap();
        assert!(db
            .update_settings(&SettingsPatch {
                dot_name: Some("partial".into()),
                proactive_interval_secs: Some(30),
                max_tool_steps: Some(0),
                ..Default::default()
            })
            .is_err());
        assert_eq!(db.settings().unwrap(), before);
        assert_eq!(
            db.get_setting("next_proactive_at").unwrap().as_deref(),
            Some("12345")
        );
    }

    #[test]
    fn settings_schedule_write_failure_rolls_back_the_patch() {
        let db = Database::open_in_memory().unwrap();
        db.set_setting("next_proactive_at", "12345").unwrap();
        let before = db.settings().unwrap();
        db.conn.execute_batch(
            "CREATE TRIGGER fail_schedule BEFORE UPDATE ON settings WHEN NEW.key = 'next_proactive_at'
             BEGIN SELECT RAISE(ABORT, 'schedule unavailable'); END;",
        ).unwrap();
        assert!(db
            .update_settings(&SettingsPatch {
                dot_name: Some("partial".into()),
                proactive_interval_secs: Some(30),
                ..Default::default()
            })
            .is_err());
        assert_eq!(db.settings().unwrap(), before);
        assert_eq!(
            db.get_setting("next_proactive_at").unwrap().as_deref(),
            Some("12345")
        );
    }

    #[test]
    fn settings_only_reset_the_schedule_when_interval_changes() {
        let db = Database::open_in_memory().unwrap();
        db.set_setting("next_proactive_at", "12345").unwrap();
        let mut patch = SettingsPatch {
            dot_name: Some("Nova".into()),
            proactive_interval_secs: Some(db.settings().unwrap().proactive_interval_secs),
            ..Default::default()
        };
        db.update_settings(&patch).unwrap();
        assert_eq!(
            db.get_setting("next_proactive_at").unwrap().as_deref(),
            Some("12345")
        );
        patch.proactive_interval_secs = Some(30);
        db.update_settings(&patch).unwrap();
        assert_eq!(
            db.get_setting("next_proactive_at").unwrap().as_deref(),
            Some("0")
        );
    }

    #[test]
    fn settings_validation_and_updates() {
        let db = Database::open_in_memory().unwrap();
        let updated = db
            .update_settings(&SettingsPatch {
                dot_name: Some("Nova".into()),
                proactive_enabled: Some(false),
                proactive_interval_secs: Some(120),
                daily_token_budget: Some(5000),
                max_tool_steps: Some(5),
                persona: Some("Be concise.".into()),
            })
            .unwrap();
        assert_eq!(updated.dot_name, "Nova");
        assert!(!updated.proactive_enabled);
        assert_eq!(updated.proactive_interval_secs, 120);
        assert_eq!(updated.daily_token_budget, 5000);
        assert_eq!(updated.max_tool_steps, 5);
        assert!(db
            .update_settings(&SettingsPatch {
                dot_name: Some(" ".into()),
                ..Default::default()
            })
            .is_err());
        assert!(db
            .update_settings(&SettingsPatch {
                max_tool_steps: Some(0),
                ..Default::default()
            })
            .is_err());
    }

    #[test]
    fn messages_roundtrip_and_tool_calls() {
        let db = Database::open_in_memory().unwrap();
        db.add_message("main", "user", Some("hello"), None, None)
            .unwrap();
        let calls = json!([{"id": "call_1", "type": "function", "function": {"name": "list_tasks", "arguments": "{}"}}]);
        db.add_message("main", "assistant", None, Some(&calls), None)
            .unwrap();
        db.add_message("main", "tool", Some("[]"), None, Some("call_1"))
            .unwrap();
        let messages = db.thread_messages("main", 10).unwrap();
        assert_eq!(messages.len(), 3);
        assert_eq!(messages[1].role, "assistant");
        assert_eq!(messages[1].tool_calls.as_ref().unwrap()[0]["id"], "call_1");
        assert_eq!(messages[2].tool_call_id.as_deref(), Some("call_1"));
    }

    #[test]
    fn tasks_scheduling_and_updates() {
        let db = Database::open_in_memory().unwrap();
        let task = db
            .create_task("Check news", "Watch for updates", "every:60")
            .unwrap();
        assert_eq!(task.status, "active");
        assert!(task.next_run_at.is_some());
        assert!(db.due_tasks(now_unix() + 3600).unwrap().len() == 1);
        let paused = db
            .update_task(
                task.id,
                &TaskPatch {
                    status: Some("paused".into()),
                    ..Default::default()
                },
            )
            .unwrap()
            .unwrap();
        assert_eq!(paused.status, "paused");
        assert!(paused.next_run_at.is_none());
        assert!(db.due_tasks(now_unix() + 3600).unwrap().is_empty());
        let resumed = db
            .update_task(
                task.id,
                &TaskPatch {
                    status: Some("active".into()),
                    ..Default::default()
                },
            )
            .unwrap()
            .unwrap();
        assert!(resumed.next_run_at.is_some());
        assert!(db.delete_task(task.id).unwrap());
        assert!(db.get_task(task.id).unwrap().is_none());
        assert!(db.create_task("x", "", "sometimes").is_err());
        assert_eq!(normalize_schedule("manual").unwrap(), "manual");
        assert_eq!(normalize_schedule("every:5").unwrap(), "every:5");
    }

    #[test]
    fn journal_fts_search_and_fallback() {
        let db = Database::open_in_memory().unwrap();
        let entry = db
            .add_journal(
                "preference",
                "User prefers concise bullet summaries about Rust projects",
                &["rust".into(), "style".into()],
            )
            .unwrap();
        assert_eq!(entry.kind, "preference");
        assert_eq!(entry.tags, "rust,style");
        let hits = db.search_journal("summaries", 10).unwrap();
        assert_eq!(hits.len(), 1);
        let hits = db.search_journal("rust", 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(db.search_journal("nonexistentterm", 10).unwrap().len(), 0);
        let hits = db.search_journal("concise bullet", 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert!(db.delete_journal(entry.id).unwrap());
        assert!(db.search_journal("summaries", 10).unwrap().is_empty());
        assert!(db.add_journal("note", "   ", &[]).is_err());
    }

    #[test]
    fn rules_upsert_and_delete() {
        let db = Database::open_in_memory().unwrap();
        let rule = db
            .upsert_rule("shell", "git status*", "allow", "read-only git")
            .unwrap();
        assert_eq!(rule.decision, "allow");
        let updated = db
            .upsert_rule("shell", "git status*", "block", "changed")
            .unwrap();
        assert_eq!(updated.id, rule.id);
        assert_eq!(updated.decision, "block");
        assert!(db.upsert_rule("shell", "*", "maybe", "").is_err());
        assert_eq!(
            db.list_rules()
                .unwrap()
                .iter()
                .filter(|r| r.tool == "shell" && r.pattern == "git status*")
                .count(),
            1
        );
        assert!(db.delete_rule(rule.id).unwrap());
        assert!(!db.delete_rule(rule.id).unwrap());
    }

    #[test]
    fn approvals_and_notifications_and_counts() {
        let db = Database::open_in_memory().unwrap();
        let run_id = db
            .start_run("chat", Some("main"), None, None, "test-model")
            .unwrap();
        let approval_id = db
            .create_approval(
                Some(run_id),
                "main",
                None,
                "call_1",
                "shell",
                &json!({"command": "echo hi"}),
                "echo hi",
            )
            .unwrap();
        let pending = db.pending_approval_for_thread("main").unwrap().unwrap();
        assert_eq!(pending.id, approval_id);
        assert!(db
            .decide_approval(approval_id, "approved", Some("hi"))
            .unwrap());
        assert!(!db.decide_approval(approval_id, "rejected", None).unwrap());
        assert!(db.pending_approval_for_thread("main").unwrap().is_none());

        db.add_notification("finding", "Found something", "Details", Some(run_id), None)
            .unwrap();
        assert_eq!(db.list_notifications(false, 10).unwrap().len(), 1);
        assert_eq!(db.list_notifications(true, 10).unwrap().len(), 1);
        let counts = db.status_counts().unwrap();
        assert_eq!(counts.pending_approvals, 0);
        assert_eq!(counts.unread_notifications, 1);
        assert_eq!(db.mark_all_notifications_read().unwrap(), 1);
        assert!(db.list_notifications(true, 10).unwrap().is_empty());
    }

    #[test]
    fn runs_and_token_totals() {
        let db = Database::open_in_memory().unwrap();
        let run_id = db
            .start_run("proactive", Some("proactive-1"), None, None, "test-model")
            .unwrap();
        db.add_run_tokens(run_id, 100, 50).unwrap();
        db.add_run_tokens(run_id, 10, 5).unwrap();
        db.finish_run(run_id, "completed", Some("done"), None)
            .unwrap();
        let run = db.get_run(run_id).unwrap().unwrap();
        assert_eq!(run.tokens_in, 110);
        assert_eq!(run.tokens_out, 55);
        assert_eq!(run.status, "completed");
        assert_eq!(db.tokens_today(now_unix()).unwrap(), 165);
        assert_eq!(db.tokens_today(now_unix() + 86_400 * 2).unwrap(), 0);
    }

    #[test]
    fn audit_log_roundtrip() {
        let db = Database::open_in_memory().unwrap();
        db.add_audit(
            Some(1),
            Some("main"),
            "fetch_url",
            &json!({"url": "https://example.com"}),
            "https://example.com",
            "allowed",
            Some("ok"),
        )
        .unwrap();
        let audit = db.list_audit(10).unwrap();
        assert_eq!(audit.len(), 1);
        assert_eq!(audit[0].tool, "fetch_url");
        assert_eq!(audit[0].decision, "allowed");
        assert_eq!(audit[0].args["url"], "https://example.com");
    }
}
