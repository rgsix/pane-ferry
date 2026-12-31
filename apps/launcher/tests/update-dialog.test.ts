// @vitest-environment happy-dom
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { createApp, nextTick, type App } from "vue";
import { version as packageVersion } from "../package.json";
import UpdateDialog from "../src/UpdateDialog.vue";

const { invoke, listen } = vi.hoisted(() => ({ invoke: vi.fn(), listen: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke }));
vi.mock("@tauri-apps/api/event", () => ({ listen }));

const hash = "abcd1234".repeat(8);
const release = {
  currentVersion: "0.2.0", latestVersion: "0.3.0", releaseName: "窗渡 PaneFerry 0.3.0",
  updateAvailable: true, canDownload: true, platformHint: "签名身份变化时可能需要重新授予权限。",
  releaseNotes: '<img src="https://example.invalid/a" onerror="alert(1)">\n改进了窗口连接。',
  releaseUrl: "https://github.com/rgsix/pane-ferry/releases/tag/v0.3.0",
  asset: { name: "paneferry-v0.3.0-macos-arm64.zip", size: 4194304, kind: "zip", sha256: hash, downloadUrl: "https://example.invalid" },
};
const current = { ...release, updateAvailable: false, latestVersion: "0.2.0", asset: null, canDownload: false };
const idle = { revision: 0, state: "idle", downloadedBytes: 0, totalBytes: 0 };
const downloading = { ...idle, version: "0.3.0", revision: 2, state: "downloading", totalBytes: release.asset.size, sha256: hash };
const progress = { ...downloading, revision: 3, downloadedBytes: 1048576 };
const verifying = { ...downloading, revision: 4, state: "verifying", downloadedBytes: release.asset.size };
const ready = { ...verifying, revision: 5, state: "ready", kind: "zip", verifiedPath: "/private/cache/file.zip" };
const tick = () => vi.advanceTimersByTimeAsync(0);
const panel = () => document.querySelector<HTMLDialogElement>("dialog[open]");
const trigger = () => document.querySelector<HTMLButtonElement>(".update-trigger")!;
const buttons = () => [...document.querySelectorAll<HTMLButtonElement>("button")];
const button = (name: string) => buttons().find(b => b.textContent?.trim() === name || b.getAttribute("aria-label") === name)!;
const click = async (name: string) => { button(name).click(); await tick(); };
const calls = (cmd: string) => invoke.mock.calls.filter(([command]) => command === cmd);
const unlisten = vi.fn();
let app: App;
let receive: (event: { payload: unknown }) => void;

async function mount(custom: Record<string, () => unknown> = {}) {
  const handlers: Record<string, () => unknown> = {
    app_version: () => "0.2.0",
    check_for_updates: () => release,
    download_update: () => downloading,
    update_download_status: () => idle,
    cancel_update_download: () => ({ ...progress, revision: 4, state: "cancelled" }),
    open_downloaded_update: () => "已启动安装程序。",
    open_release_page: () => undefined,
    ...custom,
  };
  invoke.mockImplementation(async (command: string) => handlers[command]());
  listen.mockImplementation(async (_, callback) => { receive = callback; return unlisten; });
  app = createApp(UpdateDialog);
  app.mount(document.body.appendChild(document.createElement("div")));
  await tick();
}

async function emit(payload: unknown) {
  receive({ payload });
  await nextTick();
}

beforeEach(() => { vi.useFakeTimers(); });
afterEach(() => {
  app.unmount();
  expect(unlisten).toHaveBeenCalledTimes(1);
  document.body.replaceChildren();
  vi.resetAllMocks();
  vi.restoreAllMocks();
  vi.useRealTimers();
});

it("reads only local state at startup, on focus and while offline", async () => {
  await mount({ app_version: () => "0.2.9" });
  window.dispatchEvent(new Event("focus"));
  window.dispatchEvent(new Event("online"));
  document.dispatchEvent(new Event("visibilitychange"));
  await vi.advanceTimersByTimeAsync(3600_000);
  expect(document.body.textContent).toContain("正式版 0.2.9");
  expect(trigger().textContent).toBe("检查更新");
  expect(panel()).toBeNull();
  expect(invoke.mock.calls).toEqual([["app_version"], ["update_download_status"]]);
  expect(listen).toHaveBeenCalledWith("update-progress", expect.any(Function), { target: "main" });
});

