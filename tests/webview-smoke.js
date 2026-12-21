// Injected by the embedded_hud test after the actual page loads.
(async () => {
  const { invoke } = window.__TAURI_INTERNALS__;
  async function until(description, check) {
    const deadline = performance.now() + 7000;
    while (!check()) {
      if (performance.now() > deadline) throw Error(description);
      await new Promise(resolve => setTimeout(resolve, 50));
    }
  }
  try {
    await until("paired startup", () => document.querySelector('.shell[data-ready="true"][data-view="notch"]'));
    const handle = document.querySelector(".handle");
    if (handle.offsetHeight < 38 || handle.offsetWidth < 96) throw Error("undersized target");
    const showing = view => document.querySelector(".shell").dataset.view === view;
    await invoke("sample_notice", { handoff: false });
    await until("completion notice", () => showing("notice"));
    const start = performance.now();
    await until("stacked review and recovered input", () => document.querySelectorAll(".notification").length === 3);
    const inputNotice = document.querySelector('.notification[data-kind="waiting"] .notice-title');
    if (inputNotice?.textContent !== "Question while running") throw Error("missing async input notice");
    const notice = document.querySelector('.notification[data-kind="completed"]');
    const review = document.querySelector('.notification[data-kind="review"]');
    if (notice?.querySelector(".notice-title").textContent !== "Build check" ||
        review?.querySelector(".notice-title").textContent !== "Publish check") {
      throw Error("wrong notification stack");
    }
    await until("notice expiry", () => showing("notch"));
    const elapsed = performance.now() - start;
    if (elapsed < 2800 || elapsed > 3700) throw Error(`expected three-second notice, got ${elapsed}ms`);
    const opacity = () => Number(getComputedStyle(document.querySelector(".shell")).opacity);
    await new Promise(resolve => setTimeout(resolve, 1800));
    if (opacity() < .99) throw Error("resting pill dimmed too early");
    await until("resting fade", () => Math.abs(opacity() - .45) < .01);
    const shape = document.querySelector(".skin-border");
    const outlines = new Set([getComputedStyle(shape).clipPath]);
    const sample = setInterval(() => outlines.add(getComputedStyle(shape).clipPath), 16);
    await invoke("sample_activity");
    await until("live thread", () => document.querySelector(".card") &&
      document.body.textContent.includes("Build check"));
    const reduced = matchMedia("(prefers-reduced-motion: reduce)").matches;
    const duration = getComputedStyle(shape).transitionDuration.split(",")[0];
    if (!reduced && parseFloat(duration) < 0.35) throw Error("missing opening animation");
    await new Promise(resolve => setTimeout(resolve, 510));
    clearInterval(sample);
    if (opacity() < .99) throw Error(`opened card stayed dim (${opacity()}, ${document.querySelector(".shell").dataset.view}, ${outlines.size} frames)`);
    await invoke("check_motion", { samples: outlines.size, duration, reduced });
    await until("provider icon", () => document.querySelector(".provider")?.naturalWidth > 0);
    if (document.querySelector(".thread-group .row .project-badge")?.textContent !== "SP" ||
        document.querySelector(".group-name")?.textContent !== "Release" ||
        document.querySelectorAll(".row-foot .link").length !== 2) throw Error("missing badges");
    const input = document.querySelector('[aria-label="Ask T3"]');
    const fold = document.querySelector('button[aria-label="Collapse"]');
    if (document.querySelector(".brand strong")?.textContent !== "Pulse") throw Error("unexpected brand title");
    if (!fold || document.querySelectorAll("header button").length < 2) throw Error("missing settings or collapse");
    for (const control of [input, fold]) {
      const box = control.getBoundingClientRect();
      if (!box.width || !box.height || box.top < 0 || box.left < 0 ||
          box.bottom > innerHeight || box.right > innerWidth) throw Error("control outside webview");
    }
    function checkSections(container) {
      if (!container.querySelector('[aria-label="Working"][aria-expanded="true"]') ||
          !container.querySelector('[aria-label="Settled"][aria-expanded="false"]') ||
          !container.textContent.includes("In progress") || container.textContent.includes("Closed example")) {
        throw Error("Unexpected default thread sections");
      }
    }
    checkSections(document.querySelector(".thread-section"));
    const before = input.getBoundingClientRect();
    const timer = document.querySelector(".live-row .timer");
    const text = timer.textContent;
    await until("working clock", () => timer.textContent !== text);
    const after = input.getBoundingClientRect();
    if (before.x !== after.x || before.y !== after.y) {
      throw Error(`composer moved on timer tick: (${before.x}, ${before.y}) -> (${after.x}, ${after.y})`);
    }
    const gear = document.querySelector("header .gear");
    if (!gear || !document.querySelector(".composer .mic")) throw Error("missing dictation controls");
    gear.click();
    await until("voice settings", () => document.querySelector('#settings-panel-voice'));
    const binding = await invoke("voice_get_shortcut");
    const linux = binding.platform === "linux";
    if (!binding.ready || binding.shortcut !== (linux ? "F8" : "Ctrl+Alt")) throw Error("missing default shortcut");
    const presets = linux ? [["Off", "Off"], ["F9", "F9"], ["F8", "F8"]]
      : [["Off", "Off"], ["Right Ctrl", "ControlRight"], ["Ctrl + Alt", "Ctrl+Alt"]];
    for (const [label, expected] of presets) {
      const preset = document.querySelector(`[aria-label="Shortcut: ${label}"]`);
      preset.click();
      await until("shortcut saved", () => preset.getAttribute("aria-pressed") === "true" && !preset.disabled);
      if ((await invoke("voice_get_shortcut")).shortcut !== expected) throw Error("shortcut did not save");
    }
    const models = await invoke("voice_models");
    if (models.map(m => m.id).join() !== "parakeet,cohere,nano,qwen") throw Error("unexpected model list");
    await until("local model choices", () => document.querySelectorAll(".model-pick").length === 6);
    if (models.some(m => m.id === "nano" && m.installed)) {
      await until("Nano pause setting", () => document.querySelector("#voice-nano-background")?.checked);
    }
    document.querySelector('[aria-label="Test models"]').click();
    await until("compare ready", () => document.querySelector('[aria-label="Record test clip"]'));
    if (!document.querySelector(".quit") || !document.querySelector('[aria-label="Microphone input"]')) throw Error("missing settings");
    const mic = document.querySelector('[aria-label="Microphone input"]');
    mic.click();
    await until("microphone options", () => document.querySelector(".mic-list"));
    await new Promise(resolve => setTimeout(resolve, 120));
    const list = document.querySelector(".mic-list").getBoundingClientRect();
    const area = document.querySelector(".settings-body").getBoundingClientRect();
    if (list.top < area.top - 1 || list.bottom > area.bottom + 1) throw Error("microphones clipped");
    if (!document.querySelector('[aria-label="Send dictation to: Auto"]')) throw Error("Auto missing");
    document.querySelector("#settings-tab-alerts").click();
    await until("alert settings", () => document.querySelectorAll(".alert-row").length === 4);
    if (document.querySelectorAll(".alert-row .seg button").length !== 20) throw Error("missing alert controls");
    document.querySelector(".settings .done").click();
    await until("leave settings", () => !document.querySelector(".settings"));
    fold.click();
    await until("collapse", () => showing("notch"));
    if (models.some(m => m.installed && (m.id === "parakeet" || m.id === "nano"))) {
      await invoke("sample_tap");
      await until("compact voice", () => document.querySelector('.compact-voice[data-phase="recording"]'));
      await invoke("sample_tap");
      await until("auto fallback", () => document.querySelector(".transcript-picker"));
      const picker = document.querySelector(".transcript-picker");
      if (picker.querySelector("textarea").value !== "Open T3 Code." ||
          !picker.querySelector(".picker-send").disabled || picker.querySelector('[role="alert"]')) {
        throw Error("Unexpected destination or transcript");
      }
      checkSections(picker);
      picker.querySelector('[aria-label="Settled"]').click();
      await until("expand settled", () => picker.textContent.includes("Closed example"));
      picker.querySelector(".picker-actions button").click();
      await until("dismiss transcript", () => !document.querySelector(".transcript-picker"));
      fold.click();
      await until("return to pill", () => showing("notch"));
    }
    if (await invoke("sample_notice", { handoff: true })) {
      await until("clickable update", () => showing("notice"));
      document.querySelector('.notification[data-kind="completed"]').click();
      await until("desktop handoff", () => showing("notch") || showing("card"));
      if (!showing("notch")) throw Error("Desktop launch failed");
    }
    await invoke("sample_activity");
    await until("reopen", () => showing("card"));
    await invoke("smoke_finished");
  } catch (error) {
    await invoke("smoke_failed", { reason: String(error) });
  }
})();
