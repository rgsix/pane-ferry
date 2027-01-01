// @vitest-environment happy-dom
import { afterEach, expect, it, vi } from "vitest";
import { createApp, type App } from "vue";
import Launcher from "../src/App.vue";

const invoke = vi.hoisted(() => vi.fn());
vi.mock("@tauri-apps/api/core", () => ({ invoke }));

const peerId = "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa";
const peer = { device_id: peerId, name: "Studio", address: "192.0.2.2:42424", fingerprint: "a".repeat(64), connected: true };
const deviceToggle = () => document.querySelector<HTMLInputElement>("#auto-accept-" + peerId);
const inviteToggle = () => document.querySelector<HTMLInputElement>(".extension-auto-accept input");
const tick = () => vi.advanceTimersByTimeAsync(0);
let app: App;

async function mount(platform: string, handlers: Record<string, (args: any) => unknown> = {}) {
  vi.useFakeTimers();
  invoke.mockImplementation(async (command: string, args: unknown) => {
    if (handlers[command]) return handlers[command](args);
    if (command === "local_node_info") return { platform, display_extension_receive: platform !== "macos" };
    if (command === "network_action") return { peers: [peer] };
    if (command === "display_extension_auto_accept_peers") return [];
    if (command === "display_extension_status") return { remote: { source: true, offer: "offer" }, receiving: null };
    if (command === "display_extension_action") throw "连接失败";
  });
  app = createApp(Launcher);
  app.mount(document.body.appendChild(document.createElement("div")));
  await tick();
  [...document.querySelectorAll<HTMLButtonElement>("nav button")].find(b => b.textContent?.includes("设备管理"))!.click();
  await tick();
}

afterEach(() => {
  app.unmount();
  document.body.replaceChildren();
  localStorage.clear();
  invoke.mockReset();
  vi.restoreAllMocks();
  vi.useRealTimers();
});

it.each(["windows", "linux"])("synchronizes both %s switches only after local confirmation", async platform => {
  const saved = Promise.withResolvers<string[]>();
  await mount(platform, {
    set_display_extension_auto_accept: ({ enabled }) => enabled ? saved.promise : [],
  });
  expect(deviceToggle()?.checked).toBe(false);
  inviteToggle()!.click();
  await tick();
  expect(deviceToggle()?.disabled).toBe(true);
  expect(inviteToggle()?.checked).toBe(false);
  expect(invoke).toHaveBeenCalledWith("set_display_extension_auto_accept", { peerId, enabled: true });
  saved.resolve([peerId]);
  await tick();
  expect(deviceToggle()?.checked).toBe(true);
  expect(inviteToggle()?.checked).toBe(true);
  expect(invoke).toHaveBeenCalledWith("display_extension_action", {
    endpoint: { peerId }, action: "accept", offer: "offer", automatic: true,
  });
  deviceToggle()!.click();
  await tick();
  expect(inviteToggle()?.checked).toBe(false);
  expect(invoke).toHaveBeenCalledWith("set_display_extension_auto_accept", { peerId, enabled: false });
  expect(JSON.stringify(localStorage)).not.toContain(peerId);
});

it("failed saves keep both controls off and do not consume the pending offer", async () => {
  await mount("linux", { set_display_extension_auto_accept: () => Promise.reject("保存失败") });
  deviceToggle()!.click();
  await tick();
  expect(inviteToggle()?.checked).toBe(false);
  expect(deviceToggle()?.checked).toBe(false);
  expect(document.querySelector(".extension-invite [role=alert]")?.textContent).toContain("保存失败");
  expect(invoke.mock.calls.some(([cmd]) => cmd === "display_extension_action")).toBe(false);
});

it("does not restore a revoked peer from a late enable response", async () => {
  const saved = Promise.withResolvers<string[]>();
  let peers = [peer];
  await mount("windows", {
    network_action: ({ body }) => {
      if (body.op === "revoke") peers = [];
      return { peers };
    },
    set_display_extension_auto_accept: () => saved.promise,
  });
  inviteToggle()!.click();
  await tick();
  document.querySelector<HTMLButtonElement>(".peer-card .danger-action")!.click();
  await tick();
  saved.resolve([peerId]);
  await tick();
  peers = [peer];
  await vi.advanceTimersByTimeAsync(5000);
  expect(deviceToggle()?.checked).toBe(false);
  expect(invoke.mock.calls.some(([cmd]) => cmd === "display_extension_action")).toBe(false);
});

it("detects an opted-in device coming online after minimization", async () => {
  let connected = false;
  await mount("linux", {
    network_action: () => ({ peers: [{ ...peer, connected }] }),
    display_extension_auto_accept_peers: () => [peerId],
  });
  expect(deviceToggle()?.checked).toBe(true);
  vi.spyOn(document, "hidden", "get").mockReturnValue(true);
  document.dispatchEvent(new Event("visibilitychange"));
  await tick();
  connected = true;
  await vi.advanceTimersByTimeAsync(5000);
  expect(invoke.mock.calls.filter(([cmd]) => cmd === "display_extension_action")).toHaveLength(1);
});

it("never shows receiver consent on a Mac source", async () => {
  await mount("macos");
  expect(deviceToggle()).toBeNull();
  expect(invoke.mock.calls.some(([cmd]) => cmd === "display_extension_auto_accept_peers")).toBe(false);
});
