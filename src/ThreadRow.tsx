import {
  Activity, Folder, Rocket, Star, Sparkles, Bug, Blocks, BookOpen, CheckCircle2,
  Bot, Box, Braces, CircleAlert, CircleCheck, CircleDashed, CircleDot,
  CircleDotDashed, Clock3, Cloud, Code2, Cpu, FolderCode, GitMerge,
  GitPullRequest, GitPullRequestClosed, Globe, Laptop, Layers, Server,
  ShieldCheck, Terminal, Zap,
} from "lucide-react";
import { cleanText, formatAge, formatElapsed, threadActivity } from "./layout";
import type { ProjectIcon, T3ThreadSummary } from "./types";

const colors: Record<string, string> = {
  gray: "#a1a1aa", red: "#ff8080", orange: "#ffa65b", amber: "#ffc250", yellow: "#f7d657",
  lime: "#b2e84c", green: "#56dc91", emerald: "#39d9a3", teal: "#48d8c8", cyan: "#45d7ed",
  sky: "#5dc5ff", blue: "#60a5fa", indigo: "#9096ff", violet: "#ac8bff", purple: "#c086ff",
  fuchsia: "#eb80ff", pink: "#fa85c0", rose: "#ff8099",
};

const projectIcons: Record<string, typeof Box> = {
  activity: Activity, folder: Folder, rocket: Rocket, star: Star, sparkles: Sparkles,
  bug: Bug, blocks: Blocks, "book-open": BookOpen, "check-circle-2": CheckCircle2,
  box: Box, braces: Braces, "code-xml": Code2, code: Code2, cpu: Cpu, "folder-code": FolderCode,
  globe: Globe, laptop: Laptop, layers: Layers, server: Server, terminal: Terminal, zap: Zap,
};

export function ProjectBadge({ icon, name }: { icon?: ProjectIcon | null; name: string }) {
  const words = name.split(/[^\p{L}\p{N}]+/u).filter(Boolean);
  const initials = words.length > 1 ? words[0][0] + words[1][0] : name.slice(0, 2);
  const color = colors[icon?.color || "violet"] ?? colors.violet;
  const Symbol = icon?.kind === "lucide" && Object.prototype.hasOwnProperty.call(projectIcons, icon.glyph)
    ? projectIcons[icon.glyph] : null;
  const text = icon?.kind === "monogram" || icon?.kind === "emoji" ? icon.glyph : initials.toUpperCase();
  return (
    <span className="project-badge" style={{ color }} aria-hidden="true">
      {Symbol ? <Symbol size={12} /> : <span>{text}</span>}
    </span>
  );
}

// These bundled marks are from T3 Code. A custom provider gets a local glyph,
// never a URL supplied by the server.
const marks: Record<string, string> = {
  codex: "openai_dark", openai: "openai_dark", claudeagent: "claude-ai-icon",
  claude: "claude-ai-icon", antigravity: "antigravity", cursor: "grok-dark",
  grok: "grok-dark", opencode: "opencode-dark",
};

function Provider({ id }: { id: string }) {
  const key = id.toLowerCase().split(/[:/]/)[0];
  return Object.prototype.hasOwnProperty.call(marks, key)
    ? <img className="provider" width="15" height="15" alt={id} src={`/providers/${marks[key]}.svg`} draggable={false} />
    : <Cpu className="provider" size={14} aria-label={id} />;
}

type Props = {
  thread: T3ThreadSummary;
  icon?: ProjectIcon | null;
  environment?: string | null;
  now: number;
  open: (id: string) => void;
};

export function ThreadRow({ thread, icon, environment, now, open }: Props) {
  const activity = threadActivity(thread);
  const active = activity !== "idle";
  const review = thread.needsReview;
  const failed = thread.status === "failed";
  const done = thread.status === "completed";
  const Status = review ? ShieldCheck : thread.waiting ? CircleDotDashed : active ? CircleDashed
    : failed ? CircleAlert : done ? CircleCheck : Clock3;
  const status = review ? "Review" : thread.waiting ? "Waiting" : active ? "Working" : failed ? "Failed" : "";
  const time = active ? formatElapsed(thread.workingSince, now) : formatAge(thread.updatedAt, now);
  const title = cleanText(thread.title);
  const project = thread.projectTitle || "T3";
  const pr = thread.pullRequest;
  const PrIcon = pr?.state === "merged" ? GitMerge : pr?.state === "closed" ? GitPullRequestClosed : GitPullRequest;

  return (
    <button type="button" className={`row ${active ? "live-row" : ""} ${activity}${review ? " review" : ""}`}
      title={`${title} · ${project}`} onClick={() => open(thread.id)}>
      <span className="row-top">
        <ProjectBadge icon={icon} name={project} />
        <span className="project-name">{project}</span>
        <span className={active ? "timer" : failed ? "age failed" : "age"}>
          <Status size={13} aria-hidden="true" />
          {status && <span>{status}</span>}
          <span className="elapsed">{time}</span>
        </span>
      </span>
      <span className="title" dir="auto">{title}</span>
      <span className="row-foot">
        <Cloud size={13} aria-hidden="true" />
        <span className="environment">{environment || "T3 Server"}</span>
        {thread.runningSubagents > 0 && (
          <span className="meta" aria-label={`${thread.runningSubagents} running agents`}>
            <Bot size={14} />{thread.runningSubagents}
          </span>
        )}
        {pr && <span className="meta link" data-state={pr.state} aria-label={`Pull request ${pr.label}`}>
          <PrIcon size={13} />{pr.label}
        </span>}
        {thread.issue && <span className="meta link" aria-label={`Issue ${thread.issue}`}>
          <CircleDot size={13} />{thread.issue}
        </span>}
        {thread.provider && <Provider id={thread.provider} />}
      </span>
    </button>
  );
}
