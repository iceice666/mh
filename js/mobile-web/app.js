'use strict';

const $ = id => document.getElementById(id);
function node(tag, text, cls) {
  const el = document.createElement(tag);
  if (text != null) el.textContent = text;
  if (cls) el.className = cls;
  return el;
}
function button(text, action, cls) {
  const el = node('button', text, cls);
  el.onclick = action;
  return el;
}
const base = path => path.split('/').filter(Boolean).pop() || '/';
const route = id => '/sessions/' + encodeURIComponent(id);
const modes = {ask: 'Ask', plan: 'Plan', full: '完整權限', accept_edits: '自動接受編輯'};
const labels = {idle: '閒置', waiting_approval: '待核准', waiting_answer: '待回答', running: '執行中',
  failed: '失敗', completed: '已完成', cancelled: '已停止'};
const statusOf = s => s.state === 'idle' ? s.outcome || 'idle' : s.state;
$('host').textContent = location.host;
let page = 'loading', sessions = new Map(), chat = null, all = false;
function show(name) {
  page = name;
  for (const el of document.querySelectorAll('main')) el.hidden = el.id !== page;
  window.scrollTo(0, 0);
}

// A revoked cookie invalidates outstanding reads as well as both subscriptions.
let auth = 0, poll;
async function api(path, body, checking = false) {
  const generation = auth;
  const controller = new AbortController();
  const timeout = setTimeout(() => controller.abort(), body ? 90000 : 15000);
  try {
    const response = await fetch('/api/v1' + path, {
      credentials: 'same-origin', cache: 'no-store', signal: controller.signal,
      ...(body && {method: 'POST', body: JSON.stringify(body),
        headers: {'Content-Type': 'application/json', 'X-MH-Request': '1'}})
    });
    if (response.status === 401 && !checking && auth === generation) unpair();
    const result = await response.json();
    if (!response.ok) throw Object.assign(new Error(result.error), {status: response.status, result});
    if (generation !== auth) throw new Error('登入已變更');
    return result;
  } finally { clearTimeout(timeout); }
}
function unpair() {
  auth++;
  disconnect();
  clearTimeout(poll);
  chat = null;
  sessions.clear();
  drafts.clear();
  try {
    for (const key of Object.keys(sessionStorage)) {
      if (key.startsWith('mh.remote.')) sessionStorage.removeItem(key);
    }
  } catch { /* storage unavailable */ }
  creation.draft = getDraft(null);
  creation.projects = creation.editor = null;
  settingsRequest++;
  directoryRequest++;
  for (const id of ['cards','log','pending','live','progress','composer','first','picker','agent','model',
    'title','project','path','meta','cwd','homeNote','configError','command','pairError']) $(id).replaceChildren();
  $('code').value = '';
  show('pair');
  $('warning').hidden = $('confirm').hidden = true;
  $('claim').hidden = false;
  $('status').textContent = '未配對';
  $('status').className = '';
}
$('restart').onclick = unpair;
$('claim').onsubmit = async event => {
  event.preventDefault();
  const submit = $('claim').querySelector('button');
  submit.disabled = true;
  $('pairError').textContent = '';
  try {
    const {challenge} = await api('/pair', {code: $('code').value.toLowerCase()}, true);
    $('code').value = '';
    $('command').textContent = 'mh remote confirm ' + challenge;
    $('claim').hidden = true;
    $('confirm').hidden = false;
    checkPair(auth);
  } catch (e) { $('pairError').textContent = e.result?.error || '配對失敗，請重新取得配對碼。'; }
  finally { submit.disabled = false; }
};
async function checkPair(generation) {
  try {
    await api('/sessions', null, true);
    $('command').textContent = '';
    show('loading');
    connect();
  } catch (e) {
    if (generation !== auth) return;
    $('pairError').textContent = e.status === 401 ? '' : '連線中斷，正在重試…';
    poll = setTimeout(() => checkPair(generation), 2000);
  }
}

