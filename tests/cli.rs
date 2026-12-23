use alwaysdesk::db::Database;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::process::Command;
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

fn run_cli(args: &[String]) -> std::process::Output {
    let mut command = Command::new(BIN);
    command.args(args);
    command.env_remove("ALWAYSDESK_API_KEY");
    command.env_remove("ALWAYSDESK_BASE_URL");
    command.env_remove("ALWAYSDESK_MODEL");
    command.env_remove("ALWAYSDESK_DB");
    command.env_remove("ALWAYSDESK_WORKSPACE");
    command.env_remove("ALWAYSDESK_TOKEN");
    command.output().expect("run alwaysdesk")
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
        "init", "serve", "ask", "approve", "reject", "tick", "status",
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