it("shows the checking and current states, opens the release page and explicitly checks again", async () => {
  const result = Promise.withResolvers<typeof current>();
  await mount({ app_version: () => Promise.reject("unavailable"), check_for_updates: () => result.promise });
  expect(document.body.textContent).toContain(`正式版 ${packageVersion}`);
  await click("检查更新");
  expect(panel()?.textContent).toContain("正在从 GitHub Releases 检查更新…");
  result.resolve(current);
  await tick();
  expect(panel()?.textContent).toContain("当前已是最新版本 v0.2.0");
  expect(button("下载并校验更新")).toBeUndefined();
  await click("前往发布页");
  expect(calls("open_release_page")).toEqual([["open_release_page"]]);
  await click("重新检查");
  expect(calls("check_for_updates")).toHaveLength(2);
  await click("关闭更新窗口");
  expect(panel()).toBeNull();
});

it("renders plain release text, shows a copyable digest, and reopens the badge without a new request", async () => {
  const write = vi.spyOn(navigator.clipboard, "writeText").mockResolvedValue();
  await mount();
  await click("检查更新");
  expect(panel()?.textContent).toContain("v0.2.0 → v0.3.0");
  expect(panel()?.textContent).toContain(release.releaseName);
  expect(panel()?.textContent).toContain(release.releaseNotes);
  expect(panel()?.querySelector("img")).toBeNull();
  expect(panel()?.textContent).toContain(release.asset.name);
  expect(panel()?.textContent).toContain("4.00 MiB");
  expect(panel()?.querySelector("code")?.title).toBe(hash);
  expect(write).not.toHaveBeenCalled();
  await click("复制 SHA-256");
  expect(write).toHaveBeenCalledWith(hash);
  await click("关闭更新窗口");
  await click("有新版本 v0.3.0");
  await click("在浏览器打开发布页");
  expect(calls("check_for_updates")).toHaveLength(1);
  expect(calls("download_update")).toHaveLength(0);
  expect(calls("open_release_page")).toEqual([["open_release_page"]]);
});

it("keeps the browser fallback when there is no verified package", async () => {
  await mount({ check_for_updates: () => ({ ...release, canDownload: false, asset: { ...release.asset, sha256: null }, platformHint: "未提供有效 SHA-256" }) });
  await click("检查更新");
  expect(panel()?.textContent).toContain("未提供有效 SHA-256");
  expect(button("下载并校验更新")).toBeUndefined();
  await click("在浏览器打开发布页");
  expect(calls("open_release_page")).toHaveLength(1);
});

it("ignores a late startup snapshot and lets a failed download refresh its manifest", async () => {
  const stale = Promise.withResolvers<typeof ready>();
  await mount({
    update_download_status: () => stale.promise,
    check_for_updates: () => calls("check_for_updates").length === 1 ? release : current,
  });
  await click("检查更新");
  stale.resolve(ready);
  await tick();
  expect(trigger().textContent).toBe("有新版本 v0.3.0");
  await click("下载并校验更新");
  await emit({ ...progress, state: "error", error: "SHA-256 校验失败" });
  await click("重新检查");
  expect(panel()?.textContent).toContain("当前已是最新版本 v0.2.0");
  expect(panel()?.querySelector('[role="alert"]')).toBeNull();
  expect(calls("download_update")).toHaveLength(1);
});

it("follows byte progress, verifies and keeps ready even when a stale status poll resolves later", async () => {
  const late = Promise.withResolvers<typeof progress>();
  let reads = 0;
  await mount({ update_download_status: () => ++reads === 1 ? idle : late.promise });
  await click("检查更新");
  await click("下载并校验更新");
  expect(calls("download_update")).toEqual([["download_update"]]);
  await emit(progress);
  expect(panel()?.querySelector("progress")?.value).toBe(25);
  expect(panel()?.textContent).toContain("1.00 MiB / 4.00 MiB");
  expect(panel()?.textContent).toContain("25%");
  await vi.advanceTimersByTimeAsync(1000);
  await emit(verifying);
  expect(panel()?.textContent).toContain("正在校验 SHA-256…");
  expect(button("取消下载")).toBeUndefined();
  await emit(ready);
  late.resolve(progress);
  await tick();
  expect(panel()?.textContent).toContain("SHA-256 校验通过");
  expect(panel()?.textContent).toContain(release.platformHint);
  expect(calls("open_downloaded_update")).toHaveLength(0);
  await click("关闭更新窗口");
  await vi.advanceTimersByTimeAsync(5000);
  expect(reads).toBe(2);
  await click("更新已就绪");
  await click("在访达中显示安装包");
  expect(calls("open_downloaded_update")).toEqual([["open_downloaded_update"]]);
  expect(calls("check_for_updates")).toHaveLength(1);
});

