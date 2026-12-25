use alwaysdesk::db::{now_unix, Database};
use alwaysdesk::model::{
    ModelClient, ModelConfig, DEFAULT_API_KEY_ENV, DEFAULT_BASE_URL, DEFAULT_MODEL,
    DEFAULT_TIMEOUT_SECS,
};
use alwaysdesk::{agent, scheduler, server, tools};
use anyhow::{bail, Context, Result};
use clap::error::{ContextKind, ContextValue, ErrorKind, KindFormatter};
use clap::{Args, CommandFactory, Parser, Subcommand};
use serde_json::json;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::net::TcpListener;

#[derive(Debug, Parser)]
#[command(
    name = "alwaysdesk",
    version,
    about = "Local-first always-on personal AI agent with persistent memory, background tasks, approvals and a web console"
)]
struct Cli {
    /// Path to the SQLite database.
    #[arg(
        long,
        global = true,
        env = "ALWAYSDESK_DB",
        default_value = "alwaysdesk.db"
    )]
    db: PathBuf,
    /// Directory where the agent may read and write files.
    #[arg(
        long,
        global = true,
        env = "ALWAYSDESK_WORKSPACE",
        default_value = "alwaysdesk-workspace"
    )]
    workspace: PathBuf,
    /// OpenAI-compatible API base URL (Ollama, LM Studio, vLLM, OpenAI, …).
    #[arg(long, global = true, env = "ALWAYSDESK_BASE_URL", default_value = DEFAULT_BASE_URL)]
    base_url: String,
    /// Chat/tool-calling model name.
    #[arg(long, global = true, env = "ALWAYSDESK_MODEL", default_value = DEFAULT_MODEL)]
    model: String,
    /// Environment variable holding the optional API key.
    #[arg(long, global = true, default_value = DEFAULT_API_KEY_ENV)]
    api_key_env: String,
    /// Model request timeout in seconds.
    #[arg(
        long,
        global = true,
        default_value_t = DEFAULT_TIMEOUT_SECS,
        value_parser = clap::value_parser!(u64).range(1..=600)
    )]
    timeout: u64,
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Create/migrate the database, seed defaults and create the workspace.
    Init,
    /// Run the web console and background scheduler.
    Serve(ServeArgs),
    /// Send one message to the dot and print the result.
    Ask(AskArgs),
    /// Save and read journal entries locally, without running the agent.
    #[command(subcommand)]
    Journal(JournalCommand),
    /// Read a thread's latest messages in chronological order.
    History(HistoryArgs),
    /// Approve a pending action, execute it and resume the dot.
    Approve(ApproveArgs),
    /// Reject a pending action and resume the dot.
    Reject(ApproveArgs),
    /// Run one scheduler pass (due task or proactive heartbeat) and print a JSON report.
    Tick,
    /// Print current dot status.
    Status(StatusArgs),
}

#[derive(Debug, Args)]
struct ServeArgs {
    /// Listen address. Non-loopback addresses require a token unless --allow-insecure is passed.
    #[arg(long, default_value = "127.0.0.1:8787")]
    listen: String,
    /// Shared console/API token (sent as ?token=, X-API-Token or Authorization: Bearer).
    #[arg(long, env = "ALWAYSDESK_TOKEN")]
    token: Option<String>,
    /// Allow binding to a non-loopback address without a token (insecure).
    #[arg(long)]
    allow_insecure: bool,
    /// Background scheduler tick interval in seconds.
    #[arg(
        long,
        default_value_t = 15,
        value_parser = clap::value_parser!(u64).range(1..=3600)
    )]
    tick_seconds: u64,
}

#[derive(Debug, Args)]
struct AskArgs {
    /// Message to send to the dot.
    message: String,
    /// Conversation thread id.
    #[arg(long, default_value = "main")]
    thread: String,
    /// Print the full JSON outcome instead of just the reply.
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Subcommand)]
enum JournalCommand {
    /// Save one entry from TEXT or --stdin. Recent entries may be used in later agent runs.
    Add(JournalAddArgs),
    /// List recent entries, newest first.
    List(JournalReadArgs),
    /// Search entry text and tags.
    Search {
        query: String,
        #[command(flatten)]
        options: JournalReadArgs,
    },
}

