# Changelog

All notable changes to AlwaysDesk are documented in this file.
The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [1.0.0] - 2026-12-23

### Added
- Local-first always-on personal AI agent with a persistent dot name and persona stored in SQLite.
- OpenAI-compatible chat completions client with function/tool calling and token usage tracking.
- Agent loop with 14 tools: journal memory (`remember`, `search_journal`), tasks (`list/create/update/delete_task`), workspace files (`list/read/write/delete_file`), `shell`, `fetch_url`, `spawn_subagent` and `notify`.
- SQLite schema with settings, conversation messages, background tasks, runs, journal with FTS5, rules, approvals, audit log and notifications.
- Background scheduler tick that runs due tasks and proactive research heartbeats with a daily token budget.
- Proactive research mode restricted to read-only external tools and internal planning/memory tools; no approvals or external side effects.
- Read-only specialist subagents (`researcher`, `analyst`, `critic`) recorded as child runs.
- Approval rule engine with case-insensitive glob matching, specificity ordering and default allow/ask/block rules including blocked destructive shell commands.
- Approval queue: approving/rejecting executes or rejects the tool call, appends the result to the thread and resumes the conversation.
- Local web console with Chat, Inbox, Tasks, Journal, Approvals, Activity, Rules and Settings tabs, inline assets only.
- HTTP API for status, settings, messages, chat, tasks (including run-now), journal, approvals, rules, activity and notifications.
- CLI commands: `init`, `serve`, `ask`, `approve`, `reject`, `tick`, `status`.
- Security hardening: loopback-only default listener, refusal of non-loopback binds without a token, constant-time token comparison, Bearer/X-API-Token/query auth, security headers and CSP, workspace path traversal/symlink checks, shell timeout and `kill_on_drop`.
- CI workflow for Linux and Windows; release workflow building tagged Linux/Windows archives with SHA-256 checksums.
- Unit, HTTP API and CLI integration test suites using a scripted mock model server.

### Changed
- Bumped version to 1.0.0.

## [0.1.0] - 2026-12-23

### Added
- Initial project scaffold.
