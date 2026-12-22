// Voice, alert settings and quit cases for hud.regression.mjs. All audio, models and
// threads are synthetic: the mock bridge in that file answers every voice_* command.
// Run alone with: node tests/hud.regression.mjs --filter "[V"

import assert from "node:assert/strict";

const KEY = "pulse.settings";
const LEGACY_KEY = "t3pulse.settings";
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

const HOLD_MS = 400;

// Every assumption about labels lives here, so a wording change is a one-line fix.
const NAMES = {
  settings: /^settings$/i,
  voiceView: "Voice",
  alertsView: "Alerts",
  quit: "Quit Pulse",
  mic: "Dictate",
  stop: "Stop and transcribe",
  cancel: "Cancel dictation",
  dismiss: /^dismiss/i,
  copy: "Copy transcript",
  retry: "Retry",
  micInput: "Microphone input",
  testOpen: "Test models",
  testRecord: "Record test clip",
  testStop: "Stop test recording",
  compareAgain: "Compare models again",
  download: /^download /i,
  cancelDownload: /^cancel .* download$/i,
  words: "Vocabulary",
  pauses: "Transcribe while speaking",
};
const option = { model: (n) => `Use ${n}`, device: (n) => `Device: ${n}`, destination: (n) => `Send dictation to: ${n}`, alert: (kind, mode) => `${kind} alerts: ${mode}` };

const settingsWith = ({ voice = {}, alerts = {} } = {}) => ({
  version: 1, shortcutVersion: 1,
  voice: { mutePlayback: true, removeFillers: true, mode: "hold", model: "parakeet", endpoint: "", customModel: "", modelPath: "", words: "", device: "auto", destination: "copy", ...voice },
  alerts: { completed: 3000, review: 3000, waiting: 3000, failed: 3000, ...alerts },
});

// Nano and Parakeet installed, so Nano can be chosen and compared.
const NANO = { voice: { models: [["parakeet", "Parakeet"], ["nano", "Nano"]].map(([id, name]) => ({ id, name, bytes: 1, installed: true })), transcripts: { nano: "synthetic nano words" } } };
const NANO_TRANSCRIBE = { model: "nano", endpoint: "", customModel: "", modelPath: "", words: "Tauri, Pulse", device: "gpu" };

const synthThread = (o = {}) => ({
  id: "synth-t", projectId: "p1", projectTitle: "Synthetic Repo", provider: null,
  runningSubagents: 0, pullRequest: null, issue: null, title: "Synthetic Thread",
  status: "idle", waiting: false, running: false, pendingRequestKind: null,
  needsReview: false, lastError: null, latestMessage: null, latestMessageRole: null,
  updatedAt: "2026-12-20T12:00:00.000Z", workingSince: null, pinned: false,
  section: "open", ...o,
});

