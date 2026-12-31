"use strict";

const $ = id => document.getElementById(id);
const keyPattern = /^[a-f0-9]{64}$/i;
const fragment = location.hash.slice(1);
const launcherKey = keyPattern.test(fragment) ? fragment.toLowerCase() : null;
if (launcherKey) {
  history.replaceState(null, "", location.pathname);
}
let key = null;
let refreshTimer;
let connectionLost = false;
let restart = null;
let uncertainSend = false;
const narrow = matchMedia("(max-width: 850px)");
const sections = new Map();
let state;
let working = false;
let version = 0;
let previewGeneration = 0;
let preview;
let previewTrigger;
let shown = {id: null, messages: 0, activity: 0};
let dots;
const calm = matchMedia("(prefers-reduced-motion: reduce)");
const easeOut = "cubic-bezier(0.22, 1, 0.36, 1)";

// {opacity: [0, 1], y: [8, 0], scale: [0.98, 1]} as the browser's keyframes.
function frames(keyframes) {
  const count = Math.max(...Object.values(keyframes).map((values) => values.length));
  return Array.from({length: count}, (_, i) => {
    const at = (name, unit = "") => keyframes[name] === undefined ? undefined : `${keyframes[name][i]}${unit}`;
    const transform = [at("x", "px") && `translateX(${at("x", "px")})`, at("y", "px") && `translateY(${at("y", "px")})`,
      at("scale") && `scale(${at("scale")})`].filter(Boolean).join(" ");
    const frame = {};
    if (keyframes.opacity !== undefined) frame.opacity = keyframes.opacity[i];
    if (transform) frame.transform = transform;
    return frame;
  });
}

// Movement is an extra: where the browser can't, or the device asks for less motion, things simply appear.
// `stagger` starts each element that many seconds after the one before.
function move(target, keyframes, {duration = 0.32, ease = easeOut, delay = 0, stagger = 0, repeat = 0} = {}) {
  if (calm.matches || !target || (target.length === 0) || !Element.prototype.animate) return undefined;
  const elements = target instanceof Element ? [target] : [...target];
  try {
    const running = elements.map((element, i) => element.animate(frames(keyframes), {
      duration: duration * 1000, easing: ease, delay: (delay + i * stagger) * 1000,
      iterations: repeat === Infinity ? Infinity : repeat + 1, fill: "backwards",
    }));
    return {stop: () => running.forEach((animation) => animation.cancel())};
  } catch {
    return undefined;
  }
}

// A quick settle with a little overshoot, like a stiff spring.
function spring(target, keyframes) {
  return move(target, keyframes, {duration: 0.36, ease: "cubic-bezier(0.34, 1.36, 0.64, 1)"});
}

function element(tag, text, className) {
  const node = document.createElement(tag);
  if (text !== undefined) node.textContent = text;
  if (className) node.className = className;
  return node;
}

function button(text, click, className) {
  const node = element("button", text, className);
  node.type = "button";
  node.addEventListener("click", click);
  return node;
}

async function request(path, data, credential = key) {
  const headers = {Authorization: `Bearer ${credential || ""}`};
  const options = {headers, cache: "no-store"};
  if (path === "/api/state" || path === "/api/action") options.signal = AbortSignal.timeout(10000);
  if (data !== undefined) {
    headers["Content-Type"] = "application/json";
    options.method = "POST";
    options.body = JSON.stringify(data);
  }
  const reply = await fetch(path, options);
  if (!reply.ok) {
    if (reply.status === 401 && key && credential === key) {
      key = null;
      sessionStorage.removeItem("ezharness-key");
      clearTimeout(refreshTimer);
      if ($("full-dialog").open) $("full-dialog").close("");
      $("workspace-app").hidden = true;
      $("connect-screen").hidden = false;
      connectionStatus("Your access key expired. Open the current launcher or paste its new key.");
      $("access-key").focus();
    }
    const body = await reply.json().catch(() => null);
    throw Object.assign(new Error(body?.error || `Request failed (${reply.status}).`), {status: reply.status});
  }
  return reply;
}

async function api(path, data) {
  return (await request(path, data)).json();
}

function connectionStatus(text) {
  $("connect-status").textContent = text;
  $("connect-status").hidden = !text;
}