#[derive(Debug, Args)]
struct JournalAddArgs {
    #[arg(required_unless_present = "stdin", conflicts_with = "stdin")]
    text: Option<String>,
    /// Read a single UTF-8 entry from standard input (at most 32000 bytes).
    #[arg(long)]
    stdin: bool,
    #[arg(long, default_value = "note", value_parser = ["note", "preference", "fact", "observation"])]
    kind: String,
    /// Tag for this entry. Repeat to add more tags.
    #[arg(long = "tag", value_name = "TAG")]
    tags: Vec<String>,
    /// Print the saved entry as JSON.
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct JournalReadArgs {
    /// Maximum entries to return (up to 200 for list, 100 for search).
    #[arg(long, default_value_t = 50)]
    limit: usize,
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct HistoryArgs {
    /// Conversation or task thread ID, e.g. task-7.
    #[arg(long, value_name = "ID", default_value = "main")]
    thread: String,
    /// Maximum messages to return (up to 300).
    #[arg(long, default_value_t = 100)]
    limit: usize,
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct ApproveArgs {
    /// Pending approval id (shown by `ask`, the console or the inbox).
    #[arg(value_name = "ID", value_parser = parse_positive_id)]
    id: i64,
    /// Optional reason (used when rejecting).
    #[arg(long)]
    reason: Option<String>,
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct StatusArgs {
    #[arg(long)]
    json: bool,
}

fn parse_positive_id(raw: &str) -> std::result::Result<i64, String> {
    let value: i64 = raw
        .parse()
        .map_err(|_| format!("invalid id '{raw}': expected a positive integer"))?;
    if value < 1 {
        return Err("id must be at least 1".to_string());
    }
    Ok(value)
}

fn exit_cli_error(mut error: clap::Error) -> ! {
    // Clap can quote private text in diagnostics. Use partial matches only to
    // identify the failed command, never to execute it.
    if error.use_stderr()
        && Cli::command()
            .ignore_errors(true)
            .try_get_matches()
            .is_ok_and(|args| matches!(args.subcommand_name(), Some("journal" | "history")))
    {
        match error.kind() {
            ErrorKind::InvalidValue | ErrorKind::ValueValidation => {
                error.insert(
                    ContextKind::InvalidValue,
                    ContextValue::String("[omitted]".into()),
                );
                error.remove(ContextKind::SuggestedValue);
            }
            ErrorKind::UnknownArgument
            | ErrorKind::InvalidSubcommand
            | ErrorKind::TooManyValues => {
                error.apply::<KindFormatter>().exit();
            }
            _ => {}
        }
    }
    error.exit()
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::try_parse().unwrap_or_else(|error| exit_cli_error(error));
    let global = GlobalConfig {
        db: cli.db,
        workspace: cli.workspace,
        model: ModelConfig {
            base_url: cli.base_url,
            model: cli.model,
            api_key_env: cli.api_key_env,
            timeout_secs: cli.timeout,
        },
    };
    match cli.command {
        Command::Init => cmd_init(&global),
        Command::Serve(args) => cmd_serve(&global, args).await,
        Command::Ask(args) => cmd_ask(&global, args).await,
        Command::Journal(command) => cmd_journal(&global.db, command),
        Command::History(args) => cmd_history(&global.db, args),
        Command::Approve(args) => cmd_decision(&global, args, true).await,
        Command::Reject(args) => cmd_decision(&global, args, false).await,
        Command::Tick => cmd_tick(&global).await,
        Command::Status(args) => cmd_status(&global, args),
    }
}

#[derive(Debug, Clone)]
struct GlobalConfig {
    db: PathBuf,
    workspace: PathBuf,
    model: ModelConfig,
}

fn cmd_init(global: &GlobalConfig) -> Result<()> {
    let db = Database::open(&global.db)?;
    let workspace = tools::ensure_workspace(&global.workspace)?;
    let settings = db.settings()?;
    println!(
        "initialized AlwaysDesk at {} (workspace {}, dot '{}')",
        global.db.display(),
        workspace.display(),
        settings.dot_name
    );
    Ok(())
}

async fn cmd_serve(global: &GlobalConfig, args: ServeArgs) -> Result<()> {
    let token = args
        .token
        .map(|token| token.trim().to_string())
        .filter(|token| !token.is_empty());
    validate_bind_security(&args.listen, token.as_deref(), args.allow_insecure)?;
    let db = Database::open(&global.db)?;
    let settings = db.settings()?;
    let workspace = tools::ensure_workspace(&global.workspace)?;
    let model = ModelClient::new(global.model.clone())?;
    let state = server::AppState::new(global.db.clone(), workspace, model, token);
    let listener = TcpListener::bind(&args.listen)
        .await
        .with_context(|| format!("failed to bind {}", args.listen))?;
    let local_addr = listener.local_addr()?;
    eprintln!(
        "AlwaysDesk {} listening on http://{} (dot: {}, model: {})",
        env!("CARGO_PKG_VERSION"),
        local_addr,
        settings.dot_name,
        global.model.model
    );
    if state.token.is_none() && !args.allow_insecure {
        eprintln!(
            "authentication is disabled on the loopback console (pass --token to require one)"
        );
    }

    let scheduler_state = state.clone();
    let tick_seconds = args.tick_seconds;
    let _scheduler_thread = std::thread::Builder::new()
        .name("alwaysdesk-scheduler".to_string())
        .spawn(move || {
            let runtime = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime,
                Err(err) => {
                    eprintln!("scheduler runtime error: {err}");
                    return;
                }
            };
            runtime.block_on(async move {
                let mut interval = tokio::time::interval(Duration::from_secs(tick_seconds));
                interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                interval.tick().await;
                loop {
                    interval.tick().await;
                    let _guard = scheduler_state.run_lock.lock().await;
                    match Database::open(&*scheduler_state.db_path) {
                        Ok(db) => {
                            match scheduler::tick(
                                &db,
                                scheduler_state.model.as_ref(),
                                &scheduler_state.workspace,
                                now_unix(),
                            )
                            .await
                            {
                                Ok(report) => {
                                    if report.ran_task.is_some() || report.ran_proactive {
                                        eprintln!(
                                            "scheduler: task={:?} proactive={} status={:?}",
                                            report.ran_task,
                                            report.ran_proactive,
                                            report.outcome_status
                                        );
                                    }
                                }
                                Err(err) => eprintln!("scheduler error: {err:#}"),
                            }
                        }
                        Err(err) => eprintln!("scheduler database error: {err:#}"),
                    }
                }
            });
        })
        .context("failed to start scheduler thread")?;

    axum::serve(listener, server::router(state))
        .with_graceful_shutdown(shutdown_signal())
        .await
        .context("HTTP server failed")?;
    Ok(())
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        let mut terminate =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {},
            _ = async {
                if let Some(signal) = terminate.as_mut() {
                    signal.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {},
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

async fn cmd_ask(global: &GlobalConfig, args: AskArgs) -> Result<()> {
    let db = Database::open(&global.db)?;
    let workspace = tools::ensure_workspace(&global.workspace)?;
    let model = ModelClient::new(global.model.clone())?;
    let outcome = agent::run_chat(&db, &model, &workspace, &args.thread, &args.message).await?;
    if args.json {
        println!("{}", serde_json::to_string_pretty(&outcome)?);
    } else {
        match outcome.status.as_str() {
            "completed" => println!("{}", outcome.reply.unwrap_or_default()),
            "awaiting_approval" => println!("{}", outcome.reply.unwrap_or_default()),
            _ => eprintln!(
                "error: {}",
                outcome
                    .error
                    .or(outcome.reply)
                    .unwrap_or_else(|| "unknown error".to_string())
            ),
        }
    }
    if outcome.status == "error" {
        std::process::exit(1);
    }
    Ok(())
}

fn cmd_journal_add(path: &Path, args: JournalAddArgs) -> Result<()> {
    const MAX_BYTES: usize = 32_000;
    let content = if args.stdin {
        // Read one byte past the cap so oversized input is rejected, not truncated.
        let mut text = String::new();
        std::io::stdin()
            .lock()
            .take((MAX_BYTES + 1) as u64)
            .read_to_string(&mut text)
            .context("failed to read UTF-8 journal text from stdin")?;
        text
    } else {
        args.text.context("provide TEXT or --stdin")?
    };
    if content.len() > MAX_BYTES || content.trim().is_empty() {
        bail!("journal content must be 1..={MAX_BYTES} bytes and not blank");
    }
    let entry = Database::open(path)?.add_journal(&args.kind, &content, &args.tags)?;
    if args.json {
        println!("{}", serde_json::to_string_pretty(&entry)?);
    } else {
        println!("Saved journal entry #{} ({})", entry.id, entry.kind);
    }
    Ok(())
}

fn cmd_journal(path: &Path, command: JournalCommand) -> Result<()> {
    let (query, options) = match command {
        JournalCommand::Add(args) => return cmd_journal_add(path, args),
        JournalCommand::List(options) => (String::new(), options),
        JournalCommand::Search { query, options } => (query, options),
    };
    let query = query.trim();
    let db = Database::open_read_only(path)?;
    let entries = if query.is_empty() {
        db.list_journal(options.limit)?
    } else {
        db.search_journal(query, options.limit)?
    };
    if options.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "query": query,
                "count": entries.len(),
                "entries": entries,
            }))?
        );
    } else {
        for entry in entries {
            let tags = if entry.tags.is_empty() {
                String::new()
            } else {
                format!(" [{}]", entry.tags)
            };
            println!("#{} {}{}: {}", entry.id, entry.kind, tags, entry.content);
        }
    }
    Ok(())
}

fn cmd_history(path: &Path, args: HistoryArgs) -> Result<()> {
    let thread_id = match args.thread.trim() {
        "" => "main",
        id if id.len() > 80 => bail!("thread_id is too long"),
        id => id,
    };
    let messages =
        Database::open_read_only(path)?.thread_messages(thread_id, args.limit.clamp(1, 300))?;
    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "thread_id": thread_id,
                "count": messages.len(),
                "messages": messages,
            }))?
        );
    } else {
        for message in messages {
            let text = match message.content.as_deref() {
                Some(text) => text,
                None if message.tool_calls.is_some() => "[tool calls]",
                None => "",
            };
            println!("{}: {text}", message.role);
        }
    }
    Ok(())
}

