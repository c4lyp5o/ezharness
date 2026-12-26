// What the agent sees of a page, and where to click. It runs in a world of its own, so the page can't change it.
(() => {
  if (self.ez) return;
  const USE = 'a[href],button,input:not([type=hidden]),select,textarea,summary,[onclick],[contenteditable=""],[contenteditable=true],' +
    ["button", "link", "checkbox", "radio", "switch", "tab", "menuitem", "option", "combobox", "textbox", "searchbox"].map(r => `[role=${r}]`).join(",");
  const MOST = 400;
  const clean = (s, max = 300) => { s = (s || "").replace(/\s+/g, " ").trim(); return s.length > max ? s.slice(0, max) + "…" : s; };
  // Also when the page shows it, with an eye button: once a password, always one. And by its name, in case the page swaps the field.
  const were = new WeakSet();
  const secret = e => {
    if (!e.matches?.("input:not([type=checkbox],[type=radio],[type=submit],[type=button],[type=reset],[type=search])")) return false;
    if (e.type === "password" || /password/.test(e.autocomplete) || /passw|pwd|passcode|kata.?laluan/i.test([e.name, e.id, e.placeholder, e.getAttribute("aria-label")].join(" "))) were.add(e);
    return were.has(e);
  };
  const editable = e => e.isContentEditable || e.matches("textarea,[role=textbox],[role=searchbox]") ||
    e.matches("input") && !["button", "submit", "reset", "checkbox", "radio", "file", "image", "color", "range"].includes(e.type);
  let nodes = [];

  // Where an element is in the window, also when it's in a frame of the same site.
  const place = e => {
    const r = e.getBoundingClientRect();
    let x = r.left, y = r.top;
    for (let w = e.ownerDocument.defaultView; w && w !== self && w.frameElement; w = w.parent) {
      const f = w.frameElement.getBoundingClientRect();
      x += f.left + w.frameElement.clientLeft; y += f.top + w.frameElement.clientTop;
    }
    return {x, y, w: r.width, h: r.height};
  };
  const there = b => b.w > 0 && b.h > 0 && b.x < innerWidth && b.y < innerHeight && b.x + b.w > 0 && b.y + b.h > 0;
  const shown = e => { const s = e.ownerDocument.defaultView.getComputedStyle(e); return s.display !== "none" && s.visibility === "visible" && +s.opacity > .02; };
  const inner = f => { try { return f.contentDocument; } catch { return null; } };

  const at = (x, y) => {
    let e = document.elementFromPoint(x, y);
    for (;;) {
      if (e?.shadowRoot) { const i = e.shadowRoot.elementFromPoint(x, y); if (i && i !== e) { e = i; continue; } }
      const d = e?.matches("iframe,frame") && inner(e);
      if (!d) return e;
      const b = place(e);
      const i = d.elementFromPoint(x - b.x - e.clientLeft, y - b.y - e.clientTop);
      if (!i) return e;
      x -= b.x + e.clientLeft; y -= b.y + e.clientTop;
      e = i;
    }
  };
  const up = e => e.parentElement || e.getRootNode()?.host || null;
  const holds = (a, b) => { for (; b; b = up(b)) if (a === b) return true; return false; };
  const useful = e => { for (; e; e = up(e)) if (e.matches(USE)) return e; return null; };

  const label = e => {
    const by = (e.getAttribute("aria-labelledby") || "").split(/\s+/).map(i => i && e.getRootNode().getElementById?.(i)?.textContent).filter(Boolean).join(" ");
    const field = editable(e) || e.matches("select,input[type=checkbox],input[type=radio],input[type=range],input[type=file]");
    return clean(by || e.getAttribute("aria-label") || (field ? [...(e.labels || [])].map(l => l.innerText).join(" ") || e.placeholder : e.matches("input") ? e.value || e.alt || e.type : e.innerText) ||
      e.title || e.querySelector?.("img[alt]:not([alt=''])")?.alt || e.querySelector?.("svg title")?.textContent || (field ? e.name : ""));
  };
  const kind = e => {
    const role = e.getAttribute("role");
    if (editable(e)) return "field";
    if (e.matches("select")) return "choice";
    if (e.matches("input[type=file]")) return "file field";
    if (e.matches("input[type=checkbox],input[type=radio]") || ["checkbox", "radio", "switch"].includes(role)) return e.type === "radio" || role === "radio" ? "option" : "checkbox";
    return e.matches("a[href]") && role !== "button" || role === "link" ? "link" : "button";
  };
  const describe = e => {
    const k = kind(e), name = label(e);
    let s = `${k}${name ? ` "${name}"` : ""}`;
    if (secret(e)) s += ", a password" + (e.value ? " (hidden)" : "");
    else if (k === "field") { const v = clean(e.value ?? e.innerText, 500); if (v && v !== name) s += ` = "${v}"`; }
    else if (k === "choice") s += ` = "${clean(e.selectedOptions[0]?.text, 80)}" of ${[...e.options].slice(0, 25).map(o => clean(o.text, 40)).join(" | ")}${e.options.length > 25 ? " | …" : ""}`;
    else if (k === "checkbox" || k === "option") s += (e.checked ?? e.getAttribute("aria-checked") === "true") ? ", on" : ", off";
    if (e.getAttribute("aria-selected") === "true") s += ", selected";
    if (e.getAttribute("aria-expanded")) s += e.getAttribute("aria-expanded") === "true" ? ", open" : ", closed";
    if (e.disabled || e.getAttribute("aria-disabled") === "true") s += ", disabled";
    return s;
  };

  const read = () => {
    nodes = [];
    const lines = [];
    const add = (e, s) => { if (nodes.length < MOST) { nodes.push(e); lines.push(`[${nodes.length}] ${s}`); } };
    const visit = root => {
      let text = "", from = null;
      const flush = () => { const t = clean(text, 600); if (t && from && there(place(from))) lines.push(t); text = ""; from = null; };
      const walk = n => {
        if (nodes.length >= MOST || lines.length > 3 * MOST) return;
        if (n.nodeType === 3) {
          if (n.data.trim() && shown(n.parentElement)) { from ||= n.parentElement; text += n.data; } else if (text) text += " ";
          return;
        }
        if (n.nodeType !== 1 || n.matches("script,style,noscript,template,head")) return;
        const style = n.ownerDocument.defaultView.getComputedStyle(n);
        // What is hidden can hold something that shows, but not what takes no place at all.
        if (style.display === "none" || +style.opacity <= .02) return;
        const block = !style.display.startsWith("inline");
        if (n.matches(USE)) {
          const b = place(n);
          // A whole card can be one link. Then what's in it is said too.
          if (shown(n) && there(b)) {
            flush();
            const x = Math.min(Math.max(b.x + b.w / 2, 0), innerWidth - 1), y = Math.min(Math.max(b.y + b.h / 2, 0), innerHeight - 1), top = at(x, y);
            add(n, describe(n) + (top && !holds(n, top) && !holds(top, n) && ![...(n.labels || [])].some(l => holds(l, top)) ? ", covered" : ""));
          }
          if (!n.querySelector(USE)) return;
        } else if (n.localName === "label" && n.control && shown(n.control)) {
          // The field says it.
          flush();
          for (const e of n.querySelectorAll(USE)) walk(e);
          return;
        } else if (n.matches("iframe,frame")) {
          flush();
          const d = inner(n);
          if (d?.body) visit(d.body);
          else if (there(place(n))) lines.push(`(a frame from ${(() => { try { return new URL(n.src).host; } catch { return "elsewhere"; } })()}: \`look\` shows it, and you click in it by x and y)`);
          return;
        } else if (n.matches("img,canvas,video") && there(place(n))) {
          const a = clean(n.alt || n.getAttribute("aria-label"), 200), b = place(n);
          if (a || b.w * b.h > 40000) { flush(); lines.push(`(${n.matches("img") ? "picture" : n.localName}${a ? `: ${a}` : ""})`); }
        }
        if (block) flush();
        if (/^H[1-6]$/.test(n.tagName)) text += "# ";
        for (const c of (n.shadowRoot || n).childNodes) walk(c.localName === "slot" && c.assignedNodes?.().length ? {nodeType: 0} : c);
        if (n.shadowRoot) for (const c of n.childNodes) walk(c);
        if (block) flush();
      };
      walk(root);
      flush();
    };
    if (document.body) visit(document.body);
    const e = document.scrollingElement || document.documentElement;
    return {title: clean(document.title, 150), url: location.href, lines, more: nodes.length >= MOST, top: Math.round(e.scrollTop), window: innerHeight, height: e.scrollHeight};
  };

  // Enter searches in some fields, and sends in others.
  const searches = e => {
    const f = e.form;
    return !e.matches("textarea") && !e.isContentEditable && (e.type === "search" || e.matches("[role=searchbox]") || !!e.closest("[role=search]") ||
      /search|query|^q$|find|cari/i.test([e.name, e.id, e.placeholder, e.getAttribute("aria-label"), f?.action && new URL(f.action, location).pathname].join(" ")));
  };
  const about = e => {
    const u = e && useful(e);
    return {label: u ? label(u) : "", link: !!u && kind(u) === "link", disabled: !!u?.disabled, file: !!u?.matches("input[type=file]")};
  };
  const node = n => { const e = nodes[n - 1]; if (!e) return {no: `there's no element ${n}. Numbers change with every answer`}; return e.isConnected ? {e} : {no: `element ${n} isn't on the page any more`}; };

  const active = () => { let a = document.activeElement; for (;;) { const i = a?.shadowRoot?.activeElement || a?.matches("iframe,frame") && inner(a)?.activeElement; if (!i) return a; a = i; } };

  self.ez = {
    read,
    secret: () => { const seek = d => [...d.querySelectorAll("input")].some(e => secret(e) && e.value) || [...d.querySelectorAll("iframe,frame")].some(f => inner(f) && seek(inner(f))); return seek(document); },
    point: n => {
      const {e, no} = node(n);
      if (no) return {no};
      let b = place(e);
      const mid = () => ({x: b.x + b.w / 2, y: b.y + b.h / 2});
      if (mid().x < 0 || mid().y < 0 || mid().x >= innerWidth || mid().y >= innerHeight) { e.scrollIntoView({block: "center", inline: "center", behavior: "instant"}); b = place(e); }
      let {x, y} = mid(), top = at(x, y);
      // Links over two lines have a hole in the middle.
      if (!holds(e, top)) { const r = e.getClientRects()[0], o = e.getBoundingClientRect(); if (r) { const x2 = b.x + r.left - o.left + r.width / 2, y2 = b.y + r.top - o.top + r.height / 2, t2 = at(x2, y2); if (holds(e, t2)) [x, y, top] = [x2, y2, t2]; } }
      const mine = holds(e, top) || [...(e.labels || [])].some(l => holds(l, top)) || top && holds(top, e) && !useful(top);
      return {...about(e), x, y, over: mine ? "" : clean(top?.innerText, 80) || top?.localName || "something"};
    },
    under: (x, y) => about(at(x, y)),
    field: n => {
      const e = n ? node(n).e : active();
      if (!e) return {no: n ? node(n).no : "no field is in use. Say which `element`"};
      if (secret(e)) return {secret: true};
      if (e.matches("select")) return {choice: true};
      if (!editable(e)) return {no: "that isn't a field you can type in"};
      if (e.disabled || e.readOnly) return {no: "that field can't be changed"};
      self.ezField = e;
      return {plain: !["date", "time", "month", "week", "datetime-local", "number"].includes(e.type), searches: searches(e)};
    },
    // For the user on the live page: what their keys go to. A list doesn't show in the picture, so they get it.
    using: () => {
      for (const i of document.querySelectorAll("input[type=password]")) secret(i);
      const e = active();
      if (!e || e.disabled || e.readOnly) return {};
      if (e.matches("select")) return {kind: "choice", now: e.selectedIndex, options: [...e.options].slice(0, 300).map(o => clean(o.text, 80))};
      return secret(e) ? {kind: "secret"} : editable(e) ? {kind: "text"} : {};
    },
    pick: i => {
      const e = active();
      if (!e?.matches("select") || !e.options[i]) return;
      e.selectedIndex = i;
      for (const k of ["input", "change"]) e.dispatchEvent(new Event(k, {bubbles: true}));
    },
    choose: (n, text) => {
      const e = node(n).e, t = clean(text).toLowerCase(), all = [...e.options];
      const o = all.find(o => clean(o.text).toLowerCase() === t) || all.find(o => clean(o.text).toLowerCase().includes(t)) || all.find(o => o.value === text);
      if (!o) return "there's no such choice";
      e.value = o.value;
      for (const k of ["input", "change"]) e.dispatchEvent(new Event(k, {bubbles: true}));
      return "";
    },
    focus: add => {
      const e = self.ezField;
      e.focus();
      if (e.isContentEditable) { const s = e.ownerDocument.getSelection(); s.selectAllChildren(e); if (add) s.collapseToEnd(); }
      else if (add) { const n = e.value.length; try { e.setSelectionRange(n, n); } catch { /* Some kinds have no cursor. */ } }
      else e.select?.();
    },
    set: text => {
      const e = self.ezField;
      Object.getOwnPropertyDescriptor(Object.getPrototypeOf(e), "value").set.call(e, text);
      for (const k of ["input", "change"]) e.dispatchEvent(new Event(k, {bubbles: true}));
    },
    value: () => { const e = self.ezField; return e?.isConnected ? e.value ?? e.innerText : null; },
    scroll: (to, n) => {
      let e = n ? node(n).e : at(innerWidth / 2, innerHeight / 2);
      const side = to === "left" || to === "right", page = document.scrollingElement || document.documentElement;
      const can = e => side ? e.scrollWidth > e.clientWidth + 4 : e.scrollHeight > e.clientHeight + 4;
      for (; e; e = up(e)) if (e !== page && can(e) && /auto|scroll/.test(getComputedStyle(e)[side ? "overflowX" : "overflowY"])) break;
      e ||= page;
      const was = [e.scrollLeft, e.scrollTop], w = e.clientWidth * .8, h = Math.min(e.clientHeight, innerHeight) * .8;
      const by = {down: [0, h], up: [0, -h], right: [w, 0], left: [-w, 0], top: [0, -1e9], bottom: [0, 1e9]}[to];
      e.scrollBy({left: by[0], top: by[1], behavior: "instant"});
      return was[0] !== e.scrollLeft || was[1] !== e.scrollTop;
    },
    state: () => [document.readyState, document.body?.getElementsByTagName("*").length || 0, document.body?.textContent.length || 0].join(),
  };
})();
