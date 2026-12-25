//! Local HTTP API and built-in web console.

use crate::agent;
use crate::db::{now_unix, Database, SettingsPatch, TaskPatch};
use crate::model::ModelClient;
use crate::ui::INDEX_HTML;
use axum::body::Bytes;
use axum::extract::{Path, Query, Request as AxumRequest, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode, Uri};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

#[derive(Clone)]
pub struct AppState {
    pub db_path: Arc<PathBuf>,
    pub workspace: Arc<PathBuf>,
    pub model: Arc<ModelClient>,
    pub token: Option<String>,
    pub started: Instant,
    pub run_lock: Arc<tokio::sync::Mutex<()>>,
}

impl AppState {
    pub fn new(
        db_path: PathBuf,
        workspace: PathBuf,
        model: ModelClient,
        token: Option<String>,
    ) -> Self {
        Self {
            db_path: Arc::new(db_path),
            workspace: Arc::new(workspace),
            model: Arc::new(model),
            token: token.filter(|token| !token.is_empty()),
            started: Instant::now(),
            run_lock: Arc::new(tokio::sync::Mutex::new(())),
        }
    }
}

#[derive(Debug)]
struct ApiError {
    status: StatusCode,
    message: String,
}

impl ApiError {
    fn bad(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            message: message.into(),
        }
    }

    fn conflict(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            message: message.into(),
        }
    }

    fn agent(err: anyhow::Error) -> Self {
        let message = format!("{err:#}");
        if err.is::<crate::db::RunBusy>() || message.contains("pending approval") {
            Self::conflict(message)
        } else {
            Self::bad(message)
        }
    }

    fn not_found(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::NOT_FOUND,
            message: message.into(),
        }
    }

    fn internal(err: impl std::fmt::Display) -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message: err.to_string(),
        }
    }
}

impl From<anyhow::Error> for ApiError {
    fn from(err: anyhow::Error) -> Self {
        Self::internal(format!("{err:#}"))
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(json!({"error": self.message}))).into_response()
    }
}

fn api_error(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(json!({"error": message.into()}))).into_response()
}

pub fn router(state: AppState) -> Router {
    let api = Router::new()
        .route("/status", get(get_status))
        .route("/settings", get(get_settings).put(put_settings))
        .route("/messages", get(get_messages))
        .route("/chat", post(post_chat))
        .route("/tasks", get(get_tasks).post(post_task))
        .route("/tasks/{id}", patch(patch_task).delete(delete_task_api))
        .route("/tasks/{id}/run", post(run_task_api))
        .route("/journal", get(get_journal).post(post_journal))
        .route("/journal/{id}", axum::routing::delete(delete_journal_api))
        .route("/approvals", get(get_approvals))
        .route("/approvals/{id}/approve", post(approve_approval))
        .route("/approvals/{id}/reject", post(reject_approval))
        .route("/rules", get(get_rules).post(post_rule))
        .route("/rules/{id}", axum::routing::delete(delete_rule_api))
        .route("/activity", get(get_activity))
        .route("/notifications", get(get_notifications))
        .route("/notifications/{id}/read", post(post_notification_read))
        .route("/notifications/read-all", post(post_notifications_read_all))
        .route_layer(middleware::from_fn_with_state(state.clone(), require_auth));

    Router::new()
        .route("/", get(index))
        .route("/health", get(health))
        .nest("/api", api)
        .layer(middleware::from_fn(security_headers))
        .with_state(state)
}

async fn security_headers(request: AxumRequest, next: Next) -> Response {
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'self'; img-src 'self' data:; style-src 'self' 'unsafe-inline'; script-src 'self' 'unsafe-inline'; connect-src 'self'; frame-ancestors 'none'",
        ),
    );
    response
}

