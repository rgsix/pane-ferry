import assert from "node:assert/strict";
import { after, test } from "node:test";
import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { pathToFileURL } from "node:url";
import { parse, compileScript, compileTemplate } from "@vue/compiler-sfc";
import ts from "typescript";
import { createRenderer, h, nextTick, watch } from "vue";
import { renderToString } from "vue/server-renderer";
import { pairingQr } from "../src/pairing-qr.ts";

// Run the actual App.vue setup and mount/unmount hooks with Vue's non-DOM
// renderer. Only Tauri IPC and browser storage/focus are replaced by fixtures.
const source = new URL("../src/App.vue", import.meta.url);
const { descriptor } = parse(await readFile(source, "utf8"));
const setup = compileScript(descriptor, { id: "launcher-flow" });
const template = compileTemplate({ source: descriptor.template.content, id: "launcher-flow", filename: "App.vue",
  compilerOptions: { bindingMetadata: setup.bindings, isTS: true } });
assert.deepEqual(template.errors, []);
const script = (setup.content + "\n" + template.code)
  .replace(/import \{ invoke \} from "@tauri-apps\/api\/core";/, "const invoke = (...args) => globalThis.launcherTestInvoke(...args);")
  .replace(/import AppIcon from "\.\/AppIcon.vue";/, "const AppIcon = {};")
  .replace(/import ScreenExtension from "\.\/ScreenExtension.vue";/, "const ScreenExtension = {};")
  .replace(/import UpdateDialog from "\.\/UpdateDialog.vue";/, "const UpdateDialog = {};")
  .replace(/from ["']vue["']/g, `from ${JSON.stringify(import.meta.resolve("vue"))}`)
  .replace(/from "(\.\/[^".]+(?:-[^".]+)*)"/g, (_, relative) => `from ${JSON.stringify(new URL(`${relative}.ts`, source).href)}`);
const scratch = await mkdtemp(join(tmpdir(), "paneferry-launcher-flow-"));
const modulePath = join(scratch, "App.mjs");
await writeFile(modulePath, ts.transpileModule(script, { compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.ESNext } }).outputText);
const { default: Component, render } = await import(pathToFileURL(modulePath).href);
const markup = state => renderToString(h({ setup: () => state, render }));
after(() => rm(scratch, { recursive: true, force: true }));

const renderer = createRenderer({
  createComment: text => ({ text }),
  insert(node, parent) { parent.child = node; node.parent = parent; },
  remove(node) { delete node.parent.child; },
  parentNode: node => node.parent,
  nextSibling: () => null,
});
const endpoint = { peerId: "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa" };
const app = { id: "firefox", name: "Firefox", source: "desktop", description: "浏览器", icon_png: "Y2FjaGVkLWFwcC1pY29u" };
const session = (id, appId, display = 0, controlled = false) => ({ session_id: id, app_id: appId, display, controlled, backend: "native" });
const window = (id, sessionId = null, controlled = false) => ({ id, session_id: sessionId, controlled, name: "Firefox", title: "测试页面", minimized: false, window_id: 100, icon_png: "bGl2ZS13aW5kb3ctaWNvbg==" });
function storage() {
  const data = new Map([["lan-remoteapp.connection", JSON.stringify({ endpoint, renderScale: "auto" })]]);
  return { getItem: key => data.get(key) ?? null, setItem: (key, value) => data.set(key, value), removeItem: key => data.delete(key) };
}
function mount(saved, fixtures = {}) {
  const calls = [];
  const listeners = new Map();
  globalThis.localStorage = saved;
  globalThis.document = { hidden: fixtures.hidden ?? false,
    addEventListener: (type, callback) => listeners.set(type, callback),
    removeEventListener: (type, callback) => { if (listeners.get(type) === callback) listeners.delete(type); } };
  globalThis.window = { screen: {availWidth: 1470, availHeight: 837}, devicePixelRatio: fixtures.devicePixelRatio ?? 1,
    addEventListener: (type, callback) => listeners.set(type, callback), removeEventListener: type => listeners.delete(type) };
  globalThis.launcherTestInvoke = async (command, args) => {
    calls.push({ command, args });
    if (fixtures[command]) return fixtures[command](args);
    if (command === "list_apps") return { apps: [app], discovery_error: null };
    if (command === "list_sessions") return [session("remote", "firefox", 228)];
    if (command === "list_desktop_windows") return { windows: [], unavailable_reason: null };
    if (command === "list_desktop_monitors") return { monitors: [], unavailable_reason: null };
    if (command === "launch_app" || command === "resume_session") return { session_id: args.sessionId || "new", display: "228", pid: 123, message: "客户端已启动" };
    throw new Error(`unexpected command ${command}`);
  };
  const instance = renderer.createApp({ ...Component, render: () => null });
  const vm = instance.mount({});
  return { state: vm.$.setupState, calls, listeners, unmount: () => instance.unmount() };
}
async function settled(state) {
  for (let i = 0; i < 50; i++) {
    await new Promise(resolve => setImmediate(resolve));
    if (!state.busy) return;
  }
  assert.fail("launcher did not settle");
}
async function waitUntil(predicate, timeoutMs = 5000) {
  const deadline = Date.now() + timeoutMs;
  while (!predicate() && Date.now() < deadline)
    await new Promise(resolve => setTimeout(resolve, 25));
  assert.ok(predicate(), "launcher did not update after automatic startup polling");
}
const actions = mounted => mounted.calls.filter(c => c.command === "launch_app" || c.command === "resume_session");

function assertAddressOptions(html, field, open) {
  const details = [...html.matchAll(/<details\b([^>]*)>([\s\S]*?)<\/details>/g)]
    .find(([, , body]) => body.includes(`id="${field}"`));
  assert.ok(details, `${field} must be inside a disclosure`);
  assert.ok(details[2].includes("<summary>") && details[2].includes(`for="${field}"`));
  assert.equal(/\sopen(?:\s|=|$)/.test(details[1]), open, `${field} disclosure`);
}

test("local invitation renders only in the device panel, changes with the address and expires together", async t => {
  t.mock.timers.enable({ apis: ["setTimeout", "Date"] });
  const disk = storage();
  const writes = t.mock.method(disk, "setItem");
  const invitation = "synthetic_invitation-".repeat(50);
  const mounted = mount(disk, {
    local_lan_addresses: () => ["192.168.1.87:43100", "10.1.1.2:43100"],
    network_action: ({ body }) => body.op === "invite" ? { invitation } : { peers: [] },
  });
  try {
    const { state } = mounted;
    await settled(state);
    state.activePage = "devices";
    assert.ok(!(await markup(state)).includes("invite-box"));
    await state.inviteDevice();
    const html = await markup(state);
    assert.equal(state.inviteAddress, "192.168.1.87:43100");
    assertAddressOptions(html, "invite-address", false);
    assert.ok(html.includes("无需填写地址") && !html.includes("优先尝试"));
    assert.ok(state.inviteQr.path === pairingQr(invitation, state.inviteAddress, ["10.1.1.2:43100"]).path);
    assert.ok(html.includes('class="invite-qr"') && html.includes(state.inviteQr.path));
    assert.ok(html.includes('fill="#fff"') && html.includes('fill="#000"'));
    assert.ok(html.includes("10.1.1.2:43100") && html.includes("复制邀请码"));
    assert.ok(html.includes(invitation) && !html.includes("paneferry://"));
    const firstPath = state.inviteQr.path;
    state.inviteAddressOpen = true;
    assertAddressOptions(await markup(state), "invite-address", true);
    state.inviteAddress = "workstation.local";
    await nextTick();
    const custom = await markup(state);
    assert.ok(state.inviteQr.path !== firstPath && custom.includes(state.inviteQr.path));
    assert.ok(custom.includes("优先尝试 workstation.local"));
    state.inviteAddressOpen = false;
    state.inviteAddress = "bad:0";
    await nextTick();
    const invalid = await markup(state);
    assertAddressOptions(invalid, "invite-address", true);
    assert.ok(!invalid.includes("invite-qr") && invalid.includes("请填写有效的 IPv4"));
    state.inviteAddress = "";
    await nextTick();
    assert.ok((await markup(state)).includes("二维码仅包含邀请"));
    await state.inviteDevice();
    assertAddressOptions(await markup(state), "invite-address", false);
    assert.equal(state.inviteQr.path, firstPath);
    t.mock.timers.tick(300000);
    await nextTick();
    assert.equal(state.ownInvite, "");
    assert.equal(state.inviteQr, null);
    assert.ok(!(await markup(state)).includes("invite-box"));
    assert.ok(!writes.mock.calls.some(call => JSON.stringify(call.arguments).includes(invitation)));
    assert.ok(!JSON.stringify(mounted.calls).includes(invitation));
  } finally { mounted.unmount(); }
});

test("failed interface discovery still allows an invitation-only QR and manual clearing", async () => {
  const mounted = mount(storage(), {
    network_action: ({ body }) => body.op === "invite" ? { invitation: "fixture" } : { peers: [] },
  });
  try {
    const { state } = mounted;
    await settled(state);
    state.activePage = "devices";
    await state.inviteDevice();
    assert.equal(state.inviteAddress, "");
    const html = await markup(state);
    assertAddressOptions(html, "invite-address", false);
    assert.ok(html.includes("invite-qr") && html.includes("无需填写地址"));
    state.clearInvite();
    assert.equal(state.ownInvite, "");
    assert.equal(state.inviteQr, null);
    assert.ok(!(await markup(state)).includes("invite-box"));
  } finally { mounted.unmount(); }
});

test("pairing with just an invitation omits the address, retains retry guidance and never saves the code", async t => {
  const disk = storage();
  const writes = t.mock.method(disk, "setItem");
  const requests = [];
  const mounted = mount(disk, { network_action: ({ body }) => {
    if (body.op === "status") return { peers: [], discovered: [] };
    if (body.op === "discover") throw new Error("unsupported");
    requests.push(body);
    if (requests.length === 1) throw new Error("untrusted details");
    return { device_id: endpoint.peerId };
  } });
  try {
    const { state } = mounted;
    state.activePage = "devices";
    await settled(state);
    const initial = await markup(state);
    assert.match(initial, /仍可直接使用邀请码/);
    assertAddressOptions(initial, "pair-address", false);
    assert.ok(initial.includes("手动填写对方地址"));
    await state.pairDevice();
    assert.equal(requests.length, 0);
    state.pairCode = "  synthetic_fixture  ";
    state.pairAddress = " ";
    assert.match(await markup(state), /<button class="primary-action" type="submit">配对设备<\/button>/);
    await state.pairDevice();
    assert.deepEqual(requests, [{ op: "pair", invitation: "synthetic_fixture" }]);
    await state.readNetwork();
    const html = await markup(state);
    assertAddressOptions(html, "pair-address", true);
    assert.match(html, /自动连接未成功.*IP:42424.*五分钟/);
    assert.ok(!html.includes("untrusted details"));
    state.pairAddress = " 192.168.8.20:42424 ";
    await state.pairDevice();
    assert.deepEqual(requests[1], { op: "pair", invitation: "synthetic_fixture", address: "192.168.8.20:42424" });
    assert.equal(state.pairCode, "");
    assert.equal(state.pairAddress, "");
    assertAddressOptions(await markup(state), "pair-address", false);
    assert.match(await markup(state), /已双向配对/);
    assert.ok(!writes.mock.calls.some(call => JSON.stringify(call.arguments).includes("synthetic_fixture")));
  } finally { mounted.unmount(); }
});

test("manual address validation keeps the field visible until the user can correct or clear it", async () => {
  const mounted = mount(storage());
  try {
    const { state } = mounted;
    await settled(state);
    state.activePage = "devices";
    state.pairCode = "synthetic_fixture";
    state.pairAddress = "office.local:0";
    await nextTick();
    const invalid = await markup(state);
    assertAddressOptions(invalid, "pair-address", true);
    assert.match(invalid, /请填写有效的 IPv4/);
    await state.pairDevice();
    assert.ok(!mounted.calls.some(call => call.args?.body?.op === "pair"));
    state.pairAddress = "";
    await nextTick();
    assertAddressOptions(await markup(state), "pair-address", true);
    state.pairAddressOpen = false;
    state.pairAddress = "office.local:42424";
    await nextTick();
    assertAddressOptions(await markup(state), "pair-address", true);
    assert.equal(state.invalidPairAddress, false);
  } finally { mounted.unmount(); }
});

test("nearby hints use status and explicit discovery, never authorizing or updating a device on click", async () => {
  const paired = { device_id: endpoint.peerId, name: "Office", address: "10.0.0.7:42424", fingerprint: "0123456789abcdef", paired: true };
  const nearby = { device_id: "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb", name: "<Studio>", address: "10.0.0.8:42424", fingerprint: "ffeeddccbbaa9988", paired: false };
  const scan = Promise.withResolvers(), stale = Promise.withResolvers();
  let holdStatus = false, scans = 0;
  const mounted = mount(storage(), { network_action: ({ body }) => {
    if (body.op === "status") return holdStatus ? stale.promise : { peers: [], discovered: [paired] };
    if (body.op === "discover") return ++scans === 1 ? scan.promise : { discovered: [] };
    throw new Error("unexpected network operation");
  } });
  try {
    const { state, calls } = mounted;
    await settled(state);
    assert.equal(scans, 0);
    state.activePage = "devices";
    await nextTick();
    assert.equal(scans, 1);
    await state.refreshNearby();
    assert.equal(scans, 1, "no overlapping scans");
    assert.match(await markup(state), /已配对 · 附近在线/);
    holdStatus = true;
    const poll = state.readNetwork();
    scan.resolve({ discovered: [paired, nearby] });
    await settled(state);
    stale.resolve({ peers: [], discovered: [] });
    await poll;
    const html = await markup(state);
    assert.ok(html.includes("&lt;Studio&gt;") && html.includes("10.0.0.8:42424") && html.includes("ffeeddcc"));
    assert.ok(!html.includes(nearby.fingerprint) && html.includes("未配对") && html.includes("刷新附近"));
    state.useNearby(paired);
    assert.equal(state.pairAddress, "");
    assertAddressOptions(await markup(state), "pair-address", false);
    state.useNearby(nearby);
    assert.equal(state.pairAddress, nearby.address);
    assertAddressOptions(await markup(state), "pair-address", true);
    assert.equal(state.pairCode, "");
    assert.equal(state.nativePeers.length, 0);
    await state.refreshNearby();
    assert.equal(scans, 2);
    assert.equal(state.nearbyPeers.length, 0);
    assert.equal(state.pairAddress, nearby.address);
    assert.ok(calls.filter(c => c.command === "network_action").every(c => ["status", "discover"].includes(c.args.body.op)));
  } finally { mounted.unmount(); }
});

test("saved device selection restores after restart and applies its address before reading its apps", async () => {
  const disk = storage();
  const peer = { device_id: "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb", name: "Windows", address: "192.168.8.20:42424", connected: false, fingerprint: "public" };
  const network_action = ({ body }) => {
    if (body.op === "status") return { peers: [structuredClone(peer)] };
    if (body.op === "address") { peer.address = body.address; return { ok: true }; }
    throw new Error("unexpected network action");
  };
  let mounted = mount(disk, { network_action });
  try {
    await settled(mounted.state);
    mounted.state.connectionNames[peer.device_id] = "办公电脑";
    mounted.state.addressEdits[peer.device_id] = "10.0.0.20:42424";
    mounted.state.savePeerConnection(peer);
    assert.equal(mounted.state.savedConnections[0].name, "办公电脑");
  } finally { mounted.unmount(); }
  mounted = mount(disk, { network_action });
  try {
    await settled(mounted.state);
    assert.equal(mounted.state.addressEdits[peer.device_id], "10.0.0.20:42424");
    await mounted.state.changePeer({ target: { value: peer.device_id } });
    assert.equal(mounted.state.endpoint.peerId, peer.device_id);
    const update = mounted.calls.findIndex(c => c.command === "network_action" && c.args.body.op === "address");
    const read = mounted.calls.findIndex(c => c.command === "list_apps" && c.args.endpoint.peerId === peer.device_id);
    assert.ok(update >= 0 && read > update);
    assert.equal(peer.address, "10.0.0.20:42424");
    assert.equal(JSON.parse(disk.getItem("lan-remoteapp.connection")).endpoint.peerId, peer.device_id);
    mounted.state.removeSavedConnection(mounted.state.savedConnections[0]);
    assert.ok(!mounted.calls.some(c => c.args?.body?.op === "revoke" || c.command === "disconnect_device_windows"));
  } finally { mounted.unmount(); }
});

test("failed saved-address changes preserve selection and bookmarks; unpaired bookmarks cannot connect", async () => {
  const peer = { device_id: "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb", name: "Windows", address: "192.168.8.20:42424" };
  const mounted = mount(storage(), { network_action: ({ body }) => {
    if (body.op === "status") return { peers: [peer] };
    throw new Error("save failed");
  }});
  try {
    await settled(mounted.state);
    mounted.state.addressEdits[peer.device_id] = "10.0.0.20:42424";
    mounted.state.savePeerConnection(peer);
    const bookmark = mounted.state.savedConnections[0];
    await mounted.state.connectSaved(bookmark);
    assert.deepEqual(mounted.state.endpoint, endpoint);
    assert.match(mounted.state.savedConnectionError, /切换失败/);
    assert.equal(mounted.state.busy, false);
    assert.equal(mounted.state.pairing, false);
    assert.equal(mounted.state.savedConnections.length, 1);
    mounted.state.nativePeers = [];
    const previousCalls = mounted.calls.length;
    await mounted.state.connectSaved(bookmark);
    assert.equal(mounted.calls.length, previousCalls);
    assert.match(mounted.state.savedConnectionError, /重新配对/);
  } finally { mounted.unmount(); }
});

test("saved connection switching rejects overlapping selections and stale network status", async () => {
  const peer = { device_id: "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb", name: "Windows", address: "192.168.8.20:42424" };
  let holdStatus = false, finishStatus, finishAddress;
  const mounted = mount(storage(), { network_action: ({ body }) => {
    if (body.op === "status") return holdStatus ? new Promise(resolve => { finishStatus = () => resolve({ peers: [structuredClone(peer)] }); }) : { peers: [structuredClone(peer)] };
    if (body.op === "address") return new Promise(resolve => { finishAddress = () => resolve({ ok: true }); });
    throw new Error("unexpected action");
  }});
  try {
    await settled(mounted.state);
    holdStatus = true;
    const stale = mounted.state.readNetwork();
    const switching = mounted.state.connectSaved({ peerId: peer.device_id, name: "Windows", address: "10.0.0.20:42424" });
    await mounted.state.selectPeer({ ...peer, device_id: endpoint.peerId });
    finishAddress(); await switching;
    finishStatus(); await stale;
    assert.equal(mounted.state.endpoint.peerId, peer.device_id);
    assert.equal(mounted.state.nativePeers[0].address, "10.0.0.20:42424");
    assert.equal(mounted.state.switchingConnection, "");
  } finally { mounted.unmount(); }
});

test("a saved switch owns the whole address and inventory sequence without an idle gap", async () => {
  const peer = { device_id: "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb", name: "Office", address: "10.0.0.1:42424" };
  const address = Promise.withResolvers(), catalog = Promise.withResolvers();
  const mounted = mount(storage(), {
    network_action: ({ body }) => body.op === "address" ? address.promise : { peers: [peer] },
    list_apps: args => args.endpoint.peerId === peer.device_id ? catalog.promise : { apps: [app], discovery_error: null },
  });
  const { state, calls } = mounted;
  const changes = [];
  try {
    await settled(state);
    const stop = watch(() => state.busy, value => changes.push(value), { flush: "sync" });
    const switching = state.connectSaved({ peerId: peer.device_id, name: peer.name, address: "10.0.0.2:42424" });
    assert.equal(state.busy, true);
    assert.equal(state.catalogLoading, false);
    await state.refresh();
    address.resolve({ ok: true });
    await new Promise(resolve => setImmediate(resolve));
    assert.equal(state.switchingConnection, peer.device_id);
    assert.equal(state.catalogLoading, true);
    assert.equal(state.opening, false);
    assert.deepEqual(changes, [true], "even synchronous observers must not see an idle handoff");
    const before = calls.length;
    await state.load(true);
    await state.launch(app);
    await state.selectPeer({ ...peer, device_id: endpoint.peerId });
    assert.equal(calls.length, before);
    catalog.resolve({ apps: [app], discovery_error: null });
    await switching;
    stop();
    assert.deepEqual(changes, [true, false]);
    assert.equal(state.peersById.get(peer.device_id).address, "10.0.0.2:42424");
    assert.equal(state.appsById.get(app.id).name, app.name);
    assert.equal(state.endpoint.peerId, peer.device_id);
  } finally { mounted.unmount(); }
});

test("catalog and live refreshes keep display preferences available independently of an open action", async () => {
  let paused = false;
  const catalog = Promise.withResolvers(), runtime = Promise.withResolvers();
  const mounted = mount(storage(), {
    list_apps: () => paused ? catalog.promise : { apps: [app] },
    list_sessions: () => paused ? runtime.promise : [],
    set_picture_mode: () => undefined,
    set_video_color: () => undefined,
  });
  const { state } = mounted;
  try {
    await settled(state);
    paused = true;
    const reading = state.load(true);
    assert.equal(state.catalogLoading, true);
    assert.equal(state.runtimeLoading, false);
    assert.equal(state.opening, false);
    await state.savePictureMode({ target: { value: "source" } });
    assert.equal(state.pictureMode, "source");
    const live = state.refresh();
    assert.equal(state.runtimeLoading, true);
    catalog.resolve({ apps: [app] });
    await reading;
    assert.equal(state.busy, true, "catalog completion cannot release the live refresh");
    assert.equal(state.catalogBusy, false);
    assert.equal(state.catalogLoading, false);
    assert.equal(state.runtimeLoading, true);
    assert.equal(state.opening, false);
    await state.saveVideoColor({ target: { value: "444-atlas-v1" } });
    assert.equal(state.videoColor, "444-atlas-v1");
    runtime.resolve([session("connected", app.id, 228, true)]);
    await live;
    assert.equal(state.controlledCount, 1);
    assert.equal(state.busy, false);
  } finally { mounted.unmount(); }
});

test("hidden workbench suspends periodic probes and reconnects, then refreshes only live state once", async t => {
  t.mock.timers.enable({ apis: ["setTimeout", "setInterval"] });
  let offline = false;
  const mounted = mount(storage(), {
    list_sessions: () => {
      if (offline) throw { kind: "connection", message: "offline" };
      return [];
    },
  });
  const { calls, listeners, state } = mounted;
  const count = name => calls.filter(call => call.command === name).length;
  const visibility = hidden => { document.hidden = hidden; listeners.get("visibilitychange")(); };
  try {
    await settled(state);
    t.mock.timers.tick(5000);
    await settled(state);
    assert.equal(count("local_node_info"), 2);
    offline = true;
    await state.refresh();
    visibility(true);
    const before = calls.length;
    listeners.get("focus")();
    listeners.get("online")();
    t.mock.timers.tick(60000);
    await settled(state);
    assert.equal(calls.length, before);
    offline = false;
    visibility(false);
    listeners.get("focus")();
    visibility(false);
    await settled(state);
    for (const name of ["local_node_info", "network_action", "device_audio_status", "automatic_window_status", "list_sessions", "list_desktop_windows", "list_desktop_monitors"]) {
      assert.equal(calls.slice(before).filter(call => call.command === name).length, 1, name);
    }
    assert.equal(count("list_apps"), 1);
    t.mock.timers.tick(5000);
    await settled(state);
    assert.equal(count("local_node_info"), 4);
  } finally { mounted.unmount(); }
  assert.equal(listeners.size, 0);
  const after = calls.length;
  t.mock.timers.tick(60000);
  assert.equal(calls.length, after);
});

test("a workbench mounted hidden delays discovery until it is first shown", async t => {
  t.mock.timers.enable({ apis: ["setInterval"] });
  const mounted = mount(storage(), { hidden: true });
  try {
    t.mock.timers.tick(30000);
    await settled(mounted.state);
    assert.ok(mounted.calls.every(call => ["picture_mode", "video_color"].includes(call.command)));
    document.hidden = false;
    mounted.listeners.get("visibilitychange")();
    mounted.listeners.get("focus")();
    await settled(mounted.state);
    assert.equal(mounted.state.apps[0].id, app.id);
    assert.equal(mounted.calls.filter(call => call.command === "list_sessions").length, 1);
  } finally { mounted.unmount(); }
});

test("actual launcher restores cached apps at mount and only refreshes live metadata on focus", async () => {
  const saved = storage();
  let mounted = mount(saved);
  try {
    await settled(mounted.state);
    assert.equal(mounted.calls.filter(c => c.command === "list_apps").length, 1);
    await mounted.state.load();
    assert.equal(mounted.calls.filter(c => c.command === "list_apps").length, 1);
  } finally { mounted.unmount(); }
  mounted = mount(saved);
  try {
    assert.equal(mounted.state.apps[0].name, "Firefox", "cached list is visible before IPC completes");
    await settled(mounted.state);
    assert.equal(mounted.calls.filter(c => c.command === "list_apps").length, 0);
    mounted.listeners.get("focus")();
    await settled(mounted.state);
    assert.equal(mounted.calls.filter(c => c.command === "list_apps").length, 0);
    assert.equal(mounted.calls.filter(c => c.command === "list_sessions").length, 2);
    const runtimeReads = mounted.calls.filter(c => ["list_sessions", "list_desktop_windows", "list_desktop_monitors"].includes(c.command)).length;
    await mounted.state.load(true);
    assert.equal(mounted.calls.filter(c => c.command === "list_apps").length, 1);
    assert.equal(mounted.calls.filter(c => ["list_sessions", "list_desktop_windows", "list_desktop_monitors"].includes(c.command)).length, runtimeReads,
      "refreshing installed apps must not refresh sessions, windows or monitors");
  } finally { mounted.unmount(); }
  assert.equal(mounted.listeners.size, 0);
});

test("one connection action resumes sessions, takes over untouched windows, and never relaunches on resume failure", async () => {
  let failResume = false;
  const mounted = mount(storage(), {
    list_sessions: () => [session("owned", "window-owned"), session("remote", "firefox", 228), session("busy", "window-busy", 0, true)],
    list_desktop_windows: () => ({ windows: [window("window-owned", "owned"), window("window-new"), window("window-busy", "busy", true)], unavailable_reason: null }),
    resume_session: ({ sessionId }) => {
      if (failResume) throw new Error("会话已退出");
      return { session_id: sessionId, display: "0", pid: 123, message: "已启动宿主" };
    },
  });
  try {
    const { state } = mounted;
    await settled(state);
    assert.equal(state.runningConnections.length, 4);
    await state.connect(state.runningConnections.find(r => r.sessionId === "owned"));
    assert.equal(actions(mounted).at(-1).command, "resume_session");
    assert.equal(actions(mounted).at(-1).args.sessionId, "owned");
    assert.equal(actions(mounted).at(-1).args.appName, "Firefox");
    assert.equal(actions(mounted).at(-1).args.iconPng, "bGl2ZS13aW5kb3ctaWNvbg==");
    await state.connect(state.runningConnections.find(r => r.sessionId === "remote"));
    assert.equal(actions(mounted).at(-1).args.sessionId, "remote");
    assert.equal(actions(mounted).at(-1).args.appName, "Firefox");
    assert.equal(actions(mounted).at(-1).args.iconPng, "Y2FjaGVkLWFwcC1pY29u");
    await state.connect(state.runningConnections.find(r => r.appId === "window-new"));
    assert.equal(actions(mounted).at(-1).command, "launch_app");
    assert.equal(actions(mounted).at(-1).args.appId, "window-new");
    assert.equal(actions(mounted).at(-1).args.appName, "Firefox");
    assert.equal(actions(mounted).at(-1).args.iconPng, "bGl2ZS13aW5kb3ctaWNvbg==");
    const before = actions(mounted).length;
    await state.connect(state.runningConnections.find(r => r.sessionId === "busy"));
    assert.equal(actions(mounted).length, before);
    failResume = true;
    await state.connect(state.runningConnections.find(r => r.sessionId === "owned"));
    assert.equal(actions(mounted).length, before + 1);
    assert.equal(actions(mounted).at(-1).command, "resume_session");
    assert.match(state.error, /会话已退出/);
  } finally { mounted.unmount(); }
});

test("launching a cached application forwards its Ubuntu icon without scanning again", async () => {
  const saved = storage();
  const first = mount(saved);
  await settled(first.state);
  first.unmount();
  const mounted = mount(saved);
  try {
    await settled(mounted.state);
    await mounted.state.launch(mounted.state.apps[0]);
    assert.equal(actions(mounted).at(-1).args.appName, "Firefox");
    assert.equal(actions(mounted).at(-1).args.iconPng, "Y2FjaGVkLWFwcC1pY29u");
    assert.equal(mounted.calls.filter(c => c.command === "list_apps").length, 0);
  } finally { mounted.unmount(); }
});

test("ordinary startup ignores retired scaling preferences and Mac display density", async () => {
  for (const oldScale of ["auto", "2", "1"]) {
    const saved = storage();
    saved.setItem("lan-remoteapp.connection", JSON.stringify({endpoint, renderScale:oldScale, applicationScene:true}));
    const mounted = mount(saved, { devicePixelRatio:2,
      launch_app: () => { throw {message:"connection",retrySameRequest:true}; },
    });
    try {
      await settled(mounted.state);
      assert.equal(mounted.state.applicationScene, true, "migration preserves the remaining display preference");
      assert.equal(JSON.parse(saved.getItem("lan-remoteapp.connection")).renderScale, undefined);
      await mounted.state.launch(app);
      const retina = actions(mounted).at(-1).args;
      assert.equal(retina.renderScale, 1);
      globalThis.window.devicePixelRatio = 1;
      await mounted.state.launch(app);
      assert.equal(actions(mounted).at(-1).args.renderScale, 1);
      assert.equal(actions(mounted).at(-1).args.requestId, retina.requestId,
        "changing Mac density must not start a second request");
    } finally { mounted.unmount(); }
  }
});

test("optional scene canvas is bounded, retained on retries, and switches a detached external session", async () => {
  const mounted = mount(storage(), { devicePixelRatio: 2,
    list_sessions: () => [{...session("old", "wayland-root"), mode:"app"}],
    list_desktop_windows: () => ({windows:[{...window("wayland-root", "old"), application_scene:true}], unavailable_reason:null}),
    launch_app: () => { throw {message:"connection", retrySameRequest:true}; },
  });
  try {
    await settled(mounted.state);
    assert.equal(mounted.state.applicationScene, false);
    mounted.state.applicationScene = true;
    await mounted.state.connect(mounted.state.runningConnections[0]);
    const sent = actions(mounted).at(-1);
    assert.equal(sent.command, "launch_app");
    assert.deepEqual(sent.args.scene, {width:1470,height:797});
    await mounted.state.connect(mounted.state.runningConnections[0]);
    assert.equal(actions(mounted).at(-1).args.requestId, sent.args.requestId);
    globalThis.window.screen = {availWidth:7680,availHeight:4320};
    await mounted.state.connect(mounted.state.runningConnections[0]);
    const large = actions(mounted).at(-1).args;
    assert.ok(large.scene.width <= 4096 && large.scene.height <= 4096);
    assert.ok(large.scene.width * large.scene.height <= 8_000_000);
    assert.notEqual(large.requestId, sent.args.requestId);
  } finally { mounted.unmount(); }
});

test("the desktop and independent actions keep their own request IDs and presentation", async () => {
  const catalogApp = {...app, launch_modes:["desktop", "isolated"]};
  const mounted = mount(storage(), {
    list_apps: () => ({apps:[catalogApp], discovery_error:null}),
    list_sessions: () => [],
    list_desktop_windows: () => ({windows:[{...window("native-window"),app_id:app.id,application_scene:true}]}),
    launch_app: () => { throw {message:"connection", retrySameRequest:true}; },
  });
  try {
    await settled(mounted.state);
    mounted.state.applicationScene = true;
    await mounted.state.launch(catalogApp, "desktop");
    const desktop = actions(mounted).at(-1).args;
    assert.equal(desktop.launchMode, "desktop");
    assert.ok(desktop.scene);
    await mounted.state.launch(catalogApp, "isolated");
    const isolated = actions(mounted).at(-1).args;
    assert.equal(isolated.launchMode, "isolated");
    assert.equal(isolated.scene, null);
    assert.notEqual(isolated.requestId, desktop.requestId);
    await mounted.state.launch(catalogApp, "desktop");
    assert.equal(actions(mounted).at(-1).args.requestId, desktop.requestId);
  } finally { mounted.unmount(); }
});

test("the catalog reuses a connected original window and scene changes stay in desktop mode", async () => {
  const catalogApp = {...app, launch_modes:["desktop", "isolated"]};
  let controlled = true;
  const mounted = mount(storage(), {
    list_apps: () => ({apps:[catalogApp], discovery_error:null}),
    list_sessions: () => [
      {...session("original", app.id, 0, controlled), mode:"app", launch_mode:"desktop"},
      {...session("isolated", app.id, 228, true), mode:"app", launch_mode:"isolated"},
    ],
    list_desktop_windows: () => ({
      windows:[{...window("native-window", "original", controlled),app_id:app.id,application_scene:true}],
      unavailable_reason:null,
    }),
  });
  try {
    await settled(mounted.state);
    await mounted.state.launch(catalogApp, "desktop");
    assert.equal(actions(mounted).at(-1).command, "resume_session");
    assert.equal(actions(mounted).at(-1).args.sessionId, "original");
    await mounted.state.launch(catalogApp, "isolated");
    assert.equal(actions(mounted).at(-1).command, "launch_app");
    assert.equal(actions(mounted).at(-1).args.launchMode, "isolated");

    controlled = false;
    await mounted.state.refresh();
    mounted.state.applicationScene = true;
    await mounted.state.connect(mounted.state.runningConnections.find(row => row.sessionId === "original"));
    assert.equal(actions(mounted).at(-1).command, "launch_app");
    assert.equal(actions(mounted).at(-1).args.launchMode, "desktop");
    assert.ok(actions(mounted).at(-1).args.scene);
  } finally { mounted.unmount(); }
});

test("30/60 frame preference persists and reaches launch, resume and whole desktop without duplicating requests", async () => {
  const saved = storage();
  saved.setItem("lan-remoteapp.connection", JSON.stringify({endpoint, videoFPS:30}));
  let mounted = mount(saved, {
    launch_app: () => { throw {message:"connection", retrySameRequest:true}; },
    start_desktop: () => ({session_id:"screen",display:"0",pid:123,message:"started"}),
  });
  try {
    await settled(mounted.state);
    assert.equal(mounted.state.videoFPS, 30);
    await mounted.state.launch(app);
    const first = actions(mounted).at(-1).args;
    assert.equal(first.videoFps, 30);
    mounted.state.videoFPS = 60; mounted.state.save();
    await mounted.state.launch(app);
    assert.equal(actions(mounted).at(-1).args.videoFps, 60);
    assert.equal(actions(mounted).at(-1).args.requestId, first.requestId,
      "frame selection is a receiver option, not a second application launch");
    await mounted.state.resume("remote", "Firefox");
    assert.equal(actions(mounted).at(-1).args.videoFps, 60);
    await mounted.state.openDesktop({id:"DP-1",name:"Monitor",width:1920,height:1080,primary:true});
    assert.equal(mounted.calls.filter(c => c.command === "start_desktop").at(-1).args.videoFps, 60);
    mounted.state.videoFPS = 30; mounted.state.save();
  } finally { mounted.unmount(); }
  mounted = mount(saved);
  try { await settled(mounted.state); assert.equal(mounted.state.videoFPS, 30); }
  finally { mounted.unmount(); }
  for (const invalid of [undefined, 0, 90, "30", false]) {
    const old = storage();
    old.setItem("lan-remoteapp.connection", JSON.stringify({endpoint, videoFPS:invalid}));
    mounted = mount(old);
    try { await settled(mounted.state); assert.equal(mounted.state.videoFPS, 60); }
    finally { mounted.unmount(); }
  }
});

test("scene preference follows source capabilities while compatibility sessions resume normally", async () => {
  const supported = {...window("native-source"), application_scene:true};
  const compatibility = {...window("compat-source", "compat"), application_scene:false};
  const legacy = window("legacy-source");
  const mounted = mount(storage(), {
    list_sessions: () => [{...session("compat", "compat-source"), mode:"app"}],
    list_desktop_windows: () => ({windows:[supported, compatibility, legacy], unavailable_reason:null}),
  });
  try {
    await settled(mounted.state);
    mounted.state.applicationScene = true;
    await mounted.state.connect(mounted.state.runningConnections.find(row => row.appId === supported.id));
    assert.ok(actions(mounted).at(-1).args.scene, "an explicitly supported live source keeps the scene preference");
    await mounted.state.connect(mounted.state.runningConnections.find(row => row.appId === compatibility.id));
    assert.equal(actions(mounted).at(-1).command, "resume_session", "the preference must not switch an incompatible session");
    await mounted.state.connect(mounted.state.runningConnections.find(row => row.appId === legacy.id));
    assert.equal(actions(mounted).at(-1).args.scene, null, "a legacy publisher has not advertised scene support");
    assert.match(mounted.state.notice, /兼容窗口显示/);
    assert.equal(mounted.state.applicationScene, true, "compatibility does not disable the preference for other apps");
    await mounted.state.launch({...compatibility, id:"untouched-compat"});
    assert.equal(actions(mounted).at(-1).args.scene, null);
    mounted.state.applicationScene = false;
    await mounted.state.launch(supported);
    assert.equal(actions(mounted).at(-1).args.scene, null);
  } finally { mounted.unmount(); }
});

test("catalog entry uses only a unique verified live source for scene presentation", async () => {
  let windows = [{...window("native-root"), app_id:app.id, application_scene:true}];
  let remote = [];
  const mounted = mount(storage(), {
    list_sessions: () => remote,
    list_desktop_windows: () => ({windows, unavailable_reason:null}),
  });
  try {
    await settled(mounted.state);
    mounted.state.applicationScene = true;
    await mounted.state.launch(app);
    assert.ok(actions(mounted).at(-1).args.scene);
    const sceneRequest = actions(mounted).at(-1).args.requestId;
    windows = [{...window("compat-root"), app_id:app.id, application_scene:false}];
    await mounted.state.refresh();
    await mounted.state.launch(app);
    assert.equal(actions(mounted).at(-1).args.scene, null);
    assert.notEqual(actions(mounted).at(-1).args.requestId, sceneRequest);
    windows = [windows[0], {...window("other-root"), app_id:app.id, application_scene:true}];
    await mounted.state.refresh();
    await mounted.state.launch(app);
    assert.equal(actions(mounted).at(-1).args.scene, null, "multiple live windows must not be guessed from an app name");
    windows = [{...window("native-root"), app_id:app.id, application_scene:true}];
    remote = [{...session("private", app.id, 228), mode:"app"}];
    await mounted.state.refresh();
    await mounted.state.launch(app);
    assert.equal(actions(mounted).at(-1).args.scene, null, "an independent application session retains its presentation");
    windows = [];
    remote = [];
    await mounted.state.refresh();
    await mounted.state.launch(app);
    assert.equal(actions(mounted).at(-1).args.scene, null, "a new application has not advertised live scene support");
  } finally { mounted.unmount(); }
});

test("a slow launch shows starting, then becomes connectable without another launch", async () => {
  let windowCount = 0;
  let launched = false;
  const mounted = mount(storage(), {
    list_sessions: () => launched ? [{ ...session("slow", "firefox", 228), window_count: windowCount }] : [],
    launch_app: () => {
      launched = true;
      throw { message: "应用尚未产生窗口", retrySameRequest: true, code: "application_window_pending" };
    },
  });
  try {
    await settled(mounted.state);
    await mounted.state.launch(app);
    assert.equal(mounted.state.error, "");
    assert.match(mounted.state.notice, /Firefox启动中/);
    assert.equal(mounted.state.currentStarting.length, 1);
    assert.equal(mounted.state.runningConnections.length, 0);
    await mounted.state.launch(app);
    assert.equal(actions(mounted).filter(call => call.command === "launch_app").length, 1);
    windowCount = 1;
    await waitUntil(() => mounted.state.currentStarting.length === 0);
    assert.equal(mounted.state.currentStarting.length, 0);
    assert.equal(mounted.state.runningConnections[0].sessionId, "slow");
    assert.match(mounted.state.notice, /已出现窗口/);
    assert.ok(mounted.calls.filter(call => call.command === "list_sessions").length >= 3,
      "the launcher polled the remote session automatically");
    assert.equal(actions(mounted).filter(call => call.command === "launch_app").length, 1);
    await mounted.state.connect(mounted.state.runningConnections[0]);
    assert.equal(actions(mounted).at(-1).command, "resume_session");
  } finally { mounted.unmount(); }
});

test("a pending launch whose session exits stops claiming it is still starting", async () => {
  let present = true;
  const mounted = mount(storage(), {
    list_sessions: () => present ? [{ ...session("slow", "firefox", 228), window_count: 0 }] : [],
    launch_app: () => { throw { message: "等待窗口", retrySameRequest: true, code: "application_window_pending" }; },
  });
  try {
    await settled(mounted.state);
    await mounted.state.launch(app);
    present = false;
    await mounted.state.refresh();
    await mounted.state.refresh();
    assert.equal(mounted.state.currentStarting.length, 0);
    assert.match(mounted.state.error, /会话已结束/);
    assert.equal(mounted.state.notice, "");
    assert.equal(mounted.state.isStarting("firefox"), false);
  } finally { mounted.unmount(); }
});

test("a delayed window constraint failure stops startup polling without relaunching the app", async () => {
  let reason = null;
  const mounted = mount(storage(), {
    list_sessions: () => [{ ...session("slow", "firefox", 228), window_count: reason ? null : 0, unavailable_reason: reason }],
    launch_app: () => { throw { message: "等待窗口", retrySameRequest: true, code: "application_window_pending" }; },
  });
  try {
    await settled(mounted.state);
    await mounted.state.launch(app);
    assert.equal(mounted.state.currentStarting.length, 1);
    reason = "window_size_unavailable";
    await waitUntil(() => mounted.state.currentStarting.length === 0);
    assert.match(mounted.state.error, /尺寸约束/);
    assert.equal(mounted.state.notice, "");
    assert.equal(mounted.state.isStarting("firefox"), false);
    assert.equal(mounted.state.runningConnections.length, 0);
    assert.equal(actions(mounted).filter(call => call.command === "launch_app").length, 1);
  } finally { mounted.unmount(); }
});

test("whole desktop connects only the selected monitor and resumes its detached session", async () => {
  const monitors = [
    { id: "eDP-1", name: "内置屏幕", width: 2880, height: 1800, primary: true },
    { id: "HDMI-1", name: "外接屏幕", width: 1920, height: 1080, primary: false },
  ];
  let sessions = [];
  const mounted = mount(storage(), {
    list_desktop_monitors: () => ({ monitors, unavailable_reason: null }),
    list_sessions: () => sessions,
    start_desktop: ({ monitorId }) => {
      assert.equal(monitorId, "HDMI-1");
      sessions = [{ ...session("screen-session", "screen-HDMI-1"), mode: "desktop", monitor_id: monitorId, window_count: 1 }];
      return { session_id: "screen-session", display: "0", pid: 123, message: "已连接桌面" };
    },
  });
  try {
    await settled(mounted.state);
    assert.deepEqual(mounted.state.desktopMonitors.map(monitor => monitor.id), ["eDP-1", "HDMI-1"]);
    await mounted.state.openDesktop(monitors[1]);
    assert.equal(mounted.calls.filter(call => call.command === "start_desktop").length, 1);
    assert.equal(mounted.state.runningConnections.length, 0);
    await mounted.state.openDesktop(monitors[1]);
    assert.equal(mounted.calls.filter(call => call.command === "start_desktop").length, 1);
    assert.equal(mounted.calls.filter(call => call.command === "resume_session").at(-1).args.sessionId, "screen-session");
  } finally { mounted.unmount(); }
});

test("catalog failures do not block live sessions; late metadata from a previous host is ignored", async () => {
  let rejectWindows;
  let deferWindows = false;
  const mounted = mount(storage(), {
    list_apps: () => { throw new Error("应用发现失败"); },
    list_desktop_windows: () => deferWindows ? new Promise((_, reject) => { rejectWindows = reject; }) : { windows: [], unavailable_reason: null },
  });
  try {
    const { state } = mounted;
    await settled(state);
    assert.equal(state.catalogCurrent, false);
    assert.equal(state.runtimeCurrent, true);
    await state.connect(state.runningConnections[0]);
    assert.equal(actions(mounted).at(-1).command, "resume_session");
    deferWindows = true;
    const pending = state.refresh();
    state.endpoint = { ...endpoint, peerId: "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb" };
    await nextTick();
    rejectWindows(new Error("old host offline"));
    await pending;
    assert.equal(state.windowWarning, "");
    assert.equal(state.sessionWarning, "");
    assert.equal(state.runningConnections.length, 0);
  } finally { mounted.unmount(); }
});

test("focus refresh never swallows the first connection click or overwrites newer connection state", async () => {
  const now = Date.now;
  let defer = false;
  let controlled = false;
  const replies = [];
  const mounted = mount(storage(), {
    list_sessions: () => defer ? new Promise(resolve => replies.push(() => resolve([session("remote", "firefox", 228)]))) : [session("remote", "firefox", 228, controlled)],
    list_desktop_windows: () => defer ? new Promise(resolve => replies.push(() => resolve({ windows: [], unavailable_reason: null }))) : { windows: [], unavailable_reason: null },
  });
  try {
    const { state } = mounted;
    await settled(state);
    const later = now() + 6000;
    Date.now = () => later;
    defer = true;
    state.onFocus();
    state.onFocus();
    assert.equal(state.busy, false, "background metadata must leave the Connect action available");
    assert.equal(replies.length, 2, "duplicate focus events share one pending metadata read");
    defer = false;
    controlled = true;
    await state.connect(state.runningConnections[0]);
    assert.equal(actions(mounted).length, 1);
    assert.equal(actions(mounted)[0].command, "resume_session");
    assert.equal(state.runningConnections[0].controlled, true);
    for (const reply of replies) reply();
    await settled(state);
    assert.equal(state.runningConnections[0].controlled, true, "late pre-connection metadata must not replace the new status");
  } finally {
    Date.now = now;
    for (const reply of replies) reply();
    mounted.unmount();
  }
});

test("network restoration recovers metadata without replaying app operations", async () => {
  let phase = "online";
  function requireConnection() {
    if (phase === "offline") throw { kind: "connection", message: "设备网络离线" };
    if (phase === "authentication") throw { kind: "pairing_required", message: "设备已解除配对，请重新配对" };
  }
  const mounted = mount(storage(), {
    list_sessions: () => { requireConnection(); return [session("remote", "firefox", 228)]; },
    list_desktop_windows: () => { requireConnection(); return { windows: [], unavailable_reason: null }; },
    resume_session: () => { requireConnection(); return { session_id: "remote", pid: 123, message: "客户端已启动" }; },
  });
  try {
    const { state } = mounted;
    await settled(state);
    phase = "offline";
    await state.refresh();
    assert.match(state.windowWarning, /设备网络离线/);
    assert.equal(state.apps[0].name, "Firefox");
    phase = "authentication";
    await state.refresh();
    assert.match(state.sessionWarning, /设备已解除配对/);
    assert.doesNotMatch(state.windowWarning, /object Object/);
    await state.connect(state.runningConnections[0]);
    assert.match(state.error, /设备已解除配对/);
    phase = "online";
    mounted.listeners.get("online")();
    await settled(state);
    assert.equal(state.error, "");
    assert.equal(state.sessionWarning, "");
    assert.equal(state.windowWarning, "");
    assert.equal(actions(mounted).length, 1, "online event must not replay the failed resume");
    assert.equal(state.runningConnections[0].sessionId, "remote");
    assert.equal(mounted.calls.filter(c => c.command === "list_apps").length, 1);
    assert.equal(actions(mounted).length, 1);
  } finally { mounted.unmount(); }
  assert.equal(mounted.listeners.size, 0);
});

test("a stuck previous connection cannot block network recovery", async () => {
  for (const recovery of ["online"]) {
    let stalled = false;
    const rejectOld = [];
    const mounted = mount(storage(), {
      list_sessions: () => stalled ? new Promise((_, reject) => rejectOld.push(reject)) : [session("remote", "firefox", 228)],
      list_desktop_windows: () => stalled ? new Promise((_, reject) => rejectOld.push(reject)) : { windows: [], unavailable_reason: null },
      });
    try {
      await settled(mounted.state);
      stalled = true;
      mounted.state.onFocus();
      assert.equal(rejectOld.length, 2);
      stalled = false;
      mounted.listeners.get(recovery)();
      await settled(mounted.state);
      assert.equal(mounted.calls.filter(c => c.command === "list_sessions").length, 3);
      for (const reject of rejectOld) reject({ kind: "connection", message: "old connection failed" });
      await settled(mounted.state);
      assert.equal(mounted.state.windowWarning, "");
      assert.equal(mounted.state.sessionWarning, "");
      assert.equal(actions(mounted).length, 0);
    } finally {
      for (const reject of rejectOld) reject(new Error("test cleanup"));
      mounted.unmount();
    }
  }
});

test("metadata reconnects with bounded backoff without clicks, catalog scans or repeated app operations", async () => {
  const originalSet = globalThis.setTimeout, originalClear = globalThis.clearTimeout;
  const timers = new Map(); let sequence = 0, offline = false, auth = false;
  globalThis.setTimeout = (callback, delay) => { const id = ++sequence; timers.set(id, {callback, delay}); return id; };
  globalThis.clearTimeout = id => timers.delete(id);
  function requireConnection() {
    if (auth) throw { kind: "pairing_required", message: "设备授权已失效" };
    if (offline) throw { kind: "connection", message: "network offline" };
  }
  const mounted = mount(storage(), {
    list_sessions: () => { requireConnection(); return [session("remote", "firefox", 228)]; },
    list_desktop_windows: () => { requireConnection(); return { windows: [], unavailable_reason: null }; },
  });
  try {
    await settled(mounted.state);
    offline = true; await mounted.state.refresh();
    for (const delay of [1000, 2000, 4000, 8000, 15000, 15000]) {
      assert.equal(timers.size, 1);
      const [id, timer] = [...timers][0]; timers.delete(id);
      assert.equal(timer.delay, delay); timer.callback(); await settled(mounted.state);
    }
    assert.match(mounted.state.notice, /自动重连/);
    offline = false;
    const [id, timer] = [...timers][0]; timers.delete(id); timer.callback(); await settled(mounted.state);
    assert.equal(timers.size, 0);
    assert.equal(mounted.state.windowWarning, "");
    assert.match(mounted.state.notice, /自动恢复/);
    assert.equal(actions(mounted).length, 0);
    assert.equal(mounted.calls.filter(c => c.command === "list_apps").length, 1);
    auth = true; await mounted.state.refresh();
    assert.equal(timers.size, 0, "revoked pairing must stop automatic retries");
    auth = false; offline = true; await mounted.state.refresh();
    assert.equal(timers.size, 1);
    mounted.state.endpoint = { ...endpoint, peerId: "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb" }; await nextTick();
    assert.equal(timers.size, 0, "changing endpoint must cancel recovery of the previous device");
  } finally {
    mounted.unmount(); globalThis.setTimeout = originalSet; globalThis.clearTimeout = originalClear;
  }
});

test("legacy connection settings cannot become a paired device or trigger connection", async () => {
  const saved = storage();
  saved.setItem("lan-remoteapp.connection", JSON.stringify({endpoint:{host:"ubuntu",user:"alice",port:22},renderScale:"2"}));
  saved.setItem("lan-remoteapp.devices", JSON.stringify([{host:"ubuntu",user:"alice",port:22}]));
  const mounted = mount(saved);
  try {
    await settled(mounted.state);
    assert.equal(mounted.state.valid, false);
    assert.equal(mounted.state.renderScale, undefined);
    assert.equal(saved.getItem("lan-remoteapp.devices"), null);
    assert.doesNotMatch(saved.getItem("lan-remoteapp.connection"), /host|user|port/);
    assert.equal(mounted.calls.filter(c => ["list_apps","list_sessions","list_desktop_windows"].includes(c.command)).length, 0);
  } finally { mounted.unmount(); }
});

test("menu navigation preserves the active device, app search, display preference and live sessions", async () => {
  const peer = { device_id: endpoint.peerId, name: "Ubuntu", address: "10.0.1.66:42424", fingerprint: "test", connected: true };
  const mounted = mount(storage(), {
    network_action: ({ body }) => body.op === "discover" ? { discovered: [] } : { peers: [peer] },
    local_node_info: () => ({ name: "Mac", sharing_enabled: true, permissions: { screen_recording: true, accessibility: true } }),
  });
  try {
    const { state } = mounted;
    await settled(state);
    state.search = "fire";
    state.applicationScene = true;
    state.pairAddress = "192.168.1.20:42424";
    const calls = mounted.calls.length;
    for (const page of ["devices", "sharing", "display", "history", "apps"]) {
      state.activePage = page;
      await nextTick();
      assert.equal(state.currentPage.id, page);
      assert.equal(state.selectedPeer.device_id, endpoint.peerId);
      assert.equal(state.filtered[0].name, "Firefox");
      assert.equal(state.applicationScene, true);
      assert.equal(state.pairAddress, "192.168.1.20:42424");
      assert.equal(state.runningConnections[0].sessionId, "remote");
    }
    assert.deepEqual(mounted.calls.slice(calls), [{ command: "network_action", args: { body: { op: "discover" } } }],
      "only the devices page probes the LAN, without reconnecting, rescanning apps or changing sharing");
    await state.launch(state.installed[0]);
    assert.equal(actions(mounted).at(-1).args.renderScale, 1);
    assert.equal(actions(mounted).at(-1).args.endpoint.peerId, endpoint.peerId);
  } finally { mounted.unmount(); }
});

test("workspace favorites never launch apps, recent entries follow successful operations and shortcuts stay device-scoped", async () => {
  const disk = storage();
  const mounted = mount(disk);
  try {
    const state = mounted.state;
    await settled(state);
    const count = mounted.calls.length;
    state.toggleFavorite(state.apps[0]);
    assert.equal(mounted.calls.length, count, "favoriting is a local UI preference");
    assert.equal(state.favoriteApps[0].id, "firefox");
    await state.launch(state.apps[0]);
    assert.equal(state.recentApps[0].id, "firefox");
    assert.equal(state.quickApps.length, 1, "favorite and recent entries must not duplicate a tile");
    state.catalogView = "favorites";
    assert.equal(state.catalogApps[0].id, "firefox");
    state.search = "no match";
    assert.equal(state.quickApps.length, 0);
    state.search = "";
    state.endpoint = { peerId: "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb" };
    await nextTick();
    assert.equal(state.favoriteApps.length, 0);
    assert.equal(state.recentApps.length, 0);
    assert.equal(state.catalogView, "all");
    state.endpoint = endpoint;
    await nextTick();
    assert.equal(state.favoriteApps.length, 1);
    state.apps = [];
    assert.equal(state.quickApps.length, 0, "removed catalogue entries are never offered as stale launch targets");
  } finally { mounted.unmount(); }
  const reopened = mount(disk);
  try {
    await settled(reopened.state);
    assert.equal(reopened.state.favoriteApps[0].id, "firefox");
    assert.equal(reopened.state.recentApps[0].id, "firefox");
  } finally { reopened.unmount(); }
});

test("resuming a live window remembers its stable application, while failed launches create no recent entry", async () => {
  const mounted = mount(storage(), {
    list_desktop_windows: () => ({ windows: [{ ...window("window-live", "remote"), app_id: "firefox", application_key: "firefox" }], unavailable_reason: null }),
    launch_app: () => { throw { kind: "remote", message: "launch refused" }; },
  });
  try {
    const state = mounted.state;
    await settled(state);
    await state.launch(state.apps[0]);
    assert.equal(state.recentApps.length, 0);
    await state.connect(state.runningConnections[0]);
    assert.equal(state.recentApps[0].id, "firefox");
    assert.equal(actions(mounted).at(-1).command, "resume_session");
  } finally { mounted.unmount(); }
});

test("device actions return to the workspace and keep catalogs and connection records associated with each peer", async () => {
  const peers = [
    { device_id: endpoint.peerId, name: "Ubuntu", address: "10.0.1.66:42424", fingerprint: "first", connected: true },
    { device_id: "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb", name: "Ubuntu", address: "10.0.1.67:42424", fingerprint: "second", connected: false },
  ];
  const mounted = mount(storage(), {
    network_action: () => ({ peers }),
    list_apps: ({ endpoint: target }) => ({ apps: [{ ...app, name: target.peerId === peers[0].device_id ? "Firefox" : "Files" }], discovery_error: null }),
    list_sessions: ({ endpoint: target }) => [session(target.peerId, "firefox", 228)],
  });
  try {
    const { state } = mounted;
    await settled(state);
    await state.launch(state.apps[0]);
    state.activePage = "devices";
    await state.selectPeer(peers[1]);
    assert.equal(state.activePage, "apps");
    assert.equal(state.selectedPeer.address, peers[1].address, "same display names must not alias devices");
    assert.equal(state.apps[0].name, "Files");
    assert.equal(state.runningConnections[0].sessionId, peers[1].device_id);
    await state.launch(state.apps[0]);
    assert.equal(actions(mounted).at(-1).args.endpoint.peerId, peers[1].device_id);
    assert.deepEqual(state.launches.map(entry => entry.peerId), [peers[1].device_id, peers[0].device_id]);
    await state.changePeer({ target: { value: peers[0].device_id } });
    assert.equal(state.apps[0].name, "Firefox");
    assert.equal(state.runningConnections[0].sessionId, peers[0].device_id);
    assert.equal(mounted.calls.filter(call => call.command === "list_apps").length, 2, "returning to a device reuses its own catalog");
    assert.equal(state.launches.length, 2, "switching devices preserves the session's connection history");
  } finally { mounted.unmount(); }
});

const macNode = (screen_recording, accessibility) => ({
  device_id: "local", platform: "macos", name: "Mac", sharing_enabled: true,
  permissions: { screen_recording, accessibility },
});

test("returning from a permission request refreshes once, never from a five-second poll", async t => {
  t.mock.timers.enable({ apis: ["setInterval", "Date"] });
  const request = Promise.withResolvers(), refresh = Promise.withResolvers();
  const mounted = mount(storage(), {
    local_node_info: () => macNode(false, false),
    request_local_permissions: () => request.promise,
    refresh_local_permissions: () => refresh.promise,
  });
  const { state, calls, listeners } = mounted;
  const focus = listeners.get("focus");
  const count = name => calls.filter(call => call.command === name).length;
  try {
    await settled(state);
    focus();
    const requesting = state.requestPermissions();
    focus();
    assert.equal(count("request_local_permissions"), 1);
    assert.equal(count("refresh_local_permissions"), 0, "ordinary focus and a busy prompt must not restart the node");
    request.resolve(macNode(false, true));
    await requesting;
    t.mock.timers.tick(5000);
    await settled(state);
    assert.equal(count("local_node_info"), 2);
    assert.equal(count("refresh_local_permissions"), 0, "polling must neither refresh nor consume the pending request");
    focus();
    focus();
    assert.equal(state.localBusy, true);
    assert.equal(count("refresh_local_permissions"), 1);
    t.mock.timers.tick(5000);
    assert.equal(count("local_node_info"), 2, "the poll cannot race the restart");
    refresh.resolve(macNode(true, true));
    await settled(state);
    assert.equal(state.localNode.permissions.screen_recording, true);
    assert.equal(state.localBusy, false);
    t.mock.timers.tick(5000);
    await settled(state);
    focus();
    assert.equal(count("refresh_local_permissions"), 1, "a later negative poll cannot re-arm a consumed request");
  } finally { mounted.unmount(); }
});

test("negative permission checks do not loop on focus bounce, and a new request respects the cooldown", async t => {
  t.mock.timers.enable({ apis: ["Date"] });
  const denied = () => macNode(false, true);
  const mounted = mount(storage(), {
    local_node_info: denied, request_local_permissions: denied, refresh_local_permissions: denied,
  });
  const { state, calls, listeners } = mounted;
  const focus = listeners.get("focus");
  const refreshes = () => calls.filter(call => call.command === "refresh_local_permissions").length;
  try {
    await settled(state);
    await state.requestPermissions();
    focus();
    await settled(state);
    focus();
    assert.equal(refreshes(), 1);
    await state.requestPermissions();
    focus();
    assert.equal(refreshes(), 1, "focus immediately after a refresh is ignored");
    t.mock.timers.tick(2000);
    focus();
    await settled(state);
    assert.equal(refreshes(), 2);
    t.mock.timers.tick(2000);
    focus();
    assert.equal(refreshes(), 2);
  } finally { mounted.unmount(); }
});

test("the manual permission button checks Accessibility alone and a stale poll cannot undo it", async () => {
  const old = Promise.withResolvers();
  let delayed = false;
  const mounted = mount(storage(), {
    local_node_info: () => delayed ? old.promise : macNode(true, false),
    request_local_permissions: () => macNode(true, false),
    refresh_local_permissions: () => macNode(true, true),
  });
  const { state, calls, listeners } = mounted;
  const refreshes = () => calls.filter(call => call.command === "refresh_local_permissions").length;
  try {
    await settled(state);
    state.activePage = "sharing";
    await state.requestPermissions();
    listeners.get("focus")();
    await settled(state);
    assert.equal(refreshes(), 0, "Screen Recording is already granted");
    const html = await markup(state);
    assert.match(html, /允许共享所需权限<\/button>.*重新检测权限<\/button>.*显示共享组件<\/button>/s);
    // Invoke the handler bound to the actual button in the compiled template.
    let check;
    function findButton(node) {
      if (node?.type === "button" && node.children === "重新检测权限") check = node.props.onClick;
      if (Array.isArray(node?.children)) node.children.forEach(findButton);
    }
    await renderToString(h({ setup: () => state, render(...args) {
      const tree = render(...args);
      findButton(tree);
      return tree;
    }}));
    delayed = true;
    const poll = state.readLocal();
    await check();
    old.resolve(macNode(true, false));
    await poll;
    assert.equal(refreshes(), 1);
    assert.equal(state.localNode.permissions.accessibility, true);
    assert.doesNotMatch(await markup(state), /重新检测权限|允许共享所需权限/);
  } finally { mounted.unmount(); }
});

test("a late sharing-status poll cannot undo a completed stop-sharing result", async () => {
  const node = { device_id: "local", name: "Mac", sharing_enabled: true,
    permissions: { screen_recording: true, accessibility: true } };
  let resolvePoll;
  let delayed = false;
  const mounted = mount(storage(), {
    local_node_info: () => delayed ? new Promise(resolve => { resolvePoll = resolve; }) : node,
    set_local_sharing: ({ enabled }) => ({ ...node, sharing_enabled: enabled }),
  });
  try {
    const { state } = mounted;
    await settled(state);
    delayed = true;
    const oldPoll = state.readLocal();
    await state.toggleSharing();
    assert.equal(state.localNode.sharing_enabled, false);
    resolvePoll(node);
    await oldPoll;
    assert.equal(state.localNode.sharing_enabled, false, "stale read must not say sharing is enabled after stopping it");
    await state.toggleSharing();
    assert.equal(mounted.calls.filter(call => call.command === "set_local_sharing").at(-1).args.enabled, true,
      "the next click must enable sharing, not send a second stop based on stale state");
  } finally { mounted.unmount(); }
});

test("Linux imports saved names and addresses without issuing pairing or address changes", async () => {
  const disk = storage();
  const peer = { device_id: endpoint.peerId, name: "Ubuntu", address: "192.168.8.20:42424", connected: true };
  const bookmark = { peerId: peer.device_id, name: "办公电脑", address: "10.0.0.20:42424" };
  const fixtures = { network_action: () => ({ peers: [peer] }), local_node_info: () => ({
    device_id: "local", platform: "linux", name: "Ubuntu", sharing_enabled: false, legacy_saved_connections: [bookmark],
  }) };
  let mounted = mount(disk, fixtures);
  try {
    await settled(mounted.state);
    assert.deepEqual(mounted.state.savedConnections, [bookmark]);
    assert.equal(mounted.state.peerLabel(peer), bookmark.name);
    assert.equal(mounted.state.connectionNames[peer.device_id], bookmark.name);
    assert.equal(mounted.state.addressEdits[peer.device_id], bookmark.address);
    assert.ok(mounted.calls.filter(call => call.command === "network_action").every(call => call.args.body.op === "status"));
    mounted.state.removeSavedConnection(bookmark);
  } finally { mounted.unmount(); }
  mounted = mount(disk, fixtures);
  try {
    await settled(mounted.state);
    assert.deepEqual(mounted.state.savedConnections, []);
  } finally { mounted.unmount(); }
});

test("Linux imports its legacy scene preference only before shared UI preferences exist", async () => {
  const disk = storage(); disk.removeItem("lan-remoteapp.connection");
  const node = { device_id: "local", name: "Ubuntu", platform: "linux", sharing_enabled: false,
    launcher_defaults: { applicationScene: true } };
  let mounted = mount(disk, { local_node_info: () => node });
  try {
    await settled(mounted.state);
    assert.equal(mounted.state.applicationScene, true);
    mounted.state.applicationScene = false; mounted.state.videoFPS = 30; mounted.state.save();
    await mounted.state.readLocal();
    assert.equal(mounted.state.applicationScene, false, "status polling must not reapply migrated defaults");
  } finally { mounted.unmount(); }
  mounted = mount(disk, { local_node_info: () => node });
  try {
    await settled(mounted.state);
    assert.equal(mounted.state.applicationScene, false);
    assert.equal(mounted.state.videoFPS, 30);
  } finally { mounted.unmount(); }
});

test("sharing mutation excludes concurrent polls and duplicate clicks until confirmed", async () => {
  const node = { device_id: "local", name: "Mac", sharing_enabled: true,
    permissions: { screen_recording: true, accessibility: true } };
  let finish;
  const mounted = mount(storage(), {
    local_node_info: () => node,
    set_local_sharing: () => new Promise(resolve => { finish = resolve; }),
  });
  try {
    const { state } = mounted;
    await settled(state);
    const reads = mounted.calls.filter(call => call.command === "local_node_info").length;
    const stopping = state.toggleSharing();
    await state.readLocal();
    void state.toggleSharing();
    assert.equal(mounted.calls.filter(call => call.command === "local_node_info").length, reads);
    assert.equal(mounted.calls.filter(call => call.command === "set_local_sharing").length, 1);
    finish({ ...node, sharing_enabled: false });
    await stopping;
    assert.equal(state.localBusy, false);
    assert.equal(state.localNode.sharing_enabled, false);
  } finally { mounted.unmount(); }
});

test("application-scoped automatic rules allow two all rules and propagate the stable identity on manual connect", async () => {
  const status = {rules: [], connectedApplications: ["firefox", "idea"], warning: ""};
  const mounted = mount(storage(), {
    list_desktop_windows: () => ({windows: [{...window("window-live"), application_key:"firefox"}], unavailable_reason:null}),
    automatic_window_status: () => structuredClone(status),
    set_automatic_window_rule: ({preference}) => {
      status.rules = status.rules.filter(p => p.applicationKey !== preference.applicationKey);
      status.rules.push(preference);
      return structuredClone(status);
    },
  });
  try {
    await settled(mounted.state);
    const state = mounted.state;
    state.apps.push({id:"idea", name:"IDEA", source:"desktop", description:""});
    state.automaticApp = "firefox";
    await state.saveAutomatic({mode:"all", applications:[]});
    state.automaticApp = "idea";
    await state.saveAutomatic({mode:"all", applications:[]});
    assert.deepEqual(status.rules.map(p => [p.applicationKey, p.rule.mode]), [["firefox","all"],["idea","all"]]);
    assert.ok(status.rules.every(p => p.peerId === endpoint.peerId));
    await state.connect(state.runningConnections.find(row => row.appId === "window-live"));
    assert.equal(actions(mounted).at(-1).args.applicationKey, "firefox");
    assert.equal(actions(mounted).at(-1).args.appId, "window-live");
  } finally { mounted.unmount(); }
});

test("obsolete automatic sources cannot be enabled and their saved rule can still be disabled", async () => {
  const rule = {peerId:endpoint.peerId, applicationKey:"old", name:"Firefox（现有窗口）", rule:{mode:"all", applications:[]}};
  const mounted = mount(storage(), {
    list_apps: () => ({apps:[app, {...app, id:"old", name:rule.name, unavailable_reason:"原进程已退出"}], discovery_error:null}),
    automatic_window_status: () => ({rules:[rule], connectedApplications:["firefox"], warning:""}),
    set_automatic_window_rule: ({preference}) => ({rules:[preference], connectedApplications:["firefox"], warning:""}),
  });
  try {
    await settled(mounted.state);
    const state = mounted.state;
    await state.readAutomatic();
    assert.equal(state.automaticKey, "firefox");
    state.automaticApp = "old";
    assert.equal(state.automaticUnavailable, "原进程已退出");
    await state.saveAutomatic({mode:"all", applications:[]});
    assert.equal(mounted.calls.filter(c => c.command === "set_automatic_window_rule").length, 0);
    await state.saveAutomatic({mode:"off", applications:[]});
    assert.equal(mounted.calls.find(c => c.command === "set_automatic_window_rule").args.preference.rule.mode, "off");
  } finally { mounted.unmount(); }
});

test("an automatic-rule save finishing after device selection cannot overwrite the new device settings", async () => {
  let finish;
  const mounted = mount(storage(), {
    automatic_window_status: () => ({rules: [], connectedApplications: [], warning:""}),
    set_automatic_window_rule: ({preference}) => new Promise(resolve => { finish = () => resolve({rules:[preference], connectedApplications:[], warning:""}); }),
  });
  try {
    await settled(mounted.state);
    const saving = mounted.state.saveAutomatic({mode:"all", applications:[]});
    mounted.state.endpoint = {peerId:"bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb"};
    await nextTick();
    finish(); await saving;
    assert.equal(mounted.state.automaticStatus.rules.length, 0);
    assert.equal(mounted.state.automaticSaving, false);
  } finally { mounted.unmount(); }
});

test("device takeover works with no app catalogue or connected anchor and preserves app rules", async () => {
  const rule = {peerId:endpoint.peerId, applicationKey:"idea", name:"IDEA", rule:{mode:"selected", applications:["chooser"]}};
  let status = {rules:[rule], connectedApplications:[], warning:"", takeoverEnabled:false, managedWindows:0};
  const mounted = mount(storage(), {
    list_apps: () => ({apps:[], discovery_error:null}),
    list_sessions: () => [],
    automatic_window_status: () => structuredClone(status),
    set_device_window_takeover: args => { status.takeoverEnabled=args.enabled; return structuredClone(status); },
    disconnect_device_windows: () => { status.takeoverEnabled=false; return structuredClone(status); },
  });
  try {
    await settled(mounted.state);
    const state=mounted.state;
    state.videoFPS=30;
    await state.deviceWindowAction();
    assert.equal(state.automaticStatus.takeoverEnabled, true);
    assert.deepEqual(mounted.calls.find(c=>c.command==='set_device_window_takeover').args, {endpoint,enabled:true,videoFps:30});
    await state.saveAutomatic({mode:"off",applications:[]});
    assert.equal(mounted.calls.filter(c=>c.command==='set_automatic_window_rule').length,0);
    await state.deviceWindowAction();
    assert.equal(state.automaticStatus.takeoverEnabled, false);
    assert.deepEqual(state.automaticStatus.rules,[rule]);
    await state.deviceWindowAction(true);
    assert.deepEqual(mounted.calls.find(c=>c.command==='disconnect_device_windows').args,{endpoint});
  } finally {mounted.unmount();}
});

test("device takeover handles failed saves and stale responses after changing device", async () => {
  let finish, fail=true;
  const mounted=mount(storage(), {
    automatic_window_status:()=>({rules:[],connectedApplications:[],warning:'',takeoverEnabled:false,managedWindows:0}),
    set_device_window_takeover:()=>{if(fail) throw new Error('disk full');return new Promise(resolve=>{finish=()=>resolve({rules:[],connectedApplications:[],warning:'',takeoverEnabled:true,managedWindows:5});});},
  });
  try {
    await settled(mounted.state);
    await mounted.state.deviceWindowAction();
    assert.equal(mounted.state.automaticStatus.takeoverEnabled,false);
    assert.match(mounted.state.takeoverError,/保存失败/);
    fail=false;
    const saving=mounted.state.deviceWindowAction();
    mounted.state.endpoint={peerId:'bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb'};
    await nextTick();finish();await saving;
    assert.equal(mounted.state.automaticStatus.takeoverEnabled,false);
    assert.equal(mounted.state.automaticSaving,false);
  } finally {mounted.unmount();}
});
