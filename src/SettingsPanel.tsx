import { useEffect, useId, useRef, useState } from "react";
import type { KeyboardEvent, ReactNode } from "react";
import { Check, ChevronDown, ChevronRight, CircleAlert, Download, MessageCircleQuestion, Power, ShieldCheck, Square, TriangleAlert, X } from "lucide-react";
import * as hud from "./bridge";
import { DEFAULT_SHORTCUT, isModifierPair, ShortcutField, ShortcutKeys, portableVoice, useShortcut } from "./Shortcut";
import {
  ALERT_DURATIONS, ALERT_KINDS, AUTO_FINISH_MS, BUILTIN_MODELS, formatBytes, formatClock, isAbsoluteGgufPath,
  isLoopbackUrl, MAX_RECORD_MS, microphoneArgs, modelLabel, modelProblem, transcribeArgs,
  type AlertMode, type PillClickAction, type PulseSettings, type VoiceSettings,
} from "./settings";
import {
  cancelDownload, refreshModels, startDownload, useDownloadErrors, useDownloads, useLevel, useModels,
} from "./voiceStore";
import type { NoticeKind, VoiceDestination, VoiceDevice, VoiceModelId } from "./types";

export type SettingsTab = "voice" | "alerts";

type Props = {
  settings: PulseSettings;
  onChange: (next: PulseSettings) => void;
  tab: SettingsTab;
  onTab: (tab: SettingsTab) => void;
  paired: boolean;
  onClose: () => void;
  /** Dictation owns the mic right now. */
  dictationBusy: boolean;
  /** Increments whenever dictation records, which replaces the native clip. */
  dictationEpoch: number;
  /** Increments on a global Escape. */
  cancelSignal: number;
  onTestBusy: (busy: boolean) => void;
  /** Live dictation controls, shown in place of the footer while active. */
  voiceSlot?: ReactNode;
};

const alertMeta: Record<NoticeKind, { label: string; Icon: typeof Check }> = {
  completed: { label: "Completed", Icon: Check },
  review: { label: "Needs review", Icon: ShieldCheck },
  waiting: { label: "Waiting for input", Icon: MessageCircleQuestion },
  failed: { label: "Run failed", Icon: CircleAlert },
};

const destinations: { id: VoiceDestination; label: string; hint: string }[] = [
  { id: "auto", label: "Auto", hint: "Copies and pastes into a focused text input, or lets you choose a T3 thread." },
  { id: "copy", label: "Copy", hint: "Puts the text on your clipboard." },
  { id: "paste", label: "Paste", hint: "Pastes into the app you were using, or copies if it changed. Never presses Enter." },
  { id: "draft", label: "Draft", hint: "Adds the text to your Pulse draft. Nothing is sent." },
  { id: "thread", label: "Thread", hint: "" },
];

function Segmented<T extends string | number>({ label, value, options, onChange, className }: {
  label: string;
  value: T;
  options: { id: T; label: ReactNode; title?: string }[];
  onChange: (id: T) => void;
  className?: string;
}) {
  return (
    <div className={`seg ${className ?? ""}`} role="radiogroup" aria-label={label}>
      {options.map((option) => (
        <button
          key={String(option.id)}
          type="button"
          role="radio"
          aria-checked={option.id === value}
          aria-label={`${label}: ${option.title ?? option.label}`}
          title={option.title}
          onClick={() => onChange(option.id)}
        >
          {option.label}
        </button>
      ))}
    </div>
  );
}

function Field({ title, children, aside }: { title: string; children: ReactNode; aside?: ReactNode }) {
  return (
    <section className="field">
      <div className="field-head">
        <h3>{title}</h3>
        {aside}
      </div>
      {children}
    </section>
  );
}

type MicOption = { id: string; name: string };

