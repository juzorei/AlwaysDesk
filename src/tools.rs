//! Tool definitions, argument targets and execution for AlwaysDesk.
//!
//! All tools are local and synchronous except `spawn_subagent` (which runs a
//! nested read-only agent loop) and `fetch_url` / `shell` (async I/O).

use crate::agent;
use crate::db::{Database, TaskPatch};
use crate::model::ModelClient;
use anyhow::{anyhow, bail, Context, Result};
use ego_tree::NodeRef;
use futures_util::StreamExt;
use scraper::node::Node;
use scraper::{Html, Selector};
use serde_json::{json, Value};
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::process::Command;

pub const ALL_TOOLS: &[&str] = &[
    "remember",
    "search_journal",
    "list_tasks",
    "create_task",
    "update_task",
    "delete_task",
    "list_files",
    "read_file",
    "write_file",
    "delete_file",
    "shell",
    "fetch_url",
    "spawn_subagent",
    "notify",
];

/// Tools permitted during proactive background research (read-only externally
/// and internal planning/memory tools only).
pub const PROACTIVE_TOOLS: &[&str] = &[
    "remember",
    "search_journal",
    "list_tasks",
    "create_task",
    "update_task",
    "list_files",
    "read_file",
    "fetch_url",
    "spawn_subagent",
    "notify",
];

const MAX_READ_FILE_BYTES: u64 = 200_000;
const MAX_WRITE_FILE_BYTES: usize = 1_000_000;
const MAX_FETCH_BYTES: usize = 1_000_000;
const MAX_FETCH_TEXT_CHARS: usize = 12_000;
const MAX_SHELL_OUTPUT_CHARS: usize = 20_000;
const SHELL_TIMEOUT_SECS: u64 = 30;

pub struct ToolContext<'a> {
    pub db: &'a Database,
    pub workspace: &'a Path,
    pub model: &'a ModelClient,
    pub thread_id: &'a str,
    pub task_id: Option<i64>,
    pub run_id: i64,
    pub depth: u8,
}

pub fn tool_specs() -> Value {
    let specs = [
        ("remember", "Save a concise note, preference, fact or observation to the dot's persistent local journal. Use this to remember user preferences and useful findings across sessions.", json!({"content": {"type": "string", "description": "Text to remember."}, "kind": {"type": "string", "enum": ["note", "preference", "fact", "observation"], "description": "Entry kind (default note)."}, "tags": {"type": "array", "items": {"type": "string"}, "description": "Optional short tags."}}), vec!["content"]),
        ("search_journal", "Search the dot's persistent journal by keywords, phrases or prefix*. Returns matching entries with ids and timestamps.", json!({"query": {"type": "string", "description": "Search query; an empty query lists recent entries."}, "limit": {"type": "integer", "minimum": 1, "maximum": 20, "default": 8}}), vec![]),
        ("list_tasks", "List background tasks. Optionally filter by status: active, paused, done or waiting_approval.", json!({"status": {"type": "string", "description": "Optional status filter."}}), vec![]),
        ("create_task", "Create a background task. schedule is 'manual' or 'every:<seconds>' (minimum 1 second, maximum 30 days). Recurring tasks run automatically in the background.", json!({"title": {"type": "string"}, "description": {"type": "string", "description": "What to do on each run."}, "schedule": {"type": "string", "description": "manual or every:<seconds>", "default": "manual"}}), vec!["title"]),
        ("update_task", "Update a task's title, description, schedule or status (active, paused, done).", json!({"id": {"type": "integer", "minimum": 1}, "title": {"type": "string"}, "description": {"type": "string"}, "schedule": {"type": "string"}, "status": {"type": "string", "enum": ["active", "paused", "done"]}}), vec!["id"]),
        ("delete_task", "Delete a task permanently. Requires approval by default.", json!({"id": {"type": "integer", "minimum": 1}}), vec!["id"]),
        ("list_files", "List files and directories inside the workspace directory (read-only).", json!({"path": {"type": "string", "description": "Optional relative subdirectory."}}), vec![]),
        ("read_file", "Read a UTF-8 text file inside the workspace directory.", json!({"path": {"type": "string", "description": "Path relative to the workspace root."}}), vec!["path"]),
        ("write_file", "Create or overwrite a UTF-8 file inside the workspace directory. Requires approval by default.", json!({"path": {"type": "string", "description": "Path relative to the workspace root."}, "content": {"type": "string"}}), vec!["path", "content"]),
        ("delete_file", "Delete a file inside the workspace directory. Requires approval by default.", json!({"path": {"type": "string", "description": "Path relative to the workspace root."}}), vec!["path"]),
        ("shell", "Run a shell command in the workspace directory (cmd /C on Windows, sh -c on Linux). Requires approval by default; output is capped and the timeout is 30 seconds.", json!({"command": {"type": "string"}}), vec!["command"]),
        ("fetch_url", "Fetch a public HTTP(S) page and return its status, title and extracted visible text. Responses are capped at 1 MB.", json!({"url": {"type": "string"}}), vec!["url"]),
        ("spawn_subagent", "Run a short-lived read-only specialist subagent that works on a focused subtask and returns its findings. Roles: researcher (web + notes), analyst (notes + tasks + files), critic (reviews plans/drafts with notes/files).", json!({"role": {"type": "string", "enum": ["researcher", "analyst", "critic"]}, "task": {"type": "string", "description": "Focused question or subtask for the subagent."}}), vec!["role", "task"]),
        ("notify", "Send the user an in-app notification about an important finding, result or question. Use sparingly.", json!({"title": {"type": "string"}, "body": {"type": "string"}}), vec!["title"]),
    ];
    Value::Array(
        specs
            .into_iter()
            .map(|(name, description, properties, required)| {
                let required: Vec<Value> = required
                    .into_iter()
                    .map(|key| Value::String(key.to_string()))
                    .collect();
                json!({
                    "type": "function",
                    "function": {
                        "name": name,
                        "description": description,
                        "parameters": {
                            "type": "object",
                            "properties": properties,
                            "required": required,
                            "additionalProperties": false
                        }
                    }
                })
            })
            .collect(),
    )
}

