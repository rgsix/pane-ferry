<script setup lang="ts">
import { computed, onUnmounted, reactive, ref, watch } from "vue";
import { invoke } from "@tauri-apps/api/core";
import type { Endpoint } from "./launcher-types";

type Peer = { id: string; name: string; address: string; connected: boolean };
const props = withDefaults(defineProps<{
  endpoint: Endpoint; canProvide: boolean; canReceive: boolean; peers?: Peer[]; showCard?: boolean;
}>(), { peers: () => [], showCard: true });
const emit = defineEmits<{ attention: [] }>();
type Offer = { offer: string | null; pending_ms?: number };
type Status = {
  local: (Offer & { state: "idle" | "busy" | "pending" | "connecting" | "active" | "reconnecting" }) | null;
  remote: (Offer & { source: boolean; receive: boolean }) | null;
  receiving: string | null;
};
type Action = "offer" | "stop" | "accept" | "detach";
type Entry = {
  id: string; status?: Status; revision: number; timer?: ReturnType<typeof setTimeout>;
  localUntil?: number; remoteUntil?: number; expired?: boolean;
  noticed?: string; collapsed?: string; actionError?: string; statusError?: string;
};

const entries = reactive(new Map<string, Entry>());
const selected = computed(() => entries.get(props.endpoint.peerId));
const peer = computed(() => props.peers.find(p => p.id === props.endpoint.peerId));
const working = ref(false);
// The invitation and the selected device card may both disappear before
// the receiver starts. Keep failures visible until dismissed or retried.
const receiverError = ref<{ name: string; message: string }>();
function reportReceiverError(entry: Entry, error: unknown) {
  const name = props.peers.find(p => p.id === entry.id)?.name ?? "对方设备";
  receiverError.value = { name, message: String(error) };
}
const now = ref(performance.now());
let clock: ReturnType<typeof setInterval> | undefined;
function deadline(offer: Offer | null, started: number) {
  const ms = offer?.pending_ms;
  return offer?.offer && typeof ms === "number" && ms >= 0 && ms <= 120000 ? started + ms : undefined;
}
function remaining(until?: number) {
  if (until == null) return "";
  const s = Math.max(0, Math.ceil((until - now.value) / 1000));
  return Math.floor(s / 60) + ":" + String(s % 60).padStart(2, "0");
}
watch(() => [...entries.values()].some(e => e.localUntil != null || e.remoteUntil != null), ticking => {
  clearInterval(clock);
  if (ticking) clock = setInterval(() => { now.value = performance.now(); }, 250);
});

const receiving = computed(() => [...entries.values()].find(e => e.status?.receiving));
const invitations = computed(() => {
  if (!props.canReceive || receiving.value) return [];
  return props.peers.flatMap(p => {
    const entry = entries.get(p.id);
    const remote = entry?.status?.remote;
    if (!p.connected || !entry || !remote?.source || !remote.offer ||
        (entry.remoteUntil != null && entry.remoteUntil <= now.value)) return [];
    return [{ peer: p, entry, offer: remote.offer }];
  });
});
watch(invitations, list => {
  let notify = false;
  for (const { entry, offer } of list) {
    if (entry.noticed !== offer) { entry.noticed = offer; notify = true; }
  }
  if (notify) emit("attention");
});

