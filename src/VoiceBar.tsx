import { useEffect, useState } from "react";
import { Check, CircleAlert, Copy, PencilLine, RotateCcw, Settings2, Square, X } from "lucide-react";
import { formatClock, MAX_RECORD_MS, modelLabel } from "./settings";
import { DEFAULT_SHORTCUT, shortcutLabel, useShortcut } from "./Shortcut";
import { useLevel, useNanoReady, useModels } from "./voiceStore";
import type { VoiceSession } from "./useDictation";

const BAR_WEIGHTS = [0.55, 0.85, 1, 0.8, 0.5];

function LevelBars({ live }: { live: boolean }) {
  const level = useLevel();
  const eased = live ? Math.min(1, Math.sqrt(level) * 1.15) : 0;
  return (
    <span className="level-bars" aria-hidden="true">
      {BAR_WEIGHTS.map((weight, i) => (
        <i key={i} style={{ transform: `scaleY(${0.18 + 0.82 * eased * weight})` }} />
      ))}
    </span>
  );
}

function Elapsed({ since }: { since: number }) {
  const [now, setNow] = useState(Date.now);
  useEffect(() => {
    const timer = window.setInterval(() => setNow(Date.now()), 250);
    return () => window.clearInterval(timer);
  }, []);
  const elapsed = Math.min(MAX_RECORD_MS, now - since);
  return <span className="voice-time" aria-hidden="true">{formatClock(elapsed)}</span>;
}

type Props = {
  session: VoiceSession;
  paired: boolean;
  onStop: () => void;
  onCancel: () => void;
  onRetry: () => void;
  onCopy: () => void;
  onEdit: () => void;
  onSettings: () => void;
};

const deliveringLabel: Record<VoiceSession["destination"], string> = {
  auto: "Copying",
  copy: "Copying",
  paste: "Pasting",
  draft: "Adding to draft",
  thread: "Starting thread",
};

export function CompactVoice({ session, onStop, onCancel, onDetails }:
  Pick<Props, "session" | "onStop" | "onCancel"> & { onDetails: () => void }) {
  const { phase, status } = session;
  const ready = useNanoReady();
  const cold = session.model === "nano" && !ready;
  const listening = phase === "recording" || phase === "starting";
  const busy = phase === "transcribing" || phase === "delivering";
  const label = cold && (listening || phase === "transcribing") ? "Loading Nano" : listening ? "Listening" : phase === "transcribing" ? "Transcribing"
    : phase === "delivering" ? deliveringLabel[session.destination] : status;
  return (
    <div className="compact-voice" role="group" data-phase={phase} aria-label={label}>
      {(listening || busy) && (
        <button aria-label="Cancel dictation" title="Cancel (Esc)" onClick={onCancel}><X size={12} /></button>
      )}
      {listening ? (
        <button className="meter" aria-label="Stop and transcribe" title={cold ? "Recording while Nano loads" : "Stop and transcribe"} onClick={onStop}>
          <LevelBars live={phase === "recording"} />
          <span className="record-light" />
        </button>
      ) : busy ? (
        <span className="processing" role="status" aria-label={label}>
          <i /><i /><i />
        </span>
      ) : phase === "error" ? (
        <button className="voice-error" aria-label="Dictation details" title={status} onClick={onDetails}><CircleAlert size={16} /></button>
      ) : (
        <button className="voice-success" aria-label={status || "Dismiss"} title={status} onClick={onCancel}><Check size={17} /></button>
      )}
    </div>
  );
}

export function VoiceBar({ session, paired, onStop, onCancel, onRetry, onCopy, onEdit, onSettings }: Props) {
  const { models } = useModels();
  const shortcut = useShortcut()?.shortcut ?? DEFAULT_SHORTCUT;
  const { phase, source, mode } = session;
  const ready = useNanoReady();
  const cold = session.model === "nano" && !ready;
  const capturing = phase === "starting" || phase === "recording";
  const name = modelLabel(session.model, models ?? undefined);

  let label: string;
  let sub: string;
  if (phase === "starting") {
    label = "Starting mic";
    sub = name;
  } else if (phase === "recording") {
    label = cold ? "Listening · loading Nano" : "Listening";
    sub = mode === "hold" ? "Release to finish" : source === "hotkey" && shortcut !== "Off" ? `${shortcutLabel(shortcut)} to finish` : "Stop when done";
  } else if (phase === "transcribing") {
    label = cold ? "Loading Nano" : "Transcribing";
    sub = name;
  } else if (phase === "delivering") {
    label = deliveringLabel[session.destination];
    sub = session.text;
  } else {
    label = session.status;
    sub = session.detail;
  }

  const nodrag = { "data-nodrag": "true" } as const;
  const iconSize = 14;

  return (
    <div
      className="voice-bar inline"
      data-phase={phase}
      data-source={source}
      role="group"
      aria-label="Dictation"
    >
      <span className="voice-orb" aria-hidden="true">
        {capturing ? <LevelBars live={phase === "recording"} />
          : phase === "done" ? <Check size={iconSize + 1} strokeWidth={2.4} />
          : phase === "error" ? <CircleAlert size={iconSize + 1} strokeWidth={2.2} />
          : <span className="voice-spinner" />}
      </span>

      <span className="voice-copy" role="status" aria-live="polite" aria-atomic="true">
        <span className="voice-label">
          {label}
          {phase === "recording" && <Elapsed since={session.startedAt} />}
        </span>
        {sub && <span className="voice-sub" dir="auto" title={sub}>{sub}</span>}
      </span>

      <span className="voice-actions">
        {capturing && (
          <button type="button" className="voice-btn primary" aria-label="Stop and transcribe" title="Stop and transcribe" onClick={onStop} {...nodrag}>
            <Square size={10} strokeWidth={0} fill="currentColor" />
          </button>
        )}
        {phase === "error" && session.failed === "setup" && (
          <button type="button" className="voice-btn" aria-label="Open voice settings" title="Voice settings" onClick={onSettings} {...nodrag}>
            <Settings2 size={iconSize} />
          </button>
        )}
        {phase === "error" && session.failed !== "setup" && (
          <button type="button" className="voice-btn" aria-label="Retry" title="Retry" onClick={onRetry} {...nodrag}>
            <RotateCcw size={iconSize} />
          </button>
        )}
        {phase === "error" && session.failed === "deliver" && session.text && (
          <button type="button" className="voice-btn" aria-label="Copy transcript" title="Copy transcript" onClick={onCopy} {...nodrag}>
            <Copy size={iconSize} />
          </button>
        )}
        {phase === "error" && session.failed === "deliver" && session.text && paired && (
          <button type="button" className="voice-btn" aria-label="Edit transcript in Pulse" title="Edit in Pulse" onClick={onEdit} {...nodrag}>
            <PencilLine size={iconSize} />
          </button>
        )}
        <button
          type="button"
          className="voice-btn"
          aria-label={capturing || phase === "transcribing" || phase === "delivering" ? "Cancel dictation" : "Dismiss"}
          title={capturing || phase === "transcribing" ? "Cancel (Esc)" : "Dismiss"}
          onClick={onCancel}
          {...nodrag}
        >
          <X size={iconSize} />
        </button>
      </span>
    </div>
  );
}