function MicPicker({ value, mics, onChange }: {
  value: string;
  mics: MicOption[];
  onChange: (id: string) => void;
}) {
  const listId = useId();
  const options: MicOption[] = [
    { id: "default", name: "System default microphone" },
    ...mics,
    ...(value !== "default" && !mics.some((m) => m.id === value)
      ? [{ id: value, name: "Unavailable · using system default" }]
      : []),
  ];
  const selectedIndex = Math.max(0, options.findIndex((o) => o.id === value));
  const selectedOption = options[selectedIndex] ?? options[0];

  const [open, setOpen] = useState(false);
  const [activeIndex, setActiveIndex] = useState(selectedIndex);
  const containerRef = useRef<HTMLDivElement>(null);
  const triggerRef = useRef<HTMLButtonElement>(null);
  const listRef = useRef<HTMLDivElement>(null);
  const optionRefs = useRef<(HTMLButtonElement | null)[]>([]);
  const pendingFocusIndex = useRef<number | null>(null);

  useEffect(() => {
    setActiveIndex((prev) => Math.max(0, Math.min(options.length - 1, prev)));
  }, [options.length]);

  useEffect(() => {
    if (!open) return;
    const focusIdx = pendingFocusIndex.current;
    pendingFocusIndex.current = null;
    const target = optionRefs.current[focusIdx ?? selectedIndex];
    listRef.current?.scrollIntoView({ block: "nearest" });
    target?.scrollIntoView({ block: "nearest" });
    if (focusIdx !== null) target?.focus({ preventScroll: true });
  }, [open]);

  useEffect(() => {
    if (!open) return;
    const onPointerDown = (event: PointerEvent) => {
      if (!containerRef.current?.contains(event.target as Node)) setOpen(false);
    };
    document.addEventListener("pointerdown", onPointerDown);
    return () => document.removeEventListener("pointerdown", onPointerDown);
  }, [open]);

  function openAt(index: number, focusOption: boolean) {
    const clamped = Math.max(0, Math.min(options.length - 1, index));
    setActiveIndex(clamped);
    pendingFocusIndex.current = focusOption ? clamped : null;
    setOpen(true);
  }

  function moveFocus(index: number) {
    const clamped = Math.max(0, Math.min(options.length - 1, index));
    setActiveIndex(clamped);
    const el = optionRefs.current[clamped];
    el?.scrollIntoView({ block: "nearest" });
    el?.focus({ preventScroll: true });
  }

  function choose(id: string) {
    onChange(id);
    setOpen(false);
    triggerRef.current?.focus({ preventScroll: true });
  }

  function onTriggerKeyDown(event: KeyboardEvent<HTMLButtonElement>) {
    if (open) {
      if (event.key === "Escape") {
        event.preventDefault();
        event.stopPropagation();
        setOpen(false);
      } else if (event.key === "ArrowDown") {
        event.preventDefault();
        moveFocus(Math.min(options.length - 1, selectedIndex + 1));
      } else if (event.key === "ArrowUp") {
        event.preventDefault();
        moveFocus(Math.max(0, selectedIndex - 1));
      } else if (event.key === "Home") {
        event.preventDefault();
        moveFocus(0);
      } else if (event.key === "End") {
        event.preventDefault();
        moveFocus(options.length - 1);
      } else if (event.key === "Enter" || event.key === " ") {
        event.preventDefault();
        setOpen(false);
      }
      return;
    }

    if (event.key === "ArrowDown" || event.key === "ArrowUp" || event.key === "Enter" || event.key === " ") {
      event.preventDefault();
      openAt(selectedIndex, true);
    } else if (event.key === "Home") {
      event.preventDefault();
      openAt(0, true);
    } else if (event.key === "End") {
      event.preventDefault();
      openAt(options.length - 1, true);
    }
  }

  function onListKeyDown(event: KeyboardEvent<HTMLDivElement>) {
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      setOpen(false);
      triggerRef.current?.focus({ preventScroll: true });
    } else if (event.key === "ArrowDown") {
      event.preventDefault();
      moveFocus(Math.min(options.length - 1, activeIndex + 1));
    } else if (event.key === "ArrowUp") {
      event.preventDefault();
      moveFocus(Math.max(0, activeIndex - 1));
    } else if (event.key === "Home") {
      event.preventDefault();
      moveFocus(0);
    } else if (event.key === "End") {
      event.preventDefault();
      moveFocus(options.length - 1);
    } else if (event.key === "Enter" || event.key === " ") {
      event.preventDefault();
      const picked = options[activeIndex];
      if (picked) choose(picked.id);
    } else if (event.key === "Tab") {
      setOpen(false);
    }
  }

  return (
    <div className="mic-picker" ref={containerRef}>
      <button
        ref={triggerRef}
        type="button"
        className="mic-trigger"
        role="combobox"
        aria-label="Microphone input"
        aria-description={selectedOption.name}
        aria-haspopup="listbox"
        aria-expanded={open}
        aria-controls={open ? listId : undefined}
        onClick={() => (open ? setOpen(false) : openAt(selectedIndex, false))}
        onKeyDown={onTriggerKeyDown}
      >
        <span className="mic-value">{selectedOption.name}</span>
        <ChevronDown size={13} className="mic-chev" aria-hidden="true" />
      </button>
      {open && (
        <div
          ref={listRef}
          id={listId}
          className="mic-list"
          role="listbox"
          aria-label="Microphone options"
          onKeyDown={onListKeyDown}
        >
          {options.map((opt, index) => {
            const selected = opt.id === value;
            return (
              <button
                key={opt.id}
                ref={(el) => { optionRefs.current[index] = el; }}
                type="button"
                role="option"
                className="mic-option"
                aria-selected={selected}
                tabIndex={index === activeIndex ? 0 : -1}
                onFocus={() => setActiveIndex(index)}
                onClick={() => choose(opt.id)}
              >
                <span className="mic-option-check" aria-hidden="true">
                  {selected && <Check size={12} strokeWidth={2.4} />}
                </span>
                <span className="mic-option-label">{opt.name}</span>
              </button>
            );
          })}
        </div>
      )}
    </div>
  );
}

