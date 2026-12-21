import { useEffect, useRef, useState, useSyncExternalStore } from "react";
import type { KeyboardEvent } from "react";
import * as hud from "./bridge";
import type { VoiceShortcut } from "./bridge";

export const DEFAULT_SHORTCUT = "Ctrl+Alt";
const PRESETS = [DEFAULT_SHORTCUT, "ControlRight", "F8", "Off"];
const PORTABLE_PRESETS = ["F8", "F9", "Ctrl+KeyJ", "Off"];
export const portableVoice = (state: VoiceShortcut | null) =>
  state?.platform === "linux" || state?.platform === "macos";

/* ------------------------------------------------------------ shared state */

let current: VoiceShortcut | null = null;
let revision = 0;
const watchers = new Set<() => void>();

function publish(next: VoiceShortcut | null) {
  if (!next || typeof next.shortcut !== "string" || !next.shortcut) return;
  revision += 1;
  current = { shortcut: next.shortcut, ready: Boolean(next.ready), platform: next.platform };
  watchers.forEach((notify) => notify());
}

async function loadShortcut() {
  const started = revision;
  const next = await hud.voiceGetShortcut().catch(() => null);
  // A save that finished meanwhile is newer than this read.
  if (started === revision) publish(next);
}

async function saveShortcut(shortcut: string) {
  publish(await hud.voiceSetShortcut(shortcut));
}

function watch(notify: () => void) {
  watchers.add(notify);
  return () => {
    watchers.delete(notify);
  };
}

/** The native shortcut, or null until it is known. */
export function useShortcut() {
  useEffect(() => {
    if (!current) void loadShortcut();
  }, []);
  return useSyncExternalStore(watch, () => current);
}

// In order, so a quick cancel can never land before its start.
let captureQueue: Promise<unknown> = Promise.resolve();
function setCapture(active: boolean) {
  captureQueue = captureQueue.then(() => hud.voiceCaptureShortcut(active)).catch(() => {});
}

/* ------------------------------------------------------------ labels */

const KEY_NAMES: Record<string, string> = {
  ControlRight: "Right Ctrl", AltRight: "Right Alt", ShiftRight: "Right Shift",
  Backquote: "`", Minus: "-", Equal: "=", BracketLeft: "[", BracketRight: "]", Backslash: "\\",
  Semicolon: ";", Quote: "'", Comma: ",", Period: ".", Slash: "/",
};

export function shortcutKeys(shortcut: string): string[] {
  return shortcut.split("+").map((part) => KEY_NAMES[part] ?? part
    .replace(/^(Key|Digit)(?=.$)/, "")
    .replace(/^Numpad/, "Num ")
    .replace(/^Arrow/, "")
    .replace(/([a-z])([A-Z])/g, "$1 $2"));
}

export const shortcutLabel = (shortcut: string) => shortcutKeys(shortcut).join(" + ");

export const isModifierPair = (shortcut: string) => /^(Ctrl|Alt)\+(Alt|Shift)$/.test(shortcut);

export function ShortcutKeys({ shortcut }: { shortcut: string }) {
  return <>{shortcutKeys(shortcut).map((key, i) => <span key={key}>{i > 0 && " "}<kbd>{key}</kbd></span>)}</>;
}

/* ------------------------------------------------------------ recorder */

const MODIFIER = /^(Control|Alt|Shift)(Left|Right)$/;
const MODIFIER_ORDER = [["Control", "Ctrl"], ["Alt", "Alt"], ["Shift", "Shift"]] as const;

type Candidate = { shortcut: string; problem?: string };

function fromModifiers(codes: Set<string>): Candidate {
  const kinds = MODIFIER_ORDER.filter(([code]) => codes.has(`${code}Left`) || codes.has(`${code}Right`));
  const shortcut = kinds.map(([, name]) => name).join("+");
  if (kinds.length === 2) return { shortcut };
  if (kinds.length > 2) return { shortcut, problem: "Use two modifiers, or add a key." };
  const [code, name] = kinds[0];
  if (codes.size === 1 && codes.has(`${code}Right`)) return { shortcut: `${code}Right` };
  return { shortcut, problem: `Add another key to ${name}, or use Right ${name}.` };
}

function fromKey(event: KeyboardEvent): Candidate {
  const { code } = event;
  const modifiers = [event.ctrlKey && "Ctrl", event.altKey && "Alt", event.shiftKey && "Shift"].filter(Boolean);
  const shortcut = [...modifiers, code].join("+");
  if (!code || code === "Unidentified" || /Lock$/.test(code)) return { shortcut: "", problem: "That key can't be used. Try another." };
  if (code === "F12") return { shortcut, problem: "F12 is reserved. Try another key." };
  if (/^F\d+$/.test(code) || event.ctrlKey || event.altKey) return { shortcut };
  // Anything less would swallow ordinary typing everywhere.
  return { shortcut, problem: "Add Ctrl or Alt, or use a function key." };
}

