// @vitest-environment happy-dom
import { afterEach, expect, it, vi } from "vitest";
import { createApp, nextTick, type App } from "vue";
import Launcher from "../src/App.vue";
import { emptyAutomaticStatus, type AutomaticPreference } from "../src/automatic-windows";

const invoke = vi.hoisted(() => vi.fn());
vi.mock("@tauri-apps/api/core", () => ({ invoke }));

let app: App;
const endpoint = { peerId: "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa" };
const checkbox = () => document.querySelector<HTMLInputElement>("#follow-same-app")!;
const mode = () => document.querySelector<HTMLSelectElement>("#automatic-mode")!;
const summary = () => document.querySelector(".automatic-windows summary")!.textContent;

async function mount(saveDefault = async (_enabled: boolean) => {}) {
  vi.useFakeTimers();
  localStorage.setItem("lan-remoteapp.connection", JSON.stringify({ endpoint }));
  const status = { ...emptyAutomaticStatus(), connectedApplications: ["feishu"] };
  invoke.mockImplementation(async (cmd: string, args: { enabled: boolean; preference: AutomaticPreference }) => {
    if (cmd === "network_action") return { peers: [{ device_id: endpoint.peerId, name: "Ubuntu", address: "192.0.2.1:42424", connected: true }] };
    if (cmd === "local_node_info") return { platform: "macos" };
    if (cmd === "list_apps") return { apps: [{ id: "feishu", name: "飞书", source: "desktop" }] };
    if (cmd === "list_sessions") return [];
    if (cmd === "list_desktop_windows") return { windows: [] };
    if (cmd === "list_desktop_monitors") return { monitors: [] };
    if (cmd === "automatic_window_status") return structuredClone(status);
    if (cmd === "set_follow_same_app") {
      await saveDefault(args.enabled);
      status.followSameApp = args.enabled;
    }
    if (cmd === "set_automatic_window_rule") {
      status.rules = [args.preference];
      return structuredClone(status);
    }
  });
  app = createApp(Launcher);
  app.mount(document.body.appendChild(document.createElement("div")));
  await vi.advanceTimersByTimeAsync(0);
  document.querySelector<HTMLDetailsElement>(".automatic-windows")!.open = true;
}

afterEach(() => {
  app.unmount();
  document.body.replaceChildren();
  localStorage.clear();
  invoke.mockReset();
  vi.useRealTimers();
});

async function select(value: string) {
  mode().value = value;
  mode().dispatchEvent(new Event("change"));
  await vi.advanceTimersByTimeAsync(0);
}

it("shows the effective default and saves only explicit application overrides", async () => {
  await mount();
  expect(checkbox().checked).toBe(true);
  expect(summary()).toContain("默认接入同应用新窗口");
  expect(mode().value).toBe("same_app");
  expect([...mode().options].map(o => o.value)).toEqual(["off", "same_app", "selected", "all"]);
  expect(document.body.textContent).toContain("此应用使用默认设置");
  checkbox().click();
  await vi.advanceTimersByTimeAsync(0);
  expect(invoke).toHaveBeenCalledWith("set_follow_same_app", { enabled: false });
  expect(checkbox().checked).toBe(false);
  expect(mode().value).toBe("off");
  expect(summary()).toContain("默认不自动接入");
  expect(invoke.mock.calls.some(([cmd]) => cmd === "set_automatic_window_rule")).toBe(false);

  await select("same_app");
  expect(invoke).toHaveBeenCalledWith("set_automatic_window_rule", {
    preference: { peerId: endpoint.peerId, applicationKey: "feishu", name: "飞书", rule: { mode: "same_app", applications: [] } },
  });
  expect(mode().value).toBe("same_app");
  expect(document.querySelector(".automatic-enabled")?.textContent).toContain("飞书 · 同应用新窗口");
  await select("off");
  checkbox().click();
  await vi.advanceTimersByTimeAsync(0);
  expect(checkbox().checked).toBe(true);
  expect(mode().value).toBe("off");
  expect(document.body.textContent).toContain("此应用已单独设置");
});

it("keeps the confirmed default and avoids duplicate writes during a failed save", async () => {
  const saving = Promise.withResolvers<void>();
  await mount(() => saving.promise);
  checkbox().click();
  await nextTick();
  expect(checkbox().disabled).toBe(true);
  checkbox().click();
  saving.reject(new Error("disk full"));
  await vi.advanceTimersByTimeAsync(0);
  expect(invoke.mock.calls.filter(([cmd]) => cmd === "set_follow_same_app")).toHaveLength(1);
  expect(checkbox().checked).toBe(true);
  expect(checkbox().disabled).toBe(false);
  expect(mode().value).toBe("same_app");
  expect(document.querySelector('.automatic-windows [role="alert"]')?.textContent).toContain("保存失败");
});
