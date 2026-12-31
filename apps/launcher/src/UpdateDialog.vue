<script setup lang="ts">
import { computed, nextTick, onMounted, onUnmounted, ref, watch } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { version as packageVersion } from "../package.json";

type Kind = "zip" | "exe" | "msi" | "deb" | "tar.gz";
type UpdateInfo = {
  currentVersion: string;
  latestVersion: string;
  updateAvailable: boolean;
  releaseName: string;
  releaseNotes: string;
  releaseUrl: string;
  publishedAt: string | null;
  asset: { name: string; size: number; sha256: string | null; downloadUrl: string; kind: Kind } | null;
  canDownload: boolean;
  platformHint: string;
};
type DownloadStatus = {
  revision: number;
  state: "idle" | "downloading" | "verifying" | "ready" | "error" | "cancelled";
  version: string;
  kind: Kind | null;
  downloadedBytes: number;
  totalBytes: number;
  verifiedPath: string | null;
  sha256: string | null;
  installCommand: string | null;
  platformHint: string;
  error: string | null;
};
type Action = "check_for_updates" | "download_update" | "cancel_update_download" | "open_downloaded_update" | "open_release_page";

const appVersion = ref(packageVersion);
const dialog = ref<HTMLDialogElement>();
const visible = ref(false);
const info = ref<UpdateInfo>();
const status = ref<DownloadStatus>();
const pending = ref<Action>();
const problem = ref<{ message: string; retry: Action }>();
const pageError = ref("");
const notice = ref("");
const copied = ref("");
const manualCopy = ref("");
const checking = computed(() => pending.value === "check_for_updates");
const downloading = computed(() => status.value?.state === "downloading");
const verifying = computed(() => status.value?.state === "verifying" || pending.value === "open_downloaded_update");
const ready = computed(() => status.value?.state === "ready");
const active = computed(() => downloading.value || status.value?.state === "verifying");
const version = computed(() => info.value?.latestVersion || status.value?.version);
const available = computed(() => info.value?.updateAvailable || !!status.value?.version);
const sha256 = computed(() => info.value?.asset?.sha256 || status.value?.sha256);
const platformHint = computed(() => status.value?.platformHint || info.value?.platformHint);
const percent = computed(() => status.value?.totalBytes
  ? Math.min(100, Math.floor(100 * status.value.downloadedBytes / status.value.totalBytes)) : 0);
const trigger = computed(() => {
  if (checking.value) return "正在检查…";
  if (downloading.value) return `下载中 ${percent.value}%`;
  if (verifying.value) return "正在校验…";
  if (ready.value) return "更新已就绪";
  if (available.value) return `有新版本 v${version.value}`;
  return "检查更新";
});
const openLabel = computed(() => {
  switch (status.value?.kind) {
    case "exe": case "msi": return "启动安装程序";
    case "zip": return "在访达中显示安装包";
    default: return "打开安装包所在目录";
  }
});

function size(bytes: number) {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 ** 2) return `${(bytes / 1024).toFixed(1)} KiB`;
  return `${(bytes / 1024 ** 2).toFixed(2)} MiB`;
}

let revision = -1;
let checkGeneration = 0;
let disposed = false;
let unlisten: UnlistenFn | undefined;
let poll: ReturnType<typeof setInterval> | undefined;
function applyStatus(next: DownloadStatus) {
  if (!next || disposed || checking.value || next.revision <= revision) return;
  revision = next.revision;
  status.value = next;
  if (problem.value?.retry === "cancel_update_download" && !downloading.value) problem.value = undefined;
  if (next.state === "error") {
    problem.value = { message: next.error || "下载失败，请重试。", retry: "download_update" };
  }
}

async function readStatus() {
  const generation = checkGeneration;
  try {
    const snapshot = await invoke<DownloadStatus>("update_download_status");
    if (generation === checkGeneration) applyStatus(snapshot);
  }
  catch { /* A later event or the next local status read can recover. */ }
}

// The only startup IPC reads local state. No release query or download is
// triggered by mount, visibility, timers, reconnects or progress events.
onMounted(() => {
  void invoke<string>("app_version").then(value => { if (value) appVersion.value = value; }).catch(() => {});
  void listen<DownloadStatus>("update-progress", event => applyStatus(event.payload), { target: "main" })
    .then(stop => { if (disposed) stop(); else unlisten = stop; })
    .catch(() => { /* Polling remains available if events are unavailable. */ });
  void readStatus();
});
watch(active, running => {
  clearInterval(poll);
  if (running) poll = setInterval(readStatus, 1000);
});
onUnmounted(() => {
  disposed = true;
  unlisten?.();
  clearInterval(poll);
});

async function show() {
  if (visible.value) return;
  visible.value = true;
  if (!available.value && !pending.value) void run("check_for_updates");
  await nextTick();
  dialog.value?.showModal();
}