// EventSource cannot expose HTTP status. Close it before probing authorization;
// never rely on the browser's Last-Event-ID or automatic retry.
let inboxStream, threadStream, synced = false, stale = false, retry, attempt = 0, connection = 0;
const online = () => synced && (!chat || chat.ready) && !document.hidden;
function refresh() {
  const ok = online();
  $('status').textContent = ok ? '已連線' : stale ? '資料過期' : '同步中';
  $('status').className = ok ? 'online' : '';
  $('warning').hidden = !stale;
  if (chat) {
    for (const card of chat.pending.values()) card.disabled = !ok || card.busy;
    chat.editor.update();
  }
  if (page === 'new') creation.editor.update();
  if (ok) attempt = 0;
}
function disconnect() {
  connection++;
  clearTimeout(retry);
  inboxStream?.close();
  threadStream?.close();
  inboxStream = threadStream = null;
  synced = false;
  if (chat) chat.ready = false;
}
function failed() {
  disconnect();
  stale = true;
  refresh();
  retry = setTimeout(connect, Math.min(15000, 750 * 2 ** attempt++));
}
async function connect() {
  disconnect();
  if (document.hidden || page === 'pair') return;
  const current = connection;
  refresh();
  try {
    await api('/sessions');
    if (current !== connection) return;
    inboxStream = subscribe('/events', inboxEvent);
  } catch { if (current === connection) failed(); }
}
function subscribe(path, receive) {
  const stream = new EventSource('/api/v1' + path);
  const active = () => stream === inboxStream || stream === threadStream;
  stream.last = Date.now();
  stream.onerror = () => { if (active()) failed(); };
  stream.onmessage = event => {
    if (!active()) return;
    stream.last = Date.now();
    try {
      const data = JSON.parse(event.data);
      if (data.kind !== 'ping') receive(data);
    } catch { failed(); }
  };
  return stream;
}
setInterval(() => {
  for (const s of [inboxStream, threadStream]) {
    if (s && Date.now() - s.last > 30000) return failed();
  }
}, 5000);
$('retry').onclick = connect;
function resume() {
  if (page === 'pair') return;
  stale = true;
  if (document.hidden || !navigator.onLine) failed();
  else connect();
}
document.addEventListener('visibilitychange', resume);
window.addEventListener('pageshow', e => { if (e.persisted) resume(); });
window.addEventListener('online', resume);
window.addEventListener('offline', resume);

function inboxEvent(e) {
  if (e.kind === 'snapshot') {
    sessions = new Map(e.sessions.map(s => [s.id, s]));
    synced = true;
    stale = false;
    if (page === 'loading') show('home');
  } else if (!synced) return;
  else if (e.kind === 'session') sessions.set(e.session.id, e.session);
  else if (e.kind === 'removed') sessions.delete(e.id);
  if (chat) {
    if (!sessions.has(chat.id)) return home('此對話已移除或無法存取。');
    metadata();
    if (!threadStream) listen(chat);
  }
  if (page === 'home') scheduleInbox();
  refresh();
}
function home(message = '') {
  threadStream?.close();
  threadStream = chat = null;
  $('log').replaceChildren();
  $('pending').replaceChildren();
  show('home');
  $('homeNote').textContent = message;
  renderInbox();
  refresh();
}
for (const back of document.querySelectorAll('.back')) back.onclick = () => home();
$('all').onclick = () => { all = true; renderInbox(); };
$('inbox').onclick = () => { all = false; renderInbox(); };
const date = new Intl.DateTimeFormat('zh-TW', {month:'numeric', day:'numeric', hour:'2-digit', minute:'2-digit', hour12:false});
// Coalesce bursts of session updates into one list paint.
let inboxFrame;
function scheduleInbox() {
  if (!inboxFrame) inboxFrame = requestAnimationFrame(() => {
    inboxFrame = null;
    if (page === 'home') renderInbox();
  });
}
function renderInbox() {
  $('all').setAttribute('aria-pressed', all);
  $('inbox').setAttribute('aria-pressed', !all);
  $('create').textContent = creation.draft.data.prompt ? '繼續新任務' : '＋ 新任務';
  const list = [...sessions.values()].sort((a,b) => b.active_at - a.active_at);
  const groups = all ? [['全部對話', list]] : [
    ['需要你處理', list.filter(s => s.state.startsWith('waiting_'))],
    ['執行中', list.filter(s => s.state === 'running')],
    ['最近失敗', list.filter(s => !s.archived && statusOf(s) === 'failed').slice(0,10)],
    ['最近完成', list.filter(s => !s.archived && statusOf(s) === 'completed').slice(0,10)]
  ];
  const cards = document.createDocumentFragment();
  for (const [name, rows] of groups) {
    if (!rows.length) continue;
    cards.append(node('h2', `${name} · ${rows.length}`));
    for (const s of rows) {
      const item = button('', () => openChat(s.id), 'card');
      const state = statusOf(s);
      const info = node('span', null, 'row');
      info.append(node('small', base(s.project)), node('time', date.format(s.active_at)));
      const line = node('span', null, 'row');
      line.append(node('strong', s.title || '未命名對話'), node('span', labels[state], 'pill ' + state));
      item.append(info, line);
      if (s.archived) item.append(node('small', '已封存'));
      cards.append(item);
    }
  }
  if (!cards.childElementCount) cards.append(node('p', all ? '還沒有對話。' : '目前沒有動態，可查看全部對話。'));
  $('cards').replaceChildren(cards);
}