type TestPhase = "idle" | "starting" | "recording" | "stopping" | "ready" | "running";
type TestResult = { id: string; status: "queued" | "running" | "done" | "error"; text: string; elapsedMs: number; backend: string };

function MiniLevel() {
  const level = useLevel();
  return (
    <span className="mini-level" aria-hidden="true">
      <i style={{ transform: `scaleX(${Math.min(1, Math.sqrt(level) * 1.2)})` }} />
    </span>
  );
}

function Elapsed({ since }: { since: number }) {
  const [now, setNow] = useState(Date.now);
  useEffect(() => {
    const timer = window.setInterval(() => setNow(Date.now()), 250);
    return () => window.clearInterval(timer);
  }, []);
  return <>{formatClock(Math.min(MAX_RECORD_MS, now - since))}</>;
}

function CompareTest({ voice, dictationBusy, dictationEpoch, cancelSignal, onTestBusy }: {
  voice: VoiceSettings;
  dictationBusy: boolean;
  dictationEpoch: number;
  cancelSignal: number;
  onTestBusy: (busy: boolean) => void;
}) {
  const { models } = useModels();
  const [phase, setPhase] = useState<TestPhase>("idle");
  const [startedAt, setStartedAt] = useState(0);
  const [clipMs, setClipMs] = useState(0);
  const [error, setError] = useState("");
  const [picked, setPicked] = useState<Set<string> | null>(null);
  const [results, setResults] = useState<TestResult[]>([]);
  const [open, setOpen] = useState(false);
  const phaseRef = useRef<TestPhase>("idle");
  const token = useRef(0);
  const autoStop = useRef<number | undefined>(undefined);
  const busyRef = useRef(onTestBusy);
  busyRef.current = onTestBusy;

  function go(next: TestPhase) {
    phaseRef.current = next;
    setPhase(next);
    busyRef.current(next === "starting" || next === "recording" || next === "stopping" || next === "running");
  }

  const candidates: string[] = [
    ...BUILTIN_MODELS.map((m) => m.id).filter((id) => models?.find((m) => m.id === id)?.installed),
    ...(["custom", "gguf"] as const).filter((id) => modelProblem(voice, models, id) === null),
  ];
  const selected = candidates.filter((id) => picked ? picked.has(id) : id !== "custom" || voice.model === "custom");
  const selectedRef = useRef(selected);
  selectedRef.current = selected;

  function discard() {
    token.current += 1;
    window.clearTimeout(autoStop.current);
    const had = phaseRef.current !== "idle";
    go("idle");
    setClipMs(0);
    setResults([]);
    if (had) void hud.voiceCancel().catch(() => {});
  }

  async function record() {
    if (phaseRef.current !== "idle" && phaseRef.current !== "ready") return;
    if (dictationBusy) return;
    const id = ++token.current;
    setError("");
    setResults([]);
    go("starting");
    try {
      await hud.voiceBegin(microphoneArgs(voice));
    } catch (e) {
      if (token.current !== id) return;
      go("idle");
      setError(String(e).replace(/^Error:\s*/, "") || "Microphone unavailable");
      return;
    }
    if (token.current !== id) return;
    setStartedAt(Date.now());
    go("recording");
    autoStop.current = window.setTimeout(() => void stop(), AUTO_FINISH_MS);
  }

  async function stop() {
    if (phaseRef.current !== "recording") return;
    const id = token.current;
    window.clearTimeout(autoStop.current);
    go("stopping");
    try {
      const { durationMs } = await hud.voiceEnd();
      if (token.current !== id) return;
      setClipMs(Number(durationMs) || 0);
      go("ready");
      // Results stream in right away, one model at a time.
      void compare();
    } catch (e) {
      if (token.current !== id) return;
      setError(String(e).replace(/^Error:\s*/, ""));
      discard();
    }
  }

  // The same in-memory clip runs through each model in turn, so the
  // timings compare like for like. Nothing is pasted, copied or sent.
  async function compare() {
    const order = selectedRef.current.slice();
    if (phaseRef.current !== "ready" || order.length === 0) return;
    const id = token.current;
    setResults(order.map((m) => ({ id: m, status: "queued", text: "", elapsedMs: 0, backend: "" })));
    go("running");
    for (const modelId of order) {
      if (token.current !== id) return;
      setResults((rows) => rows.map((r) => (r.id === modelId ? { ...r, status: "running" } : r)));
      try {
        const out = await hud.voiceTranscribe(transcribeArgs(voice, modelId));
        if (token.current !== id) return;
        setResults((rows) => rows.map((r) => (r.id === modelId
          ? { ...r, status: "done", text: String(out?.text ?? "").trim(), elapsedMs: Math.round(Number(out?.elapsedMs) || 0), backend: String(out?.backend ?? "") }
          : r)));
      } catch (e) {
        if (token.current !== id) return;
        setResults((rows) => rows.map((r) => (r.id === modelId
          ? { ...r, status: "error", text: String(e).replace(/^Error:\s*/, "") }
          : r)));
      }
    }
    if (token.current === id) go("ready");
  }

  // Dictation replaces the native clip, so a test clip is no longer valid.
  const firstEpoch = useRef(dictationEpoch);
  useEffect(() => {
    if (dictationEpoch === firstEpoch.current) return;
    token.current += 1;
    window.clearTimeout(autoStop.current);
    if (phaseRef.current !== "idle") go("idle");
    setClipMs(0);
  }, [dictationEpoch]);

  const firstCancel = useRef(cancelSignal);
  useEffect(() => {
    if (cancelSignal !== firstCancel.current) discard();
  }, [cancelSignal]);

  // Leaving Settings drops the clip.
  useEffect(() => () => {
    token.current += 1;
    window.clearTimeout(autoStop.current);
    if (phaseRef.current !== "idle") void hud.voiceCancel().catch(() => {});
    busyRef.current(false);
  }, []);

  const fastest = results
    .filter((r) => r.status === "done")
    .reduce<TestResult | null>((best, r) => (!best || r.elapsedMs < best.elapsedMs ? r : best), null);

  const busy = phase === "starting" || phase === "recording" || phase === "stopping" || phase === "running";

  return (
    <section className="field">
      <button
        type="button"
        className="disclosure-btn"
        aria-expanded={open}
        aria-controls="voice-test"
        aria-label="Test models"
        disabled={busy}
        onClick={() => {
          if (open) discard();
          setOpen(!open);
        }}
      >
        <span className="field-title">Test models</span>
        <span className="field-note">Same clip · no T3 prompts</span>
        <ChevronRight size={13} className="chev" aria-hidden="true" />
      </button>

      {open && (
        <div className="test-box" id="voice-test">
          {candidates.length > 0 && (
            <div className="pick-row" role="group" aria-label="Models to compare">
              {candidates.map((id) => {
                const on = selected.includes(id);
                const name = modelLabel(id, models ?? undefined);
                return (
                  <button
                    key={id}
                    type="button"
                    className="pick"
                    aria-pressed={on}
                    aria-label={`Include ${name}`}
                    disabled={phase === "running"}
                    onClick={() => setPicked(() => {
                      const next = new Set(selected);
                      if (on) next.delete(id); else next.add(id);
                      return next;
                    })}
                  >
                    {BUILTIN_MODELS.find(m => m.id === id)?.name ?? name}
                  </button>
                );
              })}
            </div>
          )}

          <div className="test-row">
            {phase === "recording" || phase === "starting" || phase === "stopping" ? (
              <>
                <span className="rec-dot" aria-hidden="true" />
                <span className="test-time">{phase === "recording" ? <Elapsed since={startedAt} /> : "0:00"}</span>
                <MiniLevel />
                <button type="button" className="chip-btn primary" aria-label="Stop test recording" onClick={() => void stop()} disabled={phase !== "recording"}>
                  <Square size={9} strokeWidth={0} fill="currentColor" /> Stop
                </button>
                <button type="button" className="icon-btn" aria-label="Discard test recording" onClick={discard}>
                  <X size={13} />
                </button>
              </>
            ) : phase === "ready" || phase === "running" ? (
              <>
                <span className="test-clip">Clip {formatClock(clipMs)}</span>
                <span className="grow" />
                <button type="button" className="chip-btn" aria-label="Record test clip again" onClick={() => void record()} disabled={phase === "running" || dictationBusy}>
                  Redo
                </button>
                <button type="button" className="chip-btn primary" aria-label="Compare models again" onClick={() => void compare()} disabled={phase === "running" || selected.length === 0}>
                  {phase === "running" ? "Comparing" : "Run again"}
                </button>
                <button type="button" className="icon-btn" aria-label="Discard test recording" onClick={discard}>
                  <X size={13} />
                </button>
              </>
            ) : (
              <>
                <span className="test-hint">
                  {dictationBusy ? "Mic busy with dictation" : candidates.length ? `${selected.length} of ${candidates.length} models` : "Install a model first"}
                </span>
                <span className="grow" />
                <button type="button" className="chip-btn primary" aria-label="Record test clip" onClick={() => void record()} disabled={dictationBusy || selected.length === 0}>
                  <span className="rec-dot small" aria-hidden="true" /> Record
                </button>
              </>
            )}
          </div>

          {voice.removeFillers && (
            <p className="field-hint">Shows raw model transcripts without filler cleanup.</p>
          )}

          {error && <p className="field-error" role="alert">{error}</p>}

          {results.length > 0 && (
            <ul className="results" aria-label="Comparison results">
              {results.map((r) => (
                <li key={r.id} data-status={r.status} aria-label={`${modelLabel(r.id, models ?? undefined)} result`}>
                  <div className="result-head">
                    <strong>{BUILTIN_MODELS.find(m => m.id === r.id)?.name ?? modelLabel(r.id, models ?? undefined)}</strong>
                    {r.status === "done" && fastest?.id === r.id && results.filter((x) => x.status === "done").length > 1 && (
                      <span className="tag">Fastest</span>
                    )}
                    <span className="grow" />
                    <span className="result-ms">
                      {r.status === "done" ? `${r.elapsedMs.toLocaleString("en-US")} ms` : r.status === "running" ? "Running" : r.status === "queued" ? "Queued" : "Failed"}
                    </span>
                  </div>
                  {(r.status === "done" || r.status === "error") && (
                    <p className="result-text" dir="auto">{r.text || (r.status === "done" ? "No speech detected" : "")}</p>
                  )}
                  {r.status === "done" && r.backend && <span className="result-backend">{r.backend}</span>}
                </li>
              ))}
            </ul>
          )}
        </div>
      )}
    </section>
  );
}

