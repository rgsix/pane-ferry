// @vitest-environment happy-dom
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { createApp, nextTick, type App } from "vue";
import Launcher from "../src/App.vue";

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

it.each(["linux", "windows"])("hides Mac controls on %s", async platform => {
  await mount(() => ({ ...active, platform }));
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