fn constant_time_eq(left: &str, right: &str) -> bool {
    let left = left.as_bytes();
    let right = right.as_bytes();
    let mut diff = left.len() ^ right.len();
    let len = left.len().max(right.len());
    for index in 0..len {
        let a = left.get(index).copied().unwrap_or(0);
        let b = right.get(index).copied().unwrap_or(0);
        diff |= usize::from(a ^ b);
    }
    diff == 0
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0usize;
    while index < bytes.len() {
        match bytes[index] {
            b'%' if index + 2 < bytes.len() => {
                match (hex_value(bytes[index + 1]), hex_value(bytes[index + 2])) {
                    (Some(high), Some(low)) => {
                        out.push(high * 16 + low);
                        index += 3;
                    }
                    _ => {
                        out.push(b'%');
                        index += 1;
                    }
                }
            }
            b'+' => {
                out.push(b' ');
                index += 1;
            }
            byte => {
                out.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn query_token(uri: &Uri) -> Option<String> {
    let query = uri.query()?;
    for pair in query.split('&') {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        if key == "token" && !value.is_empty() {
            return Some(percent_decode(value));
        }
    }
    None
}

fn header_token(headers: &HeaderMap) -> Option<String> {
    if let Some(value) = headers
        .get("x-api-token")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        return Some(value.to_string());
    }
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    if scheme.eq_ignore_ascii_case("bearer") {
        let token = token.trim();
        if !token.is_empty() {
            return Some(token.to_string());
        }
    }
    None
}

fn request_authorized(state: &AppState, request: &AxumRequest) -> bool {
    let Some(expected) = &state.token else {
        return true;
    };
    [header_token(request.headers()), query_token(request.uri())]
        .into_iter()
        .flatten()
        .any(|candidate| constant_time_eq(&candidate, expected))
}

async fn require_auth(State(state): State<AppState>, request: AxumRequest, next: Next) -> Response {
    if request_authorized(&state, &request) {
        next.run(request).await
    } else {
        api_error(StatusCode::UNAUTHORIZED, "invalid or missing token")
    }
}

fn open_db(state: &AppState) -> Result<Database, ApiError> {
    Database::open(&*state.db_path).map_err(|err| ApiError::internal(format!("{err:#}")))
}

fn ensure_workspace(state: &AppState) -> Result<(), ApiError> {
    crate::tools::ensure_workspace(&state.workspace)
        .map(|_| ())
        .map_err(|err| ApiError::internal(format!("{err:#}")))
}

async fn health() -> Json<Value> {
    Json(json!({"status": "ok", "version": env!("CARGO_PKG_VERSION")}))
}

async fn index() -> Html<&'static str> {
    Html(INDEX_HTML)
}

// ----- status and settings -----

async fn get_status(State(state): State<AppState>) -> Result<Json<Value>, ApiError> {
    let db = open_db(&state)?;
    let settings = db.settings()?;
    let counts = db.status_counts()?;
    let tokens_today = db.tokens_today(now_unix())?;
    let next_proactive_at = db
        .get_setting("next_proactive_at")?
        .and_then(|value| value.parse::<i64>().ok())
        .filter(|value| *value > 0);
    Ok(Json(json!({
        "version": env!("CARGO_PKG_VERSION"),
        "dot_name": settings.dot_name,
        "model": state.model.model(),
        "base_url": state.model.base_url(),
        "uptime_seconds": state.started.elapsed().as_secs(),
        "tokens_today": tokens_today,
        "daily_token_budget": settings.daily_token_budget,
        "active_tasks": counts.active_tasks,
        "pending_approvals": counts.pending_approvals,
        "unread_notifications": counts.unread_notifications,
        "proactive_enabled": settings.proactive_enabled,
        "proactive_interval_secs": settings.proactive_interval_secs,
        "next_proactive_at": next_proactive_at,
    })))
}

async fn get_settings(State(state): State<AppState>) -> Result<Json<Value>, ApiError> {
    let db = open_db(&state)?;
    let settings = db.settings()?;
    let next_proactive_at = db
        .get_setting("next_proactive_at")?
        .and_then(|value| value.parse::<i64>().ok())
        .filter(|value| *value > 0);
    Ok(Json(json!({
        "settings": settings,
        "next_proactive_at": next_proactive_at,
        "model": state.model.model(),
        "base_url": state.model.base_url(),
    })))
}

async fn put_settings(
    State(state): State<AppState>,
    Json(patch): Json<SettingsPatch>,
) -> Result<Json<Value>, ApiError> {
    let db = open_db(&state)?;
    let settings = db
        .update_settings(&patch)
        .map_err(|err| ApiError::bad(format!("{err:#}")))?;
    let next_proactive_at = db
        .get_setting("next_proactive_at")?
        .and_then(|value| value.parse::<i64>().ok())
        .filter(|value| *value > 0);
    Ok(Json(json!({
        "settings": settings,
        "next_proactive_at": next_proactive_at,
    })))
}

// ----- messages and chat -----

#[derive(Debug, Deserialize)]
struct MessagesQuery {
    thread_id: Option<String>,
    limit: Option<usize>,
}

async fn get_messages(
    State(state): State<AppState>,
    Query(query): Query<MessagesQuery>,
) -> Result<Json<Value>, ApiError> {
    let db = open_db(&state)?;
    let thread_id = query
        .thread_id
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "main".to_string());
    if thread_id.len() > 80 {
        return Err(ApiError::bad("thread_id is too long"));
    }
    let limit = query.limit.unwrap_or(100).clamp(1, 300);
    let messages = db.thread_messages(&thread_id, limit)?;
    Ok(Json(json!({
        "thread_id": thread_id,
        "count": messages.len(),
        "messages": messages,
    })))
}

#[derive(Debug, Deserialize)]
struct ChatBody {
    message: String,
    thread_id: Option<String>,
}

async fn post_chat(
    State(state): State<AppState>,
    Json(body): Json<ChatBody>,
) -> Result<Json<Value>, ApiError> {
    let message = body.message.trim();
    if message.is_empty() {
        return Err(ApiError::bad("message must not be empty"));
    }
    if message.len() > 32_000 {
        return Err(ApiError::bad("message must be at most 32000 bytes"));
    }
    let thread_id = body.thread_id.unwrap_or_else(|| "main".to_string());
    ensure_workspace(&state)?;
    let guard = state.run_lock.clone().lock_owned().await;
    let state_for_task = state.clone();
    let thread_for_task = thread_id;
    let message_for_task = message.to_string();
    let outcome = tokio::task::spawn_blocking(move || -> Result<agent::RunOutcome, ApiError> {
        let _guard = guard;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|err| ApiError::internal(format!("failed to start runtime: {err}")))?;
        let db = open_db(&state_for_task)?;
        runtime
            .block_on(agent::run_chat(
                &db,
                state_for_task.model.as_ref(),
                &state_for_task.workspace,
                &thread_for_task,
                &message_for_task,
            ))
            .map_err(ApiError::agent)
    })
    .await
    .map_err(|err| ApiError::internal(format!("agent task failed: {err}")))??;
    Ok(Json(
        serde_json::to_value(outcome).map_err(ApiError::internal)?,
    ))
}

// ----- tasks -----

#[derive(Debug, Deserialize)]
struct TasksQuery {
    status: Option<String>,
}

async fn get_tasks(
    State(state): State<AppState>,
    Query(query): Query<TasksQuery>,
) -> Result<Json<Value>, ApiError> {
    let db = open_db(&state)?;
    let status = query
        .status
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    let tasks = db.list_tasks(status.as_deref())?;
    Ok(Json(json!({"count": tasks.len(), "tasks": tasks})))
}

#[derive(Debug, Deserialize)]
struct CreateTaskBody {
    title: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    schedule: Option<String>,
}

async fn post_task(
    State(state): State<AppState>,
    Json(body): Json<CreateTaskBody>,
) -> Result<Json<Value>, ApiError> {
    let db = open_db(&state)?;
    let schedule = body.schedule.unwrap_or_else(|| "manual".to_string());
    let task = db
        .create_task(&body.title, &body.description, &schedule)
        .map_err(|err| ApiError::bad(format!("{err:#}")))?;
    Ok(Json(
        serde_json::to_value(task).map_err(ApiError::internal)?,
    ))
}

async fn patch_task(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Json(patch): Json<TaskPatch>,
) -> Result<Json<Value>, ApiError> {
    let db = open_db(&state)?;
    let task = db
        .update_task(id, &patch)
        .map_err(|err| ApiError::bad(format!("{err:#}")))?
        .ok_or_else(|| ApiError::not_found(format!("task {id} not found")))?;
    Ok(Json(
        serde_json::to_value(task).map_err(ApiError::internal)?,
    ))
}

