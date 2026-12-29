// @vitest-environment happy-dom
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { createApp, nextTick, type App } from "vue";
import Launcher from "../src/App.vue";

const invoke = vi.hoisted(() => vi.fn());
vi.mock("@tauri-apps/api/core", () => ({ invoke }));

const peerId = "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa";
const peer = { device_id: peerId, name: "Studio", connected: true, address: "192.0.2.2:42424" };
const local = { name: "Mac", platform: "macos", sharing_enabled: true, audio_takeover_supported: true,
  audio_takeover_active: false };
const playing = { enabled: true, state: "playing", message: "", active: true, mode: "listen",
  takeover_supported: true, notice: null };
const banner = () => document.querySelector(".audio-banner");
const reclaim = () => document.querySelector<HTMLButtonElement>(".audio-banner button")!;
const modes = () => [...document.querySelectorAll<HTMLButtonElement>(".audio-modes button")];
const selected = () => modes().find(button => button.getAttribute("aria-pressed") === "true")?.textContent;
const toggle = () => document.querySelector<HTMLInputElement>("#audio-" + peerId)!;
const tick = () => vi.advanceTimersByTimeAsync(0);
let app: App;

async function mount(handlers: Record<string, (args: any) => unknown>) {
  invoke.mockImplementation(async (cmd: string, args?: unknown) => {
    if (handlers[cmd]) return handlers[cmd](args);
    if (cmd === "local_node_info") return local;
    if (cmd === "network_action") return { peers: [peer], discovered: [] };
    if (cmd === "device_audio_status") return {};
  });
  app = createApp(Launcher);
  app.mount(document.body.appendChild(document.createElement("div")));
  await tick();
}
async function navigate(name: string) {
  [...document.querySelectorAll<HTMLButtonElement>("nav button")].find(b => b.textContent?.includes(name))!.click();
  await tick();
}
beforeEach(() => { vi.useFakeTimers(); });
afterEach(() => {
  app.unmount();
  document.body.replaceChildren();
  localStorage.clear();
  invoke.mockReset();
  vi.useRealTimers();
});

it("offers local reclaim on the workbench and sharing page and ignores an older node poll", async () => {
  const active = { ...local, audio_takeover_active: true };
  const stale = Promise.withResolvers<typeof active>();
  const result = Promise.withResolvers<typeof local>();
  let reads = 0;
  await mount({
    local_node_info: () => ++reads === 1 ? active : stale.promise,
    reclaim_audio: () => result.promise,
  });
  expect(banner()?.textContent).toContain("远端设备正在接管本机声音（本机已静音）");
  await navigate("本机共享");
  expect(reclaim().textContent).toBe("恢复本机外放");
  await vi.advanceTimersByTimeAsync(5000);
  expect(reads).toBe(2);
  reclaim().click();
  reclaim().click();
  await nextTick();
  expect(reclaim().disabled).toBe(true);
  expect(invoke.mock.calls.filter(([cmd]) => cmd === "reclaim_audio")).toEqual([["reclaim_audio"]]);
  result.resolve(local);
  await tick();
  stale.resolve(active);
  await tick();
  expect(banner()).toBeNull();
  expect(document.body.textContent).toContain("停止共享");
  expect(invoke.mock.calls.some(([cmd]) => cmd === "set_local_sharing")).toBe(false);
});

it("preserves a Linux takeover banner and retry action after local IPC fails", async () => {
  await mount({
    local_node_info: () => ({ ...local, platform: "linux", audio_takeover_active: true }),
    reclaim_audio: () => Promise.reject("本机尚未确认恢复外放，请重试。"),
  });
  reclaim().click();
  await tick();
  expect(banner()?.querySelector('[role="alert"]')?.textContent).toContain("重试");
  expect(reclaim().disabled).toBe(false);
});