function accessKey(value) {
  value = value.trim();
  if (keyPattern.test(value)) return value.toLowerCase();
  try {
    const url = new URL(value);
    const candidate = url.hash.slice(1);
    if (url.origin === location.origin && keyPattern.test(candidate)) return candidate.toLowerCase();
  } catch {
    // The input may be a mistyped key rather than a URL.
  }
  return null;
}

async function connect(candidate, focus) {
  if (working) return;
  working = true;
  $("connect-submit").disabled = true;
  connectionStatus("Connecting…");
  try {
    const reply = await request("/api/state", undefined, candidate);
    const next = await reply.json();
    render(next);
    sessionStorage.setItem("ezharness-key", candidate);
    key = candidate;
    $("access-key").value = "";
    $("connect-screen").hidden = true;
    $("workspace-app").hidden = false;
    connectionStatus("");
    if (!$("empty").hidden) {
      move(document.querySelectorAll("#empty > *"), {opacity: [0, 1], y: [8, 0]},
        {duration: 0.5, stagger: 0.07});
    }
    if (focus) focusComposer();
    refreshTimer = setTimeout(refresh, next.busy ? 250 : 1200);
  } catch (error) {
    if (error.status === 401) {
      sessionStorage.removeItem("ezharness-key");
      $("access-key").value = "";
      connectionStatus("Your access key was rejected. Open the current launcher or paste its key.");
    } else if (error.status === 403) {
      connectionStatus("This address was rejected. Check the public URL and the proxy’s Host setting.");
    } else {
      connectionStatus("Could not connect. Check that ezharness is running and try again.");
    }
  } finally {
    working = false;
    $("connect-submit").disabled = false;
  }
}

// The transcript is redrawn whole, so it can't be a live region itself: new
// replies and requests are read out from here instead.
function announce(text) {
  const node = $("announce");
  node.textContent = "";
  requestAnimationFrame(() => { node.textContent = text; });
}

function notice(text) {
  $("notice").textContent = text;
  $("notice").hidden = !text;
}

function renderConnection() {
  const text = [];
  if (connectionLost) text.push("Connection lost. Retrying…");
  else if (restart) text.push(restart.session
    ? "Server restarted. Reopen your session to check where the task stopped."
    : "Server restarted. Check Sessions for your previous task.");
  if (uncertainSend) text.push("Your draft was kept. Check the conversation before sending again.");
  const message = text.join(" ");
  if ($("connection-text").textContent !== message) $("connection-text").textContent = message;
  $("connection-notice").hidden = !text.length;
  $("reopen-session").hidden = connectionLost || !restart?.session;
  $("interaction").inert = connectionLost;
  for (const id of ["stop", "continue"]) $(id).disabled = connectionLost;
  if (connectionLost) {
    $("prompt").disabled = false;
    for (const id of ["send", "new", "mode", "effort", "access"]) $(id).disabled = true;
    $("turn-status").textContent = "";
    working_dots(false);
  }
}

function connectionFailed(error) {
  return !error.status || error.status >= 500;
}

function replace(id, data, draw) {
  const serialized = JSON.stringify(data);
  if (sections.get(id) === serialized) return;
  sections.set(id, serialized);
  const container = $(id);
  const focusedKey = container.contains(document.activeElement) && document.activeElement.dataset.focusKey;
  container.replaceChildren(...draw(data));
  if (focusedKey) {
    const replacement = [...container.querySelectorAll("button[data-focus-key]")].find(node => node.dataset.focusKey === focusedKey);
    replacement?.focus();
  }
}

function closePreview(restoreFocus = false) {
  previewGeneration++;
  preview = null;
  $("preview").hidden = true;
  $("artifact-list").hidden = false;
  $("close-preview").hidden = true;
  if (restoreFocus) {
    const source = previewTrigger?.isConnected
      ? previewTrigger : $("artifact-list").querySelector("button");
    (source || $("inspector")).focus();
  }
  previewTrigger = null;
}

function previewStatus(text) {
  $("preview-status").textContent = text;
  $("preview-status").hidden = !text;
}

const markers = {context: " ", add: "+", delete: "−", gap: "…"};

