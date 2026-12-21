import { useSyncExternalStore } from "react";
import * as hud from "./bridge";
import type { VoiceDownloadProgress, VoiceModelInfo } from "./types";

// Tiny external stores keep fast native events (mic level, download bytes)
// out of the main HUD render path.
function createStore<T>(initial: T) {
  let value = initial;
  const subs = new Set<() => void>();
  return {
    get: () => value,
    set(next: T) {
      if (Object.is(next, value)) return;
      value = next;
      for (const fn of subs) fn();
    },
    subscribe(fn: () => void) {
      subs.add(fn);
      return () => {
        subs.delete(fn);
      };
    },
  };
}

const readyStore = createStore(false);
export function useNanoReady() {
  return useSyncExternalStore(readyStore.subscribe, readyStore.get);
}

export const levelStore = createStore(0);
export const downloadStore = createStore<Record<string, VoiceDownloadProgress>>({});
export const modelStore = createStore<{ models: VoiceModelInfo[] | null; error: string }>({ models: null, error: "" });

export function useLevel(): number {
  return useSyncExternalStore(levelStore.subscribe, levelStore.get);
}

export function useDownloads(): Record<string, VoiceDownloadProgress> {
  return useSyncExternalStore(downloadStore.subscribe, downloadStore.get);
}

export function useModels() {
  return useSyncExternalStore(modelStore.subscribe, modelStore.get);
}

let modelsInFlight: Promise<VoiceModelInfo[] | null> | null = null;

/** Lists models without downloading or loading anything. */
export function refreshModels(): Promise<VoiceModelInfo[] | null> {
  if (modelsInFlight) return modelsInFlight;
  modelsInFlight = hud
    .voiceModels()
    .then((models) => {
      const list = Array.isArray(models) ? models : [];
      modelStore.set({ models: list, error: "" });
      return list;
    })
    .catch((e) => {
      modelStore.set({ models: modelStore.get().models, error: String(e) });
      return modelStore.get().models;
    })
    .finally(() => {
      modelsInFlight = null;
    });
  return modelsInFlight;
}

export function clearDownload(id: string) {
  const next = { ...downloadStore.get() };
  delete next[id];
  downloadStore.set(next);
}

/** Starts native event listeners once. Returns a disposer. */
export function startVoiceListeners(): () => void {
  let rafId = 0;
  let pending = 0;
  let alive = true;
  let received = false;
  const readiness = hud.subscribe("voice:nano-ready", ready => {
    if (!alive) return;
    received = true;
    readyStore.set(ready);
  });
  void readiness.then(() => hud.nanoReady()).then(ready => {
    if (alive && !received) readyStore.set(!!ready);
  }).catch(() => {});
  const stops = [
    readiness,
    hud.subscribe("voice:level", ({ level }) => {
      pending = Math.max(0, Math.min(1, Number(level) || 0));
      if (rafId) return;
      rafId = requestAnimationFrame(() => {
        rafId = 0;
        levelStore.set(pending);
      });
    }),
    hud.subscribe("voice:download", (progress) => {
      if (!progress?.id) return;
      downloadStore.set({ ...downloadStore.get(), [progress.id]: progress });
    }),
  ];
  return () => {
    alive = false;
    if (rafId) cancelAnimationFrame(rafId);
    for (const stop of stops) void stop.then((fn) => fn()).catch(() => {});
  };
}

export const downloadErrorStore = createStore<Record<string, string>>({});

export function useDownloadErrors(): Record<string, string> {
  return useSyncExternalStore(downloadErrorStore.subscribe, downloadErrorStore.get);
}

/** Downloads only on an explicit Settings click. Progress survives closing Settings. */
export function startDownload(id: string) {
  if (downloadStore.get()[id]) return;
  const errors = { ...downloadErrorStore.get() };
  delete errors[id];
  downloadErrorStore.set(errors);
  downloadStore.set({ ...downloadStore.get(), [id]: { id, received: 0, total: 0 } });
  void hud
    .voiceDownload(id)
    .catch((e) => {
      const text = String(e ?? "").replace(/^Error:\s*/, "");
      if (!/cancel/i.test(text)) downloadErrorStore.set({ ...downloadErrorStore.get(), [id]: text || "Download failed" });
    })
    .finally(() => {
      clearDownload(id);
      void refreshModels();
    });
}

export function cancelDownload(id: string) {
  void hud.voiceCancelDownload(id).catch(() => {});
}
