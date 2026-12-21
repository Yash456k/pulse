import { useState } from "react";
import { ChevronRight, Layers } from "lucide-react";
import { ThreadRow, ProjectBadge } from "./ThreadRow";
import type { T3StatePayload, T3ThreadSummary } from "./types";
import { threadSection } from "./threadSections";
import "./groups.css";

type Props = {
  threads: T3ThreadSummary[];
  t3?: T3StatePayload;
  now: number;
  open: (id: string) => void;
};

export function ThreadList(props: Props) {
  const [expanded, setExpanded] = useState({ working: true, settled: false });
  const sections: Record<"open" | "working" | "settled", T3ThreadSummary[]> = {
    open: [], working: [], settled: [],
  };
  for (const thread of props.threads) sections[threadSection(thread)].push(thread);

  return <>
    <GroupedRows {...props} threads={sections.open} />
    {(["working", "settled"] as const).map(section => {
      const rows = sections[section];
      if (!rows.length) return null;
      const label = section === "working" ? "Working" : "Settled";
      return (
        <div className="thread-shelf" key={section}>
          <button type="button" className="section-toggle" aria-label={label}
            aria-expanded={expanded[section]} onClick={() => setExpanded(prev => ({ ...prev, [section]: !prev[section] }))}>
            <ChevronRight size={13} aria-hidden="true" />
            <span>{label}</span><span className="section-count">{rows.length}</span>
          </button>
          {expanded[section] && <GroupedRows {...props} threads={rows} />}
        </div>
      );
    })}
  </>;
}

// Place a group where its highest-priority member would have appeared.
// Only the disclosure is local. Membership, name and icon follow T3.
function GroupedRows({ threads, now, open, t3 }: Props) {
  const [folded, setFolded] = useState<Set<string>>(() => new Set());
  const blocks = new Map<string, T3ThreadSummary[]>();
  for (const thread of threads) {
    const key = thread.group ? "group:" + thread.group.id : "thread:" + thread.id;
    const members = blocks.get(key);
    if (members) members.push(thread);
    else blocks.set(key, [thread]);
  }
  function row(thread: T3ThreadSummary) {
    return <ThreadRow key={thread.id} thread={thread} now={now} open={open}
      icon={t3?.projects?.find(project => project.id === thread.projectId)?.icon}
      environment={t3?.environmentLabel} />;
  }
  return Array.from(blocks, ([key, members]) => {
    const group = members[0].group;
    if (!group) return row(members[0]);
    const expanded = !folded.has(group.id);
    return (
      <div className="thread-group" key={key}>
        <button type="button" className="group-heading" title={group.name}
          aria-expanded={expanded} aria-label={group.name}
          onClick={() => setFolded(previous => {
            const next = new Set(previous);
            if (next.has(group.id)) next.delete(group.id);
            else next.add(group.id);
            return next;
          })}>
          <ChevronRight className="disclosure" size={13} aria-hidden="true" />
          {group.icon ? <ProjectBadge icon={group.icon} name={group.name} /> : <Layers size={14} color="var(--blue)" />}
          <span className="group-name">{group.name}</span>
          <span className="group-count">{members.length}</span>
        </button>
        {expanded && <div className="group-children">{members.map(row)}</div>}
      </div>
    );
  });
}
