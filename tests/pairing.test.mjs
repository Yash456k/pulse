import test from "node:test";
import assert from "node:assert/strict";
import { buildPairArgs, isPairingLink, serverDisplayHost } from "../src/pairing.ts";
import {
  defaultSettings,
  hasStoredSettings,
  LEGACY_SETTINGS_KEY,
  loadSettings,
  SETTINGS_KEY,
} from "../src/settings.ts";

function installMemoryStorage(initial = {}) {
  const store = new Map(Object.entries(initial));
  const localStorage = {
    getItem(key) {
      return store.has(key) ? store.get(key) : null;
    },
    setItem(key, value) {
      store.set(String(key), String(value));
    },
    removeItem(key) {
      store.delete(key);
    },
    clear() {
      store.clear();
    },
  };
  globalThis.window = { localStorage };
  return store;
}

test("isPairingLink distinguishes full T3 links from bare pairing codes", () => {
  for (const link of [
    "https://t3.example.com:8451/pair#token=abc123",
    "http://127.0.0.1:8451/pair?credential=xyz",
    "t3code://pair?pairingUrl=https%3A%2F%2Ft3.example.com%2Fpair%23token%3Dabc",
    "t3code-nightly://pair?host=t3.example.com:8451#token=abc",
    "t3.example.com:8451/pair#token=abc",
  ]) {
    assert.equal(isPairingLink(link), true, `expected link: ${link}`);
  }
  for (const code of ["", "   ", "ABCD-EF23-GH45", "synth-valid-token", "23456789ABCD"]) {
    assert.equal(isPairingLink(code), false, `expected code: ${code}`);
  }
});

test("serverDisplayHost formats remembered endpoints compactly", () => {
  assert.equal(serverDisplayHost(""), "");
  assert.equal(serverDisplayHost("   "), "");
  assert.equal(serverDisplayHost("https://t3.example.com:8451/"), "t3.example.com:8451");
  assert.equal(serverDisplayHost("http://127.0.0.1:8451/t3"), "127.0.0.1:8451");
  assert.equal(serverDisplayHost("t3.example.com:8451"), "t3.example.com:8451");
});

test("buildPairArgs validates empty input, full links, and code + server URL", () => {
  assert.deepEqual(buildPairArgs("   ", ""), {
    ok: false,
    error: "Paste a T3 pairing link or code.",
    focus: "input",
  });

  // Full link never forwards a separate serverUrl, even if a remembered server exists.
  assert.deepEqual(
    buildPairArgs("  https://t3.example.com:8451/pair#token=abc  ", "https://old.example.com:8451"),
    { ok: true, input: "https://t3.example.com:8451/pair#token=abc" },
  );

  // Bare code requires a server URL.
  assert.deepEqual(buildPairArgs("ABCD-EF23-GH45", "   "), {
    ok: false,
    error: "Enter your T3 server URL, or paste a full pairing link.",
    focus: "server",
  });

  // Bare code with server URL sends both trimmed.
  assert.deepEqual(buildPairArgs("  ABCD-EF23-GH45 ", "  https://t3.example.com:8451  "), {
    ok: true,
    input: "ABCD-EF23-GH45",
    serverUrl: "https://t3.example.com:8451",
  });
});

test("default settings use neutral Pulse key and clean vocabulary defaults", () => {
  assert.equal(SETTINGS_KEY, "pulse.settings");
  assert.equal(LEGACY_SETTINGS_KEY, "t3pulse.settings");
  const defaults = defaultSettings();
  assert.equal(defaults.voice.words, "T3 Code, Pulse");
});

test("loadSettings migrates legacy localStorage key into pulse.settings", () => {
  const store = installMemoryStorage();
  assert.equal(hasStoredSettings(), false);
  assert.deepEqual(loadSettings(), defaultSettings());

  // Seed only the legacy key.
  store.set(
    LEGACY_SETTINGS_KEY,
    JSON.stringify({
      version: 1,
      shortcutVersion: 1,
      voice: { model: "cohere", destination: "paste", words: "CustomTerm", removeFillers: false },
      alerts: { completed: "off", waiting: "stay" },
    }),
  );
  assert.equal(hasStoredSettings(), true);

  const migrated = loadSettings();
  assert.equal(migrated.voice.model, "cohere");
  assert.equal(migrated.voice.destination, "paste");
  assert.equal(migrated.voice.words, "CustomTerm");
  assert.equal(migrated.voice.removeFillers, false);
  assert.equal(migrated.alerts.completed, "off");
  assert.equal(migrated.alerts.waiting, "stay");

  // New key written and legacy key cleaned up.
  assert.equal(store.has(SETTINGS_KEY), true);
  assert.equal(store.has(LEGACY_SETTINGS_KEY), false);
  assert.equal(JSON.parse(store.get(SETTINGS_KEY)).voice.model, "cohere");
});

test("pulse.settings takes precedence when both new and legacy keys exist", () => {
  const store = installMemoryStorage({
    [SETTINGS_KEY]: JSON.stringify({
      version: 1,
      shortcutVersion: 1,
      voice: { model: "qwen", destination: "draft", words: "NewKey", removeFillers: true },
    }),
    [LEGACY_SETTINGS_KEY]: JSON.stringify({
      version: 1,
      shortcutVersion: 1,
      voice: { model: "cohere", destination: "paste", words: "OldKey", removeFillers: true },
    }),
  });

  const loaded = loadSettings();
  assert.equal(loaded.voice.model, "qwen");
  assert.equal(loaded.voice.destination, "draft");
  assert.equal(loaded.voice.words, "NewKey");
  assert.equal(store.has(SETTINGS_KEY), true);
});
