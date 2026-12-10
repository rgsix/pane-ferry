import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { test } from "node:test";
import { compileScript, parse } from "@vue/compiler-sfc";
import ts from "typescript";
import { createRenderer, nextTick } from "vue";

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
  const root = element("main"), app = renderer.createApp(component, props);
  app.mount(root);
  function all(node) { return [node, ...(node.children ?? []).flatMap(all)]; }
  return {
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
    await source.button("结束屏幕扩展").props.onClick(); await settle();
  } finally { source.close(); }
  status = { local: null, receiving: null, remote: { source: true, receive: false, offer } };
  const receiver = mount({ endpoint, canProvide: false, canReceive: true });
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
