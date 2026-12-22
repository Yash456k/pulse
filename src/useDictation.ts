import { useEffect, useRef, useState } from "react";
import * as hud from "./bridge";
import { cleanTranscript } from "./cleanTranscript";
import { AUTO_FINISH_MS, dictationBeginArgs, modelProblem, transcribeArgs, type PulseSettings } from "./settings";
import { modelStore, refreshModels } from "./voiceStore";
import type { VoiceDestination, VoiceHotkeyPayload } from "./types";

export type VoicePhase = "idle" | "starting" | "recording" | "transcribing" | "delivering" | "done" | "error";
export type VoiceSource = "hotkey" | "mic";
export type VoiceFailure = "setup" | "begin" | "transcribe" | "deliver";

export interface VoiceSession {
  id: number;
  phase: VoicePhase;
  source: VoiceSource;
  /** hold: release finishes. toggle: a second press or Stop finishes. */
  mode: "hold" | "toggle";
  destination: VoiceDestination;
  model: string;
  startedAt: number;
  text: string;
  status: string;
  detail: string;
  failed: VoiceFailure | null;
}

export const IDLE_SESSION: VoiceSession = {
  id: 0, phase: "idle", source: "hotkey", mode: "hold", destination: "copy", model: "",
  startedAt: 0, text: "", status: "", detail: "", failed: null,
};

const DONE_VISIBLE_MS = 2400;
const NO_SPEECH_MS = 1000;

export function isCapturing(phase: VoicePhase) {
  return phase === "starting" || phase === "recording";
}

export function isBusy(phase: VoicePhase) {
  return phase === "starting" || phase === "recording" || phase === "transcribing" || phase === "delivering";
}

interface Options {
  getSettings: () => PulseSettings;
  isPaired: () => boolean;
  /** Put text into the Pulse composer without sending it. */
  onDraft: (text: string) => void;
  onChooseThread: (text: string, copied: boolean) => void;
  /** True while Settings owns the microphone for a test. */
  isTestBusy: () => boolean;
  onStart?: () => void;
}

function message(e: unknown): string {
  const text = typeof e === "string" ? e : e instanceof Error ? e.message : String(e ?? "");
  return text.replace(/^Error:\s*/, "").trim() || "Unknown error";
}

