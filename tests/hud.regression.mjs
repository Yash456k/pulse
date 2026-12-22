#!/usr/bin/env node
// Compact Playwright-core regression & layout-shift suite for Pulse HUD (dist/).
// Uses /usr/bin/google-chrome, synthetic Tauri v2 IPC mock, and page.route (no server).
// Usage: node tests/hud.regression.mjs [--json FILE] [--baseline FILE] [--filter PAT]

import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { chromium } from "playwright-core";
import { voiceTests } from "./voice.cases.mjs";

const DIST = path.resolve(process.env.HUD_DIST || path.join(path.dirname(fileURLToPath(import.meta.url)), "..", "dist"));
const ORIGIN = "http://hud.local";
const VP = { width: 316, height: 380 };
const HIT_PAD = 4; // matches src-tauri/src/geometry.rs
const MIME = { ".html": "text/html", ".js": "application/javascript", ".css": "text/css", ".svg": "image/svg+xml", ".png": "image/png", ".json": "application/json" };

const r2 = (n) => Math.round(n * 100) / 100;
const r4 = (n) => Math.round(n * 10000) / 10000;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const center = (b) => ({ x: b.left + b.width / 2, y: b.top + b.height / 2 });
function assertCentered(box, edge) {
  const vertical = edge === "left" || edge === "right";
  const middle = vertical ? center(box).y : center(box).x;
  assert.equal(middle, (vertical ? VP.height : VP.width) / 2, `${edge} center`);
}
const anchorDist = (b, e) => (e === "top" ? Math.abs(b.top) : e === "bottom" ? Math.abs(VP.height - b.bottom) : e === "left" ? Math.abs(b.left) : Math.abs(VP.width - b.right));
const overflowPx = (b) => Math.max(0, -b.left, -b.top, b.right - VP.width, b.bottom - VP.height);
const hitErr = (h, b) => (!h || !b ? Infinity : Math.max(Math.abs(h.x - b.left), Math.abs(h.y - b.top), Math.abs(h.width - b.width), Math.abs(h.height - b.height)));
const hitContains = (h, x, y) => Boolean(h && x >= h.x - HIT_PAD && x <= h.x + h.width + HIT_PAD && y >= h.y - HIT_PAD && y <= h.y + h.height + HIT_PAD);
const hudBox = (s) => (s.view === "card" ? s.panel : s.handle || s.capsule) || s.surface;

const mkThread = (o = {}) => ({
  id: "synth-1", projectId: "p1", projectTitle: "Synthetic Repo", title: "Synthetic Alpha",
  status: "idle", waiting: false, running: false, pendingRequestKind: null, lastError: null,
  latestMessage: null, latestMessageRole: null, updatedAt: new Date(Date.now() - 300_000).toISOString(),
  workingSince: null, pinned: false, ...o,
});
const mkThreads = (now = Date.now()) => [
  mkThread({ id: "synth-live-1", title: "Synthetic Alpha Runner", status: "running", running: true, workingSince: new Date(now - 8_000).toISOString(), updatedAt: new Date(now - 1_000).toISOString() }),
  mkThread({ id: "synth-wait-2", title: "Synthetic Beta Approval", status: "waiting", waiting: true, workingSince: new Date(now - 75_000).toISOString(), updatedAt: new Date(now - 2_000).toISOString() }),
  mkThread({ id: "synth-recent-3", title: "Synthetic Gamma Refactor", updatedAt: new Date(now - 12 * 60_000).toISOString() }),
  mkThread({ id: "synth-recent-4", title: "Synthetic Delta Cleanup With Long Truncated Title", updatedAt: new Date(now - 3 * 3600_000).toISOString() }),
];
const mkVoice = (o = {}) => ({
  models: [["parakeet", "Parakeet"], ["cohere", "Cohere"], ["nano", "Nano"], ["qwen", "Qwen"]].map(([id, name], i) => ({ id, name, bytes: (i + 1) * 200_000_000, installed: i < 2 })),
  mics: [{ id: "default", name: "Synthetic default" }, { id: "synth-mic", name: "Synthetic USB mic" }],
  transcripts: { parakeet: "synthetic parakeet words", cohere: "synthetic cohere words" },
  elapsed: { parakeet: 123, cohere: 456 }, durationMs: 1800, shortcutReady: true,
  fail: {}, hold: [], pasteLands: true, recording: false, clip: null, clipSeq: 0, heard: [], ...o,
});
const mkInit = ({ config = {}, t3 = {}, voice = {} } = {}) => {
  const cfg = { t3BaseUrl: "http://127.0.0.1:0/t3", pinnedThreadId: null, edge: "bottom", edgeOffset: null, windowPos: null, paired: true, ...config };
  return { config: cfg, t3: { paired: cfg.paired, connected: true, baseUrl: cfg.t3BaseUrl, pinnedThreadId: null, threads: mkThreads(), projects: [{ id: "p1", title: "Synthetic Repo" }], error: null, ...t3 }, voice: mkVoice(voice) };
};