pub fn tool_specs_for(allowed: &[&str]) -> Value {
    let all = tool_specs();
    let filtered: Vec<Value> = all
        .as_array()
        .map(|specs| {
            specs
                .iter()
                .filter(|spec| {
                    spec["function"]["name"]
                        .as_str()
                        .is_some_and(|name| allowed.contains(&name))
                })
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    Value::Array(filtered)
}

/// Returns the tool subset for a subagent role, or `None` for unknown roles.
pub fn subagent_tools(role: &str) -> Option<&'static [&'static str]> {
    match role.trim().to_ascii_lowercase().as_str() {
        "researcher" => Some(&[
            "search_journal",
            "remember",
            "list_files",
            "read_file",
            "fetch_url",
        ]),
        "analyst" => Some(&[
            "search_journal",
            "remember",
            "list_tasks",
            "list_files",
            "read_file",
        ]),
        "critic" => Some(&["search_journal", "list_files", "read_file"]),
        _ => None,
    }
}

pub fn parse_arguments(raw: &str) -> std::result::Result<Value, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(json!({}));
    }
    let value: Value = serde_json::from_str(trimmed)
        .map_err(|err| format!("invalid tool arguments JSON: {err}"))?;
    if !value.is_object() {
        return Err("tool arguments must be a JSON object".to_string());
    }
    Ok(value)
}

/// Extracts the string a rule pattern is matched against for a given tool.
pub fn target_for(tool: &str, args: &Value) -> String {
    let string_field = |key: &str| {
        args.get(key)
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string()
    };
    match tool {
        "shell" => string_field("command"),
        "read_file" | "write_file" | "delete_file" | "list_files" => string_field("path"),
        "fetch_url" => string_field("url"),
        "create_task" => string_field("title"),
        "update_task" | "delete_task" => args
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|title| !title.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| args.get("id").map(|id| id.to_string()).unwrap_or_default()),
        "spawn_subagent" => string_field("role"),
        "remember" => string_field("content"),
        "search_journal" => string_field("query"),
        "notify" => string_field("title"),
        "list_tasks" => string_field("status"),
        _ => String::new(),
    }
}

fn required_string(args: &Value, key: &str) -> Result<String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .ok_or_else(|| anyhow!("missing or empty string argument '{key}'"))
}