function VoicePane({ settings, onChange, paired, dictationBusy, dictationEpoch, cancelSignal, onTestBusy }: Props) {
  const voice = settings.voice;
  const { models, error: modelsError } = useModels();
  const downloads = useDownloads();
  const downloadErrors = useDownloadErrors();
  const [mics, setMics] = useState<{id:string; name:string}[]>([]);
  const [fallbackReady, setFallbackReady] = useState<boolean | null>(null);
  const shortcutState = useShortcut();
  const portable = portableVoice(shortcutState);
  const shortcut = shortcutState?.shortcut ?? DEFAULT_SHORTCUT;
  const shortcutReady = shortcutState?.ready ?? fallbackReady;

  useEffect(() => {
    void refreshModels();
    let alive = true;
    void hud.voiceMics().then(list => {
      if (alive && Array.isArray(list)) setMics(list.filter(m => m.id !== "default"));
    }).catch(() => {});
    void hud.voiceShortcutReady().then((ready) => alive && setFallbackReady(Boolean(ready))).catch(() => alive && setFallbackReady(false));
    return () => {
      alive = false;
    };
  }, []);

  function setVoice(changes: Partial<VoiceSettings>) {
    onChange({ ...settings, voice: { ...voice, ...changes } });
  }

  function chooseModel(id: VoiceModelId) {
    if (dictationBusy || id === voice.model) return;
    // Free the previous recognizer. Nothing is loaded until the next use.
    void hud.voiceUnload().catch(() => {});
    setVoice({ model: id });
  }

  const anyInstalled = Boolean(models?.some((m) => m.installed));
  const rows = BUILTIN_MODELS.map((b) => models?.find((m) => m.id === b.id) ?? { id: b.id, name: b.name, bytes: 0, installed: false });
  const endpointBad = voice.endpoint.trim() !== "" && !isLoopbackUrl(voice.endpoint);
  const pathBad = voice.modelPath.trim() !== "" && !isAbsoluteGgufPath(voice.modelPath);
  const availableDestinations = portable ? destinations.filter(d => d.id !== "paste") : destinations;
  const destination = availableDestinations.find((d) => d.id === voice.destination) ?? destinations[0];
  const threadBlocked = voice.destination === "thread" && !paired;

  return (
    <div className="pane" role="tabpanel" id="settings-panel-voice" aria-labelledby="settings-tab-voice">
      <CompareTest
        voice={voice}
        dictationBusy={dictationBusy}
        dictationEpoch={dictationEpoch}
        cancelSignal={cancelSignal}
        onTestBusy={onTestBusy}
      />
      <ShortcutField disabled={dictationBusy} fallbackReady={fallbackReady} />
      <div className="field">
        <Segmented<"hold" | "toggle"> label="Shortcut mode" value={voice.mode}
          onChange={mode => setVoice({mode})}
          options={[{id:"hold",label:"Hold to talk"},{id:"toggle",label:"Tap to toggle"}]} />
        <p className="field-hint">
          {shortcut === "Off" ? "The shortcut is off. " : (
            <>
              {voice.mode === "toggle" ? "Tap" : "Hold"} <ShortcutKeys shortcut={shortcut} /> to talk. {voice.mode === "toggle" ? "Tap again" : isModifierPair(shortcut) ? "Release either" : "Release"} to finish{portable ? ". Click × to cancel." : <>, <kbd>Esc</kbd> to cancel.</>}{" "}
            </>
          )}
          Limit 90 seconds. The composer mic always creates a draft.
        </p>
      </div>
      <Field title="Pill click">
        <Segmented<PillClickAction>
          label="Pill click"
          value={voice.pillClick}
          onChange={(pillClick) => setVoice({ pillClick })}
          options={[
            { id: "open", label: "Open panel" },
            { id: "dictate", label: "Start dictation" },
          ]}
        />
        <p className="field-hint">
          {voice.pillClick === "open"
            ? "Click the pill to open Pulse. Double-click to dictate."
            : "Click the pill to dictate. Double-click to open Pulse."}
        </p>
      </Field>
      <Field
        title="Model"
        aside={models && !anyInstalled ? <span className="field-note warn">No model installed</span> : undefined}
      >
        <div className="model-list" role="radiogroup" aria-label="Voice model">
          {rows.map((m) => {
            const progress = downloads[m.id];
            const pct = progress && progress.total > 0 ? Math.min(100, Math.round((progress.received / progress.total) * 100)) : null;
            const selected = voice.model === m.id;
            return (
              <div key={m.id} className="model-row" data-selected={selected} data-installed={m.installed}>
                <button
                  type="button"
                  className="model-pick"
                  role="radio"
                  aria-checked={selected}
                  aria-label={`Use ${m.name}${m.installed ? "" : " (not downloaded)"}`}
                  onClick={() => chooseModel(m.id as VoiceModelId)}
                >
                  <span className="radio" aria-hidden="true" />
                  <span className="model-name">{m.name}</span>
                  <span className="model-size">{formatBytes(m.bytes)}</span>
                </button>
                {m.installed ? (
                  <span className="model-state ok" aria-label={`${m.name} installed`}><Check size={13} strokeWidth={2.4} /></span>
                ) : progress ? (
                  <span className="model-dl">
                    <span className="bar" aria-hidden="true"><i style={pct === null ? undefined : { width: `${pct}%` }} data-indeterminate={pct === null} /></span>
                    <span className="pct">{pct === null ? "…" : `${pct}%`}</span>
                    <button type="button" className="icon-btn" aria-label={`Cancel ${m.name} download`} onClick={() => cancelDownload(m.id)}>
                      <X size={12} />
                    </button>
                  </span>
                ) : (
                  <button
                    type="button"
                    className="icon-btn dl"
                    aria-label={`Download ${m.name}${m.bytes ? ` (${formatBytes(m.bytes)})` : ""}`}
                    title={`Download ${formatBytes(m.bytes)}`.trim()}
                    disabled={!models}
                    onClick={() => startDownload(m.id)}
                  >
                    <Download size={13} />
                  </button>
                )}
                {downloadErrors[m.id] && <p className="field-error row-error" role="alert">{downloadErrors[m.id]}</p>}
              </div>
            );
          })}

          <div className="model-row" data-selected={voice.model === "custom"}>
            <button type="button" className="model-pick" role="radio" aria-checked={voice.model === "custom"} aria-label="Use local endpoint" onClick={() => chooseModel("custom")}>
              <span className="radio" aria-hidden="true" />
              <span className="model-name">Local endpoint</span>
              <span className="model-size">OpenAI compatible</span>
            </button>
          </div>
          {voice.model === "custom" && (
            <div className="model-extra">
              <input
                className="text-input"
                value={voice.endpoint}
                spellCheck={false}
                autoComplete="off"
                aria-label="Endpoint URL"
                aria-invalid={endpointBad}
                placeholder="http://127.0.0.1:8080/v1/audio/transcriptions"
                onChange={(e) => setVoice({ endpoint: e.target.value })}
              />
              <input
                className="text-input"
                value={voice.customModel}
                spellCheck={false}
                autoComplete="off"
                aria-label="Endpoint model name"
                placeholder="Model name (optional)"
                onChange={(e) => setVoice({ customModel: e.target.value })}
              />
              {endpointBad && <p className="field-error">Only this PC: 127.0.0.1, localhost or [::1]</p>}
            </div>
          )}

          <div className="model-row" data-selected={voice.model === "gguf"}>
            <button type="button" className="model-pick" role="radio" aria-checked={voice.model === "gguf"} aria-label="Use local GGUF file" onClick={() => chooseModel("gguf")}>
              <span className="radio" aria-hidden="true" />
              <span className="model-name">Local GGUF</span>
              <span className="model-size">Your file</span>
            </button>
          </div>
          {voice.model === "gguf" && (
            <div className="model-extra">
              <input
                className="text-input"
                value={voice.modelPath}
                spellCheck={false}
                autoComplete="off"
                aria-label="GGUF file path"
                aria-invalid={pathBad}
                placeholder={portable ? "/path/to/model.gguf" : "C:\\Models\\whisper.gguf"}
                onChange={(e) => setVoice({ modelPath: e.target.value })}
              />
              {pathBad && <p className="field-error">Use the full path to a .gguf file</p>}
            </div>
          )}
        </div>
        {modelsError && !models && <p className="field-error">Models unavailable: {modelsError.replace(/^Error:\s*/, "")}</p>}
      </Field>

      {voice.model !== "custom" && (
        <Field title="Run on">
          <Segmented<VoiceDevice>
            label="Device"
            value={voice.device}
            onChange={(device) => setVoice({ device })}
            options={[{ id: "auto", label: "Auto" }, { id: "cpu", label: "CPU" }, { id: "gpu", label: "GPU" }]}
          />
        </Field>
      )}

      {voice.model === "nano" && (
        <section className="field nano-background">
          <label className="check-row" htmlFor="voice-nano-background">
            <span className="check-control">
              <input
                id="voice-nano-background"
                className="check-input"
                type="checkbox"
                checked={voice.nanoBackground}
                aria-describedby="voice-nano-background-hint"
                onChange={(e) => setVoice({ nanoBackground: e.target.checked })}
              />
              <Check size={11} strokeWidth={2.8} className="check-mark" aria-hidden="true" />
            </span>
            <span className="check-label">Transcribe while speaking</span>
          </label>
          <p className="field-hint" id="voice-nano-background-hint">Nano works locally as you speak. Text stays private until you stop.</p>
        </section>
      )}

      <Field title="Vocabulary" aside={<span className="field-note">Comma or new line</span>}>
        <textarea
          className="text-input words"
          value={voice.words}
          rows={2}
          spellCheck={false}
          aria-label="Vocabulary"
          placeholder="Names and coding terms, like T3 Code, Pulse, useEffect"
          onChange={(e) => setVoice({ words: e.target.value })}
        />
      </Field>

      <section className="field">
        <label className="check-row" htmlFor="voice-remove-fillers">
          <span className="check-control">
            <input
              id="voice-remove-fillers"
              className="check-input"
              type="checkbox"
              checked={voice.removeFillers}
              aria-describedby="voice-remove-fillers-hint"
              onChange={(e) => setVoice({ removeFillers: e.target.checked })}
            />
            <Check size={11} strokeWidth={2.8} className="check-mark" aria-hidden="true" />
          </span>
          <span className="check-label">Remove fillers</span>
        </label>
        <p className="field-hint" id="voice-remove-fillers-hint">Removes “uh”, “um” and “erm” on this device.</p>
      </section>

      <Field title="Shortcut result">
        <Segmented<VoiceDestination>
          className="dest-seg"
          label="Send dictation to"
          value={destination.id}
          onChange={(d) => setVoice({ destination: d })}
          options={availableDestinations.map((d) => ({ id: d.id, label: d.label }))}
        />
        {voice.destination === "thread" ? (
          <p className="caution" role="note">
            <TriangleAlert size={13} aria-hidden="true" />
            <span>
              {threadBlocked ? "Link T3 first. Until then dictation is copied. " : ""}
              Starts a new T3 thread right away with full access, in your pinned or most recent project.
            </span>
          </p>
        ) : (
          <p className="field-hint">{portable && destination.id === "auto" ? "Copies to your clipboard and lets you choose a thread when paired." : destination.hint}</p>
        )}
      </Field>

      <Field
        title="Microphone"
        aside={
          <span className={`field-note ${shortcutReady === false && shortcut !== "Off" ? "warn" : ""}`}>
            {shortcut === "Off" ? "Shortcut off" : shortcutReady === null ? "" : shortcutReady ? "Shortcut ready" : "Shortcut unavailable"}
          </span>
        }
      >
        <MicPicker value={voice.mic} mics={mics} onChange={(mic) => setVoice({ mic })} />
        {!portable && <>
        <label className="check-row">
          <span className="check-control">
            <input className="check-input" type="checkbox" checked={voice.mutePlayback}
              disabled={dictationBusy} onChange={event => setVoice({ mutePlayback: event.target.checked })} />
            <Check size={11} strokeWidth={2.8} className="check-mark" aria-hidden="true" />
          </span>
          <span className="check-label">Mute other apps while recording</span>
        </label>
        <p className="field-hint">Sound returns when the mic stops. Videos keep playing.</p>
        </>}
      </Field>

    </div>
  );
}