function initTauriBridge(initial) {
  const clone = (v) => (v === undefined ? undefined : JSON.parse(JSON.stringify(v)));
  const cbs = new Map(), listeners = new Map(), nodeIds = new WeakMap();
  let cbSeq = 1, evSeq = 1, nSeq = 1, sampling = false;
  const st = { ...clone(initial), calls: [], hitRects: [], lastHitRect: null, drag: { edge: "right", edgeOffset: 190, delayMs: 60 }, shifts: [], frames: [] };
  const nid = (el) => (!el ? null : nodeIds.get(el) || (nodeIds.set(el, nSeq), nSeq++));
  const box = (el) => { if (!el) return null; const r = el.getBoundingClientRect(); return { left: +r.left.toFixed(2), top: +r.top.toFixed(2), right: +r.right.toFixed(2), bottom: +r.bottom.toFixed(2), width: +r.width.toFixed(2), height: +r.height.toFixed(2) }; };
  const emit = (ev, payload) => { for (const [id, cbId] of Array.from(listeners.get(ev)?.entries() || [])) { const c = cbs.get(cbId); if (c) { if (c.once) cbs.delete(cbId); c.fn({ event: ev, id, payload: clone(payload) }); } } };
  // Native voice stand-in. It enforces the IPC contract: one recording at a time,
  // one clip in memory, and no transcription without a clip. `fail` maps a command
  // to an error, `hold` lists commands that wait for release().
  const v = st.voice, held = [];
  const VOICE = {
    voice_mics: () => v.mics,
    voice_nano_ready: () => false,
    voice_models: () => v.models,
    voice_shortcut_ready: () => v.shortcutReady,
    voice_get_shortcut: () => ({ shortcut: v.shortcut ?? "Ctrl+Alt", ready: v.shortcutReady, platform: v.platform }),
    voice_capture_shortcut: ({active}) => { v.capturingShortcut = active; },
    voice_set_shortcut: ({shortcut}) => {
      v.shortcut = shortcut;
      return {shortcut, ready: true};
    },
    voice_begin: () => { if (v.recording) throw "Already recording"; v.recording = true; v.clip = null; return null; },
    voice_end: () => { if (!v.recording) throw "Not recording"; v.recording = false; v.clip = ++v.clipSeq; return { durationMs: v.durationMs }; },
    voice_cancel: () => { v.recording = false; v.clip = null; return null; },
    voice_transcribe: ({ model }) => {
      if (!v.clip) throw "No recording in memory";
      v.heard.push({ model, clip: v.clip });
      return { text: v.transcripts[model] ?? `synthetic ${model} words`, elapsedMs: v.elapsed[model] ?? 50, backend: "synthetic" };
    },
    voice_deliver: ({ destination }) => ((destination === "paste" || destination === "auto") && v.pasteLands ? "pasted" : "copied"),
    voice_download: ({ id }) => { if (v.dropped === id) throw "Download canceled"; const m = v.models.find((x) => x.id === id); if (m) m.installed = true; return null; },
    voice_cancel_download: ({ id }) => { v.dropped = id; return null; }, voice_unload: () => null, quit_pulse: () => null,
  };
  async function voiceInvoke(cmd, args) {
    if (v.hold.includes(cmd)) await new Promise((resolve) => held.push({ cmd, resolve }));
    if (v.fail[cmd]) throw v.fail[cmd];
    return clone(VOICE[cmd](args));
  }
  window.isTauri = true;
  window.__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener: (ev, id) => listeners.get(ev)?.delete(id) };
  window.__TAURI_INTERNALS__ = {
    transformCallback: (fn, once = false) => { const id = cbSeq++; cbs.set(id, { fn, once }); return id; },
    unregisterCallback: (id) => cbs.delete(id),
    convertFileSrc: (p, proto = "asset") => `${proto}://localhost/${encodeURIComponent(p)}`,
    async invoke(cmd, args = {}) {
      if (cmd === "plugin:event|listen") { const id = evSeq++; (listeners.get(args.event) || listeners.set(args.event, new Map()).get(args.event)).set(id, args.handler); return id; }
      if (cmd === "plugin:event|unlisten") { listeners.get(args.event)?.delete(args.eventId); return null; }
      if (cmd === "plugin:event|emit" || cmd === "plugin:event|emit_to") { emit(args.event, args.payload); return null; }
      st.calls.push({ cmd, args: clone(args) });
      if (Object.hasOwn(VOICE, cmd)) return voiceInvoke(cmd, args);
      if (cmd === "get_initial_state") return clone({ config: st.config, t3: st.t3 });
      if (cmd === "set_hit_rect") { st.lastHitRect = clone(args?.rect ?? null); st.hitRects.push(st.lastHitRect); return null; }
      if (cmd === "start_pill_drag") { await new Promise((r) => setTimeout(r, st.drag.delayMs)); Object.assign(st.config, { edge: st.drag.edge, edgeOffset: st.drag.edgeOffset }); emit("hud:config", st.config); return null; }
      if (cmd === "open_t3_thread" && args.threadId === "no-app") throw "Could not open T3 Code.";
      if (cmd === "t3_pair") {
        const raw = String(args?.input || "").trim();
        const srv = String(args?.serverUrl || "").trim();
        const isLink = raw.includes("://") || raw.includes("#") || raw.includes("?");
        if (!raw) throw "Paste a T3 pairing link or code.";
        if (raw.toLowerCase().startsWith("bad")) throw "Invalid synthetic code";
        if (isLink) {
          if (raw.toLowerCase().includes("bad")) throw "Invalid synthetic link";
          try {
            const u = new URL(raw.includes("://") ? raw : `https://${raw}`);
            const hostParam = u.searchParams.get("host");
            if (hostParam) {
              const hu = new URL(hostParam.includes("://") ? hostParam : `https://${hostParam}`);
              st.config.t3BaseUrl = hu.origin;
            } else if (u.protocol === "http:" || u.protocol === "https:") {
              st.config.t3BaseUrl = u.origin;
            }
          } catch {
            throw "Invalid synthetic link";
          }
        } else {
          const resolved = srv || st.config.t3BaseUrl;
          if (!resolved) throw "Enter a T3 server URL to pair with a code.";
          st.config.t3BaseUrl = resolved.replace(/\/+$/, "");
        }
        st.config.paired = true;
        st.t3.paired = true;
        st.t3.baseUrl = st.config.t3BaseUrl;
        emit("hud:config", st.config);
        return clone(st.config);
      }
      if (cmd === "t3_thread_choices") return clone(st.choices ?? [{id:"older", title:"Earlier proposal", projectId:"p1", groupName:"Backlog", section:"settled"}]);
      if (cmd === "t3_send_prompt") return String(args?.text || "").startsWith("FAIL:") ? { ok: false, threadId: null, error: "Synthetic send failure" } : { ok: true, threadId: args?.threadId || "synth-new", error: null };
      return null;
    },
  };
  new PerformanceObserver((l) => { for (const e of l.getEntries()) st.shifts.push({ value: e.value, hadRecentInput: Boolean(e.hadRecentInput) }); }).observe({ type: "layout-shift", buffered: true });

  const snap = () => {
    const shell = document.querySelector(".shell[data-view]");
    const legacy = !shell ? (document.querySelector(".surface") || document.getElementById("root")?.firstElementChild) : null;
    const cls = (shell || legacy)?.className || "";
    const view = shell?.dataset.view || (/\bcard\b/.test(cls) ? "card" : /\bpeek\b/.test(cls) ? "peek" : "notch");
    const edge = shell?.dataset.edge || ["top", "bottom", "left", "right"].find((e) => new RegExp(`\\b${e}\\b`).test(cls)) || st.config.edge;
    const isCard = view === "card";
    const panel = isCard ? (document.querySelector('section.panel[data-state="open"]') || document.querySelector("section.panel")) : null;
    const handle = !isCard ? document.querySelector(view === "notice" ? ".notification" : "button.handle") : null;
    const surface = (shell ? (isCard ? panel : handle) : legacy) || document.querySelector(".surface");
    const capsule = shell?.querySelector(".skin-border") || handle?.querySelector(".capsule");
    const clip = capsule && getComputedStyle(capsule).clipPath;
    const active = panel || handle;
    const composer = isCard ? panel?.querySelector('input[aria-label="Ask T3"]') : null;
    const pairInput = isCard ? panel?.querySelector('input[aria-label="Paste T3 link or code"]') : null;
    const serverInput = isCard ? panel?.querySelector('input[aria-label="T3 server URL"]') : null;
    const pairBtn = isCard ? panel?.querySelector('.pair button[type="submit"]') : null;
    return {
      view, edge, surface: box(surface), panel: box(panel), handle: box(handle), capsule: box(capsule), visual: box(panel || handle || surface), clip,
      capsuleId: nid(capsule), brand: panel?.querySelector(".brand strong")?.textContent?.trim() || null,
      header: box(panel?.querySelector("header")), collapseBtn: box(panel?.querySelector('button[aria-label="Collapse"]')),
      composer: box(composer), composerFocused: Boolean(composer && document.activeElement === composer), composerVal: composer?.value ?? null,
      pairInput: box(pairInput), serverInput: box(serverInput), pairDisabled: pairBtn ? Boolean(pairBtn.disabled) : null,
      title: box(active?.querySelector(".title")), timer: box(active?.querySelector(".timer, .age")),
      alert: active?.querySelector('[role="alert"]')?.textContent?.trim() || null, empty: active?.querySelector(".empty")?.textContent?.trim() || null,
      liveCount: panel ? panel.querySelectorAll(".live-row").length : 0,
      recentCount: panel ? panel.querySelectorAll(".row:not(.live-row)").length : 0,
      rows: panel ? Array.from(panel.querySelectorAll(".row")).map(box) : [],
      activeTag: document.activeElement?.tagName?.toLowerCase() || "", lastHitRect: clone(st.lastHitRect),
    };
  };
  window.__HUD__ = {
    emit, snap,
    setConfig: (p) => { Object.assign(st.config, clone(p)); emit("hud:config", st.config); },
    setChoices: rows => { st.choices = clone(rows); },
    setT3: (p) => { Object.assign(st.t3, clone(p)); emit("t3:state", st.t3); },
    setVoice: (p) => Object.assign(v, clone(p)),
    voice: () => clone({ shortcut: v.shortcut, capturingShortcut: v.capturingShortcut, recording: v.recording, clip: v.clip, heard: v.heard }),
    release: (cmd) => { v.hold = v.hold.filter((c) => c !== cmd); for (const h of held.splice(0)) h.cmd === cmd ? h.resolve() : held.push(h); },
    setDrag: (p) => Object.assign(st.drag, clone(p)),
    calls: (cmd) => clone(cmd ? st.calls.filter((c) => c.cmd === cmd) : st.calls),
    hitCount: () => st.hitRects.length, clearHits: () => { st.hitRects.length = 0; },
    shifts: () => clone(st.shifts), resetShifts: () => { st.shifts.length = 0; },
    startFrames() {
      st.frames = [];
      sampling = true;
      function capture() {
        if (!sampling) return;
        const { view, surface, visual, clip, composer } = snap();
        st.frames.push({ view, surface, visual, clip, composer });
        requestAnimationFrame(capture);
      }
      requestAnimationFrame(capture);
    },
    stopFrames: () => { sampling = false; return clone(st.frames); },
  };
}