async function run(action: Action) {
  if (pending.value) return;
  pending.value = action;
  pageError.value = notice.value = copied.value = manualCopy.value = "";
  if (action !== "open_release_page") problem.value = undefined;
  try {
    if (action === "check_for_updates") {
      checkGeneration++;
      status.value = undefined;
      info.value = undefined;
      info.value = await invoke<UpdateInfo>(action);
      appVersion.value = info.value.currentVersion;
    } else if (action === "open_release_page") {
      await invoke(action);
    } else if (action === "open_downloaded_update") {
      const message = await invoke<string>(action);
      if (message === platformHint.value) notice.value = "已在访达中显示安装包。";
      else if (message === status.value?.installCommand) notice.value = "已打开安装包所在目录。";
      else notice.value = message;
    } else {
      applyStatus(await invoke<DownloadStatus>(action));
    }
  } catch (error) {
    if (action === "open_release_page") {
      pageError.value = "无法打开发布页，请检查默认浏览器后重试。";
      return;
    }
    if (action === "open_downloaded_update") await readStatus();
    const retry = action === "open_downloaded_update" && !ready.value ? "download_update" : action;
    problem.value = { message: typeof error === "string" ? error : "无法完成更新操作，请重试。", retry };
  } finally {
    pending.value = undefined;
  }
}

async function copy(value: string) {
  copied.value = manualCopy.value = "";
  try {
    await navigator.clipboard.writeText(value);
    copied.value = value;
  } catch {
    manualCopy.value = value;
  }
}
</script>

<template>
  <div class="update-version">
    <small>正式版 {{ appVersion }}</small>
    <button class="update-trigger" type="button" aria-haspopup="dialog" :class="{ found: available }" @click="show">
      {{ trigger }}
    </button>
  </div>
  <Teleport to="body">
    <dialog v-if="visible" ref="dialog" class="update-dialog" aria-labelledby="update-title" @close="visible = false">
      <div class="section-title">
        <h2 id="update-title">软件更新</h2>
        <button type="button" class="text-action update-close" aria-label="关闭更新窗口" @click="dialog?.close()">×</button>
      </div>
      <p v-if="checking" class="update-wait" role="status">正在从 GitHub Releases 检查更新…</p>
      <template v-else>
        <p v-if="info && !available" class="update-current" role="status">当前已是最新版本 v{{ appVersion }}</p>
        <template v-if="available">
          <div class="update-summary">
            <h3>v{{ appVersion }} <span>→</span> v{{ version }}</h3>
            <span v-if="ready && !verifying" class="badge enabled" role="status">SHA-256 校验通过</span>
            <button v-if="!downloading && !verifying" type="button" class="text-action" :disabled="!!pending" @click="run('check_for_updates')">重新检查</button>
          </div>
          <div v-if="info && !ready" class="update-release">
            <strong>{{ info.releaseName }}</strong>
            <p v-if="info.releaseNotes" class="hint update-notes" tabindex="0" aria-label="更新说明">{{ info.releaseNotes }}</p>
          </div>
          <div v-if="info?.asset || sha256" class="update-package">
            <div v-if="info?.asset" class="update-file">
              <strong>{{ info.asset.name }}</strong><span>{{ size(info.asset.size) }}</span>
            </div>
            <div v-if="sha256" class="update-digest">
              SHA-256 <code :title="sha256">{{ sha256.slice(0, 12) }}…{{ sha256.slice(-12) }}</code>
              <button type="button" class="text-action" aria-label="复制 SHA-256" @click="copy(sha256)">{{ copied === sha256 ? "已复制" : "复制" }}</button>
            </div>
          </div>
          <div v-if="downloading && status" class="update-transfer">
            <progress max="100" :value="percent" aria-label="安装包下载进度" />
            <div><span>{{ size(status.downloadedBytes) }} / {{ size(status.totalBytes) }}</span><strong>{{ percent }}%</strong></div>
          </div>
          <p v-else-if="verifying" class="update-wait" role="status">正在校验 SHA-256…</p>
          <p v-else-if="status?.state === 'cancelled'" class="hint" role="status">下载已取消。</p>
          <p v-if="!active && !problem && platformHint" class="hint">{{ platformHint }}</p>
          <div v-if="ready && status?.installCommand" class="update-command">
            <code>{{ status.installCommand }}</code>
            <button type="button" class="text-action" @click="copy(status.installCommand)">{{ copied === status.installCommand ? "已复制" : "复制命令" }}</button>
          </div>
        </template>
        <label v-if="manualCopy" class="hint">请选中并复制下方内容
          <input readonly :value="manualCopy" @focus="($event.target as HTMLInputElement).select()" />
        </label>
        <p v-if="notice" class="hint" role="status">{{ notice }}</p>
        <p v-if="pageError" class="alert error" role="alert">{{ pageError }}</p>
        <p v-if="problem" class="alert error" role="alert">{{ problem.message }}</p>
        <div v-if="!verifying" class="update-actions">
          <button v-if="downloading" type="button" :disabled="!!pending" @click="run('cancel_update_download')">取消下载</button>
          <template v-else>
            <button type="button" :disabled="!!pending" @click="run('open_release_page')">
              {{ problem ? "打开发布页" : available ? "在浏览器打开发布页" : "前往发布页" }}
            </button>
            <button v-if="problem" type="button" class="primary-action" :disabled="!!pending" @click="run(problem.retry)">重试</button>
            <button v-else-if="ready" type="button" class="primary-action" :disabled="!!pending" @click="run('open_downloaded_update')">{{ openLabel }}</button>
            <button v-else-if="info?.canDownload" type="button" class="primary-action" :disabled="!!pending" @click="run('download_update')">下载并校验更新</button>
            <button v-else-if="!available" type="button" class="primary-action" :disabled="!!pending" @click="run('check_for_updates')">重新检查</button>
          </template>
        </div>
      </template>
    </dialog>
  </Teleport>
</template>