export function ShortcutField({ disabled, fallbackReady }: { disabled: boolean; fallbackReady: boolean | null }) {
  const state = useShortcut();
  const shortcut = state?.shortcut ?? DEFAULT_SHORTCUT;
  const ready = state?.ready ?? fallbackReady;
  const [recording, setRecording] = useState(false);
  const [saving, setSaving] = useState(false);
  const [preview, setPreview] = useState("");
  const [error, setError] = useState("");
  const recordingRef = useRef(false);
  const savingRef = useRef(false);
  const capturing = useRef(false);
  const held = useRef(new Set<string>());
  const modifiers = useRef(new Set<string>());
  const candidate = useRef<Candidate | null>(null);

  function capture(active: boolean) {
    if (capturing.current === active) return;
    capturing.current = active;
    setCapture(active);
  }

  function resetKeys() {
    held.current.clear();
    modifiers.current.clear();
    candidate.current = null;
    setPreview("");
  }

  function endRecording() {
    recordingRef.current = false;
    setRecording(false);
    resetKeys();
  }

  function cancel() {
    if (!recordingRef.current) return;
    endRecording();
    setError("");
    capture(false);
  }

  function start() {
    if (disabled || savingRef.current) return;
    resetKeys();
    setError("");
    recordingRef.current = true;
    setRecording(true);
    capture(true);
  }

  async function save(next: string) {
    if (savingRef.current) return;
    savingRef.current = true;
    setSaving(true);
    setError("");
    try {
      await saveShortcut(next);
    } catch (e) {
      setError(String(e).replace(/^Error:\s*/, "") || "That shortcut is unavailable. Try another.");
    } finally {
      savingRef.current = false;
      setSaving(false);
      capture(false);
    }
  }

  // Dictation owns the keys once it starts, and a closed card records nothing.
  useEffect(() => {
    if (disabled) cancel();
  }, [disabled]);
  useEffect(() => () => {
    recordingRef.current = false;
    capture(false);
  }, []);

  function onKeyDown(event: KeyboardEvent) {
    if (!recordingRef.current) return;
    const { code } = event;
    const bare = !event.ctrlKey && !event.altKey && !event.metaKey;
    // Plain Tab still moves focus, which cancels through blur.
    if (code === "Tab" && bare) return;
    event.preventDefault();
    event.stopPropagation();
    if (event.key === "Escape") return cancel();
    if (event.repeat) return;
    if (event.metaKey || event.key === "Meta") {
      resetKeys();
      setError(portableVoice(state) ? "Use Ctrl or Alt instead." : "The Windows key can't be used.");
      return;
    }
    setError("");
    held.current.add(code);
    if (!MODIFIER.test(code)) {
      candidate.current = fromKey(event);
    } else if (!candidate.current) {
      modifiers.current.add(code);
      // AltGr arrives as Left Ctrl + Right Alt.
      if (event.key === "AltGraph") modifiers.current.delete("ControlLeft");
    }
    setPreview((candidate.current ?? fromModifiers(modifiers.current)).shortcut);
  }

  // Saved once every key is up, so the new shortcut never fires on its own keys.
  function onKeyUp(event: KeyboardEvent) {
    if (!recordingRef.current) return;
    event.preventDefault();
    event.stopPropagation();
    held.current.delete(event.code);
    if (!event.ctrlKey && !event.altKey && !event.shiftKey) {
      held.current.forEach((code) => MODIFIER.test(code) && held.current.delete(code));
    }
    if (held.current.size > 0) return;
    const next = candidate.current ?? (modifiers.current.size > 0 ? fromModifiers(modifiers.current) : null);
    if (!next) return;
    if (next.problem) {
      resetKeys();
      setError(next.problem);
      return;
    }
    endRecording();
    void save(next.shortcut);
  }

  const unavailable = ready === false && shortcut !== "Off";

  return (
    <section className="field">
      <div className="field-head">
        <h3>Dictation shortcut</h3>
        {unavailable && <span className="field-note warn">Unavailable</span>}
      </div>
      <button
        type="button"
        className="shortcut-box"
        data-recording={recording}
        aria-label={recording ? "Press a new shortcut, Escape to cancel" : `Change dictation shortcut, now ${shortcutLabel(shortcut)}`}
        aria-describedby={error ? "shortcut-error" : undefined}
        aria-busy={saving}
        disabled={disabled}
        onClick={(event) => {
          if (recordingRef.current) return cancel();
          event.currentTarget.focus();
          start();
        }}
        onKeyDown={onKeyDown}
        onKeyUp={onKeyUp}
        onBlur={cancel}
      >
        <span className="shortcut-keys">
          {recording && !preview ? "Press keys…"
            : !recording && shortcut === "Off" ? "Off"
            : <ShortcutKeys shortcut={recording ? preview : shortcut} />}
        </span>
        <span className="shortcut-action">{recording ? "Esc to cancel" : saving ? "Saving" : "Change"}</span>
      </button>
      <div className="pick-row" role="group" aria-label="Shortcut presets">
        {(portableVoice(state) ? PORTABLE_PRESETS : PRESETS).map((preset) => (
          <button
            key={preset}
            type="button"
            className="pick"
            aria-pressed={shortcut === preset}
            aria-label={`Shortcut: ${shortcutLabel(preset)}`}
            disabled={disabled}
            onClick={() => {
              if (preset !== shortcut || unavailable) void save(preset);
              else setError("");
            }}
          >
            {shortcutLabel(preset)}
          </button>
        ))}
      </div>
      {error && <p className="field-error" id="shortcut-error" role="alert">{error}</p>}
    </section>
  );
}