function AlertsPane({ settings, onChange }: Props) {
  function setMode(kind: NoticeKind, mode: AlertMode) {
    onChange({ ...settings, alerts: { ...settings.alerts, [kind]: mode } });
  }
  const options: { id: AlertMode; label: string; title: string }[] = [
    { id: "off", label: "Off", title: "Off" },
    ...ALERT_DURATIONS.map((ms) => ({ id: ms as AlertMode, label: `${ms / 1000}s`, title: `${ms / 1000} seconds` })),
    { id: "stay", label: "Stay", title: "Stay until dismissed" },
  ];
  return (
    <div className="pane" role="tabpanel" id="settings-panel-alerts" aria-labelledby="settings-tab-alerts">
      <ul className="alert-list">
        {ALERT_KINDS.map((kind) => {
          const meta = alertMeta[kind];
          return (
            <li key={kind} className="alert-row" data-kind={kind}>
              <span className="alert-name">
                <span className="alert-icon" aria-hidden="true"><meta.Icon size={13} strokeWidth={2.3} /></span>
                {meta.label}
              </span>
              <Segmented<AlertMode>
                className="tight"
                label={`${meta.label} alerts`}
                value={settings.alerts[kind]}
                onChange={(mode) => setMode(kind, mode)}
                options={options}
              />
            </li>
          );
        })}
      </ul>
      <p className="field-hint">Timed alerts fade on their own. Stay alerts wait for a click or ×. Alerts stack up to four and never show while Pulse is open.</p>
    </div>
  );
}