it("starts listening, waits for each confirmed switch, and applies unsolicited host reclaim", async () => {
  let status = { ...playing, enabled: false, active: false, state: "off", notice: null as string | null };
  const first = Promise.withResolvers<void>();
  await mount({
    device_audio_status: () => ({ [peerId]: status }),
    set_device_audio: ({ enabled }) => status = { ...playing, enabled, active: enabled },
    set_audio_mode: async ({ mode }) => {
      if (mode === "takeover") await first.promise;
      return status = { ...playing, mode };
    },
  });
  await navigate("设备管理");
  expect(banner()).toBeNull();
  expect(modes()).toHaveLength(0);
  toggle().click();
  await tick();
  expect(invoke).toHaveBeenCalledWith("set_device_audio", { endpoint: { peerId }, enabled: true, mode: "listen" });
  expect(selected()).toBe("双端收听");
  modes()[1].click();
  await tick();
  expect(selected()).toBe("双端收听");
  expect(modes().every(button => button.disabled)).toBe(true);
  first.resolve();
  await tick();
  expect(selected()).toBe("接管（静音对方）");
  modes()[0].click();
  await tick();
  expect(selected()).toBe("双端收听");
  expect(invoke.mock.calls.filter(([cmd]) => cmd === "set_audio_mode")).toEqual([
    ["set_audio_mode", { peerId, mode: "takeover" }], ["set_audio_mode", { peerId, mode: "listen" }],
  ]);
  modes()[1].click();
  await tick();
  status = { ...playing, notice: "对方已收回扬声器，已切回双端收听" };
  await vi.advanceTimersByTimeAsync(1000);
  expect(selected()).toBe("双端收听");
  expect(document.body.textContent).toContain(status.notice);
  expect(toggle().checked).toBe(true);
  expect(invoke.mock.calls.filter(([cmd]) => cmd === "set_device_audio")).toHaveLength(1);
  toggle().click();
  await tick();
  expect(modes()).toHaveLength(0);
});

it("shows a busy refusal without muting or restarting playback", async () => {
  await mount({
    device_audio_status: () => ({ [peerId]: playing }),
    set_audio_mode: () => ({ ...playing, notice: "已有其他设备接管对方声音，当前为双端收听" }),
  });
  await navigate("设备管理");
  modes()[1].click();
  await tick();
  expect(document.body.textContent).toContain("已有其他设备接管");
  expect(selected()).toBe("双端收听");
  expect(toggle().checked).toBe(true);
  expect(modes()[1].disabled).toBe(false);
  expect(invoke.mock.calls.some(([cmd]) => cmd === "set_device_audio")).toBe(false);
});

it.each([
  { enabled: true, state: "playing", message: "" },
  { ...playing, takeover_supported: false },
  { ...playing, active: false, state: "connecting" },
])("keeps legacy and connecting peers listen-only", async status => {
  await mount({
    local_node_info: () => ({ name: "Windows", platform: "windows", sharing_enabled: true }),
    device_audio_status: () => ({ [peerId]: status }),
  });
  await navigate("设备管理");
  expect(toggle().checked).toBe(true);
  expect(banner()).toBeNull();
  expect(modes()).toHaveLength(0);
  expect(invoke.mock.calls.some(([cmd]) => cmd === "set_audio_mode")).toBe(false);
});

it("persists default audio mode preference and uses it when enabling system audio", async () => {
  await mount({
    set_device_audio: ({ mode }: { mode: string }) => ({ ...playing, mode }),
  });
  await navigate("显示设置");
  const select = document.querySelector<HTMLSelectElement>("#default-audio-mode")!;
  expect(select.value).toBe("listen");
  select.value = "takeover";
  select.dispatchEvent(new Event("change"));
  await tick();
  await navigate("设备管理");
  toggle().click();
  await tick();
  expect(invoke).toHaveBeenCalledWith("set_device_audio", {
    endpoint: { peerId },
    enabled: true,
    mode: "takeover",
  });
});
