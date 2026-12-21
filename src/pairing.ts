export function isPairingLink(input: string): boolean {
  const trimmed = input.trim();
  return trimmed.includes("://") || trimmed.includes("#") || trimmed.includes("?");
}

export function serverDisplayHost(url: string): string {
  const trimmed = url.trim();
  if (!trimmed) return "";
  try {
    const parsed = new URL(trimmed.includes("://") ? trimmed : `https://${trimmed}`);
    return parsed.host || trimmed;
  } catch {
    return trimmed;
  }
}

export type PairSubmit =
  | { ok: true; input: string; serverUrl?: string }
  | { ok: false; error: string; focus: "input" | "server" };

export function buildPairArgs(input: string, serverUrl: string): PairSubmit {
  const trimmedInput = input.trim();
  if (!trimmedInput) {
    return { ok: false, error: "Paste a T3 pairing link or code.", focus: "input" };
  }
  if (isPairingLink(trimmedInput)) {
    return { ok: true, input: trimmedInput };
  }
  const trimmedServer = serverUrl.trim();
  if (!trimmedServer) {
    return {
      ok: false,
      error: "Enter your T3 server URL, or paste a full pairing link.",
      focus: "server",
    };
  }
  return { ok: true, input: trimmedInput, serverUrl: trimmedServer };
}
