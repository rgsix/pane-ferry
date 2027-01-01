<script setup lang="ts">
import { computed, onMounted, onUnmounted, reactive, ref, shallowRef, watch } from "vue";
import { invoke } from "@tauri-apps/api/core";
import type { Endpoint } from "./launcher-types";

type Peer = { id: string; name: string; address: string; connected: boolean };
const props = withDefaults(defineProps<{
  endpoint: Endpoint; canProvide: boolean; canReceive: boolean; sourceHint?: string; peers?: Peer[]; showCard?: boolean;
  autoAcceptIds?: ReadonlySet<string>; autoAcceptBusy?: boolean; autoAcceptError?: { id: string; message: string };
}>(), { peers: () => [], showCard: true, autoAcceptIds: () => new Set<string>() });
const emit = defineEmits<{
  attention: []; receiverCapability: [peerId: string]; setAutoAccept: [peerId: string, event: Event];
}>();
type Offer = { offer: string | null; pending_ms?: number; allow_input?: boolean };
type Mode = { width?: number; height?: number; scale?: 1 | 2; logical_width?: number; logical_height?: number };
type Status = {
  local: (Offer & Mode & { display_backend?: "virtual" | "extended"; display_name?: string; display_extension_hint?: string;
    state: "idle" | "busy" | "pending" | "connecting" | "active" | "reconnecting" }) | null;
  remote: (Offer & { source: boolean; receive: boolean }) | null;
  receiving: string | null;
  receiver_state?: "connecting" | "active" | "reconnecting";
};
type Action = "offer" | "set_input" | "stop" | "accept" | "detach";
type Entry = {
  id: string; status?: Status; revision: number; timer?: ReturnType<typeof setTimeout>;
  sending?: boolean; localUntil?: number; remoteUntil?: number; expired?: boolean;
  draftTouch?: boolean;
  noticed?: string; collapsed?: string; actionError?: string; statusError?: string;
};