function drawDiff(rows, hideContext = false) {
  return rows.filter(row => !hideContext || row.kind !== "context").map(row => {
    const line = element("div", undefined, `diff-line ${row.kind}`);
    const old = element("span", row.old ?? "", "line-number");
    const current = element("span", row.new ?? "", "line-number");
    if (row.old !== undefined) old.setAttribute("aria-label", `Old line ${row.old}`);
    if (row.new !== undefined) current.setAttribute("aria-label", `New line ${row.new}`);
    line.append(old, current, element("span", markers[row.kind]), element("span", row.text, "line-text"));
    return line;
  });
}

function updatePreview() {
  const rows = preview.rows;
  const available = Boolean(rows || preview.session);
  $("preview-title").textContent = preview.title;
  $("preview-actions").hidden = !available;
  $("copy-preview").disabled = !available;
  $("download-preview").disabled = !available;
  $("context-option").hidden = !rows?.some(row => row.kind === "context");
  $("preview-body").hidden = Boolean(rows);
  $("preview-body").textContent = preview.text || "";
  $("preview-diff").hidden = !rows;
  $("preview-diff").replaceChildren(...(rows ? drawDiff(rows, $("hide-context").checked) : []));
  previewStatus(preview.truncated ? "Preview shortened. Download the full artifact." : "");
}

function openPreview(data, trigger) {
  const generation = ++previewGeneration;
  preview = data;
  previewTrigger = trigger;
  $("hide-context").checked = false;
  $("artifact-list").hidden = true;
  $("preview").hidden = false;
  $("close-preview").hidden = false;
  updatePreview();
  move($("preview"), {opacity: [0, 1], x: [12, 0]}, {duration: 0.24});
  $("preview-title").focus();
  return generation;
}

async function artifact(name, trigger) {
  const generation = openPreview({title: name, text: "Loading…"}, trigger);
  try {
    const result = await api(`/api/artifacts/${encodeURIComponent(name)}`);
    if (generation !== previewGeneration) return;
    preview = {title: name, text: result.body, session: result.session, truncated: result.truncated};
    updatePreview();
  } catch (error) {
    if (generation === previewGeneration) {
      preview = {title: name, text: error.message};
      updatePreview();
    }
  }
}

function previewText() {
  if (!preview.rows) return preview.text;
  return preview.rows.map(row => `${row.kind === "delete" ? "-" : markers[row.kind]} ${row.text}\n`).join("");
}

async function copyPreview() {
  const generation = previewGeneration;
  try {
    await navigator.clipboard.writeText(previewText());
    if (generation === previewGeneration) previewStatus("Copied.");
  } catch {
    if (generation === previewGeneration) previewStatus("Could not copy. Select the preview text to copy it manually.");
  }
}

