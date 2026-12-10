<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref } from "vue";
import { invoke } from "@tauri-apps/api/core";
import type { Endpoint } from "./launcher-types";

const props = defineProps<{ endpoint: Endpoint; canProvide: boolean; canReceive: boolean }>();
type Status = {
  local: { state: "idle" | "busy" | "pending" | "connecting" | "active" | "reconnecting"; offer: string | null } | null;
  remote: { source: boolean; receive: boolean; offer: string | null } | null;
  receiving: string | null;
};
type Action = "offer" | "stop" | "accept" | "detach";
const status = ref<Status | null>(null);
const working = ref(false);
const actionError = ref(""), statusError = ref("");
let timer: ReturnType<typeof setTimeout> | undefined, disposed = false, revision = 0;
const localOffer = computed(() => status.value?.local?.offer);
const incoming = computed(() => status.value?.remote?.offer);
const hint = computed(() => {
  const value = status.value;
  if (!value) return "正在读取设备能力…";
  if (value.receiving) return "本机正在接收扩展画面。";
  switch (value.local?.state) {
    case "busy": return "本机桌面正在扩展到其他设备。";
    case "pending": return "等待对方在工作台选择本机并接受邀请。";
    case "connecting": return "正在创建扩展显示器。";
    case "active": return "已扩展，可在系统显示设置中排列屏幕。";
    case "reconnecting": return "正在等待副屏重连。";
  }
  if (!value.remote) return "暂时无法读取对方的屏幕扩展能力。";
  if (incoming.value && props.canReceive) return "对方想使用本机屏幕显示扩展桌面。";
  if (props.canProvide && value.remote.receive) {
    return value.local ? "用所选设备的屏幕显示本机的另一个桌面区域。" : "暂时无法读取本机扩展显示器的状态。";
  }
  if (props.canReceive && value.remote.source) return "对方发起扩展后，可在这里接受邀请。";
  return "这组设备暂不支持此方向的屏幕扩展。";
});
async function refresh() {
  if (disposed || working.value) return;
  clearTimeout(timer);
  const current = ++revision;
  try {
    const value = await invoke<Status>("display_extension_status", { endpoint: props.endpoint });
    if (!disposed && revision === current) {
      status.value = value;
      statusError.value = "";
    }
  } catch (e) {
    if (!disposed && revision === current) { status.value = null; statusError.value = String(e); }
  } finally {
    if (!disposed && revision === current) timer = setTimeout(refresh, 4000);
  }
}
async function act(action: Action, offer?: string | null) {
  if (working.value || disposed) return;
  working.value = true;
  revision++;
  clearTimeout(timer);
  actionError.value = "";
  try { await invoke("display_extension_action", { endpoint: props.endpoint, action, offer: offer ?? null }); }
  catch (e) { if (!disposed) actionError.value = String(e); }
  finally { working.value = false; void refresh(); }
}
onMounted(refresh);
onUnmounted(() => { disposed = true; clearTimeout(timer); });
</script>

<template>
  <section class="quick-action" aria-labelledby="extension-title">
    <div class="quick-action-heading"><div><h2 id="extension-title">屏幕扩展</h2><p class="hint" role="status">{{ hint }}</p></div></div>
    <div class="takeover-controls">
      <button v-if="localOffer" :disabled="working" @click="act('stop', localOffer)">结束屏幕扩展</button>
      <button v-else-if="canProvide" :disabled="working || !status?.remote?.receive || status?.local?.state !== 'idle'" @click="act('offer')">将本机桌面扩展到此设备</button>
      <button v-if="status?.receiving" :disabled="working" @click="act('detach', status.receiving)">退出副屏</button>
      <button v-else-if="canReceive && incoming" :disabled="working" @click="act('accept', incoming)">接受并用本机显示</button>
    </div>
    <p v-if="actionError || statusError" class="hint" role="alert">{{ actionError || statusError }}</p>
  </section>
</template>
