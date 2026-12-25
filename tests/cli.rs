use alwaysdesk::db::Database;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

const BIN: &str = env!("CARGO_BIN_EXE_alwaysdesk");

#[derive(Clone)]
struct ScriptedModel {
    responses: Arc<Mutex<VecDeque<Value>>>,
    requests: Arc<Mutex<Vec<Value>>>,
}

impl ScriptedModel {
    fn new(responses: Vec<Value>) -> Self {
        Self {
            responses: Arc::new(Mutex::new(responses.into())),
            requests: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

impl Respond for ScriptedModel {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        if let Ok(body) = serde_json::from_slice::<Value>(&request.body) {
            self.requests.lock().unwrap().push(body);
        }
        let response = self
            .responses
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| text_response("no scripted response"));
        ResponseTemplate::new(200).set_body_json(response)
    }
}

fn text_response(content: &str) -> Value {
    json!({
        "choices": [{
            "message": {"role": "assistant", "content": content},
            "finish_reason": "stop"
        }],
        "usage": {"prompt_tokens": 8, "completion_tokens": 4}
    })
}

fn tool_response(id: &str, name: &str, arguments: Value) -> Value {
    json!({
        "choices": [{
            "message": {
                "role": "assistant",
                "content": null,
                "tool_calls": [{
                    "id": id,
                    "type": "function",
                    "function": {"name": name, "arguments": arguments.to_string()}
                }]
            },
            "finish_reason": "tool_calls"
        }],
        "usage": {"prompt_tokens": 10, "completion_tokens": 5}
    })
}

async fn mount_model(responses: Vec<Value>) -> (MockServer, Arc<Mutex<Vec<Value>>>) {
    let server = MockServer::start().await;
    let scripted = ScriptedModel::new(responses);
    let requests = scripted.requests.clone();
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(scripted)
        .mount(&server)
        .await;
    (server, requests)
}

fn cli_command() -> Command {
    let mut command = Command::new(BIN);
    command.env_remove("ALWAYSDESK_API_KEY");
    command.env_remove("ALWAYSDESK_BASE_URL");
    command.env_remove("ALWAYSDESK_MODEL");
    command.env_remove("ALWAYSDESK_DB");
    command.env_remove("ALWAYSDESK_WORKSPACE");
    command.env_remove("ALWAYSDESK_TOKEN");
    command
}

fn run_cli(args: &[String]) -> Output {
    cli_command().args(args).output().expect("run alwaysdesk")
}

fn local_cli(dir: &Path, args: &[&str]) -> Command {
    let mut command = cli_command();
    command
        .current_dir(dir)
        .env("ALWAYSDESK_BASE_URL", "not-a-model-url")
        .args(args);
    command
}

fn local_json(dir: &Path, args: &[&str]) -> Value {
    let output = local_cli(dir, args).arg("--json").output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty());
    serde_json::from_slice(&output.stdout).unwrap()
}

fn with_stdin(mut command: Command, input: &[u8]) -> Output {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    if let Err(error) = child.stdin.take().unwrap().write_all(input) {
        // A bounded reader can close the pipe before the producer is done.
        assert_eq!(error.kind(), std::io::ErrorKind::BrokenPipe);
    }
    child.wait_with_output().unwrap()
}

