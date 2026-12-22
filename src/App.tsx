import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import type { CSSProperties, FormEvent, MouseEvent, PointerEvent } from "react";
import { ArrowUpRight, Check, CircleAlert, Globe, MessageCircleQuestion, Mic, Settings2, ShieldCheck, X } from "lucide-react";
import * as hud from "./bridge";
import { TranscriptPicker, type PendingTranscript } from "./TranscriptPicker";
import { ThreadList } from "./ThreadList";
import { threadSection } from "./threadSections";
import { Settings, type SettingsTab } from "./SettingsPanel";
import { useShortcut, portableVoice, shortcutLabel, DEFAULT_SHORTCUT } from "./Shortcut";
import { VoiceBar, CompactVoice } from "./VoiceBar";
import { alertDuration, hasStoredSettings, loadSettings, saveSettings, type PulseSettings } from "./settings";
import { buildPairArgs, isPairingLink, serverDisplayHost } from "./pairing";
import { isBusy, useDictation } from "./useDictation";
import { startVoiceListeners, refreshModels, useNanoReady } from "./voiceStore";
import "./voice.css";
import {
  cleanText,
  computeHudLayout,
  deriveActivity,
  sameHitRect,
  skinBoundsForView,
  type View,
  type ViewportSize,
} from "./layout";
import {
  clearTimedNotices,
  dismissMatchingNotices,
  dismissNotice,
  enqueueNotice,
  isNoticeKind,
  nextNoticeExpiry,
  NOTICE_MS,
  NOTICE_ROW_HEIGHT,
  pruneExpiredNotices,
  type NoticeItem,
} from "./notices";
import type { Edge, HitRect, HudConfig, NoticeKind, T3EventPayload, T3StatePayload } from "./types";

const DRAG_THRESHOLD_PX = 3;
const POST_DRAG_COOLDOWN_MS = 250;
const OUTSIDE_TOGGLE_GUARD_MS = 350;
const AWAY_COLLAPSE_MS = 3000;
const DOUBLE_CLICK_MS = 200;
const TRANSCRIPT_AUTO_DISMISS_MS = 6000;
const NOTICE_EXIT_MS = 180;
const noticeTypes: Record<NoticeKind, { label: string; Icon: typeof Check }> = {
  completed: { label: "Completed", Icon: Check },
  review: { label: "Needs review", Icon: ShieldCheck },
  waiting: { label: "Waiting for input", Icon: MessageCircleQuestion },
  failed: { label: "Run failed", Icon: CircleAlert },
};
const NOTCH_LATCH_MARGIN_PX = 4;

type CustomStyle = CSSProperties & Record<`--${string}`, string>;

function readViewport(): ViewportSize {
  return {
    width: Math.max(1, window.innerWidth),
    height: Math.max(1, window.innerHeight),
  };
}

function pointInsideRect(point: { x: number; y: number } | null, rect: HitRect, pad: number): boolean {
  if (!point) return false;
  return (
    point.x >= rect.x - pad &&
    point.x <= rect.x + rect.width + pad &&
    point.y >= rect.y - pad &&
    point.y <= rect.y + rect.height + pad
  );
}

function PulseMark() {
  const trace = "M2 11h10l4.3-8L23 19l4.3-12 2.8 4H40";
  return (
    <svg className="pulse-mark" aria-hidden="true" viewBox="0 0 42 22" fill="none"
      stroke="currentColor" strokeWidth="2.4" strokeLinecap="round" strokeLinejoin="round">
      <path d={trace} />
      <path className="trace" d={trace} pathLength="100" />
    </svg>
  );
}