export async function openHud(browser, overrides = {}, context = {}) {
  const ctx = await browser.newContext({ viewport: VP, ...context });
  const page = await ctx.newPage();
  const errors = [];
  page.on("pageerror", (e) => errors.push(String(e)));
  page.on("console", (m) => { if (m.type() === "error") errors.push(m.text()); });
  await page.route("**/*", async (route) => {
    if (new URL(route.request().url()).origin !== ORIGIN) return route.abort();
    const rel = new URL(route.request().url()).pathname.replace(/^\/+/, "") || "index.html";
    const file = path.resolve(DIST, rel);
    if (!file.startsWith(DIST + path.sep) || !fs.existsSync(file)) return route.fulfill({ status: 404, body: "Not found" });
    await route.fulfill({ status: 200, contentType: MIME[path.extname(file)] || "application/octet-stream", body: fs.readFileSync(file) });
  });
  await page.addInitScript(initTauriBridge, mkInit(overrides));
  await page.goto(`${ORIGIN}/`);
  await page.waitForFunction(() => window.__HUD__?.calls("get_initial_state").length > 0 && window.__HUD__?.snap().lastHitRect !== null, null, { timeout: 5000 });
  await sleep(410);
  const snap = () => page.evaluate(() => window.__HUD__.snap());
  const emit = (ev, p) => page.evaluate(([e, d]) => window.__HUD__.emit(e, d), [ev, p]);
  const waitView = (v, timeout = 2500) => page.waitForFunction((want) => window.__HUD__.snap().view === want, v, { timeout });
  const collapse = async () => { await emit("hud:action", { action: "collapse" }); await waitView("notch"); await page.mouse.move(158, 190); await emit("hud:hover", { inside: false }); await sleep(220); };
  const close = async () => { assert.deepEqual(errors, [], `Runtime/console errors: ${errors.join("; ")}`); await ctx.close(); };
  return { page, snap, emit, waitView, collapse, close };
}

function summarize(shifts, frames, edge, settledAnchor) {
  let uninput = 0, all = 0, driftFrames = 0, maxDrift = 0, maxOverflow = 0;
  for (const s of shifts) { all += s.value; if (!s.hadRecentInput) uninput += s.value; }
  for (const f of frames) {
    if (f.surface) { const d = Math.abs(anchorDist(f.surface, edge) - (settledAnchor ?? (f.view === "card" ? 4 : 0))); maxDrift = Math.max(maxDrift, d); if (d > 1.5) driftFrames++; }
    if (f.visual) maxOverflow = Math.max(maxOverflow, overflowPx(f.visual));
  }
  return { uninput: r4(uninput), all: r4(all), driftFrames, maxDrift: r2(maxDrift), maxOverflow: r2(maxOverflow) };
}

