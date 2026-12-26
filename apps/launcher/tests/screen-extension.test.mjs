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
    await button.props.onClick(); await settle();
    assert.match(source.hint(), /等待对方/);
    await source.button("取消邀请").props.onClick(); await settle();
  } finally { source.close(); }
  status = { local: null, receiving: null, remote: { source: true, receive: false, offer } };
  const peers = [{ id: endpoint.peerId, name: "工作设备", connected: true, address: "192.168.1.20" }];
  const receiver = mount({ endpoint, peers, canProvide: false, canReceive: true });
  try {
    await settle();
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
