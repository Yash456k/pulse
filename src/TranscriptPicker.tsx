import { useEffect, useRef, useState } from "react";
import { ArrowUp, Check, ChevronRight, ClipboardCheck, Copy, Plus, Search } from "lucide-react";
import * as hud from "./bridge";
import { ProjectBadge } from "./ThreadRow";
import { threadSection } from "./threadSections";
import type { T3StatePayload } from "./types";
import "./picker.css";

export interface PendingTranscript {
  id: number;
  text: string;
  copied: string | null;
  edited?: boolean;
}

type Section = ReturnType<typeof threadSection>;
type Row = {
  id: string; title: string; projectId: string; groupName?: string | null;
  running: boolean; section: Section;
};

const disclosures = [["working", "Working"], ["settled", "Settled"]] as const;

interface Props {
  item: PendingTranscript;
  t3?: T3StatePayload;
  visible: boolean;
  onEdit: (text: string) => void;
  onCopied: (text: string) => void;
  onInteract?: () => void;
  onClose: (sent: boolean) => void;
}

export function TranscriptPicker({ item, t3, visible, onEdit, onCopied, onInteract, onClose }: Props) {
  const [choices, setChoices] = useState<hud.ThreadChoice[]>([]);
  // undefined means no choice, null is an explicit new-thread selection.
  // The section is kept so a thread that changes state must be chosen again.
  const [target, setTarget] = useState<Pick<Row, "id" | "section"> | null>();
  const [expanded, setExpanded] = useState({ working: true, settled: false });
  const [notice, setNotice] = useState("");
  const [query, setQuery] = useState("");
  const [error, setError] = useState("");
  const [pending, setPending] = useState<"send" | "copy" | null>(null);
  const copied = item.copied;
  const request = useRef(false);
  const list = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!visible || !t3?.connected) return;
    let active = true;
    void hud.threadChoices().then(rows => {
      if (active && Array.isArray(rows)) setChoices(rows);
    }).catch(() => { /* Keep the live destinations when the full index is unavailable. */ });
    return () => { active = false; };
  }, [visible, t3?.connected, t3?.baseUrl, t3?.threads]);

  const live = t3?.threads ?? [];
  const ids = new Set(live.map(t => t.id));
  const all: Row[] = [
    ...live.map(t => ({
      id: t.id, title: t.title, projectId: t.projectId, groupName: t.group?.name,
      running: t.running, section: threadSection(t),
    })),
    ...choices.filter(t => !ids.has(t.id)).map(t => ({ ...t, running: !!t.running, section: threadSection(t) })),
  ];
  const projects = new Map(t3?.projects.map(p => [p.id, p]));
  const needle = query.trim().toLowerCase();
  const matches = needle ? all.filter(t =>
    [t.title, t.groupName, projects.get(t.projectId)?.title].some(s => s?.toLowerCase().includes(needle))) : all;
  const chosen = target ? all.find(t => t.id === target.id) : undefined;
  const moved = !!target && chosen?.section !== target.section;
  if (moved && t3?.connected && !pending) {
    setTarget(undefined);
    setNotice(!chosen ? "Thread unavailable" : `Moved to ${chosen.section === "open" ? "open threads"
      : chosen.section === "working" ? "Working" : "Settled"}`);
  }
  const valid = target === null || (!!chosen && !moved);
  const canSend = !!t3?.connected && valid && !!item.text.trim();
  const isCopied = copied === item.text;
  const queued = !!chosen?.running;

  function choose(next: typeof target) {
    onInteract?.();
    setTarget(next);
    setNotice("");
    setError("");
  }

  function toggle(section: "working" | "settled", container: HTMLElement | null) {
    onInteract?.();
    const opening = !expanded[section];
    setExpanded(previous => ({ ...previous, [section]: opening }));
    // A hidden row must never remain the destination.
    if (!opening && target?.section === section) choose(undefined);
    if (opening) requestAnimationFrame(() => {
      const box = list.current;
      if (!box || !container) return;
      // Reveal the new rows, keeping their heading in view when they do not all fit.
      const top = container.offsetTop;
      box.scrollTop = Math.max(box.scrollTop, Math.min(top, top + container.offsetHeight - box.clientHeight));
    });
  }

  function choice(t: Row) {
    const project = projects.get(t.projectId);
    const context = [project?.title, t.groupName].filter(Boolean).join(" · ");
    const selected = target?.id === t.id;
    return <button type="button" className="thread-choice" key={t.id} aria-pressed={selected} disabled={!!pending}
      onClick={() => choose({ id: t.id, section: t.section })} title={[t.title, context].filter(Boolean).join(" · ")}>
      <ProjectBadge icon={project?.icon} name={project?.title || "T3"} />
      <span>{t.title}{context && <small>{context}</small>}</span>
      {selected && <Check size={14} aria-hidden="true" />}
    </button>;
  }

  async function deliver(action: "copy" | "send") {
    if (request.current || !item.text.trim() || (action === "send" && !canSend)) return;
    request.current = true;
    setPending(action);
    setError("");
    try {
      if (action === "copy") {
        await hud.voiceDeliver(item.text, "copy");
        onCopied(item.text);
      } else if (target !== undefined) {
        const response = await hud.sendPrompt(item.text.trim(), target?.id ?? null);
        if (!response.ok) throw response.error || "T3 did not confirm delivery.";
        onClose(true);
      }
    } catch (e) {
      setError(String(e).replace(/^Error:\s*/, ""));
    } finally {
      request.current = false;
      setPending(null);
    }
  }

  return (
    <section className="content-wrap transcript-picker" aria-label="Send dictation">
      <div className="transcript-box">
        <textarea aria-label="Transcript" data-dictation-target value={item.text} readOnly={!!pending}
          onChange={event => { onInteract?.(); onEdit(event.target.value); }} />
        <button type="button" aria-label="Copy transcript" disabled={!!pending || !item.text.trim()}
          onClick={() => void deliver("copy")} title="Copy transcript">
          {isCopied ? <ClipboardCheck size={14} /> : <Copy size={14} />}
          {isCopied ? "Copied" : "Copy"}
        </button>
      </div>
      <div className="thread-tools">
        <label className="thread-filter"><Search size={14} aria-hidden="true" />
          <input aria-label="Find a thread" placeholder="Find a thread…" value={query} disabled={!!pending}
            onChange={e => { onInteract?.(); setQuery(e.target.value); choose(undefined); }} />
        </label>
        <button type="button" className="new-thread" aria-label="New thread" aria-description="Full access"
          aria-pressed={target === null} disabled={!!pending} title="Start a new thread with full access"
          onClick={() => choose(null)}>
          {target === null ? <Check size={14} aria-hidden="true" /> : <Plus size={14} aria-hidden="true" />}
          <span>New thread<small>Full access</small></span>
        </button>
      </div>
      <div className="thread-choices" role="group" aria-label="Choose a thread" ref={list}>
        {matches.filter(t => t.section === "open").map(choice)}
        {disclosures.map(([section, label]) => {
          const rows = matches.filter(t => t.section === section);
          if (!rows.length) return null;
          // Search reveals every match without changing the saved disclosure state.
          const shown = !!needle || expanded[section];
          return <div className="choice-section" key={section}>
            <button type="button" className="section-toggle" aria-label={label} aria-expanded={shown}
              aria-description={`${rows.length} ${rows.length === 1 ? "thread" : "threads"}`}
              disabled={!!pending || !!needle}
              onClick={event => toggle(section, event.currentTarget.parentElement)}>
              <ChevronRight size={13} aria-hidden="true" />
              <span>{label}</span><span className="section-count">{rows.length}</span>
            </button>
            {shown && rows.map(choice)}
          </div>;
        })}
        {!matches.length && <p>{needle ? "No matching threads" : "No threads yet"}</p>}
      </div>
      {error || !t3?.connected || copied === null ? (
        <p role="alert">{error || (!t3?.connected ? "T3 is offline. Your draft is here." : "Clipboard unavailable. Try Copy again.")}</p>
      ) : null}
      <div className="picker-actions">
        <button type="button" disabled={!!pending} onClick={() => onClose(false)}>Done</button>
        <small aria-live="polite">{notice}</small>
        <button type="button" className="picker-send" title={queued ? "Queue after the current run" : "Send message"} disabled={!canSend || !!pending}
          onClick={() => void deliver("send")}>
          {pending === "send" ? "Sending…" : queued ? "Queue" : "Send"} <ArrowUp size={14} />
        </button>
      </div>
    </section>
  );
}
