//! Background scheduler tick: runs one due task or one due proactive research
//! heartbeat, enforcing the daily token budget.

use crate::agent;
use crate::db::{schedule_interval, Database, TaskPatch};
use crate::model::ModelClient;
use anyhow::Result;
use serde::Serialize;
use std::path::Path;

#[derive(Debug, Clone, Default, Serialize)]
pub struct TickReport {
    pub ran_task: Option<i64>,
    pub ran_proactive: bool,
    pub next_proactive_at: Option<i64>,
    pub outcome_run_id: Option<i64>,
    pub outcome_status: Option<String>,
    pub skipped_reason: Option<String>,
}

/// Run one scheduler pass at timestamp `now` (Unix seconds).
///
/// At most one background run happens per tick. Due tasks take priority over
/// proactive research. The daily token budget is checked before any model call.
pub async fn tick(
    db: &Database,
    model: &ModelClient,
    workspace: &Path,
    now: i64,
) -> Result<TickReport> {
    let settings = db.settings()?;
    let next_proactive_at = db
        .get_setting("next_proactive_at")?
        .and_then(|value| value.parse::<i64>().ok());

    if settings.daily_token_budget > 0 {
        let used = db.tokens_today(now)?;
        if used >= settings.daily_token_budget {
            return Ok(TickReport {
                next_proactive_at,
                skipped_reason: Some(format!(
                    "daily token budget exhausted ({used}/{} tokens)",
                    settings.daily_token_budget
                )),
                ..Default::default()
            });
        }
    }

    if let Some(task) = db.due_tasks(now)?.into_iter().next() {
        let thread_id = format!("task-{}", task.id);
        if let Some(pending) = db.pending_approval_for_thread(&thread_id)? {
            let _ = db.update_task(
                task.id,
                &TaskPatch {
                    status: Some("waiting_approval".to_string()),
                    ..Default::default()
                },
            );
            return Ok(TickReport {
                next_proactive_at,
                skipped_reason: Some(format!(
                    "task #{} is waiting for approval #{}",
                    task.id, pending.id
                )),
                ..Default::default()
            });
        }
        let next_run_at = schedule_interval(&task.schedule).map(|seconds| now + seconds);
        db.mark_task_run(task.id, now, next_run_at)?;
        let outcome = agent::run_task(db, model, workspace, &task).await?;
        if outcome.status == "error" {
            let message = outcome
                .error
                .clone()
                .or_else(|| outcome.summary.clone())
                .unwrap_or_else(|| "task failed".to_string());
            let _ = db.add_notification(
                "task_error",
                &format!("Task #{} failed: {}", task.id, task.title),
                &message,
                Some(outcome.run_id),
                Some(task.id),
            );
        }
        return Ok(TickReport {
            ran_task: Some(task.id),
            next_proactive_at,
            outcome_run_id: Some(outcome.run_id),
            outcome_status: Some(outcome.status),
            ..Default::default()
        });
    }

    if !settings.proactive_enabled {
        return Ok(TickReport {
            next_proactive_at,
            skipped_reason: Some("proactive research is disabled".to_string()),
            ..Default::default()
        });
    }

    let next_at = next_proactive_at.unwrap_or(0);
    if next_at <= 0 {
        let scheduled = now + settings.proactive_interval_secs;
        db.set_setting("next_proactive_at", &scheduled.to_string())?;
        return Ok(TickReport {
            next_proactive_at: Some(scheduled),
            ..Default::default()
        });
    }
    if next_at > now {
        return Ok(TickReport {
            next_proactive_at: Some(next_at),
            ..Default::default()
        });
    }

    let scheduled = now + settings.proactive_interval_secs;
    db.set_setting("next_proactive_at", &scheduled.to_string())?;
    let outcome = agent::run_proactive(db, model, workspace).await?;
    Ok(TickReport {
        ran_proactive: true,
        next_proactive_at: Some(scheduled),
        outcome_run_id: Some(outcome.run_id),
        outcome_status: Some(outcome.status),
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::RunOutcome;
    use serde_json::{json, Value};
    use std::sync::{Arc, Mutex};
    use tempfile::tempdir;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

    #[derive(Clone)]
    struct CaptureResponder {
        requests: Arc<Mutex<Vec<Value>>>,
        response: Value,
    }

    impl CaptureResponder {
        fn new(content: &str) -> Self {
            Self {
                requests: Arc::new(Mutex::new(Vec::new())),
                response: json!({
                    "choices": [{"message": {"role": "assistant", "content": content}, "finish_reason": "stop"}],
                    "usage": {"prompt_tokens": 10, "completion_tokens": 5}
                }),
            }
        }
    }

    impl Respond for CaptureResponder {
        fn respond(&self, request: &Request) -> ResponseTemplate {
            let body: Value = serde_json::from_slice(&request.body).unwrap_or(Value::Null);
            self.requests.lock().unwrap().push(body);
            ResponseTemplate::new(200).set_body_json(self.response.clone())
        }
    }

    fn model_client(server: &MockServer) -> ModelClient {
        ModelClient::new(crate::model::ModelConfig {
            base_url: format!("{}/v1", server.uri()),
            model: "test-model".into(),
            api_key_env: "ALWAYSDESK_TEST_SURELY_UNSET".into(),
            timeout_secs: 5,
        })
        .unwrap()
    }

    async fn mount(server: &MockServer, responder: CaptureResponder) {
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(responder)
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn due_task_runs_and_reschedules() {
        let temp = tempdir().unwrap();
        let db = Database::open_in_memory().unwrap();
        let now = 1_000_000i64;
        let task = db
            .create_task("Check feed", "Summarize updates", "every:60")
            .unwrap();
        db.set_task_next_run(task.id, Some(now - 5)).unwrap();
        let server = MockServer::start().await;
        let responder = CaptureResponder::new("Task complete: nothing urgent.");
        let requests = responder.requests.clone();
        mount(&server, responder).await;
        let model = model_client(&server);

        let report = tick(&db, &model, temp.path(), now).await.unwrap();
        assert_eq!(report.ran_task, Some(task.id));
        assert_eq!(report.outcome_status.as_deref(), Some("completed"));
        assert_eq!(report.skipped_reason, None);

        let updated = db.get_task(task.id).unwrap().unwrap();
        assert_eq!(updated.status, "active");
        assert_eq!(updated.last_run_at, Some(now));
        assert_eq!(updated.next_run_at, Some(now + 60));

        let run = db.get_run(report.outcome_run_id.unwrap()).unwrap().unwrap();
        assert_eq!(run.kind, "task");
        assert_eq!(run.status, "completed");
        assert_eq!(run.tokens_in + run.tokens_out, 15);
        assert_eq!(requests.lock().unwrap().len(), 1);
        let body = &requests.lock().unwrap()[0];
        let prompt = body["messages"][0]["content"].as_str().unwrap();
        assert!(prompt.contains("Scheduled background task execution"));
        let prompt_messages = serde_json::to_string(&body["messages"]).unwrap();
        assert!(prompt_messages.contains("Check feed"));
    }

    #[tokio::test]
    async fn proactive_schedules_then_runs_with_read_only_tools() {
        let temp = tempdir().unwrap();
        let db = Database::open_in_memory().unwrap();
        db.update_settings(&crate::db::SettingsPatch {
            proactive_enabled: Some(true),
            proactive_interval_secs: Some(300),
            ..Default::default()
        })
        .unwrap();
        let server = MockServer::start().await;
        let responder = CaptureResponder::new("Nothing new worth reporting.");
        let requests = responder.requests.clone();
        mount(&server, responder).await;
        let model = model_client(&server);
        let now = 2_000_000i64;

        // First tick schedules the first heartbeat without calling the model.
        let report = tick(&db, &model, temp.path(), now).await.unwrap();
        assert!(!report.ran_proactive);
        assert_eq!(report.next_proactive_at, Some(now + 300));
        assert!(requests.lock().unwrap().is_empty());

        // Force the scheduled time into the past and tick again.
        db.set_setting("next_proactive_at", &(now - 1).to_string())
            .unwrap();
        let report = tick(&db, &model, temp.path(), now).await.unwrap();
        assert!(report.ran_proactive);
        assert_eq!(report.outcome_status.as_deref(), Some("completed"));
        assert_eq!(report.next_proactive_at, Some(now + 300));
        assert_eq!(requests.lock().unwrap().len(), 1);
        let body = &requests.lock().unwrap()[0];
        let tool_names: Vec<&str> = body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["function"]["name"].as_str().unwrap())
            .collect();
        assert!(tool_names.contains(&"fetch_url"));
        assert!(tool_names.contains(&"notify"));
        assert!(!tool_names.contains(&"shell"));
        assert!(!tool_names.contains(&"write_file"));
        assert!(!tool_names.contains(&"delete_task"));
        let run = db.get_run(report.outcome_run_id.unwrap()).unwrap().unwrap();
        assert_eq!(run.kind, "proactive");
    }

    #[tokio::test]
    async fn budget_exhaustion_skips_tasks_and_proactive() {
        let temp = tempdir().unwrap();
        let db = Database::open_in_memory().unwrap();
        db.update_settings(&crate::db::SettingsPatch {
            daily_token_budget: Some(10),
            ..Default::default()
        })
        .unwrap();
        let run_id = db.start_run("chat", Some("main"), None, None, "m").unwrap();
        db.add_run_tokens(run_id, 10, 5).unwrap();
        db.finish_run(run_id, "completed", Some("x"), None).unwrap();
        let now = crate::db::now_unix();
        let task = db.create_task("Due task", "", "every:60").unwrap();
        db.set_task_next_run(task.id, Some(now - 1)).unwrap();
        let server = MockServer::start().await;
        let responder = CaptureResponder::new("should not run");
        let requests = responder.requests.clone();
        mount(&server, responder).await;
        let model = model_client(&server);

        let report = tick(&db, &model, temp.path(), now).await.unwrap();
        assert_eq!(report.ran_task, None);
        assert!(!report.ran_proactive);
        assert!(report
            .skipped_reason
            .as_deref()
            .unwrap()
            .contains("budget exhausted"));
        assert!(requests.lock().unwrap().is_empty());
        assert_eq!(
            db.get_task(task.id).unwrap().unwrap().next_run_at,
            Some(now - 1)
        );
    }

    #[tokio::test]
    async fn disabled_proactive_is_reported() {
        let temp = tempdir().unwrap();
        let db = Database::open_in_memory().unwrap();
        db.update_settings(&crate::db::SettingsPatch {
            proactive_enabled: Some(false),
            ..Default::default()
        })
        .unwrap();
        let server = MockServer::start().await;
        let model = model_client(&server);
        let report = tick(&db, &model, temp.path(), 12345).await.unwrap();
        assert!(!report.ran_proactive);
        assert!(report
            .skipped_reason
            .as_deref()
            .unwrap()
            .contains("disabled"));
    }

    #[allow(dead_code)]
    fn _type_check(_: RunOutcome) {}
}