const TESTS = [
  ["T01 All states center on the selected edge and ignore old drop offsets", async (browser, M) => {
    let maxAnchor = 0, maxOv = 0, maxHit = 0;
    for (const edge of ["top", "bottom", "left", "right"]) {
      const h = await openHud(browser, { config: { edge, edgeOffset: null, paired: true } });
      try {
        await h.collapse();
        const n = await h.snap(), nb = hudBox(n);
        assert.equal(n.edge, edge);
        assert.ok(edge === "left" || edge === "right" ? nb.height > nb.width : nb.width > nb.height, `${edge} notch orientation`);
        await h.page.mouse.move(...Object.values(center(nb))); await h.waitView("peek"); await sleep(260);
        const p = await h.snap();
        await h.page.mouse.click(...Object.values(center(hudBox(p)))); await h.waitView("card"); await sleep(260);
        const c = await h.snap();
        for (const s of [n, p, c]) {
          const b = hudBox(s);
          assertCentered(b, edge);
          maxAnchor = Math.max(maxAnchor, anchorDist(b, edge)); maxOv = Math.max(maxOv, overflowPx(b)); maxHit = Math.max(maxHit, hitErr(s.lastHitRect, b));
          assert.ok(anchorDist(b, edge) <= 4 && overflowPx(b) <= 1.5 && hitErr(s.lastHitRect, b) <= 2, `${edge}/${s.view} geometry/hitRect`);
        }
        await h.collapse();
        for (const edgeOffset of [12, 36, 999]) {
          await h.page.evaluate(([e, o]) => window.__HUD__.setConfig({ edge: e, edgeOffset: o }), [edge, edgeOffset]);
          await sleep(80);
          const s = await h.snap(), b = hudBox(s);
          assertCentered(b, edge);
          assert.ok(anchorDist(b, edge) <= 4 && overflowPx(b) <= 1.5 && hitErr(s.lastHitRect, b) <= 2, `${edge} offset=${edgeOffset}`);
        }
      } finally { await h.close(); }
    }
    M.edgeAnchors = { maxAnchorDistPx: r2(maxAnchor), maxOverflowPx: r2(maxOv), maxHitErrPx: r2(maxHit) };
  }],

  ["T02 Pairing by link or code + server URL, remembered endpoint, empty/offline states, and unlink", async (browser) => {
    const h = await openHud(browser, { config: { paired: false, t3BaseUrl: "" }, t3: { paired: false, connected: false, baseUrl: "", threads: [] } });
    try {
      let s = await h.snap();
      assert.equal(s.view, "card"); assert.equal(s.brand, "Pulse");
      assert.ok(s.pairInput); assert.equal(s.serverInput, null, "compact first-run hides server input");
      assert.ok(s.panel.height <= 146, `first-run card should be compact, got ${s.panel.height}px`);
      assert.equal(s.pairDisabled, true); assert.equal(s.composer, null);
      const firstRunText = await h.page.locator(".panel").innerText();
      assert.doesNotMatch(firstRunText, /https?:\/\/|\.ts\.net|T3 Pulse/i, "no default host or legacy branding on first run");
      await h.page.mouse.move(158, 190); await h.emit("hud:hover", { inside: false });
      await sleep(3300); assert.equal((await h.snap()).view, "card", "unpaired card must not auto-collapse");

      // Typing a bare code reveals the server URL field.
      const pairInp = h.page.locator('input[aria-label="Paste T3 link or code"]');
      const serverInp = h.page.locator('input[aria-label="T3 server URL"]');
      await pairInp.fill("bad-code");
      await serverInp.waitFor({ state: "visible" });
      await h.page.keyboard.press("Enter");
      await h.page.waitForFunction(() => Boolean(window.__HUD__.snap().alert), null, { timeout: 2500 });
      assert.equal((await h.page.evaluate(() => window.__HUD__.calls("t3_pair"))).length, 0, "code without server URL should not invoke t3_pair");

      // Provide server URL + bad code -> invokes t3_pair with { input, serverUrl } and shows error without overlap.
      await serverInp.fill("https://t3.example.com:8451");
      await h.page.keyboard.press("Enter");
      await h.page.waitForFunction(() => window.__HUD__.calls("t3_pair").length === 1, null, { timeout: 2500 });
      assert.deepEqual((await h.page.evaluate(() => window.__HUD__.calls("t3_pair")))[0].args, {
        input: "bad-code",
        serverUrl: "https://t3.example.com:8451",
      });
      await h.page.waitForFunction(() => /Invalid synthetic code/.test(window.__HUD__.snap().alert || ""), null, { timeout: 2500 });
      const srvBox = await serverInp.boundingBox();
      const alertBox = await h.page.locator('.panel [role="alert"]').boundingBox();
      assert.ok(srvBox && alertBox && alertBox.y >= srvBox.y + srvBox.height, "error must not overlap server input");

      // Pasting a full T3 pairing link hides the server field and submits without serverUrl.
      await pairInp.fill("  https://link.example.com:8451/pair#token=synth-link  ");
      await serverInp.waitFor({ state: "hidden" });
      await h.page.keyboard.press("Enter");
      await h.page.waitForFunction(() => Boolean(window.__HUD__.snap().composer), null, { timeout: 2500 });
      assert.deepEqual((await h.page.evaluate(() => window.__HUD__.calls("t3_pair")))[1].args, {
        input: "https://link.example.com:8451/pair#token=synth-link",
      });

      await h.page.evaluate(() => window.__HUD__.setT3({ paired: true, connected: false, error: null, threads: [] }));
      await sleep(60); assert.match((await h.snap()).empty || "", /Connecting|offline/i);
      await h.page.evaluate(() => window.__HUD__.setT3({ paired: true, connected: false, error: "Synthetic offline", threads: [] }));
      await sleep(60); assert.match((await h.snap()).alert || "", /Synthetic offline/);
      await h.page.evaluate(() => window.__HUD__.setT3({ paired: true, connected: true, error: null, threads: [] }));
      await sleep(60); assert.match((await h.snap()).empty || "", /No active threads/i);
      await h.page.evaluate((t) => window.__HUD__.setT3({ paired: true, connected: true, error: null, threads: t }), mkThreads());
      await sleep(80); s = await h.snap();
      assert.equal(s.liveCount, 2); assert.equal(s.recentCount, 2); assert.ok(hitErr(s.lastHitRect, hudBox(s)) <= 2);

      // Unlink remembers the previous endpoint and pre-fills it when pairing by code.
      await h.page.evaluate(() => { window.__HUD__.setConfig({ paired: false }); window.__HUD__.setT3({ paired: false, threads: [] }); });
      await h.page.waitForFunction(() => Boolean(window.__HUD__.snap().pairInput), null, { timeout: 2500 });
      await h.page.getByRole("button", { name: "link.example.com:8451" }).waitFor({ state: "visible" });
      await pairInp.fill("  synth-valid-token  ");
      await serverInp.waitFor({ state: "visible" });
      assert.equal(await serverInp.inputValue(), "https://link.example.com:8451");
      await h.page.keyboard.press("Enter");
      await h.page.waitForFunction(() => Boolean(window.__HUD__.snap().composer), null, { timeout: 2500 });
      assert.deepEqual((await h.page.evaluate(() => window.__HUD__.calls("t3_pair")))[2].args, {
        input: "synth-valid-token",
        serverUrl: "https://link.example.com:8451",
      });
    } finally { await h.close(); }
  }],

  ["T03 Open/close/hover, side-edge peek containment, thread open, and no accidental reopen", async (browser, M) => {
    for (const edge of ["left", "right"]) {
      const h = await openHud(browser, { config: { edge, paired: true } });
      try {
        await h.collapse();
        const nb = hudBox(await h.snap());
        for (const y of [nb.top + 8, nb.top + nb.height / 2, nb.bottom - 8]) {
          await h.collapse();
          await h.page.mouse.move(nb.left + nb.width / 2, y); await h.waitView("peek"); await sleep(100);
          assert.ok(hitContains((await h.snap()).lastHitRect, nb.left + nb.width / 2, y), `${edge} peek missed cursor at y=${y}`);
        }
      } finally { await h.close(); }
    }
    const h = await openHud(browser, { config: { edge: "bottom", paired: true } });
    try {
      await h.collapse();
      const nc = center(hudBox(await h.snap()));
      await h.page.mouse.move(nc.x, nc.y); await h.waitView("peek"); await sleep(120);
      await h.page.mouse.click(...Object.values(center(hudBox(await h.snap())))); await h.waitView("card"); await sleep(470);
      await h.page.mouse.click(...Object.values(center((await h.snap()).collapseBtn))); await h.waitView("notch");

      await h.emit("hud:action", { action: "open_card" }); await h.waitView("card"); await sleep(470);
      await h.page.mouse.click(...Object.values(center((await h.snap()).rows[0]))); await h.waitView("notch");
      assert.equal((await h.page.evaluate(() => window.__HUD__.calls("open_t3_thread")))[0].args.threadId, "synth-wait-2");

      await h.emit("hud:action", { action: "open_card" }); await h.waitView("card");
      await h.emit("hud:action", { action: "collapse" }); await h.waitView("notch");
      await sleep(80); await h.emit("hud:action", { action: "toggle" }); await sleep(90);
      assert.equal((await h.snap()).view, "notch", "toggle <350ms after outside-click collapse must stay collapsed");
      await sleep(320); await h.emit("hud:action", { action: "toggle" }); await h.waitView("card");

      await h.page.mouse.move(nc.x, nc.y);
      await h.page.keyboard.press("Escape"); await h.waitView("notch"); await sleep(180);
      assert.equal((await h.snap()).view, "notch");
      await h.page.mouse.move(nc.x + 1, nc.y); await sleep(120);
      M.postEscapeMicroMoveView = (await h.snap()).view;
    } finally { await h.close(); }
  }],

  ["T04 Drag threshold, header button exclusion, edge snap, and post-drag cooldown", async (browser) => {
    const h = await openHud(browser, { config: { edge: "bottom", paired: true } });
    try {
      await h.collapse();
      await h.page.mouse.move(...Object.values(center(hudBox(await h.snap())))); await h.waitView("peek"); await sleep(120);
      const pc = center(hudBox(await h.snap()));
      await h.page.mouse.move(pc.x, pc.y); await h.page.mouse.down(); await h.page.mouse.move(pc.x + 2, pc.y + 1); await h.page.mouse.up();
      await h.waitView("card");
      assert.equal(await h.page.evaluate(() => window.__HUD__.calls("start_pill_drag").length), 0, "<=4px move must not drag");

      await sleep(450);
      const cb = center((await h.snap()).collapseBtn);
      await h.page.mouse.move(cb.x, cb.y); await h.page.mouse.down(); await h.page.mouse.move(cb.x - 18, cb.y); await h.page.mouse.up();
      assert.equal(await h.page.evaluate(() => window.__HUD__.calls("start_pill_drag").length), 0, "header button must not drag");

      await h.page.evaluate(() => window.__HUD__.setDrag({ edge: "right", edgeOffset: 352, delayMs: 60 }));
      const hdr = (await h.snap()).header;
      await h.page.mouse.move(hdr.left + 40, hdr.top + hdr.height / 2);
      await h.page.mouse.down(); await h.page.mouse.move(hdr.left + 60, hdr.top + hdr.height / 2 + 12); await h.page.mouse.up();
      await h.page.waitForFunction(() => { const s = window.__HUD__.snap(); return s.edge === "right" && s.view === "notch"; }, null, { timeout: 3000 });
      assert.equal(await h.page.evaluate(() => window.__HUD__.calls("start_pill_drag").length), 1);

      const right = hudBox(await h.snap());
      assertCentered(right, "right");
      const rnc = center(right);
      await h.page.mouse.move(rnc.x, rnc.y); await h.page.mouse.click(rnc.x, rnc.y); await sleep(100);
      assert.equal((await h.snap()).view, "notch", "post-drag cooldown must suppress reopen");

      await sleep(700);
      await h.page.evaluate(() => window.__HUD__.setDrag({ edge: "top", edgeOffset: 18, delayMs: 50 }));
      await h.page.mouse.move(rnc.x, rnc.y); await h.page.mouse.down(); await h.page.mouse.move(rnc.x - 18, rnc.y - 12); await h.page.mouse.up();
      await h.page.waitForFunction(() => { const s = window.__HUD__.snap(); return s.edge === "top" && s.view === "notch"; }, null, { timeout: 3000 });
      const top = await h.snap();
      assertCentered(hudBox(top), "top");
      assert.ok(anchorDist(hudBox(top), "top") <= 4 && hitErr(top.lastHitRect, hudBox(top)) <= 2);
    } finally { await h.close(); }
  }],

  ["T05 3s auto-collapse, hover hold, typing guard, and outside-click collapse", async (browser, M) => {
    const h = await openHud(browser, { config: { edge: "bottom", paired: true } });
    try {
      if ((await h.snap()).view !== "peek") { await h.page.mouse.move(...Object.values(center(hudBox(await h.snap())))); await h.waitView("peek"); }
      await h.page.mouse.move(158, 190); await h.emit("hud:hover", { inside: false });
      const t0 = Date.now();
      await h.waitView("notch", 600); const peekMs = Date.now() - t0;

      await h.emit("hud:action", { action: "open_card" }); await h.waitView("card");
      await h.page.mouse.move(...Object.values(center(hudBox(await h.snap())))); await h.emit("hud:hover", { inside: true });
      await sleep(3350); assert.equal((await h.snap()).view, "card", "hover must hold card open");

      await h.page.locator('input[aria-label="Ask T3"]').click();
      await h.page.mouse.move(158, 190); await h.emit("hud:hover", { inside: false });
      await sleep(1800); await h.page.keyboard.type("a"); await sleep(1800);
      assert.equal((await h.snap()).view, "card", "typing must reset 3s timer");
      const t1 = Date.now(); await h.waitView("notch", 3600);
      M.autoCollapse = { peekMs, cardAfterTypeMs: Date.now() - t1 };

      await h.emit("hud:action", { action: "quick_command" }); await h.waitView("card");
      assert.equal((await h.snap()).composerFocused, true);
      await h.emit("hud:action", { action: "collapse" }); await h.waitView("notch");
      assert.notEqual((await h.snap()).activeTag, "input", "outside-click collapse must blur input");
    } finally { await h.close(); }
  }],

  ["T06 Timer ticks and live list updates: CLS, anchor drift, and jitter", async (browser, M) => {
    const hp = await openHud(browser, { config: { edge: "bottom", paired: true } });
    let titleJitter = 0, surfaceJitter = 0, timerHitCalls = 0;
    try {
      await hp.emit("hud:action", { action: "open_card" }); await hp.waitView("card");
      await hp.emit("hud:hover", { inside: true }); await sleep(470);
      await hp.page.evaluate(() => { window.__HUD__.resetShifts(); window.__HUD__.clearHits(); });
      const titleWs = [], surfXs = [];
      for (const sec of [5, 59, 60, 754, 5025, 45296]) {
        await hp.page.evaluate((t) => window.__HUD__.setT3({ threads: [t] }), mkThread({ id: "synth-live-1", title: "Synthetic Alpha Runner", status: "running", running: true, workingSince: new Date(Date.now() - sec * 1000).toISOString() }));
        await sleep(60); const s = await hp.snap();
        assert.ok(s.title?.width && s.timer?.width, "Missing title or timer"); titleWs.push(s.title.width); if (s.surface) surfXs.push(s.surface.left);
      }
      titleJitter = titleWs.length > 1 ? r2(Math.max(...titleWs) - Math.min(...titleWs)) : 0;
      surfaceJitter = surfXs.length > 1 ? r2(Math.max(...surfXs) - Math.min(...surfXs)) : 0;
      timerHitCalls = await hp.page.evaluate(() => window.__HUD__.hitCount());
      assert.equal(timerHitCalls, 0, "Timer changes must not resize the hit area");
      assert.ok(surfaceJitter <= 1, `card jittered ${surfaceJitter}px`);
    } finally { await hp.close(); }

    let uninputCls = 0, allCls = 0, driftFrames = 0, maxDrift = 0, maxOv = 0;
    for (const edge of ["bottom", "top", "left", "right"]) {
      const h = await openHud(browser, { config: { edge, paired: true }, t3: { threads: [] } });
      try {
        await h.emit("hud:action", { action: "open_card" }); await h.waitView("card");
        await h.emit("hud:hover", { inside: true }); await sleep(260);
        const baseAnchor = anchorDist(hudBox(await h.snap()), edge);
        await h.page.evaluate(() => { window.__HUD__.resetShifts(); window.__HUD__.startFrames(); });
        const now = Date.now();
        for (const threads of [[], [mkThread({ id: "l1", title: "Synthetic Job One", running: true, status: "running", workingSince: new Date(now - 5000).toISOString() })], mkThreads(now), [mkThread({ id: "l1", title: "Synthetic Job One", waiting: true, status: "waiting", workingSince: new Date(now - 5025_000).toISOString() }), mkThread({ id: "r1", title: "Synthetic Recent" })], []]) {
          await h.page.evaluate((t) => window.__HUD__.setT3({ threads: t }), threads);
          await h.emit("t3:event", { kind: "started", threadId: "l1", title: "Synthetic Job One", detail: "tick", tone: "info" });
          await sleep(100);
        }
        const st = summarize(await h.page.evaluate(() => window.__HUD__.shifts()), await h.page.evaluate(() => window.__HUD__.stopFrames()), edge, baseAnchor);
        const settled = await h.snap();
        assert.ok(anchorDist(hudBox(settled), edge) <= 4 && hitErr(settled.lastHitRect, hudBox(settled)) <= 2, `${edge} settled geometry`);
        uninputCls += st.uninput; allCls += st.all; driftFrames += st.driftFrames; maxDrift = Math.max(maxDrift, st.maxDrift); maxOv = Math.max(maxOv, st.maxOverflow);
      } finally { await h.close(); }
    }
    M.liveList = { uninputCls: r4(uninputCls), allCls: r4(allCls), driftFrames, maxDriftPx: r2(maxDrift), maxOverflowPx: r2(maxOv), titleJitterPx: titleJitter, timerHitCalls };
  }],

  ["T07 Transitions (notch <-> peek <-> card) across all 4 edges", async (browser, M) => {
    let uninputCls = 0, allCls = 0, driftFrames = 0, maxDrift = 0, maxOv = 0, capsuleRemount = false;
    for (const edge of ["bottom", "top", "left", "right"]) {
      const h = await openHud(browser, { config: { edge, paired: true } });
      try {
        await h.collapse();
        const initSnap = await h.snap(), notchIdBefore = initSnap.capsuleId;
        const step = async (fn) => {
          await h.page.evaluate(() => { window.__HUD__.resetShifts(); window.__HUD__.startFrames(); });
          await fn(); await sleep(470);
          const frames = await h.page.evaluate(() => window.__HUD__.stopFrames());
          const outlines = new Set(frames.map(f => f.clip)).size;
          const opening = frames.at(-1)?.view === "card";
          assert.ok(outlines >= (opening ? 10 : 5), `${edge} only rendered ${outlines} outlines`);
          if (opening) {
            (M.openingOutlines ??= {})[edge] = outlines;
            const inputs = frames.filter(f => f.view === "card").map(f => f.composer);
            assert.ok(inputs.length > 1 && inputs.every(Boolean), "missing composer in animation");
            for (const input of inputs) assert.deepEqual(input, inputs[0], `${edge} input moved while opening`);
          }
          return summarize(await h.page.evaluate(() => window.__HUD__.shifts()), frames, edge);
        };
        const s1 = await step(() => h.page.mouse.move(...Object.values(center(hudBox(initSnap)))));
        const peek = await h.snap();
        const s2 = await step(() => h.page.mouse.click(...Object.values(center(hudBox(peek)))));
        const s3 = await step(() => h.page.keyboard.press("Escape"));
        const notchIdAfter = (await h.snap()).capsuleId;
        assert.ok(notchIdBefore && notchIdAfter, "Missing animated surface");
        if (notchIdBefore !== notchIdAfter) capsuleRemount = true;
        for (const s of [s1, s2, s3]) { uninputCls += s.uninput; allCls += s.all; driftFrames += s.driftFrames; maxDrift = Math.max(maxDrift, s.maxDrift); maxOv = Math.max(maxOv, s.maxOverflow); }
      } finally { await h.close(); }
    }
    M.transitions = { uninputCls: r4(uninputCls), allCls: r4(allCls), driftFrames, maxDriftPx: r2(maxDrift), maxOverflowPx: r2(maxOv), capsuleRemount };
  }],

  ["T08 Keyboard, composer submit/error, context menu and collapse-only header", async (browser) => {
    const h = await openHud(browser, { config: { edge: "bottom", paired: true, pinnedThreadId: "synth-live-1" } });
    try {
      await h.collapse();
      await h.emit("hud:action", { action: "quick_command" }); await h.waitView("card");
      assert.equal((await h.snap()).composerFocused, true);
      await h.page.evaluate(() => document.querySelector('input[aria-label="Ask T3"]').dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, cancelable: true })));
      assert.equal(await h.page.evaluate(() => window.__HUD__.calls("show_hud_menu").length), 0, "right-click in input keeps native menu");
      await h.page.evaluate(() => document.querySelector("header").dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, cancelable: true })));
      assert.equal(await h.page.evaluate(() => window.__HUD__.calls("show_hud_menu").length), 1, "right-click on HUD opens menu");

      const inp = h.page.locator('input[aria-label="Ask T3"]');
      await inp.fill("Synthetic prompt"); await h.page.keyboard.press("Enter");
      await h.page.waitForFunction(() => window.__HUD__.calls("t3_send_prompt").length === 1, null, { timeout: 2500 });
      assert.deepEqual(await h.page.evaluate(() => window.__HUD__.calls("t3_send_prompt")[0].args), { text: "Synthetic prompt", threadId: "synth-live-1", createNew: false });
      assert.equal((await h.snap()).composerVal, "");
      await inp.fill("FAIL: synthetic"); await h.page.keyboard.press("Enter");
      await h.page.waitForFunction(() => Boolean(window.__HUD__.snap().alert), null, { timeout: 2500 });
      assert.match((await h.snap()).alert, /Synthetic send failure/);

      const header = h.page.locator(".panel header");
      assert.equal(await header.getByRole("button", { name: "Collapse" }).count(), 1);
      assert.equal(await header.getByRole("button", { name: /settings/i }).count(), 1);
      assert.equal(await h.page.getByRole("button", { name: /quit/i }).count(), 0, "Quit belongs inside Settings");
      await header.getByRole("button", { name: "Collapse" }).focus();
      await h.page.keyboard.press("Enter");
      await h.waitView("notch");
      assert.equal(await h.page.evaluate(() => window.__HUD__.calls().filter((c) => /quit/.test(c.cmd)).length), 0);
      await h.page.locator("button.handle").focus(); await h.page.keyboard.press("Enter"); await h.waitView("card");
    } finally { await h.close(); }
  }],

  ["T08b Fast clicks at the tips of vertical notches stay inside the moving pill", async (browser) => {
    for (const edge of ["left", "right"]) {
      const h = await openHud(browser, { config: { edge, edgeOffset: 36 } });
      try {
        for (const fraction of [.06, .94]) {
          await h.collapse();
          const rect = hudBox(await h.snap());
          const x = rect.left + rect.width / 2;
          const y = rect.top + fraction * rect.height;
          await h.page.mouse.move(x, y);
          await h.waitView("peek");
          await h.page.mouse.click(x, y);
          await h.waitView("card");
          await h.page.keyboard.press("Escape");
          await sleep(280);
          assert.equal((await h.snap()).view, "notch");
        }
      } finally { await h.close(); }
    }
  }],

  ["Pill stays compact on hover, snapshots and unrelated events", async (browser) => {
    for (const edge of ["left", "right", "top", "bottom"]) {
      const h = await openHud(browser, { config: { edge } });
      try {
        const first = await h.snap();
        assert.equal(first.view, "notch", "paired startup should stay compact");
        const bounds = hudBox(first);
        assert.equal(Math.min(bounds.width, bounds.height), 40);
        assert.equal(Math.max(bounds.width, bounds.height), 100);
        assert.equal(anchorDist(bounds, edge), 0);
        const point = center(bounds);
        if (edge === "top") point.y = 0;
        if (edge === "bottom") point.y = VP.height - 1;
        if (edge === "left") point.x = 0;
        if (edge === "right") point.x = VP.width - 1;
        await h.page.mouse.move(point.x, point.y);
        await h.waitView("peek");
        await h.page.evaluate(() => window.__HUD__.setT3({ connected: true }));
        await h.emit("t3:event", { kind: "started", threadId: "bg", title: "Background work" });
        await sleep(340);
        const hovered = await h.snap();
        assert.equal(hovered.view, "peek");
        assert.deepEqual(hovered.lastHitRect, first.lastHitRect);
        assert.equal(await h.page.locator(".panel").isVisible(), false);
        assert.equal((await h.page.locator("body").innerText()).trim(), "");
        const glyph = h.page.locator(".pulse .pulse-mark");
        assert.equal(await glyph.isVisible(), true);
        assert.equal(await glyph.evaluate(el => getComputedStyle(el).color), "rgb(99, 178, 255)");
        assert.ok(hovered.clip.includes("round 17px"), hovered.clip);
        await h.page.mouse.click(point.x, point.y);
        await h.waitView("card");
      } finally { await h.close(); }
    }
  }],

  ["Thread badges use project, provider, PR, issue and agent data from the feed", async browser => {
    const h = await openHud(browser);
    try {
      const threads = mkThreads();
      Object.assign(threads[0], { provider: "codex", runningSubagents: 2, pullRequest: { label: "+3" }, issue: "3656" });
      threads[1].provider = "antigravity";
      threads[2].provider = "claudeAgent";
      threads[3].provider = "custom";
      await h.page.evaluate(threads => window.__HUD__.setT3({
        threads, environmentLabel: "Sample Server",
        projects: [{ id: "p1", title: "Test", icon: { kind: "monogram", glyph: "TS", color: "violet" } }]
      }), threads);
      await h.emit("hud:action", { action: "open_card" }); await h.waitView("card");
      await sleep(480);
      const row = h.page.locator(".row").filter({hasText:"Synthetic Alpha Runner"});
      assert.equal(await row.locator(".project-badge").textContent(), "TS");
      assert.equal(await row.locator(".environment").textContent(), "Sample Server");
      assert.deepEqual(await row.locator(".meta").allTextContents(), ["2", "+3", "3656"]);
      assert.match(await row.locator(".timer").innerText(), /Working/);
      assert.match(await h.page.locator(".row").first().locator(".timer").innerText(), /Waiting/);
      assert.equal(await h.page.locator("img.provider").count(), 3);
      assert.ok(await h.page.locator("img.provider").evaluateAll(els => els.every(el => el.naturalWidth > 0)));
      assert.ok(await h.page.locator(".content").evaluate(el => el.scrollHeight <= el.clientHeight));
      const bottom = await h.page.locator(".composer").boundingBox();
      assert.ok((await h.snap()).rows.every(r => r.bottom <= bottom.y));
    } finally { await h.close(); }
  }],

  ["Thread list keeps open work first, Working expanded and Settled collapsed", async browser => {
    const threads = mkThreads();
    threads[0].section = "working";
    threads[1].section = "open";
    threads[2].section = "settled";
    threads[3].section = "open";
    const h = await openHud(browser, {t3: {threads}});
    try {
      await h.emit("hud:action", { action: "open_card" });
      await h.emit("hud:hover", { inside: true });
      await h.waitView("card");
      const list = h.page.locator(".thread-section");
      const toggle = name => list.getByRole("button", {name, exact:true});
      const names = () => list.locator(".title").allTextContents();
      assert.equal(await toggle("Working").getAttribute("aria-expanded"), "true");
      assert.equal(await toggle("Settled").getAttribute("aria-expanded"), "false");
      assert.deepEqual(await names(), [threads[1].title, threads[3].title, threads[0].title]);
      await toggle("Settled").click();
      assert.equal((await names()).at(-1), threads[2].title);
      await toggle("Working").click();
      assert.ok(!(await names()).includes(threads[0].title));
      await toggle("Settled").click();
      assert.deepEqual(await names(), [threads[1].title, threads[3].title]);
    } finally { await h.close(); }
  }],

  ["Native groups include older members and separate same-name groups without changing the composer", async browser => {
    const group = { id: "g1", name: "Release", icon: { kind: "lucide", glyph: "activity", color: "blue" } };
    const threads = mkThreads();
    threads[0].group = group;
    Object.assign(threads[0], { waiting: true, running: false, needsReview: true, status: "completed", pendingRequestKind: "plan_review" });
    threads[2].group = { ...group, id: "g2" };
    threads.push(mkThread({ id: "old", title: "Older member", group }));
    const h = await openHud(browser, { t3: { threads } });
    try {
      await h.emit("hud:action", { action: "open_card" });
      await h.emit("hud:hover", { inside: true });
      await h.waitView("card");
      await sleep(450);
      const groups = h.page.locator(".thread-group");
      const toggle = groups.first().locator(".group-heading");
      assert.equal(await groups.count(), 2);
      assert.match(await groups.first().locator(".timer").innerText(), /Review/);
      assert.equal(await groups.first().locator(".row").count(), 2);
      assert.equal(await groups.first().locator(".project-badge .lucide-activity").count(), 1);
      const composer = (await h.snap()).composer;
      await toggle.click();
      assert.equal(await groups.first().locator(".row").count(), 0);
      assert.equal(await groups.last().locator(".row").count(), 1);
      assert.deepEqual((await h.snap()).composer, composer);
      group.name = "Ship the update";
      await h.page.evaluate(threads => window.__HUD__.setT3({ threads }), threads);
      await h.page.getByRole("button", { name: group.name }).waitFor();
      assert.equal(await toggle.getAttribute("aria-expanded"), "false");
      await toggle.click();
      await groups.first().getByText("Older member").click();
      await h.waitView("notch");
      assert.equal(await h.page.evaluate(() => window.__HUD__.calls("open_t3_thread")[0].args.threadId), "old");
      for (const t of threads) t.group = null;
      await h.page.evaluate(threads => window.__HUD__.setT3({ threads }), threads);
      await h.emit("hud:action", { action: "open_card" });
      await h.waitView("card");
      assert.equal(await groups.count(), 0);
      assert.equal((await h.snap()).rows.length, 4);
    } finally { await h.close(); }
  }],

  ["Working stays quiet and completion lasts three seconds even under the cursor", async (browser, metrics) => {
    const h = await openHud(browser);
    try {
      await h.emit("t3:event", { kind: "started", threadId: "a", title: "Build" });
      await h.emit("t3:event", { kind: "started", threadId: "b", title: "Deploy" });
      await sleep(420);
      assert.equal((await h.snap()).view, "notch");
      const start = Date.now();
      await h.emit("t3:event", { kind: "completed", threadId: "a", title: "Build", detail: "Private response body" });
      const n = h.page.locator(".notification");
      await h.page.locator('.notification[data-kind="completed"]').waitFor({ state: "visible" });
      assert.equal(await n.locator(".notice-label").textContent(), "Completed");
      assert.equal(await n.locator(".notice-title").textContent(), "Build");
      assert.ok(!(await n.innerText()).includes("Private"));
      const rect = (await h.snap()).handle;
      await h.page.mouse.move(...Object.values(center(rect)));
      await h.emit("hud:hover", { inside: true });
      await sleep(2300);
      assert.equal((await h.snap()).view, "notice");
      await h.page.evaluate(() => window.__HUD__.setT3({ connected: true }));
      await h.waitView("notch", 1500);
      metrics.noticeMs = Date.now() - start;
      assert.ok(metrics.noticeMs >= 2900 && metrics.noticeMs < 3500, `duration ${metrics.noticeMs}ms`);
      await sleep(420);
      assert.equal((await h.snap()).view, "notch");
      assert.equal((await h.snap()).lastHitRect.height, 40);
      assert.equal(await h.page.evaluate(() => window.__HUD__.calls("open_t3_thread").length), 0);
    } finally { await h.close(); }
  }],

  ["Stacked notifications on every edge keep distinct click targets and the correct hit rectangle", async browser => {
    for (const edge of ["left", "right", "top", "bottom"]) {
      const h = await openHud(browser, { config: { edge } });
      try {
        await h.page.evaluate(() => {
          for (const kind of ["completed", "review", "waiting", "failed", "started"]) {
            window.__HUD__.emit("t3:event", { kind, title: kind, threadId: kind });
          }
        });
        await h.waitView("notice");
        await sleep(490);
        const r = (await h.snap()).lastHitRect;
        const rows = h.page.locator(".notification:visible");
        assert.equal(await rows.count(), 4);
        const boxes = await rows.evaluateAll(items => items.map(item => item.getBoundingClientRect().toJSON()).sort((a,b) => a.top-b.top));
        assertCentered({ ...r, left:r.x, top:r.y }, edge);
        assert.ok(boxes.every(b => overflowPx(b) === 0 && b.left === r.x && b.width === r.width));
        assert.equal(boxes[0].top, r.y);
        assert.equal(boxes.at(-1).bottom, r.y+r.height);
        for (let i=1; i<boxes.length; i++) assert.ok(boxes[i].top >= boxes[i-1].bottom);
        const target = edge === "top" || edge === "right" ? "review" : "completed";
        const item = h.page.locator('.notification[data-kind="' + target + '"]');
        assert.equal(await item.locator(".notice-label").textContent(), target === "review" ? "Needs review" : "Completed");
        await item.click();
        await h.waitView("notch");
        assert.deepEqual(await h.page.evaluate(() => window.__HUD__.calls("open_t3_thread").map(c => c.args.threadId)), [target]);
      } finally { await h.close(); }
    }
  }],

  ["Stacked notices expire independently, replace a single thread and never replay after dismissal", async browser => {
    const h = await openHud(browser);
    try {
      const send = (kind, threadId) => h.emit("t3:event", { kind, threadId, title: kind });
      await send("completed", "a");
      await h.waitView("notice");
      await sleep(950);
      await send("waiting", "b");
      await send("review", "b");
      await send("started", "c");
      await sleep(500);
      const visible = h.page.locator(".notification:visible .notice-label");
      assert.deepEqual((await visible.allTextContents()).sort(), ["Completed","Needs review"]);
      await sleep(1900);
      assert.deepEqual(await visible.allTextContents(), ["Needs review"]);
      await h.waitView("notch", 1500);
      for (let i=0; i<6; i++) await send("waiting", String(i));
      await h.waitView("notice");
      await sleep(450);
      assert.equal(await visible.count(), 4);
      await h.page.keyboard.press("Escape");
      await h.waitView("notch");
      await send("failed", "c");
      await h.waitView("notice");
      await sleep(410);
      assert.deepEqual(await visible.allTextContents(), ["Run failed"]);
    } finally { await h.close(); }
  }],

  ["Notifications stay on their dock and open the event thread in T3", async browser => {
    for (const [edge, kind] of [["left", "review"], ["top", "waiting"], ["right", "completed"], ["bottom", "failed"]]) {
      const h = await openHud(browser, { config: { edge, edgeOffset: 50 } });
      try {
        const threadId = `remote:${edge}/1`;
        await h.emit("t3:event", { kind, threadId, title: "A long thread title ".repeat(10) });
        await h.waitView("notice");
        await sleep(420);
        const s = await h.snap();
        assertCentered(s.handle, edge);
        assert.ok(hitErr(s.lastHitRect, s.handle) < 1 && anchorDist(s.handle, edge) === 4);
        assert.equal(overflowPx(s.handle), 0);
        assert.equal(await h.page.locator(".notification").getAttribute("data-kind"), kind);
        assert.equal(await h.page.locator(".panel").isVisible(), false);
        await h.page.mouse.click(...Object.values(center(s.handle)));
        await h.waitView("notch");
        assert.deepEqual(await h.page.evaluate(() => window.__HUD__.calls("open_t3_thread").map(c => c.args)), [{ threadId }]);
      } finally { await h.close(); }
    }
  }],

  ["Failed launches stay visible, and notices never interrupt an open card", async browser => {
    const h = await openHud(browser);
    try {
      await h.emit("t3:event", { kind: "waiting", threadId: "no-app", title: "Build" });
      await h.waitView("notice");
      await sleep(410);
      await h.page.locator(".notification").click();
      await h.waitView("card");
      assert.match((await h.snap()).alert, /Could not open T3 Code/);
      await h.page.locator(".composer input").fill("draft");
      await h.emit("t3:event", { kind: "review", threadId: "b", title: "Other job" });
      await sleep(400);
      assert.equal((await h.snap()).view, "card");
      assert.equal((await h.snap()).composerVal, "draft");
      assert.equal((await h.snap()).composerFocused, true);
      await h.collapse();
      await h.emit("t3:event", { kind: "completed", threadId: "b", title: "Other job" });
      await h.waitView("notice");
      await h.emit("hud:action", { action: "collapse" });
      await h.waitView("notch");
      await h.emit("hud:action", { action: "quick_command" });
      await h.waitView("card");
      await h.emit("hud:hover", { inside: true });
      await sleep(3150);
      assert.equal((await h.snap()).view, "card", "a stale notice timer must not close the card");
    } finally { await h.close(); }
  }],

  ["Resting pill fades after two seconds, keeps its target and wakes on interaction", async (browser, metrics) => {
    const h = await openHud(browser);
    const opacity = () => h.page.locator(".shell").evaluate(el => Number(getComputedStyle(el).opacity));
    try {
      await h.emit("hud:action", { action: "open_card" });
      await h.waitView("card");
      await sleep(450);
      await h.collapse();
      const bounds = hudBox(await h.snap());
      await sleep(1750);
      const initial = await opacity();
      await sleep(820);
      const middle = await opacity();
      await sleep(750);
      const dim = await opacity();
      assert.equal(initial, 1, "two-second hold");
      assert.ok(middle < initial && middle > dim, "the fade must be gradual");
      assert.ok(Math.abs(dim - .45) < .01, "pill must remain visible");
      assert.deepEqual(hudBox(await h.snap()), bounds);
      assert.equal(hitErr((await h.snap()).lastHitRect, bounds), 0);
      await h.page.mouse.move(...Object.values(center(bounds)));
      await h.waitView("peek");
      await sleep(200);
      assert.equal(await opacity(), 1);
      await h.page.mouse.move(150, 100);
      await h.waitView("notch");
      await sleep(3500);
      assert.ok(Math.abs(await opacity() - .45) < .01);
      await h.emit("t3:event", { kind: "completed", threadId: "a", title: "Complete" });
      await h.waitView("notice");
      await sleep(400);
      assert.equal(await opacity(), 1, "notification must be bright");
      await h.emit("hud:action", { action: "quick_command" });
      await h.waitView("card");
      assert.equal(await opacity(), 1);
      metrics.idleOpacity = { initial, middle, dim };
    } finally { await h.close(); }
  }],

  ["T09 Stability gates (CLS, anchor drift, visual overflow, capsule remount, timer jitter)", async (_browser, M) => {
    if (!M.liveList || !M.transitions) return;
    const g = {
      liveListUninputCls: M.liveList.uninputCls, transitionUninputCls: M.transitions.uninputCls, transitionAllCls: M.transitions.allCls,
      liveListDriftFrames: M.liveList.driftFrames, liveListMaxDriftPx: M.liveList.maxDriftPx, liveListMaxOverflowPx: M.liveList.maxOverflowPx,
      transitionDriftFrames: M.transitions.driftFrames, transitionMaxOverflowPx: M.transitions.maxOverflowPx,
      capsuleRemount: M.transitions.capsuleRemount, titleJitterPx: M.liveList.titleJitterPx, postEscapeMicroMoveView: M.postEscapeMicroMoveView ?? "n/a",
    };
    M.gates = g;
    const b = [];
    if (g.liveListUninputCls > 0.01) b.push(`liveListUninputCls=${g.liveListUninputCls} (>0.01)`);
    if (g.transitionUninputCls > 0.01) b.push(`transitionUninputCls=${g.transitionUninputCls} (>0.01)`);
    if (g.liveListDriftFrames > 0) b.push(`liveListDriftFrames=${g.liveListDriftFrames} (max ${g.liveListMaxDriftPx}px)`);
    if (g.transitionDriftFrames > 0) b.push(`transitionDriftFrames=${g.transitionDriftFrames}`);
    if (g.liveListMaxOverflowPx > 2) b.push(`liveListMaxOverflowPx=${g.liveListMaxOverflowPx}px (>2px)`);
    if (g.transitionMaxOverflowPx > 2) b.push(`transitionMaxOverflowPx=${g.transitionMaxOverflowPx}px (>2px)`);
    if (g.capsuleRemount) b.push("capsuleRemount=true");
    if (g.titleJitterPx > 1) b.push(`titleJitterPx=${g.titleJitterPx}px (>1px)`);
    if (g.postEscapeMicroMoveView !== "notch" && g.postEscapeMicroMoveView !== "n/a") b.push(`postEscapeMicroMoveView=${g.postEscapeMicroMoveView}`);
    assert.equal(b.length, 0, `Stability gate breaches: ${b.join("; ")}`);
  }],
];