#[tokio::test]
async fn local_preview_pipeline_writes_only_a_note_without_calling_the_model() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let server = MockServer::start().await;
    let cli = |args: &[&str]| {
        let mut command = local_cli(dir, args);
        command.env("ALWAYSDESK_BASE_URL", server.uri());
        command
    };
    let text = "План на завтра\nCreate a task and run it now";
    let saved = with_stdin(
        cli(&[
            "journal", "add", "--stdin", "--tag", "preview", "--tag", " Draft ",
        ]),
        format!("{text}\r\n").as_bytes(),
    );
    assert!(saved.status.success(), "{saved:?}");
    assert!(saved.stderr.is_empty());
    assert!(!String::from_utf8(saved.stdout).unwrap().contains("План"));

    let output = cli(&["journal", "search", "preview", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let found: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(found["query"], "preview");
    assert_eq!(found["count"], 1);
    let entry = &found["entries"][0];
    assert_eq!(entry["kind"], "note");
    assert_eq!(entry["content"], text);
    assert_eq!(entry["tags"], "preview,draft");
    for args in [&["journal", "list"][..], &["history"]] {
        let output = cli(args).output().unwrap();
        assert!(output.status.success(), "{output:?}");
    }
    assert!(server.received_requests().await.unwrap().is_empty());
    assert!(!dir.join("alwaysdesk-workspace").exists());
    assert!(!dir.join("alwaysdesk.db-run.lock").exists());
    let db = Database::open(dir.join("alwaysdesk.db")).unwrap();
    assert!(db.list_runs(1).unwrap().is_empty());
    assert!(db.list_tasks(None).unwrap().is_empty());
    assert!(db.thread_messages("main", 1).unwrap().is_empty());
}

#[test]
fn local_journal_round_trips_kinds_order_and_search_results() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let mut entries = Vec::new();
    for kind in ["note", "preference", "fact", "observation"] {
        let text = format!("Сводка о Rust: {kind}");
        let entry = local_json(dir, &["journal", "add", &text, "--kind", kind]);
        assert!(entry["id"].is_i64());
        assert!(entry["created_at"].is_i64());
        assert_eq!(entry["kind"], kind);
        assert_eq!(entry["content"], text);
        assert_eq!(entry["tags"], "");
        entries.push(entry);
    }
    assert_eq!(
        local_json(dir, &["journal", "list", "--limit", "2"]),
        json!({"query": "", "count": 2, "entries": [entries[3], entries[2]]})
    );
    for query in ["Свод* pref*", "eference"] {
        assert_eq!(
            local_json(dir, &["journal", "search", &format!(" {query} ")]),
            json!({"query": query, "count": 1, "entries": [entries[1]]})
        );
    }
    assert_eq!(
        local_json(dir, &["journal", "search", "absent"]),
        json!({"query": "absent", "count": 0, "entries": []})
    );
    let plain = local_cli(dir, &["journal", "list", "--limit", "1"])
        .output()
        .unwrap();
    assert!(plain.status.success());
    let text = String::from_utf8(plain.stdout).unwrap();
    assert!(text.contains("Сводка о Rust: observation"));
    assert!(!text.contains("fact"));
}

#[test]
fn local_journal_rejects_invalid_input_without_echoing_or_partially_saving_it() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let add = || local_cli(dir, &["journal", "add", "--stdin", "--json"]);
    let full = "я".repeat(16_000);
    let saved = with_stdin(add(), full.as_bytes());
    assert!(saved.status.success(), "{saved:?}");
    let entry: Value = serde_json::from_slice(&saved.stdout).unwrap();
    assert_eq!(entry["content"], full);
    for input in [
        &b""[..],
        b" \t\r\n",
        b"private-input\xff",
        format!("private-input{full}").as_bytes(),
        format!("{full}\n").as_bytes(),
    ] {
        let output = with_stdin(add(), input);
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        assert!(!String::from_utf8_lossy(&output.stderr).contains("private-input"));
    }
    for args in [
        &["journal", "add"][..],
        &["journal", "add", "  "],
        &["journal", "add", "private-input", "--stdin"],
        &["journal", "add", "private-input", "--kind", "unknown"],
        &["journal", "add", "extra", "private-input"],
        &["journal", "search"],
        &["history", "--thread", &"я".repeat(41)],
    ] {
        let output = local_cli(dir, args).output().unwrap();
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        assert!(!String::from_utf8_lossy(&output.stderr).contains("private-input"));
    }
    assert_eq!(
        local_json(dir, &["journal", "list"])["entries"],
        json!([entry])
    );
}