// Only the open conversation owns a cursor. Keep its DOM (including unfinished
// answers) through reconnects, but never carry a cursor across conversations.
function metadata() {
  const s = sessions.get(chat.id);
  $('title').textContent = s.title || '未命名對話';
  $('project').textContent = `${modes[s.mode]} · ${base(s.project)} · ${s.cwd}`;
  $('path').textContent = s.cwd;
  $('meta').textContent = `專案：${s.project} · ${s.agent} · 模型：${s.model || '預設'}`;
  $('state').textContent = labels[statusOf(s)];
  $('state').className = 'pill ' + statusOf(s);
}
function openChat(id) {
  if (!sessions.has(id)) return home('已送出，請等待清單更新。');
  show('chat');
  chat = {id, draft: getDraft(id)};
  metadata();
  $('project').parentNode.open = false;
  reset(chat);
  chat.editor = editor(chat, 'composer');
  if (synced) listen(chat);
  refresh();
}
function listen(c) {
  threadStream = subscribe(`${route(c.id)}/events?after=${c.seq}`, e => eventFor(c, e));
}
function reset(c) {
  Object.assign(c, {seq: 0, pending: new Map(), turn: null, ready: false, follow: true});
  for (const id of ['log','pending','live','progress']) $(id).replaceChildren();
  $('latest').hidden = true;
  $('latest').textContent = '↓ 最新訊息';
}
const scroller = $('scroll');
scroller.onscroll = () => {
  if (!chat) return;
  chat.follow = scroller.scrollHeight - scroller.clientHeight - scroller.scrollTop < 60;
  $('latest').hidden = chat.follow;
};
function follow(c) {
  if (c.frame || !c.ready) return;
  c.frame = requestAnimationFrame(() => {
    c.frame = null;
    if (chat !== c || !c.follow) return;
    // Don't land directly on the Allow button below a long command.
    const first = $('pending').firstElementChild;
    if (first) first.scrollIntoView({block:'start'});
    else scroller.scrollTop = scroller.scrollHeight;
  });
}
$('latest').onclick = () => { chat.follow = true; follow(chat); };
function details(title, text) {
  const box = node('details', null, 'output');
  box.append(node('summary', title), node('pre', text));
  return box;
}
function message(text, cls) {
  if (text) $('log').append(text.length > 1800 ? details(`${cls === 'user' ? '你' : '助理'} · ${text.slice(0,64)}…`, text)
    : node('div', text, 'message ' + cls));
}
function eventFor(c, e) {
  if (e.kind === 'reset') { reset(c); refresh(); return; }
  const durable = Number.isSafeInteger(e.seq);
  if (durable && e.seq <= c.seq) return;
  const log = $('log');
  switch (e.kind) {
    case 'ready':
      $('live').textContent = e.text;
      $('progress').textContent = '';
      c.ready = true;
      refresh();
      break;
    case 'delta':
      if (!$('live').firstChild) $('live').append(document.createTextNode(''));
      $('live').firstChild.appendData(e.text);
      break;
    case 'progress': $('progress').textContent = e.text; break;
    case 'user': message(e.text, 'user'); break;
    case 'assistant':
      $('live').replaceChildren();
      $('progress').replaceChildren();
      message(e.text, 'assistant');
      for (const call of e.calls) log.append(details('工具 · ' + call.name, call.arguments));
      break;
    case 'tool': log.append(details(e.is_error ? '工具錯誤' : '工具輸出', e.text)); break;
    case 'started': c.turn = e.turn; break;
    case 'ended':
      if (c.turn === e.turn) c.turn = null;
      for (const [key, card] of c.pending) {
        if (card.turn === e.turn) resolveCard(c, key, '本輪已結束');
      }
      $('live').replaceChildren();
      $('progress').replaceChildren();
      log.append(node('small', labels[e.outcome] || e.outcome, 'marker'));
      break;
    case 'queued': log.append(details(e.how === 'steer' ? '已送出插話' : '已加入佇列', e.text)); break;
    case 'unqueued': log.append(node('small', '已移出佇列', 'marker')); break;
    case 'approval': case 'question': decision(c, e); break;
    case 'resolved': case 'answered': resolved(c, e); break;
  }
  if (durable) c.seq = e.seq;
  if (c.ready && ['started','ended'].includes(e.kind)) c.editor.update();
  follow(c);
}
function resolveCard(c, key, result) {
  const card = c.pending.get(key);
  if (!card) return;
  c.pending.delete(key);
  card.remove();
  if (!c.pending.size) $('latest').textContent = '↓ 最新訊息';
  $('log').append(details(`${result} · ${card.heading}`, card.content));
}
function resolved(c, e) {
  const key = e.approval != null ? 'a:' + e.approval : 'q:' + e.question;
  const options = c.pending.get(key)?.options || [];
  const result = e.approval != null ? (e.allow ? '已允許一次' : '已拒絕')
    : e.reply === 'skipped' ? '已略過' : '已回答：' + (e.reply.text ?? e.reply.options.map(i => options[i]?.label ?? i).join('、'));
  resolveCard(c, key, result);
  return result;
}
function decision(c, e) {
  const approval = e.kind === 'approval';
  const key = approval ? 'a:' + e.approval : 'q:' + e.question;
  if (c.pending.has(key)) return;
  const card = node('fieldset', null, 'panel decision stack');
  card.turn = e.turn;
  card.disabled = !online();
  const input = node('textarea');
  input.rows = 2;
  const actions = node('div', null, 'row');
  const error = node('small', '', 'error');
  error.setAttribute('role', 'alert');
  async function submit(body) {
    if (!online() || chat !== c || card.busy || c.pending.get(key) !== card) return;
    card.disabled = card.busy = true;
    try {
      await api(route(c.id) + (approval ? '/respond' : '/answer'), body);
      if (chat === c) resolved(c, body);
    } catch (err) {
      if (chat !== c) return;
      if (err.status === 409 && (approval ? typeof err.result.allow === 'boolean' : err.result.reply != null)) {
        c.editor.notice('其他裝置已處理 · ' + resolved(c, {...body, ...err.result}));
      } else {
        error.textContent = err.result?.error || '未確認結果，請同步後檢查，再決定是否重送。';
        if (!err.status || err.status === 409 || err.status >= 500) failed();
      }
    } finally { card.busy = false; card.disabled = !online(); }
  }
  if (approval) {
    card.heading = e.name;
    // Make bidi overrides visible instead of letting a command reorder itself.
    card.content = `工作目錄：${sessions.get(c.id).cwd}\n${JSON.stringify(e.arguments, null, 2)}`
      .replace(/[\u202a-\u202e\u2066-\u2069]/g, ch => '\\u' + ch.charCodeAt(0).toString(16));
    card.append(node('strong', '需要核准 · ' + e.name), node('pre', card.content));
    input.placeholder = '拒絕原因（選填）';
    actions.append(button('拒絕', () => submit({approval:e.approval, allow:false, note:input.value.trim() || null}), 'danger'),
      button('允許一次', () => submit({approval:e.approval, allow:true}), 'primary'));
  } else {
    const {options = [], multiple, text} = e.ask;
    card.heading = text;
    card.content = text;
    card.options = options;
    card.append(node('strong', text));
    const choices = [];
    if (options.length) card.append(node('small', multiple ? '可複選，或直接輸入回答' : '單選，或直接輸入回答'));
    for (const option of options) {
      const label = node('label', null, 'choice');
      const check = node('input');
      check.type = multiple ? 'checkbox' : 'radio';
      check.name = key;
      choices.push(check);
      const description = node('span', option.label);
      if (option.description) description.append(node('small', option.description));
      label.append(check, description);
      card.append(label);
    }
    input.placeholder = '輸入回答';
    const answer = reply => submit({question:e.question, reply});
    actions.append(button('略過', () => answer('skipped')), button('回答', () => {
      const selected = choices.flatMap((choice, i) => choice.checked ? [i] : []);
      if (input.value.trim() && selected.length) error.textContent = '請只用一種方式回答。';
      else if (input.value.trim()) answer({text: input.value});
      else if (selected.length) answer({options: selected});
      else error.textContent = '請輸入回答或選取選項。';
    }, 'primary'));
    input.oninput = () => {
      for (const check of choices) {
        check.disabled = !!input.value.trim();
        if (check.disabled) check.checked = false;
      }
    };
  }
  input.setAttribute('aria-label', input.placeholder);
  card.append(input, actions, error);
  $('latest').textContent = '↓ 需要你處理';
  c.pending.set(key, card);
  $('pending').append(card);
}