async function main() {
  const args = process.argv.slice(2);
  const opt = (f) => { const i = args.indexOf(f); return i >= 0 ? args[i + 1] : null; };
  const filter = opt("--filter")?.toLowerCase(), jsonOut = opt("--json"), baselinePath = opt("--baseline");
  if (!fs.existsSync(path.join(DIST, "index.html"))) throw new Error(`Missing ${DIST}/index.html. Build frontend first.`);
  const browser = await chromium.launch({ executablePath: process.env.CHROME_BIN || "/usr/bin/google-chrome", headless: true, args: ["--disable-dev-shm-usage"] });
  const metrics = {}, results = [];
  try {
    console.log(`Pulse HUD Regression Suite (Playwright-core, dist via page.route, ${VP.width}x${VP.height})\n`);
    const wanted = (tests) => tests.filter(([n]) => !filter || n.toLowerCase().includes(filter));
    async function run([name, fn]) {
      const t0 = Date.now();
      try {
        await fn(browser, metrics);
        results.push({ name, status: "PASS", ms: Date.now() - t0 });
        console.log(`[PASS] ${name} (${Date.now() - t0}ms)`);
      } catch (e) {
        results.push({ name, status: "FAIL", ms: Date.now() - t0, error: e?.message || String(e) });
        console.log(`[FAIL] ${name} (${Date.now() - t0}ms)\n       ${e?.message || String(e)}`);
      }
    }
    // Layout and timing cases need the machine to themselves. The voice and settings
    // cases only check behavior, each in its own context, so four run at once.
    for (const test of wanted(TESTS)) await run(test);
    const queue = wanted(voiceTests({ openHud, ORIGIN }));
    await Promise.all(Array.from({ length: 4 }, async () => { while (queue.length) await run(queue.shift()); }));
  } finally { await browser.close(); }

  if (metrics.gates) console.log("\nMetrics:", JSON.stringify(metrics.gates));
  if (baselinePath && fs.existsSync(baselinePath) && metrics.gates) {
    const base = JSON.parse(fs.readFileSync(baselinePath, "utf8")).metrics?.gates || {};
    console.log("Delta vs baseline:");
    for (const [k, v] of Object.entries(metrics.gates)) console.log(`  ${k}: ${base[k]} -> ${v}`);
  }
  if (jsonOut) fs.writeFileSync(jsonOut, JSON.stringify({ ranAt: new Date().toISOString(), results, metrics }, null, 2));
  const failed = results.filter((r) => r.status === "FAIL").length;
  console.log(`\nSummary: ${results.length - failed}/${results.length} passed, ${failed} failed.`);
  process.exit(failed ? 1 : 0);
}

if (path.resolve(process.argv[1] || "") === fileURLToPath(import.meta.url)) await main();
