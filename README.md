# AlwaysDesk

[![CI](https://github.com/juzorei/AlwaysDesk/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/juzorei/AlwaysDesk/actions/workflows/ci.yml)
[![License: AGPL-3.0-only](https://img.shields.io/badge/license-AGPL--3.0--only-blue.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/rust-stable-orange.svg)](https://www.rust-lang.org/)

Local-first always-on personal AI agent for Windows and Linux. AlwaysDesk gives you a persistent dot with a name and persona, long-term journal memory, background tasks, proactive read-only research, specialist subagents, approval rules, a daily token budget and a built-in web console — all in one Rust binary with a single SQLite database.

## Why AlwaysDesk

- Always-on agent that keeps working between conversations: scheduled tasks and proactive research heartbeats run in the background.
- Runs locally on your machine with your files and tools; no hosted backend, no telemetry and no vendor lock-in.
- Works with local models through Ollama or any OpenAI-compatible chat completions API with tool calling.
- Safe by default: proactive research is restricted to read-only tools, risky actions ask for approval, destructive shell patterns are blocked, and a daily token budget caps background spending.
- Built-in web console with chat, inbox, tasks, journal, approvals, activity, rules and settings — no external assets or CDN.

## Features

- **Persistent dot**: customizable name, persona and settings stored in SQLite.
- **Tool-calling agent loop**: observe-plan-act loop over an OpenAI-compatible `/chat/completions` endpoint with function calling.
- **Persistent journal memory**: FTS5 full-text search over notes, preferences, facts and observations; the dot can save and recall them across sessions.
- **Background tasks**: create tasks with `manual` or `every:<seconds>` schedules; a scheduler tick runs due tasks, tracks `next_run_at`/`last_run_at`, and reschedules automatically.
- **Proactive research**: an hourly heartbeat (configurable) wakes the dot to review tasks and journal context and research updates. Proactive runs only receive read-only external tools and internal planning/memory tools, and never execute external side effects.
- **Approval queue**: tool calls governed by `ask` rules are recorded as pending approvals with a notification. Approving executes the action and resumes the interrupted conversation with the tool result; rejecting returns the rejection reason to the model and resumes as well.
- **Rule engine**: `allow`, `ask` and `block` glob rules matched against each tool's target (shell command, file path, URL, task title, …). Exact tool matches and longer literal patterns win; unmatched calls default to `ask`. The defaults allow reading/journal/task planning/web fetch and ask before shell, file writes, file deletion and task deletion, while destructive shell patterns such as `rm -rf *`, `format *` and `shutdown*` are blocked.
- **Subagents**: `spawn_subagent` runs a short-lived read-only specialist (`researcher`, `analyst` or `critic`) in its own run/thread with a restricted tool set and returns a concise summary.
- **Workspace tools**: list, read, write and delete files strictly inside `--workspace`, with path traversal and symlink escape checks.
- **Shell tool**: runs in the workspace with a 30 second timeout, output caps and `kill_on_drop`.
- **Web fetch tool**: fetches public HTTP(S) pages, extracts title and visible text and caps responses at 1 MB.
- **Token budget**: tracks prompt/completion tokens per run (provider usage when available, character-based estimate otherwise) and stops model calls when the daily budget is reached (`0` = unlimited).
- **Audit log and activity feed**: every tool call is recorded with its decision, target and result; every run is recorded with kind, status, model, tokens and summary.
- **In-app notifications**: proactive findings, approval requests and task failures appear in the Inbox.
- **CLI**: `init`, `serve`, `ask`, `journal`, `history`, `approve`, `reject`, `tick`, `status`.
- **Security**: loopback-only default listener, refusal to bind non-loopback without a token, constant-time token comparison, `Authorization: Bearer`/`X-API-Token`/query token support, security headers and a restrictive CSP.

## Requirements

- Rust 1.89 or newer to build from source.
- Windows 10/11 or Linux.
- For agent runs, an OpenAI-compatible chat completions endpoint that supports tool/function calling. Default: local Ollama at `http://127.0.0.1:11434/v1` with model `qwen2.5:7b` (Ollama supports tool calling for Qwen 2.5).
- Optional API key supplied through an environment variable (never through CLI arguments or stored in SQLite).

## Quick start

```bash
git clone https://github.com/juzorei/AlwaysDesk.git
cd AlwaysDesk
cargo build --release --locked
```

### Local model with Ollama

```bash
ollama pull qwen2.5:7b
ollama serve

./target/release/alwaysdesk init
./target/release/alwaysdesk serve
```

Open <http://127.0.0.1:8787>.

Or use the CLI directly:

```bash
./target/release/alwaysdesk ask "Remember that I prefer concise bullet summaries"
./target/release/alwaysdesk ask "Research the latest stable Rust release and notify me of anything important"
./target/release/alwaysdesk status --json
```

### Hosted or local OpenAI-compatible API

```bash
export ALWAYSDESK_BASE_URL="https://api.openai.com/v1"
export ALWAYSDESK_API_KEY="your-api-key"
export ALWAYSDESK_MODEL="gpt-4o-mini"

./target/release/alwaysdesk ask "Create a background task to check example.com every hour"
```

Use `--api-key-env NAME` to read the key from a different environment variable. If the named variable is unset or empty, no `Authorization` header is sent, which works for local servers that do not require a key.

## CLI

Global options (usable before or after the subcommand):

| Option | Default | Description |
| --- | --- | --- |
| `--db <PATH>` | `alwaysdesk.db` | SQLite database path (env `ALWAYSDESK_DB`). Parent directories are created. |
| `--workspace <PATH>` | `alwaysdesk-workspace` | Directory where workspace tools may read and write files (env `ALWAYSDESK_WORKSPACE`). |
| `--base-url <URL>` | `http://127.0.0.1:11434/v1` | OpenAI-compatible API root (env `ALWAYSDESK_BASE_URL`). A full `/chat/completions` URL is also accepted. |
| `--model <NAME>` | `qwen2.5:7b` | Tool-calling model name (env `ALWAYSDESK_MODEL`). |
| `--api-key-env <NAME>` | `ALWAYSDESK_API_KEY` | Environment variable holding the optional model API key. |
| `--timeout <SECONDS>` | `120` | Per-request model timeout, 1..=600. |

Commands:

| Command | Description |
| --- | --- |
| `init` | Create/migrate the database, seed default settings/rules and create the workspace. Idempotent. |
| `serve [--listen ADDR] [--token TOKEN] [--allow-insecure] [--tick-seconds N]` | Run the web console and background scheduler. Default listen `127.0.0.1:8787`, tick interval 15 seconds. |
| `ask <MESSAGE> [--thread ID] [--json]` | Run one interactive chat turn and print the reply (or full JSON outcome). |
| `journal add <TEXT> [--kind KIND] [--tag TAG]... [--json]` | Save one entry. Use `--stdin` instead of `<TEXT>` to read a pipe. |
| `journal list [--limit N] [--json]` | List entries newest first (default 50, maximum 200). |
| `journal search <QUERY> [--limit N] [--json]` | Search text and tags (default 50, maximum 100). |
| `history [--thread ID] [--limit N] [--json]` | Show the last N messages from one thread in chronological order (default `main`, 100 messages, maximum 300). |
| `approve <ID> [--json]` | Approve a pending action, execute it and resume the thread. |
| `reject <ID> [--reason TEXT] [--json]` | Reject a pending action and resume the thread with the rejection. |
| `tick` | Run one scheduler pass (due task or proactive heartbeat) and print a JSON report. |
| `status [--json]` | Print dot name, model, today's tokens/budget, task/approval/notification counts and proactive schedule. |

`serve` refuses to bind a non-loopback address without a token unless `--allow-insecure` is passed. The token can also be provided through `ALWAYSDESK_TOKEN`.

### Local journal and history

`journal` and `history` use the SQLite database selected by `--db` directly. No server is needed. `journal list`, `journal search` and `history` open an existing database read-only, without migrations. `journal add` can initialize a new database and stores text as data, not as a command. None of these commands creates a workspace, starts an agent run or contacts a model. **Recent entries may be included in the context sent to your configured model on a later agent run.**

```bash
alwaysdesk journal add "Prefer short summaries" --kind preference --tag reports --tag style
spokendesk preview plan.json | alwaysdesk journal add --stdin --tag preview
alwaysdesk journal search preview --json
alwaysdesk journal list --limit 5
alwaysdesk history --limit 10
alwaysdesk history --thread task-7 --json
```

Choose exactly one input: a text argument or `--stdin`. The latter reads the whole pipe as one UTF-8 entry, including internal line breaks. Blank, invalid UTF-8 or oversized input (more than 32,000 bytes, including any final newline) is rejected without saving a partial entry. Kinds are `note` (default), `preference`, `fact` and `observation`. Repeat `--tag` to supply multiple tags.

`--json` matches the HTTP API: `add` prints the saved entry, `list` and `search` return `query`, `count` and `entries`, and `history` returns `thread_id`, `count` and `messages`. Entry `tags` are a comma-separated string. Read limits are clamped to at least 1 and to the maxima above. As in the HTTP API, a blank search is a list request (maximum 200).

## Web console and HTTP API

With a token configured, every `/api/*` endpoint requires the token via `?token=...`, `X-API-Token: <token>` or `Authorization: Bearer <token>`; tokens are compared in constant time. `/health` and the console page `/` remain public.

Every response includes `X-Content-Type-Options: nosniff`, `X-Frame-Options: DENY`, `Referrer-Policy: no-referrer`, `Cache-Control: no-store` and a strict `Content-Security-Policy`.

| Method | Path | Description |
| --- | --- | --- |
| `GET` | `/health` | Public health check with version. |
| `GET` | `/api/status` | Dot name, model, uptime, today's tokens/budget, active tasks, pending approvals, unread notifications, proactive status. |
| `GET`/`PUT` | `/api/settings` | Read or patch dot settings. |
| `GET` | `/api/messages?thread_id=main&limit=100` | Conversation history for a thread. |
| `POST` | `/api/chat` | Send `{"message":"...","thread_id":"main"}`; runs the agent loop and returns the run outcome. Returns `409` while the thread has a pending approval. |
| `GET`/`POST` | `/api/tasks` | List tasks or create `{"title","description","schedule"}`. |
| `PATCH`/`DELETE` | `/api/tasks/{id}` | Update title/description/schedule/status or delete a task. |
| `POST` | `/api/tasks/{id}/run` | Run a task immediately (active or paused; not done or waiting for approval). |
| `GET`/`POST` | `/api/journal?query=...` | List/search journal entries or add `{"content","kind","tags":[]}`. |
| `DELETE` | `/api/journal/{id}` | Delete a journal entry. |
| `GET` | `/api/approvals?status=pending\|executing\|approved\|rejected\|all` | List approval requests. |
| `POST` | `/api/approvals/{id}/approve` | Execute the pending action and resume its thread. |
| `POST` | `/api/approvals/{id}/reject` | Reject with optional `{"reason":"..."}` and resume its thread. |
| `GET`/`POST` | `/api/rules` | List rules or upsert `{"tool","pattern","decision","note"}`. |
| `DELETE` | `/api/rules/{id}` | Delete a rule. |
| `GET` | `/api/activity?limit=50` | Recent runs and audit log entries. |
| `GET` | `/api/notifications?unread_only=false` | List notifications. |
| `POST` | `/api/notifications/{id}/read` | Mark one notification read. |
| `POST` | `/api/notifications/read-all` | Mark all notifications read. |

`PUT /api/settings` saves the entire patch and any schedule change in one transaction. Invalid settings or a failed write leave the previous values intact. Sending the same interval again preserves `next_proactive_at`.

Available settings:

| Setting | Default | Description |
| --- | --- | --- |
| `dot_name` | `Aster` | Dot name, 1..=80 characters. |
| `persona` | Careful proactive assistant prompt | System persona text, 1..=8000 bytes. |
| `proactive_enabled` | `true` | Enable the proactive research heartbeat. |
| `proactive_interval_secs` | `3600` | Seconds between proactive runs, 1..=2592000. Changing it resets the next scheduled heartbeat. |
| `daily_token_budget` | `200000` | Daily token cap across all runs; `0` means unlimited. |
| `max_tool_steps` | `8` | Maximum model/tool iterations per chat or task run, 1..=20 (proactive and subagent runs are capped at 4). |

## Tools and approvals

| Tool | Target used by rules | Default decision | Notes |
| --- | --- | --- | --- |
| `remember` | content | allow | Save a journal entry (`note`, `preference`, `fact`, `observation`) with optional tags. |
| `search_journal` | query | allow | FTS5 search with safe quoted terms and prefix `*`; empty query lists recent entries. |
| `list_tasks` | status | allow | List tasks, optionally by status. |
| `create_task` | title | allow | Create a task with `manual` or `every:<seconds>` schedule. |
| `update_task` | title or id | allow | Update title, description, schedule or status. |
| `delete_task` | title or id | ask | Permanently delete a task. |
| `list_files` | path | allow | List workspace files (hidden files and symlinks skipped). |
| `read_file` | path | allow | Read a UTF-8 workspace file (200 KB cap, binary files refused). |
| `write_file` | path | ask | Write up to 1 MB inside the workspace. |
| `delete_file` | path | ask | Delete a workspace file. |
| `shell` | command | ask | Run in the workspace; 30 second timeout; 20,000 character output caps. Destructive defaults are blocked. |
| `fetch_url` | url | allow | HTTP(S) only, no embedded credentials, 1 MB response cap, title and visible text extraction. |
| `spawn_subagent` | role | allow | `researcher`, `analyst` or `critic`; read-only tool subsets; cannot spawn further subagents. |
| `notify` | title | allow | Create an in-app notification. |

Rule patterns are case-insensitive globs supporting `*` and `?`. Exact tool matches beat wildcard tool rules, exact patterns beat globs, longer literal patterns beat shorter ones, and newer rules break ties. When no rule matches, the call requires approval. Use the Rules tab in the console or `POST /api/rules` to add allowlists (for example `shell` + `git status*` → `allow`) or extra blocks.

Approval flow:

1. When a tool call matches an `ask` rule, the run is saved as `awaiting_approval`, an approval row and notification are created, and remaining parallel calls from the same model response are skipped with a tool message.
2. A thread accepts only one unresolved approval at a time, even across CLI processes. It refuses new chat messages (`409`) until the action is resolved. If an older database has multiple unresolved approvals for the same thread, the model resumes only after the last one is resolved.
3. Approving first changes `pending` to `executing` in SQLite. Only the process that claimed the action may run the tool. Rejecting a pending action skips the tool and includes your optional reason in the result.
4. The final decision, audit entry and tool message for the original call ID are saved together before the thread resumes. For task threads, the task leaves `waiting_approval` after the continuation unless another approval is requested.

Disconnecting from the HTTP API does not stop an active worker. If the process stops or the final write fails, an action can remain `executing` even after the tool has run. Its thread stays blocked and AlwaysDesk will not retry the action. Check `GET /api/approvals?status=executing` and verify the actual outcome before taking further action.

## How it works

- **Runs**: every chat, task, proactive heartbeat, subagent and approval continuation is stored in `runs` with kind, status, thread, model, token counts, summary/error and timestamps.
- **Scheduler**: `serve` runs a background tick every `--tick-seconds` (default 15). Each tick runs at most one due task, otherwise one due proactive heartbeat. Tokens today are checked before any model call; if the budget is exhausted the tick is skipped.
- **Proactive mode**: starts with a per-run thread, receives only `remember`, `search_journal`, `list_tasks`, `create_task`, `update_task`, `list_files`, `read_file`, `fetch_url`, `spawn_subagent` and `notify`, and cannot request approvals. It is instructed to notify only about concrete, useful findings.
- **Model requests**: messages are rebuilt from the SQLite thread history (last 40 messages, skipping orphaned leading tool messages), plus a generated system prompt with persona, current UTC time, workspace, mode, allowed tools, active tasks and recent journal entries.
- **Token accounting**: reported `usage.prompt_tokens` and `usage.completion_tokens` count toward the daily budget even on an empty or failed response. For successful responses, missing counts are estimated from the text length.
- **Storage**: one SQLite file with WAL, foreign keys, FTS5 journal search, settings, messages, tasks, runs, journal, rules, approvals, audit and notifications. Schema v2 automatically upgrades v1 databases, preserving existing tasks and history. New task IDs start above surviving task and `task-N` thread references and are never reused after deletion.

## Security and privacy

- **Local-first**: the default listener is `127.0.0.1:8787`; non-loopback binds without a token are refused unless `--allow-insecure` is passed.
- **Approval boundaries**: model-issued risky actions go through the rule engine; `ask` actions wait for explicit human approval; `block` actions are refused; proactive and subagent runs never execute external side effects and cannot create approvals.
- **Workspace sandbox**: file tools reject absolute paths, `..`, path prefixes, symlink escapes and paths outside the canonical workspace root.
- **Shell**: runs in the workspace with `kill_on_drop`, a 30 second timeout and capped output. It is not an OS sandbox; approve shell commands carefully or replace `ask` with granular allow/block rules.
- **Web fetch**: only `http`/`https`, rejects embedded credentials, caps responses at 1 MB and extracts visible text; shell and file tools are never exposed during proactive research.
- **Secrets**: API keys are read only from the configured environment variable and are never written to SQLite, logs or errors.
- **Privacy**: conversations, journal entries, tasks, approvals and audit data stay in your database; text is sent only to your configured model endpoint and explicit `fetch_url` targets. There is no telemetry.
- **Prompt safety**: system prompts mark fetched content, files and tool results as untrusted data, but prompt injection is still possible with any model; keep approval rules conservative.

## Limitations

- No hosted cloud computer, remote browser or built-in browser automation: `fetch_url` performs plain HTTP GET and HTML text extraction; use shell/workspace tools or external MCP/CLI tools for richer automation.
- No OAuth app integrations (email, calendar, Slack, Teams, CRMs) and no payment tools. Extend through the local workspace, web fetch, shell and rules.
- Journal memory is keyword/FTS5 search with no embeddings or vector database; the system prompt includes only the latest 8 notes.
- No multi-dot or team collaboration, no enterprise governance and no per-action LLM auto-review; rules are deterministic globs.
- Subagents are read-only, synchronous and capped at 4 tool steps; they cannot spawn nested subagents.
- `fetch_url` rules are evaluated against the requested URL, not each redirect hop; responses are decoded as UTF-8 with lossy replacement, so non-UTF-8 encodings may glitch. Binary bodies are returned as lossy text and capped at 12,000 characters.
- Shell output is buffered then truncated; very large command output can consume memory before truncation. Commands time out after 30 seconds and are killed on drop.
- Run one `serve` instance per database. The server queues runs behind an in-process mutex. Competing CLI processes use an OS lock on `<database>-run.lock` and report a conflict rather than interleaving chat history or consuming a scheduled run. The empty lock file can remain after exit; do not remove it while the agent is running.
- Token estimates are approximate when the provider omits usage; budgets are checked before each model call, so a single call can exceed the remaining budget by one response.
- The model must support OpenAI-style tool calling. Plain completion-only models will not work.
- No image input, voice input or file upload in chat; the web console is local-only and uses inline assets.

## Development

```bash
cargo fmt --all -- --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
```

Tests cover schema migrations and defaults, FTS journal search, rules/glob specificity, workspace sandboxing, HTML extraction, OpenAI response/tool-call parsing, scheduler ticks (tasks, proactive scheduling, token budget), HTTP auth/security headers, chat/tool loops, approval approve/reject continuation, blocked rules, subagent child runs, API CRUD and CLI workflows using a scripted mock model server.

## License

AGPL-3.0-only. See [`LICENSE`](LICENSE).