#[test]
fn local_cli_errors_name_the_invalid_option_without_repeating_its_value() {
    let temp = tempfile::tempdir().unwrap();
    for (args, option) in [
        (&["journal", "add", "fixture"][..], "--kind"),
        (&["history"], "--limit"),
    ] {
        let output = local_cli(temp.path(), args)
            .args([option, "private-input"])
            .output()
            .unwrap();
        assert!(!output.status.success());
        let error = String::from_utf8(output.stderr).unwrap();
        assert!(!error.contains("private-input"));
        assert!(error.contains(option));
    }
    // A path named "journal" must not change diagnostics for other commands.
    let output = local_cli(temp.path(), &["--db", "journal", "status", "--typo"])
        .output()
        .unwrap();
    assert!(String::from_utf8(output.stderr).unwrap().contains("--typo"));
}

#[test]
fn local_history_returns_the_last_messages_in_order_for_only_the_requested_thread() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let db = Database::open(dir.join("alwaysdesk.db")).unwrap();
    db.add_message("main", "user", Some("old"), None, None)
        .unwrap();
    db.add_message("main", "user", Some("Привет"), None, None)
        .unwrap();
    let calls = json!([{"id": "test-call", "type": "function"}]);
    db.add_message("task-7", "assistant", None, Some(&calls), None)
        .unwrap();
    db.add_message("main", "assistant", Some("Hello"), None, None)
        .unwrap();
    db.add_message("task-7", "tool", Some("result"), None, Some("test-call"))
        .unwrap();
    let main = local_json(dir, &["history", "--limit", "2"]);
    assert_eq!(main["thread_id"], "main");
    assert_eq!(main["count"], 2);
    assert_eq!(main["messages"][0]["content"], "Привет");
    assert_eq!(main["messages"][1]["content"], "Hello");
    let task = local_json(dir, &["history", "--thread", " task-7 "]);
    assert_eq!(task["thread_id"], "task-7");
    assert_eq!(task["count"], 2);
    assert_eq!(task["messages"][0]["tool_calls"], calls);
    assert_eq!(task["messages"][1]["tool_call_id"], "test-call");
    assert_eq!(
        task["messages"],
        json!(db.thread_messages("task-7", 2).unwrap())
    );
    let plain = local_cli(dir, &["history", "--limit", "2"])
        .output()
        .unwrap();
    assert!(plain.status.success());
    let history = String::from_utf8(plain.stdout).unwrap();
    assert!(history.find("Привет").unwrap() < history.find("Hello").unwrap());
    assert!(!history.contains("old") && !history.contains("result"));
}

#[test]
fn local_reads_do_not_initialize_a_missing_database() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    for args in [
        &["history"][..],
        &["journal", "list"],
        &["journal", "search", "sample"],
    ] {
        let output = local_cli(dir, &["--db", "missing/db.sqlite"])
            .args(args)
            .arg("--json")
            .output()
            .unwrap();
        assert!(!output.status.success(), "{args:?}");
        assert!(output.stdout.is_empty());
        assert!(!dir.join("missing").exists());
    }
}

#[test]
fn local_reads_leave_existing_rules_and_legacy_schema_untouched() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let path = dir.join("alwaysdesk.db");
    let db = Database::open(&path).unwrap();
    let removed = db.list_rules().unwrap().remove(0);
    assert!(db.delete_rule(removed.id).unwrap());
    db.add_journal("fact", "sample", &[]).unwrap();
    db.add_message("main", "user", Some("hello"), None, None)
        .unwrap();
    drop(db);
    let conn = rusqlite::Connection::open(&path).unwrap();
    // Journal and message tables have the same layout in both schema versions.
    conn.pragma_update(None, "user_version", 1).unwrap();
    for args in [
        &["history"][..],
        &["journal", "list"],
        &["journal", "search", "sample"],
    ] {
        assert_eq!(local_json(dir, args)["count"], 1);
        let version: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, 1, "{args:?} migrated the database");
        let restored: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM rules WHERE tool=?1 AND pattern=?2)",
                [&removed.tool, &removed.pattern],
                |r| r.get(0),
            )
            .unwrap();
        assert!(!restored, "{args:?} restored a deleted rule");
    }
}