fn optional_string(args: &Value, key: &str) -> Option<String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn required_id(args: &Value, key: &str) -> Result<i64> {
    let id = args
        .get(key)
        .and_then(Value::as_i64)
        .ok_or_else(|| anyhow!("missing integer argument '{key}'"))?;
    if id < 1 {
        bail!("argument '{key}' must be at least 1");
    }
    Ok(id)
}

fn limit_arg(args: &Value, default: usize, min: usize, max: usize) -> usize {
    args.get("limit")
        .and_then(Value::as_u64)
        .map(|value| (value as usize).clamp(min, max))
        .unwrap_or(default)
}

pub async fn execute_tool(ctx: &ToolContext<'_>, name: &str, args: &Value) -> Result<String> {
    match name {
        "remember" => {
            let content = required_string(args, "content")?;
            if content.len() > 8000 {
                bail!("content must be at most 8000 bytes");
            }
            let kind = optional_string(args, "kind").unwrap_or_else(|| "note".to_string());
            let tags: Vec<String> = args
                .get("tags")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::trim)
                        .filter(|tag| !tag.is_empty())
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            let entry = ctx.db.add_journal(&kind, &content, &tags)?;
            Ok(serde_json::to_string(&json!({
                "id": entry.id,
                "kind": entry.kind,
                "tags": entry.tags,
                "status": "saved"
            }))?)
        }
        "search_journal" => {
            let query = args
                .get("query")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let limit = limit_arg(args, 8, 1, 20);
            let entries = ctx.db.search_journal(query, limit)?;
            Ok(serde_json::to_string(&json!({
                "query": query,
                "count": entries.len(),
                "entries": entries
            }))?)
        }
        "list_tasks" => {
            let status = optional_string(args, "status");
            let tasks = ctx.db.list_tasks(status.as_deref())?;
            Ok(serde_json::to_string(&json!({
                "count": tasks.len(),
                "tasks": tasks
            }))?)
        }
        "create_task" => {
            let title = required_string(args, "title")?;
            let description = optional_string(args, "description").unwrap_or_default();
            let schedule =
                optional_string(args, "schedule").unwrap_or_else(|| "manual".to_string());
            let task = ctx.db.create_task(&title, &description, &schedule)?;
            Ok(serde_json::to_string(&task)?)
        }
        "update_task" => {
            let id = required_id(args, "id")?;
            let patch = TaskPatch {
                title: optional_string(args, "title"),
                description: optional_string(args, "description"),
                schedule: optional_string(args, "schedule"),
                status: optional_string(args, "status"),
            };
            let Some(task) = ctx.db.update_task(id, &patch)? else {
                bail!("task {id} not found");
            };
            Ok(serde_json::to_string(&task)?)
        }
        "delete_task" => {
            let id = required_id(args, "id")?;
            if !ctx.db.delete_task(id)? {
                bail!("task {id} not found");
            }
            Ok(json!({"deleted": id}).to_string())
        }
        "list_files" => {
            let root = ensure_workspace(ctx.workspace)?;
            let raw = args.get("path").and_then(Value::as_str).unwrap_or("");
            let dir = resolve_directory(&root, raw)?;
            let relative = relative_display(&root, &dir);
            let mut entries = Vec::new();
            for entry in std::fs::read_dir(&dir)
                .with_context(|| format!("failed to list {}", dir.display()))?
                .take(200)
            {
                let entry = entry?;
                let name = entry.file_name().to_string_lossy().to_string();
                if name.starts_with('.') {
                    continue;
                }
                let file_type = entry.file_type()?;
                if file_type.is_symlink() {
                    continue;
                }
                if file_type.is_dir() {
                    entries.push(json!({"name": name, "type": "dir"}));
                } else if file_type.is_file() {
                    let size = entry.metadata().map(|meta| meta.len()).unwrap_or(0);
                    entries.push(json!({"name": name, "type": "file", "size": size}));
                }
            }
            entries.sort_by(|left, right| {
                let left_dir = left["type"] == "dir";
                let right_dir = right["type"] == "dir";
                right_dir
                    .cmp(&left_dir)
                    .then_with(|| left["name"].as_str().cmp(&right["name"].as_str()))
            });
            Ok(json!({"path": relative, "count": entries.len(), "entries": entries}).to_string())
        }
        "read_file" => {
            let root = ensure_workspace(ctx.workspace)?;
            let raw = required_string(args, "path")?;
            let file = resolve_existing_file(&root, &raw)?;
            let metadata = std::fs::metadata(&file)?;
            let truncated = metadata.len() > MAX_READ_FILE_BYTES;
            let mut content = Vec::new();
            let mut handle = std::fs::File::open(&file)?;
            std::io::Read::read_to_end(
                &mut std::io::Read::take(&mut handle, MAX_READ_FILE_BYTES),
                &mut content,
            )?;
            if content.contains(&0) {
                bail!("file appears to be binary; refusing to read as UTF-8 text");
            }
            Ok(json!({
                "path": raw,
                "size": metadata.len(),
                "truncated": truncated,
                "content": String::from_utf8_lossy(&content)
            })
            .to_string())
        }
        "write_file" => {
            let root = ensure_workspace(ctx.workspace)?;
            let raw = required_string(args, "path")?;
            let content = args
                .get("content")
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow!("missing string argument 'content'"))?;
            if content.len() > MAX_WRITE_FILE_BYTES {
                bail!("content exceeds the 1 MB workspace file limit");
            }
            let target = resolve_write_file(&root, &raw)?;
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)?;
                let canonical_parent = std::fs::canonicalize(parent)?;
                if !canonical_parent.starts_with(&root) {
                    bail!("path escapes workspace");
                }
            }
            if target.exists() && target.is_dir() {
                bail!("target path is a directory");
            }
            std::fs::write(&target, content.as_bytes())
                .with_context(|| format!("failed to write {raw}"))?;
            Ok(json!({"path": raw, "bytes_written": content.len()}).to_string())
        }
        "delete_file" => {
            let root = ensure_workspace(ctx.workspace)?;
            let raw = required_string(args, "path")?;
            let file = resolve_existing_file(&root, &raw)?;
            std::fs::remove_file(&file).with_context(|| format!("failed to delete {raw}"))?;
            Ok(json!({"deleted": raw}).to_string())
        }
        "shell" => {
            let command = required_string(args, "command")?;
            if command.len() > 4000 {
                bail!("shell command must be at most 4000 bytes");
            }
            let root = ensure_workspace(ctx.workspace)?;
            let output = run_shell_command(&command, &root).await?;
            Ok(output.to_string())
        }
        "fetch_url" => {
            let url = required_string(args, "url")?;
            let result = fetch_url(&url).await?;
            Ok(result.to_string())
        }
        "spawn_subagent" => {
            let role = required_string(args, "role")?.to_ascii_lowercase();
            let task = required_string(args, "task")?;
            if ctx.depth > 0 {
                bail!("subagents cannot spawn other subagents");
            }
            if task.len() > 4000 {
                bail!("subagent task must be at most 4000 bytes");
            }
            let tools = subagent_tools(&role).ok_or_else(|| {
                anyhow!("unknown subagent role '{role}'; expected researcher, analyst or critic")
            })?;
            let outcome = Box::pin(agent::run_subagent(
                ctx.db,
                ctx.model,
                ctx.workspace,
                &role,
                &task,
                ctx.run_id,
                tools,
            ))
            .await?;
            Ok(json!({
                "role": role,
                "run_id": outcome.run_id,
                "tokens": outcome.tokens_in + outcome.tokens_out,
                "summary": outcome.summary
            })
            .to_string())
        }
        "notify" => {
            let title = required_string(args, "title")?;
            if title.chars().count() > 200 {
                bail!("notification title must be at most 200 characters");
            }
            let body = args
                .get("body")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            if body.len() > 8000 {
                bail!("notification body must be at most 8000 bytes");
            }
            let id =
                ctx.db
                    .add_notification("finding", &title, body, Some(ctx.run_id), ctx.task_id)?;
            Ok(json!({"id": id, "status": "notified"}).to_string())
        }
        other => bail!("unknown tool '{other}'"),
    }
}

