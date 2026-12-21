import type { ThreadChoice } from "./bridge";
import type { T3ThreadSummary, ThreadSection } from "./types";

/** A finished run can still be open. Only T3 can mark a thread settled. */
export function threadSection(thread: ThreadChoice | T3ThreadSummary): ThreadSection {
  if (thread.section) return thread.section;
  if ("waiting" in thread && (thread.waiting || thread.needsReview || thread.group)) return "open";
  return thread.running ? "working" : "open";
}