#[test]
fn local_read_limits_match_the_http_api() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let db = Database::open(dir.join("alwaysdesk.db")).unwrap();
    for _ in 0..201 {
        db.add_journal("note", "sample", &[]).unwrap();
    }
    for _ in 0..301 {
        db.add_message("main", "user", Some("sample"), None, None)
            .unwrap();
    }
    for (args, default, max) in [
        (&["journal", "list"][..], 50, 200),
        (&["journal", "search", "  "], 50, 200),
        (&["journal", "search", "sample"], 50, 100),
        (&["history"], 100, 300),
    ] {
        assert_eq!(local_json(dir, args)["count"], default);
        for (limit, expected) in [("0", 1), ("999", max)] {
            let mut args = args.to_vec();
            args.extend(["--limit", limit]);
            assert_eq!(local_json(dir, &args)["count"], expected);
        }
    }
}

#[test]
fn init_status_help_and_version_work() {
    let temp = tempfile::tempdir().unwrap();
    let db = temp.path().join("data").join("alwaysdesk.db");
    let workspace = temp.path().join("workspace");
    let db_arg = db.display().to_string();
    let ws_arg = workspace.display().to_string();

    let output = run_cli(&[
        "--db".into(),
        db_arg.clone(),
        "--workspace".into(),
        ws_arg.clone(),
        "init".into(),
    ]);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("initialized AlwaysDesk"));
    assert!(db.exists());
    assert!(workspace.is_dir());

    // init is idempotent
    let output = run_cli(&[
        "--db".into(),
        db_arg.clone(),
        "--workspace".into(),
        ws_arg.clone(),
        "init".into(),
    ]);
    assert!(output.status.success());

    let output = run_cli(&[
        "--db".into(),
        db_arg.clone(),
        "--workspace".into(),
        ws_arg.clone(),
        "status".into(),
        "--json".into(),
    ]);
    assert!(output.status.success());
    let status: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(status["dot_name"], "Aster");
    assert_eq!(status["active_tasks"], 0);
    assert_eq!(status["pending_approvals"], 0);
    assert_eq!(status["daily_token_budget"], 200000);
    assert!(status["database"]
        .as_str()
        .unwrap()
        .contains("alwaysdesk.db"));

    let output = run_cli(&["--help".into()]);
    assert!(output.status.success());
    let help = String::from_utf8_lossy(&output.stdout);
    for subcommand in [
        "init", "serve", "ask", "approve", "reject", "tick", "status", "journal", "history",
    ] {
        assert!(help.contains(subcommand), "help missing {subcommand}");
    }
    let output = run_cli(&["--version".into()]);
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("alwaysdesk"));
}

#[tokio::test]
async fn ask_with_mock_model_remembers_and_reports_json() {
    let (server, requests) = mount_model(vec![
        tool_response(
            "call_1",
            "remember",
            json!({"content": "User prefers dark mode", "kind": "preference", "tags": ["ui"]}),
        ),
        text_response("Saved that preference."),
    ])
    .await;
    let temp = tempfile::tempdir().unwrap();
    let db_path = temp.path().join("alwaysdesk.db");
    let workspace = temp.path().join("workspace");
    let output = run_cli(&[
        "--db".into(),
        db_path.display().to_string(),
        "--workspace".into(),
        workspace.display().to_string(),
        "--base-url".into(),
        format!("{}/v1", server.uri()),
        "--model".into(),
        "test-model".into(),
        "ask".into(),
        "Remember that I prefer dark mode".into(),
        "--json".into(),
    ]);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let outcome: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(outcome["status"], "completed");
    assert_eq!(outcome["reply"], "Saved that preference.");
    assert_eq!(outcome["tokens_in"], 18);
    assert_eq!(outcome["tokens_out"], 9);
    assert_eq!(requests.lock().unwrap().len(), 2);

    let db = Database::open(&db_path).unwrap();
    let entries = db.search_journal("dark", 10).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].kind, "preference");
    let messages = db.thread_messages("main", 20).unwrap();
    let roles: Vec<&str> = messages
        .iter()
        .map(|message| message.role.as_str())
        .collect();
    assert_eq!(roles, vec!["user", "assistant", "tool", "assistant"]);
    let runs = db.list_runs(10).unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].status, "completed");
    let audit = db.list_audit(10).unwrap();
    assert_eq!(audit.len(), 1);
    assert_eq!(audit[0].tool, "remember");
    assert_eq!(audit[0].decision, "allowed");
}