// Persist only drafts and immutable retry payloads within this tab. Never save
// a cursor without its history, or treat a saved operation as a send queue.
const drafts = new Map();
const storageKey = id => 'mh.remote.' + JSON.stringify(id);
function getDraft(id) {
  if (!drafts.has(id)) {
    let data;
    try { data = JSON.parse(sessionStorage.getItem(storageKey(id))); } catch { /* private browsing */ }
    drafts.set(id, {id, data: data || {text: ''}});
  }
  return drafts.get(id);
}
function save(draft) {
  try {
    const key = storageKey(draft.id);
    if (draft.data.text || draft.data.cwd) sessionStorage.setItem(key, JSON.stringify(draft.data));
    else sessionStorage.removeItem(key);
  } catch { /* memory still survives network changes */ }
}
const creation = {draft: getDraft(null)};
function editor(owner, target) {
  const first = owner === creation;
  const draft = owner.draft;
  const root = $(target);
  root.replaceChildren($('editor').content.cloneNode(true));
  const input = root.querySelector('textarea');
  const send = root.querySelector('.send');
  const busy = root.querySelector('select');
  const discard = root.querySelector('.discard');
  const note = root.querySelector('small');
  let stop = root.querySelector('.stop'), shownTurn;
  input.value = draft.data.text;
  input.placeholder = first ? '交代第一件事…' : '輸入訊息…';
  busy.value = draft.data.busy || 'queue';
  input.oninput = busy.onchange = () => {
    draft.data.text = input.value;
    draft.data.busy = busy.value;
    draft.note = '';
    save(draft);
    update();
  };
  function notice(text) { draft.note = text; update(); }
  function update() {
    const d = draft.data;
    const locked = !!d.prompt;
    const turn = owner.turn;
    if (turn !== shownTurn) {
      // A new DOM target and a captured ID keep a tap aimed at the old turn.
      const next = button('停止本輪', () => cancel(owner, turn), 'stop danger');
      stop.replaceWith(next);
      stop = next;
      shownTurn = turn;
    }
    stop.hidden = !turn;
    stop.disabled = !online() || owner.stopping === turn;
    busy.hidden = !turn || locked;
    discard.hidden = !locked || draft.sending;
    input.readOnly = locked;
    if (first) $('settings').disabled = locked || !creation.loaded;
    const full = !first && sessions.get(owner.id)?.mode === 'full';
    send.disabled = full || !online() || !!draft.sending || !d.text.trim() ||
      (first && !locked && (!creation.loaded || !d.cwd || !d.agent));
    send.textContent = draft.sending ? '傳送中…' : locked ? (first && !d.session ? '重試建立' : '重試傳送')
      : first ? '建立並傳送' : '傳送';
    note.textContent = [full && '請先在桌面關閉完整權限，再從手機傳送。', draft.note, locked && !draft.sending ?
      (d.session ? '已建立對話，只會重試首則訊息。' : '保留原請求編號，請手動重試。') : ''].filter(Boolean).join(' ');
  }
  discard.onclick = () => {
    if (draft.sending || !confirm('先前的請求可能已成功。放棄後再送可能重複建立或傳送，確定放棄？')) return;
    const id = draft.data.session;
    delete draft.data.create;
    delete draft.data.prompt;
    delete draft.data.session;
    save(draft);
    notice('已保留草稿。');
    if (id && sessions.has(id)) {
      const existing = getDraft(id);
      if (!existing.data.text) {
        existing.data.text = draft.data.text;
        save(existing);
        draft.data = {text:''};
        save(draft);
        openChat(id);
      }
    }
  };
  send.onclick = () => {
    if (!online() || send.disabled || draft.sending) return;
    const d = draft.data;
    if (!d.prompt) {
      if (first) d.create = {key: crypto.randomUUID(), cwd:d.cwd, agent:d.agent, model:d.model, mode:d.mode};
      d.prompt = {key: crypto.randomUUID(), text:d.text, busy:owner.turn ? busy.value : 'reject'};
      save(draft);
    }
    transmit(draft);
  };
  update();
  return {update, notice};
}
function updateDraft(draft) {
  if (chat?.draft === draft) chat.editor.update();
  if (draft === creation.draft && page === 'new') creation.editor.update();
  if (page === 'home') renderInbox();
}
async function transmit(draft) {
  const generation = auth, start = connection;
  const d = draft.data;
  draft.sending = true;
  draft.note = '';
  updateDraft(draft);
  try {
    if (d.create && !d.session) {
      d.session = (await api('/sessions', d.create)).id;
      if (!d.session) throw new Error();
      save(draft);
      if (start !== connection || !online()) return;
    }
    const id = d.session || draft.id;
    const result = await api(route(id) + '/prompt', d.prompt);
    if (!result.turn && !result.queued) throw new Error();
    draft.note = result.queued ? '已加入佇列' : '已送出，正在執行。';
    draft.data = {text:''};
    save(draft);
    if (d.create) {
      draft.note = '';
      // The two POST responses can outrun the Inbox event. The prompt is
      // already confirmed; failure of this read must never retry that write.
      if (page === 'new' && !sessions.has(id)) {
        try {
          const summary = await api(route(id));
          if (!sessions.has(id) && start === connection) sessions.set(id, summary);
        } catch { /* openChat falls back to the Inbox */ }
      }
      if (generation === auth && page === 'new') openChat(id);
    } else if (chat?.draft === draft) {
      chat.editor = editor(chat, 'composer');
      chat.follow = true;
      follow(chat);
    }
  } catch (e) {
    if (generation !== auth) return;
    draft.note = e.result?.error || '無法確認是否送達。';
    if ((!e.status || e.status >= 500) && start === connection) failed();
  } finally {
    draft.sending = false;
    if (generation === auth) updateDraft(draft);
  }
}
async function cancel(c, turn) {
  if (chat !== c || c.turn !== turn || !online() || c.stopping === turn) return;
  c.stopping = turn;
  c.editor.update();
  try {
    await api(route(c.id) + '/cancel', {turn});
    if (chat === c) c.editor.notice('已要求停止該輪。');
  } catch (e) {
    if (chat !== c) return;
    c.editor.notice(e.result?.error || '停止結果不明，請同步後確認是否仍在執行。');
    failed();
  } finally {
    if (c.stopping === turn) c.stopping = null;
    if (chat === c) c.editor.update();
  }
}