function downloadFile(blob, filename) {
  const url = URL.createObjectURL(blob);
  const link = element("a");
  link.href = url;
  link.download = filename;
  link.click();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

async function downloadPreview() {
  const generation = previewGeneration;
  const {title, session} = preview;
  const control = $("download-preview");
  control.disabled = true;
  try {
    const blob = session
      ? await (await request(`/api/artifacts/${encodeURIComponent(session)}/${encodeURIComponent(title)}/download`)).blob()
      : new Blob([previewText()], {type: "text/plain"});
    if (generation !== previewGeneration) return;
    downloadFile(blob, session ? title : `${title.replace(/[\\/]/g, "_")}.diff.txt`);
    previewStatus("Download started.");
  } catch (error) {
    if (generation === previewGeneration) previewStatus(error.message || "Download failed.");
  } finally {
    if (generation === previewGeneration) control.disabled = false;
  }
}

function drawInteraction({approval, question}) {
  if (approval) {
    const diff = element("div", undefined, "approval-diff");
    diff.append(...drawDiff(approval.diff));
    const actions = element("div", undefined, "mt-3 flex flex-wrap gap-2");
    actions.append(
      button("Allow once", () => action("approve", "", approval.id), "btn btn-primary"),
      ...(approval.session ? [button(approval.session, () => action("approve_session", "", approval.id), "btn")] : []),
      button("Deny", () => action("deny", "", approval.id), "btn"),
    );
    return [
      element("p", "Needs your approval", "text-[11px] font-semibold uppercase tracking-[.08em] text-warn"),
      element("h3", approval.title, "mt-1 text-[14px] font-semibold"),
      element("p", approval.reason, "mt-0.5 text-[12.5px] text-mute"),
      element("pre", approval.body),
      diff,
      element("p", "Deny skips this action. Earlier changes stay in place.", "detail"),
      actions,
    ];
  }
  if (question) {
    const answers = element("div", undefined, "mt-3 flex flex-wrap gap-2");
    answers.append(...question.options.map(option => button(option, () => action("answer", option, question.id), "btn")));
    const input = element("input", undefined, "field");
    input.placeholder = "Your answer";
    input.setAttribute("aria-label", "Your answer");
    const reply = element("div", undefined, "mt-3 flex gap-2");
    reply.append(input,
      button("Reply", () => action("answer", input.value, question.id), "btn btn-primary"),
      button("Skip", () => action("answer", "", question.id), "btn btn-ghost"));
    return [element("p", "The agent asks", "text-[11px] font-semibold uppercase tracking-[.08em] text-accent"),
      element("h3", question.text, "mt-1 text-[14px] font-semibold"), answers, reply];
  }
  return [];
}

function exportTranscript() {
  if (!state || state.busy || !state.messages.length) return;
  const title = (state.title || "Conversation").replace(/\s+/g, " ")
    .replace(/[\\`*_{}\[\]()<>#+.!|]/g, "\\$&");
  const messages = state.messages.map(({role, text}) =>
    `## ${role === "user" ? "You" : "Agent"}\n\n${text}`);
  const markdown = [`# ${title}`, ...messages].join("\n\n");
  downloadFile(new Blob([markdown, "\n"], {type: "text/markdown;charset=utf-8"}), `ezharness-${state.id}.md`);
  $("transcript-status").textContent = "Transcript download started.";
}

function renderSessions() {
  if (!state) return;
  const {sessions, id, busy} = state;
  const query = $("session-filter").value.trim().toLowerCase();
  replace("sessions", [sessions, id, busy, query], ([entries, active, running, filter]) => {
    const matches = entries.filter(session =>
      (session.title || "Untitled session").toLowerCase().includes(filter));
    if (!matches.length) {
      const message = element("p", entries.length ? "No sessions match your filter." : "No saved sessions yet.", "empty-note m-1");
      message.setAttribute("role", "status");
      return [message];
    }
    return matches.map(session => {
      const node = button(undefined, () => action("load", session.id), "item session-item");
      node.append(element("span", session.title || "Untitled session", "session-label"));
      node.disabled = running;
      node.dataset.focusKey = session.id;
      if (session.id === active) node.setAttribute("aria-current", "true");
      return node;
    });
  });
}

function replyContent(message, index) {
  if (message.html === undefined) return element("pre", message.text);
  const body = element("div", undefined, "reply-markdown");
  // This projection comes from the server's Markdown renderer, which escapes raw HTML.
  body.innerHTML = message.html;
  for (const anchor of body.querySelectorAll("a")) {
    anchor.target = "_blank";
    anchor.rel = "noopener noreferrer";
  }
  for (const table of body.querySelectorAll("table")) {
    const scroll = element("div", undefined, "table-scroll");
    scroll.tabIndex = 0;
    scroll.setAttribute("role", "region");
    scroll.setAttribute("aria-label", "Table");
    table.replaceWith(scroll);
    scroll.append(table);
  }
  for (const [block, code] of [...body.querySelectorAll("pre > code")].entries()) {
    const pre = code.parentElement;
    const wrapper = element("div", undefined, "reply-code");
    const tools = element("div", undefined, "reply-code-actions");
    const language = [...code.classList].find(name => name.startsWith("language-"));
    tools.append(element("span", language ? language.slice(9) : "code", "reply-code-label"));
    const copy = button("Copy code", async () => {
      try {
        await navigator.clipboard.writeText(code.textContent);
        copy.textContent = "Copied";
        $("transcript-status").textContent = "Code copied.";
      } catch {
        $("transcript-status").textContent = "Could not copy the code. Select it to copy manually.";
        copy.textContent = "Copy failed";
      }
    }, "btn btn-ghost");
    copy.dataset.focusKey = `code-${index}-${block}`;
    tools.append(copy);
    pre.tabIndex = 0;
    pre.setAttribute("aria-label", "Code block");
    pre.replaceWith(wrapper);
    wrapper.append(tools, pre);
  }
  return body;
}

function render(next) {
  const scroll = $("scroll");
  const changed = state && state.id !== next.id;
  if (state?.server_id && next.server_id && state.server_id !== next.server_id) {
    restart = {session: next.sessions.some(session => session.id === state.id) ? state.id : null};
  }
  connectionLost = false;
  const atEnd = changed || scroll.scrollHeight - scroll.scrollTop - scroll.clientHeight < 70;
  if (changed) {
    closePreview();
    $("transcript-status").textContent = "";
  }
  state = next;
  $("workspace").textContent = next.workspace;
  $("title").textContent = next.title || "New session";
  $("model").textContent = next.model;
  $("build-status").textContent = next.release_id ? `Release ${next.release_id}` : `Version ${next.version || ""}`;
  $("build-status").hidden = !next.release_id && !next.version;
  $("export-transcript").disabled = next.busy || !next.messages.length;
  $("session-filter").disabled = false;
  $("mode").value = next.mode;
  $("effort").value = next.effort || "";
  for (const id of ["new", "mode", "effort", "prompt", "send"]) $(id).disabled = next.busy;
  // Always switchable, so it can be turned off mid-turn.
  $("access").disabled = false;
  if (!next.admin) $("revoke-admin")?.remove();
  if (next.admin && !$("revoke-admin")) {
    const revoke = button("Revoke admin", () => action("revoke_admin"), "btn");
    revoke.id = "revoke-admin";
    $("access").after(revoke);
  }
  $("access").value = next.full ? "full" : "";
  $("access").dataset.on = String(Boolean(next.full));
  $("continue").hidden = !next.unfinished || next.busy;
  $("stop").hidden = !next.busy;
  const waiting = Boolean(next.approval || next.question);
  $("turn-status").textContent = next.approval ? "Waiting for approval"
    : next.question ? "Waiting for your answer"
    : next.busy ? "Working…" : "";
  working_dots(next.busy && !waiting);
  $("send-shortcut").hidden = next.busy;
  $("empty").hidden = next.messages.length > 0 || Boolean(next.partial);
  $("partial").hidden = !next.partial;
  $("partial").textContent = next.partial;
  const noticeWasHidden = $("notice").hidden;
  notice(next.status);
  if (noticeWasHidden && next.status) move($("notice"), {opacity: [0, 1], y: [4, 0]});
  replace("messages", next.messages, messages => messages.map((message, index) => {
    const node = element("article", undefined, `message ${message.role}`);
    if (message.role === "assistant") {
      const body = element("div", undefined, "min-w-0");
      body.append(element("strong", "Agent", "role"), replyContent(message, index));
      node.append(element("span", "›_", "avatar"), body);
      node.firstChild.setAttribute("aria-hidden", "true");
    } else {
      node.append(element("strong", "You", "role"), element("pre", message.text));
    }
    return node;
  }));
  const sameSession = shown.id === next.id;
  if (sameSession && next.messages.length > shown.messages) {
    const replies = next.messages.slice(shown.messages).filter(m => m.role === "assistant").map(m => m.text);
    if (replies.length) announce(`Agent: ${replies.join("\n\n")}`);
    spring([...$("messages").children].slice(shown.messages), {opacity: [0, 1], y: [10, 0]});
  } else if (!sameSession && next.messages.length) {
    move($("messages"), {opacity: [0, 1]}, {duration: 0.25});
  }
  renderSessions();
  replace("artifacts", next.artifacts, artifacts => artifacts.length ?
    artifacts.map(name => {
      const node = button(name, event => artifact(name, event.currentTarget), "item artifact-item");
      node.dataset.focusKey = name;
      return node;
    }) :
    [element("p", "Saved tool output appears here.", "empty-note m-1")]);
  $("activity-title").hidden = next.activity.length === 0;
  replace("activity", next.activity, activity => activity.map(tool => {
    const node = element("div", undefined, "tool");
    node.dataset.state = tool.ok === undefined ? "running" : tool.ok ? "ok" : "failed";
    const text = element("div", undefined, "min-w-0");
    text.append(element("strong", tool.title), element("p", tool.detail, "detail"), element("p", tool.summary));
    node.append(element("span", undefined, "tool-dot"), text);
    if (tool.diff?.length) {
      const view = button("View diff", event => openPreview({
        title: tool.detail || tool.title, rows: tool.diff,
      }, event.currentTarget), "btn");
      view.dataset.focusKey = tool.id;
      text.append(view);
    }
    return node;
  }));
  if (sameSession && next.activity.length > shown.activity) {
    move([...$("activity").children].slice(shown.activity), {opacity: [0, 1], x: [10, 0]}, {duration: 0.26});
  }
  shown = {id: next.id, messages: next.messages.length, activity: next.activity.length};
  const wasAsking = !$("interaction").hidden;
  $("interaction").hidden = !waiting;
  $("interaction").dataset.kind = next.approval ? "approval" : "question";
  replace("interaction", {approval: next.approval, question: next.question}, drawInteraction);
  if (waiting && !wasAsking) {
    spring($("interaction"), {opacity: [0, 1], y: [12, 0], scale: [0.98, 1]});
    announce(next.approval ? `Needs your approval: ${next.approval.title}` : `The agent asks: ${next.question.text}`);
    // Focus the request, not its buttons, so a stray Enter can't approve; leave a draft alone.
    if (document.activeElement !== $("prompt")) $("interaction").focus();
  }
  document.title = next.approval ? "Approval needed · ezharness" : next.question ? "Question waiting · ezharness" : "ezharness";
  renderConnection();
  if (atEnd) scroll.scrollTop = scroll.scrollHeight;
}

function working_dots(busy) {
  const node = $("working");
  if (node.hidden === !busy) return;
  node.hidden = !busy;
  dots?.stop();
  dots = busy ? move(node.children, {opacity: [0.25, 1, 0.25], y: [0, -3, 0]},
    {duration: 1.1, ease: "ease-in-out", repeat: Infinity, stagger: 0.16}) : undefined;
}

async function action(name, value = "", id) {
  if (!key || working || connectionLost) return;
  working = true;
  version++;
  try {
    const next = await api("/api/action", {action: name, value, id, server_id: state?.server_id});
    if (name === "send") {
      uncertainSend = false;
      if ($("prompt").value === value) $("prompt").value = "";
    }
    if (name === "load" || name === "new") restart = null;
    render(next);
    if (name === "load" || name === "new") {
      focusComposer();
    }
  } catch (error) {
    if (connectionFailed(error) || error.status === 409) {
      connectionLost = true;
      if (name === "send" && error.status !== 409) uncertainSend = true;
      renderConnection();
    } else {
      notice(error.message);
    }
  } finally {
    working = false;
  }
}

async function refresh() {
  if (!key) return;
  if (!working) {
    const requestedVersion = version;
    try {
      const next = await api("/api/state");
      if (requestedVersion === version && !working) render(next);
    } catch (error) {
      if (requestedVersion === version && !working && key) {
        if (connectionFailed(error)) {
          connectionLost = true;
          renderConnection();
        } else {
          notice(error.message);
        }
      }
    }
  }
  if (key) refreshTimer = setTimeout(refresh, !connectionLost && state?.busy ? 250 : 1200);
}

const panels = {
  sidebar: {trigger: "sessions-toggle", list: "#sessions"},
  inspector: {trigger: "artifacts-toggle", list: "#artifact-list"},
};
const layout = document.querySelector(".layout");

function panelVisible(panel) {
  if (narrow.matches) return $(panel).classList.contains("open");
  return panel === "sidebar" || !layout.classList.contains("inspector-closed");
}

function focusPanel(panel) {
  const container = $(panel);
  if (panel === "inspector" && preview) {
    $("preview-title").focus();
    return;
  }
  const first = container.querySelector(`${panels[panel].list} [aria-current="true"]:not(:disabled)`)
    || container.querySelector(`${panels[panel].list} button:not(:disabled)`)
    || (panel === "sidebar" && !$("session-filter").disabled ? $("session-filter") : container);
  first.focus();
}

function setPanel(panel, open) {
  if (narrow.matches) {
    $(panel).classList.toggle("open", open);
    if (open) $(panel === "sidebar" ? "inspector" : "sidebar").classList.remove("open");
    if (open) move($(panel), {opacity: [0, 1], x: [panel === "sidebar" ? -24 : 24, 0]}, {duration: 0.28});
  } else if (panel === "inspector") {
    layout.classList.toggle("inspector-closed", !open);
  }
  syncPanels();
  if (open) focusPanel(panel);
}

function focusComposer() {
  if (narrow.matches) {
    for (const panel of Object.keys(panels)) $(panel).classList.remove("open");
    syncPanels();
  }
  if (!$("prompt").disabled) $("prompt").focus();
  else if (!$("stop").hidden) $("stop").focus();
  else $("title").focus();
}

function syncPanels() {
  for (const [panel, {trigger}] of Object.entries(panels)) {
    $(trigger).setAttribute("aria-expanded", String(panelVisible(panel)));
  }
}

narrow.addEventListener("change", syncPanels);
syncPanels();
for (const [panel, {trigger, list}] of Object.entries(panels)) {
  $(trigger).onclick = () => {
    const open = (!narrow.matches && panel === "sidebar") || !panelVisible(panel);
    setPanel(panel, open);
    if (!open) $(trigger).focus();
  };
  $(panel).querySelector(list).addEventListener("keydown", event => {
    if (!["ArrowUp", "ArrowDown", "Home", "End"].includes(event.key)) return;
    const buttons = [...$(panel).querySelectorAll(`${list} button:not(:disabled)`)];
    const current = buttons.indexOf(document.activeElement);
    if (current < 0) return;
    event.preventDefault();
    const index = {
      Home: 0,
      End: buttons.length - 1,
      ArrowUp: Math.max(0, current - 1),
      ArrowDown: Math.min(buttons.length - 1, current + 1),
    }[event.key];
    buttons[index].focus();
  });
}
$("close-preview").onclick = () => closePreview(true);
$("copy-preview").onclick = copyPreview;
$("download-preview").onclick = downloadPreview;
$("hide-context").onchange = updatePreview;
document.addEventListener("keydown", event => {
  if (!key || event.defaultPrevented || event.isComposing) return;
  if (event.altKey && event.shiftKey && !event.ctrlKey && !event.metaKey) {
    switch (event.code) {
      case "KeyS": setPanel("sidebar", true); break;
      case "KeyA": setPanel("inspector", true); break;
      case "KeyC": focusComposer(); break;
      default: return;
    }
    event.preventDefault();
  }
  if (event.key === "Escape") {
    if (preview && $("inspector").contains(document.activeElement)) {
      closePreview(true);
      return;
    }
    if (narrow.matches) {
      const panel = Object.keys(panels).find(panelVisible);
      if (panel) {
        setPanel(panel, false);
        $(panels[panel].trigger).focus();
      }
    }
  }
});
$("export-transcript").onclick = exportTranscript;
$("session-filter").oninput = renderSessions;
$("session-filter").onkeydown = event => {
  if (event.key === "Escape" && $("session-filter").value) {
    event.preventDefault();
    $("session-filter").value = "";
    renderSessions();
  }
  if (event.key === "ArrowDown") {
    event.preventDefault();
    $("sessions").querySelector("button:not(:disabled)")?.focus();
  }
};
$("new").onclick = () => action("new");
$("stop").onclick = () => action("stop");
$("continue").onclick = () => action("continue");
$("reopen-session").onclick = () => {
  if (restart?.session) action("load", restart.session);
};
$("mode").onchange = () => action("mode", $("mode").value);
$("effort").onchange = () => action("effort", $("effort").value);
$("access").onchange = () => {
  if ($("access").value !== "full") return action("full", "off");
  $("access").value = "";
  $("full-ack").checked = false;
  $("full-on").disabled = true;
  $("full-dialog").returnValue = "";
  $("full-dialog").showModal();
};
$("full-ack").onchange = () => { $("full-on").disabled = !$("full-ack").checked; };
$("full-dialog").onclose = () => {
  if ($("full-dialog").returnValue === "on" && $("full-ack").checked) action("full", "on");
};
$("composer").onsubmit = event => {
  event.preventDefault();
  action("send", $("prompt").value);
};
$("prompt").onkeydown = event => {
  if (event.key === "Enter" && (event.ctrlKey || event.metaKey)) {
    event.preventDefault();
    $("composer").requestSubmit();
  }
};
const modifier = $("send-shortcut").querySelector("kbd");
if (/Mac|iPhone|iPad/.test(navigator.platform)) modifier.textContent = "⌘";
$("connect-form").onsubmit = event => {
  event.preventDefault();
  const candidate = accessKey($("access-key").value);
  if (candidate) connect(candidate, true);
  else connectionStatus("Paste the access key or a private link for this address.");
};
const initialKey = launcherKey || sessionStorage.getItem("ezharness-key");
if (keyPattern.test(initialKey)) connect(initialKey, false);