export function useDictation(options: Options) {
  const opts = useRef(options);
  opts.current = options;
  const [session, setSession] = useState<VoiceSession>(IDLE_SESSION);
  const ref = useRef<VoiceSession>(IDLE_SESSION);
  const seq = useRef(0);
  const hasClip = useRef(false);
  const pendingFinish = useRef(false);
  const autoFinish = useRef<number | undefined>(undefined);
  const doneTimer = useRef<number | undefined>(undefined);

  function put(next: VoiceSession) {
    ref.current = next;
    setSession(next);
  }
  function patch(id: number, changes: Partial<VoiceSession>) {
    if (ref.current.id !== id || ref.current.phase === "idle") return false;
    put({ ...ref.current, ...changes });
    return true;
  }
  const alive = (id: number) => ref.current.id === id && ref.current.phase !== "idle";

  function clearTimers() {
    window.clearTimeout(autoFinish.current);
    window.clearTimeout(doneTimer.current);
    autoFinish.current = undefined;
    doneTimer.current = undefined;
  }

  // Clear audio held natively once its transcript has been delivered or dropped.
  function releaseAudio() {
    hasClip.current = false;
    void hud.voiceCancel().catch(() => {});
  }

  function toIdle() {
    clearTimers();
    pendingFinish.current = false;
    seq.current += 1;
    put({ ...IDLE_SESSION, id: seq.current });
  }

  function resolveDestination(): VoiceDestination {
    const chosen = opts.current.getSettings().voice.destination;
    if ((chosen === "draft" || chosen === "thread") && !opts.current.isPaired()) return "copy";
    return chosen;
  }

  async function start(source: VoiceSource, modeOverride?: "hold" | "toggle") {
    const current = ref.current;
    if (isBusy(current.phase) || opts.current.isTestBusy()) return;
    // A transcript that never arrived anywhere is kept in the draft, never dropped.
    if (current.phase === "error" && current.failed === "deliver" && current.text) {
      opts.current.onDraft(current.text);
    }
    clearTimers();
    pendingFinish.current = false;
    const id = ++seq.current;
    const voice = opts.current.getSettings().voice;
    put({
      ...IDLE_SESSION,
      id,
      phase: "starting",
      source,
      mode: modeOverride ?? (source === "mic" ? "toggle" : voice.mode),
      destination: source === "mic" ? "draft" : resolveDestination(),
      model: voice.model,
      startedAt: Date.now(),
    });
    opts.current.onStart?.();

    let models = modelStore.get().models;
    if (voice.model !== "custom" && voice.model !== "gguf" && !models?.find((m) => m.id === voice.model)?.installed) {
      models = await refreshModels();
    }
    if (!alive(id)) return;
    const problem = modelProblem(voice, models);
    if (problem) {
      patch(id, { phase: "error", failed: "setup", status: "Voice is not set up", detail: problem });
      return;
    }

    try {
      await hud.voiceBegin(dictationBeginArgs(voice));
    } catch (e) {
      if (alive(id)) patch(id, { phase: "error", failed: "begin", status: "Microphone unavailable", detail: message(e) });
      return;
    }
    // Cancel already queued cleanup for this session, even during startup.
    if (!alive(id)) return;
    hasClip.current = false;
    patch(id, { phase: "recording", startedAt: Date.now() });
    autoFinish.current = window.setTimeout(() => void finish(), AUTO_FINISH_MS);
    if (pendingFinish.current) void finish();
  }

  function noSpeech(id: number) {
    if (!patch(id, { phase: "error", failed: "transcribe", status: "No speech detected", detail: "Try again closer to the mic" })) return;
    window.clearTimeout(doneTimer.current);
    doneTimer.current = window.setTimeout(() => {
      if (alive(id) && ref.current.phase === "error" && !ref.current.text) cancel();
    }, NO_SPEECH_MS);
  }

  async function finish() {
    const current = ref.current;
    if (current.phase === "starting") {
      pendingFinish.current = true;
      return;
    }
    if (current.phase !== "recording") return;
    const id = current.id;
    pendingFinish.current = false;
    window.clearTimeout(autoFinish.current);
    patch(id, { phase: "transcribing" });
    try {
      const clip = await hud.voiceEnd();
      if (!alive(id)) return;
      hasClip.current = true;
      if (clip?.silent) return noSpeech(id);
    } catch (e) {
      if (alive(id)) {
        if (/^(No audio was captured|Nothing was recorded)/i.test(message(e))) return noSpeech(id);
        patch(id, { phase: "error", failed: "begin", status: "Recording failed", detail: message(e) });
        releaseAudio();
      }
      return;
    }
    if (!alive(id)) return;
    await transcribe(id);
  }

  async function transcribe(id: number) {
    window.clearTimeout(doneTimer.current);
    const voice = opts.current.getSettings().voice;
    patch(id, { phase: "transcribing", failed: null, status: "", detail: "", model: voice.model });
    let text = "";
    try {
      const result = await hud.voiceTranscribe(transcribeArgs(voice));
      text = String(result?.text ?? "").trim();
      if (voice.removeFillers) text = cleanTranscript(text);
    } catch (e) {
      if (/^(No speech detected|Nothing was recorded)/i.test(message(e))) return noSpeech(id);
      if (alive(id)) patch(id, { phase: "error", failed: "transcribe", status: "Could not transcribe", detail: message(e) });
      return;
    }
    if (!alive(id)) return;
    if (!text) return noSpeech(id);
    patch(id, { text });
    await deliver(id, text);
  }

  async function deliver(id: number, text: string) {
    const destination = ref.current.destination;
    patch(id, { phase: "delivering", failed: null, status: "", detail: "" });
    try {
      let status: string;
      if (destination === "draft") {
        opts.current.onDraft(text);
        if (ref.current.source === "mic") {
          releaseAudio();
          toIdle();
          return;
        }
        status = "Added to draft";
      } else if (destination === "thread") {
        const response = await hud.sendPrompt(text, null);
        if (!response?.ok) throw response?.error || "T3 could not start the thread";
        status = "Sent to a new thread";
      } else {
        const result = await hud.voiceDeliver(text, destination);
        if (!alive(id)) return;
        if (destination === "auto" && result === "copied" && opts.current.isPaired()) {
          releaseAudio();
          toIdle();
          opts.current.onChooseThread(text, true);
          return;
        }
        status = result === "pasted" ? "Pasted" : destination === "paste" ? "Copied, the app changed" : "Copied";
      }
      if (!alive(id)) return;
      releaseAudio();
      patch(id, { phase: "done", status, detail: text });
      doneTimer.current = window.setTimeout(() => {
        if (ref.current.id === id && ref.current.phase === "done") toIdle();
      }, DONE_VISIBLE_MS);
    } catch (e) {
      if (!alive(id)) return;
      if (destination === "auto" && opts.current.isPaired()) {
        releaseAudio();
        toIdle();
        opts.current.onChooseThread(text, false);
        return;
      }
      const status = destination === "thread" ? "Thread not started" : destination === "paste" ? "Paste failed" : "Copy failed";
      patch(id, { phase: "error", failed: "deliver", status, detail: message(e) });
    }
  }

  function cancel() {
    if (ref.current.phase === "idle") return;
    toIdle();
    releaseAudio();
  }

  function retry() {
    const current = ref.current;
    if (current.phase !== "error") return;
    if (current.failed === "deliver" && current.text) void deliver(current.id, current.text);
    else if (current.failed === "transcribe" && hasClip.current) void transcribe(current.id);
    else {
      const source = current.source;
      toIdle();
      void start(source);
    }
  }

  async function copy() {
    const current = ref.current;
    if (!current.text) return;
    const id = current.id;
    try {
      await hud.voiceDeliver(current.text, "copy");
      if (!alive(id)) return;
      releaseAudio();
      patch(id, { phase: "done", failed: null, status: "Copied", detail: current.text });
      doneTimer.current = window.setTimeout(() => {
        if (ref.current.id === id && ref.current.phase === "done") toIdle();
      }, DONE_VISIBLE_MS);
    } catch (e) {
      if (alive(id)) patch(id, { phase: "error", failed: "deliver", status: "Copy failed", detail: message(e) });
    }
  }

  function editInPulse() {
    const text = ref.current.text;
    if (!text) return;
    opts.current.onDraft(text);
    releaseAudio();
    toIdle();
  }

  function toggleMic() {
    const current = ref.current;
    if (isCapturing(current.phase)) void finish();
    else if (!isBusy(current.phase)) void start("mic");
  }

  function startFromPill() {
    const current = ref.current;
    if (isCapturing(current.phase)) void finish();
    else if (!isBusy(current.phase)) void start("hotkey", "toggle");
  }

  function handleHotkey({ action }: VoiceHotkeyPayload) {
    const current = ref.current;
    if (action === "cancel") {
      cancel();
    } else if (action === "press") {
      if (isCapturing(current.phase)) {
        if (current.mode === "toggle") void finish();
        return;
      }
      if (isBusy(current.phase)) return;
      void start("hotkey");
    } else if (action === "release") {
      // Hold to talk: release always finishes, even before the mic has opened.
      if (current.source !== "hotkey" || current.mode !== "hold" || !isCapturing(current.phase)) return;
      void finish();
    }
  }

  useEffect(() => () => {
    clearTimers();
    if (ref.current.phase !== "idle") void hud.voiceCancel().catch(() => {});
  }, []);

  return { session, ref, finish, cancel, retry, copy, editInPulse, toggleMic, startFromPill, handleHotkey };
}