const status = computed(() => selected.value?.status);
const localOffer = computed(() => status.value?.local?.offer);
const pending = computed(() => status.value?.local?.state === "pending");
const hint = computed(() => {
  const value = status.value;
  if (receiving.value && receiving.value !== selected.value) return "本机正在显示另一台设备的扩展桌面。";
  if (!value) return "正在读取设备能力…";
  if (value.receiving) return "本机正在接收扩展画面。";
  switch (value.local?.state) {
    case "busy": return "本机桌面正在扩展到其他设备。";
    case "pending": {
      if (selected.value?.localUntil != null && selected.value.localUntil <= now.value) return "正在确认邀请状态…";
      const destination = peer.value ? `「${peer.value.name}」` : "对方设备";
      return `等待对方接受。请在${destination}上打开窗渡，点击「接受并用本机显示」。`;
    }
    case "connecting": return "正在创建扩展显示器。";
    case "active": return "已扩展，可在系统显示设置中排列屏幕。";
    case "reconnecting": return "正在等待副屏重连。";
  }
  if (!value.remote) return "暂时无法读取对方的屏幕扩展能力。";
  if (invitations.value.some(item => item.entry === selected.value)) return "请在屏幕扩展邀请中确认是否用本机显示。";
  if (props.canProvide && value.remote.receive) {
    if (selected.value?.expired) return "上次邀请已过期，可以重新发送。";
    return value.local ? "用所选设备的屏幕显示本机的另一个桌面区域。" : "暂时无法读取本机扩展显示器的状态。";
  }
  if (props.canReceive && value.remote.source) return "对方发起扩展后，窗渡会在当前页面提醒你。";
  return "这组设备暂不支持此方向的屏幕扩展。";
});

// Poll connected peers independently of the page and device picker. Bound
// concurrency so a slow peer cannot stall every other invitation.
const queue = new Set<Entry>();
let running = 0;
function enqueue(entry: Entry) {
  clearTimeout(entry.timer);
  queue.add(entry);
  pump();
}
function pump() {
  while (running < 3 && queue.size) {
    const entry = queue.values().next().value!;
    queue.delete(entry);
    running++;
    void refresh(entry).finally(() => { running--; pump(); });
  }
}
async function refresh(entry: Entry) {
  const current = ++entry.revision;
  const started = performance.now();
  try {
    // An invitation may have been cancelled while a different peer owned
    // the screen. Require a new query before showing it again.
    if (receiving.value && receiving.value !== entry && !props.canProvide) {
      entry.status = undefined;
      entry.remoteUntil = undefined;
      return;
    }
    const value = await invoke<Status>("display_extension_status", { endpoint: { peerId: entry.id } });
    if (entry.revision !== current) return;
    now.value = performance.now();
    if (entry.status?.remote?.offer !== value.remote?.offer) entry.actionError = "";
    if (value.local?.state === "idle" && entry.localUntil != null) entry.expired = entry.localUntil <= now.value;
    if (value.local?.offer) entry.expired = false;
    entry.status = value;
    entry.statusError = "";
    entry.localUntil = deadline(value.local, started);
    entry.remoteUntil = deadline(value.remote, started);
  } catch (e) {
    if (entry.revision !== current) return;
    if (entry.status?.receiving) reportReceiverError(entry, e);
    else entry.statusError = String(e);
    entry.status = undefined;
    entry.localUntil = undefined;
    entry.remoteUntil = undefined;
  } finally {
    if (entry.revision === current) {
      let delay = entry.status?.local?.state === "pending" ? 1500 : 4000;
      if (entry.localUntil != null) delay = Math.max(250, Math.min(delay, entry.localUntil - performance.now() + 50));
      entry.timer = setTimeout(() => enqueue(entry), delay);
    }
  }
}
function remove(entry: Entry) {
  entry.revision++;
  clearTimeout(entry.timer);
  queue.delete(entry);
  entries.delete(entry.id);
}
watch(() => {
  const ids = new Set<string>();
  if (props.endpoint.peerId && (props.showCard || props.canProvide)) ids.add(props.endpoint.peerId);
  if (props.canReceive) for (const p of props.peers) if (p.connected) ids.add(p.id);
  return ids;
}, ids => {
  for (const e of entries.values()) if (!ids.has(e.id)) remove(e);
  for (const id of ids) {
    if (entries.has(id)) continue;
    entries.set(id, { id, revision: 0 });
    enqueue(entries.get(id)!);
  }
}, { immediate: true });
onUnmounted(() => {
  for (const e of entries.values()) remove(e);
  clearInterval(clock);
});

