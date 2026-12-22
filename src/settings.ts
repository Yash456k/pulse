import { NOTICE_MS } from "./notices.ts";
import type {
  BuiltinVoiceModelId, NoticeKind, VoiceDestination, VoiceDevice, VoiceModelId, VoiceModelInfo,
  VoiceTranscribeArgs,
} from "./types";
import type { VoiceBeginArgs } from "./bridge";

export const SETTINGS_KEY = "pulse.settings";
export const LEGACY_SETTINGS_KEY = "t3pulse.settings";
export const SETTINGS_VERSION = 1;
export const MAX_RECORD_MS = 90_000;
export const AUTO_FINISH_MS = 89_000;

export const BUILTIN_MODELS: readonly { id: BuiltinVoiceModelId; name: string }[] = [
  { id: "parakeet", name: "Parakeet" },
  { id: "cohere", name: "Cohere" },
  { id: "nano", name: "Nano" },
  { id: "qwen", name: "Qwen" },
];
const MODEL_IDS: readonly VoiceModelId[] = ["parakeet", "cohere", "nano", "qwen", "custom", "gguf"];
const DEVICES: readonly VoiceDevice[] = ["auto", "cpu", "gpu"];
const DESTINATIONS: readonly VoiceDestination[] = ["auto", "copy", "paste", "draft", "thread"];

// "Off", a timed duration in milliseconds, or "stay" until clicked or dismissed.
export type AlertMode = "off" | "stay" | number;
export const ALERT_DURATIONS = [3000, 6000, 12000] as const;
export const ALERT_KINDS: readonly NoticeKind[] = ["completed", "review", "waiting", "failed"];

export type PillClickAction = "open" | "dictate";
const PILL_CLICK_ACTIONS: readonly PillClickAction[] = ["open", "dictate"];

export interface VoiceSettings {
  mode: "hold" | "toggle";
  pillClick: PillClickAction;
  mic: string;
  model: VoiceModelId;
  endpoint: string;
  customModel: string;
  modelPath: string;
  words: string;
  device: VoiceDevice;
  mutePlayback: boolean;
  removeFillers: boolean;
  /** Built-in Nano only: process overlapping windows while recording continues. */
  nanoBackground: boolean;
  destination: VoiceDestination;
}

export interface PulseSettings {
  version: typeof SETTINGS_VERSION;
  shortcutVersion: 1;
  voice: VoiceSettings;
  alerts: Record<NoticeKind, AlertMode>;
}

export function defaultSettings(): PulseSettings {
  return {
    version: SETTINGS_VERSION,
    shortcutVersion: 1,
    voice: {
      mode: "toggle",
      pillClick: "open",
      mic: "default",
      model: "parakeet",
      endpoint: "",
      customModel: "",
      modelPath: "",
      words: "T3 Code, Pulse",
      device: "auto",
      mutePlayback: true,
      removeFillers: true,
      nanoBackground: true,
      destination: "auto",
    },
    alerts: { completed: NOTICE_MS, review: NOTICE_MS, waiting: NOTICE_MS, failed: NOTICE_MS },
  };
}

function pick<T>(value: unknown, allowed: readonly T[], fallback: T): T {
  return allowed.includes(value as T) ? (value as T) : fallback;
}

function str(value: unknown, fallback: string, max = 4000): string {
  return typeof value === "string" ? value.slice(0, max) : fallback;
}

function alertMode(value: unknown, fallback: AlertMode): AlertMode {
  if (value === "off" || value === "stay") return value;
  if (typeof value === "number" && (ALERT_DURATIONS as readonly number[]).includes(value)) return value;
  return fallback;
}

// Unknown or damaged values fall back field by field, so one bad key never
// resets the rest of a person's choices.
export function parseSettings(raw: string | null): PulseSettings {
  const base = defaultSettings();
  if (!raw) return base;
  let data: unknown;
  try {
    data = JSON.parse(raw);
  } catch {
    return base;
  }
  if (!data || typeof data !== "object") return base;
  const obj = data as { version?: unknown; shortcutVersion?: unknown; voice?: Record<string, unknown>; alerts?: Record<string, unknown> };
  if (obj.version !== SETTINGS_VERSION) return base;
  const v = obj.voice && typeof obj.voice === "object" ? obj.voice : {};
  const a = obj.alerts && typeof obj.alerts === "object" ? obj.alerts : {};
  return {
    version: SETTINGS_VERSION,
    shortcutVersion: 1,
    voice: {
      mode: obj.shortcutVersion === 1 && v.mode === "hold" ? "hold" : "toggle",
      pillClick: pick(v.pillClick, PILL_CLICK_ACTIONS, base.voice.pillClick),
      mic: str(v.mic, "default", 100),
      model: pick(v.model, MODEL_IDS, base.voice.model),
      endpoint: str(v.endpoint, "", 600),
      customModel: str(v.customModel, "", 200),
      modelPath: str(v.modelPath, "", 600),
      words: str(v.words, ""),
      device: pick(v.device, DEVICES, base.voice.device),
      mutePlayback: v.mutePlayback !== false,
      removeFillers: v.removeFillers !== false,
      nanoBackground: v.nanoBackground !== false,
      // Upgrade the old clipboard-only default once. Keep explicit routes after that.
      destination: v.removeFillers === undefined && (v.destination === "copy" || v.destination === "paste")
        ? "auto" : pick(v.destination, DESTINATIONS, base.voice.destination),
    },
    alerts: {
      completed: alertMode(a.completed, base.alerts.completed),
      review: alertMode(a.review, base.alerts.review),
      waiting: alertMode(a.waiting, base.alerts.waiting),
      failed: alertMode(a.failed, base.alerts.failed),
    },
  };
}

