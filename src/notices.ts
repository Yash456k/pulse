import type { NoticeKind, T3EventPayload } from "./types";

export const NOTICE_MS = 3000;
export const MAX_NOTICES = 4;
export const NOTICE_ROW_HEIGHT = 60;

export interface NoticeItem {
  id: number;
  threadId: string;
  kind: NoticeKind;
  title: string;
  /** Lifetime in ms. Infinity means it stays until clicked or dismissed. */
  durationMs: number;
  persistent: boolean;
  expiresAt: number;
}

export function isNoticeKind(kind: unknown): kind is NoticeKind {
  return kind === "completed" || kind === "review" || kind === "waiting" || kind === "failed";
}

export function enqueueNotice(
  current: readonly NoticeItem[],
  event: Pick<T3EventPayload, "kind" | "threadId" | "title"> & { durationMs?: number },
  nowMs: number,
  sequenceId: number,
  maxVisible = MAX_NOTICES,
): NoticeItem[] | null {
  const threadId = event.threadId?.trim();
  if (!threadId || !isNoticeKind(event.kind)) return null;
  const title = event.title?.trim() || "T3 Code";
  const durationMs = event.durationMs === Infinity
    ? Infinity
    : Number.isFinite(event.durationMs) && (event.durationMs as number) > 0 ? (event.durationMs as number) : NOTICE_MS;
  const persistent = durationMs === Infinity;
  const nextItem: NoticeItem = {
    id: sequenceId,
    threadId,
    kind: event.kind,
    title,
    durationMs,
    persistent,
    expiresAt: persistent ? Infinity : nowMs + durationMs,
  };

  // Prune already-expired entries before inserting so stale rows never consume a slot.
  const live = current.filter((item) => item.expiresAt > nowMs);
  const existingIndex = live.findIndex((item) => item.threadId === threadId);
  if (existingIndex >= 0) {
    const updated = live.slice();
    updated[existingIndex] = nextItem;
    return updated;
  }

  const next = [nextItem, ...live];
  // Prefer dropping a timed row, but a full stack of pinned entries
  // must never swallow the new event. Preserve each thread’s most recent alert.
  if (next.length > maxVisible) {
    const old = next.slice(1);
    const timed = old.filter(item => !item.persistent);
    const victim = (timed.length ? timed : old).reduce((a,b) => a.id < b.id ? a : b);
    next.splice(next.indexOf(victim),1);
  }
  return next;
}

export function pruneExpiredNotices(
  current: readonly NoticeItem[],
  nowMs: number,
): NoticeItem[] {
  return current.filter((item) => item.expiresAt > nowMs);
}

/** Earliest finite expiry, or null when nothing is timed (empty or all persistent). */
export function nextNoticeExpiry(current: readonly NoticeItem[]): number | null {
  let earliest: number | null = null;
  for (const item of current) {
    if (!Number.isFinite(item.expiresAt)) continue;
    if (earliest === null || item.expiresAt < earliest) earliest = item.expiresAt;
  }
  return earliest;
}

export function dismissNotice(current: readonly NoticeItem[], threadId: string): NoticeItem[] {
  return current.filter((item) => item.threadId !== threadId);
}

export function dismissMatchingNotices(
  current: readonly NoticeItem[],
  threadId: string,
  kinds?: readonly NoticeKind[],
): NoticeItem[] {
  return current.filter((item) => {
    if (item.threadId !== threadId) return true;
    if (!kinds || kinds.length === 0) return false;
    return !kinds.includes(item.kind);
  });
}

export function clearTimedNotices(current: readonly NoticeItem[]): NoticeItem[] {
  return current.filter((item) => item.persistent);
}