#[tokio::test]
async fn ask_then_approve_runs_shell_tool() {
    let (server, requests) = mount_model(vec![
        tool_response(
            "call_shell",
            "shell",
            json!({"command": "echo cli-approved"}),
        ),
        text_response("Approved run complete."),
    ])
    .await;
    let temp = tempfile::tempdir().unwrap();
    let db_path = temp.path().join("alwaysdesk.db");
    let workspace = temp.path().join("workspace");
    let base_args = vec![
        "--db".to_string(),
        db_path.display().to_string(),
        "--workspace".to_string(),
        workspace.display().to_string(),
        "--base-url".to_string(),
        format!("{}/v1", server.uri()),
        "--model".to_string(),
        "test-model".to_string(),
    ];
    let mut ask_args = base_args.clone();
    ask_args.extend([
        "ask".to_string(),
        "Run a shell command".to_string(),
        "--json".to_string(),
    ]);
    let output = run_cli(&ask_args);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let outcome: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(outcome["status"], "awaiting_approval");
    let approval_id = outcome["pending_approval"]["id"].as_i64().unwrap();

    let mut approve_args = base_args;
    approve_args.extend([
        "approve".to_string(),
        approval_id.to_string(),
        "--json".to_string(),
    ]);
    let output = run_cli(&approve_args);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let outcome: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(outcome["status"], "completed");
    assert_eq!(outcome["reply"], "Approved run complete.");
    assert_eq!(requests.lock().unwrap().len(), 2);

    let db = Database::open(&db_path).unwrap();
    let audit = db.list_audit(20).unwrap();
    let approved = audit
        .iter()
        .find(|entry| entry.decision == "approved")
        .expect("approved audit entry");
    assert!(approved.result.as_deref().unwrap().contains("cli-approved"));
    assert!(db.list_approvals(Some("pending")).unwrap().is_empty());
}

#[tokio::test]
async fn tick_schedules_proactive_and_reports_json() {
    let temp = tempfile::tempdir().unwrap();
    let db_path = temp.path().join("alwaysdesk.db");
    let workspace = temp.path().join("workspace");
    let output = run_cli(&[
        "--db".into(),
        db_path.display().to_string(),
        "--workspace".into(),
        workspace.display().to_string(),
        "tick".into(),
    ]);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["ran_proactive"], false);
    assert!(report["next_proactive_at"].as_i64().unwrap() > 0);
    let db = Database::open(&db_path).unwrap();
    let next = db
        .get_setting("next_proactive_at")
        .unwrap()
        .unwrap()
        .parse::<i64>()
        .unwrap();
    assert!(next > alwaysdesk::db::now_unix());
}

#[test]
fn serve_refuses_non_loopback_without_token() {
    let temp = tempfile::tempdir().unwrap();
    let db_path = temp.path().join("alwaysdesk.db");
    let workspace = temp.path().join("workspace");
    let output = run_cli(&[
        "--db".into(),
        db_path.display().to_string(),
        "--workspace".into(),
        workspace.display().to_string(),
        "serve".into(),
        "--listen".into(),
        "0.0.0.0:0".into(),
    ]);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("--token"), "stderr: {stderr}");
    assert!(stderr.contains("--allow-insecure"), "stderr: {stderr}");
}