async fn cmd_decision(global: &GlobalConfig, args: ApproveArgs, approve: bool) -> Result<()> {
    let db = Database::open(&global.db)?;
    let workspace = tools::ensure_workspace(&global.workspace)?;
    let model = ModelClient::new(global.model.clone())?;
    let outcome = agent::resolve_approval(
        &db,
        &model,
        &workspace,
        args.id,
        approve,
        args.reason.as_deref(),
    )
    .await?;
    if args.json {
        println!("{}", serde_json::to_string_pretty(&outcome)?);
    } else {
        match outcome.status.as_str() {
            "completed" => println!("{}", outcome.reply.unwrap_or_default()),
            "awaiting_approval" => println!("{}", outcome.reply.unwrap_or_default()),
            _ => eprintln!(
                "error: {}",
                outcome
                    .error
                    .or(outcome.reply)
                    .unwrap_or_else(|| "unknown error".to_string())
            ),
        }
    }
    if outcome.status == "error" {
        std::process::exit(1);
    }
    Ok(())
}

async fn cmd_tick(global: &GlobalConfig) -> Result<()> {
    let db = Database::open(&global.db)?;
    let workspace = tools::ensure_workspace(&global.workspace)?;
    let model = ModelClient::new(global.model.clone())?;
    let report = scheduler::tick(&db, &model, &workspace, now_unix()).await?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

fn cmd_status(global: &GlobalConfig, args: StatusArgs) -> Result<()> {
    let db = Database::open(&global.db)?;
    let settings = db.settings()?;
    let counts = db.status_counts()?;
    let tokens_today = db.tokens_today(now_unix())?;
    let next_proactive_at = db
        .get_setting("next_proactive_at")?
        .and_then(|value| value.parse::<i64>().ok())
        .filter(|value| *value > 0);
    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "dot_name": settings.dot_name,
                "model": global.model.model,
                "daily_token_budget": settings.daily_token_budget,
                "tokens_today": tokens_today,
                "active_tasks": counts.active_tasks,
                "pending_approvals": counts.pending_approvals,
                "unread_notifications": counts.unread_notifications,
                "proactive_enabled": settings.proactive_enabled,
                "proactive_interval_secs": settings.proactive_interval_secs,
                "next_proactive_at": next_proactive_at,
                "database": global.db.display().to_string(),
                "workspace": global.workspace.display().to_string(),
            }))?
        );
    } else {
        println!("Dot: {}", settings.dot_name);
        println!("Model: {}", global.model.model);
        println!(
            "Tokens today: {}{}",
            tokens_today,
            if settings.daily_token_budget > 0 {
                format!(" / {}", settings.daily_token_budget)
            } else {
                " (unlimited)".to_string()
            }
        );
        println!("Active tasks: {}", counts.active_tasks);
        println!("Pending approvals: {}", counts.pending_approvals);
        println!("Unread notifications: {}", counts.unread_notifications);
        println!(
            "Proactive research: {} (every {}s, next {:?})",
            if settings.proactive_enabled {
                "on"
            } else {
                "off"
            },
            settings.proactive_interval_secs,
            next_proactive_at
        );
        println!("Database: {}", global.db.display());
        println!("Workspace: {}", global.workspace.display());
    }
    Ok(())
}

