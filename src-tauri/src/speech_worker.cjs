// Runs in a private, non-UI child using T3 Desktop's local transcribe.cpp bindings.
// Model paths, sample buffers and vocabulary travel only on the inherited pipe.
"use strict";
const os = require("node:os");
const { performance } = require("node:perf_hooks");
const speech = require(process.env.PULSE_SPEECH_PACKAGE);
let model, selection, session;
const send = result => process.stdout.write("pulse:" + JSON.stringify(result) + "\n");

async function loadModel(path, device) {
  session?.dispose();
  model?.dispose();
  selection = session = model = undefined;
  let params = { backend: "cpu" };
  if (device !== "cpu") {
    const devices = speech.getAvailableBackends();
    const gpu = devices.find(d => d.deviceType === "gpu") ||
      (device === "gpu" && devices.find(d => d.deviceType === "igpu"));
    if (!gpu && device === "gpu") return { error: "No compatible GPU was found. Try CPU." };
    if (gpu) params = { device: gpu };
  }
  try {
    model = await speech.TranscribeModel.load(path, params);
  } catch (e) {
    if (device !== "auto" || !params.device) throw e;
    model = await speech.TranscribeModel.load(path, { backend: "cpu" });
  }
  session = model.createSession({ nThreads: Math.min(8, Math.max(1, Math.floor(os.availableParallelism() / 2))) });
  selection = JSON.stringify([path, device]);
  return null;
}

async function recognize({ path, device, words, timed }, bytes) {
  const started = performance.now();
  const key = JSON.stringify([path, device]);
  const cold = key !== selection;
  if (cold) {
    const loadErr = await loadModel(path, device);
    if (loadErr) return loadErr;
  }
  const loaded = performance.now();
  // An empty frame loads the model (and compiles GPU pipelines) while the user is still speaking.
  if (!bytes.length) {
    if (cold && model.device.deviceType !== "cpu") {
      try {
        await session.run(new Float32Array(4000), {});
      } catch {
        // Warmup is best effort; real inference will retry or fall back to CPU.
      }
    }
    return { text: "", backend: model.device.deviceType, cold };
  }
  const pcm = new Float32Array(bytes.length / 2);
  for (let i = 0; i < pcm.length; i++) pcm[i] = bytes.readInt16LE(2*i) / 32768;
  const runOpts = () => {
    const opts = timed ? { timestamps: "word" } : {};
    if (words.length && model.supports("vocabulary")) opts.vocabulary = words;
    return opts;
  };
  let transcript;
  try {
    transcript = await session.run(pcm, runOpts());
  } catch (e) {
    if (device !== "auto" || model.device.deviceType === "cpu") throw e;
    // Runtime GPU failure (e.g. VRAM pressure): fall back transparently to CPU.
    session?.dispose();
    model?.dispose();
    selection = session = model = undefined;
    model = await speech.TranscribeModel.load(path, { backend: "cpu" });
    session = model.createSession({ nThreads: Math.min(8, Math.max(1, Math.floor(os.availableParallelism() / 2))) });
    selection = key;
    transcript = await session.run(pcm, runOpts());
  }
  if (transcript.aborted || transcript.truncated)
    return { error: "Recording incomplete. Please try a shorter clip." };
  const time = performance.now();
  return {
    text: transcript.text.trim(),
    words: timed ? transcript.words.map(({text, t0Ms, t1Ms}) => [text, t0Ms, t1Ms]) : undefined,
    backend: model.device.deviceType === "cpu" ? "CPU" : "GPU",
    loadMs: Math.round(loaded - started), decodeMs: Math.round(time - loaded),
    vocabulary: model.supports("vocabulary"), cold,
  };
}

async function serve() {
  let data = Buffer.alloc(0);
  for await (const part of process.stdin) {
    data = data.length ? Buffer.concat([data, part]) : part;
    while (data.length >= 8) {
      const meta = data.readUInt32LE(0), size = data.readUInt32LE(4);
      if (meta > 65536 || size > 90*32000 || size % 2 !== 0) throw Error("Invalid recording");
      const end = 8 + meta + size;
      if (data.length < end) break;
      const request = JSON.parse(data.toString("utf8", 8, 8+meta));
      const samples = data.subarray(8+meta, end);
      data = data.subarray(end);
      try {
        send(await recognize(request, samples));
      } catch {
        send({error: "Local transcription failed. Check the model, try CPU, or unload other speech apps."});
      }
    }
  }
}

serve().then(() => process.exit(0), () => process.exit(1));