export function Settings(props: Props) {
  const { tab, onTab, onClose } = props;
  const [quitError, setQuitError] = useState("");
  return (
    <div className="settings">
      <div className="seg tabs" role="tablist" aria-label="Settings">
        {(["voice", "alerts"] as const).map((id) => (
          <button
            key={id}
            type="button"
            role="tab"
            id={`settings-tab-${id}`}
            aria-selected={tab === id}
            aria-controls={`settings-panel-${id}`}
            onClick={() => onTab(id)}
          >
            {id === "voice" ? "Voice" : "Alerts"}
          </button>
        ))}
      </div>
      <div className="settings-body" key={tab}>
        {tab === "voice" ? <VoicePane {...props} /> : <AlertsPane {...props} />}
      </div>
      {props.voiceSlot ? <div className="settings-foot voice-foot">{props.voiceSlot}</div> : <div className="settings-foot">
        <button
          type="button"
          className="quit"
          aria-label="Quit Pulse"
          onClick={() => {
            setQuitError("");
            void hud.quitPulse().catch((e) => setQuitError(String(e)));
          }}
        >
          <Power size={13} strokeWidth={2.2} aria-hidden="true" /> Quit Pulse
        </button>
        {quitError && <span className="quit-error" role="alert">{quitError}</span>}
        <button type="button" className="done" aria-label="Close settings" onClick={onClose}>Done</button>
      </div>}
    </div>
  );
}