it("recovers missed events by polling after close, then cancels and retries only when clicked", async () => {
  let reads = 0;
  await mount({ update_download_status: () => ++reads === 1 ? idle : progress,
    download_update: () => calls("download_update").length === 1 ? downloading : ready });
  await click("检查更新");
  await click("下载并校验更新");
  await click("关闭更新窗口");
  await vi.advanceTimersByTimeAsync(1000);
  await click("下载中 25%");
  await click("取消下载");
  expect(calls("cancel_update_download")).toEqual([["cancel_update_download"]]);
  expect(panel()?.textContent).toContain("下载已取消");
  await vi.advanceTimersByTimeAsync(5000);
  expect(reads).toBe(2);
  expect(calls("download_update")).toHaveLength(1);
  await click("下载并校验更新");
  expect(panel()?.textContent).toContain("SHA-256 校验通过");
});

it.each([["exe", "启动安装程序"], ["msi", "启动安装程序"], ["deb", "打开安装包所在目录"], ["tar.gz", "打开安装包所在目录"]])(
  "restores a verified %s handoff without checking again", async (kind, label) => {
    const installCommand = kind === "deb" ? "sudo apt install '/cache/a.deb'" : kind === "tar.gz" ? "tar -xzf '/cache/a.tar.gz'" : null;
    const write = vi.spyOn(navigator.clipboard, "writeText").mockResolvedValue();
    await mount({ update_download_status: () => ({ ...ready, kind, installCommand }) });
    await click("更新已就绪");
    if (installCommand) {
      expect(panel()?.textContent).toContain(installCommand);
      await click("复制命令");
      expect(write).toHaveBeenCalledWith(installCommand);
    }
    await click(label);
    expect(calls("open_downloaded_update")).toEqual([["open_downloaded_update"]]);
    expect(calls("check_for_updates")).toHaveLength(0);
  },
);

it("shows a network error with browser and retry actions and handles a subsequent digest mismatch", async () => {
  await mount({ check_for_updates: () => calls("check_for_updates").length === 1 ? Promise.reject("连接 GitHub 超时") : release });
  await click("检查更新");
  expect(panel()?.querySelector('[role="alert"]')?.textContent).toContain("连接 GitHub 超时");
  await click("打开发布页");
  await click("重试");
  expect(calls("check_for_updates")).toHaveLength(2);
  await click("下载并校验更新");
  await emit({ ...progress, state: "error", error: "SHA-256 校验失败，请重新下载。" });
  expect(panel()?.querySelector('[role="alert"]')?.textContent).toContain("SHA-256 校验失败");
  expect(button("在访达中显示安装包")).toBeUndefined();
  await click("重试");
  expect(calls("download_update")).toHaveLength(2);
  await click("关闭更新窗口");
  expect(panel()).toBeNull();
});

it("drops the verified action if the pre-handoff file check fails", async () => {
  let reads = 0;
  await mount({
    download_update: () => ready,
    open_downloaded_update: () => Promise.reject("安装包已被替换，请重新下载。"),
    update_download_status: () => ++reads === 1 ? idle : { ...ready, revision: 6, state: "error", error: "安装包已被替换" },
  });
  await click("检查更新");
  await click("下载并校验更新");
  await click("在访达中显示安装包");
  expect(panel()?.textContent).not.toContain("SHA-256 校验通过");
  expect(panel()?.textContent).toContain("安装包已被替换");
  await click("重试");
  expect(calls("download_update")).toHaveLength(2);
  expect(calls("open_downloaded_update")).toHaveLength(1);
});