pub fn ensure_workspace(root: &Path) -> Result<PathBuf> {
    std::fs::create_dir_all(root)
        .with_context(|| format!("failed to create workspace {}", root.display()))?;
    std::fs::canonicalize(root)
        .with_context(|| format!("failed to resolve workspace {}", root.display()))
}

fn safe_relative(root: &Path, raw: &str) -> Result<PathBuf> {
    let trimmed = raw.trim();
    let path = Path::new(trimmed);
    if path.is_absolute() {
        bail!("path must be relative to the workspace");
    }
    for component in path.components() {
        match component {
            Component::Normal(_) | Component::CurDir => {}
            _ => bail!("path must not contain '..' or a path prefix"),
        }
    }
    Ok(root.join(path))
}

fn relative_display(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .map(|relative| relative.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|_| ".".to_string())
}

fn resolve_directory(root: &Path, raw: &str) -> Result<PathBuf> {
    if raw.trim().is_empty() || raw.trim() == "." {
        return Ok(root.to_path_buf());
    }
    let target = safe_relative(root, raw)?;
    let canonical =
        std::fs::canonicalize(&target).with_context(|| format!("directory not found: {raw}"))?;
    if !canonical.starts_with(root) {
        bail!("path escapes workspace");
    }
    if !canonical.is_dir() {
        bail!("path is not a directory");
    }
    Ok(canonical)
}

