import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import type {
  HitRect, HudConfig, InitialStatePayload, T3DismissPayload, T3EventPayload,
  ThreadSection, T3SendPromptResponse, T3StatePayload,
  VoiceDevice, VoiceDownloadProgress, VoiceHotkeyPayload, VoiceModelInfo, VoiceTranscribeArgs, VoiceTranscript,
} from "./types";

type Events = {
  "t3:state": T3StatePayload;
  "t3:event": T3EventPayload;
  "t3:dismiss": T3DismissPayload;
  "hud:action": { action: "toggle" | "quick_command" | "open_card" | "collapse" };
  "hud:hover": { inside: boolean };
  "hud:config": HudConfig;
  "voice:hotkey": VoiceHotkeyPayload;
  "voice:stopped": { reason: "max" | "error"; message: string | null };
  "voice:nano-ready": boolean;
  "voice:level": { level: number };
  "voice:download": VoiceDownloadProgress;
};

export function subscribe<K extends keyof Events>(name: K, handler: (data: Events[K]) => void) {
  return listen<Events[K]>(name, ({ payload }) => handler(payload));
}

export const initialState = () => invoke<InitialStatePayload>("get_initial_state");
export const setHitRect = (rect: HitRect | null, expanded: boolean, preserveFocus: boolean, notice: boolean) => invoke<void>("set_hit_rect", { rect, expanded, preserveFocus, notice });
export const startPillDrag = (grab: [number, number]) => invoke<void>("start_pill_drag", { grab, reducedMotion: matchMedia("(prefers-reduced-motion: reduce)").matches });
export const showHudMenu = () => invoke<void>("show_hud_menu");
export const pair = (input: string, serverUrl?: string) => {
  const trimmedServer = serverUrl?.trim();
  return invoke<HudConfig>(
    "t3_pair",
    trimmedServer ? { input, serverUrl: trimmedServer } : { input },
  );
};
export const openThread = (threadId: string) => invoke<void>("open_t3_thread", { threadId });
export type ThreadChoice = {
  id: string;
  title: string;
  projectId: string;
  groupName?: string | null;
  section?: ThreadSection;
  running?: boolean;
};
export const threadChoices = () => invoke<ThreadChoice[]>("t3_thread_choices");
export const sendPrompt = (text: string, threadId: string | null) =>
  invoke<T3SendPromptResponse>("t3_send_prompt", { text, threadId, createNew: !threadId });

// Voice. The microphone, recognizers and clipboard live natively, so the
// webview never asks for media or clipboard permissions.
export const nanoReady = () => invoke<boolean>("voice_nano_ready");
export const voiceModels = () => invoke<VoiceModelInfo[]>("voice_models");
export const voiceDownload = (id: string) => invoke<void>("voice_download", { id });
export const voiceCancelDownload = (id: string) => invoke<void>("voice_cancel_download", { id });
export const voiceMics = () => invoke<{ id: string; name: string }[]>("voice_mics");
/** Background transcription during pauses, for built-in Nano dictation only. */
export type VoiceBeginArgs = { mic: string; mutePlayback?: boolean; background?: { device: VoiceDevice; words: string } };
// A previous recording's cleanup must finish before the next mic opens.
// Recognition stays outside this queue so Escape can interrupt the worker.
let captureQueue = Promise.resolve();
let generation = 0;
function captureCommand<T>(command: () => Promise<T>) {
  const result = captureQueue.then(command);
  captureQueue = result.then(() => {}, () => {});
  return result;
}
export function voiceBegin(args: VoiceBeginArgs) {
  const start = generation;
  return captureCommand(async () => {
    if (start === generation) await invoke<void>("voice_begin", { ...args });
  });
}
export const voiceEnd = () => captureCommand(() => invoke<{ durationMs: number; silent?: boolean }>("voice_end"));
export function voiceCancel() {
  generation++;
  return captureCommand(() => invoke<void>("voice_cancel"));
}
export const voiceTranscribe = (args: VoiceTranscribeArgs) => invoke<VoiceTranscript>("voice_transcribe", { ...args });
export const voiceUnload = () => invoke<void>("voice_unload");
export const voiceDeliver = (text: string, destination: "auto" | "copy" | "paste") =>
  invoke<"copied" | "pasted">("voice_deliver", { text, destination });
export const voiceShortcutReady = () => invoke<boolean>("voice_shortcut_ready");
/** Canonical form: "Ctrl+Alt", "ControlRight", "F8", "Ctrl+Shift+KeyD" or "Off". */
export type VoiceShortcut = { shortcut: string; ready: boolean; platform?: string };
export const voiceGetShortcut = () => invoke<VoiceShortcut | null>("voice_get_shortcut");
export const voiceSetShortcut = (shortcut: string) => invoke<VoiceShortcut | null>("voice_set_shortcut", { shortcut });
/** Pauses the global shortcut while Settings records a new one. */
export const voiceCaptureShortcut = (active: boolean) => invoke<void>("voice_capture_shortcut", { active });
export const quitPulse = () => invoke<void>("quit_pulse");
