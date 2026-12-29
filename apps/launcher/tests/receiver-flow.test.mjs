import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { test } from "node:test";
import { runInNewContext } from "node:vm";
import ts from "typescript";
import * as core from "../src/receiver-core.ts";
import { ipcEvent } from "./ipc-fixture.ts";

// Exercise the actual receiver loop with deferred WebCodecs probes. Keep the
// packet validation and the real Annex B fixture used by the receiver tests.
const source = await readFile(new URL("../src/receiver.ts", import.meta.url), "utf8");
const js = ts.transpileModule(source, {
  compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.CommonJS },
}).outputText;
const fixture = JSON.parse(await readFile(new URL("../../../tests/fixtures/native-video.json", import.meta.url), "utf8"));
const settle = () => new Promise(resolve => setImmediate(resolve));

async function receiver() {
  const calls = [], frames = [], probes = [], decoders = [], timers = [];
  const element = () => ({ addEventListener() {}, focus() {}, replaceChildren() {} });
  const nodes = new Map();
  const get = id => {
    if (!nodes.has(id)) nodes.set(id, element());
    return nodes.get(id);
  };
  const canvas = { getContext: () => ({ clearRect() {} }) };
  Object.assign(get("view"), { querySelector: () => canvas, clientWidth: 640, clientHeight: 480 });
  const windows = [1, 2].map(window_id => ({ window_id, width: 640, height: 480, geometry_revision: 1 }));
  const invoke = async name => {
    calls.push(name);
    if (name === "receiver_open") return {
      epoch: 1, capabilities: [], snapshot: { windows }, max_fps: 60, selected_fps: 60, picture_mode: "adapt",
    };
    if (name === "receiver_next") return new Promise(resolve => frames.push(resolve));
  };
  class Decoder {
    static isConfigSupported() {
      const probe = Promise.withResolvers();
      probes.push(probe);
      return probe.promise;
    }
    constructor(callbacks) {
      this.callbacks = callbacks;
      this.decodeQueueSize = 0;
      this.decoded = 0;
      decoders.push(this);
    }
    configure() { this.state = "configured"; }
    decode() { assert.equal(this.state, "configured"); this.decoded++; }
    close() { this.state = "closed"; }
  }
  const imports = {
    "@tauri-apps/api/core": { invoke },
    "@tauri-apps/api/window": { getCurrentWindow: () => ({ setTitle() {} }) },
    "@tauri-apps/api/dpi": {}, "./receiver-core": core, "./receiver.css": {},
  };
  runInNewContext(js, {
    exports: {}, require: id => imports[id], performance, clearTimeout, setTimeout: fn => timers.push(fn),
    window: element(), document: { ...element(), getElementById: get, createElement: element, querySelector: element },
    ResizeObserver: class { observe() {} }, VideoDecoder: Decoder, EncodedVideoChunk: class {},
  });
  await settle();
  return {
    calls, probes, decoders, timers,
    async control(event) { frames.shift()(ipcEvent(event)); await settle(); },
    select(id) { get("members").value = String(id); get("members").onchange(); },
    async push(id, index = 0) {
      assert.ok(frames.length, "receiver should be waiting for the next frame");
      frames.shift()(ipcEvent({
        ...windows[id - 1], type: "frame", codec: "h264", stream_id: 1, key_frame: index === 0,
        encoded_width: 640, encoded_height: 480,
      }, fixture.frames[index]));
      await settle();
    },
  };
}

test("application controls without video payloads keep the receiver connected", async () => {
  const view = await receiver();
  await view.control({ type: "error", code: "input_focus_required" });
  assert.ok(!view.calls.includes("receiver_disconnect"));
  await view.push(1);
  assert.equal(view.probes.length, 1);
});

test("a decoder probe for a previous selection cannot initialize or disconnect the current window", async () => {
  for (const outcome of ["supported", "unsupported", "rejected", "reselected"]) {
    const view = await receiver();
    await view.push(1);
    view.select(2);
    if (outcome === "reselected") view.select(1);
    const stale = view.probes.shift();
    if (outcome === "rejected") stale.reject(new Error("obsolete probe"));
    else stale.resolve({ supported: outcome !== "unsupported" });
    await settle();
    assert.equal(view.decoders.length, 0, outcome);
    assert.ok(!view.calls.includes("receiver_disconnect"), outcome);
    await view.push(outcome === "reselected" ? 1 : 2);
    view.probes.shift().resolve({ supported: true });
    await settle();
    assert.equal(view.decoders.length, 1);
    assert.equal(view.decoders[0].decoded, 1);
  }
});

test("switching while a decoder is backpressured discards delayed frames and old errors", async () => {
  const view = await receiver();
  await view.push(1);
  view.probes.shift().resolve({ supported: true });
  await settle();
  const old = view.decoders[0];
  old.decodeQueueSize = 4;
  await view.push(1, 1);
  view.select(2);
  old.callbacks.error();
  view.timers.shift()();
  await settle();
  assert.equal(old.decoded, 1);
  assert.equal(old.state, "closed");
  assert.ok(!view.calls.includes("receiver_disconnect"));
  await view.push(2);
  assert.equal(view.probes.length, 1);
});

test("the display accepts raw frames, retires the decoder on reconnect and stops on an empty body", async () => {
  const source = await readFile(new URL("../src/display.ts", import.meta.url), "utf8");
  const js = ts.transpileModule(source, {
    compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.CommonJS },
  }).outputText;
  const picture = ticket => ipcEvent({
    type: "frame", ticket, window_id: 1, codec: "h264", stream_id: 1, key_frame: true,
    width: 640, height: 480, geometry_revision: 1, encoded_width: 640, encoded_height: 480,
  }, fixture.frames[0]);
  const first = picture(1), second = picture(2);
  const events = [first, ipcEvent({ type: "reconnecting" }), second, new ArrayBuffer(0)];
  const buffers = [], notices = [], decoders = [];
  const status = {};
  const canvas = { addEventListener() {}, getContext: () => ({ drawImage() {} }) };
  const root = { classList: { toggle() {} }, querySelector: selector => selector === "canvas" ? canvas : selector.includes("status") ? status : {} };
  const invoke = async (name, args) => {
    if (name === "display_notice") return notices.push(args.notice.kind);
    assert.equal(name, "display_next");
    assert.ok(events.length, "no further pulls after the empty body");
    return events.shift();
  };
  class Decoder {
    static async isConfigSupported() { return { supported: true }; }
    constructor({ output }) { this.output = output; decoders.push(this); }
    configure() { this.state = "configured"; }
    close() { this.state = "closed"; }
    decode(chunk) {
      buffers.push(chunk.data.buffer);
      this.output({ timestamp: chunk.timestamp, displayWidth: 640, displayHeight: 480, close() {} });
    }
  }
  const imports = { "@tauri-apps/api/core": { invoke }, "./receiver-core": core, "./display.css": {} };
  runInNewContext(js, {
    exports: {}, require: id => imports[id], clearTimeout, window: { addEventListener() {} },
    document: { querySelector: () => root }, VideoDecoder: Decoder,
    EncodedVideoChunk: class { constructor(fields) { Object.assign(this, fields); } },
  });
  await settle();
  assert.equal(events.length, 0);
  assert.deepEqual(notices, ["painted", "painted"]);
  assert.equal(decoders.length, 2);
  assert.equal(decoders[0].state, "closed");
  assert.match(status.textContent, /重连/);
  assert.equal(buffers[0], first);
  assert.equal(buffers[1], second);
});
