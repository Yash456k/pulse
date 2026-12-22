export type Edge = "top" | "bottom" | "left" | "right";

export interface HudConfig {
  t3BaseUrl: string;
  pinnedThreadId: string | null;
  edge: Edge;
  windowPos: { x: number; y: number } | null;
  paired: boolean;
}

export interface HitRect {
  x: number;
  y: number;
  width: number;
  height: number;
}

export type ThreadSection = "open" | "working" | "settled";

export interface T3ThreadSummary {
  attentionKey?: string;
  section?: ThreadSection;
  id: string;
  group?: { id: string; name: string; icon: ProjectIcon | null } | null;
  projectId: string;
  projectTitle: string | null;
  provider: string | null;
  runningSubagents: number;
  pullRequest: { label: string; state: string | null } | null;
  issue: string | null;
  title: string;
  status: string;
  waiting: boolean;
  running: boolean;
  pendingRequestKind: string | null;
  needsReview: boolean;
  lastError: string | null;
  latestMessage: string | null;
  latestMessageRole: string | null;
  updatedAt: string | null;
  workingSince: string | null;
  pinned: boolean;
}

export interface ProjectIcon {
  kind: "monogram" | "emoji" | "lucide";
  glyph: string;
  color: string | null;
}

export interface T3StatePayload {
  environmentLabel: string | null;
  paired: boolean;
  connected: boolean;
  baseUrl: string;
  pinnedThreadId: string | null;
  threads: T3ThreadSummary[];
  projects: { id: string; title: string; icon: ProjectIcon | null }[];
  error: string | null;
}

export type NoticeKind = "completed" | "review" | "waiting" | "failed";

export interface T3EventPayload {
  attentionKey?: string;
  kind: NoticeKind | "started";
  threadId: string;
  title: string;
  detail: string;
  tone: string;
}

export interface T3DismissPayload {
  threadId: string;
  kinds?: NoticeKind[];
  reason: string;
}

export interface InitialStatePayload {
  config: HudConfig;
  t3: T3StatePayload;
}

export interface T3SendPromptResponse {
  ok: boolean;
  threadId: string | null;
  error: string | null;
}

// ------------------------------------------------------------------ voice

export type BuiltinVoiceModelId = "parakeet" | "cohere" | "nano" | "qwen";
export type VoiceModelId = BuiltinVoiceModelId | "custom" | "gguf";
export type VoiceDevice = "auto" | "cpu" | "gpu";
export type VoiceDestination = "auto" | "copy" | "paste" | "draft" | "thread";

export interface VoiceModelInfo {
  id: string;
  name: string;
  bytes: number;
  installed: boolean;
}

export interface VoiceTranscribeArgs {
  model: string;
  endpoint: string;
  customModel: string;
  modelPath: string;
  words: string;
  device: VoiceDevice;
}

export interface VoiceTranscript {
  text: string;
  elapsedMs: number;
  backend: string;
}

export interface VoiceHotkeyPayload {
  action: "press" | "release" | "cancel";
}

export interface VoiceDownloadProgress {
  id: string;
  received: number;
  total: number;
}