fn resolve_existing_file(root: &Path, raw: &str) -> Result<PathBuf> {
    let target = safe_relative(root, raw)?;
    let canonical =
        std::fs::canonicalize(&target).with_context(|| format!("file not found: {raw}"))?;
    if !canonical.starts_with(root) {
        bail!("path escapes workspace");
    }
    if !canonical.is_file() {
        bail!("path is not a regular file");
    }
    Ok(canonical)
}

fn resolve_write_file(root: &Path, raw: &str) -> Result<PathBuf> {
    let target = safe_relative(root, raw)?;
    if let Ok(canonical) = std::fs::canonicalize(&target) {
        if !canonical.starts_with(root) {
            bail!("path escapes workspace");
        }
        if !canonical.is_file() {
            bail!("target path is not a regular file");
        }
    }
    Ok(target)
}

async fn run_shell_command(command: &str, workspace: &Path) -> Result<Value> {
    #[cfg(windows)]
    let mut cmd = {
        use std::os::windows::process::CommandExt;
        let mut cmd = Command::new("cmd");
        cmd.arg("/C");
        cmd.as_std_mut().raw_arg(command);
        cmd
    };
    #[cfg(not(windows))]
    let mut cmd = {
        let mut cmd = Command::new("sh");
        cmd.arg("-c").arg(command);
        cmd
    };
    cmd.kill_on_drop(true)
        .current_dir(workspace)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let child = cmd.spawn().context("failed to start shell command")?;
    let output = match tokio::time::timeout(
        Duration::from_secs(SHELL_TIMEOUT_SECS),
        child.wait_with_output(),
    )
    .await
    {
        Ok(result) => result.context("shell command failed")?,
        Err(_) => bail!("shell command timed out after {SHELL_TIMEOUT_SECS} seconds"),
    };
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    let (stdout, stdout_truncated) = truncate_chars(&stdout, MAX_SHELL_OUTPUT_CHARS);
    let (stderr, stderr_truncated) = truncate_chars(&stderr, MAX_SHELL_OUTPUT_CHARS);
    Ok(json!({
        "exit_code": output.status.code(),
        "stdout": stdout,
        "stderr": stderr,
        "stdout_truncated": stdout_truncated,
        "stderr_truncated": stderr_truncated
    }))
}

