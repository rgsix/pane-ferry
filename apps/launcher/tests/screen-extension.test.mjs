import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { test } from "node:test";
import { compileScript, parse } from "@vue/compiler-sfc";
import ts from "typescript";
import { createRenderer, h, nextTick, shallowReactive } from "vue";

const source = await readFile(new URL("../src/ScreenExtension.vue", import.meta.url), "utf8");
const script = compileScript(parse(source).descriptor, { id: "extension", inlineTemplate: true }).content
  .replace('import { invoke } from "@tauri-apps/api/core";', "const invoke = (...args) => globalThis.extensionTestInvoke(...args);")
  .replace(/from ["']vue["']/g, `from ${JSON.stringify(import.meta.resolve("vue"))}`);
const js = ts.transpileModule(script, { compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.ESNext } }).outputText;
const component = (await import("data:text/javascript;base64," + Buffer.from(js).toString("base64"))).default;
const element = tag => ({ tag, children: [], props: {} });
const renderer = createRenderer({
  createElement: element, createText: text => ({ text }), createComment: text => ({ text }),
  insert(child, parent, before) {
    const index = parent.children.indexOf(before);
    parent.children.splice(index < 0 ? parent.children.length : index, 0, child);
    child.parent = parent;
  },
  remove(child) { child.parent.children.splice(child.parent.children.indexOf(child), 1); },
  nextSibling: child => child.parent?.children[child.parent.children.indexOf(child) + 1],
  parentNode: child => child.parent,
  setElementText(node, text) { node.text = text; },
  setText(node, text) { node.text = text; },
  patchProp(node, name, _old, value) { node.props[name] = value; },
});
function mount(props) {
  const state = shallowReactive(props);
  const root = element("main"), app = renderer.createApp({ render: () => h(component, { ...state }) });
  app.mount(root);
  function all(node) { return [node, ...(node.children ?? []).flatMap(all)]; }
  return {
    state,
    timers: () => all(root).filter(node => node.props?.role === "timer").map(node => node.text),
    text: () => all(root).map(node => node.text ?? "").join(" "),
    button: text => all(root).find(node => node.tag === "button" && node.text === text),
    touch: () => all(root).find(node => node.props?.role === "switch"),
    hint: () => all(root).find(node => node.props?.role === "status")?.text,
    close: () => app.unmount(),
  };
}
async function settle() {
  await new Promise(resolve => setImmediate(resolve));
  await nextTick();
}

test("the workbench offers, accepts and ends only the selected device's display invitation", async () => {
  const endpoint = { peerId: "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa" };
  const offer = "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb";
  const actions = [];
  let status = { local: { state: "idle", offer: null }, remote: { source: false, receive: true, offer: null }, receiving: null };
  globalThis.extensionTestInvoke = async (name, args) => {
    assert.deepEqual(args.endpoint, endpoint);
    if (name === "display_extension_status") return structuredClone(status);
    assert.equal(name, "display_extension_action");
    actions.push([args.action, args.offer]);
    if (args.action === "offer") status.local = { state: "pending", offer };
    if (args.action === "stop") status.local = { state: "idle", offer: null };
    if (args.action === "accept") status.receiving = offer;
    if (args.action === "detach") { status.receiving = null; status.remote.offer = null; }
  };
  const source = mount({ endpoint, canProvide: true, canReceive: false });
  try {
    await settle();
    const button = source.button("将本机桌面扩展到此设备");
    assert.equal(button.props.disabled, false);
    assert.equal(source.touch(), undefined, "legacy node has no touch command");
    await button.props.onClick(); await settle();
    assert.match(source.hint(), /等待对方/);
    await source.button("取消邀请").props.onClick(); await settle();
  } finally { source.close(); }
  status = { local: null, receiving: null, remote: { source: true, receive: false, offer } };
  const peers = [{ id: endpoint.peerId, name: "工作设备", connected: true, address: "192.168.1.20" }];
  const receiver = mount({ endpoint, peers, canProvide: false, canReceive: true });
  try {
    await settle();
    assert.equal(receiver.touch(), undefined);
    await receiver.button("接受并用本机显示").props.onClick(); await settle();
    await receiver.button("退出副屏").props.onClick(); await settle();
    assert.match(receiver.hint(), /对方发起扩展后/);
  } finally { receiver.close(); }
  assert.deepEqual(actions, [["offer", null], ["stop", offer], ["accept", offer], ["detach", offer]]);
  status.remote.source = false;
  const legacy = mount({ endpoint, canProvide: false, canReceive: true });
  try {
    await settle();
    assert.match(legacy.hint(), /暂不支持/);
    assert.equal(legacy.button("接受并用本机显示"), undefined);
  } finally { legacy.close(); }
});

const peerA = { id: "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa", name: "书房", address: "192.168.1.10", connected: true };
const peerB = { id: "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb", name: "办公室", address: "192.168.1.20", connected: true };
const remoteStatus = (offer, ms) => ({ local: null, receiving: null, remote: { source: true, receive: false, offer, pending_ms: ms } });
function fakeClock(t) {
  let time = 0;
  t.mock.method(performance, "now", () => time);
  t.mock.timers.enable({ apis: ["setTimeout", "setInterval"] });
  return async ms => { time += ms; t.mock.timers.tick(ms); await settle(); };
}

test("source touch is opt-in per peer and can change before and after display attachment", async t => {
  const advance = fakeClock(t);
  const idle = { state: "idle", offer: null, allow_input: false };
  let local = idle;
  const actions = [];
  globalThis.extensionTestInvoke = async (command, args) => {
    if (command === "display_extension_status") {
      return { local: { ...local }, remote: { receive: true, allow_input: true }, receiving: null };
    }
    actions.push(args);
    if (args.action === "offer") local = { state: "pending", offer: "one", pending_ms: 120000, allow_input: args.allowInput };
    if (args.action === "set_input") local = { ...local, allow_input: args.allowInput };
    if (args.action === "stop") local = idle;
  };
  const endpoint = { peerId: peerA.id };
  const view = mount({ endpoint, peers: [peerA, peerB], canProvide: true, canReceive: false });
  async function change(checked) {
    await view.touch().props.onChange({ target: { checked } });
    await settle();
  }
  try {
    await settle();
    assert.match(view.text(), /允许副屏触控点击与滚动/);
    assert.equal(view.touch().props.checked, false, "remote status cannot enable touch");
    await change(true);
    await advance(4000);
    assert.equal(view.touch().props.checked, true, "idle poll preserves the draft");
    view.state.endpoint = { peerId: peerB.id }; await settle();
    assert.equal(view.touch().props.checked, false);
    view.state.endpoint = endpoint; await settle();
    assert.equal(view.touch().props.checked, false);
    await change(true);
    assert.deepEqual(actions, []);
    await view.button("将本机桌面扩展到此设备").props.onClick(); await settle();
    assert.equal(view.touch().props.checked, true);
    assert.match(view.text(), /已允许触控/);
    await change(false);
    assert.match(view.text(), /仅显示画面/);
    local = { state: "active", offer: "one", allow_input: false, width: 2560, height: 1600,
      scale: 2, logical_width: 1280, logical_height: 800 };
    await advance(1500);
    assert.match(view.text(), /2560 × 1600 · HiDPI 2×（逻辑尺寸 1280 × 800）/);
    await change(true);
    assert.equal(view.touch().props.checked, true);
    local = { ...local, scale: 1, allow_input: false };
    await advance(4000);
    assert.equal(view.touch().props.checked, false);
    assert.match(view.text(), /2560 × 1600 · 1×/);
    assert.doesNotMatch(view.text(), /HiDPI/);
    await change(true);
    await view.button("结束屏幕扩展").props.onClick(); await settle();
    assert.equal(view.touch().props.checked, false, "new invitation cannot inherit a grant");
    await view.button("将本机桌面扩展到此设备").props.onClick(); await settle();
    assert.deepEqual(actions, [
      { endpoint, action: "offer", offer: null, allowInput: true },
      { endpoint, action: "set_input", offer: "one", allowInput: false },
      { endpoint, action: "set_input", offer: "one", allowInput: true },
      { endpoint, action: "set_input", offer: "one", allowInput: true },
      { endpoint, action: "stop", offer: "one" },
      { endpoint, action: "offer", offer: null, allowInput: false },
    ]);
  } finally { view.close(); }
});

test("denied source input keeps the acknowledged switch and the ongoing view-only session", async () => {
  const waiting = Promise.withResolvers();
  const actions = [];
  const endpoint = { peerId: peerA.id };
  globalThis.extensionTestInvoke = async (command, args) => {
    if (command === "display_extension_status") {
      return { local: { state: "active", offer: "one", allow_input: false }, remote: null, receiving: null };
    }
    actions.push(args);
    return waiting.promise;
  };
  const view = mount({ endpoint, canProvide: true, canReceive: false });
  try {
    await settle();
    const target = { checked: true };
    const pending = view.touch().props.onChange({ target });
    await settle();
    assert.equal(target.checked, false);
    assert.equal(view.touch().props.disabled, true);
    await view.touch().props.onChange({ target: { checked: true } });
    waiting.reject("开启副屏触控需要辅助功能权限。");
    await pending; await settle();
    assert.match(view.text(), /辅助功能权限/);
    assert.match(view.text(), /仅显示画面/);
    assert.equal(view.touch().props.checked, false);
    assert.equal(view.button("结束屏幕扩展").props.disabled, false);
    assert.deepEqual(actions, [{ endpoint, action: "set_input", offer: "one", allowInput: true }]);
  } finally { view.close(); }
});

test("a connected peer can lose video and resume without losing the exit button", async t => {
  const advance = fakeClock(t);
  let phase = "connecting";
  globalThis.extensionTestInvoke = async () => ({
    local: null, remote: null, receiving: "one", receiver_state: phase,
  });
  const view = mount({ endpoint: { peerId: peerA.id }, peers: [peerA], canProvide: false, canReceive: true });
  try {
    await settle();
    assert.match(view.hint(), /正在连接/);
    for (phase of ["active", "reconnecting", "active"]) {
      await advance(500);
      assert.match(view.hint(), phase === "active" ? /正在接收/ : /正在重连「书房」/);
      assert.ok(view.button("退出副屏"));
    }
  } finally { view.close(); }
});

test("count down the original source lifetime, expire, send a fresh invitation and end active sharing", async t => {
  const advance = fakeClock(t);
  let local = { state: "pending", offer: "first", pending_ms: 2300 };
  const actions = [];
  globalThis.extensionTestInvoke = async (command, args) => {
    if (command === "display_extension_status") return { local, remote: { receive: true }, receiving: null };
    actions.push([args.action, args.offer]);
    local = args.action === "offer" ? { state: "pending", offer: "second", pending_ms: 120000 } : { state: "idle", offer: null };
  };
  const view = mount({ endpoint: { peerId: peerA.id }, peers: [peerA], canProvide: true, canReceive: false });
  try {
    await settle();
    assert.deepEqual(view.timers(), ["剩余 0:03"]);
    assert.match(view.hint(), /书房/);
    await advance(1000);
    assert.deepEqual(view.timers(), ["剩余 0:02"]);
    local = { ...local, pending_ms: 800 };
    await advance(500);
    local = { state: "idle", offer: null };
    await advance(1500);
    assert.match(view.hint(), /已过期/);
    await view.button("重新发送邀请").props.onClick(); await settle();
    assert.deepEqual(view.timers(), ["剩余 2:00"]);
    local = { state: "active", offer: "second" };
    await advance(1500);
    assert.deepEqual(view.timers(), []);
    await view.button("结束屏幕扩展").props.onClick(); await settle();
    assert.deepEqual(actions, [["offer", null], ["stop", "second"]]);
  } finally { view.close(); }
});

test("an invitation on another page binds acceptance to its sender and never switches the picker", async t => {
  const advance = fakeClock(t);
  const reads = [], actions = [];
  let attention = 0, incoming = remoteStatus("first", 7500);
  globalThis.extensionTestInvoke = async (command, args) => {
    if (command === "display_extension_status") {
      reads.push(args.endpoint.peerId);
      return args.endpoint.peerId === peerB.id ? structuredClone(incoming) : remoteStatus(null);
    }
    actions.push(args);
    incoming = { ...incoming, receiving: args.offer };
  };
  const view = mount({ endpoint: { peerId: peerA.id }, peers: [{ ...peerA, connected: false }, peerB],
    canProvide: false, canReceive: true, showCard: false, onAttention: () => attention++ });
  try {
    await settle();
    assert.deepEqual(reads, [peerB.id]);
    assert.equal(attention, 1);
    assert.match(view.text(), /办公室/);
    assert.match(view.text(), /192.168.1.20/);
    const staleButton = view.button("接受并用本机显示");
    await view.button("收起").props.onClick(); await settle();
    incoming = remoteStatus("first", 3500);
    await advance(4000);
    assert.equal(attention, 1);
    assert.equal(view.button("接受并用本机显示"), undefined);
    await view.button("查看来自 办公室 的屏幕扩展邀请").props.onClick(); await settle();
    await advance(3500);
    assert.equal(view.button("接受并用本机显示"), undefined);
    await staleButton.props.onClick();
    assert.deepEqual(actions, []);
    incoming = remoteStatus("second", 113000);
    await advance(500);
    assert.equal(attention, 2);
    await staleButton.props.onClick();
    assert.deepEqual(actions, []);
    await view.button("接受并用本机显示").props.onClick(); await settle();
    assert.deepEqual(actions, [{ action: "accept", offer: "second", endpoint: { peerId: peerB.id } }]);
    assert.equal(view.state.endpoint.peerId, peerA.id);
    assert.equal(view.button("接受并用本机显示"), undefined);
  } finally { view.close(); }
});

test("without a selection, late replies from removed peers cannot reopen invitations", async t => {
  const advance = fakeClock(t);
  let answer, attention = 0, reads = 0;
  globalThis.extensionTestInvoke = async (_command, args) => {
    reads++;
    if (args.endpoint.peerId === peerA.id) return new Promise(resolve => { answer = resolve; });
    return remoteStatus("other");
  };
  const view = mount({ endpoint: { peerId: "" }, peers: [peerA, peerB], canProvide: false,
    canReceive: true, showCard: false, onAttention: () => attention++ });
  try {
    await settle();
    assert.match(view.text(), /办公室/);
    assert.deepEqual(view.timers(), []);
    view.state.peers = [peerB]; await settle();
    answer(remoteStatus("late", 60000)); await settle();
    assert.doesNotMatch(view.text(), /书房/);
    assert.equal(attention, 1);
    view.state.peers = []; await settle();
    assert.equal(view.button("接受并用本机显示"), undefined);
  } finally { view.close(); }
  await advance(10000);
  assert.equal(reads, 2);
});

test("simultaneous invitations require one explicit choice and cannot double-accept", async t => {
  const advance = fakeClock(t);
  const actions = [], reads = [];
  let finish;
  globalThis.extensionTestInvoke = async (command, args) => {
    if (command === "display_extension_status") {
      const id = args.endpoint.peerId;
      reads.push(id);
      return { ...remoteStatus(id), receiving: actions[0]?.offer === id ? id : null };
    }
    actions.push(args);
    return new Promise(resolve => { finish = resolve; });
  };
  const view = mount({ endpoint: { peerId: peerA.id }, peers: [peerA, peerB], canProvide: false, canReceive: true });
  try {
    await settle();
    assert.match(view.text(), /书房/);
    assert.match(view.text(), /办公室/);
    await view.button("收起").props.onClick(); await settle();
    const acceptB = view.button("接受并用本机显示");
    const inFlight = acceptB.props.onClick();
    await acceptB.props.onClick();
    assert.deepEqual(actions, [{ endpoint: { peerId: peerB.id }, action: "accept", offer: peerB.id }]);
    finish(); await inFlight; await settle();
    const before = reads.length;
    await advance(4000);
    assert.deepEqual(reads.slice(before), [peerB.id]);
    assert.equal(view.button("接受并用本机显示"), undefined);
    assert.match(view.hint(), /另一台设备/);
  } finally { view.close(); }
});

test("a disconnected selected device cannot be accepted using a stale prompt", async () => {
  const actions = [];
  globalThis.extensionTestInvoke = async (command, args) => {
    if (command === "display_extension_status") return remoteStatus("invite", 25000);
    actions.push(args);
  };
  const view = mount({ endpoint: { peerId: peerA.id }, peers: [peerA], canProvide: false, canReceive: true });
  try {
    await settle();
    const old = view.button("接受并用本机显示");
    view.state.peers = [{ ...peerA, connected: false }]; await settle();
    await old.props.onClick();
    assert.deepEqual(actions, []);
    assert.equal(view.button("接受并用本机显示"), undefined);
  } finally { view.close(); }
});

test("a failed acceptance remains visible on another page after the sender cancels", async t => {
  const advance = fakeClock(t);
  let cancelled = false;
  globalThis.extensionTestInvoke = async (command, args) => {
    if (command === "display_extension_status") {
      return remoteStatus(!cancelled && args.endpoint.peerId === peerB.id ? "offer" : null);
    }
    cancelled = true;
    throw "对方已结束这次扩展邀请。";
  };
  const view = mount({ endpoint: { peerId: peerA.id }, peers: [peerA, peerB],
    showCard: false, canProvide: false, canReceive: true });
  try {
    await settle();
    await view.button("接受并用本机显示").props.onClick(); await settle();
    await advance(4000);
    assert.equal(view.button("接受并用本机显示"), undefined);
    assert.match(view.text(), /办公室.*对方已结束这次扩展邀请/);
    await view.button("关闭提示").props.onClick(); await settle();
    await advance(4000);
    assert.doesNotMatch(view.text(), /对方已结束/);
  } finally { view.close(); }
});

test("a receiver exit before the first frame survives polling without a selected device", async t => {
  const advance = fakeClock(t);
  let attempts = 0, failed = false;
  globalThis.extensionTestInvoke = async command => {
    if (command === "display_extension_action") { attempts++; return; }
    if (attempts === 1 && !failed) {
      failed = true;
      throw "副屏连接失败，请检查图形桌面、视频解码器和源设备的录屏权限。";
    }
    return attempts === 2 ? { ...remoteStatus(null), receiving: "retry" } : remoteStatus(attempts ? "retry" : "first");
  };
  const view = mount({ endpoint: { peerId: "" }, peers: [peerB],
    showCard: false, canProvide: false, canReceive: true });
  try {
    await settle();
    await view.button("接受并用本机显示").props.onClick(); await settle();
    assert.match(view.text(), /办公室.*副屏连接失败/);
    await advance(4000);
    assert.match(view.text(), /副屏连接失败/);
    await view.button("接受并用本机显示").props.onClick(); await settle();
    assert.doesNotMatch(view.text(), /副屏连接失败/);
    assert.equal(attempts, 2);
  } finally { view.close(); }
});

test("the receiver stays bound during acceptance, disconnect and a failed status read until it exits", async t => {
  const advance = fakeClock(t);
  const actions = [], reads = [];
  let accepted, exited = false, failRead = false;
  globalThis.extensionTestInvoke = async (command, args) => {
    if (command === "display_extension_action") {
      actions.push(args);
      if (args.action === "accept") return new Promise(resolve => { accepted = resolve; });
      return;
    }
    reads.push(args.endpoint.peerId);
    if (args.endpoint.peerId === peerB.id) return remoteStatus(accepted ? "offer-b" : null);
    if (!accepted) return remoteStatus("offer-a");
    if (failRead) throw "副屏状态读取失败。";
    return { local: null, remote: null, receiving: exited ? null : "offer-a" };
  };
  const view = mount({ endpoint: { peerId: peerB.id }, peers: [peerA, peerB], canProvide: false, canReceive: true });
  try {
    await settle();
    const accepting = view.button("接受并用本机显示").props.onClick();
    view.state.peers = [{ ...peerA, connected: false }, peerB]; await settle();
    reads.length = 0;
    accepted(); await accepting; await settle();
    assert.deepEqual(reads, [peerA.id]);
    assert.match(view.hint(), /书房/);
    view.state.peers = [peerB];
    view.state.showCard = false;
    await settle();
    failRead = true;
    await advance(4000);
    assert.equal(view.button("接受并用本机显示"), undefined);
    failRead = false;
    await advance(4000);
    assert.deepEqual(reads, [peerA.id, peerA.id, peerA.id]);
    await view.button("退出副屏").props.onClick(); await settle();
    assert.deepEqual(actions, [
      { endpoint: { peerId: peerA.id }, action: "accept", offer: "offer-a" },
      { endpoint: { peerId: peerA.id }, action: "detach", offer: "offer-a" },
    ]);
    assert.equal(view.button("接受并用本机显示"), undefined);
    exited = true;
    await advance(4000);
    assert.equal(view.button("退出副屏"), undefined);
    assert.match(view.text(), /办公室/);
    assert.ok(view.button("接受并用本机显示"));
  } finally { view.close(); }
});

test("a late reply from before a different session cannot reopen a cancelled invitation", async t => {
  const advance = fakeClock(t);
  let oldReply, freshReply, phase = "pending", attention = 0;
  globalThis.extensionTestInvoke = async (command, args) => {
    if (command === "display_extension_action") { phase = "active"; return; }
    if (args.endpoint.peerId === peerA.id) {
      return new Promise(resolve => {
        if (!oldReply) oldReply = resolve;
        else freshReply = resolve;
      });
    }
    if (phase === "active") return { ...remoteStatus(null), receiving: "b" };
    return remoteStatus(phase === "pending" ? "b" : null);
  };
  const view = mount({ endpoint: { peerId: "" }, peers: [peerA, peerB], canProvide: false,
    canReceive: true, showCard: false, onAttention: () => attention++ });
  try {
    await settle();
    await view.button("接受并用本机显示").props.onClick(); await settle();
    await advance(2700);
    oldReply(remoteStatus("cancelled", 60000)); await settle();
    phase = "ended";
    await advance(1300);
    assert.doesNotMatch(view.text(), /接受并用本机显示/);
    assert.equal(attention, 1);
    freshReply(remoteStatus("new", 60000)); await settle();
    assert.match(view.text(), /书房/);
    assert.equal(attention, 2);
  } finally { view.close(); }
});

test("a cached invitation stays hidden after a short session until a new query confirms it", async () => {
  let phase = "pending", recheck, attention = 0;
  globalThis.extensionTestInvoke = async (command, args) => {
    if (command === "display_extension_action") { phase = args.action; return; }
    if (args.endpoint.peerId === peerA.id) {
      if (phase === "pending") return remoteStatus("a");
      return new Promise(resolve => { recheck = resolve; });
    }
    return { ...remoteStatus(phase === "pending" ? "b" : null), receiving: phase === "accept" ? "b" : null };
  };
  const view = mount({ endpoint: { peerId: peerB.id }, peers: [peerA, peerB],
    canProvide: false, canReceive: true, onAttention: () => attention++ });
  try {
    await settle();
    await view.button("收起").props.onClick(); await settle();
    await view.button("接受并用本机显示").props.onClick(); await settle();
    await view.button("退出副屏").props.onClick(); await settle();
    assert.doesNotMatch(view.text(), /书房/);
    const previous = attention;
    recheck(remoteStatus("a")); await settle();
    assert.ok(view.button("查看来自 书房 的屏幕扩展邀请"));
    assert.equal(attention, previous);
  } finally { view.close(); }
});

function visibility(t) {
  const listeners = new Set();
  globalThis.document = {
    hidden: false,
    addEventListener: (type, fn) => { if (type === "visibilitychange") listeners.add(fn); },
    removeEventListener: (type, fn) => { if (type === "visibilitychange") listeners.delete(fn); },
  };
  t.after(() => {
    delete globalThis.document;
    assert.equal(listeners.size, 0);
  });
  return hidden => {
    document.hidden = hidden;
    for (const fn of listeners) fn();
  };
}

test("hidden idle display cancels timers and ignores pre-hide replies, then probes immediately", async t => {
  const advance = fakeClock(t), hide = visibility(t);
  const slow = Promise.withResolvers();
  let reads = 0;
  globalThis.extensionTestInvoke = async () => ++reads === 2 ? slow.promise : remoteStatus(null);
  const view = mount({ endpoint: { peerId: peerA.id }, peers: [peerA], canProvide: false, canReceive: true });
  try {
    await settle();
    await advance(4000);
    assert.equal(reads, 2);
    hide(true);
    slow.resolve(remoteStatus("old", 30000));
    await settle();
    assert.equal(view.button("接受并用本机显示"), undefined);
    await advance(60000);
    assert.equal(reads, 2);
    hide(false);
    await settle();
    assert.equal(reads, 3);
    hide(false);
    await advance(4000);
    assert.equal(reads, 4);
  } finally { view.close(); }
  await advance(30000);
  assert.equal(reads, 4);
});

test("a hidden display follows an active receiver and stops when it exits", async t => {
  const advance = fakeClock(t), hide = visibility(t);
  let attached = true, reads = 0;
  globalThis.extensionTestInvoke = async () => {
    reads++;
    return attached ? { local: null, remote: null, receiving: "active", receiver_state: "active" } : remoteStatus(null);
  };
  const view = mount({ endpoint: { peerId: peerA.id }, peers: [peerA], canProvide: false, canReceive: true });
  try {
    await settle();
    hide(true);
    await advance(500);
    assert.equal(reads, 2);
    assert.ok(view.button("退出副屏"));
    attached = false;
    await advance(500);
    assert.equal(view.button("退出副屏"), undefined);
    await advance(30000);
    assert.equal(reads, 3);
  } finally { view.close(); }
});

test("a hidden source follows its pending offer through active sharing, then pauses", async t => {
  const advance = fakeClock(t), hide = visibility(t);
  let state = "pending", reads = 0;
  globalThis.extensionTestInvoke = async () => {
    reads++;
    return { local: { state, offer: state === "idle" ? null : "one" }, remote: { receive: true }, receiving: null };
  };
  const view = mount({ endpoint: { peerId: peerA.id }, peers: [peerA], canProvide: true, canReceive: false });
  try {
    await settle();
    hide(true);
    state = "active";
    await advance(1500);
    assert.match(view.hint(), /已扩展/);
    state = "idle";
    await advance(4000);
    await advance(30000);
    assert.equal(reads, 3);
    hide(false);
    await settle();
    assert.equal(reads, 4);
  } finally { view.close(); }
});

test("Windows only offers virtual outputs and keeps receiving available without a driver", async () => {
  const endpoint = { peerId: "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa" };
  const peers = [{ id: endpoint.peerId, name: "工作设备", connected: true, address: "192.168.1.20" }];
  for (const [backend, name] of [[null], ["virtual"], ["virtual", "Windows 显示器 3"], ["extended", "Windows 显示器 2"]]) {
    const hint = backend ? undefined : "请安装 Parsec Virtual Display Driver。";
    globalThis.extensionTestInvoke = async () => ({
      local: { state: "idle", offer: null, allow_input: false, display_backend: backend, display_name: name, display_extension_hint: hint },
      remote: { source: true, receive: true, offer: backend ? null : "invite" }, receiving: null,
    });
    const card = mount({ endpoint, peers, canProvide: true, canReceive: true });
    try {
      await settle();
      assert.equal(card.button("将本机桌面扩展到此设备").props.disabled, backend !== "virtual");
      if (!backend) {
        assert.match(card.hint(), /Parsec Virtual Display Driver/);
        assert.ok(card.button("接受并用本机显示"));
        assert.equal(card.touch(), undefined);
      } else if (backend === "extended") {
        assert.match(card.hint(), /请更新 Windows 共享组件/);
        assert.equal(card.touch(), undefined);
      } else {
        assert.match(card.hint(), name ? /虚拟显示器「Windows 显示器 3」/ : /接受邀请后.*创建独立虚拟屏，不占用现有显示器/);
        assert.match(card.hint(), /全部内容/);
        assert.ok(card.touch());
      }
    } finally { card.close(); }
  }
});

test("only opted-in senders launch, once even across a failed attach and peer rediscovery", async t => {
  const advance = fakeClock(t);
  const actions = [];
  let offer = "same";
  globalThis.extensionTestInvoke = async (command, args) => {
    if (command === "display_extension_status") return remoteStatus(offer, 120000);
    assert.equal(command, "display_extension_action");
    actions.push(args);
    throw "副屏连接失败";
  };
  const view = mount({ endpoint: { peerId: "" }, peers: [peerA, peerB], canProvide: false,
    canReceive: true, showCard: false, autoAcceptIds: new Set([peerB.id]) });
  try {
    await settle();
    assert.deepEqual(actions, [{ endpoint: { peerId: peerB.id }, action: "accept", offer: "same", automatic: true }]);
    assert.match(view.text(), /副屏连接失败/);
    await advance(4000);
    view.state.peers = [peerA]; await settle();
    view.state.peers = [peerA, peerB]; await settle();
    assert.equal(actions.length, 1);
    offer = "fresh";
    await advance(4000);
    assert.equal(actions.length, 2);
    assert.equal(actions[1].offer, "fresh");
    offer = "same";
    await advance(4000);
    assert.equal(actions.length, 2, "an older offer must stay handled");
    view.state.autoAcceptIds = new Set([peerA.id, peerB.id]); await settle();
    assert.equal(actions.length, 3);
    assert.equal(actions[2].endpoint.peerId, peerA.id, "the same ID from another sender is independent");
  } finally { view.close(); }
});

test("enabling a waiting offer accepts it once, explicit detach and native exit allow only manual retries", async t => {
  const advance = fakeClock(t);
  const actions = [];
  let attached = false, offer = "first";
  globalThis.extensionTestInvoke = async (command, args) => {
    if (command === "display_extension_status") return attached
      ? { receiving: offer, receiver_state: "active", remote: null, local: null }
      : remoteStatus(offer, 60000);
    actions.push(args);
    attached = args.action === "accept";
  };
  const view = mount({ endpoint: { peerId: peerA.id }, peers: [peerA], canProvide: false, canReceive: true });
  try {
    await settle();
    assert.deepEqual(actions, []);
    view.state.autoAcceptIds = new Set([peerA.id]); await settle();
    assert.ok(view.button("退出副屏"));
    await view.button("退出副屏").props.onClick(); await settle();
    await advance(4000);
    view.state.autoAcceptIds = new Set(); await settle();
    view.state.autoAcceptIds = new Set([peerA.id]); await settle();
    assert.deepEqual(actions.map(a => a.action), ["accept", "detach"]);
    await view.button("接受并用本机显示").props.onClick(); await settle();
    assert.deepEqual(actions[2], { endpoint: { peerId: peerA.id }, action: "accept", offer });
    attached = false;
    await advance(500);
    await advance(4000);
    assert.equal(actions.length, 3);
    offer = "second";
    await advance(4000);
    assert.equal(actions.length, 4);
    assert.equal(actions[3].offer, offer);
    assert.equal(actions[3].automatic, true);
  } finally { view.close(); }
});

test("a manual attach consumes its offer and blocks other auto-accepts until the receiver exits", async t => {
  const advance = fakeClock(t);
  const actions = [], first = Promise.withResolvers();
  let phase = "connecting";
  globalThis.extensionTestInvoke = async (command, args) => {
    if (command === "display_extension_status") {
      if (actions.length && args.endpoint.peerId === peerA.id && phase) {
        return { local: null, remote: null, receiving: "manual", receiver_state: phase };
      }
      return remoteStatus(args.endpoint.peerId === peerA.id ? "manual" : "other");
    }
    actions.push(args);
    if (actions.length === 1) return first.promise;
  };
  const view = mount({ endpoint: { peerId: peerA.id }, peers: [peerA, peerB], canProvide: false, canReceive: true });
  try {
    await settle();
    const pending = view.button("接受并用本机显示").props.onClick();
    view.state.autoAcceptIds = new Set([peerA.id, peerB.id]); await settle();
    assert.equal(actions.length, 1);
    first.resolve(); await pending; await settle();
    for (phase of ["connecting", "active", "reconnecting"]) {
      await advance(500);
      assert.ok(view.button("退出副屏"));
      assert.equal(actions.length, 1);
    }
    phase = null;
    await advance(500);
    assert.deepEqual(actions.map(a => a.offer), ["manual", "other"]);
  } finally { view.close(); }
});

test("hidden workbench only polls opted-in peers at idle cadence, including when enabled while hidden", async t => {
  const advance = fakeClock(t), hide = visibility(t);
  hide(true);
  const reads = [], actions = [];
  globalThis.extensionTestInvoke = async (command, args) => {
    if (command === "display_extension_status") {
      reads.push(args.endpoint.peerId);
      return remoteStatus(reads.length === 2 ? "expired" : reads.length > 2 ? "fresh" : null,
        reads.length === 2 ? 0 : 30000);
    }
    actions.push(args);
    throw "未能连接";
  };
  const view = mount({ endpoint: { peerId: "" }, peers: [peerA, peerB], canProvide: false,
    canReceive: true, autoAcceptIds: new Set([peerB.id]) });
  try {
    await settle();
    await advance(3999);
    assert.deepEqual(reads, [peerB.id]);
    await advance(1);
    assert.deepEqual(reads, [peerB.id, peerB.id]);
    assert.deepEqual(actions, []);
    view.state.autoAcceptIds = new Set(); await settle();
    await advance(8000);
    assert.equal(reads.length, 2);
    view.state.autoAcceptIds = new Set([peerA.id]); await settle();
    assert.equal(actions.length, 1);
    assert.equal(actions[0].endpoint.peerId, peerA.id);
    await advance(4000);
    assert.ok(reads.slice(2).every(id => id === peerA.id));
    assert.equal(actions.length, 1);
  } finally { view.close(); }
});