fn listen_host(listen: &str) -> &str {
    let trimmed = listen.trim();
    if let Some(rest) = trimmed.strip_prefix('[') {
        return rest.split(']').next().unwrap_or("");
    }
    if trimmed.matches(':').count() > 1 {
        return trimmed;
    }
    match trimmed.rsplit_once(':') {
        Some((host, _port)) => host,
        None => trimmed,
    }
}

fn listen_is_loopback(listen: &str) -> bool {
    let host = listen_host(listen)
        .trim()
        .trim_end_matches('.')
        .to_ascii_lowercase();
    host == "localhost" || host == "::1" || host == "0:0:0:0:0:0:0:1" || host.starts_with("127.")
}

fn validate_bind_security(listen: &str, token: Option<&str>, allow_insecure: bool) -> Result<()> {
    if allow_insecure
        || token.is_some_and(|token| !token.trim().is_empty())
        || listen_is_loopback(listen)
    {
        return Ok(());
    }
    bail!(
        "refusing to bind to non-loopback address '{listen}' without a token; pass --token/ALWAYSDESK_TOKEN or --allow-insecure"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_detection_and_bind_security() {
        for address in [
            "127.0.0.1:8787",
            "localhost:8787",
            "[::1]:8787",
            "::1",
            "LOCALHOST:8787",
        ] {
            assert!(listen_is_loopback(address), "expected loopback: {address}");
        }
        for address in ["0.0.0.0:8787", "[::]:8787", ":8787", "example.com:8787"] {
            assert!(
                !listen_is_loopback(address),
                "expected non-loopback: {address}"
            );
        }
        assert!(validate_bind_security("127.0.0.1:8787", None, false).is_ok());
        assert!(validate_bind_security("0.0.0.0:8787", Some("secret"), false).is_ok());
        assert!(validate_bind_security("0.0.0.0:8787", None, true).is_ok());
        let err = validate_bind_security("0.0.0.0:8787", None, false)
            .unwrap_err()
            .to_string();
        assert!(err.contains("--token"));
        assert!(err.contains("--allow-insecure"));
    }

    #[test]
    fn parses_cli_defaults_and_options() {
        let cli = Cli::try_parse_from(["alwaysdesk", "status"]).unwrap();
        assert_eq!(cli.db, PathBuf::from("alwaysdesk.db"));
        assert_eq!(cli.workspace, PathBuf::from("alwaysdesk-workspace"));
        assert_eq!(cli.model, DEFAULT_MODEL);
        assert_eq!(cli.base_url, DEFAULT_BASE_URL);
        assert!(matches!(cli.command, Command::Status(_)));

        let cli = Cli::try_parse_from([
            "alwaysdesk",
            "--db",
            "test.db",
            "--model",
            "my-model",
            "ask",
            "hello",
            "--thread",
            "work",
            "--json",
        ])
        .unwrap();
        assert_eq!(cli.db, PathBuf::from("test.db"));
        assert_eq!(cli.model, "my-model");
        match cli.command {
            Command::Ask(args) => {
                assert_eq!(args.message, "hello");
                assert_eq!(args.thread, "work");
                assert!(args.json);
            }
            _ => panic!("expected ask"),
        }

        let serve = Cli::try_parse_from([
            "alwaysdesk",
            "serve",
            "--listen",
            "127.0.0.1:9000",
            "--tick-seconds",
            "5",
            "--allow-insecure",
        ])
        .unwrap();
        match serve.command {
            Command::Serve(args) => {
                assert_eq!(args.tick_seconds, 5);
                assert!(args.allow_insecure);
            }
            _ => panic!("expected serve"),
        }
        assert!(Cli::try_parse_from(["alwaysdesk", "serve", "--tick-seconds", "0"]).is_err());
        assert!(Cli::try_parse_from(["alwaysdesk", "approve", "0"]).is_err());
    }
}