async function act(entry: Entry, action: Action, offer?: string | null) {
  if (working.value || entries.get(entry.id) !== entry) return;
  if (action === "accept" && (!invitations.value.some(item => item.entry === entry && item.offer === offer) ||
      (entry.remoteUntil != null && entry.remoteUntil <= performance.now()))) return;
  working.value = true;
  entry.revision++;
  clearTimeout(entry.timer);
  queue.delete(entry);
  entry.actionError = "";
  if (action === "accept") receiverError.value = undefined;
  try {
    await invoke("display_extension_action", { endpoint: { peerId: entry.id }, action, offer: offer ?? null });
    if (action === "stop") entry.localUntil = undefined;
    if (action === "accept" && entry.status && offer) {
      entry.status.receiving = offer;
      entry.remoteUntil = undefined;
    }
  } catch (e) {
    if (action === "accept" || action === "detach") reportReceiverError(entry, e);
    else entry.actionError = String(e);
  } finally {
    working.value = false;
    if (entries.get(entry.id) === entry) enqueue(entry);
  }
}
</script>

<template>
  <section v-if="showCard && selected" class="quick-action screen-extension" aria-labelledby="extension-title">
    <div class="quick-action-heading">
      <span class="action-symbol" aria-hidden="true"><svg width="22" height="22" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"><rect x="2" y="4" width="14" height="11" rx="2"/><path d="M9 15v4m-3 0h6M19 7h2a1 1 0 0 1 1 1v9a1 1 0 0 1-1 1h-5"/></svg></span>
      <div><h2 id="extension-title">屏幕扩展</h2><p class="hint" role="status">{{ hint }}</p></div>
    </div>
    <span v-if="pending && selected.localUntil != null" class="extension-time" role="timer">剩余 {{ remaining(selected.localUntil) }}</span>
    <button v-if="localOffer" :disabled="working" @click="act(selected, 'stop', localOffer)">{{ pending ? "取消邀请" : "结束屏幕扩展" }}</button>
    <button v-else-if="canProvide" :disabled="working || !status?.remote?.receive || status?.local?.state !== 'idle'" @click="act(selected, 'offer')">{{ selected.expired ? "重新发送邀请" : "将本机桌面扩展到此设备" }}</button>
    <button v-if="status?.receiving" :disabled="working" @click="act(selected, 'detach', status.receiving)">退出副屏</button>
    <p v-if="selected.actionError || selected.statusError" class="hint" role="alert">{{ selected.actionError || selected.statusError }}</p>
  </section>
  <div v-if="receiverError || invitations.length" class="extension-invitations" aria-label="屏幕扩展邀请">
    <section v-if="receiverError" class="extension-invite">
      <div class="extension-header">
        <h2>屏幕扩展 · {{ receiverError.name }}</h2>
        <button @click="receiverError = undefined">关闭提示</button>
      </div>
      <p role="alert">{{ receiverError.message }}</p>
    </section>
    <section v-for="{ peer: from, entry, offer } in invitations" :key="from.id + offer" class="extension-invite">
      <button v-if="entry.collapsed === offer" class="extension-expand" @click="entry.collapsed = undefined">查看来自 {{ from.name }} 的屏幕扩展邀请</button>
      <template v-else>
        <div class="extension-header">
          <h2>屏幕扩展邀请</h2>
          <span v-if="entry.remoteUntil != null" class="extension-time" role="timer">剩余 {{ remaining(entry.remoteUntil) }}</span>
        </div>
        <p role="status"><strong>{{ from.name }}</strong> 想用这块屏幕显示扩展桌面。</p>
        <p class="hint">{{ from.address }} · 接受后将全屏显示，可随时退出。</p>
        <div class="extension-buttons">
          <button :disabled="working" @click="entry.collapsed = offer">收起</button>
          <button class="primary-action" :disabled="working" @click="act(entry, 'accept', offer)">接受并用本机显示</button>
        </div>
      </template>
    </section>
  </div>
</template>