$('create').onclick = () => {
  show('new');
  creation.loaded = false;
  creation.editor = editor(creation, 'first');
  loadSettings();
};
$('reload').onclick = loadSettings;
let settingsRequest = 0, directoryRequest = 0;
async function loadSettings() {
  const request = ++settingsRequest;
  directoryRequest++;
  $('picker').hidden = $('reload').hidden = true;
  $('browse').disabled = true;
  $('configError').textContent = '正在載入專案…';
  const d = creation.draft.data;
  $('cwd').textContent = d.cwd || '尚未選擇';
  $('agent').replaceChildren(new Option(d.agent || '—', d.agent || ''));
  $('model').replaceChildren(new Option(d.model || '預設', d.model || ''));
  $('mode').value = d.mode || 'ask';
  try {
    const [projects, agents, models] = await Promise.all(['/projects','/agents','/models'].map(path => api(path)));
    if (request !== settingsRequest || page !== 'new') return;
    if (!agents.length) throw new Error('沒有可用的 Agent');
    creation.projects = projects;
    if (d.prompt) {
      if (!agents.includes(d.agent)) agents.push(d.agent);
      if (d.model && !models.includes(d.model)) models.push(d.model);
    }
    $('agent').replaceChildren(...agents.map(a => new Option(a,a)));
    $('agent').value = agents.includes(d.agent) ? d.agent : agents.includes('default') ? 'default' : agents[0];
    $('model').replaceChildren(new Option('使用預設模型',''), ...models.map(m => new Option(m,m)));
    $('model').value = models.includes(d.model) ? d.model : '';
    $('configError').textContent = '';
    creation.loaded = true;
    $('browse').disabled = false;
    settingsChanged();
    if (!d.cwd) projectsList();
  } catch (e) {
    if (request !== settingsRequest || page !== 'new') return;
    $('configError').textContent = e.result?.error || '無法載入，請確認連線與可用的 Agent。';
    $('reload').hidden = false;
  }
}
function settingsChanged() {
  const d = creation.draft.data;
  if (!d.prompt) {
    Object.assign(d, {agent:$('agent').value, model:$('model').value || null, mode:$('mode').value});
    save(creation.draft);
  }
  creation.editor.update();
}
for (const id of ['agent','model','mode']) $(id).onchange = settingsChanged;
const picker = $('picker');
$('browse').onclick = () => {
  if (picker.hidden) projectsList();
  else { directoryRequest++; picker.hidden = true; }
};
function choose(path) {
  directoryRequest++;
  creation.draft.data.cwd = path;
  $('cwd').textContent = path;
  picker.hidden = true;
  settingsChanged();
}
function projectsList() {
  directoryRequest++;
  picker.hidden = false;
  picker.replaceChildren();
  const {recent, roots} = creation.projects;
  for (const [title, paths] of [['最近使用', recent], ['允許的根目錄', roots]]) {
    if (!paths.length) continue;
    picker.append(node('h2', title));
    for (const path of paths) {
      const line = node('div', null, 'row');
      line.append(button(path, () => choose(path), 'folder'), button('瀏覽 ›', () => directory(path)));
      picker.append(line);
    }
  }
  if (!picker.childElementCount) picker.append('尚未設定可用的專案。');
}
async function directory(path) {
  const request = ++directoryRequest;
  picker.replaceChildren(button('‹ 專案', projectsList), node('p', '載入中…'));
  try {
    const data = await api('/projects?path=' + encodeURIComponent(path));
    if (request !== directoryRequest || page !== 'new') return;
    const nav = node('div', null, 'row');
    nav.append(button('‹ 專案', projectsList));
    if (data.parent) nav.append(button('↑ 上一層', () => directory(data.parent)));
    picker.replaceChildren(nav, node('code', data.path), button('選擇此目錄', () => choose(data.path), 'primary'));
    for (const child of data.directories) picker.append(button(base(child) + ' ›', () => directory(child), 'folder'));
    if (data.is_cut) picker.append(node('small', '目錄過多，僅顯示部分結果。'));
  } catch (e) {
    if (request === directoryRequest && page === 'new') picker.replaceChildren(button('‹ 專案', projectsList),
      node('p', e.result?.error || '無法讀取此目錄。', 'error'));
  }
}
connect();