const entries = reactive(new Map<string, Entry>());
const selected = computed(() => entries.get(props.endpoint.peerId));
const peer = computed(() => props.peers.find(p => p.id === props.endpoint.peerId));
const acting = shallowRef<Entry>();
const working = computed(() => !!acting.value);
const hidden = ref(globalThis.document?.hidden ?? false);
// The local receiver can keep reconnecting after its peer goes offline.
const receiver = shallowRef<{ entry: Entry; name: string; offer: string }>();
// Entries are discarded when a peer disconnects. Keep attempts separately
// so even a failed attach or an exit during reconnect consumes this offer.
const handled = new Set<string>();
// The invitation and the selected device card may both disappear before
// the receiver starts. Keep failures visible until dismissed or retried.
const receiverError = ref<{ name: string; message: string }>();
function reportReceiverError(error: unknown) {
  receiverError.value = { name: receiver.value?.name ?? "对方设备", message: String(error) };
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
watch(() => !hidden.value && [...entries.values()].some(e => e.localUntil != null || e.remoteUntil != null), ticking => {
  clearInterval(clock);
  if (ticking) clock = setInterval(() => { now.value = performance.now(); }, 250);
});

const invitations = computed(() => {
  if (!props.canReceive || receiver.value) return [];
  return props.peers.flatMap(p => {
    const entry = entries.get(p.id);
    const remote = entry?.status?.remote;
    if (!p.connected || !entry || !remote?.source || !remote.offer ||
        (remote.pending_ms != null && entry.remoteUntil == null) ||
        (entry.remoteUntil != null && entry.remoteUntil <= now.value)) return [];
    return [{ peer: p, entry, offer: remote.offer }];
  });
});
watch([invitations, working, () => props.autoAcceptIds, () => props.autoAcceptBusy], ([list, busy, ids, saving]) => {
  if (receiver.value || busy || saving) return;
  for (const { peer, entry, offer } of list) {
    const key = peer.id + ":" + offer;
    if (!ids.has(peer.id) || handled.has(key) ||
        (entry.remoteUntil != null && entry.remoteUntil <= performance.now())) continue;
    handled.add(key);
    void act(entry, "accept", offer, undefined, true);
    return;
  }
  let notify = false;
  for (const { entry, offer } of list) {
    if (entry.noticed !== offer) { entry.noticed = offer; notify = true; }
  }
  if (notify) emit("attention");
});

const status = computed(() => selected.value?.status);
const destination = computed(() => props.canProvide && status.value?.remote?.receive ? props.endpoint.peerId : "");
watch(destination, id => emit("receiverCapability", id), { immediate: true });
const localOffer = computed(() => status.value?.local?.offer);
const pending = computed(() => status.value?.local?.state === "pending");
const sourceUnavailable = computed(() => {
  const local = status.value?.local;
  // An older Windows publisher can still propose a physical secondary.
  if (local?.display_backend === "extended") return "本机共享组件仍会使用物理副屏。请更新 Windows 共享组件后重试。";
  return local?.display_extension_hint ?? (local?.display_backend ? undefined : props.sourceHint);
});
const canOffer = computed(() => !!destination.value && !sourceUnavailable.value && status.value?.local?.state === "idle" && !selected.value?.sending);
const showTouch = computed(() => {
  const local = status.value?.local;
  return props.canProvide && typeof local?.allow_input === "boolean" &&
    (!!local.offer || canOffer.value);
});
const touchEnabled = computed(() => localOffer.value
  ? status.value?.local?.allow_input === true
  : selected.value?.draftTouch === true);
const displayMode = computed(() => {
  const local = status.value?.local;
  if (!local?.offer || !local.width || !local.height) return "";
  const pixels = `${local.width} × ${local.height}`;
  if (local.scale !== 2) return local.scale === 1 ? `${pixels} · 1×` : pixels;
  const logical = local.logical_width && local.logical_height
    ? `（逻辑尺寸 ${local.logical_width} × ${local.logical_height}）` : "";
  return `${pixels} · HiDPI 2×${logical}`;
});
const hint = computed(() => {
  const current = receiver.value;
  if (current) {
    const from = `「${current.name}」`;
    if (current.entry.statusError) return `正在确认与${from}的副屏连接状态。`;
    const phase = current.entry.status?.receiver_state;
    if (!current.entry.status?.receiving || phase === "connecting") return `正在连接${from}…`;
    if (phase === "reconnecting") return `连接中断，正在重连${from}…`;
    if (!phase && !props.peers.some(p => p.id === current.entry.id && p.connected)) return `正在等待${from}重新连接。`;
    return current.entry === selected.value ? "本机正在接收扩展画面。" : `本机正在显示另一台设备${from}的扩展桌面。`;
  }
  const value = status.value;
  if (!value) return "正在读取设备能力…";
  switch (value.local?.state) {
    case "busy": return "本机桌面正在扩展到其他设备。";
    case "pending": {
      if (selected.value?.localUntil != null && selected.value.localUntil <= now.value) return "正在确认邀请状态…";
      const destination = peer.value ? `「${peer.value.name}」` : "对方设备";
      return `等待对方接受。请在${destination}上打开窗渡，点击「接受并用本机显示」。`;
    }
    case "connecting": return value.local.display_backend ? "正在连接扩展屏。" : "正在创建扩展显示器。";
    case "active": return "已扩展，可在系统显示设置中排列屏幕。";
    case "reconnecting": return "正在等待副屏重连。";
  }
  if (props.canProvide && sourceUnavailable.value) return sourceUnavailable.value;
  if (!value.remote) return "暂时无法读取对方的屏幕扩展能力。";
  if (invitations.value.some(item => item.entry === selected.value)) return "请在屏幕扩展邀请中确认是否用本机显示。";
  if (props.canProvide && value.remote.receive) {
    if (value.local?.display_backend === "virtual") {
      if (value.local.display_name) return `使用已启用的虚拟显示器「${value.local.display_name}」。对方将看到该屏幕上的全部内容，请先移走私人窗口。`;
      return "对方接受邀请后，Windows 会创建独立虚拟屏，不占用现有显示器。对方将看到虚拟屏上的全部内容。";
    }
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
function cancelPoll(entry: Entry) {
  entry.revision++;
  clearTimeout(entry.timer);
  queue.delete(entry);
}
function bindReceiver(entry: Entry, offer: string) {
  // Manual acceptance and receivers discovered by status count as well.
  handled.add(entry.id + ":" + offer);
  const name = props.peers.find(p => p.id === entry.id)?.name ?? "对方设备";
  receiver.value = { entry, name, offer };
  // Discard both cached and in-flight invitations, but remember which
  // ones the user collapsed or already received a notification for.
  for (const other of entries.values()) {
    if (other === entry || other.sending) continue;
    cancelPoll(other);
    other.status = undefined;
    other.localUntil = other.remoteUntil = undefined;
  }
}
function releaseReceiver(entry: Entry) {
  receiver.value = undefined;
  for (const other of entries.values()) if (other !== entry) enqueue(other);
}
function canPoll(entry: Entry) {
  if (acting.value === entry || entries.get(entry.id) !== entry) return false;
  if (receiver.value) return receiver.value.entry === entry || !!entry.sending;
  return !hidden.value || entry.sending || (props.canReceive && props.autoAcceptIds.has(entry.id));
}
watch(() => props.autoAcceptIds, (ids, previous) => {
  if (!hidden.value || !props.canReceive) return;
  for (const entry of entries.values()) {
    if (ids.has(entry.id) && !previous.has(entry.id)) enqueue(entry);
    else if (!canPoll(entry)) cancelPoll(entry);
  }
});
function enqueue(entry: Entry) {
  if (!canPoll(entry)) return;
  clearTimeout(entry.timer);
  queue.add(entry);
  pump();
}
function pump() {
  while (running < 3 && queue.size) {
    const entry = queue.values().next().value!;
    queue.delete(entry);
    if (!canPoll(entry)) continue;
    running++;
    void refresh(entry).finally(() => { running--; pump(); });
  }
}
async function refresh(entry: Entry) {
  const current = ++entry.revision;
  const started = performance.now();
  try {
    const value = await invoke<Status>("display_extension_status", { endpoint: { peerId: entry.id } });
    if (entry.revision !== current) return;
    if (value.receiving && receiver.value?.offer !== value.receiving) bindReceiver(entry, value.receiving);
    if (value.receiving === null && receiver.value?.entry === entry) releaseReceiver(entry);
    now.value = performance.now();
    if (entry.status?.remote?.offer !== value.remote?.offer || entry.status?.local?.offer !== value.local?.offer) {
      entry.actionError = "";
    }
    if (value.local?.state !== "idle" || typeof value.local.allow_input !== "boolean") entry.draftTouch = false;
    if (value.local?.state === "idle" && entry.localUntil != null) entry.expired = entry.localUntil <= now.value;
    if (value.local?.offer) entry.expired = false;
    // Preserve ownership across a transient status failure until the source
    // explicitly reports that the invitation or active display has ended.
    if (value.local) entry.sending = value.local.state !== "idle" && value.local.state !== "busy";
    entry.status = value;
    entry.statusError = "";
    entry.localUntil = deadline(value.local, started);
    entry.remoteUntil = deadline(value.remote, started);
  } catch (e) {
    if (entry.revision !== current) return;
    // A failed read cannot confirm that the native receiver has exited.
    if (receiver.value?.entry === entry && entry.statusError !== String(e)) reportReceiverError(e);
    entry.statusError = String(e);
    entry.status = undefined;
    entry.localUntil = undefined;
    entry.remoteUntil = undefined;
  } finally {
    if (entry.revision === current && canPoll(entry)) {
      let delay = entry.status?.local?.state === "pending" ? 1500 : 4000;
      if (entry.status?.receiver_state) delay = 500;
      if (entry.localUntil != null) delay = Math.max(250, Math.min(delay, entry.localUntil - performance.now() + 50));
      entry.timer = setTimeout(() => enqueue(entry), delay);
    }
  }
}
function remove(entry: Entry) {
  cancelPoll(entry);
  entries.delete(entry.id);
}
watch(() => {
  const ids = new Set<string>();
  if (receiver.value) ids.add(receiver.value.entry.id);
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
function syncVisibility() {
  if (hidden.value === document.hidden) return;
  hidden.value = document.hidden;
  now.value = performance.now();
  for (const entry of entries.values()) {
    if (!hidden.value) enqueue(entry);
    else if (!canPoll(entry)) cancelPoll(entry);
  }
}
onMounted(() => {
  globalThis.document?.addEventListener("visibilitychange", syncVisibility);
});
onUnmounted(() => {
  globalThis.document?.removeEventListener("visibilitychange", syncVisibility);
  for (const e of entries.values()) remove(e);
  clearInterval(clock);
});

function changeTouch(entry: Entry, event: Event) {
  const input = event.target as HTMLInputElement;
  const allow = input.checked;
  // Keep the last acknowledged grant visible until the local node confirms.
  input.checked = touchEnabled.value;
  if (working.value || entry !== selected.value || !showTouch.value) return;
  if (localOffer.value) return act(entry, "set_input", localOffer.value, allow);
  entry.draftTouch = allow;
  entry.actionError = "";
}

async function act(entry: Entry, action: Action, offer?: string | null, allowInput?: boolean, automatic = false) {
  if (working.value || entries.get(entry.id) !== entry) return;
  const local = entry.status?.local;
  if (action === "offer") {
    if (entry !== selected.value || !canOffer.value || !local) return;
    if (typeof local.allow_input === "boolean") allowInput = entry.draftTouch === true;
  }
  if (action === "set_input" && (!offer || local?.offer !== offer || allowInput == null)) return;
  if (action === "detach" && (receiver.value?.entry !== entry || receiver.value.offer !== offer)) return;
  if (action === "accept") {
    if (!offer || !invitations.value.some(item => item.entry === entry && item.offer === offer) ||
        (entry.remoteUntil != null && entry.remoteUntil <= performance.now())) return;
    bindReceiver(entry, offer);
    receiverError.value = undefined;
    entry.status = undefined;
    entry.remoteUntil = undefined;
  }
  acting.value = entry;
  cancelPoll(entry);
  entry.actionError = "";
  try {
    await invoke("display_extension_action", {
      endpoint: { peerId: entry.id }, action, offer: offer ?? null,
      ...(automatic ? { automatic: true } : {}),
      ...(allowInput == null ? {} : { allowInput }),
    });
    if (action === "offer") {
      entry.sending = true;
      entry.draftTouch = false;
    }
    if (action === "set_input" && local && local.offer === offer) local.allow_input = allowInput;
    if (action === "stop") entry.localUntil = undefined;
  } catch (e) {
    if (action === "accept" || action === "detach") {
      reportReceiverError(e);
      if (action === "accept") releaseReceiver(entry);
    } else entry.actionError = String(e);
  } finally {
    acting.value = undefined;
    if (entries.get(entry.id) === entry) enqueue(entry);
  }
}
</script>

<template>
  <section v-if="receiver || (showCard && selected)" class="quick-action screen-extension" aria-labelledby="extension-title">
    <div class="quick-action-heading">
      <span class="action-symbol" aria-hidden="true"><svg width="22" height="22" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"><rect x="2" y="4" width="14" height="11" rx="2"/><path d="M9 15v4m-3 0h6M19 7h2a1 1 0 0 1 1 1v9a1 1 0 0 1-1 1h-5"/></svg></span>
      <div><h2 id="extension-title">屏幕扩展</h2><p class="hint" role="status">{{ hint }}</p></div>
    </div>
    <button v-if="receiver" :disabled="working" @click="act(receiver.entry, 'detach', receiver.offer)">退出副屏</button>
    <template v-if="selected && (!receiver || localOffer)">
      <span v-if="pending && selected.localUntil != null" class="extension-time" role="timer">剩余 {{ remaining(selected.localUntil) }}</span>
      <button v-if="localOffer" :disabled="working" @click="act(selected, 'stop', localOffer)">{{ pending ? "取消邀请" : "结束屏幕扩展" }}</button>
      <button v-else-if="canProvide" :disabled="working || !canOffer" @click="act(selected, 'offer')">{{ selected.expired ? "重新发送邀请" : "将本机桌面扩展到此设备" }}</button>
      <div v-if="showTouch || displayMode" class="extension-options">
        <label v-if="showTouch" class="extension-touch">
          <input type="checkbox" role="switch" :checked="touchEnabled" :aria-checked="touchEnabled"
            :disabled="working || (!!selected.sending && !localOffer)" @change="changeTouch(selected, $event)" />
          允许副屏触控点击与滚动
          <span v-if="localOffer" aria-hidden="true">{{ touchEnabled ? "已允许触控" : "仅显示画面" }}</span>
        </label>
        <span v-if="displayMode">{{ displayMode }}</span>
      </div>
      <p v-if="selected.actionError || selected.statusError" class="hint" role="alert">{{ selected.actionError || selected.statusError }}</p>
    </template>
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
        <label class="extension-touch extension-auto-accept">
          <input type="checkbox" :checked="autoAcceptIds.has(from.id)" :disabled="autoAcceptBusy || working"
            @change="emit('setAutoAccept', from.id, $event)" />
          自动接受此设备的扩展屏申请
        </label>
        <p v-if="autoAcceptError?.id === from.id" role="alert">{{ autoAcceptError.message }}</p>
        <div class="extension-buttons">
          <button :disabled="working" @click="entry.collapsed = offer">收起</button>
          <button class="primary-action" :disabled="working" @click="act(entry, 'accept', offer)">接受并用本机显示</button>
        </div>
      </template>
    </section>
  </div>
</template>