pub async fn fetch_url(raw_url: &str) -> Result<Value> {
    let url = reqwest::Url::parse(raw_url).with_context(|| format!("invalid URL {raw_url:?}"))?;
    if !matches!(url.scheme(), "http" | "https") {
        bail!("only http and https URLs are supported");
    }
    if !url.username().is_empty() || url.password().is_some() {
        bail!("URLs with embedded credentials are not allowed");
    }
    if url.host_str().is_none() {
        bail!("URL has no host");
    }
    let client = reqwest::Client::builder()
        .user_agent(concat!("alwaysdesk/", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(20))
        .redirect(reqwest::redirect::Policy::limited(5))
        .build()
        .context("failed to build HTTP client")?;
    let response = client
        .get(url.clone())
        .send()
        .await
        .with_context(|| format!("request to {raw_url} failed"))?;
    let status = response.status().as_u16();
    let final_url = response.url().to_string();
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_string();
    let mut bytes = Vec::new();
    let mut truncated = false;
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.context("failed to read response body")?;
        if bytes.len() + chunk.len() > MAX_FETCH_BYTES {
            let remaining = MAX_FETCH_BYTES.saturating_sub(bytes.len());
            bytes.extend_from_slice(&chunk[..remaining]);
            truncated = true;
            break;
        }
        bytes.extend_from_slice(&chunk);
    }
    let body = String::from_utf8_lossy(&bytes).to_string();
    let media_type = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let (title, text) = if matches!(
        media_type.as_str(),
        "text/html" | "application/xhtml+xml" | "text/xhtml" | ""
    ) {
        let (title, text) = extract_html_text(&body);
        (title, text)
    } else {
        (None, collapse_whitespace(&body))
    };
    let (text, text_truncated) = truncate_chars(&text, MAX_FETCH_TEXT_CHARS);
    Ok(json!({
        "url": raw_url,
        "final_url": final_url,
        "status": status,
        "content_type": content_type,
        "title": title,
        "text": text,
        "body_truncated": truncated,
        "text_truncated": text_truncated
    }))
}

pub fn extract_html_text(html: &str) -> (Option<String>, String) {
    let document = Html::parse_document(html);
    let title = Selector::parse("title").ok().and_then(|selector| {
        document.select(&selector).next().map(|element| {
            let text = collapse_whitespace(&element.text().collect::<Vec<_>>().join(" "));
            text.trim().to_string()
        })
    });
    let title = title.filter(|text| !text.is_empty());
    let root = Selector::parse("body")
        .ok()
        .and_then(|selector| document.select(&selector).next())
        .map(|element| element.id());
    let mut raw = String::new();
    if let Some(root_id) = root {
        let node = document.tree.get(root_id);
        if let Some(node) = node {
            collect_visible_text(node, &mut raw);
        }
    } else {
        collect_visible_text(document.tree.root(), &mut raw);
    }
    (title, collapse_whitespace(&raw).trim().to_string())
}

fn collect_visible_text(node: NodeRef<'_, Node>, out: &mut String) {
    match node.value() {
        Node::Text(text) => out.push_str(text),
        Node::Element(element) => {
            let tag = element.name();
            if matches!(
                tag,
                "script" | "style" | "noscript" | "svg" | "iframe" | "template" | "canvas"
            ) {
                return;
            }
            let block = matches!(
                tag,
                "p" | "div"
                    | "section"
                    | "article"
                    | "main"
                    | "header"
                    | "footer"
                    | "aside"
                    | "li"
                    | "tr"
                    | "td"
                    | "th"
                    | "h1"
                    | "h2"
                    | "h3"
                    | "h4"
                    | "h5"
                    | "h6"
                    | "blockquote"
                    | "pre"
                    | "br"
            );
            if block {
                out.push(' ');
            }
            for child in node.children() {
                collect_visible_text(child, out);
            }
            if block {
                out.push(' ');
            }
        }
        _ => {}
    }
}

fn collapse_whitespace(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut last_space = false;
    for ch in value.chars() {
        if ch.is_whitespace() {
            if !last_space {
                out.push(' ');
                last_space = true;
            }
        } else {
            out.push(ch);
            last_space = false;
        }
    }
    out
}

