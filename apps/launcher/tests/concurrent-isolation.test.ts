// @vitest-environment happy-dom
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { createApp, nextTick, type App } from "vue";
import Launcher from "../src/App.vue";
import { emptyAutomaticStatus } from "../src/automatic-windows";

const invoke = vi.hoisted(() => vi.fn());
vi.mock("@tauri-apps/api/core", () => ({ invoke }));

const mac = {
  device_id: "local", platform: "macos", name: "Mac", sharing_enabled: true,
  isolation_available: true, isolation_enabled: false, isolated_window_count: 0, isolated_windows: [],
};
const active = { ...mac, isolation_enabled: true, isolated_window_count: 2,
  isolated_windows: [1, 2].map(window_id => ({ window_id, title: "private title", app_name: "Editor" })) };
let app: App;
const switchButton = () => document.querySelector<HTMLButtonElement>('[aria-labelledby="isolation-label"]');
const reclaim = () => document.querySelector<HTMLButtonElement>(".isolation-banner button");
const banner = () => document.querySelector(".isolation-banner");
const actions = () => invoke.mock.calls.filter(([cmd]) => ["set_concurrent_isolation", "reclaim_isolated_windows"].includes(cmd));

async function mount(read: () => unknown, change: (cmd: string, args?: {enabled: boolean}) => unknown = () => undefined) {
  invoke.mockImplementation(async (cmd: string, args?: {enabled: boolean}) => {
    if (cmd === "local_node_info") return read();
    if (cmd === "network_action") return { peers: [] };
    if (cmd === "set_concurrent_isolation" || cmd === "reclaim_isolated_windows") return change(cmd, args);
    return undefined;
  });
  app = createApp(Launcher);
  app.mount(document.body.appendChild(document.createElement("div")));
  await vi.advanceTimersByTimeAsync(0);
}
async function sharing() {
  const buttons = document.querySelectorAll<HTMLButtonElement>("nav button");
  [...buttons].find(button => button.textContent?.includes("本机共享"))!.click();
  await nextTick();
}

beforeEach(() => { vi.useFakeTimers(); });
afterEach(() => {
  app.unmount();
  document.body.replaceChildren();
  localStorage.clear();
  invoke.mockReset();
  vi.useRealTimers();
});

it("defaults off and only changes the Mac switch after local confirmation", async () => {
  await mount(() => mac, (_cmd, args) => ({ ...mac, isolation_enabled: args!.enabled }));
  await sharing();
  expect(document.body.textContent).toContain("双人并发隔离屏");
  expect(document.body.textContent).toContain("临时激活");
  expect(switchButton()!.getAttribute("aria-checked")).toBe("false");
  expect(banner()).toBeNull();
  expect(actions()).toHaveLength(0);
  for (const enabled of [true, false]) {
    switchButton()!.click();
    await vi.advanceTimersByTimeAsync(0);
    expect(actions().at(-1)).toEqual(["set_concurrent_isolation", { enabled }]);
    expect(switchButton()!.getAttribute("aria-checked")).toBe(String(enabled));
  }
  expect(invoke.mock.calls.some(([cmd]) => cmd === "set_local_sharing")).toBe(false);
});

it("reclaims once from the workbench, keeps opt-in and ignores a stale poll", async () => {
  const stale = Promise.withResolvers<typeof active>();
  const reply = Promise.withResolvers<unknown>();
  let reads = 0;
  await mount(() => ++reads === 1 ? active : stale.promise, () => reply.promise);
  expect(banner()?.textContent).toContain("当前有 2 个窗口正在并发隔离屏运行");
  expect(banner()?.textContent).not.toContain("private title");
  expect(reclaim()?.textContent).toBe("收回全部窗口");
  await vi.advanceTimersByTimeAsync(5000);
  expect(reads).toBe(2);
  reclaim()!.click();
  reclaim()!.click();
  await nextTick();
  expect(reclaim()?.disabled).toBe(true);
  expect(actions()).toEqual([["reclaim_isolated_windows"]]);
  reply.resolve({ ...mac, isolation_enabled: true });
  await vi.advanceTimersByTimeAsync(0);
  stale.resolve(active);
  await vi.advanceTimersByTimeAsync(0);
  expect(banner()).toBeNull();
  await sharing();
  expect(switchButton()!.getAttribute("aria-checked")).toBe("true");
});

it("keeps the current count and offers a retry when reclaim fails", async () => {
  await mount(() => active, () => Promise.reject("本机共享组件没有响应。"));
  reclaim()!.click();
  await vi.advanceTimersByTimeAsync(0);
  expect(banner()?.querySelector('[role="alert"]')?.textContent).toBe("本机共享组件没有响应。");
  expect(reclaim()?.disabled).toBe(false);
  await sharing();
  expect(switchButton()!.getAttribute("aria-checked")).toBe("true");
});

it.each(["linux", "windows"])("hides isolation controls on unsupported %s nodes", async platform => {
  await mount(() => ({ ...active, platform, isolation_available: platform === "windows" ? undefined : true }));
  await sharing();
  expect(switchButton()).toBeNull();
  expect(banner()).toBeNull();
});

it("disables an unavailable display without prompting or changing policy", async () => {
  await mount(() => ({ ...mac, isolation_available: false }));
  await sharing();
  expect(switchButton()?.disabled).toBe(true);
  switchButton()!.click();
  expect(actions()).toHaveLength(0);
});