export default function App() {
  const [ready, setReady] = useState(false);
  const [docking, setDocking] = useState(false);
  const [config, setConfig] = useState<HudConfig>();
  const [t3, setT3] = useState<T3StatePayload>();
  const [view, setView] = useState<View>("notch");
  const [viewport, setViewport] = useState<ViewportSize>(readViewport);
  const [notices, setNotices] = useState<NoticeItem[]>([]);
  const [retractingNotices, setRetractingNotices] = useState<NoticeItem[]>([]);
  const [now, setNow] = useState(Date.now);
  const [error, setError] = useState("");
  const [pairing, setPairing] = useState(false);
  const [code, setCode] = useState("");
  const [serverUrl, setServerUrl] = useState("");
  const [serverFieldOpen, setServerFieldOpen] = useState(false);
  const [draft, setDraft] = useState("");
  const [transcripts, setTranscripts] = useState<PendingTranscript[]>([]);
  const transcriptsRef = useRef<PendingTranscript[]>(transcripts);
  transcriptsRef.current = transcripts;
  const nextTranscript = useRef(0);
  const [lastPickerActivityAt, setLastPickerActivityAt] = useState(0);
  const [sentId, setSentId] = useState<number>();
  useEffect(() => {
    if (!sentId) return;
    const timer = window.setTimeout(() => setSentId(undefined), 1800);
    return () => window.clearTimeout(timer);
  }, [sentId]);
  const pending = transcripts[0];
  const choosingThread = !!pending && !!config?.paired;
  const [sending, setSending] = useState(false);
  const [pointerInside, setPointerInside] = useState(false);
  const [lastTypedAt, setLastTypedAt] = useState(0);
  const [settings, setSettings] = useState<PulseSettings>(loadSettings);
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [settingsTab, setSettingsTab] = useState<SettingsTab>("voice");
  const [dictationEpoch, setDictationEpoch] = useState(0);
  const [voiceCancelSignal, setVoiceCancelSignal] = useState(0);

  const composer = useRef<HTMLInputElement>(null);
  const pairInputRef = useRef<HTMLInputElement>(null);
  const serverInputRef = useRef<HTMLInputElement>(null);
  const serverTouched = useRef(false);
  const focusRequested = useRef(false);
  const pressed = useRef<{ id: number; x: number; y: number; grab: [number, number] } | null>(null);
  const dragging = useRef(false);
  const justDraggedUntil = useRef(0);
  const hoverLatchedUntilLeave = useRef(false);
  const collapsedByOutsideAt = useRef(0);
  const lastPointerPos = useRef<{ x: number; y: number } | null>(null);
  const lastHitRect = useRef<HitRect | null>(null);
  const actionReceivedBeforeReady = useRef(false);
  const settingsRef = useRef(settings);
  settingsRef.current = settings;
  const testBusy = useRef(false);
  const lastPreserveFocus = useRef(false);
  const lastNoticeId = useRef(0);
  const lastHitExpanded = useRef<boolean | null>(null);
  const pillClickTimer = useRef<number | undefined>(undefined);
  const t3Ref = useRef<T3StatePayload | undefined>(t3);
  t3Ref.current = t3;

  function clearPillClickTimer() {
    if (pillClickTimer.current !== undefined) {
      window.clearTimeout(pillClickTimer.current);
      pillClickTimer.current = undefined;
    }
  }

  const edge: Edge = config?.edge ?? "bottom";
  const paired = config?.paired ?? false;
  const isNotice = view === "notice";
  const visibleNotices = isNotice ? notices : retractingNotices;
  const noticeCount = Math.max(1, visibleNotices.length);

  const trimmedCode = code.trim();
  const linkInput = isPairingLink(trimmedCode);
  const codeInput = trimmedCode.length > 0 && !linkInput;
  const showServerField = !paired && !linkInput && (codeInput || serverFieldOpen);
  const rememberedUrl = config?.t3BaseUrl?.trim() ?? "";
  const rememberedHost = serverDisplayHost(rememberedUrl);

  // Settings always get the full card height, including before pairing.
  const tallCard = paired || settingsOpen;
  const unpairedCardHeight = showServerField ? 186 : 142;
  const layout = useMemo(
    () => computeHudLayout(viewport, edge, tallCard, noticeCount, tallCard ? undefined : unpairedCardHeight),
    [viewport, edge, tallCard, noticeCount, unpairedCardHeight],
  );

  const skin = useMemo(
    () => skinBoundsForView(layout, viewport, view, noticeCount),
    [layout, viewport, view, noticeCount],
  );

  const viewRef = useRef<View>(view);
  viewRef.current = view;
  const noticesRef = useRef<NoticeItem[]>(notices);
  noticesRef.current = notices;
  const layoutRef = useRef(layout);
  layoutRef.current = layout;
  const configRef = useRef(config);
  configRef.current = config;

  function setHudView(next: View) {
    viewRef.current = next;
    setView(next);
  }

  function updateSettings(next: PulseSettings) {
    settingsRef.current = next;
    setSettings(next);
    saveSettings(next);
  }

  // Dictated text lands in the composer, appended to whatever is already
  // there. It is never sent from here.
  function addToDraft(text: string) {
    setDraft((prev) => (prev.trim() ? `${prev.replace(/\s+$/, "")} ${text}` : text));
    setLastTypedAt(Date.now());
    if (viewRef.current === "card") {
      requestAnimationFrame(() => {
        const input = composer.current;
        if (!input) return;
        input.focus();
        input.setSelectionRange(input.value.length, input.value.length);
      });
    }
  }

  const dictation = useDictation({
    getSettings: () => settingsRef.current,
    isPaired: () => Boolean(configRef.current?.paired),
    onDraft: addToDraft,
    onChooseThread: (text, copied) => {
      const field = composer.current;
      if (copied && viewRef.current === "card" && document.hasFocus() &&
          field && document.activeElement === field && !field.readOnly) {
        field.setRangeText(text, field.selectionStart ?? field.value.length, field.selectionEnd ?? field.value.length, "end");
        setDraft(field.value);
        setLastTypedAt(Date.now());
        return;
      }
      const input = document.activeElement;
      if (copied && viewRef.current === "card" && document.hasFocus() && input instanceof HTMLTextAreaElement &&
          input.hasAttribute("data-dictation-target") && !input.readOnly) {
        input.setRangeText(text, input.selectionStart, input.selectionEnd, "end");
        const value = input.value;
        setTranscripts(previous => previous.map(item => item.id === pending?.id ? { ...item, text: value, copied: text } : item));
        return;
      }
      const item: PendingTranscript = { id: ++nextTranscript.current, text, copied: copied ? text : null, edited: false };
      setTranscripts([item]);
      setLastPickerActivityAt(Date.now());
      setSettingsOpen(false);
      clearTimedNoticesOnly();
      setHudView("card");
    },
    isTestBusy: () => testBusy.current,
    onStart: () => {
      clearPillClickTimer();
      setDictationEpoch((n) => n + 1);
    },
  });
  const shortcutState = useShortcut();
  const shortcut = shortcutState?.shortcut ?? DEFAULT_SHORTCUT;
  // Only Windows pastes into the editor you came from, so only there does the resting
  // pill refuse focus. Elsewhere a click must focus Pulse or typing would miss the card.
  const pillTakesFocus = portableVoice(shortcutState);
  const voice = dictation.session;
  const voiceRef = dictation.ref;
  const dictationRef = useRef(dictation);
  dictationRef.current = dictation;

  // Where the HUD rests after the card closes or a drag ends. A shortcut
  // dictation keeps its waveform. A mic dictation belongs to the card and ends with it.
  function voiceRestView(): "voice" | null {
    const session = voiceRef.current;
    if (session.phase === "idle") return null;
    if (session.source === "mic") {
      dictationRef.current.cancel();
      return null;
    }
    return "voice";
  }

  // Return from the dictation pill to any alerts still due, else to the notch.
  function leaveVoiceView() {
    const remaining = pruneExpiredNotices(noticesRef.current, Date.now());
    noticesRef.current = remaining;
    setNotices(remaining);
    if (remaining.length > 0) {
      setRetractingNotices([]);
      setHudView("notice");
      return;
    }
    const overNotch = pointInsideRect(lastPointerPos.current, layoutRef.current.handle, NOTCH_LATCH_MARGIN_PX);
    hoverLatchedUntilLeave.current = overNotch;
    if (!overNotch) setPointerInside(false);
    setHudView("notch");
  }

  function clearTimedNoticesOnly(options?: { keepRetract?: boolean }) {
    const prev = noticesRef.current;
    if (prev.length === 0) {
      if (!options?.keepRetract) setRetractingNotices([]);
      return;
    }
    const kept = clearTimedNotices(prev);
    noticesRef.current = kept;
    setNotices(kept);
    if (kept.length === 0 && options?.keepRetract && viewRef.current === "notice") {
      setRetractingNotices(prev);
    } else if (kept.length === 0) {
      setRetractingNotices([]);
    }
  }

  function clearActiveNotices(options?: { keepRetract?: boolean }) {
    const prev = noticesRef.current;
    if (prev.length === 0) {
      if (!options?.keepRetract) setRetractingNotices([]);
      return;
    }
    noticesRef.current = [];
    setNotices([]);
    if (options?.keepRetract && viewRef.current === "notice") {
      setRetractingNotices(prev);
    } else {
      setRetractingNotices([]);
    }
  }

  function collapseToNotch(options?: { outside?: boolean; clearAllNotices?: boolean }) {
    clearPillClickTimer();
    composer.current?.blur();
    if (options?.outside) {
      collapsedByOutsideAt.current = Date.now();
    }
    const activeTranscript = transcriptsRef.current[0];
    if (activeTranscript && activeTranscript.copied !== null && !activeTranscript.edited) {
      setTranscripts([]);
    }
    if (voiceRestView() === "voice") {
      setHudView("voice");
      return;
    }
    if (options?.clearAllNotices) {
      clearActiveNotices({ keepRetract: true });
    } else {
      clearTimedNoticesOnly({ keepRetract: true });
      if (noticesRef.current.length > 0) {
        setRetractingNotices([]);
        setHudView("notice");
        return;
      }
    }
    const overNotch = pointInsideRect(lastPointerPos.current, layoutRef.current.handle, NOTCH_LATCH_MARGIN_PX);
    if (overNotch) {
      hoverLatchedUntilLeave.current = true;
    } else {
      hoverLatchedUntilLeave.current = false;
      setPointerInside(false);
    }
    setHudView("notch");
  }

  useEffect(() => {
    let alive = true;
    let sequence = 0;
    // A question can arrive while a run keeps working. Reconcile the event
    // and state streams by request identity, independent of the run status.
    const seen = new Set<string>();
    const pending = new Map<string, T3EventPayload>();
    let initialized = false;
    let retry: number | undefined;

    function display(event: T3EventPayload) {
      const {kind, title, threadId} = event;
      if (!isNoticeKind(kind)) return;
      const durationMs = alertDuration(settingsRef.current.alerts[kind]);
      if (durationMs === null) return;
      const next = enqueueNotice(noticesRef.current, { kind, title, threadId, durationMs }, Date.now(), ++sequence);
      if (!next) return;
      noticesRef.current = next;
      setRetractingNotices([]);
      setNotices(next);
      setHudView("notice");
    }

    function drain() {
      if (!alive || !pending.size || retry !== undefined) return;
      if (!initialized) return;
      if (dragging.current || pressed.current || viewRef.current === "card" ||
          viewRef.current === "voice" || isBusy(voiceRef.current.phase)) {
        // Start the configured duration on presentation, never while hidden.
        retry = window.setTimeout(() => { retry = undefined; drain(); }, 180);
        return;
      }
      if (configRef.current?.paired) {
        const liveThreads = t3Ref.current?.threads;
        for (const event of pending.values()) {
          if (event.kind === "waiting" || event.kind === "review") {
            const match = liveThreads?.find((t) => t.id === event.threadId);
            if (match && !match.waiting) continue;
          }
          display(event);
        }
      }
      pending.clear();
    }

    function notify(event: T3EventPayload) {
      const {kind, threadId, attentionKey} = event;
      if (!alive || !isNoticeKind(kind) || !threadId || (initialized && !configRef.current?.paired)) return;
      if (attentionKey) {
        const key = JSON.stringify([threadId, attentionKey]);
        if (seen.has(key)) return;
        seen.add(key);
        if (seen.size > 512) seen.delete(seen.values().next().value!);
      }
      if (alertDuration(settingsRef.current.alerts[kind]) === null) return;
      // Preserve direct input requests through focus changes and reconnects.
      // An open card already displays ordinary completions.
      if ((viewRef.current === "card" || dragging.current || pressed.current) &&
          kind !== "waiting" && kind !== "review") return;
      pending.set(threadId, event);
      drain();
    }

    function reconcile(state: T3StatePayload) {
      if (!state.connected || !state.paired) return;
      for (const t of state.threads) {
        if (!t.waiting || !t.attentionKey) continue;
        notify({kind: t.needsReview ? "review" : "waiting", threadId: t.id,
          title: t.title, attentionKey: t.attentionKey, detail: "", tone: "warn"});
      }
    }

    const listeners = [
      hud.subscribe("hud:config", (cfg) => {
        if (!alive) return;
        const prev = configRef.current;
        const geometryChanged = !prev || prev.edge !== cfg.edge;
        configRef.current = cfg;
        setConfig(cfg);
        if (dragging.current || geometryChanged) {
          clearActiveNotices();
          if (!dragging.current || viewRef.current !== "card") {
            setHudView(voiceRef.current.phase === "idle" ? "notch" : "voice");
          }
        }
        if (prev?.paired && !cfg.paired) {
          seen.clear();
          pending.clear();
          setTranscripts([]);
          serverTouched.current = false;
          setServerUrl(cfg.t3BaseUrl?.trim() ?? "");
          setServerFieldOpen(false);
          clearActiveNotices();
          setHudView("card");
        }
      }),
      hud.subscribe("hud:hover", ({ inside }) => {
        if (!alive) return;
        if (!inside) {
          hoverLatchedUntilLeave.current = false;
        }
        setPointerInside(inside);
      }),
      hud.subscribe("hud:action", ({ action }) => {
        if (!alive) return;
        clearPillClickTimer();
        actionReceivedBeforeReady.current = true;
        if (action === "collapse") {
          if (viewRef.current === "notice" && noticesRef.current.some(n => n.persistent || n.kind === "waiting" || n.kind === "review")) return;
          collapseToNotch({ outside: true });
        } else if (action === "open_card") {
          clearTimedNoticesOnly();
          setHudView("card");
        } else if (action === "quick_command") {
          const wasCard = viewRef.current === "card";
          focusRequested.current = !wasCard;
          clearTimedNoticesOnly();
          setHudView("card");
          if (wasCard) {
            composer.current?.focus();
          }
        } else {
          if (viewRef.current === "card") {
            collapseToNotch();
          } else if (Date.now() - collapsedByOutsideAt.current >= OUTSIDE_TOGGLE_GUARD_MS) {
            clearTimedNoticesOnly();
            setHudView("card");
          }
        }
      }),
      hud.subscribe("t3:state", (state) => {
        if (alive) {
          t3Ref.current = state;
          setT3(state);
          reconcile(state);
        }
      }),
      hud.subscribe("t3:event", notify),
      hud.subscribe("t3:dismiss", ({ threadId, kinds }) => {
        if (!alive || !threadId) return;
        const queued = pending.get(threadId);
        if (queued && (!kinds || kinds.length === 0 || (isNoticeKind(queued.kind) && kinds.includes(queued.kind)))) {
          pending.delete(threadId);
        }
        const prev = noticesRef.current;
        const next = dismissMatchingNotices(prev, threadId, kinds);
        if (next.length === prev.length) return;
        noticesRef.current = next;
        setNotices(next);
        if (next.length === 0 && viewRef.current === "notice") {
          collapseToNotch({ clearAllNotices: true });
        }
      }),
      hud.subscribe("voice:stopped", ({reason}) => {
        if (!alive) return;
        if (reason === "max") void dictationRef.current.finish();
        else {
          dictationRef.current.cancel();
          setVoiceCancelSignal(n => n + 1);
          setError("Microphone disconnected. Recording discarded.");
        }
      }),
      hud.subscribe("voice:hotkey", (payload) => {
        if (!alive) return;
        clearPillClickTimer();
        if (payload?.action === "cancel") setVoiceCancelSignal((n) => n + 1);
        dictationRef.current.handleHotkey(payload);
      }),
    ];
    const stopVoiceListeners = startVoiceListeners();
    // Prefer the small CPU-friendly recognizer on first use if it is already installed.
    void refreshModels().then(models => {
      if (!alive || !models?.some(m => m.id === "nano" && m.installed)) return;
      if (!hasStoredSettings()) {
        const base = settingsRef.current;
        updateSettings({ ...base, voice: { ...base.voice, model: "nano" } });
      }
    });

    void Promise.all(listeners)
      .then(async () => {
        if (!alive) return;
        const initial = await hud.initialState();
        if (!alive) return;
        configRef.current ??= initial.config;
        setConfig(configRef.current);
        setT3((current) => current ?? initial.t3);
        if (!actionReceivedBeforeReady.current) {
          setHudView(initial.config.paired ? "notch" : "card");
        }
        setReady(true);
        initialized = true;
        reconcile(initial.t3);
        drain();
      })
      .catch((e) => {
        if (!alive) return;
        setError(String(e));
        clearActiveNotices();
        setHudView("card");
        setReady(true);
      });

    const onKey = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      clearPillClickTimer();
      if (voiceRef.current.phase !== "idle") {
        dictationRef.current.cancel();
      } else if (viewRef.current === "notice") {
        collapseToNotch({ clearAllNotices: true });
      } else if (viewRef.current !== "notch") {
        collapseToNotch();
      }
    };
    const onResize = () => {
      setViewport(readViewport());
    };
    const onPointerTrack = (event: globalThis.PointerEvent) => {
      const point = { x: event.clientX, y: event.clientY };
      lastPointerPos.current = point;
      if (
        hoverLatchedUntilLeave.current &&
        !pointInsideRect(point, layoutRef.current.handle, NOTCH_LATCH_MARGIN_PX)
      ) {
        hoverLatchedUntilLeave.current = false;
      }
    };
    const onDocumentLeave = () => {
      hoverLatchedUntilLeave.current = false;
      setPointerInside(false);
    };
    const cancelPress = () => {
      pressed.current = null;
    };

    window.addEventListener("keydown", onKey);
    window.addEventListener("resize", onResize);
    window.addEventListener("blur", cancelPress);
    window.addEventListener("pointermove", onPointerTrack, { passive: true });
    window.addEventListener("pointerdown", onPointerTrack, { passive: true });
    document.documentElement.addEventListener("pointerleave", onDocumentLeave);

    return () => {
      alive = false;
      clearPillClickTimer();
      window.clearTimeout(retry);
      pending.clear();
      stopVoiceListeners();
      window.removeEventListener("keydown", onKey);
      window.removeEventListener("resize", onResize);
      window.removeEventListener("blur", cancelPress);
      window.removeEventListener("pointermove", onPointerTrack);
      window.removeEventListener("pointerdown", onPointerTrack);
      document.documentElement.removeEventListener("pointerleave", onDocumentLeave);
      for (const listener of listeners) void listener.then((stop) => stop()).catch(console.error);
    };
  }, []);

  // Report deterministic target hit rectangle only when ready and changed (zero per-frame IPC).
  // The dictation pill and alerts that stay ignore outside clicks, so
  // working in another app never dismisses them. Their own buttons do.
  const hasPersistentNotice = notices.some((n) => n.persistent);
  useLayoutEffect(() => {
    if (!ready) return;
    const surface = view === "card" || view === "notice";
    const nextRect = surface ? layout[view] : layout.handle;
    const expanded = view === "card" || (view === "notice" && !hasPersistentNotice);
    const preserveFocus = pillTakesFocus ? view === "voice" : view !== "card";
    const noticeId = view === "notice" ? Math.max(0, ...notices.map(n => n.id)) : 0;
    if (sameHitRect(lastHitRect.current, nextRect) && lastHitExpanded.current === expanded && lastPreserveFocus.current === preserveFocus && lastNoticeId.current === noticeId) return;
    lastNoticeId.current = noticeId;
    lastPreserveFocus.current = preserveFocus;
    lastHitRect.current = nextRect;
    lastHitExpanded.current = expanded;
    void hud.setHitRect(nextRect, expanded, preserveFocus, noticeId > 0).catch(console.error);
  }, [ready, layout, view, hasPersistentNotice, notices, pillTakesFocus]);

  // Focus composer reliably whether opening card or already on card.
  useLayoutEffect(() => {
    if (view === "card" && focusRequested.current && paired) {
      composer.current?.focus();
    }
    focusRequested.current = false;
    pressed.current = null;
  }, [view, paired]);

  // Each stacked alert owns an independent three-second timer. Hover and
  // state refreshes never prolong a notification.
  useEffect(() => {
    if (view !== "notice") return;
    if (notices.length === 0) {
      collapseToNotch();
      return;
    }
    const earliest = nextNoticeExpiry(notices);
    // Only alerts that stay are left. They wait for a click or their ×.
    if (earliest === null) return;
    let timer: number | undefined;
    const tick = () => {
      if (viewRef.current !== "notice") return;
      const nowMs = Date.now();
      if (nowMs < earliest) {
        timer = window.setTimeout(tick, Math.max(1, earliest - nowMs));
        return;
      }
      const remaining = pruneExpiredNotices(noticesRef.current, nowMs);
      if (remaining.length === 0) {
        collapseToNotch();
        return;
      }
      noticesRef.current = remaining;
      setNotices(remaining);
    };
    timer = window.setTimeout(tick, Math.max(0, earliest - Date.now()));
    return () => {
      if (timer !== undefined) window.clearTimeout(timer);
    };
  }, [notices, view]);

  // Clear the brief exit snapshot once the retract opacity fade completes.
  useEffect(() => {
    if (retractingNotices.length === 0) return;
    const timer = window.setTimeout(() => setRetractingNotices([]), NOTICE_EXIT_MS);
    return () => window.clearTimeout(timer);
  }, [retractingNotices]);

  // A hover is momentary. Only an explicitly opened card waits for the
  // three-second inactivity timeout, which restarts as the user types.
  useEffect(() => {
    if (!ready || view === "notch" || view === "notice" || view === "voice" || pointerInside || sending || pairing || (view === "card" && !paired)) return;
    if (view === "card" && (settingsOpen || choosingThread || isBusy(voice.phase) || voice.phase === "error")) return;
    const timer = window.setTimeout(() => {
      if (!dragging.current && !pressed.current) collapseToNotch();
    }, view === "peek" ? 85 : AWAY_COLLAPSE_MS);
    return () => window.clearTimeout(timer);
  }, [ready, view, pointerInside, paired, lastTypedAt, sending, pairing, settingsOpen, choosingThread, voice.phase]);

  useEffect(() => {
    if (!serverTouched.current) {
      setServerUrl(rememberedUrl);
    }
  }, [rememberedUrl, paired]);

  // Settings live inside the card. Any way the card closes also closes them,
  // which discards a test clip.
  useEffect(() => {
    if (view !== "card" && settingsOpen) setSettingsOpen(false);
  }, [view, settingsOpen]);

  // Clear any pending single-click timer if the HUD leaves the compact pill.
  useEffect(() => {
    if (view !== "notch" && view !== "peek") clearPillClickTimer();
  }, [view]);

  // Auto-dismiss an untouched, already-copied fallback transcript after 6 s of inactivity.
  useEffect(() => {
    if (!ready || !choosingThread || !pending || pending.copied === null || pending.edited) return;
    if (view !== "card" || pointerInside || settingsOpen) return;
    const timer = window.setTimeout(() => {
      const current = transcriptsRef.current[0];
      if (!current || current.id !== pending.id || current.copied === null || current.edited) return;
      setTranscripts([]);
      collapseToNotch();
    }, TRANSCRIPT_AUTO_DISMISS_MS);
    return () => window.clearTimeout(timer);
  }, [ready, choosingThread, pending?.id, pending?.copied, pending?.edited, lastPickerActivityAt, view, pointerInside, settingsOpen]);

  // A shortcut dictation shows its waveform unless the card is already open.
  // When the session ends, alerts that arrived meanwhile get their turn.
  useEffect(() => {
    if (!ready) return;
    if (voice.phase === "idle") {
      if (viewRef.current === "voice") leaveVoiceView();
      return;
    }
    if (voice.source === "hotkey" && !dragging.current && viewRef.current !== "card" && viewRef.current !== "voice") {
      setHudView("voice");
    }
  }, [ready, voice.phase, voice.source, voice.id]);

  const threads = paired && t3?.paired ? t3.threads : [];
  const liveThreads = threads.filter((t) => t.waiting || t.running);
  const recentThreads = threads.filter((t) => !t.waiting && !t.running);
  // Settled rows do not consume the four visible slots.
  const recentOpen = recentThreads.filter(t => threadSection(t) === "open");
  const orderedThreads = [
    ...liveThreads,
    ...recentOpen.filter((t, i) => i + liveThreads.length < 4 || t.group || t.pinned),
    ...recentThreads.filter(t => threadSection(t) === "settled"),
  ];
  const hasLive = liveThreads.length > 0;

  useEffect(() => {
    if (!ready || !paired || view !== "card") return;
    setNow(Date.now());
    const clock = window.setInterval(() => setNow(Date.now()), hasLive ? 1000 : 30000);
    return () => window.clearInterval(clock);
  }, [ready, paired, hasLive, view]);

  const activity = deriveActivity(t3, liveThreads);

  function cancelPointer(event: PointerEvent<HTMLElement>) {
    if (pressed.current?.id === event.pointerId) pressed.current = null;
  }

  function handleSurfaceEnter(surfaceView: View, event: PointerEvent<HTMLElement>) {
    lastPointerPos.current = { x: event.clientX, y: event.clientY };
    if (viewRef.current !== surfaceView) return;
    setPointerInside(true);
    if (surfaceView === "notch") {
      maybeOpenPeek(event);
    }
  }

  function handleSurfaceLeave(surfaceView: View) {
    if (viewRef.current !== surfaceView) return;
    hoverLatchedUntilLeave.current = false;
    setPointerInside(false);
  }

  function maybeOpenPeek(event: PointerEvent<HTMLElement>) {
    if (viewRef.current !== "notch") return;
    if (dragging.current || pressed.current) return;
    if (event.buttons !== 0) return;
    if (event.pointerType && event.pointerType !== "mouse") return;
    if (hoverLatchedUntilLeave.current) return;
    if (Date.now() < justDraggedUntil.current) return;
    setPointerInside(true);
    setHudView("peek");
  }

  const dragHandlers = {
    onPointerDown(event: PointerEvent<HTMLElement>) {
      if (event.button !== 0 || !event.isPrimary || dragging.current) return;
      if ((event.target as Element).closest("header button, [data-nodrag]")) return;
      try {
        const owner = (event.target as Element).closest("button") ?? event.currentTarget;
        owner.setPointerCapture(event.pointerId);
      } catch {
        // Synthetic pointer events in tests may not carry an active pointer capture id.
      }
      const h = layoutRef.current.handle;
      const compact = ["voice", "peek", "notch"].includes(viewRef.current);
      pressed.current = {
        id: event.pointerId, x: event.screenX, y: event.screenY,
        grab: compact ? [event.clientX - h.x - h.width / 2, event.clientY - h.y - h.height / 2] : [0, 0],
      };
    },
    onPointerMove(event: PointerEvent<HTMLElement>) {
      if (dragging.current) return;
      const start = pressed.current;
      if (!start) {
        if (viewRef.current === "notch") {
          maybeOpenPeek(event);
        }
        return;
      }
      if (event.pointerId !== start.id) return;
      if (!(event.buttons & 1)) {
        cancelPointer(event);
        return;
      }
      if (Math.hypot(event.screenX - start.x, event.screenY - start.y) <= DRAG_THRESHOLD_PX) return;
      clearPillClickTimer();
      pressed.current = null;
      dragging.current = true;
      setDocking(true);
      justDraggedUntil.current = Date.now() + POST_DRAG_COOLDOWN_MS;
      hoverLatchedUntilLeave.current = true;
      if (viewRef.current === "notice") {
        clearTimedNoticesOnly({ keepRetract: true });
        setHudView("notch");
      } else {
        setHudView(voiceRef.current.phase === "idle" ? "notch" : "voice");
      }
      try {
        const owner = (event.target as Element).closest("button") ?? event.currentTarget;
        owner.releasePointerCapture(event.pointerId);
      } catch {
        // Ignore if pointer capture was already released.
      }
      void hud
        .startPillDrag(start.grab)
        .catch((e) => setError(String(e)))
        .finally(() => {
          dragging.current = false;
          setDocking(false);
          justDraggedUntil.current = Date.now() + POST_DRAG_COOLDOWN_MS;
          hoverLatchedUntilLeave.current = true;
          setPointerInside(false);
          clearTimedNoticesOnly();
          // A fallback draft may have arrived while the mouse was held.
          if (viewRef.current !== "card") {
            setHudView(voiceRef.current.phase !== "idle" ? "voice" : noticesRef.current.length > 0 ? "notice" : "notch");
          }
        });
    },
    onPointerUp(event: PointerEvent<HTMLElement>) {
      if (pressed.current?.id !== event.pointerId) return;
      pressed.current = null;
    },
    onPointerCancel: cancelPointer,
    onLostPointerCapture: cancelPointer,
  };

  function handleContextMenu(event: MouseEvent<HTMLElement>) {
    if ((event.target as Element).closest("input, textarea")) return;
    event.preventDefault();
    void hud.showHudMenu().catch((e) => setError(String(e)));
  }

  function openCardFromHandle() {
    if (dragging.current || Date.now() <= justDraggedUntil.current) return;
    clearPillClickTimer();
    hoverLatchedUntilLeave.current = false;
    clearTimedNoticesOnly();
    setHudView("card");
  }

  function startPillDictation() {
    if (dragging.current || Date.now() <= justDraggedUntil.current) return;
    clearPillClickTimer();
    hoverLatchedUntilLeave.current = false;
    dictationRef.current.startFromPill();
  }

  function handlePillClick(event: MouseEvent<HTMLButtonElement>) {
    if (dragging.current || (event.detail > 0 && Date.now() <= justDraggedUntil.current)) return;
    const primary = settingsRef.current.voice.pillClick;
    const runPrimary = () => (primary === "open" ? openCardFromHandle() : startPillDictation());
    const runSecondary = () => (primary === "open" ? startPillDictation() : openCardFromHandle());
    if (event.detail === 0) {
      runPrimary();
      return;
    }
    if (event.detail >= 2 || pillClickTimer.current !== undefined) {
      clearPillClickTimer();
      runSecondary();
      return;
    }
    pillClickTimer.current = window.setTimeout(() => {
      pillClickTimer.current = undefined;
      runPrimary();
    }, DOUBLE_CLICK_MS);
  }

  async function link(event: FormEvent) {
    event.preventDefault();
    if (pairing) return;
    const prepared = buildPairArgs(code, serverUrl);
    if (!prepared.ok) {
      setError(prepared.error);
      if (prepared.focus === "server") {
        setServerFieldOpen(true);
        requestAnimationFrame(() => serverInputRef.current?.focus());
      } else {
        pairInputRef.current?.focus();
      }
      return;
    }
    setPairing(true);
    setError("");
    try {
      const next = await hud.pair(prepared.input, prepared.serverUrl);
      setConfig(next);
      setCode("");
      serverTouched.current = false;
      setServerUrl(next.t3BaseUrl?.trim() ?? "");
      setServerFieldOpen(false);
    } catch (e) {
      setError(String(e));
    } finally {
      setPairing(false);
    }
  }

  async function submit(event: FormEvent) {
    event.preventDefault();
    const text = draft.trim();
    if (sending || !text || isBusy(voice.phase)) return;
    setSending(true);
    setError("");
    try {
      const response = await hud.sendPrompt(text, config?.pinnedThreadId ?? null);
      if (!response.ok) throw response.error || "T3 could not send the prompt.";
      setDraft(prev => prev === draft ? "" : prev);
    } catch (e) {
      setError(String(e));
    } finally {
      setSending(false);
    }
  }

  function openThread(threadId: string, options?: { fromNotice?: boolean; persistent?: boolean }) {
    setError("");
    void hud
      .openThread(threadId)
      .then(() => {
        if (options?.fromNotice) {
          if (options.persistent) {
            const next = dismissNotice(noticesRef.current, threadId);
            noticesRef.current = next;
            setNotices(next);
            if (next.length > 0) {
              setRetractingNotices([]);
              setHudView("notice");
              return;
            }
            collapseToNotch({ clearAllNotices: true });
            return;
          }
          clearTimedNoticesOnly({ keepRetract: true });
          if (noticesRef.current.length > 0) {
            setRetractingNotices([]);
            setHudView("notice");
            return;
          }
        }
        collapseToNotch();
      })
      .catch((e) => {
        setError(String(e));
        clearTimedNoticesOnly();
        setHudView("card");
      });
  }

  const message = error || (paired && t3 && !t3.connected ? t3.error : null);

  const shellStyle: CustomStyle = {
    "--skin-outer-clip": skin.outerClip,
    "--skin-inner-clip": skin.innerClip,
    "--notice-time": `${NOTICE_MS}ms`,
    "--panel-x": `${layout.card.x}px`,
    "--panel-y": `${layout.card.y}px`,
  };

  const handleStyle: CSSProperties = {
    width: layout.handle.width,
    height: layout.handle.height,
    transform: `translate3d(${layout.handle.x}px, ${layout.handle.y}px, 0)`,
  };

  const cardStyle: CustomStyle = {
    width: `${layout.card.width}px`,
    height: `${layout.card.height}px`,
  };

  const isCard = view === "card";
  const isVoice = view === "voice";
  const nanoReady = useNanoReady();
  const cold = settings.voice.model === "nano" && !nanoReady;
  const voiceActive = voice.phase !== "idle";

  function openVoiceSettings() {
    dictation.cancel();
    clearActiveNotices();
    setSettingsTab("voice");
    setSettingsOpen(true);
    setHudView("card");
  }

  function dismissPersistent(threadId: string) {
    const next = dismissNotice(noticesRef.current, threadId);
    noticesRef.current = next;
    setNotices(next);
    if (next.length === 0) {
      collapseToNotch({ clearAllNotices: true });
    }
  }

  const voiceBarProps = {
    session: voice,
    paired,
    onStop: () => void dictation.finish(),
    onCancel: () => dictation.cancel(),
    onRetry: () => dictation.retry(),
    onCopy: () => void dictation.copy(),
    onEdit: () => dictation.editInPulse(),
    onSettings: openVoiceSettings,
  };

  if (!ready) return null;

  return (
    <div
      className={`shell ${edge} ${view}`}
      data-edge={edge}
      data-nano-cold={cold}
      data-view={view}
      data-paired={paired ? "true" : "false"}
      data-ready={ready ? "true" : "false"}
      data-docking={docking}
      data-resting={view === "notch" && !pointerInside && !docking}
      style={shellStyle}
    >
      <div className="skin-shadow" aria-hidden="true">
        <div className="skin-border" />
        <div className="skin-fill" />
      </div>

      {/* The pointer target is independent of the animated clip. A fast click
          or drag can land anywhere on the handle, even halfway through a reveal. */}
      <button
        type="button"
        className="handle"
        style={handleStyle}
        aria-label={settings.voice.pillClick === "dictate" ? "Dictate" : "Open Pulse"}
        title={cold ? "Nano will load when you dictate" : undefined}
        aria-description={activity === "wait" ? "Waiting for input" : activity === "live" ? "Working" : undefined}
        hidden={isCard || isNotice || isVoice}
        {...dragHandlers}
        onPointerEnter={(event) => handleSurfaceEnter(view, event)}
        onPointerLeave={() => handleSurfaceLeave(view)}
        onContextMenu={handleContextMenu}
        onClick={handlePillClick}
      />

      <div className="skin-stage">
        <div className="pulse-position" aria-hidden={!isVoice}
          {...(isVoice ? dragHandlers : {})}
          onClickCapture={event => {
            if (dragging.current || (event.detail > 0 && Date.now() <= justDraggedUntil.current)) {
              event.preventDefault();
              event.stopPropagation();
            }
          }}
          onContextMenu={isVoice ? handleContextMenu : undefined}
          style={{
          transform: `translate3d(${layout.handle.x + layout.handle.width / 2}px, ${layout.handle.y + layout.handle.height / 2}px, 0)`,
        }}>
          <div className="pill-frost" aria-hidden="true" />
          {isVoice ? <CompactVoice session={voice} onStop={voiceBarProps.onStop}
            onCancel={voiceBarProps.onCancel} onDetails={openCardFromHandle} />
            : <div className={`pulse ${activity}`}><PulseMark /></div>}
        </div>

        {visibleNotices.length > 0 && (
          <div
            className="notice-stack"
            data-count={visibleNotices.length}
            aria-hidden={!isNotice}
            inert={!isNotice}
            onPointerEnter={(event) => handleSurfaceEnter("notice", event)}
            onPointerLeave={() => handleSurfaceLeave("notice")}
            onContextMenu={handleContextMenu}
          >
            {visibleNotices.map((item, index) => {
              const meta = noticeTypes[item.kind];
              const visualIndex = edge === "top" ? visibleNotices.length - 1 - index : index;
              const rowY = layout.notice.y + visualIndex * NOTICE_ROW_HEIGHT;
              return (
                <button
                  key={item.threadId}
                  type="button"
                  className="notification"
                  data-kind={item.kind}
                  data-thread-id={item.threadId}
                  data-sep={visualIndex > 0 ? "true" : undefined}
                  data-persistent={item.persistent ? "true" : undefined}
                  style={{
                    width: layout.notice.width,
                    height: NOTICE_ROW_HEIGHT,
                    transform: `translate3d(${layout.notice.x}px, ${rowY}px, 0)`,
                    ...(item.persistent ? null : { "--notice-time": `${item.durationMs}ms` }),
                  } as CustomStyle}
                  aria-label={`Open ${item.title} in T3 Code`}
                  {...dragHandlers}
                  onClick={() => {
                    if (!dragging.current && Date.now() > justDraggedUntil.current) {
                      openThread(item.threadId, { fromNotice: true, persistent: item.persistent });
                    }
                  }}
                >
                  <span className="notice-icon" aria-hidden="true">
                    {!item.persistent && (
                      <svg className="countdown" viewBox="0 0 36 36" key={item.id}>
                        <circle cx="18" cy="18" r="16.5" pathLength="100" />
                      </svg>
                    )}
                    <meta.Icon size={17} strokeWidth={2.25} />
                  </span>
                  <span className="notice-copy" role="status" aria-atomic="true">
                    <span className="notice-label">{meta.label}</span>
                    <span className="notice-title" dir="auto">{item.title}</span>
                  </span>
                  {!item.persistent && <ArrowUpRight size={16} aria-hidden="true" />}
                </button>
              );
            })}
            {visibleNotices.map((item, index) => {
              if (!item.persistent) return null;
              const visualIndex = edge === "top" ? visibleNotices.length - 1 - index : index;
              const rowY = layout.notice.y + visualIndex * NOTICE_ROW_HEIGHT;
              return (
                <button
                  key={`dismiss-${item.threadId}`}
                  type="button"
                  className="notice-dismiss"
                  data-nodrag="true"
                  style={{ transform: `translate3d(${layout.notice.x + layout.notice.width - 44}px, ${rowY + 16}px, 0)` }}
                  aria-label={`Dismiss ${item.title} alert`}
                  title="Dismiss"
                  onClick={() => dismissPersistent(item.threadId)}
                >
                  <X size={14} strokeWidth={2.2} aria-hidden="true" />
                </button>
              );
            })}
          </div>
        )}

        <section
          className="panel"
          data-state={isCard ? "open" : "closed"}
          style={cardStyle}
          aria-label="Pulse"
          aria-hidden={!isCard}
          inert={!isCard}
          onPointerEnter={(event) => handleSurfaceEnter("card", event)}
          onPointerLeave={() => handleSurfaceLeave("card")}
          onContextMenu={handleContextMenu}
        >
          <header {...dragHandlers}>
            <div className="brand">
              <PulseMark />
              <strong aria-live="polite">{choosingThread && !settingsOpen ? "Send to T3" : sentId ? "Sent to T3" : "Pulse"}</strong>
            </div>
            <div className="header-actions">
              <button
                type="button"
                className="gear"
                title="Settings"
                aria-label={settingsOpen ? "Close settings" : "Settings"}
                aria-pressed={settingsOpen}
                onClick={() => setSettingsOpen((open) => !open)}
              >
                <Settings2 size={15} strokeWidth={1.9} aria-hidden="true" />
              </button>
              <button
                type="button"
                className="fold" title="Collapse (Esc)"
                aria-label="Collapse"
                onClick={() => collapseToNotch()}
              >
                <svg viewBox="0 0 16 16" aria-hidden="true"><path d="M4 6.5 8 10l4-3.5" /></svg>
              </button>
            </div>
          </header>

          {settingsOpen ? (
            <div className="content-wrap settings-wrap">
              <Settings
                voiceSlot={voiceActive ? <VoiceBar {...voiceBarProps} /> : undefined}
                settings={settings}
                onChange={updateSettings}
                tab={settingsTab}
                onTab={setSettingsTab}
                paired={paired}
                onClose={() => setSettingsOpen(false)}
                dictationBusy={isBusy(voice.phase)}
                dictationEpoch={dictationEpoch}
                cancelSignal={voiceCancelSignal}
                onTestBusy={(busy) => {
                  testBusy.current = busy;
                }}
              />
            </div>
          ) : choosingThread ? (
            <TranscriptPicker key={pending.id} item={pending} t3={t3} visible={isCard}
              onEdit={text => {
                setLastPickerActivityAt(Date.now());
                setTranscripts(prev => prev.map(item => item.id === pending.id ? { ...item, text, edited: true } : item));
              }}
              onCopied={copied => {
                setLastPickerActivityAt(Date.now());
                setTranscripts(prev => prev.map(item => item.id === pending.id ? { ...item, copied } : item));
              }}
              onInteract={() => setLastPickerActivityAt(Date.now())}
              onClose={sent => {
                if (sent) setSentId(pending.id);
                setTranscripts([]);
              }}
            />
          ) : (
          <div className="content-wrap">
            <div className="content">
              {!paired ? (
                <form className="pair" onSubmit={link}>
                  <div className="link-row">
                    <input
                      ref={pairInputRef}
                      value={code}
                      type="password"
                      autoComplete="off"
                      spellCheck={false}
                      aria-label="Paste T3 link or code"
                      placeholder="Paste T3 link or code"
                      readOnly={pairing}
                      onChange={(event) => {
                        setCode(event.target.value);
                        setError("");
                      }}
                    />
                    <button type="submit" disabled={pairing || !trimmedCode}>
                      {pairing ? "Linking…" : "Link"}
                    </button>
                  </div>
                  {showServerField && (
                    <div className="server-row">
                      <Globe size={13} strokeWidth={1.9} className="server-icon" aria-hidden="true" />
                      <input
                        ref={serverInputRef}
                        value={serverUrl}
                        type="text"
                        inputMode="url"
                        autoComplete="off"
                        spellCheck={false}
                        aria-label="T3 server URL"
                        placeholder="Server URL (e.g. https://host:8451)"
                        readOnly={pairing}
                        onChange={(event) => {
                          serverTouched.current = true;
                          setServerUrl(event.target.value);
                          setError("");
                        }}
                      />
                    </div>
                  )}
                  {!message && (
                    <div className="pair-meta">
                      <span className="pair-hint">
                        {linkInput
                          ? "Pairing link includes server"
                          : showServerField && rememberedHost && serverUrl.trim() === rememberedUrl
                            ? "Using remembered server"
                            : "T3 Settings → Sharing & access"}
                      </span>
                      {!linkInput && !codeInput && (
                        <button
                          type="button"
                          className="server-toggle"
                          aria-expanded={showServerField}
                          title={rememberedUrl || undefined}
                          onClick={() => {
                            setServerFieldOpen((open) => {
                              const next = !open;
                              if (next) requestAnimationFrame(() => serverInputRef.current?.focus());
                              return next;
                            });
                            setError("");
                          }}
                        >
                          {showServerField ? "Hide server" : rememberedHost || "Server URL"}
                        </button>
                      )}
                    </div>
                  )}
                </form>
              ) : (
                <>
                  {orderedThreads.length > 0 ? (
                    <section className="thread-section" aria-label={hasLive ? "Live" : "Recent"}>
                      <ThreadList threads={orderedThreads} now={now} open={openThread} t3={t3} />
                    </section>
                  ) : (
                    <div className="empty-wrap">
                      <p className="empty">
                        {!t3 || (!t3.connected && !t3.error)
                          ? "Connecting to T3…"
                          : t3.connected
                            ? "No active threads"
                            : "T3 is offline"}
                      </p>
                    </div>
                  )}
                </>
              )}
            </div>

            {message && (
              <div className="alert-dock">
                <p role="alert">{cleanText(message)}</p>
              </div>
            )}
          </div>
          )}

          {(!paired || choosingThread) && !settingsOpen && voiceActive && isCard && (
            <div className="composer-dock">
              <VoiceBar {...voiceBarProps} />
            </div>
          )}

          {/* Dictation covers the composer instead of replacing it, so the
              typed draft stays mounted and untouched underneath. */}
          {paired && !settingsOpen && !choosingThread && (
            <div className="composer-dock" data-voice={voiceActive && isCard ? (voice.source === "mic" ? "true" : "shortcut") : undefined}>
              {voiceActive && isCard && (
                <div className="voice-overlay">
                  <VoiceBar {...voiceBarProps} />
                </div>
              )}
              <form className="composer" onSubmit={submit} inert={voiceActive && isCard && voice.source === "mic"} aria-hidden={voiceActive && isCard && voice.source === "mic" ? true : undefined}>
                <input
                  ref={composer}
                  value={draft}
                  readOnly={sending}
                  placeholder="Ask T3..."
                  aria-label="Ask T3"
                  onChange={(event) => {
                    setDraft(event.target.value);
                    setLastTypedAt(Date.now());
                  }}
                  onKeyDown={() => setLastTypedAt(Date.now())}
                />
                <button
                  type="button"
                  className="mic"
                  aria-label="Dictate"
                  title={shortcut === "Off" ? "Dictate" : `Dictate (${shortcutLabel(shortcut)})`}
                  disabled={sending}
                  onClick={() => dictation.toggleMic()}
                >
                  <Mic size={14} strokeWidth={2} aria-hidden="true" />
                </button>
                <button type="submit" disabled={sending || !draft.trim() || isBusy(voice.phase)} aria-label="Send">
                  <svg
                    width="14"
                    height="14"
                    viewBox="0 0 16 16"
                    fill="none"
                    stroke="currentColor"
                    strokeLinecap="round"
                    strokeLinejoin="round"
                    strokeWidth="1.75"
                    aria-hidden="true"
                  >
                    <path d="M8 13V3M3.5 7.5 8 3l4.5 4.5" />
                  </svg>
                </button>
              </form>
            </div>
          )}
        </section>
      </div>
    </div>
  );
}