fn truncate_chars(value: &str, max_chars: usize) -> (String, bool) {
    if value.chars().count() <= max_chars {
        return (value.to_string(), false);
    }
    let mut out: String = value.chars().take(max_chars).collect();
    out.push('…');
    (out, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ModelConfig;
    use tempfile::tempdir;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn model_client(server_url: &str) -> ModelClient {
        ModelClient::new(ModelConfig {
            base_url: format!("{server_url}/v1"),
            model: "test-model".to_string(),
            api_key_env: "ALWAYSDESK_TEST_UNSET_KEY".to_string(),
            timeout_secs: 5,
        })
        .unwrap()
    }

    fn context<'a>(
        db: &'a Database,
        workspace: &'a Path,
        model: &'a ModelClient,
    ) -> ToolContext<'a> {
        ToolContext {
            db,
            workspace,
            model,
            thread_id: "main",
            task_id: None,
            run_id: 1,
            depth: 0,
        }
    }

    #[test]
    fn specs_filter_by_allowed_tools() {
        let specs = tool_specs();
        assert_eq!(specs.as_array().unwrap().len(), ALL_TOOLS.len());
        let filtered = tool_specs_for(&["remember", "read_file"]);
        let names: Vec<&str> = filtered
            .as_array()
            .unwrap()
            .iter()
            .map(|spec| spec["function"]["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, vec!["remember", "read_file"]);
        assert!(subagent_tools("researcher").is_some());
        assert!(subagent_tools("critic").is_some());
        assert!(subagent_tools("hacker").is_none());
        assert!(PROACTIVE_TOOLS.contains(&"fetch_url"));
        assert!(!PROACTIVE_TOOLS.contains(&"shell"));
        assert!(!PROACTIVE_TOOLS.contains(&"write_file"));
    }

    #[test]
    fn extracts_targets_and_parses_arguments() {
        assert_eq!(parse_arguments("").unwrap(), json!({}));
        assert_eq!(parse_arguments("{\"a\":1}").unwrap(), json!({"a": 1}));
        assert!(parse_arguments("not json").is_err());
        assert!(parse_arguments("[1]").is_err());
        assert_eq!(
            target_for("shell", &json!({"command": "echo hi"})),
            "echo hi"
        );
        assert_eq!(
            target_for("write_file", &json!({"path": "notes/a.md", "content": "x"})),
            "notes/a.md"
        );
        assert_eq!(
            target_for("fetch_url", &json!({"url": "https://example.com"})),
            "https://example.com"
        );
        assert_eq!(target_for("delete_task", &json!({"id": 7})), "7");
        assert_eq!(
            target_for(
                "spawn_subagent",
                &json!({"role": "researcher", "task": "x"})
            ),
            "researcher"
        );
    }

    #[tokio::test]
    async fn journal_and_task_tools_work() {
        let temp = tempdir().unwrap();
        let db = Database::open_in_memory().unwrap();
        let server = MockServer::start().await;
        let model = model_client(&server.uri());
        let ctx = context(&db, temp.path(), &model);

        let saved = execute_tool(
            &ctx,
            "remember",
            &json!({"content": "User likes concise answers", "kind": "preference", "tags": ["style"]}),
        )
        .await
        .unwrap();
        let saved: Value = serde_json::from_str(&saved).unwrap();
        assert_eq!(saved["status"], "saved");

        let found = execute_tool(&ctx, "search_journal", &json!({"query": "concise"}))
            .await
            .unwrap();
        let found: Value = serde_json::from_str(&found).unwrap();
        assert_eq!(found["count"], 1);
        assert_eq!(found["entries"][0]["kind"], "preference");

        let created = execute_tool(
            &ctx,
            "create_task",
            &json!({"title": "Watch releases", "description": "Check the repo", "schedule": "every:60"}),
        )
        .await
        .unwrap();
        let created: Value = serde_json::from_str(&created).unwrap();
        let id = created["id"].as_i64().unwrap();
        assert_eq!(created["schedule"], "every:60");

        let updated = execute_tool(
            &ctx,
            "update_task",
            &json!({"id": id, "status": "paused", "title": "Watch releases daily"}),
        )
        .await
        .unwrap();
        let updated: Value = serde_json::from_str(&updated).unwrap();
        assert_eq!(updated["status"], "paused");
        assert_eq!(updated["title"], "Watch releases daily");

        let listed = execute_tool(&ctx, "list_tasks", &json!({"status": "paused"}))
            .await
            .unwrap();
        let listed: Value = serde_json::from_str(&listed).unwrap();
        assert_eq!(listed["count"], 1);

        let deleted = execute_tool(&ctx, "delete_task", &json!({"id": id}))
            .await
            .unwrap();
        assert!(deleted.contains("deleted"));
        assert!(execute_tool(&ctx, "delete_task", &json!({"id": id}))
            .await
            .is_err());
    }

    #[tokio::test]
    async fn workspace_tools_reject_traversal_and_read_write() {
        let temp = tempdir().unwrap();
        let workspace = temp.path().join("ws");
        let db = Database::open_in_memory().unwrap();
        let server = MockServer::start().await;
        let model = model_client(&server.uri());
        let ctx = context(&db, &workspace, &model);

        let written = execute_tool(
            &ctx,
            "write_file",
            &json!({"path": "notes/todo.txt", "content": "hello world"}),
        )
        .await
        .unwrap();
        assert!(written.contains("11"));

        let read = execute_tool(&ctx, "read_file", &json!({"path": "notes/todo.txt"}))
            .await
            .unwrap();
        let read: Value = serde_json::from_str(&read).unwrap();
        assert_eq!(read["content"], "hello world");
        assert_eq!(read["truncated"], false);

        let listed = execute_tool(&ctx, "list_files", &json!({"path": "notes"}))
            .await
            .unwrap();
        let listed: Value = serde_json::from_str(&listed).unwrap();
        assert_eq!(listed["entries"][0]["name"], "todo.txt");

        let mut bad_paths = vec!["../escape.txt", "notes/../../escape.txt", "/etc/passwd"];
        if cfg!(windows) {
            bad_paths.push("..\\escape");
        }
        for bad in bad_paths {
            assert!(
                execute_tool(&ctx, "write_file", &json!({"path": bad, "content": "x"}))
                    .await
                    .is_err(),
                "expected rejection for {bad}"
            );
            assert!(
                execute_tool(&ctx, "read_file", &json!({"path": bad}))
                    .await
                    .is_err(),
                "expected rejection for {bad}"
            );
        }
        assert!(
            execute_tool(&ctx, "read_file", &json!({"path": "missing.txt"}))
                .await
                .is_err()
        );
        execute_tool(&ctx, "delete_file", &json!({"path": "notes/todo.txt"}))
            .await
            .unwrap();
        assert!(
            execute_tool(&ctx, "read_file", &json!({"path": "notes/todo.txt"}))
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn fetch_url_extracts_text_and_rejects_bad_schemes() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/page"))
            .respond_with(
                ResponseTemplate::new(200).set_body_raw(
                    "<html><head><title>Sample Page</title></head><body><h1>Hello</h1><script>evil()</script><p>Visible text</p></body></html>",
                    "text/html; charset=utf-8",
                ),
            )
            .mount(&server)
            .await;
        let result = fetch_url(&format!("{}/page", server.uri())).await.unwrap();
        assert_eq!(result["status"], 200);
        assert_eq!(result["title"], "Sample Page");
        let text = result["text"].as_str().unwrap();
        assert!(text.contains("Hello"));
        assert!(text.contains("Visible text"));
        assert!(!text.contains("evil"));

        assert!(fetch_url("file:///etc/passwd").await.is_err());
        assert!(fetch_url("javascript:alert(1)").await.is_err());
        assert!(fetch_url("http://user:pass@example.com/").await.is_err());
    }

    #[test]
    fn extracts_html_title_and_text() {
        let (title, text) = extract_html_text(
            "<html><head><title> T </title></head><body><p>A <b>B</b></p><style>x{}</style></body></html>",
        );
        assert_eq!(title.as_deref(), Some("T"));
        assert_eq!(text, "A B");
    }

    #[tokio::test]
    async fn shell_runs_in_workspace() {
        let temp = tempdir().unwrap();
        let workspace = temp.path().join("ws");
        let db = Database::open_in_memory().unwrap();
        let server = MockServer::start().await;
        let model = model_client(&server.uri());
        let ctx = context(&db, &workspace, &model);
        #[cfg(windows)]
        let command = "echo hello";
        #[cfg(not(windows))]
        let command = "echo hello";
        let result = execute_tool(&ctx, "shell", &json!({"command": command}))
            .await
            .unwrap();
        let result: Value = serde_json::from_str(&result).unwrap();
        assert_eq!(result["exit_code"], 0);
        assert!(result["stdout"].as_str().unwrap().contains("hello"));
    }

    #[tokio::test]
    async fn notify_and_unknown_tool() {
        let temp = tempdir().unwrap();
        let db = Database::open_in_memory().unwrap();
        let server = MockServer::start().await;
        let model = model_client(&server.uri());
        let ctx = context(&db, temp.path(), &model);
        let notified = execute_tool(
            &ctx,
            "notify",
            &json!({"title": "Found news", "body": "Details"}),
        )
        .await
        .unwrap();
        assert!(notified.contains("notified"));
        assert_eq!(db.list_notifications(false, 10).unwrap().len(), 1);
        assert!(execute_tool(&ctx, "unknown", &json!({})).await.is_err());
    }
}