export function hasStoredSettings(): boolean {
  try {
    return (
      window.localStorage.getItem(SETTINGS_KEY) !== null ||
      window.localStorage.getItem(LEGACY_SETTINGS_KEY) !== null
    );
  } catch {
    return false;
  }
}

export function loadSettings(): PulseSettings {
  try {
    const raw = window.localStorage.getItem(SETTINGS_KEY);
    if (raw !== null) return parseSettings(raw);
    const legacy = window.localStorage.getItem(LEGACY_SETTINGS_KEY);
    if (legacy !== null) {
      const migrated = parseSettings(legacy);
      try {
        window.localStorage.setItem(SETTINGS_KEY, JSON.stringify(migrated));
        window.localStorage.removeItem(LEGACY_SETTINGS_KEY);
      } catch {
        // Storage write can fail; migrated settings still apply for this session.
      }
      return migrated;
    }
    return defaultSettings();
  } catch {
    return defaultSettings();
  }
}

export function saveSettings(settings: PulseSettings): void {
  try {
    window.localStorage.setItem(SETTINGS_KEY, JSON.stringify(settings));
  } catch {
    // Storage can be unavailable. The choice still applies for this session.
  }
}

/** Notice lifetime in ms, Infinity for alerts that stay, or null when off. */
export function alertDuration(mode: AlertMode): number | null {
  if (mode === "off") return null;
  if (mode === "stay") return Infinity;
  return mode;
}

/** Names and coding terms, one per comma or line, deduplicated. */
export function normalizeWords(words: string): string {
  const seen = new Set<string>();
  const out: string[] = [];
  for (const part of words.split(/[,\n\r]+/)) {
    const term = part.trim().replace(/\s+/g, " ");
    const key = term.toLowerCase();
    if (!term || seen.has(key)) continue;
    seen.add(key);
    out.push(term);
  }
  return out.join(", ");
}

export function isLoopbackUrl(value: string): boolean {
  let url: URL;
  try {
    url = new URL(value.trim());
  } catch {
    return false;
  }
  if (url.username || url.password) return false;
  if (url.protocol !== "http:" && url.protocol !== "https:") return false;
  const host = url.hostname.toLowerCase();
  return host === "localhost" || host === "[::1]" || host === "::1" || /^127(\.\d{1,3}){3}$/.test(host);
}

export function isAbsoluteGgufPath(value: string): boolean {
  const path = value.trim().replace(/^"(.+)"$/, "$1");
  if (path.startsWith("//") || path.startsWith("\\\\")) return false;
  const absolute = /^[a-zA-Z]:[\\/]/.test(path) || /^\\\\[^\\]+\\/.test(path) || path.startsWith("/");
  return absolute && /\.gguf$/i.test(path);
}

export function builtinName(id: string, models?: readonly VoiceModelInfo[]): string {
  return models?.find((m) => m.id === id)?.name || BUILTIN_MODELS.find((m) => m.id === id)?.name || id;
}

export function modelLabel(id: string, models?: readonly VoiceModelInfo[]): string {
  if (id === "custom") return "Local endpoint";
  if (id === "gguf") return "Local GGUF";
  return builtinName(id, models);
}

/** A short reason the model cannot run yet, or null when it is ready. */
export function modelProblem(
  voice: VoiceSettings,
  models: readonly VoiceModelInfo[] | null,
  modelId: string = voice.model,
): string | null {
  if (modelId === "custom") {
    if (!voice.endpoint.trim()) return "Add your local endpoint URL in Settings";
    if (!isLoopbackUrl(voice.endpoint)) return "Endpoint must be on this PC (127.0.0.1 or localhost)";
    return null;
  }
  if (modelId === "gguf") {
    if (!voice.modelPath.trim()) return "Add a GGUF file path in Settings";
    if (!isAbsoluteGgufPath(voice.modelPath)) return "Use the full path to a .gguf file";
    return null;
  }
  if (!models) return "Voice models are unavailable";
  const info = models.find((m) => m.id === modelId);
  if (!models.some((m) => m.installed)) return "No voice model installed. Download one in Settings";
  if (!info?.installed) return `${builtinName(modelId, models)} is not downloaded`;
  return null;
}

export function transcribeArgs(voice: VoiceSettings, modelId: string = voice.model): VoiceTranscribeArgs {
  return {
    model: modelId,
    endpoint: modelId === "custom" ? voice.endpoint.trim() : "",
    customModel: modelId === "custom" ? voice.customModel.trim() : "",
    modelPath: modelId === "gguf" ? voice.modelPath.trim() : "",
    words: normalizeWords(voice.words),
    device: voice.device,
  };
}

/**
 * voice_begin arguments for real dictation. Only built-in Nano with the option on
 * asks the native side to transcribe while recording; every other model, and the
 * Settings model test, records one full clip as before.
 */
export function microphoneArgs(voice: VoiceSettings): VoiceBeginArgs {
  return voice.mutePlayback ? { mic: voice.mic } : { mic: voice.mic, mutePlayback: false };
}

export function dictationBeginArgs(voice: VoiceSettings): VoiceBeginArgs {
  if (voice.model !== "nano" || !voice.nanoBackground) return microphoneArgs(voice);
  return { ...microphoneArgs(voice), background: { device: voice.device, words: normalizeWords(voice.words) } };
}

export function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return "";
  if (bytes >= 1e9) return `${(bytes / 1e9).toFixed(1)} GB`;
  return `${Math.max(1, Math.round(bytes / 1e6))} MB`;
}

export function formatClock(ms: number): string {
  const total = Math.max(0, Math.floor(ms / 1000));
  return `${Math.floor(total / 60)}:${String(total % 60).padStart(2, "0")}`;
}
