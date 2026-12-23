//! Built-in single-page web console. No external assets or CDNs are used;
//! all dynamic content is rendered with DOM APIs and `textContent`.

pub const INDEX_HTML: &str = r##"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>AlwaysDesk</title>
<style>
  :root {
    color-scheme: dark;
    --bg: #0b1020;
    --panel: #111827;
    --panel-2: #0f172a;
    --border: #24324b;
    --text: #e6edf8;
    --muted: #93a4c3;
    --accent: #f59e0b;
    --accent-2: #38bdf8;
    --ok: #34d399;
    --warn: #fbbf24;
    --bad: #f87171;
  }
  * { box-sizing: border-box; }
  body { margin: 0; background: var(--bg); color: var(--text); font: 14px/1.45 system-ui, -apple-system, Segoe UI, sans-serif; }
  button, input, textarea, select { font: inherit; color: inherit; }
  button { background: #1f2937; border: 1px solid #334155; border-radius: 8px; padding: 7px 12px; cursor: pointer; }
  button:hover { background: #273449; }
  button.primary { background: #b45309; border-color: #d97706; color: #fff7ed; }
  button.primary:hover { background: #d97706; }
  button.danger { border-color: #7f1d1d; color: #fecaca; background: #2b1414; }
  button:disabled { opacity: .55; cursor: not-allowed; }
  input, textarea, select { background: var(--panel-2); border: 1px solid var(--border); border-radius: 8px; padding: 8px 10px; width: 100%; }
  textarea { resize: vertical; min-height: 72px; }
  label { display: flex; flex-direction: column; gap: 4px; color: var(--muted); font-size: 12px; }
  header { position: sticky; top: 0; z-index: 10; background: #0d1427ee; backdrop-filter: blur(8px); border-bottom: 1px solid var(--border); padding: 12px 18px; display: flex; gap: 14px; align-items: center; justify-content: space-between; flex-wrap: wrap; }
  .brand { display: flex; align-items: baseline; gap: 10px; }
  .brand strong { font-size: 18px; letter-spacing: .2px; }
  .brand span { color: var(--accent); font-weight: 600; }
  .pills { display: flex; gap: 8px; flex-wrap: wrap; align-items: center; }
  .pill { background: #172033; border: 1px solid var(--border); border-radius: 999px; padding: 4px 10px; font-size: 12px; color: var(--muted); }
  .pill b { color: var(--text); font-weight: 600; }
  nav { display: flex; gap: 6px; padding: 10px 18px 0; flex-wrap: wrap; }
  nav button { border-bottom-left-radius: 0; border-bottom-right-radius: 0; border-bottom: none; background: transparent; color: var(--muted); }
  nav button.active { background: var(--panel); color: var(--text); border-color: var(--border); }
  main { padding: 16px 18px 40px; max-width: 1200px; margin: 0 auto; }
  section.tab { display: none; }
  section.tab.active { display: block; }
  .panel { background: var(--panel); border: 1px solid var(--border); border-radius: 12px; padding: 14px; margin-bottom: 14px; }
  .row { display: flex; gap: 10px; align-items: center; flex-wrap: wrap; }
  .grid { display: grid; gap: 10px; grid-template-columns: repeat(auto-fit, minmax(210px, 1fr)); }
  .muted { color: var(--muted); }
  .small { font-size: 12px; }
  .mono { font-family: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; font-size: 12px; }
  .messages { display: flex; flex-direction: column; gap: 10px; max-height: 520px; overflow: auto; padding: 4px; }
  .msg { padding: 10px 12px; border-radius: 10px; border: 1px solid var(--border); white-space: pre-wrap; overflow-wrap: anywhere; }
  .msg.user { background: #15233d; border-color: #2c4873; margin-left: 12%; }
  .msg.assistant { background: #1a1f2e; margin-right: 6%; }
  .msg.tool { background: #101827; color: var(--muted); font-size: 12px; border-style: dashed; max-height: 180px; overflow: auto; }
  .msg.pending { border-color: var(--warn); }
  .msg .role { display: block; font-size: 11px; text-transform: uppercase; letter-spacing: .08em; color: var(--muted); margin-bottom: 4px; }
  .item { border: 1px solid var(--border); border-radius: 10px; padding: 10px 12px; background: var(--panel-2); display: flex; gap: 10px; justify-content: space-between; align-items: flex-start; }
  .item + .item { margin-top: 8px; }
  .item .content { min-width: 0; flex: 1; overflow-wrap: anywhere; white-space: pre-wrap; }
  .item .actions { display: flex; gap: 6px; flex-wrap: wrap; justify-content: flex-end; }
  .tag { display: inline-block; background: #172033; border: 1px solid var(--border); border-radius: 999px; padding: 1px 8px; font-size: 11px; color: var(--muted); margin-right: 4px; }
  .status-ok { color: var(--ok); } .status-warn { color: var(--warn); } .status-bad { color: var(--bad); }
  pre { margin: 6px 0 0; padding: 8px; background: #0a0f1c; border: 1px solid var(--border); border-radius: 8px; overflow: auto; max-height: 200px; }
  table { width: 100%; border-collapse: collapse; }
  th, td { text-align: left; padding: 7px 8px; border-bottom: 1px solid var(--border); vertical-align: top; font-size: 13px; }
  th { color: var(--muted); font-weight: 600; font-size: 12px; }
  .empty { color: var(--muted); padding: 10px 2px; }
  #toast { position: fixed; right: 16px; bottom: 16px; background: #1f2937; border: 1px solid var(--border); border-radius: 10px; padding: 10px 14px; display: none; max-width: 380px; z-index: 20; }
  @media (max-width: 720px) {
    main { padding: 12px; }
    .msg.user { margin-left: 0; }
    .msg.assistant { margin-right: 0; }
  }
</style>
</head>
<body>
<header>
  <div class="brand"><strong>AlwaysDesk</strong><span id="dot-name">…</span></div>
  <div class="pills">
    <span class="pill">Tokens today <b id="pill-tokens">0</b></span>
    <span class="pill">Tasks <b id="pill-tasks">0</b></span>
    <span class="pill">Approvals <b id="pill-approvals">0</b></span>
    <span class="pill">Inbox <b id="pill-inbox">0</b></span>
    <span class="pill" id="pill-model">—</span>
  </div>
</header>
<nav id="tabs" aria-label="Sections">
  <button type="button" data-tab="chat" class="active">Chat</button>
  <button type="button" data-tab="inbox">Inbox</button>
  <button type="button" data-tab="tasks">Tasks</button>
  <button type="button" data-tab="journal">Journal</button>
  <button type="button" data-tab="approvals">Approvals</button>
  <button type="button" data-tab="activity">Activity</button>
  <button type="button" data-tab="rules">Rules</button>
  <button type="button" data-tab="settings">Settings</button>
</nav>
<main>
  <section id="tab-chat" class="tab active">
    <div class="panel">
      <div class="row" style="justify-content: space-between; margin-bottom: 8px;">
        <strong>Conversation</strong>
        <div class="row">
          <input id="thread-id" value="main" aria-label="Thread id" style="width: 140px;">
          <button id="refresh-chat" type="button">Refresh</button>
        </div>
      </div>
      <div id="messages" class="messages" aria-live="polite"></div>
    </div>
    <form id="chat-form" class="panel">
      <label for="chat-input">Message the dot</label>
      <textarea id="chat-input" placeholder="Ask the dot to do something, research a topic, or remember a preference…" required></textarea>
      <div class="row" style="margin-top: 8px; justify-content: space-between;">
        <span id="chat-status" class="muted small">Ready</span>
        <button id="chat-send" class="primary" type="submit">Send</button>
      </div>
    </form>
  </section>

  <section id="tab-inbox" class="tab">
    <div class="panel">
      <div class="row" style="justify-content: space-between; margin-bottom: 8px;">
        <strong>Notifications</strong>
        <div class="row">
          <button id="inbox-refresh" type="button">Refresh</button>
          <button id="inbox-read-all" type="button">Mark all read</button>
        </div>
      </div>
      <div id="inbox-list"></div>
    </div>
  </section>

  <section id="tab-tasks" class="tab">
    <div class="panel">
      <strong>New task</strong>
      <form id="task-form" style="margin-top: 10px;">
        <div class="grid">
          <label>Title <input id="task-title" required maxlength="200"></label>
          <label>Schedule <input id="task-schedule" value="manual" placeholder="manual or every:3600"></label>
        </div>
        <label style="margin-top: 8px;">Description <textarea id="task-description" placeholder="What should the dot do on each run?"></textarea></label>
        <div class="row" style="margin-top: 8px; justify-content: flex-end;"><button class="primary" type="submit">Create task</button></div>
      </form>
    </div>
    <div class="panel">
      <div class="row" style="justify-content: space-between; margin-bottom: 8px;">
        <strong>Background tasks</strong>
        <button id="tasks-refresh" type="button">Refresh</button>
      </div>
      <div id="tasks-list"></div>
    </div>
  </section>

  <section id="tab-journal" class="tab">
    <div class="panel">
      <strong>Add journal note</strong>
      <form id="journal-form" style="margin-top: 10px;">
        <div class="grid">
          <label>Kind
            <select id="journal-kind">
              <option value="note">note</option>
              <option value="preference">preference</option>
              <option value="fact">fact</option>
              <option value="observation">observation</option>
            </select>
          </label>
          <label>Tags (comma separated) <input id="journal-tags" placeholder="style, projects"></label>
        </div>
        <label style="margin-top: 8px;">Content <textarea id="journal-content" required></textarea></label>
        <div class="row" style="margin-top: 8px; justify-content: flex-end;"><button class="primary" type="submit">Save note</button></div>
      </form>
    </div>
    <div class="panel">
      <div class="row" style="margin-bottom: 8px;">
        <input id="journal-search" placeholder="Search journal…" aria-label="Search journal">
        <button id="journal-search-btn" type="button">Search</button>
        <button id="journal-refresh" type="button">Recent</button>
      </div>
      <div id="journal-list"></div>
    </div>
  </section>

  <section id="tab-approvals" class="tab">
    <div class="panel">
      <div class="row" style="justify-content: space-between; margin-bottom: 8px;">
        <strong>Action approvals</strong>
        <button id="approvals-refresh" type="button">Refresh</button>
      </div>
      <p class="muted small">Tool calls marked <span class="tag">ask</span> wait here until you approve or reject them. Approving executes the action immediately and resumes the dot.</p>
      <div id="approvals-list"></div>
    </div>
  </section>

  <section id="tab-activity" class="tab">
    <div class="panel">
      <div class="row" style="justify-content: space-between; margin-bottom: 8px;">
        <strong>Runs</strong>
        <button id="activity-refresh" type="button">Refresh</button>
      </div>
      <div id="runs-list"></div>
    </div>
    <div class="panel">
      <strong>Audit log</strong>
      <div id="audit-list" style="margin-top: 8px;"></div>
    </div>
  </section>

  <section id="tab-rules" class="tab">
    <div class="panel">
      <strong>Add or update rule</strong>
      <form id="rule-form" style="margin-top: 10px;">
        <div class="grid">
          <label>Tool (or *) <input id="rule-tool" required placeholder="shell"></label>
          <label>Pattern (glob; or *) <input id="rule-pattern" required placeholder="git *"></label>
          <label>Decision
            <select id="rule-decision">
              <option value="allow">allow</option>
              <option value="ask">ask</option>
              <option value="block">block</option>
            </select>
          </label>
          <label>Note <input id="rule-note" placeholder="Why this rule exists"></label>
        </div>
        <div class="row" style="margin-top: 8px; justify-content: flex-end;"><button class="primary" type="submit">Save rule</button></div>
      </form>
    </div>
    <div class="panel">
      <div class="row" style="justify-content: space-between; margin-bottom: 8px;">
        <strong>Rules</strong>
        <button id="rules-refresh" type="button">Refresh</button>
      </div>
      <div id="rules-list"></div>
    </div>
  </section>

  <section id="tab-settings" class="tab">
    <form id="settings-form" class="panel">
      <strong>Dot settings</strong>
      <div class="grid" style="margin-top: 10px;">
        <label>Dot name <input id="set-dot-name" required maxlength="80"></label>
        <label>Proactive interval (seconds) <input id="set-interval" type="number" min="1" max="2592000" required></label>
        <label>Daily token budget (0 = unlimited) <input id="set-budget" type="number" min="0" max="100000000" required></label>
        <label>Max tool steps per run (1–20) <input id="set-steps" type="number" min="1" max="20" required></label>
      </div>
      <label style="margin-top: 8px;">Persona <textarea id="set-persona" required></textarea></label>
      <label style="margin-top: 8px; flex-direction: row; align-items: center; gap: 8px; color: var(--text);">
        <input id="set-proactive" type="checkbox" style="width: auto;"> Enable proactive background research
      </label>
      <div class="row" style="margin-top: 10px; justify-content: space-between;">
        <span id="settings-status" class="muted small"></span>
        <button class="primary" type="submit">Save settings</button>
      </div>
    </form>
  </section>
</main>
<div id="toast" role="status"></div>
<script>
const params = new URLSearchParams(location.search);
const apiToken = params.get('token') || '';
const $ = (id) => document.getElementById(id);
let currentTab = 'chat';
let refreshTimer = null;

function toast(text) {
  const el = $('toast');
  el.textContent = text;
  el.style.display = 'block';
  clearTimeout(el._timer);
  el._timer = setTimeout(() => { el.style.display = 'none'; }, 3500);
}

async function api(path, options = {}) {
  const headers = Object.assign({}, options.headers || {});
  if (apiToken) headers['X-API-Token'] = apiToken;
  if (options.body && !headers['Content-Type']) headers['Content-Type'] = 'application/json';
  const response = await fetch(path, Object.assign({}, options, { headers }));
  let data = null;
  try { data = await response.json(); } catch (_) {}
  if (!response.ok) {
    const message = data && data.error ? data.error : ('HTTP ' + response.status);
    throw new Error(message);
  }
  return data;
}

function fmtTime(sec) {
  if (!sec) return '—';
  try { return new Date(sec * 1000).toLocaleString(); } catch (_) { return String(sec); }
}

function el(tag, className, text) {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text !== undefined && text !== null) node.textContent = text;
  return node;
}

function button(label, className, onClick) {
  const b = el('button', className || '', label);
  b.type = 'button';
  b.addEventListener('click', onClick);
  return b;
}

function empty(text) { return el('div', 'empty', text); }

function setTab(name) {
  currentTab = name;
  document.querySelectorAll('#tabs button').forEach((b) => b.classList.toggle('active', b.dataset.tab === name));
  document.querySelectorAll('section.tab').forEach((s) => s.classList.toggle('active', s.id === 'tab-' + name));
  refreshTab();
}

document.querySelectorAll('#tabs button').forEach((b) => b.addEventListener('click', () => setTab(b.dataset.tab)));

async function loadStatus() {
  try {
    const s = await api('/api/status');
    $('dot-name').textContent = s.dot_name || '';
    $('pill-tokens').textContent = s.tokens_today + (s.daily_token_budget > 0 ? ' / ' + s.daily_token_budget : '');
    $('pill-tasks').textContent = s.active_tasks;
    $('pill-approvals').textContent = s.pending_approvals;
    $('pill-inbox').textContent = s.unread_notifications;
    $('pill-model').textContent = s.model || '';
  } catch (err) {
    $('pill-model').textContent = 'offline: ' + err.message;
  }
}

async function loadMessages() {
  const thread = $('thread-id').value.trim() || 'main';
  const box = $('messages');
  try {
    const data = await api('/api/messages?thread_id=' + encodeURIComponent(thread) + '&limit=100');
    box.textContent = '';
    if (!data.messages.length) { box.appendChild(empty('No messages yet. Say hello to your dot.')); return; }
    for (const m of data.messages) {
      const node = el('div', 'msg ' + m.role, null);
      node.appendChild(el('span', 'role', m.role === 'tool' ? 'tool result' : m.role));
      let text = m.content || '';
      if (m.tool_calls && m.tool_calls.length) {
        const names = m.tool_calls.map((c) => c.function ? c.function.name : (c.name || 'tool')).join(', ');
        text += (text ? '\n' : '') + 'Calls: ' + names + '\n' + JSON.stringify(m.tool_calls, null, 2);
      }
      if (m.role === 'tool' && text.length > 1800) text = text.slice(0, 1800) + '…';
      node.appendChild(document.createTextNode(text));
      box.appendChild(node);
    }
    box.scrollTop = box.scrollHeight;
  } catch (err) {
    box.textContent = '';
    box.appendChild(empty('Could not load messages: ' + err.message));
  }
}

$('chat-form').addEventListener('submit', async (event) => {
  event.preventDefault();
  const input = $('chat-input');
  const message = input.value.trim();
  if (!message) return;
  const thread = $('thread-id').value.trim() || 'main';
  $('chat-send').disabled = true;
  $('chat-status').textContent = 'Thinking…';
  try {
    const outcome = await api('/api/chat', { method: 'POST', body: JSON.stringify({ message, thread_id: thread }) });
    input.value = '';
    $('chat-status').textContent = outcome.status === 'completed' ? 'Done' : (outcome.status === 'awaiting_approval' ? 'Waiting for approval' : 'Finished with an error');
    if (outcome.status === 'awaiting_approval') toast(outcome.reply || 'Approval required');
    await Promise.all([loadMessages(), loadStatus()]);
    if (outcome.status === 'awaiting_approval') refreshTab();
  } catch (err) {
    $('chat-status').textContent = 'Error: ' + err.message;
    toast(err.message);
  } finally {
    $('chat-send').disabled = false;
  }
});
$('refresh-chat').addEventListener('click', loadMessages);
$('thread-id').addEventListener('change', loadMessages);

async function loadInbox() {
  const box = $('inbox-list');
  try {
    const data = await api('/api/notifications?limit=100');
    box.textContent = '';
    if (!data.notifications.length) { box.appendChild(empty('Inbox is empty. Proactive findings and approval requests appear here.')); return; }
    for (const n of data.notifications) {
      const item = el('div', 'item');
      const content = el('div', 'content');
      content.appendChild(el('div', '', n.title));
      if (n.body) content.appendChild(el('div', 'muted small', n.body));
      content.appendChild(el('div', 'small muted', n.kind + ' · ' + fmtTime(n.created_at) + (n.read ? ' · read' : '')));
      const actions = el('div', 'actions');
      if (!n.read) actions.appendChild(button('Mark read', '', async () => { await api('/api/notifications/' + n.id + '/read', { method: 'POST' }); await Promise.all([loadInbox(), loadStatus()]); }));
      item.appendChild(content); item.appendChild(actions); box.appendChild(item);
    }
  } catch (err) { box.textContent = ''; box.appendChild(empty('Could not load inbox: ' + err.message)); }
}
$('inbox-refresh').addEventListener('click', loadInbox);
$('inbox-read-all').addEventListener('click', async () => { try { await api('/api/notifications/read-all', { method: 'POST' }); await Promise.all([loadInbox(), loadStatus()]); } catch (err) { toast(err.message); } });

async function loadTasks() {
  const box = $('tasks-list');
  try {
    const data = await api('/api/tasks');
    box.textContent = '';
    if (!data.tasks.length) { box.appendChild(empty('No tasks yet. Create one above or ask the dot to create a background task.')); return; }
    for (const t of data.tasks) {
      const item = el('div', 'item');
      const content = el('div', 'content');
      const title = el('div', '', '#' + t.id + ' · ' + t.title + ' ');
      title.appendChild(el('span', 'tag', t.status));
      title.appendChild(el('span', 'tag', t.schedule));
      content.appendChild(title);
      if (t.description) content.appendChild(el('div', 'muted small', t.description));
      content.appendChild(el('div', 'small muted', 'Next run: ' + fmtTime(t.next_run_at) + ' · Last run: ' + fmtTime(t.last_run_at)));
      const actions = el('div', 'actions');
      if (t.status === 'active') actions.appendChild(button('Pause', '', async () => { await api('/api/tasks/' + t.id, { method: 'PATCH', body: JSON.stringify({ status: 'paused' }) }); loadTasks(); }));
      if (t.status === 'active' || t.status === 'paused') actions.appendChild(button('Run now', '', async () => { try { await api('/api/tasks/' + t.id + '/run', { method: 'POST' }); toast('Task run finished'); } catch (err) { toast(err.message); } await Promise.all([loadTasks(), loadStatus()]); }));
      if (t.status === 'paused' || t.status === 'waiting_approval') actions.appendChild(button('Resume', '', async () => { await api('/api/tasks/' + t.id, { method: 'PATCH', body: JSON.stringify({ status: 'active' }) }); loadTasks(); }));
      actions.appendChild(button('Delete', 'danger', async () => { if (!confirm('Delete task #' + t.id + '?')) return; await api('/api/tasks/' + t.id, { method: 'DELETE' }); loadTasks(); }));
      item.appendChild(content); item.appendChild(actions); box.appendChild(item);
    }
  } catch (err) { box.textContent = ''; box.appendChild(empty('Could not load tasks: ' + err.message)); }
}
$('task-form').addEventListener('submit', async (event) => {
  event.preventDefault();
  try {
    await api('/api/tasks', { method: 'POST', body: JSON.stringify({ title: $('task-title').value, description: $('task-description').value, schedule: $('task-schedule').value || 'manual' }) });
    $('task-title').value = ''; $('task-description').value = ''; $('task-schedule').value = 'manual';
    await Promise.all([loadTasks(), loadStatus()]);
  } catch (err) { toast(err.message); }
});
$('tasks-refresh').addEventListener('click', loadTasks);

async function loadJournal(query) {
  const box = $('journal-list');
  try {
    const url = '/api/journal' + (query ? '?query=' + encodeURIComponent(query) : '');
    const data = await api(url);
    box.textContent = '';
    if (!data.entries.length) { box.appendChild(empty(query ? 'No matching journal entries.' : 'Journal is empty.')); return; }
    for (const j of data.entries) {
      const item = el('div', 'item');
      const content = el('div', 'content');
      const meta = el('div', 'small muted', '#' + j.id + ' · ' + j.kind + ' · ' + fmtTime(j.created_at) + (j.tags ? ' · ' + j.tags : ''));
      content.appendChild(meta);
      content.appendChild(el('div', '', j.content));
      const actions = el('div', 'actions');
      actions.appendChild(button('Delete', 'danger', async () => { if (!confirm('Delete journal entry #' + j.id + '?')) return; await api('/api/journal/' + j.id, { method: 'DELETE' }); loadJournal(query); }));
      item.appendChild(content); item.appendChild(actions); box.appendChild(item);
    }
  } catch (err) { box.textContent = ''; box.appendChild(empty('Could not load journal: ' + err.message)); }
}
$('journal-form').addEventListener('submit', async (event) => {
  event.preventDefault();
  const tags = $('journal-tags').value.split(',').map((t) => t.trim()).filter(Boolean);
  try {
    await api('/api/journal', { method: 'POST', body: JSON.stringify({ content: $('journal-content').value, kind: $('journal-kind').value, tags }) });
    $('journal-content').value = ''; $('journal-tags').value = '';
    await loadJournal();
  } catch (err) { toast(err.message); }
});
$('journal-search-btn').addEventListener('click', () => loadJournal($('journal-search').value.trim()));
$('journal-refresh').addEventListener('click', () => { $('journal-search').value = ''; loadJournal(); });
$('journal-search').addEventListener('keydown', (e) => { if (e.key === 'Enter') { e.preventDefault(); loadJournal($('journal-search').value.trim()); } });

async function loadApprovals() {
  const box = $('approvals-list');
  try {
    const data = await api('/api/approvals?status=all');
    box.textContent = '';
    if (!data.approvals.length) { box.appendChild(empty('No approval requests.')); return; }
    for (const a of data.approvals) {
      const item = el('div', 'item');
      const content = el('div', 'content');
      const title = el('div', '', '#' + a.id + ' · ' + a.tool_name + ' ');
      title.appendChild(el('span', 'tag', a.status));
      content.appendChild(title);
      content.appendChild(el('div', 'small muted', 'Target: ' + (a.target || '—') + ' · ' + fmtTime(a.created_at) + ' · thread ' + a.thread_id));
      const pre = el('pre', 'mono', JSON.stringify(a.args, null, 2));
      content.appendChild(pre);
      if (a.result) content.appendChild(el('div', 'small muted', 'Result: ' + a.result.slice(0, 500)));
      const actions = el('div', 'actions');
      if (a.status === 'pending') {
        actions.appendChild(button('Approve', 'primary', async () => {
          actions.querySelectorAll('button').forEach((b) => b.disabled = true);
          try {
            const out = await api('/api/approvals/' + a.id + '/approve', { method: 'POST' });
            toast(out.status === 'completed' ? 'Approved and finished' : 'Approved: ' + out.status);
          } catch (err) { toast(err.message); }
          await Promise.all([loadApprovals(), loadMessages(), loadStatus()]);
        }));
        actions.appendChild(button('Reject', 'danger', async () => {
          const reason = prompt('Optional reason for rejecting this action:') || '';
          actions.querySelectorAll('button').forEach((b) => b.disabled = true);
          try {
            const out = await api('/api/approvals/' + a.id + '/reject', { method: 'POST', body: JSON.stringify({ reason }) });
            toast(out.status === 'completed' ? 'Rejected and finished' : 'Rejected: ' + out.status);
          } catch (err) { toast(err.message); }
          await Promise.all([loadApprovals(), loadMessages(), loadStatus()]);
        }));
      }
      item.appendChild(content); item.appendChild(actions); box.appendChild(item);
    }
  } catch (err) { box.textContent = ''; box.appendChild(empty('Could not load approvals: ' + err.message)); }
}
$('approvals-refresh').addEventListener('click', loadApprovals);

async function loadActivity() {
  try {
    const data = await api('/api/activity?limit=60');
    const runsBox = $('runs-list');
    runsBox.textContent = '';
    if (!data.runs.length) runsBox.appendChild(empty('No runs yet.'));
    for (const r of data.runs) {
      const item = el('div', 'item');
      const content = el('div', 'content');
      const title = el('div', '', '#' + r.id + ' · ' + r.kind + ' ');
      title.appendChild(el('span', 'tag ' + (r.status === 'completed' ? 'status-ok' : (r.status === 'error' ? 'status-bad' : 'status-warn')), r.status));
      title.appendChild(el('span', 'tag', 'in ' + r.tokens_in + ' / out ' + r.tokens_out));
      content.appendChild(title);
      content.appendChild(el('div', 'small muted', fmtTime(r.started_at) + (r.finished_at ? ' → ' + fmtTime(r.finished_at) : '') + ' · ' + (r.model || '')));
      if (r.summary) content.appendChild(el('div', '', r.summary));
      if (r.error) content.appendChild(el('div', 'status-bad small', r.error));
      item.appendChild(content); runsBox.appendChild(item);
    }
    const auditBox = $('audit-list');
    auditBox.textContent = '';
    if (!data.audit.length) auditBox.appendChild(empty('No tool calls yet.'));
    for (const a of data.audit.slice(0, 60)) {
      const item = el('div', 'item');
      const content = el('div', 'content');
      const title = el('div', '', a.tool + ' ');
      title.appendChild(el('span', 'tag', a.decision));
      title.appendChild(el('span', 'small muted', fmtTime(a.created_at) + (a.target ? ' · ' + a.target.slice(0, 140) : '')));
      content.appendChild(title);
      if (a.result) content.appendChild(el('div', 'small muted', a.result.slice(0, 300)));
      item.appendChild(content); auditBox.appendChild(item);
    }
  } catch (err) { $('runs-list').textContent = ''; $('runs-list').appendChild(empty('Could not load activity: ' + err.message)); }
}
$('activity-refresh').addEventListener('click', loadActivity);

async function loadRules() {
  const box = $('rules-list');
  try {
    const data = await api('/api/rules');
    box.textContent = '';
    for (const r of data.rules) {
      const item = el('div', 'item');
      const content = el('div', 'content');
      const title = el('div', 'mono', r.tool + '  ' + r.pattern + '  ');
      title.appendChild(el('span', 'tag', r.decision));
      content.appendChild(title);
      if (r.note) content.appendChild(el('div', 'small muted', r.note));
      const actions = el('div', 'actions');
      actions.appendChild(button('Delete', 'danger', async () => { await api('/api/rules/' + r.id, { method: 'DELETE' }); loadRules(); }));
      item.appendChild(content); item.appendChild(actions); box.appendChild(item);
    }
  } catch (err) { box.textContent = ''; box.appendChild(empty('Could not load rules: ' + err.message)); }
}
$('rule-form').addEventListener('submit', async (event) => {
  event.preventDefault();
  try {
    await api('/api/rules', { method: 'POST', body: JSON.stringify({ tool: $('rule-tool').value, pattern: $('rule-pattern').value, decision: $('rule-decision').value, note: $('rule-note').value }) });
    $('rule-tool').value = ''; $('rule-pattern').value = ''; $('rule-note').value = '';
    await loadRules();
  } catch (err) { toast(err.message); }
});
$('rules-refresh').addEventListener('click', loadRules);

async function loadSettings() {
  try {
    const s = await api('/api/settings');
    const v = s.settings;
    $('set-dot-name').value = v.dot_name;
    $('set-persona').value = v.persona;
    $('set-interval').value = v.proactive_interval_secs;
    $('set-budget').value = v.daily_token_budget;
    $('set-steps').value = v.max_tool_steps;
    $('set-proactive').checked = !!v.proactive_enabled;
    $('settings-status').textContent = 'Proactive next run: ' + fmtTime(s.next_proactive_at);
  } catch (err) { $('settings-status').textContent = 'Could not load settings: ' + err.message; }
}
$('settings-form').addEventListener('submit', async (event) => {
  event.preventDefault();
  try {
    await api('/api/settings', { method: 'PUT', body: JSON.stringify({
      dot_name: $('set-dot-name').value,
      persona: $('set-persona').value,
      proactive_enabled: $('set-proactive').checked,
      proactive_interval_secs: Number($('set-interval').value),
      daily_token_budget: Number($('set-budget').value),
      max_tool_steps: Number($('set-steps').value)
    }) });
    $('settings-status').textContent = 'Saved';
    await Promise.all([loadSettings(), loadStatus()]);
  } catch (err) { $('settings-status').textContent = 'Error: ' + err.message; }
});
$('tab-settings') && document.querySelector('[data-tab="settings"]').addEventListener('click', loadSettings);

function refreshTab() {
  if (currentTab === 'chat') loadMessages();
  else if (currentTab === 'inbox') loadInbox();
  else if (currentTab === 'tasks') loadTasks();
  else if (currentTab === 'journal') loadJournal();
  else if (currentTab === 'approvals') loadApprovals();
  else if (currentTab === 'activity') loadActivity();
  else if (currentTab === 'rules') loadRules();
  else if (currentTab === 'settings') loadSettings();
  loadStatus();
}

loadStatus();
loadMessages();
refreshTimer = setInterval(() => { loadStatus(); if (!document.hidden && currentTab !== 'chat') refreshTab(); }, 12000);
</script>
</body>
</html>
"##;