async fn delete_task_api(
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> Result<Json<Value>, ApiError> {
    let db = open_db(&state)?;
    if !db.delete_task(id)? {
        return Err(ApiError::not_found(format!("task {id} not found")));
    }
    Ok(Json(json!({"deleted": id})))
}

async fn run_task_api(
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> Result<Json<Value>, ApiError> {
    ensure_workspace(&state)?;
    let guard = state.run_lock.clone().lock_owned().await;
    let task = {
        let db = open_db(&state)?;
        let task = db
            .get_task(id)?
            .ok_or_else(|| ApiError::not_found(format!("task {id} not found")))?;
        if task.status == "done" {
            return Err(ApiError::bad(format!("task {id} is already done")));
        }
        if let Some(pending) = db.pending_approval_for_thread(&format!("task-{id}"))? {
            return Err(ApiError::conflict(format!(
                "task {id} has pending approval #{}",
                pending.id
            )));
        }
        task
    };
    let state_for_task = state.clone();
    let outcome = tokio::task::spawn_blocking(move || -> Result<agent::RunOutcome, ApiError> {
        let _guard = guard;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|err| ApiError::internal(format!("failed to start runtime: {err}")))?;
        let db = open_db(&state_for_task)?;
        let outcome = runtime
            .block_on(agent::run_task(
                &db,
                state_for_task.model.as_ref(),
                &state_for_task.workspace,
                &task,
            ))
            .map_err(ApiError::agent)?;
        if let Some(updated) = db.get_task(id)? {
            db.mark_task_run(id, now_unix(), updated.next_run_at)?;
        }
        Ok(outcome)
    })
    .await
    .map_err(|err| ApiError::internal(format!("agent task failed: {err}")))??;
    Ok(Json(
        serde_json::to_value(outcome).map_err(ApiError::internal)?,
    ))
}

// ----- journal -----

#[derive(Debug, Deserialize)]
struct JournalQuery {
    query: Option<String>,
    limit: Option<usize>,
}

async fn get_journal(
    State(state): State<AppState>,
    Query(query): Query<JournalQuery>,
) -> Result<Json<Value>, ApiError> {
    let db = open_db(&state)?;
    let limit = query.limit.unwrap_or(50).clamp(1, 200);
    let search = query.query.unwrap_or_default();
    let search = search.trim();
    let entries = if search.is_empty() {
        db.list_journal(limit)?
    } else {
        db.search_journal(search, limit)?
    };
    Ok(Json(json!({
        "query": search,
        "count": entries.len(),
        "entries": entries,
    })))
}

#[derive(Debug, Deserialize)]
struct AddJournalBody {
    content: String,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    tags: Option<Vec<String>>,
}

async fn post_journal(
    State(state): State<AppState>,
    Json(body): Json<AddJournalBody>,
) -> Result<Json<Value>, ApiError> {
    let db = open_db(&state)?;
    let kind = body.kind.unwrap_or_else(|| "note".to_string());
    let tags = body.tags.unwrap_or_default();
    let entry = db
        .add_journal(&kind, &body.content, &tags)
        .map_err(|err| ApiError::bad(format!("{err:#}")))?;
    Ok(Json(
        serde_json::to_value(entry).map_err(ApiError::internal)?,
    ))
}

async fn delete_journal_api(
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> Result<Json<Value>, ApiError> {
    let db = open_db(&state)?;
    if !db.delete_journal(id)? {
        return Err(ApiError::not_found(format!("journal entry {id} not found")));
    }
    Ok(Json(json!({"deleted": id})))
}

// ----- approvals -----

#[derive(Debug, Deserialize)]
struct ApprovalsQuery {
    status: Option<String>,
}

async fn get_approvals(
    State(state): State<AppState>,
    Query(query): Query<ApprovalsQuery>,
) -> Result<Json<Value>, ApiError> {
    let db = open_db(&state)?;
    let status = query
        .status
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty() && value != "all");
    let approvals = db.list_approvals(status.as_deref())?;
    Ok(Json(
        json!({"count": approvals.len(), "approvals": approvals}),
    ))
}

#[derive(Debug, Default, Deserialize)]
struct DecisionBody {
    #[serde(default)]
    reason: Option<String>,
}

fn parse_decision_body(body: &Bytes) -> Result<DecisionBody, ApiError> {
    if body.is_empty() {
        return Ok(DecisionBody::default());
    }
    serde_json::from_slice::<DecisionBody>(body)
        .map_err(|err| ApiError::bad(format!("invalid JSON body: {err}")))
}

async fn approve_approval(
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> Result<Json<Value>, ApiError> {
    resolve_approval_handler(state, id, true, None).await
}

async fn reject_approval(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    body: Bytes,
) -> Result<Json<Value>, ApiError> {
    let decision = parse_decision_body(&body)?;
    resolve_approval_handler(state, id, false, decision.reason).await
}

async fn resolve_approval_handler(
    state: AppState,
    id: i64,
    approve: bool,
    reason: Option<String>,
) -> Result<Json<Value>, ApiError> {
    ensure_workspace(&state)?;
    let guard = state.run_lock.clone().lock_owned().await;
    {
        let db = open_db(&state)?;
        if db.get_approval(id)?.is_none() {
            return Err(ApiError::not_found(format!("approval {id} not found")));
        }
    }
    let state_for_task = state.clone();
    let outcome = tokio::task::spawn_blocking(move || -> Result<agent::RunOutcome, ApiError> {
        let _guard = guard;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|err| ApiError::internal(format!("failed to start runtime: {err}")))?;
        let db = open_db(&state_for_task)?;
        runtime
            .block_on(agent::resolve_approval(
                &db,
                state_for_task.model.as_ref(),
                &state_for_task.workspace,
                id,
                approve,
                reason.as_deref(),
            ))
            .map_err(ApiError::agent)
    })
    .await
    .map_err(|err| ApiError::internal(format!("agent task failed: {err}")))??;
    Ok(Json(
        serde_json::to_value(outcome).map_err(ApiError::internal)?,
    ))
}

// ----- rules -----

async fn get_rules(State(state): State<AppState>) -> Result<Json<Value>, ApiError> {
    let db = open_db(&state)?;
    let rules = db.list_rules()?;
    Ok(Json(json!({"count": rules.len(), "rules": rules})))
}

#[derive(Debug, Deserialize)]
struct AddRuleBody {
    tool: String,
    pattern: String,
    decision: String,
    #[serde(default)]
    note: Option<String>,
}

async fn post_rule(
    State(state): State<AppState>,
    Json(body): Json<AddRuleBody>,
) -> Result<Json<Value>, ApiError> {
    let db = open_db(&state)?;
    let rule = db
        .upsert_rule(
            &body.tool,
            &body.pattern,
            &body.decision,
            body.note.as_deref().unwrap_or(""),
        )
        .map_err(|err| ApiError::bad(format!("{err:#}")))?;
    Ok(Json(
        serde_json::to_value(rule).map_err(ApiError::internal)?,
    ))
}

async fn delete_rule_api(
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> Result<Json<Value>, ApiError> {
    let db = open_db(&state)?;
    if !db.delete_rule(id)? {
        return Err(ApiError::not_found(format!("rule {id} not found")));
    }
    Ok(Json(json!({"deleted": id})))
}

// ----- activity and notifications -----

#[derive(Debug, Deserialize)]
struct LimitQuery {
    limit: Option<usize>,
}

async fn get_activity(
    State(state): State<AppState>,
    Query(query): Query<LimitQuery>,
) -> Result<Json<Value>, ApiError> {
    let db = open_db(&state)?;
    let limit = query.limit.unwrap_or(50).clamp(1, 200);
    let runs = db.list_runs(limit)?;
    let audit = db.list_audit(limit)?;
    Ok(Json(json!({"runs": runs, "audit": audit})))
}

#[derive(Debug, Deserialize)]
struct NotificationsQuery {
    unread_only: Option<bool>,
    limit: Option<usize>,
}

async fn get_notifications(
    State(state): State<AppState>,
    Query(query): Query<NotificationsQuery>,
) -> Result<Json<Value>, ApiError> {
    let db = open_db(&state)?;
    let limit = query.limit.unwrap_or(100).clamp(1, 200);
    let notifications = db.list_notifications(query.unread_only.unwrap_or(false), limit)?;
    Ok(Json(json!({
        "count": notifications.len(),
        "notifications": notifications,
    })))
}

async fn post_notification_read(
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> Result<Json<Value>, ApiError> {
    let db = open_db(&state)?;
    if !db.mark_notification_read(id)? {
        return Err(ApiError::not_found(format!("notification {id} not found")));
    }
    Ok(Json(json!({"id": id, "read": true})))
}

async fn post_notifications_read_all(
    State(state): State<AppState>,
) -> Result<Json<Value>, ApiError> {
    let db = open_db(&state)?;
    let marked = db.mark_all_notifications_read()?;
    Ok(Json(json!({"marked": marked})))
}

// Keep imports used by route registration explicit.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ModelConfig;
    use axum::body::Body;
    use axum::http::Request;
    use serde_json::json;
    use std::collections::VecDeque;
    use std::sync::Mutex;
    use tempfile::TempDir;
    use tower::ServiceExt;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, Request as WireRequest, Respond, ResponseTemplate};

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
        fn respond(&self, request: &WireRequest) -> ResponseTemplate {
            if let Ok(body) = serde_json::from_slice::<Value>(&request.body) {
                self.requests.lock().unwrap().push(body);
            }
            let response = self
                .responses
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| text_response("done"));
            ResponseTemplate::new(200).set_body_json(response)
        }
    }

    fn text_response(content: &str) -> Value {
        json!({
            "choices": [{
                "message": {"role": "assistant", "content": content},
                "finish_reason": "stop"
            }],
            "usage": {"prompt_tokens": 10, "completion_tokens": 5}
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
            "usage": {"prompt_tokens": 12, "completion_tokens": 6}
        })
    }

    struct TestEnv {
        state: AppState,
        router: Router,
        _server: MockServer,
        _temp: TempDir,
        requests: Arc<Mutex<Vec<Value>>>,
    }

    async fn setup(responses: Vec<Value>, token: Option<&str>) -> TestEnv {
        let server = MockServer::start().await;
        let scripted = ScriptedModel::new(responses);
        let requests = scripted.requests.clone();
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(scripted)
            .mount(&server)
            .await;
        let temp = tempfile::tempdir().unwrap();
        let db_path = temp.path().join("alwaysdesk.db");
        Database::open(&db_path).unwrap();
        let workspace = temp.path().join("workspace");
        let model = ModelClient::new(ModelConfig {
            base_url: format!("{}/v1", server.uri()),
            model: "test-model".to_string(),
            api_key_env: "ALWAYSDESK_TEST_SURELY_UNSET_KEY".to_string(),
            timeout_secs: 5,
        })
        .unwrap();
        let state = AppState::new(db_path, workspace, model, token.map(str::to_string));
        let router = router(state.clone());
        TestEnv {
            state,
            router,
            _server: server,
            _temp: temp,
            requests,
        }
    }

    async fn send(
        app: &Router,
        method: &str,
        uri: &str,
        token: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, HeaderMap, Value) {
        let mut builder = Request::builder().method(method).uri(uri);
        if let Some(token) = token {
            builder = builder.header("X-API-Token", token);
        }
        let body = match body {
            Some(value) => {
                builder = builder.header("content-type", "application/json");
                Body::from(serde_json::to_vec(&value).unwrap())
            }
            None => Body::empty(),
        };
        let response = app
            .clone()
            .oneshot(builder.body(body).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = axum::body::to_bytes(response.into_body(), 10_000_000)
            .await
            .unwrap();
        let value: Value = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)
                .unwrap_or(Value::String(String::from_utf8_lossy(&bytes).to_string()))
        };
        (status, headers, value)
    }

    #[tokio::test]
    async fn auth_security_headers_and_index_work() {
        let env = setup(vec![], Some("secret")).await;
        let (status, _, _) = send(&env.router, "GET", "/api/status", None, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        for uri in ["/api/status", "/api/status?token=secret"] {
            let token = if uri.contains("token=") {
                None
            } else {
                Some("secret")
            };
            let (status, headers, body) = send(&env.router, "GET", uri, token, None).await;
            assert_eq!(status, StatusCode::OK, "uri={uri} body={body}");
            assert_eq!(body["dot_name"], "Aster");
            assert_eq!(body["model"], "test-model");
            assert_eq!(headers["x-content-type-options"], "nosniff");
            assert_eq!(headers["x-frame-options"], "DENY");
            assert_eq!(headers["referrer-policy"], "no-referrer");
            assert_eq!(headers["cache-control"], "no-store");
            assert!(headers["content-security-policy"]
                .to_str()
                .unwrap()
                .contains("default-src 'self'"));
        }

        let (status, _, body) = send(&env.router, "GET", "/api/status", None, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert!(body["error"].as_str().unwrap().contains("token"));

        // Bearer token is also accepted.
        let response = env
            .router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/status")
                    .header("Authorization", "Bearer secret")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let (status, _, _) = send(&env.router, "GET", "/health", None, None).await;
        assert_eq!(status, StatusCode::OK);

        let response = env
            .router
            .clone()
            .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), 2_000_000)
            .await
            .unwrap();
        let html = String::from_utf8(bytes.to_vec()).unwrap();
        assert!(html.contains("AlwaysDesk"));
        assert!(html.contains("chat-input"));
        assert!(html.contains("approvals-list"));
        assert!(html.contains("tab-settings"));
    }

    #[tokio::test]
    async fn chat_runs_tool_loop_and_persists_state() {
        let env = setup(
            vec![
                tool_response(
                    "call_1",
                    "remember",
                    json!({"content": "User likes Rust", "kind": "preference", "tags": ["style"]}),
                ),
                text_response("Noted!"),
            ],
            None,
        )
        .await;
        let (status, _, body) = send(
            &env.router,
            "POST",
            "/api/chat",
            None,
            Some(json!({"message": "Remember that I like Rust"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "body={body}");
        assert_eq!(body["status"], "completed");
        assert_eq!(body["reply"], "Noted!");
        assert_eq!(body["tokens_in"], 22);
        assert_eq!(body["tokens_out"], 11);

        let (status, _, journal) =
            send(&env.router, "GET", "/api/journal?query=Rust", None, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(journal["count"], 1);
        assert_eq!(journal["entries"][0]["content"], "User likes Rust");
        assert_eq!(journal["entries"][0]["kind"], "preference");

        let (_, _, messages) = send(
            &env.router,
            "GET",
            "/api/messages?thread_id=main",
            None,
            None,
        )
        .await;
        let roles: Vec<&str> = messages["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["role"].as_str().unwrap())
            .collect();
        assert_eq!(roles, vec!["user", "assistant", "tool", "assistant"]);

        let (_, _, activity) = send(&env.router, "GET", "/api/activity", None, None).await;
        assert_eq!(activity["runs"].as_array().unwrap().len(), 1);
        assert_eq!(activity["runs"][0]["status"], "completed");
        assert_eq!(activity["audit"][0]["tool"], "remember");
        assert_eq!(activity["audit"][0]["decision"], "allowed");

        let (_, _, status_body) = send(&env.router, "GET", "/api/status", None, None).await;
        assert_eq!(status_body["tokens_today"], 33);

        let captured = env.requests.lock().unwrap();
        assert_eq!(captured.len(), 2);
        let tool_names: Vec<&str> = captured[0]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["function"]["name"].as_str().unwrap())
            .collect();
        assert!(tool_names.contains(&"remember"));
        assert!(tool_names.contains(&"shell"));
        let system = captured[0]["messages"][0]["content"].as_str().unwrap();
        assert!(system.contains("Aster"));
        assert!(system.contains("AlwaysDesk"));
    }

    #[tokio::test]
    async fn empty_model_response_still_counts_reported_usage() {
        let env = setup(vec![text_response("   ")], None).await;
        let db = open_db(&env.state).unwrap();
        let outcome = agent::run_chat(&db, &env.state.model, &env.state.workspace, "main", "test")
            .await
            .unwrap();
        assert_eq!(outcome.status, "error");
        assert_eq!((outcome.tokens_in, outcome.tokens_out), (10, 5));
        let persisted = db.get_run(outcome.run_id).unwrap().unwrap();
        assert_eq!(persisted.status, "error");
        assert_eq!((persisted.tokens_in, persisted.tokens_out), (10, 5));
        assert_eq!(db.tokens_today(persisted.started_at).unwrap(), 15);
        assert_eq!(db.thread_messages("main", 5).unwrap().len(), 1);
    }

    #[tokio::test]
    async fn provider_error_counts_only_reported_tokens() {
        let env = setup(vec![], None).await;
        env._server.reset().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(400).set_body_json(
                    json!({"error": "invalid response", "usage": {"prompt_tokens": 9}}),
                ),
            )
            .mount(&env._server)
            .await;
        let db = open_db(&env.state).unwrap();
        let outcome = agent::run_chat(&db, &env.state.model, &env.state.workspace, "main", "test")
            .await
            .unwrap();
        assert_eq!(outcome.status, "error");
        assert_eq!((outcome.tokens_in, outcome.tokens_out), (9, 0));
    }

    #[tokio::test]
    async fn missing_choice_preserves_usage_from_previous_steps_and_failure() {
        let env = setup(
            vec![
                tool_response("call", "list_tasks", json!({})),
                json!({"choices": [], "usage": {"prompt_tokens": 11, "completion_tokens": 4}}),
            ],
            None,
        )
        .await;
        let db = open_db(&env.state).unwrap();
        let outcome = agent::run_chat(&db, &env.state.model, &env.state.workspace, "main", "test")
            .await
            .unwrap();
        assert_eq!(outcome.status, "error");
        assert_eq!((outcome.tokens_in, outcome.tokens_out), (23, 10));
        let run = db.get_run(outcome.run_id).unwrap().unwrap();
        assert_eq!((run.tokens_in, run.tokens_out), (23, 10));
    }

    #[tokio::test]
    async fn busy_database_reports_conflicts_without_consuming_work() {
        let env = setup(vec![], None).await;
        let owner = open_db(&env.state).unwrap();
        let other = open_db(&env.state).unwrap();
        let task = owner.create_task("due", "", "every:60").unwrap();
        owner.set_task_next_run(task.id, Some(1)).unwrap();
        let id = owner
            .create_approval(None, "other", None, "call", "notify", &json!({}), "test")
            .unwrap();
        let guard = owner.try_run_lock().unwrap();
        for (uri, body) in [
            ("/api/chat".to_string(), Some(json!({"message":"busy"}))),
            (format!("/api/tasks/{}/run", task.id), None),
            (format!("/api/approvals/{id}/reject"), Some(json!({}))),
        ] {
            let (status, _, _) = send(&env.router, "POST", &uri, None, body).await;
            assert_eq!(status, StatusCode::CONFLICT, "{uri}");
        }
        let err = crate::scheduler::tick(&other, &env.state.model, &env.state.workspace, 10)
            .await
            .unwrap_err();
        assert!(err.is::<crate::db::RunBusy>());
        assert_eq!(
            other.get_task(task.id).unwrap().unwrap().next_run_at,
            Some(1)
        );
        assert_eq!(other.get_approval(id).unwrap().unwrap().status, "pending");
        assert!(other.list_runs(10).unwrap().is_empty());
        drop(guard);
        let report = crate::scheduler::tick(&other, &env.state.model, &env.state.workspace, 10)
            .await
            .unwrap();
        assert_eq!(report.ran_task, Some(task.id));
    }

    #[tokio::test]
    async fn competing_chat_turn_does_not_leave_unanswered_tool_calls() {
        let env = setup(
            vec![
                tool_response("one", "delete_task", json!({"id": 1})),
                tool_response("two", "delete_task", json!({"id": 2})),
            ],
            None,
        )
        .await;
        let first = open_db(&env.state).unwrap();
        let second = open_db(&env.state).unwrap();
        let (a, b) = tokio::join!(
            agent::run_chat(
                &first,
                &env.state.model,
                &env.state.workspace,
                "main",
                "first"
            ),
            agent::run_chat(
                &second,
                &env.state.model,
                &env.state.workspace,
                "main",
                "second"
            ),
        );
        assert_ne!(a.is_ok(), b.is_ok());
        assert_eq!(first.list_approvals(None).unwrap().len(), 1);
        let history = first.thread_messages("main", 10).unwrap();
        assert_eq!(history.iter().filter(|m| m.tool_calls.is_some()).count(), 1);
        assert_eq!(history.len(), 2);
        assert_eq!(env.requests.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn rejecting_a_legacy_duplicate_does_not_resume_an_executing_thread() {
        let env = setup(vec![text_response("must not be requested")], None).await;
        let db = open_db(&env.state).unwrap();
        let first = db
            .create_approval(None, "main", None, "one", "notify", &json!({}), "first")
            .unwrap();
        assert!(db.claim_approval(first).unwrap());
        let legacy = rusqlite::Connection::open(&*env.state.db_path).unwrap();
        legacy
            .execute_batch(
                "INSERT INTO approvals (thread_id, tool_call_id, tool_name, args, created_at)
             VALUES ('main', 'two', 'notify', '{}', 1);",
            )
            .unwrap();
        let second = legacy.last_insert_rowid();
        let outcome = agent::resolve_approval(
            &db,
            &env.state.model,
            &env.state.workspace,
            second,
            false,
            None,
        )
        .await
        .unwrap();
        assert!(env._server.received_requests().await.unwrap().is_empty());
        assert_eq!(outcome.status, "awaiting_approval");
        assert_eq!(outcome.pending_approval.unwrap().id, first);
        assert_eq!(db.get_approval(second).unwrap().unwrap().status, "rejected");
    }

    #[tokio::test]
    async fn rejection_without_audit_leaves_approval_pending() {
        let env = setup(vec![], None).await;
        let db = open_db(&env.state).unwrap();
        let id = db
            .create_approval(
                None,
                "main",
                None,
                "call",
                "notify",
                &json!({"title":"once"}),
                "once",
            )
            .unwrap();
        rusqlite::Connection::open(&*env.state.db_path).unwrap().execute_batch(
            "CREATE TRIGGER fail_audit BEFORE INSERT ON audit_log BEGIN SELECT RAISE(ABORT, 'no space'); END;"
        ).unwrap();
        assert!(agent::resolve_approval(
            &db,
            &env.state.model,
            &env.state.workspace,
            id,
            false,
            None
        )
        .await
        .is_err());
        assert_eq!(db.get_approval(id).unwrap().unwrap().status, "pending");
        assert!(db.thread_messages("main", 5).unwrap().is_empty());
    }

    async fn fetch_approval(env: &TestEnv) -> i64 {
        Mock::given(method("GET"))
            .and(path("/fixture"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string("ok")
                    .set_delay(std::time::Duration::from_millis(200)),
            )
            .mount(&env._server)
            .await;
        let url = format!("{}/fixture", env._server.uri());
        open_db(&env.state)
            .unwrap()
            .create_approval(
                None,
                "main",
                None,
                "call",
                "fetch_url",
                &json!({"url": url}),
                &url,
            )
            .unwrap()
    }

    #[tokio::test]
    async fn concurrent_approval_resolvers_execute_once_across_connections() {
        let env = setup(vec![], None).await;
        let id = fetch_approval(&env).await;
        let first = open_db(&env.state).unwrap();
        let second = open_db(&env.state).unwrap();
        let resolve = |db| {
            agent::resolve_approval(db, &env.state.model, &env.state.workspace, id, true, None)
        };
        let (a, b) = tokio::join!(resolve(&first), resolve(&second));
        assert_ne!(a.is_ok(), b.is_ok());
        let calls = env._server.received_requests().await.unwrap();
        assert_eq!(
            calls.iter().filter(|r| r.url.path() == "/fixture").count(),
            1
        );
        assert_eq!(first.list_audit(5).unwrap().len(), 1);
        assert_eq!(
            second
                .thread_messages("main", 5)
                .unwrap()
                .iter()
                .filter(|m| m.role == "tool")
                .count(),
            1
        );
    }

    #[tokio::test]
    async fn cancelled_tool_future_keeps_claim_and_blocks_replay() {
        let env = setup(vec![], None).await;
        let id = fetch_approval(&env).await;
        let db = open_db(&env.state).unwrap();
        let other = open_db(&env.state).unwrap();
        {
            let mut pending = Box::pin(agent::resolve_approval(
                &db,
                &env.state.model,
                &env.state.workspace,
                id,
                true,
                None,
            ));
            assert!(futures_util::poll!(&mut pending).is_pending());
            assert_eq!(other.get_approval(id).unwrap().unwrap().status, "executing");
            other.set_setting("unrelated", "ok").unwrap();
        }
        drop(db);
        let reopened = open_db(&env.state).unwrap();
        for approve in [false, true] {
            assert!(agent::resolve_approval(
                &reopened,
                &env.state.model,
                &env.state.workspace,
                id,
                approve,
                None
            )
            .await
            .is_err());
        }
        assert!(agent::run_chat(
            &other,
            &env.state.model,
            &env.state.workspace,
            "main",
            "retry"
        )
        .await
        .is_err());
        assert!(env.requests.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn cancelled_handler_keeps_run_lock_until_worker_finishes() {
        let env = setup(vec![], None).await;
        let id = fetch_approval(&env).await;
        let mut request = Box::pin(resolve_approval_handler(env.state.clone(), id, true, None));
        assert!(futures_util::poll!(&mut request).is_pending());
        drop(request);
        let still_locked = env.state.run_lock.try_lock().is_err();
        let _guard = env.state.run_lock.lock().await;
        assert!(still_locked);
        assert_eq!(
            open_db(&env.state)
                .unwrap()
                .get_approval(id)
                .unwrap()
                .unwrap()
                .status,
            "approved"
        );
    }

    #[tokio::test]
    async fn failed_tool_message_rolls_back_decision_and_audit_without_replay() {
        let env = setup(vec![], None).await;
        let db = open_db(&env.state).unwrap();
        let id = db
            .create_approval(
                None,
                "main",
                None,
                "call",
                "notify",
                &json!({"title":"once"}),
                "once",
            )
            .unwrap();
        let other = rusqlite::Connection::open(&*env.state.db_path).unwrap();
        other
            .execute_batch(
                "CREATE TRIGGER fail_tool BEFORE INSERT ON messages WHEN NEW.role='tool'
            BEGIN SELECT RAISE(ABORT, 'no space'); END;",
            )
            .unwrap();
        let resolve =
            || agent::resolve_approval(&db, &env.state.model, &env.state.workspace, id, true, None);
        assert!(resolve().await.is_err());
        assert_eq!(db.get_approval(id).unwrap().unwrap().status, "executing");
        assert!(db.list_audit(5).unwrap().is_empty());
        assert!(db.thread_messages("main", 5).unwrap().is_empty());
        other.execute_batch("DROP TRIGGER fail_tool").unwrap();
        assert!(resolve().await.is_err());
        assert_eq!(db.list_notifications(false, 10).unwrap().len(), 1);
    }

    #[tokio::test]
    async fn approval_approve_executes_and_resumes_thread() {
        let env = setup(
            vec![
                tool_response(
                    "call_shell",
                    "shell",
                    json!({"command": "echo approved-test"}),
                ),
                text_response("Shell command completed."),
            ],
            None,
        )
        .await;
        let (status, _, body) = send(
            &env.router,
            "POST",
            "/api/chat",
            None,
            Some(json!({"message": "Run the test command"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "body={body}");
        assert_eq!(body["status"], "awaiting_approval");
        assert_eq!(body["pending_approval"]["tool_name"], "shell");
        let approval_id = body["pending_approval"]["id"].as_i64().unwrap();

        // A second chat message on the same thread is rejected while pending.
        let (status, _, error) = send(
            &env.router,
            "POST",
            "/api/chat",
            None,
            Some(json!({"message": "another message"})),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert!(error["error"]
            .as_str()
            .unwrap()
            .contains("pending approval"));

        let (_, _, approvals) = send(
            &env.router,
            "GET",
            "/api/approvals?status=pending",
            None,
            None,
        )
        .await;
        assert_eq!(approvals["count"], 1);
        let (_, _, notifications) = send(
            &env.router,
            "GET",
            "/api/notifications?unread_only=true",
            None,
            None,
        )
        .await;
        assert_eq!(notifications["count"], 1);
        assert_eq!(notifications["notifications"][0]["kind"], "approval");

        let (status, _, outcome) = send(
            &env.router,
            "POST",
            &format!("/api/approvals/{approval_id}/approve"),
            None,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "outcome={outcome}");
        assert_eq!(outcome["status"], "completed");
        assert_eq!(outcome["reply"], "Shell command completed.");

        let (_, _, activity) = send(&env.router, "GET", "/api/activity", None, None).await;
        let decisions: Vec<&str> = activity["audit"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["decision"].as_str().unwrap())
            .collect();
        assert!(decisions.contains(&"ask"));
        assert!(decisions.contains(&"approved"));
        let approved = activity["audit"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["decision"] == "approved")
            .unwrap();
        assert!(approved["result"]
            .as_str()
            .unwrap()
            .contains("approved-test"));

        let (_, _, messages) = send(
            &env.router,
            "GET",
            "/api/messages?thread_id=main",
            None,
            None,
        )
        .await;
        let serialized = serde_json::to_string(&messages["messages"]).unwrap();
        assert!(serialized.contains("approved-test"));
        let (_, _, pending) = send(
            &env.router,
            "GET",
            "/api/approvals?status=pending",
            None,
            None,
        )
        .await;
        assert_eq!(pending["count"], 0);
        let (_, _, status_body) = send(&env.router, "GET", "/api/status", None, None).await;
        assert_eq!(status_body["pending_approvals"], 0);
        assert_eq!(env.requests.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn rejection_resumes_without_executing_action() {
        let env = setup(
            vec![
                tool_response(
                    "call_shell",
                    "shell",
                    json!({"command": "echo should-not-run"}),
                ),
                text_response("Understood, I will not run it."),
            ],
            None,
        )
        .await;
        let (_, _, body) = send(
            &env.router,
            "POST",
            "/api/chat",
            None,
            Some(json!({"message": "Run it"})),
        )
        .await;
        let approval_id = body["pending_approval"]["id"].as_i64().unwrap();
        let (status, _, outcome) = send(
            &env.router,
            "POST",
            &format!("/api/approvals/{approval_id}/reject"),
            None,
            Some(json!({"reason": "not now"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "outcome={outcome}");
        assert_eq!(outcome["status"], "completed");
        assert_eq!(outcome["reply"], "Understood, I will not run it.");
        let (_, _, activity) = send(&env.router, "GET", "/api/activity", None, None).await;
        let decisions: Vec<&str> = activity["audit"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["decision"].as_str().unwrap())
            .collect();
        assert!(decisions.contains(&"rejected"));
        assert!(!decisions.contains(&"approved"));
        let rejected = activity["audit"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["decision"] == "rejected")
            .unwrap();
        assert!(rejected["result"]
            .as_str()
            .unwrap()
            .contains("user rejected this action"));
        let (_, _, messages) = send(
            &env.router,
            "GET",
            "/api/messages?thread_id=main",
            None,
            None,
        )
        .await;
        let tool_messages: Vec<&Value> = messages["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|message| message["role"] == "tool")
            .collect();
        assert_eq!(tool_messages.len(), 1);
        let tool_content = tool_messages[0]["content"].as_str().unwrap();
        assert!(tool_content.contains("user rejected this action"));
        assert!(tool_content.contains("not now"));
        assert!(!tool_content.contains("should-not-run"));
    }

    #[tokio::test]
    async fn blocked_rule_prevents_tool_call() {
        let env = setup(
            vec![
                tool_response("call_shell", "shell", json!({"command": "echo hi"})),
                text_response("Blocked as expected."),
            ],
            None,
        )
        .await;
        let (status, _, rule) = send(
            &env.router,
            "POST",
            "/api/rules",
            None,
            Some(
                json!({"tool": "shell", "pattern": "echo *", "decision": "block", "note": "test"}),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(rule["decision"], "block");

        let (status, _, body) = send(
            &env.router,
            "POST",
            "/api/chat",
            None,
            Some(json!({"message": "Echo hi"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "body={body}");
        assert_eq!(body["status"], "completed");
        assert_eq!(body["reply"], "Blocked as expected.");
        let (_, _, approvals) = send(
            &env.router,
            "GET",
            "/api/approvals?status=pending",
            None,
            None,
        )
        .await;
        assert_eq!(approvals["count"], 0);
        let (_, _, activity) = send(&env.router, "GET", "/api/activity", None, None).await;
        assert_eq!(activity["audit"][0]["decision"], "blocked");
        let captured = env.requests.lock().unwrap();
        let second_messages = serde_json::to_string(&captured[1]["messages"]).unwrap();
        assert!(second_messages.contains("Blocked by safety rule"));
    }

    #[tokio::test]
    async fn subagent_tool_spawns_child_run() {
        let env = setup(
            vec![
                tool_response(
                    "call_sub",
                    "spawn_subagent",
                    json!({"role": "researcher", "task": "Find one fact"}),
                ),
                text_response("Child findings: 42"),
                text_response("Final answer with findings"),
            ],
            None,
        )
        .await;
        let (status, _, body) = send(
            &env.router,
            "POST",
            "/api/chat",
            None,
            Some(json!({"message": "Research something"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "body={body}");
        assert_eq!(body["status"], "completed");
        assert_eq!(body["reply"], "Final answer with findings");

        let (_, _, activity) = send(&env.router, "GET", "/api/activity", None, None).await;
        let runs = activity["runs"].as_array().unwrap();
        assert_eq!(runs.len(), 2);
        let child = runs.iter().find(|run| run["kind"] == "subagent").unwrap();
        let parent = runs.iter().find(|run| run["kind"] == "chat").unwrap();
        assert_eq!(child["parent_run_id"], parent["id"]);
        assert_eq!(child["status"], "completed");
        let audit = activity["audit"].as_array().unwrap();
        let spawn = audit
            .iter()
            .find(|entry| entry["tool"] == "spawn_subagent")
            .unwrap();
        assert_eq!(spawn["decision"], "allowed");
        assert!(spawn["result"]
            .as_str()
            .unwrap()
            .contains("Child findings: 42"));

        let captured = env.requests.lock().unwrap();
        assert_eq!(captured.len(), 3);
        let child_tools: Vec<&str> = captured[1]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["function"]["name"].as_str().unwrap())
            .collect();
        assert!(child_tools.contains(&"fetch_url"));
        assert!(!child_tools.contains(&"shell"));
        assert!(!child_tools.contains(&"spawn_subagent"));
    }

    #[tokio::test]
    async fn tasks_settings_journal_and_rules_api_crud() {
        let env = setup(vec![], None).await;

        let (status, _, task) = send(
            &env.router,
            "POST",
            "/api/tasks",
            None,
            Some(json!({"title": "Daily check", "description": "desc", "schedule": "every:60"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let task_id = task["id"].as_i64().unwrap();
        assert_eq!(task["status"], "active");
        // create_task schedules the first run using the current clock.
        assert!(task["next_run_at"].as_i64().is_some());

        let (_, _, listed) = send(&env.router, "GET", "/api/tasks?status=active", None, None).await;
        assert_eq!(listed["count"], 1);
        let (status, _, outcome) = send(
            &env.router,
            "POST",
            &format!("/api/tasks/{task_id}/run"),
            None,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "outcome={outcome}");
        assert_eq!(outcome["status"], "completed");
        assert_eq!(outcome["reply"], "done");
        let (_, _, ran_task) =
            send(&env.router, "GET", "/api/tasks?status=active", None, None).await;
        assert!(ran_task["tasks"][0]["last_run_at"].as_i64().is_some());
        let (status, _, paused) = send(
            &env.router,
            "PATCH",
            &format!("/api/tasks/{task_id}"),
            None,
            Some(json!({"status": "paused"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(paused["status"], "paused");
        let (status, _, _) = send(
            &env.router,
            "POST",
            "/api/tasks",
            None,
            Some(json!({"title": "Bad", "schedule": "sometimes"})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (_, _, deleted) = send(
            &env.router,
            "DELETE",
            &format!("/api/tasks/{task_id}"),
            None,
            None,
        )
        .await;
        assert_eq!(deleted["deleted"], task_id);
        let (status, _, _) = send(
            &env.router,
            "DELETE",
            &format!("/api/tasks/{task_id}"),
            None,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        let (status, _, updated) = send(
            &env.router,
            "PUT",
            "/api/settings",
            None,
            Some(json!({"dot_name": "Nova", "proactive_enabled": false, "proactive_interval_secs": 120, "daily_token_budget": 5000, "max_tool_steps": 6, "persona": "Be concise."})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "body={updated}");
        assert_eq!(updated["settings"]["dot_name"], "Nova");
        assert_eq!(updated["settings"]["max_tool_steps"], 6);
        let (_, _, settings) = send(&env.router, "GET", "/api/settings", None, None).await;
        assert_eq!(settings["settings"]["persona"], "Be concise.");
        let (status, _, _) = send(
            &env.router,
            "PUT",
            "/api/settings",
            None,
            Some(json!({"max_tool_steps": 99})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        let (status, _, entry) = send(
            &env.router,
            "POST",
            "/api/journal",
            None,
            Some(json!({"content": "Remember the milk", "kind": "note", "tags": ["home"]})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let entry_id = entry["id"].as_i64().unwrap();
        let (_, _, search) = send(&env.router, "GET", "/api/journal?query=milk", None, None).await;
        assert_eq!(search["count"], 1);
        let (_, _, deleted) = send(
            &env.router,
            "DELETE",
            &format!("/api/journal/{entry_id}"),
            None,
            None,
        )
        .await;
        assert_eq!(deleted["deleted"], entry_id);

        let (_, _, rules) = send(&env.router, "GET", "/api/rules", None, None).await;
        let count = rules["count"].as_i64().unwrap();
        let (status, _, created) = send(
            &env.router,
            "POST",
            "/api/rules",
            None,
            Some(json!({"tool": "shell", "pattern": "git status*", "decision": "allow", "note": "safe"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let rule_id = created["id"].as_i64().unwrap();
        let (_, _, rules) = send(&env.router, "GET", "/api/rules", None, None).await;
        assert_eq!(rules["count"], count + 1);
        let (_, _, deleted) = send(
            &env.router,
            "DELETE",
            &format!("/api/rules/{rule_id}"),
            None,
            None,
        )
        .await;
        assert_eq!(deleted["deleted"], rule_id);
        let (status, _, _) = send(
            &env.router,
            "DELETE",
            &format!("/api/rules/{rule_id}"),
            None,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        let db = Database::open(&*env.state.db_path).unwrap();
        let notification_id = db
            .add_notification("info", "Hello", "Body", None, None)
            .unwrap();
        let (_, _, notifications) = send(
            &env.router,
            "GET",
            "/api/notifications?unread_only=true",
            None,
            None,
        )
        .await;
        assert_eq!(notifications["count"], 1);
        let (_, _, marked) = send(
            &env.router,
            "POST",
            &format!("/api/notifications/{notification_id}/read"),
            None,
            None,
        )
        .await;
        assert_eq!(marked["read"], true);
        let (_, _, all_read) = send(
            &env.router,
            "POST",
            "/api/notifications/read-all",
            None,
            None,
        )
        .await;
        assert_eq!(all_read["marked"], 0);
    }
}