export function voiceTests({ openHud, ORIGIN }) {
  // `saved` is an object, or a raw string for damaged storage.
  async function open(browser, saved, overrides = {}) {
    const value = saved === undefined ? null : typeof saved === "string" ? saved : JSON.stringify(settingsWith(saved));
    const storageState = { cookies: [], origins: value === null ? [] : [{ origin: ORIGIN, localStorage: [{ name: KEY, value }] }] };
    const h = await openHud(browser, overrides, { storageState });
    const { page } = h;
    page.setDefaultTimeout(4000);
    const button = (name) => page.getByRole("button", { name });
    const calls = (cmd) => page.evaluate((c) => window.__HUD__.calls(c), cmd);
    const count = async (cmd) => (await calls(cmd)).length;
    return Object.assign(h, {
      button, calls, count,
      called: (cmd, n = 1) => page.waitForFunction(([c, want]) => window.__HUD__.calls(c).length >= want, [cmd, n], { timeout: 3000 }),
      native: () => page.evaluate(() => window.__HUD__.voice()),
      setVoice: (p) => page.evaluate((x) => window.__HUD__.setVoice(x), p),
      setChoices: rows => page.evaluate(next => window.__HUD__.setChoices(next), rows),
      release: (cmd) => page.evaluate((c) => window.__HUD__.release(c), cmd),
      hotkey: (action) => h.emit("voice:hotkey", { action }),
      saved: () => page.evaluate((k) => JSON.parse(localStorage.getItem(k)), KEY),
      gear: page.locator(".panel header").getByRole("button", { name: NAMES.settings }),
      async openCard() {
        await h.emit("hud:action", { action: "open_card" });
        await h.waitView("card");
        await h.emit("hud:hover", { inside: true });
      },
      async openSettings(view) {
        if ((await h.snap()).view !== "card") await h.openCard();
        await h.gear.click();
        await h.showView(view);
      },
      showView: (view) => page.getByRole("tab", { name: view }).click(),
      choose: (name) => page.getByRole("radio", { name }).click(),
      async hold() {
        const n = await count("voice_begin") + 1;
        await h.hotkey("press"); await h.called("voice_begin", n);
        await sleep(HOLD_MS);
      },
      async dictate() {
        const n = await count("voice_end") + 1;
        await h.hold();
        await h.hotkey("release");
        const saved = await h.saved();
        if (saved?.shortcutVersion !== 1 || saved?.voice?.mode !== "hold") {
          await h.hotkey("press");
          await h.hotkey("release");
        }
        await h.called("voice_end", n);
      },
      async recordTestClip() {
        await h.openSettings(NAMES.voiceView);
        await h.button(NAMES.testOpen).click();
        assert.equal(await h.count("voice_begin"), 0, "opening the test must not record");
        await h.button(NAMES.testRecord).click();
        await h.called("voice_begin");
        await h.button(NAMES.testStop).click();
        await h.called("voice_end");
      },
      async sendsNothing(why) {
        await sleep(150);
        assert.equal(await count("t3_send_prompt"), 0, `${why}: a prompt was sent`);
      },
    });
  }

  function test(name, saved, overrides, fn) {
    return [name, async (browser, metrics) => {
      const h = await open(browser, saved, overrides);
      try { await fn(h, metrics); } finally { await h.close(); }
    }];
  }

  return [
    ...["top","right","bottom","left"].map(edge =>
      test(`[V28] Shortcut never expands or moves the ${edge} pill`, undefined, { config:{ edge }, voice:{hold:["voice_transcribe"]} }, async (h) => {
        const geometry = () => h.page.evaluate(() => {
          const shell = document.querySelector(".shell");
          return [shell.style.getPropertyValue("--skin-outer-clip"), window.__HUD__.snap().lastHitRect];
        });
        const before = await geometry();
        assert.match(before[0], /inset/);
        await h.hotkey("press"); await h.hotkey("release");
        await h.called("voice_begin");
        await h.page.locator('.compact-voice[data-phase="recording"]').waitFor();
        assert.deepEqual(await geometry(), before);
        const box = await h.page.locator(".compact-voice").boundingBox();
        assert.deepEqual([box.width,box.height], ["left","right"].includes(edge) ? [26,80] : [80,26]);
        await h.emit("voice:level", {level:0.6});
        await h.hotkey("press"); await h.hotkey("release");
        await h.page.locator(".compact-voice .processing").waitFor();
        assert.deepEqual(await geometry(), before);
        await h.release("voice_transcribe");
        await h.called("voice_deliver");
        await h.button("Pasted").waitFor();
        assert.deepEqual(await geometry(), before);
        await h.waitView("notch", 3500);
        assert.equal(await h.count("voice_begin"), 1);
      })),
    test("[V29] Record keys, change presets, reject conflicts and cancel editing", undefined, {}, async h => {
      await h.openSettings(NAMES.voiceView);
      await h.button(/Change dictation shortcut, now Ctrl \+ Alt/).click();
      await h.called("voice_capture_shortcut");
      await h.page.keyboard.down("ControlLeft");
      await h.page.keyboard.press("KeyD");
      assert.equal(await h.count("voice_set_shortcut"),0);
      await h.page.keyboard.up("ControlLeft");
      await h.called("voice_set_shortcut");
      await h.button(/Change dictation shortcut, now Ctrl \+ D/).waitFor();
      assert.equal((await h.native()).shortcut,"Ctrl+KeyD");
      assert.equal((await h.native()).capturingShortcut,false);
      await h.button("Shortcut: Right Ctrl").click();
      await h.button(/Change dictation shortcut, now Right Ctrl/).waitFor();
      await h.setVoice({fail:{voice_set_shortcut:"Shortcut unavailable"}});
      await h.button("Shortcut: F8").click();
      await h.page.locator("#shortcut-error").filter({hasText:"Shortcut unavailable"}).waitFor();
      assert.equal((await h.native()).shortcut,"ControlRight");
      await h.button(/Change dictation shortcut/).click();
      await h.page.keyboard.press("Escape");
      await h.button(/Change dictation shortcut/).waitFor();
      assert.equal((await h.native()).capturingShortcut,false);
      assert.equal(await h.count("voice_begin"),0);
    }),
    test("[V30] Second tap while mic starts completes a draft with the pill closed", JSON.stringify({version:1,voice:{mode:"hold",destination:"draft"}}), {voice:{hold:["voice_begin"]}}, async h => {
      await h.hotkey("press"); await h.hotkey("release"); await h.called("voice_begin");
      await h.hotkey("press"); await h.hotkey("release");
      await h.release("voice_begin");
      await h.called("voice_end");
      await h.button("Added to draft").waitFor();
      await h.waitView("notch", 3500);
      await h.openCard();
      assert.equal((await h.snap()).composerVal,"synthetic parakeet words");
      await h.sendsNothing("closed draft");
    }),

    test("[V31] Auto cleans speech, copies and pastes without expanding or submitting",
      {voice:{destination:"auto"}}, {voice:{transcripts:{parakeet:"Open, uh, T3 Code."}}}, async h => {
        await h.dictate();
        await h.button("Pasted").waitFor();
        assert.deepEqual((await h.calls("voice_deliver")).map(c => c.args), [{destination:"auto", text:"Open T3 Code."}]);
        assert.equal((await h.snap()).view, "voice");
        await h.sendsNothing("editable input");
      }),
    test("[V32] With no editable focus the chooser preserves edits, waits, and sends to the selected thread only",
      {voice:{destination:"auto"}}, {voice:{pasteLands:false},config:{pinnedThreadId:"synth-live-1"}}, async h => {
        await h.openCard();
        await h.page.getByLabel("Ask T3").fill("Separate typed draft");
        await h.collapse();
        await h.dictate();
        await h.waitView("card");
        const picker = h.page.getByRole("region", {name:"Send dictation"});
        const transcript = picker.getByLabel("Transcript", {exact:true});
        assert.equal(await transcript.inputValue(), "synthetic parakeet words");
        assert.ok(await picker.getByRole("button",{name:"Send",exact:true}).isDisabled());
        await transcript.fill("Edited dictation");
        await h.emit("hud:hover", {inside:false});
        await sleep(3300);
        assert.equal((await h.snap()).view, "card");
        await h.collapse();
        await h.openCard();
        assert.equal(await transcript.inputValue(), "Edited dictation");
        await picker.getByLabel("Find a thread").fill("backlog");
        await h.button(/Earlier proposal/).click();
        await h.sendsNothing("choosing a thread");
        await picker.getByRole("button",{name:"Send",exact:true}).click();
        await h.called("t3_send_prompt");
        assert.deepEqual((await h.calls("t3_send_prompt")).map(c=>c.args), [{text:"Edited dictation",threadId:"older",createNew:false}]);
        assert.equal(await h.page.getByLabel("Ask T3").inputValue(), "Separate typed draft");
      }),
    test("[V33] Copy failure still gives an editable fallback and send errors keep it",
      {voice:{destination:"auto"}}, {voice:{fail:{voice_deliver:"Clipboard busy"}}}, async h => {
        await h.dictate();
        await h.waitView("card");
        await h.page.getByText(/Clipboard unavailable/).waitFor();
        const text = h.page.getByLabel("Transcript",{exact:true});
        await text.fill("FAIL: keep this");
        await h.setVoice({fail:{}});
        await h.button("Copy transcript").click();
        await h.called("voice_deliver",2);
        assert.deepEqual((await h.calls("voice_deliver"))[1].args,{text:"FAIL: keep this",destination:"copy"});
        await h.button("New thread").click();
        await h.page.getByRole("button",{name:"Send",exact:true}).click();
        await h.page.getByRole("alert").waitFor();
        assert.equal(await text.inputValue(), "FAIL: keep this");
        assert.deepEqual((await h.calls("t3_send_prompt")).map(c=>c.args), [{text:"FAIL: keep this",threadId:null,createNew:true}]);
        await h.button("Done").click();
        await h.page.getByLabel("Ask T3").waitFor();
      }),
    test("[V34] Your existing Copy default upgrades to Auto and explicit Copy remains available",
      JSON.stringify({version:1,shortcutVersion:1,voice:{mode:"toggle",destination:"copy"}}),
      {voice:{pasteLands:false}}, async h => {
        await h.dictate(); await h.waitView("card");
        assert.equal((await h.calls("voice_deliver"))[0].args.destination, "auto");
        await h.button("Done").click();
        await h.openSettings(NAMES.voiceView);
        await h.choose(option.destination("Copy"));
        await h.page.reload();
        await h.page.waitForFunction(() => window.__HUD__?.snap().lastHitRect);
        await h.dictate(); await h.called("voice_deliver");
        assert.equal((await h.calls("voice_deliver"))[0].args.destination,"copy");
        await h.sendsNothing("Copy mode");
      }),
    test("[V35] Auto inserts at the caret in the Pulse composer", {voice:{destination:"auto"}}, {voice:{pasteLands:false}}, async h => {
      await h.openCard();
      const input = h.page.getByLabel("Ask T3");
      await input.fill("Keep  here");
      await input.evaluate(el => el.setSelectionRange(5,5));
      await h.dictate();
      await h.called("voice_deliver");
      assert.equal(await input.inputValue(),"Keep synthetic parakeet words here");
      await h.sendsNothing("Pulse composer");
    }),

    test("[V36] Microphone names wrap in the panel and keyboard selection remains visible", {}, {
      voice: {mics: Array.from({length:7},(_,i) => ({id:"array-"+i,name:"Microphone Array (Synthetic Audio Controller with Digital Microphones) "+i}))}
    }, async h => {
      await h.openSettings(NAMES.voiceView);
      const trigger = h.page.getByRole("combobox",{name:NAMES.micInput});
      await trigger.click();
      const list = h.page.getByRole("listbox");
      const bounds = await list.boundingBox();
      const panel = await h.page.locator(".settings-body").boundingBox();
      assert.ok(bounds.y >= panel.y - 1 && bounds.y + bounds.height <= panel.y + panel.height + 1);
      await trigger.press("End");
      await h.page.keyboard.press("Enter");
      assert.equal((await h.saved()).voice.mic,"array-6");
      await list.waitFor({state:"hidden"});
      const selected = h.page.locator(".mic-value");
      assert.ok((await selected.innerText()).endsWith("6"));
      assert.ok(await selected.evaluate(el => el.scrollWidth <= el.clientWidth && el.scrollHeight <= el.clientHeight + 1));
      await trigger.click();
      await trigger.press("Escape");
      await list.waitFor({state:"hidden"});
      await h.waitView("card");
    }),
    test("[V37] Turning off filler cleanup preserves the original transcript",
      {voice:{destination:"auto"}}, {voice:{transcripts:{parakeet:"Open, uh, T3 Code."}}}, async h => {
        await h.openSettings(NAMES.voiceView);
        const box = h.page.getByRole("checkbox",{name:"Remove fillers"});
        assert.equal(await box.isChecked(),true);
        await box.uncheck();
        await h.collapse();
        await h.dictate();
        await h.called("voice_deliver");
        assert.equal((await h.calls("voice_deliver"))[0].args.text,"Open, uh, T3 Code.");
      }),

    test("[V38] A running T3 thread is an explicit queue choice, never the default",
      {voice:{destination:"auto"}}, {voice:{pasteLands:false}}, async h => {
        await h.dictate();
        await h.waitView("card");
        await h.button(/Synthetic Alpha Runner/).click();
        await h.sendsNothing("selecting a working thread");
        await h.button("Queue").click();
        await h.called("t3_send_prompt");
        assert.deepEqual((await h.calls("t3_send_prompt")).map(c => c.args),
          [{threadId:"synth-live-1",text:"synthetic parakeet words",createNew:false}]);
        await h.page.getByText("Sent to T3",{ exact:true }).waitFor();
      }),
    test("[V39] Filler-only speech does not change the clipboard or launch a thread",
      {voice:{destination:"auto"}}, {voice:{transcripts:{parakeet:"Uh, um, erm."}}}, async h => {
        await h.dictate();
        await h.button("Dictation details").waitFor();
        assert.equal(await h.count("voice_deliver"),0);
        await h.sendsNothing("filler only");
      }),
    test("[V40] A new missed paste replaces the previous draft instead of stacking",
      {voice:{destination:"auto"}}, {voice:{pasteLands:false}}, async h => {
        await h.dictate();
        await h.waitView("card");
        const draft = h.page.getByLabel("Transcript",{exact:true});
        await draft.fill("Edited first message");
        await h.button(/Synthetic Alpha Runner/).click();
        await h.collapse();
        await h.setVoice({transcripts:{parakeet:"Second message"}});
        await h.dictate();
        await h.waitView("card");
        assert.equal(await draft.inputValue(),"Second message");
        assert.equal(await h.page.getByRole("button",{name:"Send",exact:true}).isDisabled(),true);
        assert.equal(await h.page.getByText(/drafts/).count(), 0, "must not show draft stack count");
        await h.button("Done").click();
        await h.page.getByLabel("Ask T3").waitFor();
        await h.sendsNothing("replaced draft");
      }),

    test("[V41] Send to T3 puts open threads first, Working open, Settled collapsed, and queues running choices",
      {voice:{destination:"auto"}}, {
        voice:{pasteLands:false},
        t3:{
          projects:[{id:"p1", title:"Synthetic Repo", icon:null}],
          threads:[
            synthThread({id:"synth-s-1", title:"Synthetic Settled Summary", status:"completed", running:false, section:"settled"}),
            synthThread({id:"synth-w-1", title:"Synthetic Active Summary", status:"running", running:true, section:"working"}),
            synthThread({id:"synth-o-1", title:"Synthetic Attention Approval", status:"waiting", waiting:true, running:false, section:"open"}),
            synthThread({id:"synth-o-2", title:"Synthetic Review Plan", status:"idle", needsReview:true, running:false, section:"open"}),
          ],
        },
      }, async h => {
        await h.setChoices([
          {id:"synth-c-settled", title:"Synthetic Settled Choice", projectId:"p1", groupName:"Archive", section:"settled", running:false},
          {id:"synth-c-work", title:"Synthetic Active Choice", projectId:"p1", groupName:"Build", section:"working", running:true},
          {id:"synth-c-open", title:"Synthetic Open Choice", projectId:"p1", groupName:"Inbox", section:"open", running:false},
        ]);
        await h.dictate();
        await h.waitView("card");
        await h.called("t3_thread_choices");

        const picker = h.page.getByRole("region", {name:"Send dictation"});
        const choices = picker.getByRole("group", {name:"Choose a thread"});
        const workingToggle = choices.getByRole("button", {name:/^Working(\s+\d+)?$/});
        const settledToggle = choices.getByRole("button", {name:/^Settled(\s+\d+)?$/});

        await choices.getByRole("button", {name:/Synthetic Open Choice/}).waitFor();
        await choices.getByRole("button", {name:/Synthetic Attention Approval/}).waitFor();
        await choices.getByRole("button", {name:/Synthetic Review Plan/}).waitFor();
        assert.equal(await workingToggle.getAttribute("aria-expanded"), "true");
        assert.equal(await settledToggle.getAttribute("aria-expanded"), "false");
        await choices.getByRole("button", {name:/Synthetic Active Summary/}).waitFor();
        await choices.getByRole("button", {name:/Synthetic Active Choice/}).waitFor();
        assert.equal(await choices.getByRole("button", {name:/Synthetic Settled Summary/}).count(), 0);
        assert.equal(await choices.getByRole("button", {name:/Synthetic Settled Choice/}).count(), 0);

        await settledToggle.click();
        assert.equal(await settledToggle.getAttribute("aria-expanded"), "true");
        await choices.getByRole("button", {name:/Synthetic Settled Summary/}).waitFor();
        await choices.getByRole("button", {name:/Synthetic Settled Choice/}).waitFor();

        const labels = await choices.locator("button").evaluateAll(els =>
          els.map(el => el.getAttribute("aria-label") || el.textContent?.trim() || ""));
        const pos = (re) => labels.findIndex(s => re.test(s));
        const workingPos = pos(/^Working(\s+\d+)?$/);
        const settledPos = pos(/^Settled(\s+\d+)?$/);
        assert.ok(workingPos > 0 && settledPos > workingPos, `unexpected section order: ${labels.join(" | ")}`);
        for (const openRe of [/Synthetic Attention Approval/, /Synthetic Review Plan/, /Synthetic Open Choice/]) {
          assert.ok(pos(openRe) >= 0 && pos(openRe) < workingPos, `open thread out of order: ${openRe}`);
        }
        for (const workRe of [/Synthetic Active Summary/, /Synthetic Active Choice/]) {
          assert.ok(pos(workRe) > workingPos && pos(workRe) < settledPos, `working thread out of order: ${workRe}`);
        }
        for (const settledRe of [/Synthetic Settled Summary/, /Synthetic Settled Choice/]) {
          assert.ok(pos(settledRe) > settledPos, `settled thread out of order: ${settledRe}`);
        }

        await choices.getByRole("button", {name:/Synthetic Active Choice/}).click();
        await h.sendsNothing("selecting running choice");
        const queueBtn = picker.getByRole("button", {name:"Queue", exact:true});
        await queueBtn.waitFor({state:"visible"});
        assert.equal(await queueBtn.isDisabled(), false);
        await queueBtn.click();
        await h.called("t3_send_prompt");
        assert.deepEqual((await h.calls("t3_send_prompt")).map(c => c.args), [
          {text:"synthetic parakeet words", threadId:"synth-c-work", createNew:false},
        ]);
      }),

    test("[V42] Section toggles work and clearing search restores manually toggled state",
      {voice:{destination:"auto"}}, {
        voice:{pasteLands:false},
        t3:{
          projects:[{id:"p1", title:"Synthetic Repo", icon:null}],
          threads:[
            synthThread({id:"synth-open-a", title:"Synthetic Attention Item", status:"waiting", waiting:true, section:"open"}),
            synthThread({id:"synth-work-a", title:"Synthetic Runner Alpha", status:"running", running:true, section:"working"}),
            synthThread({id:"synth-settled-a", title:"Synthetic Settled Spec", status:"completed", running:false, section:"settled"}),
          ],
        },
      }, async h => {
        await h.setChoices([
          {id:"synth-settled-b", title:"Synthetic Archived Backlog", projectId:"p1", groupName:"Milestones", section:"settled", running:false},
        ]);
        await h.dictate();
        await h.waitView("card");
        await h.called("t3_thread_choices");

        const picker = h.page.getByRole("region", {name:"Send dictation"});
        const choices = picker.getByRole("group", {name:"Choose a thread"});
        const search = picker.getByLabel("Find a thread");
        const workingToggle = choices.getByRole("button", {name:/^Working(\s+\d+)?$/});
        const settledToggle = choices.getByRole("button", {name:/^Settled(\s+\d+)?$/});

        assert.equal(await workingToggle.getAttribute("aria-expanded"), "true");
        assert.equal(await settledToggle.getAttribute("aria-expanded"), "false");

        await workingToggle.click();
        assert.equal(await workingToggle.getAttribute("aria-expanded"), "false");
        assert.equal(await choices.getByRole("button", {name:/Synthetic Runner Alpha/}).count(), 0);

        await settledToggle.click();
        assert.equal(await settledToggle.getAttribute("aria-expanded"), "true");
        await choices.getByRole("button", {name:/Synthetic Settled Spec/}).waitFor();
        await choices.getByRole("button", {name:/Synthetic Archived Backlog/}).waitFor();

        await search.fill("Runner Alpha");
        await choices.getByRole("button", {name:/Synthetic Runner Alpha/}).waitFor();
        assert.equal(await workingToggle.getAttribute("aria-expanded"), "true");
        assert.equal(await settledToggle.count(), 0);

        await search.fill("");
        assert.equal(await workingToggle.getAttribute("aria-expanded"), "false");
        assert.equal(await choices.getByRole("button", {name:/Synthetic Runner Alpha/}).count(), 0);
        assert.equal(await settledToggle.getAttribute("aria-expanded"), "true");
        await choices.getByRole("button", {name:/Synthetic Settled Spec/}).waitFor();
        await choices.getByRole("button", {name:/Synthetic Archived Backlog/}).waitFor();

        await settledToggle.click();
        assert.equal(await settledToggle.getAttribute("aria-expanded"), "false");
        assert.equal(await choices.getByRole("button", {name:/Synthetic Archived Backlog/}).count(), 0);

        await search.fill("Milestones");
        assert.equal(await settledToggle.getAttribute("aria-expanded"), "true");
        await choices.getByRole("button", {name:/Synthetic Archived Backlog/}).click();
        await h.sendsNothing("selecting collapsed settled search match");
        await picker.getByRole("button", {name:"Send", exact:true}).click();
        await h.called("t3_send_prompt");
        assert.deepEqual((await h.calls("t3_send_prompt")).map(c => c.args), [
          {text:"synthetic parakeet words", threadId:"synth-settled-b", createNew:false},
        ]);
      }),

    test("[V43] Collapsing a section or clearing search never allows sending to a hidden recipient",
      {voice:{destination:"auto"}}, {
        voice:{pasteLands:false},
        t3:{
          projects:[{id:"p1", title:"Synthetic Repo", icon:null}],
          threads:[
            synthThread({id:"synth-open-1", title:"Synthetic Open Task", status:"waiting", waiting:true, section:"open"}),
            synthThread({id:"synth-work-1", title:"Synthetic Busy Worker", status:"running", running:true, section:"working"}),
            synthThread({id:"synth-settled-1", title:"Synthetic Closed Audit", status:"completed", running:false, section:"settled"}),
          ],
        },
      }, async h => {
        await h.setChoices([]);
        await h.dictate();
        await h.waitView("card");
        await h.called("t3_thread_choices");

        const picker = h.page.getByRole("region", {name:"Send dictation"});
        const choices = picker.getByRole("group", {name:"Choose a thread"});
        const search = picker.getByLabel("Find a thread");
        const workingToggle = choices.getByRole("button", {name:/^Working(\s+\d+)?$/});
        const settledToggle = choices.getByRole("button", {name:/^Settled(\s+\d+)?$/});
        const sendBtn = picker.getByRole("button", {name:"Send", exact:true});
        const queueBtn = picker.getByRole("button", {name:"Queue", exact:true});

        const workRow = choices.getByRole("button", {name:/Synthetic Busy Worker/});
        await workRow.click();
        assert.equal(await workRow.getAttribute("aria-pressed"), "true");
        assert.equal(await queueBtn.isDisabled(), false);

        await workingToggle.click();
        assert.equal(await workingToggle.getAttribute("aria-expanded"), "false");
        assert.equal(await workRow.count(), 0);
        assert.equal(await queueBtn.count(), 0);
        assert.equal(await sendBtn.isDisabled(), true);
        await h.sendsNothing("collapsing selected working thread");

        await workingToggle.click();
        assert.equal(await workRow.getAttribute("aria-pressed"), "false");
        assert.equal(await sendBtn.isDisabled(), true);

        await settledToggle.click();
        const settledRow = choices.getByRole("button", {name:/Synthetic Closed Audit/});
        await settledRow.click();
        assert.equal(await settledRow.getAttribute("aria-pressed"), "true");
        assert.equal(await sendBtn.isDisabled(), false);

        await settledToggle.click();
        assert.equal(await settledToggle.getAttribute("aria-expanded"), "false");
        assert.equal(await settledRow.count(), 0);
        assert.equal(await sendBtn.isDisabled(), true);
        await h.sendsNothing("collapsing selected settled thread");

        await settledToggle.click();
        assert.equal(await settledRow.getAttribute("aria-pressed"), "false");
        assert.equal(await sendBtn.isDisabled(), true);
        await settledToggle.click();

        await search.fill("Closed Audit");
        await settledRow.click();
        assert.equal(await sendBtn.isDisabled(), false);
        await search.fill("");
        assert.equal(await settledToggle.getAttribute("aria-expanded"), "false");
        assert.equal(await settledRow.count(), 0);
        assert.equal(await sendBtn.isDisabled(), true);
        await h.sendsNothing("clearing search hides selected settled thread");

        const openRow = choices.getByRole("button", {name:/Synthetic Open Task/});
        await openRow.click();
        assert.equal(await openRow.getAttribute("aria-pressed"), "true");
        await workingToggle.click();
        assert.equal(await workingToggle.getAttribute("aria-expanded"), "false");
        assert.equal(await openRow.getAttribute("aria-pressed"), "true");
        assert.equal(await sendBtn.isDisabled(), false);
        await sendBtn.click();
        await h.called("t3_send_prompt");
        assert.deepEqual((await h.calls("t3_send_prompt")).map(c => c.args), [
          {text:"synthetic parakeet words", threadId:"synth-open-1", createNew:false},
        ]);
      }),

    test("[V44] Moving a selected thread into collapsed Settled clears it before send",
      {voice:{destination:"auto"}}, {
        voice:{pasteLands:false},
        t3:{
          projects:[{id:"p1", title:"Synthetic Repo", icon:null}],
          threads:[
            synthThread({id:"synth-open-live", title:"Synthetic Open Followup", status:"waiting", waiting:true, section:"open"}),
            synthThread({id:"synth-moving", title:"Synthetic Finishing Job", status:"running", running:true, section:"working"}),
          ],
        },
      }, async h => {
        await h.setChoices([]);
        await h.dictate();
        await h.waitView("card");
        await h.called("t3_thread_choices");

        const picker = h.page.getByRole("region", {name:"Send dictation"});
        const choices = picker.getByRole("group", {name:"Choose a thread"});
        const settledToggle = choices.getByRole("button", {name:/^Settled(\s+\d+)?$/});
        const sendBtn = picker.getByRole("button", {name:"Send", exact:true});
        const queueBtn = picker.getByRole("button", {name:"Queue", exact:true});
        const movingRow = choices.getByRole("button", {name:/Synthetic Finishing Job/});

        await movingRow.click();
        assert.equal(await queueBtn.isDisabled(), false);

        const nextThreads = [
          synthThread({id:"synth-open-live", title:"Synthetic Open Followup", status:"waiting", waiting:true, section:"open"}),
          synthThread({id:"synth-moving", title:"Synthetic Finishing Job", status:"completed", running:false, section:"settled"}),
        ];
        await h.page.evaluate((threads) => window.__HUD__.setT3({ threads }), nextThreads);

        await settledToggle.waitFor({state:"visible"});
        assert.equal(await settledToggle.getAttribute("aria-expanded"), "false");
        assert.equal(await movingRow.count(), 0);
        assert.equal(await queueBtn.count(), 0);
        assert.equal(await sendBtn.isDisabled(), true);
        await h.sendsNothing("selected thread moved into collapsed Settled");

        await settledToggle.click();
        assert.equal(await settledToggle.getAttribute("aria-expanded"), "true");
        assert.equal(await movingRow.getAttribute("aria-pressed"), "false");
        assert.equal(await sendBtn.isDisabled(), true);

        await movingRow.click();
        assert.equal(await queueBtn.count(), 0);
        assert.equal(await sendBtn.isDisabled(), false);
        await sendBtn.click();
        await h.called("t3_send_prompt");
        assert.deepEqual((await h.calls("t3_send_prompt")).map(c => c.args), [
          {text:"synthetic parakeet words", threadId:"synth-moving", createNew:false},
        ]);
      }),

    test("[V01] Startup is passive and Settings holds Voice, Alerts and the only Quit", undefined, {}, async (h) => {
      for (const cmd of ["voice_begin", "voice_download", "voice_transcribe", "voice_deliver"]) assert.equal(await h.count(cmd), 0, `${cmd} at startup`);
      await h.openCard();
      assert.equal(await h.button(NAMES.quit).count(), 0, "no Quit on the main card");
      await h.gear.click();
      await h.showView(NAMES.alertsView);
      await h.showView(NAMES.voiceView);
      await h.page.mouse.move(158, 2);
      await h.emit("hud:hover", { inside: false });
      await sleep(3400);
      assert.equal((await h.snap()).view, "card", "settings must not auto-collapse");
      assert.equal(await h.count("voice_begin"), 0, "opening settings must not record");
      assert.equal(await h.count("voice_download"), 0, "opening settings must not download");
      await h.page.keyboard.press("Escape");
      await h.waitView("notch");
    }),

    test("[V02] Red Quit Pulse quits once, only when clicked", undefined, {}, async (h) => {
      await h.openCard();
      await h.gear.click();
      const quit = h.button(NAMES.quit);
      await quit.waitFor({ state: "visible" });
      assert.equal(await h.count("quit_pulse"), 0);
      const red = await quit.evaluate((el) => {
        const style = getComputedStyle(el);
        const canvas = document.createElement("canvas").getContext("2d", { willReadFrequently: true });
        return [style.color, style.backgroundColor, style.borderTopColor].some((color) => {
          canvas.clearRect(0, 0, 1, 1); canvas.fillStyle = color; canvas.fillRect(0, 0, 1, 1);
          const [r, g, b, a] = canvas.getImageData(0, 0, 1, 1).data;
          return a > 20 && r > 120 && r > g * 1.3 && r > b * 1.3;
        });
      });
      assert.ok(red, "Quit must be red");
      await quit.click();
      await h.called("quit_pulse");
      await sleep(100);
      assert.equal(await h.count("quit_pulse"), 1);
    }),

    test("[V03] Voice choices made in Settings survive a reload and reach the recognizer", undefined, {}, async (h) => {
      await h.openSettings(NAMES.voiceView);
      await h.choose(option.model("Cohere"));
      await h.choose(option.destination("Paste"));
      await h.choose(option.device("CPU"));
      await h.page.getByRole("combobox", { name: NAMES.micInput }).click();
      await h.page.getByRole("option", {name: "Synthetic USB mic"}).click();
      await h.page.getByRole("textbox", { name: NAMES.words }).fill("Tauri, useMemo\nPulse, tauri");
      await h.page.waitForFunction((k) => JSON.parse(localStorage.getItem(k) || "{}").voice?.words?.includes("Pulse"), KEY, { timeout: 2000 });
      const before = await h.saved();
      assert.equal(before.version, 1);
      assert.deepEqual([before.voice.model, before.voice.destination, before.voice.device, before.voice.mic], ["cohere", "paste", "cpu", "synth-mic"]);

      await h.page.reload();
      await h.page.waitForFunction(() => window.__HUD__?.snap().lastHitRect);
      assert.deepEqual(await h.saved(), before);
      await h.dictate();
      await h.called("voice_deliver");
      assert.deepEqual((await h.calls("voice_begin"))[0].args, { mic: "synth-mic" });
      const [{ args }] = await h.calls("voice_transcribe");
      assert.deepEqual(args, { model: "cohere", endpoint: "", customModel: "", modelPath: "", words: "Tauri, useMemo, Pulse", device: "cpu" });
      assert.equal((await h.calls("voice_deliver"))[0].args.destination, "paste");
    }),

    test("[V04] Damaged settings fall back field by field", JSON.stringify({ version: 1, voice: { model: "nope", destination: "thread!", words: "Keep" }, alerts: { completed: -5, review: "off" } }), {}, async (h) => {
      await h.emit("t3:event", { kind: "review", threadId: "r", title: "Muted" });
      await sleep(200);
      assert.equal((await h.snap()).view, "notch", "valid Off choice must survive");
      await h.emit("t3:event", { kind: "completed", threadId: "c", title: "Shown" });
      await h.waitView("notice");
      await h.waitView("notch", 3600);
      await h.dictate();
      await h.called("voice_deliver");
      const [{ args }] = await h.calls("voice_transcribe");
      assert.deepEqual([args.model, args.words], ["parakeet", "Keep"]);
      assert.equal((await h.calls("voice_deliver"))[0].args.destination, "auto");
      await h.sendsNothing("damaged destination");
    }),

    test("[V05] Hold to dictate, release to copy, with stop and cancel visible", {}, {}, async (h) => {
      await h.hotkey("press");
      await h.called("voice_begin");
      await h.waitView("voice");
      await h.button(NAMES.stop).waitFor({ state: "visible" });
      await h.button(NAMES.cancel).waitFor({ state: "visible" });
      await h.hotkey("press");
      await h.emit("voice:level", { level: 0.7 });
      await sleep(HOLD_MS);
      assert.equal(await h.count("voice_begin"), 1, "key repeat must not restart recording");
      assert.equal(await h.count("voice_end"), 0);
      await h.hotkey("release");
      await h.called("voice_deliver");
      assert.deepEqual((await h.calls("voice_transcribe")).map((c) => c.args), [{ model: "parakeet", endpoint: "", customModel: "", modelPath: "", words: "", device: "auto" }]);
      assert.deepEqual((await h.calls("voice_deliver")).map((c) => c.args), [{ text: "synthetic parakeet words", destination: "copy" }]);
      await h.sendsNothing("copy");
    }),

    test("[V06] The Pulse mic records on click and its Stop button fills the draft", { voice: { destination: "thread" } }, {}, async (h) => {
      await h.openCard();
      await h.button(NAMES.mic).click();
      await h.called("voice_begin");
      await h.button(NAMES.stop).click();
      await h.page.waitForFunction(() => window.__HUD__.snap().composerVal === "synthetic parakeet words", null, { timeout: 3000 });
      assert.deepEqual([await h.count("voice_begin"), await h.count("voice_end"), await h.count("voice_deliver")], [1, 1, 0]);
      await h.sendsNothing("mic button, even with the shortcut set to Thread");
    }),

    test("[V07] Paste delivers once, and a copy fallback is reported as copied", { voice: { destination: "paste" } }, {}, async (h) => {
      await h.dictate();
      await h.called("voice_deliver");
      await h.button("Pasted").waitFor({ state: "visible" });
      await h.setVoice({ pasteLands: false });
      await h.dictate();
      await h.called("voice_deliver", 2);
      await h.button(/copied/i).waitFor({ state: "visible" });
      assert.deepEqual((await h.calls("voice_deliver")).map((c) => c.args.destination), ["paste", "paste"]);
      await h.sendsNothing("paste");
    }),

    test("[V08] Draft adds an editable transcript, keeps existing text and never submits", { voice: { destination: "draft" } }, {}, async (h) => {
      await h.openCard();
      const ask = h.page.getByLabel("Ask T3");
      await ask.fill("Typed first");
      await h.dictate();
      await h.page.waitForFunction(() => window.__HUD__.snap().composerVal?.includes("synthetic parakeet words"), null, { timeout: 3000 });
      const value = (await h.snap()).composerVal;
      assert.ok(value.startsWith("Typed first"), `draft lost: ${value}`);
      await h.waitView("card");
      await ask.press("End");
      await ask.pressSequentially("!");
      assert.equal((await h.snap()).composerVal, `${value}!`);
      assert.equal(await h.count("voice_deliver"), 0, "draft must not touch the clipboard");
      await h.sendsNothing("draft");
    }),

    test("[V09] Copy, cancel and failure leave a typed draft untouched", {}, {}, async (h) => {
      const draft = "My unfinished thought";
      const kept = (why) => h.page.getByRole("textbox", { name: "Ask T3" }).click().then(async () => assert.equal((await h.snap()).composerVal, draft, `draft after ${why}`));
      await h.openCard();
      await h.page.getByLabel("Ask T3").fill(draft);
      await h.dictate();
      await h.called("voice_deliver");
      await kept("copy");
      await h.hold();
      await h.hotkey("cancel");
      await kept("cancel");
      await h.setVoice({ fail: { voice_transcribe: "Synthetic recognizer failure" } });
      await h.dictate();
      await h.button(NAMES.dismiss).click();
      await kept("failure");
      await h.openSettings(NAMES.voiceView);
      await h.page.keyboard.press("Escape");
      await h.waitView("notch");
      await h.openCard();
      await kept("settings and collapse");
      await h.sendsNothing("draft preservation");
    }),

    test("[V10] Create thread sends once to a new thread, never the pinned one", { voice: { destination: "thread" } }, { config: { pinnedThreadId: "synth-live-1" } }, async (h) => {
      await h.dictate();
      await h.called("t3_send_prompt");
      await sleep(200);
      assert.deepEqual((await h.calls("t3_send_prompt")).map((c) => c.args), [{ text: "synthetic parakeet words", threadId: null, createNew: true }]);
    }),

    test("[V11] Choosing Create thread shows the full access caution", undefined, {}, async (h) => {
      await h.openSettings(NAMES.voiceView);
      assert.equal(await h.page.getByText(/full access/i).filter({ visible: true }).count(), 0);
      await h.choose(option.destination("Thread"));
      await h.page.getByText(/full access/i).first().waitFor({ state: "visible", timeout: 2000 });
      assert.equal((await h.saved()).voice.destination, "thread");
      await h.sendsNothing("selecting a destination");
    }),

    test("[V12] A failed new thread keeps the transcript to copy and is not resent", { voice: { destination: "thread" } }, { voice: { transcripts: { parakeet: "FAIL: synthetic words" } } }, async (h) => {
      await h.dictate();
      await h.called("t3_send_prompt");
      await h.button("Dictation details").click();
      await h.button(NAMES.copy).waitFor({ state: "visible", timeout: 3000 });
      await sleep(600);
      assert.equal(await h.count("t3_send_prompt"), 1, "failed sends must not repeat");
      await h.button(NAMES.copy).click();
      await h.called("voice_deliver");
      assert.deepEqual((await h.calls("voice_deliver"))[0].args, { text: "FAIL: synthetic words", destination: "copy" });
      assert.equal(await h.count("t3_send_prompt"), 1);
    }),

    test("[V13] A failed transcription can be retried with the same recording", {}, { voice: { fail: { voice_transcribe: "Synthetic recognizer failure" } } }, async (h) => {
      await h.dictate();
      await h.called("voice_transcribe");
      await h.button("Dictation details").click();
      const retry = h.button(NAMES.retry);
      await retry.waitFor({ state: "visible", timeout: 3000 });
      assert.equal(await h.count("voice_deliver"), 0);
      const { clip } = await h.native();
      await h.setVoice({ fail: {} });
      await retry.click();
      await h.called("voice_deliver");
      assert.equal(await h.count("voice_begin"), 1);
      assert.deepEqual((await h.native()).heard, [{ model: "parakeet", clip }]);
      await h.sendsNothing("retry");
    }),

    test("[V14] Every cancel route turns the mic off and delivers nothing", { voice: { destination: "thread" } }, {}, async (h) => {
      const routes = {
        hotkey: () => h.hotkey("cancel"),
        escape: () => h.page.keyboard.press("Escape"),
        button: () => h.button(NAMES.cancel).click(),
      };
      let n = 0;
      for (const [name, cancel] of Object.entries(routes)) {
        n++;
        await h.hold(); await h.waitView("voice");
        await cancel();
        await h.called("voice_cancel", n);
        await h.hotkey("release");
        await sleep(120);
        const { recording, clip } = await h.native();
        assert.deepEqual([recording, clip], [false, null], `${name} left audio behind`);
      }
      assert.equal(await h.count("voice_transcribe"), 0);
      assert.equal(await h.count("voice_deliver"), 0);
      await h.sendsNothing("cancel");
    }),

    test("[V15] Cancelling during transcription drops the late result", { voice: { destination: "thread" } }, { voice: { hold: ["voice_transcribe"] } }, async (h) => {
      await h.dictate();
      await h.called("voice_transcribe");
      await h.hotkey("cancel");
      await h.called("voice_cancel");
      await h.release("voice_transcribe");
      await h.sendsNothing("late transcript");
      assert.equal(await h.count("voice_deliver"), 0);
    }),

    test("[V16] Releasing while the mic is still opening finishes as soon as it opens", {}, { voice: { hold: ["voice_begin"] } }, async (h) => {
      await h.hold();
      await h.hotkey("release");
      await h.release("voice_begin");
      await h.called("voice_deliver");
      assert.equal((await h.native()).recording, false);
      await h.sendsNothing("early release");
    }),

    test("[V16b] A quick tap keeps listening, visibly, until a second press in toggle mode", {voice:{mode:"toggle"}}, {}, async (h) => {
      await h.hotkey("press"); await h.hotkey("release");
      await h.called("voice_begin");
      await h.waitView("voice");
      await h.button(NAMES.stop).waitFor({ state: "visible" });
      await h.button(NAMES.cancel).waitFor({ state: "visible" });
      assert.equal(await h.count("voice_end"), 0);
      await h.hotkey("press"); await h.hotkey("release");
      await h.called("voice_deliver");
      assert.deepEqual([await h.count("voice_begin"), await h.count("voice_end"), (await h.native()).recording], [1, 1, false]);
      await h.sendsNothing("tap");
    }),

    test("[V17] Recording finishes itself at 89 seconds", {}, {}, async (h) => {
      await h.page.clock.install();
      await h.hotkey("press");
      await h.called("voice_begin");
      await h.waitView("voice");
      await h.page.clock.runFor(87_000);
      assert.equal(await h.count("voice_end"), 0, "stopped early");
      await h.page.clock.runFor(2_500);
      await h.called("voice_end");
      await h.called("voice_deliver");
      await h.hotkey("release");
      await sleep(100);
      assert.equal(await h.count("voice_end"), 1, "late key release must not end twice");
    }),

    test("[V18] Compare runs installed models in turn on one clip and never delivers", { voice: { destination: "thread", mic: "synth-mic" } }, { voice: { hold: ["voice_transcribe"] } }, async (h) => {
      await h.recordTestClip();
      await h.called("voice_transcribe");
      await sleep(150);
      assert.equal(await h.count("voice_transcribe"), 1, "models must run one at a time");
      await h.release("voice_transcribe");
      const results = h.page.getByRole("list", { name: "Comparison results" });
      for (const text of ["synthetic parakeet words", "synthetic cohere words", "123 ms", "456 ms"]) await results.getByText(text).waitFor({ state: "visible" });
      assert.equal((await h.calls("voice_begin"))[0].args.mic, "synth-mic", "the test uses the chosen mic");
      const { heard } = await h.native();
      assert.deepEqual(heard.map((x) => x.model), ["parakeet", "cohere"], "only installed models");
      assert.equal(new Set(heard.map((x) => x.clip)).size, 1, "same recording for each model");
      await h.button(NAMES.compareAgain).click();
      await h.called("voice_transcribe", 4);
      assert.equal(new Set((await h.native()).heard.map((x) => x.clip)).size, 1, "a rerun reuses the recording");
      assert.equal(await h.count("voice_begin"), 1);
      await h.page.keyboard.press("Escape");
      await h.page.waitForFunction(() => window.__HUD__.voice().clip === null, null, { timeout: 2000 });
      assert.equal(await h.count("voice_deliver"), 0);
      await h.sendsNothing("compare");
    }),

    test("[V18b] Leaving Voice during a comparison stops the queue and discards the clip", { voice: { destination: "thread" } }, { voice: { hold: ["voice_transcribe"] } }, async (h) => {
      await h.recordTestClip();
      await h.called("voice_transcribe");
      await h.showView(NAMES.alertsView);
      await h.called("voice_cancel");
      await h.release("voice_transcribe");
      await h.sendsNothing("abandoned comparison");
      assert.deepEqual([await h.count("voice_transcribe"), await h.count("voice_deliver"), (await h.native()).clip], [1, 0, null]);
    }),

    test("[V19] With no model installed, nothing downloads until asked", {}, { voice: { models: ["parakeet", "cohere", "nano", "qwen"].map((id) => ({ id, name: id, bytes: 2e8, installed: false })), hold: ["voice_download"] } }, async (h) => {
      await h.hotkey("press");
      await h.button("Dictation details").click();
      await h.page.getByText(/no voice model installed/i).first().waitFor({ state: "visible", timeout: 3000 });
      await h.hotkey("release");
      assert.equal(await h.count("voice_begin"), 0, "nothing to record for");
      await h.button(NAMES.dismiss).click();
      await h.openSettings(NAMES.voiceView);
      assert.equal(await h.count("voice_download"), 0);
      await h.button(NAMES.download).first().click();
      await h.called("voice_download");
      const [{ args }] = await h.calls("voice_download");
      await h.emit("voice:download", { id: args.id, received: 5e7, total: 2e8 });
      await h.page.getByText("25%").waitFor({ state: "visible" });
      await h.button(NAMES.cancelDownload).click();
      await h.called("voice_cancel_download");
      assert.deepEqual((await h.calls("voice_cancel_download"))[0].args, args);
      await h.release("voice_download");
      assert.equal(await h.count("voice_download"), 1);
    }),

    test("[V20] Alert choices made in Settings survive a reload", undefined, {}, async (h) => {
      await h.openSettings(NAMES.alertsView);
      await h.choose(option.alert("Completed", "Off"));
      await h.choose(option.alert("Needs review", "6 seconds"));
      await h.choose(option.alert("Waiting for input", "Stay until dismissed"));
      await h.page.waitForFunction((k) => JSON.parse(localStorage.getItem(k) || "{}").alerts?.waiting === "stay", KEY, { timeout: 2000 });
      const want = { completed: "off", review: 6000, waiting: "stay", failed: 3000 };
      assert.deepEqual((await h.saved()).alerts, want);
      await h.page.reload();
      await h.page.waitForFunction(() => window.__HUD__?.snap().lastHitRect);
      assert.deepEqual((await h.saved()).alerts, want);
      await h.emit("t3:event", { kind: "completed", threadId: "c", title: "Muted" });
      await sleep(200);
      assert.equal((await h.snap()).view, "notch");
      await h.emit("t3:event", { kind: "waiting", threadId: "w", title: "Shown" });
      await h.waitView("notice");
    }),

    test("[V21] Off, timed and persistent alerts follow their own rules", { alerts: { completed: "off", review: 6000, waiting: "stay" } }, {}, async (h) => {
      const send = (kind) => h.emit("t3:event", { kind, threadId: kind, title: kind });
      const row = (kind) => h.page.locator(`.notification[data-kind="${kind}"]`);
      for (const kind of ["completed", "started"]) await send(kind);
      await sleep(200);
      assert.equal((await h.snap()).view, "notch");
      const start = Date.now();
      for (const kind of ["waiting", "review", "failed"]) await send(kind);
      await h.waitView("notice");
      assert.equal(await h.page.locator(".notification:visible").count(), 3);
      assert.equal(await row("waiting").locator(".countdown:visible").count(), 0, "persistent alert has no countdown");
      assert.equal(await row("failed").locator(".countdown:visible").count(), 1);
      await row("failed").waitFor({ state: "detached", timeout: 4000 });
      const failedMs = Date.now() - start;
      assert.equal(await row("review").count(), 1);
      await row("review").waitFor({ state: "detached", timeout: 4000 });
      const reviewMs = Date.now() - start;
      assert.ok(failedMs >= 2800 && failedMs < 4000, `failed lasted ${failedMs}ms`);
      assert.ok(reviewMs >= 5800 && reviewMs < 7000, `review lasted ${reviewMs}ms`);
      assert.equal((await h.snap()).view, "notice", "persistent alert must remain");
      assert.equal((await h.calls("set_hit_rect")).at(-1).args.expanded, false, "clicks elsewhere must not dismiss a persistent alert");
      await h.button(NAMES.dismiss).first().click();
      await h.waitView("notch");
      assert.equal(await h.count("open_t3_thread"), 0, "dismissing must not open the thread");
    }),

    test("[V22] Alerts raised while dictating wait for dictation to finish", { alerts: { waiting: "stay" } }, {}, async (h) => {
      await h.hold(); await h.waitView("voice");
      await h.emit("t3:event", { kind: "waiting", threadId: "w", title: "Queued" });
      await sleep(150);
      assert.equal((await h.snap()).view, "voice");
      await h.hotkey("cancel");
      await h.waitView("notice");
      await h.page.locator('.notification[data-kind="waiting"]').waitFor({ state: "visible" });
    }),

    test("[V23] Settings and the composer keep a draft typed before a shortcut dictation", { voice: { destination: "draft" } }, {}, async (h) => {
      await h.emit("hud:action", { action: "quick_command" });
      await h.waitView("card");
      await h.page.keyboard.type("Before");
      await h.openSettings(NAMES.voiceView);
      await h.dictate();
      await h.page.waitForFunction(() => !window.__HUD__.voice().recording && window.__HUD__.calls("voice_cancel").length > 0);
      await h.gear.or(h.page.locator(".panel header").getByRole("button", { name: "Close settings" })).click();
      await h.page.waitForFunction(() => window.__HUD__.snap().composerVal === "Before synthetic parakeet words", null, { timeout: 3000 });
      await h.sendsNothing("draft behind settings");
    }),

    test("[V24] A lost microphone discards the recording, and the native limit finishes it", { voice: { destination: "thread" } }, {}, async (h) => {
      await h.hold();
      await h.emit("voice:stopped", { reason: "error", message: "Synthetic unplug" });
      await h.called("voice_cancel");
      await h.hotkey("release");
      await h.sendsNothing("lost microphone");
      assert.deepEqual([await h.count("voice_transcribe"), (await h.native()).clip], [0, null]);
      await h.hold();
      await h.emit("voice:stopped", { reason: "max", message: null });
      await h.called("t3_send_prompt");
      await h.hotkey("release");
      await sleep(150);
      assert.deepEqual([await h.count("voice_end"), await h.count("t3_send_prompt")], [1, 1]);
    }),

    test("[V25] Local endpoint and local file settings remain independent and opt-in", {}, {}, async (h) => {
      await h.openSettings(NAMES.voiceView);
      await h.choose("Use local endpoint");
      const url = h.page.getByLabel("Endpoint URL");
      await url.fill("https://speech.example.com/v1/audio/transcriptions");
      assert.equal(await url.getAttribute("aria-invalid"), "true");
      await url.fill("http://127.0.0.1:8080/v1/audio/transcriptions");
      await h.page.getByLabel("Endpoint model name").fill("demo");
      await h.page.keyboard.press("Escape");
      await h.dictate();
      await h.called("voice_deliver");
      assert.deepEqual((await h.calls("voice_transcribe"))[0].args, {
        model: "custom", endpoint: "http://127.0.0.1:8080/v1/audio/transcriptions",
        modelPath: "", customModel: "demo", device: "auto", words: "",
      });
      await h.hotkey("cancel");
      await h.openSettings(NAMES.voiceView);
      await h.choose("Use local GGUF file");
      const file = h.page.getByLabel("GGUF file path");
      await file.fill("relative.gguf");
      assert.equal(await file.getAttribute("aria-invalid"), "true");
      await file.fill("C:\\Models\\voice.gguf");
      await h.page.keyboard.press("Escape");
      await h.dictate();
      await h.called("voice_deliver", 2);
      assert.deepEqual((await h.calls("voice_transcribe"))[1].args, {
        model: "gguf", endpoint: "", modelPath: "C:\\Models\\voice.gguf",
        customModel: "", device: "auto", words: "",
      });
      await h.sendsNothing("custom models");
    }),

    test("[V26] A full persistent stack still shows the latest urgent event", { alerts: { completed: "stay" } }, {}, async (h) => {
      for (let i = 0; i < 4; i++) await h.emit("t3:event", { kind:"completed", threadId: String(i), title:"Build " + i });
      await h.waitView("notice");
      await h.emit("t3:event", { kind: "failed", threadId: "urgent", title: "Test failed" });
      await h.page.locator('.notification[data-kind="failed"]').waitFor({ state: "visible" });
      assert.equal(await h.page.locator(".notification").count(), 4);
      assert.equal(await h.page.locator('.notification[data-thread-id="0"]').count(), 0);
    }),

    test("[V27] First run prefers installed Nano and never sends a shortcut recording by default", undefined,
      { voice: { models: [{ id: "nano", name:"Nano", installed:true, bytes:1 }] } }, async (h) => {
        await h.dictate();
        await h.called("voice_deliver");
        const args = (await h.calls("voice_transcribe"))[0].args;
        assert.equal(args.model, "nano");
        assert.equal(args.words, "T3 Code, Pulse");
        assert.equal((await h.calls("voice_deliver"))[0].args.destination, "auto");
        await h.sendsNothing("first use");
      }),

    test("[V45] Nano dictation transcribes while speaking from the shortcut and the composer mic",
      { voice: { model: "nano", device: "gpu", words: "Tauri, tauri\nPulse" } }, NANO, async (h) => {
        const background = { mic: "default", background: { device: "gpu", words: "Tauri, Pulse" } };
        await h.dictate();
        await h.called("voice_deliver");
        assert.deepEqual((await h.calls("voice_begin"))[0].args, background);
        assert.deepEqual((await h.calls("voice_transcribe"))[0].args, NANO_TRANSCRIBE, "transcribe args unchanged");
        assert.equal((await h.calls("voice_deliver"))[0].args.text, "synthetic nano words");
        await h.openCard();
        await h.button(NAMES.mic).click();
        await h.called("voice_begin", 2);
        assert.deepEqual((await h.calls("voice_begin"))[1].args, background);
        await h.button(NAMES.stop).click();
        await h.page.waitForFunction(() => window.__HUD__.snap().composerVal === "synthetic nano words", null, { timeout: 3000 });
        await h.openSettings(NAMES.voiceView);
        const box = h.page.getByRole("checkbox", { name: NAMES.pauses });
        assert.equal(await box.isChecked(), true, "on by default");
        assert.match(await h.page.locator("#voice-nano-background-hint").textContent(), /private until you stop/);
        await h.sendsNothing("background Nano");
      }),

    test("[V46] Turning pauses off keeps a full clip, persists alone, and other models never ask", { voice: { model: "nano", device: "gpu", words: "Tauri, Pulse", destination: "paste", mic: "synth-mic" } }, NANO, async (h) => {
      await h.openSettings(NAMES.voiceView);
      const before = await h.saved();
      assert.equal(before.voice.nanoBackground, undefined, "older settings default to on without rewriting");
      await h.page.getByRole("checkbox", { name: NAMES.pauses }).uncheck();
      await h.page.waitForFunction((k) => JSON.parse(localStorage.getItem(k) || "{}").voice?.nanoBackground === false, KEY, { timeout: 2000 });
      const after = await h.saved();
      assert.deepEqual({ ...after.voice, nanoBackground: undefined, pillClick: undefined }, { ...before.voice, nanoBackground: undefined, pillClick: undefined }, "other voice settings untouched");
      assert.deepEqual(after.alerts, before.alerts);
      await h.page.reload();
      await h.page.waitForFunction(() => window.__HUD__?.snap().lastHitRect);
      await h.dictate();
      await h.called("voice_deliver");
      assert.deepEqual((await h.calls("voice_begin"))[0].args, { mic: "synth-mic" });
      assert.deepEqual((await h.calls("voice_transcribe"))[0].args, NANO_TRANSCRIBE);

      // Parakeet ignores the saved Nano choice even when it is on, and hides the box.
      await h.openSettings(NAMES.voiceView);
      await h.page.getByRole("checkbox", { name: NAMES.pauses }).check();
      await h.choose(option.model("Parakeet"));
      assert.equal(await h.page.getByRole("checkbox", { name: NAMES.pauses }).count(), 0, "Nano only");
      assert.equal((await h.saved()).voice.nanoBackground, true);
      await h.dictate();
      await h.called("voice_deliver", 2);
      assert.deepEqual((await h.calls("voice_begin"))[1].args, { mic: "synth-mic" });
      assert.equal((await h.calls("voice_transcribe"))[1].args.model, "parakeet");
    }),

    test("[V47] Test models comparison records one full clip even with Nano pauses on", { voice: { model: "nano", destination: "thread" } }, NANO, async (h) => {
      await h.recordTestClip();
      await h.called("voice_transcribe", 2);
      assert.deepEqual((await h.calls("voice_begin"))[0].args, { mic: "default" });
      const { heard } = await h.native();
      assert.deepEqual(heard.map((x) => x.model).sort(), ["nano", "parakeet"]);
      assert.equal(new Set(heard.map((x) => x.clip)).size, 1, "same full recording for each model");
      assert.equal(await h.count("voice_deliver"), 0);
      await h.sendsNothing("comparison with Nano pauses");
    }),

    test("[V48] Nano keeps partial text out of the webview and delivers only after stop", { voice: { model: "nano", destination: "copy" } }, NANO, async (h) => {
      await h.hold();
      assert.equal((await h.calls("voice_begin"))[0].args.background.device, "auto");
      await sleep(250);
      assert.deepEqual([await h.count("voice_end"), await h.count("voice_transcribe"), await h.count("voice_deliver")], [0, 0, 0], "nothing before stop");
      assert.equal(await h.page.getByText("synthetic nano words").count(), 0, "no partial text shown");
      await h.hotkey("release");
      await h.called("voice_deliver");
      assert.deepEqual([await h.count("voice_end"), await h.count("voice_transcribe"), await h.count("voice_deliver")], [1, 1, 1]);

      await h.hold();
      await h.hotkey("cancel");
      await h.called("voice_cancel");
      await sleep(150);
      assert.deepEqual([await h.count("voice_transcribe"), await h.count("voice_deliver"), (await h.native()).recording], [1, 1, false]);
      await h.sendsNothing("cancelled Nano dictation");
    }),

    test("[V49] A new Nano take waits for the previous cancel without losing a quick second tap",
      {voice:{model:"nano",mode:"toggle"}}, {...NANO, voice:{...NANO.voice,hold:["voice_cancel"]}}, async h => {
        await h.hotkey("press"); await h.hotkey("release");
        await h.called("voice_begin");
        await h.hotkey("cancel");
        await h.called("voice_cancel");
        await h.hotkey("press"); await h.hotkey("release");
        await h.hotkey("press"); await h.hotkey("release");
        await sleep(100);
        assert.equal(await h.count("voice_begin"),1);
        assert.equal(await h.count("voice_deliver"),0);
        await h.release("voice_cancel");
        await h.called("voice_begin",2);
        await h.called("voice_deliver");
        assert.equal(await h.count("voice_end"),1);
        assert.equal(await h.count("voice_transcribe"),1);
        assert.equal((await h.native()).recording,false);
      }),

    test("[V50] Nano indicates cold start and idle unload without moving the meter",
      {voice:{model:"nano"}}, NANO, async h => {
        await h.page.locator('.shell[data-nano-cold="true"] .pill-frost').waitFor();
        await h.hold();
        await h.page.locator('.voice[data-nano-cold="true"] .record-light').waitFor();
        const meter = h.page.locator(".meter .level-bars");
        const before = await meter.boundingBox();
        await h.emit("voice:nano-ready", true);
        await h.page.locator('.voice[data-nano-cold="false"] .record-light').waitFor();
        assert.deepEqual(await meter.boundingBox(),before);
        await h.hotkey("cancel");
        await h.waitView("notch");
        assert.equal(await h.page.locator('.shell[data-nano-cold="true"]').count(),0);
        await h.emit("voice:nano-ready", false);
        await h.page.locator('.shell[data-nano-cold="true"] .pill-frost').waitFor();
        assert.equal((await h.snap()).view, "notch");
        assert.equal(await h.count("voice_deliver"),0);
      }),

    test("[V51] Drag the live meter to a new edge during speech without triggering Stop", {voice:{mode:"toggle"}}, {}, async h => {
      await h.hotkey("press"); await h.hotkey("release");
      await h.waitView("voice");
      await h.called("voice_begin");
      const meter = h.button("Stop and transcribe");
      const b = await meter.boundingBox();
      const x = b.x + b.width / 2, y = b.y + b.height / 2;
      await h.page.evaluate(() => window.__HUD__.setDrag({edge:"right", delayMs:90}));
      await h.page.mouse.move(x, y); await h.page.mouse.down();
      await h.page.mouse.move(x+8, y-4);
      await h.called("start_pill_drag");
      assert.deepEqual([await h.count("voice_end"),await h.count("voice_cancel")],[0,0]);
      await h.page.mouse.up();
      await h.page.waitForFunction(() => window.__HUD__.snap().edge === "right");
      await sleep(350);
      assert.equal((await h.snap()).view, "voice");
      assert.equal((await h.native()).recording,true);
      assert.equal((await h.calls("set_hit_rect")).at(-1).args.preserveFocus,true);
      await meter.click();
      await h.called("voice_deliver");
      assert.equal(await h.count("voice_end"),1);
    }),

    test("[V52] No speech auto-dismisses at one second without hiding a later take",
      {voice:{mode:"toggle"}}, {voice:{fail:{voice_transcribe:"No speech detected. Check your microphone and try again."}}}, async h => {
        await h.page.clock.install();
        await h.dictate();
        await h.button("Dictation details").waitFor();
        await h.page.clock.runFor(700);
        await h.waitView("voice");
        await h.page.clock.runFor(400);
        await h.waitView("notch");
        assert.equal(await h.count("voice_deliver"),0);
        await h.setVoice({fail:{},transcripts:{parakeet:"Uh, um."}});
        await h.dictate();
        await h.button("Dictation details").waitFor();
        await h.hotkey("press"); await h.hotkey("release");
        await h.called("voice_begin",3);
        await h.page.clock.runFor(1500);
        await h.button("Stop and transcribe").waitFor();
        assert.equal((await h.native()).recording,true);
        await h.hotkey("cancel");
      }),

    test("[V53] Dragging the card during composer dictation keeps the mic and draft", {}, {}, async h => {
      await h.openCard();
      await h.button(NAMES.mic).click(); await h.called("voice_begin");
      await h.page.locator(".panel header").evaluate(async el => {
        await Promise.all(el.getAnimations().map(anim => anim.finished));
      });
      const header = (await h.snap()).header;
      await h.page.mouse.move(header.left+35,header.top+21);
      await h.page.mouse.down(); await h.page.mouse.move(header.left+49,header.top+24);
      await h.called("start_pill_drag"); await h.page.mouse.up();
      await h.waitView("voice"); await sleep(400);
      assert.equal((await h.native()).recording,true);
      await h.button("Stop and transcribe").click();
      await h.waitView("notch");
      await h.openCard();
      assert.equal((await h.snap()).composerVal,"synthetic parakeet words");
      await h.sendsNothing("dragging composer dictation");
    }),

    test("[V54] An async question on a running thread recovers from state and only fires once per request",
      {}, {}, async h => {
        await h.page.clock.install();
        const ask = key => synthThread({id:"active",running:true,status:"running",waiting:true,
          attentionKey:key, pendingRequestKind:"user_input",title:"Question while running"});
        const update = row => h.page.evaluate(t => window.__HUD__.setT3({threads:[t]}),row);
        await update(ask("input:q1"));
        await h.waitView("notice");
        const notice=h.page.locator('.notification[data-kind="waiting"]');
        assert.equal(await notice.locator(".notice-title").textContent(),"Question while running");
        await h.page.clock.runFor(1900);
        await h.emit("t3:event",{kind:"waiting",threadId:"active",title:"Question while running",attentionKey:"input:q1"});
        await h.emit("hud:action",{action:"collapse"});
        await h.waitView("notice");
        await h.page.clock.runFor(1250);
        await h.waitView("notch");
        await update(ask("input:q1"));
        assert.equal((await h.snap()).view,"notch");
        await update(ask("input:q2"));
        await h.waitView("notice");
        await notice.click();
        await h.called("open_t3_thread");
        assert.equal((await h.calls("open_t3_thread"))[0].args.threadId,"active");
      }),
    test("[V55] Input arriving during dictation gets a fresh timer after stop", {}, {}, async h => {
      await h.page.clock.install();
      await h.hotkey("press");
      await h.waitView("voice");
      await h.emit("t3:event",{kind:"waiting",threadId:"active",title:"Review choice",attentionKey:"input:q3"});
      await h.page.clock.runFor(6000);
      assert.equal((await h.snap()).view,"voice");
      await h.hotkey("cancel");
      await h.waitView("notch");
      await h.page.clock.runFor(300);
      await h.waitView("notice");
      await h.page.clock.runFor(2400);
      assert.equal((await h.snap()).view,"notice");
      await h.page.clock.runFor(800);
      await h.waitView("notch");
    }),
    test("[V56] Startup recovers unresolved input, respects Off, and stays quiet on ordinary running updates",
      {alerts:{review:"off"}}, {t3:{threads:[
        synthThread({id:"async",title:"Waiting",waiting:true,running:true,attentionKey:"input:q"}),
        synthThread({id:"review",title:"Approval",waiting:true,needsReview:true,attentionKey:"approval:a"}),
        synthThread({id:"running",title:"Working",running:true})
      ]}}, async h => {
        await h.waitView("notice");
        const labels = await h.page.locator(".notification .notice-title").allTextContents();
        assert.deepEqual(labels,["Waiting"]);
      }),

    test("[V57] Mute playback defaults on and can be disabled for dictation and test clips", {voice:{model:"nano"}}, NANO, async h => {
      await h.openSettings(NAMES.voiceView);
      const toggle = h.page.getByRole("checkbox", { name: "Mute other apps while recording" });
      assert.equal(await toggle.isChecked(),true);
      await toggle.uncheck();
      assert.equal((await h.saved()).voice.mutePlayback,false);
      await h.collapse();
      await h.dictate();
      await h.called("voice_deliver");
      const args = (await h.calls("voice_begin"))[0].args;
      assert.equal(args.mutePlayback,false);
      assert.ok(args.background);
      await h.hotkey("cancel");
      await h.openSettings(NAMES.voiceView);
      await h.button(NAMES.testOpen).click();
      await h.button(NAMES.testRecord).click();
      await h.called("voice_begin",2);
      assert.deepEqual((await h.calls("voice_begin"))[1].args,{mic:"default",mutePlayback:false});
      await h.button(NAMES.testStop).click();
    }),

    ["[V58] Legacy t3pulse.settings migrates into pulse.settings without losing choices", async (browser) => {
      const legacy = JSON.stringify(settingsWith({
        voice: { model: "cohere", destination: "paste", words: "MigratedTerm" },
        alerts: { completed: "off" },
      }));
      const storageState = {
        cookies: [],
        origins: [{ origin: ORIGIN, localStorage: [{ name: LEGACY_KEY, value: legacy }] }],
      };
      const h = await openHud(browser, NANO, { storageState });
      try {
        await h.page.waitForFunction(
          ([k, oldK]) => localStorage.getItem(k) !== null && localStorage.getItem(oldK) === null,
          [KEY, LEGACY_KEY],
          { timeout: 2500 },
        );
        const migrated = await h.page.evaluate((k) => JSON.parse(localStorage.getItem(k)), KEY);
        assert.equal(migrated.voice.model, "cohere");
        assert.equal(migrated.voice.destination, "paste");
        assert.equal(migrated.voice.words, "MigratedTerm");
        assert.equal(migrated.alerts.completed, "off");
        await h.emit("t3:event", { kind: "completed", threadId: "c", title: "Muted" });
        await sleep(200);
        assert.equal((await h.snap()).view, "notch");
      } finally {
        await h.close();
      }
    }],

    test("[V59] t3:dismiss clears matching persistent alerts and prunes deferred pending alerts",
      { alerts: { waiting: "stay", completed: "stay" } }, {}, async (h) => {
        await h.emit("t3:event", { kind: "waiting", threadId: "t1", title: "Needs input" });
        await h.emit("t3:event", { kind: "completed", threadId: "t2", title: "Done run" });
        await h.waitView("notice");
        assert.equal(await h.page.locator(".notification").count(), 2);
        await h.emit("t3:dismiss", { threadId: "t1", kinds: ["completed"], reason: "restarted" });
        await sleep(60);
        assert.equal(await h.page.locator(".notification").count(), 2, "non-matching kind stays");
        await h.emit("t3:dismiss", { threadId: "t1", kinds: ["waiting", "review"], reason: "resolved" });
        await h.page.locator('.notification[data-thread-id="t1"]').waitFor({ state: "detached" });
        assert.equal(await h.page.locator(".notification").count(), 1);
        await h.emit("t3:dismiss", { threadId: "t2", reason: "visited" });
        await h.waitView("notch");

        // Deferred alert queued while dictating is pruned when t3:dismiss arrives before stop.
        await h.hold();
        await h.waitView("voice");
        await h.emit("t3:event", { kind: "waiting", threadId: "t3", title: "Opened while speaking", attentionKey: "input:q9" });
        await h.emit("t3:dismiss", { threadId: "t3", reason: "visited" });
        await h.hotkey("cancel");
        await sleep(300);
        assert.equal((await h.snap()).view, "notch");
      }),

    test("[V60] Clicking one persistent alert keeps the rest, and card open/close preserves persistent alerts",
      { alerts: { waiting: "stay" } }, {}, async (h) => {
        await h.emit("t3:event", { kind: "waiting", threadId: "p1", title: "First wait" });
        await h.emit("t3:event", { kind: "waiting", threadId: "p2", title: "Second wait" });
        await h.waitView("notice");
        await sleep(420);
        assert.equal(await h.page.locator(".notification").count(), 2);

        await h.page.locator('.notification[data-thread-id="p1"]').click();
        await h.page.locator('.notification[data-thread-id="p1"]').waitFor({ state: "detached" });
        assert.equal((await h.snap()).view, "notice");
        assert.equal(await h.page.locator('.notification[data-thread-id="p2"]').count(), 1);

        await h.emit("hud:action", { action: "open_card" });
        await h.waitView("card");
        await h.emit("hud:action", { action: "collapse" });
        await h.waitView("notice");
        assert.equal(await h.page.locator('.notification[data-thread-id="p2"]').count(), 1);
        await h.page.keyboard.press("Escape");
        await h.waitView("notch");
      }),

    test("[V61] Pill single-click opens and double-click dictates by default, and setting reverses them",
      { voice: { mode: "hold", pillClick: "open" } }, {}, async (h) => {
        const handle = h.page.locator("button.handle");
        await h.page.evaluate(() => window.__HUD__.setT3({ connected: true }));
        const box = await handle.boundingBox();
        const cx = box.x + box.width / 2, cy = box.y + box.height / 2;

        // Default: single click opens panel after double-click window.
        await h.page.mouse.click(cx, cy);
        await h.waitView("card", 1200);
        await h.collapse();

        // Default: double-click starts toggle dictation immediately (even when shortcut mode is hold).
        await h.page.mouse.dblclick(cx, cy);
        await h.called("voice_begin");
        await h.waitView("voice");
        assert.equal((await h.calls("set_hit_rect")).at(-1).args.preserveFocus, true);
        await h.button(NAMES.stop).click();
        await h.called("voice_deliver");
        await h.hotkey("cancel");
        await h.waitView("notch");

        // Switch setting to Start dictation and verify persistence across reload.
        await h.openSettings(NAMES.voiceView);
        await h.choose("Pill click: Start dictation");
        await h.page.waitForFunction((k) => JSON.parse(localStorage.getItem(k) || "{}").voice?.pillClick === "dictate", KEY);
        await h.page.reload();
        await h.page.waitForFunction(() => window.__HUD__?.snap().lastHitRect);
        assert.equal((await h.saved()).voice.pillClick, "dictate");

        // Reversed: single click starts toggle dictation, double-click opens panel.
        await h.page.mouse.click(cx, cy);
        await h.called("voice_begin", 1);
        await h.waitView("voice");
        await h.hotkey("cancel");
        await h.waitView("notch");
        await h.page.mouse.dblclick(cx, cy);
        await h.waitView("card");
      }),

    test("[V62] Untouched copied transcript auto-dismisses after 6s and clears on collapse",
      { voice: { destination: "auto" } }, { voice: { pasteLands: false } }, async (h) => {
        await h.page.clock.install();
        await h.dictate();
        await h.waitView("card");
        await h.page.getByRole("region", { name: "Send dictation" }).waitFor();
        await h.emit("hud:hover", { inside: false });
        await h.page.clock.runFor(5800);
        assert.equal((await h.snap()).view, "card");
        await h.page.clock.runFor(350);
        await h.waitView("notch");
        await h.openCard();
        await h.page.getByLabel("Ask T3").waitFor();

        // Untouched copied transcript also clears when collapsing directly.
        await h.collapse();
        await h.dictate();
        await h.waitView("card");
        await h.page.getByRole("region", { name: "Send dictation" }).waitFor();
        await h.collapse();
        await h.openCard();
        await h.page.getByLabel("Ask T3").waitFor();
      }),

    test("[V63] Cold frost SVG uses zero filter primitives and animates transform/opacity only",
      { voice: { model: "nano" } }, NANO, async (h) => {
        const frost = await h.page.locator(".pill-frost").evaluate(async (el) => {
          const style = getComputedStyle(el);
          const bg = style.backgroundImage;
          const svgMatch = bg.match(/url\("([^"]+)"\)/);
          let svgText = "";
          if (svgMatch) {
            svgText = await fetch(svgMatch[1]).then((r) => r.text());
          }
          return {
            transitionProperty: style.transitionProperty,
            maskImage: style.maskImage,
            svgText,
          };
        });
        assert.doesNotMatch(frost.transitionProperty, /\b(width|height)\b/);
        assert.match(frost.transitionProperty, /\btransform\b/);
        assert.match(frost.transitionProperty, /\bopacity\b/);
        assert.equal(frost.maskImage, "none");
        if (frost.svgText.startsWith("<svg")) {
          assert.doesNotMatch(frost.svgText, /<filter|feTurbulence|feDisplacementMap/i);
        }
      }),

    ...[["linux", false], ["windows", true]].map(([platform, resting]) =>
      test(`[V64] The resting pill ${resting ? "refuses" : "takes"} focus on ${platform}, and dictation never takes it`, {}, { voice: { platform } }, async h => {
        const settled = expected => h.page.waitForFunction(
          want => window.__HUD__.calls("set_hit_rect").at(-1)?.args.preserveFocus === want, expected, { timeout: 2500 });
        await settled(resting);
        await h.hotkey("press");
        await h.waitView("voice");
        await settled(true);
        await h.hotkey("cancel");
        await h.waitView("notch");
        await settled(resting);
        await h.openCard();
        await settled(false);
      })),
  ];
}