it("attaches the listed window ID for isolation and keeps Ubuntu independent sessions separate", async () => {
  const endpoint = { peerId: "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa" };
  const windowId = "window-77-1234-5678";
  let concurrent = true;
  let mode = "desktop";
  localStorage.setItem("lan-remoteapp.connection", JSON.stringify({ endpoint }));
  invoke.mockImplementation(async (cmd: string) => {
    if (cmd === "network_action") return { peers: [{device_id:endpoint.peerId,name:"Studio",address:"192.0.2.1:42424",connected:true}] };
    if (cmd === "local_node_info") return { platform:"windows" };
    if (cmd === "automatic_window_status") return emptyAutomaticStatus();
    if (cmd === "display_extension_status") return {local:{state:"idle",offer:null},remote:{source:false,receive:false}};
    if (cmd === "list_apps") return {apps:[{id:"editor",name:"Editor",source:"desktop",launch_modes:["desktop","isolated"]}]};
    if (cmd === "list_sessions") return [{session_id:"s",app_id:"editor",launch_mode:mode,backend:"native",display:0,controlled:false}];
    if (cmd === "list_desktop_windows") return {concurrent_window:concurrent,windows:[
      {id:windowId,window_id:77,session_id:"s",app_id:"editor",name:"Editor",title:"Notes",controlled:false,minimized:false},
    ]};
    if (cmd === "list_desktop_monitors") return {monitors:[]};
    if (cmd === "launch_app") {
      mode = "isolated";
      return {session_id:"s",pid:1,message:"attached"};
    }
  });
  app = createApp(Launcher);
  app.mount(document.body.appendChild(document.createElement("div")));
  await vi.advanceTimersByTimeAsync(0);
  const list = () => document.querySelector<HTMLElement>(".running-list")!;
  const isolate = () => list().querySelector<HTMLButtonElement>(".isolate-window");
  expect(isolate()?.textContent).toBe("并发隔离");
  isolate()!.click();
  await vi.advanceTimersByTimeAsync(0);
  expect(invoke).toHaveBeenCalledWith("launch_app", expect.objectContaining({
    appId:windowId, applicationKey:"editor", isolatedWindow:true, launchMode:"isolated",
    requestId:expect.any(String), scene:null,
  }));
  expect(isolate()).toBeNull();
  expect(list().querySelector(".isolation-badge")?.textContent).toBe("并发隔离");
  concurrent = false;
  const refresh = async () => {
    document.querySelector<HTMLButtonElement>(".workspace-windows .text-action")!.click();
    await vi.advanceTimersByTimeAsync(0);
  };
  await refresh();
  expect(list().querySelector(".isolation-badge")?.textContent).toBe("独立运行");
  mode = "desktop";
  await refresh();
  expect(isolate()).toBeNull();
  expect(list().querySelector(".isolation-badge")).toBeNull();
});

it("supports Windows opt-in and reclaim, without disclosing isolated titles", async () => {
  const windows = { ...mac, platform: "windows", concurrent_isolation_supported: true };
  await mount(() => windows, cmd => cmd === "set_concurrent_isolation"
    ? { ...active, platform: "windows" } : { ...windows, isolation_enabled: true });
  await sharing();
  expect(document.querySelector("#isolation-hint")?.textContent).toContain("独立虚拟屏，不占用现有显示器");
  switchButton()!.click();
  await vi.advanceTimersByTimeAsync(0);
  expect(switchButton()?.getAttribute("aria-checked")).toBe("true");
  expect(banner()?.textContent).not.toContain("private title");
  reclaim()!.click();
  await vi.advanceTimersByTimeAsync(0);
  expect(banner()).toBeNull();
  expect(actions()).toEqual([["set_concurrent_isolation", { enabled: true }], ["reclaim_isolated_windows"]]);
});

it("shows the Windows driver hint for both features and keeps the workbench accessible", async () => {
  const hint = "未检测到虚拟显示器驱动。请安装 Parsec Virtual Display Driver（微软签名、免重启，不占用现有显示器）。";
  await mount(() => ({ ...mac, platform: "windows", isolation_available: false,
    display_extension_source: true, display_extension_hint: hint }));
  await sharing();
  expect(switchButton()?.disabled).toBe(true);
  expect(document.querySelector("#isolation-hint")?.textContent).toBe(hint);
  expect(document.querySelector("#extension-hint")?.textContent).toBe(hint);
  const jump = document.querySelector<HTMLButtonElement>('button[aria-describedby="extension-hint"]')!;
  expect(jump.textContent).toBe("前往应用工作台");
  jump.click();
  await nextTick();
  expect(document.querySelector("h1")?.textContent).toBe("应用工作台");
  expect(invoke.mock.calls.some(([cmd]) => cmd === "display_extension_action")).toBe(false);
  expect(actions()).toHaveLength(0);
});

it.each(["windows", "macos"])("places wireless extension next to isolation on a ready %s source", async platform => {
  await mount(() => ({ ...mac, platform, display_extension_source: true }));
  await sharing();
  const row = document.querySelector("#extension-hint")!.closest(".setting-row")!;
  expect(row.querySelector("h3")?.textContent).toBe("无线扩展副屏");
  expect(row.nextElementSibling?.querySelector("h3")?.textContent).toBe("双人并发隔离屏");
  expect(row.textContent).toContain(platform === "windows" ? "已就绪（独立虚拟屏，不占用现有显示器）" : "Mac 会创建一块独立虚拟屏");
});

it("hides the source shortcut on receive-only nodes and supplies missing Windows guidance", async () => {
  await mount(() => ({ ...mac, platform: "windows", isolation_available: false, display_extension_receive: true }));
  await sharing();
  expect(document.querySelector("#extension-hint")).toBeNull();
  expect(document.querySelector("#isolation-hint")?.textContent).toContain("请先安装 Parsec Virtual Display Driver");
});
