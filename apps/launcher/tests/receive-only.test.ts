// @vitest-environment happy-dom
import { afterEach, expect, it, vi } from "vitest";
import { createApp, nextTick, type App } from "vue";
import Launcher from "../src/App.vue";
import { emptyAutomaticStatus } from "../src/automatic-windows";

const invoke = vi.hoisted(() => vi.fn());
vi.mock("@tauri-apps/api/core", () => ({ invoke }));

let app: App;
const endpoint = { peerId: "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa" };
const phone = { device_id: endpoint.peerId, name: "LE2100", address: "192.0.2.4:42424", connected: true };

async function mount(receive: boolean) {
  vi.useFakeTimers();
  localStorage.setItem("lan-remoteapp.connection", JSON.stringify({ endpoint }));
  let sharing = false;
  invoke.mockImplementation(async (cmd: string) => {
    if (cmd === "network_action") return { peers: [phone] };
    if (cmd === "local_node_info") return { platform: "macos", display_extension_source: true };
    if (cmd === "display_extension_status") return {
      local: { state: "idle", offer: null, allow_input: false },
      remote: { source: false, receive, offer: null }, receiving: null,
    };
    if (cmd === "automatic_window_status") return emptyAutomaticStatus();
    if (cmd.startsWith("list_")) {
      if (!sharing) throw { kind: "remote", code: "sharing_disabled", message: "fixture rejection" };
      if (cmd === "list_apps") return { apps: [{ id: "editor", name: "Editor", source: "desktop" }] };
      if (cmd === "list_sessions") return [];
      return { windows: [], monitors: [] };
    }
  });
  app = createApp(Launcher);
  app.mount(document.body.appendChild(document.createElement("div")));
  await vi.advanceTimersByTimeAsync(0);
  return () => { sharing = true; };
}

afterEach(() => {
  app.unmount();
  document.body.replaceChildren();
  localStorage.clear();
  invoke.mockReset();
  vi.useRealTimers();
});

it("offers a touch-enabled extension to a receive-only Android without retrying its catalogs", async () => {
  await mount(true);
  expect(document.body.textContent).toContain("此设备未开启应用共享");
  expect(document.body.textContent).toContain("仅作为接收端");
  expect(document.body.textContent).not.toMatch(/读取失败|连接暂时中断|自动重连|fixture rejection/);
  const offer = document.querySelector<HTMLButtonElement>(".screen-extension button")!;
  const touch = document.querySelector<HTMLInputElement>(".extension-touch input")!;
  expect(offer.textContent).toContain("将本机桌面扩展到此设备");
  expect(offer.disabled || touch.disabled || touch.checked).toBe(false);
  touch.click();
  await nextTick();
  expect(touch.checked).toBe(true);
  offer.click();
  await vi.advanceTimersByTimeAsync(4000);
  expect(invoke).toHaveBeenCalledWith("display_extension_action", { endpoint, action: "offer", offer: null, allowInput: true });
  expect(invoke.mock.calls.filter(([cmd]) => cmd === "list_sessions")).toHaveLength(1);
});

it("keeps ordinary sharing-off devices distinct and refreshes when sharing returns", async () => {
  const enable = await mount(false);
  expect(document.body.textContent).toContain("此设备未开启应用共享");
  expect(document.body.textContent).not.toContain("仅作为接收端");
  expect(document.querySelector<HTMLButtonElement>(".screen-extension button")!.disabled).toBe(true);
  expect(document.querySelector(".extension-touch")).toBeNull();
  enable();
  [...document.querySelectorAll("button")].find(b => b.textContent?.includes("刷新应用"))!.click();
  await vi.advanceTimersByTimeAsync(0);
  expect(document.body.textContent).not.toContain("未开启应用共享");
  expect(document.body.textContent).toContain("Editor");
});
