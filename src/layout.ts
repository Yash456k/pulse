import { MAX_NOTICES, NOTICE_ROW_HEIGHT } from "./notices";
import type { Edge, HitRect, T3StatePayload, T3ThreadSummary } from "./types";

export type View = "notch" | "peek" | "notice" | "voice" | "card";
export type Activity = "idle" | "live" | "wait";

export interface ViewportSize {
  width: number;
  height: number;
}

export interface SkinBounds {
  outerClip: string;
  innerClip: string;
}

export interface HudLayout {
  handle: HitRect;
  notch: HitRect;
  peek: HitRect;
  notice: HitRect;
  voice: HitRect;
  card: HitRect;
}

export function isVerticalEdge(edge: Edge): boolean {
  return edge === "left" || edge === "right";
}

// The pointer target reaches the work-area boundary. Both compact shapes
// share its center so growth never moves the pill out from under the pointer.
export function computeHudLayout(
  viewport: ViewportSize,
  edge: Edge,
  paired: boolean,
  noticeCount = 1,
  cardHeight?: number,
): HudLayout {
  const vertical = isVerticalEdge(edge);
  const vw = Math.max(1, Math.round(viewport.width));
  const vh = Math.max(1, Math.round(viewport.height));

  function dock(w: number, h: number, inset: number): HitRect {
    const width = Math.min(w, Math.max(1, vw - 2 * inset));
    const height = Math.min(h, Math.max(1, vh - 2 * inset));
    return {
      x: edge === "left" ? inset : edge === "right" ? vw - width - inset : (vw - width) / 2,
      y: edge === "top" ? inset : edge === "bottom" ? vh - height - inset : (vh - height) / 2,
      width, height,
    };
  }

  const handle = vertical ? dock(40, 100, 0) : dock(100, 40, 0);
  function pill(length: number, thickness: number): HitRect {
    const width = Math.min(handle.width, vertical ? thickness : length);
    const height = Math.min(handle.height, vertical ? length : thickness);
    return {
      x: handle.x + (handle.width - width) / 2,
      y: handle.y + (handle.height - height) / 2,
      width, height,
    };
  }

  const rows = Math.max(1, Math.min(MAX_NOTICES, noticeCount));

  return {
    handle,
    notch: pill(82, 28),
    peek: pill(94, 34),
    notice: dock(278, rows * NOTICE_ROW_HEIGHT, 4),
    voice: pill(82, 28),
    card: dock(308, cardHeight ?? (paired ? 362 : 142), 4),
  };
}

export function skinBoundsForView(
  layout: HudLayout,
  viewport: ViewportSize,
  view: View,
  noticeCount = 1,
): SkinBounds {
  const rect = layout[view];
  const maxRadius = view === "card" || (view === "notice" && noticeCount > 1) ? 22 : Infinity;
  const radius = Math.min(maxRadius, rect.width / 2, rect.height / 2);
  const bottom = viewport.height - rect.y - rect.height;
  const right = viewport.width - rect.x - rect.width;
  function inset(px: number) {
    return `inset(${rect.y + px}px ${right + px}px ${bottom + px}px ${rect.x + px}px round ${radius - px}px)`;
  }
  return { outerClip: inset(0), innerClip: inset(1) };
}

export function sameHitRect(a: HitRect | null, b: HitRect | null): boolean {
  if (a === b) return true;
  if (!a || !b) return false;
  return a.x === b.x && a.y === b.y && a.width === b.width && a.height === b.height;
}

export function cleanText(text: string): string {
  return text.replace(/[\u2013\u2014]|\s+-+\s+/g, " ").replace(/\s+/g, " ").trim();
}

export function threadActivity(thread: T3ThreadSummary): Activity {
  return thread.waiting ? "wait" : thread.running ? "live" : "idle";
}

export function formatElapsed(startIso: string | null, nowMs: number): string {
  const startedAtMs = Date.parse(startIso ?? "");
  if (!Number.isFinite(startedAtMs)) return "0s";
  const totalSeconds = Math.max(0, Math.floor((nowMs - startedAtMs) / 1000));
  if (totalSeconds < 60) return `${totalSeconds}s`;
  const hours = Math.floor(totalSeconds / 3600);
  const minutes = Math.floor((totalSeconds % 3600) / 60);
  const seconds = totalSeconds % 60;
  if (hours === 0) return `${minutes}m ${seconds}s`;
  return `${hours}:${String(minutes).padStart(2, "0")}:${String(seconds).padStart(2, "0")}`;
}

export function formatAge(timestamp: string | null, nowMs: number): string {
  const minutes = Math.floor((nowMs - Date.parse(timestamp ?? "")) / 60000);
  if (!Number.isFinite(minutes)) return "";
  if (minutes < 1) return "now";
  if (minutes < 60) return `${minutes}m`;
  if (minutes < 1440) return `${Math.floor(minutes / 60)}h`;
  return `${Math.floor(minutes / 1440)}d`;
}

export function deriveActivity(
  t3: T3StatePayload | undefined,
  liveThreads: T3ThreadSummary[],
): Activity {
  if (t3?.connected && liveThreads.some((t) => t.waiting)) return "wait";
  if (t3?.connected && liveThreads.some((t) => t.running)) return "live";
  return "idle";
}
