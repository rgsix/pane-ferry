import { invoke } from "@tauri-apps/api/core";
import { decodeIpcEvent, inspectFrame, metadata, pointer, dimensions } from "./receiver-core";
import "./display.css";

const root = document.querySelector<HTMLDivElement>("#app")!;
root.innerHTML = `<canvas aria-label="扩展桌面"></canvas>
  <div role="status">正在连接扩展桌面…</div>
  <div class="toolbar" role="group" aria-label="副屏控制 (F8)">
    <span id="mode">正在协商</span>
    <span id="touch" aria-live="polite">纯显</span>
    <button id="lock" type="button" hidden>锁定纯显</button>
    <button id="exit" type="button" title="退出副屏 (Esc)">退出副屏</button>
  </div>`;
const canvas = root.querySelector("canvas")!;
const status = root.querySelector<HTMLElement>('[role="status"]')!;
const exit = root.querySelector<HTMLButtonElement>("#exit")!;
const lock = root.querySelector<HTMLButtonElement>("#lock")!;
const mode = root.querySelector<HTMLElement>("#mode")!;
const touch = root.querySelector<HTMLElement>("#touch")!;
const context = canvas.getContext("2d", { alpha: false });
let decoder: VideoDecoder | undefined;
let stream: number | undefined;
let closed = false;
let hideControls: number | undefined;

function resetDecoder() {
  if (decoder && decoder.state !== "closed") decoder.close();
  decoder = undefined;
  stream = undefined;
}

function finish(kind: "exit" | "failed") {
  if (closed) return;
  closed = true;
  resetDecoder();
  clearTimeout(hideControls);
  status.textContent = kind === "exit" ? "正在退出副屏…" : "副屏画面无法显示。";
  status.hidden = false;
  void invoke("display_notice", { notice: { kind } }).catch(() => {
    status.textContent = "请按 Alt + F4 关闭副屏。";
  });
}

type Point = { x: number; y: number };
type Command = Point & { epoch: number; button: number; pressed: boolean };
let epoch = 0;
let width = 0;
let height = 0;
let inputEnabled = false;
let localLocked = false;
let last: Point | null = null;
const held = new Set<number>();
const forwarded = new Set<number>();
const queue: Command[] = [];
let writing = false;

function showControls() {
  root.classList.add("controls");
  clearTimeout(hideControls);
  hideControls = window.setTimeout(() => root.classList.remove("controls"), 2400);
}
function updateControls() {
  touch.textContent = !inputEnabled ? "纯显" : localLocked ? "触控已锁定" : "触控已开启";
  lock.hidden = !inputEnabled;
  lock.textContent = localLocked ? "恢复触控" : "锁定纯显";
  root.classList.toggle("interactive", inputEnabled && !localLocked);
}
function useSurface(event?: Record<string, unknown>) {
  held.clear();
  forwarded.clear();
  last = null;
  queue.length = 0;
  epoch = Number(event?.epoch ?? 0);
  inputEnabled = event?.input_enabled === true;
  if (event) {
    if (!Number.isSafeInteger(epoch) || epoch <= 0 || !dimensions(event.width, event.height)
        || (event.scale !== 1 && event.scale !== 2)) throw Error("invalid_display");
    width = Number(event.width);
    height = Number(event.height);
    mode.textContent = `${width}×${height} · ${event.scale === 2 ? "HiDPI 2×" : "1×"}`;
    mode.title = `逻辑桌面 ${event.logical_width}×${event.logical_height}`;
  } else {
    mode.textContent = "正在重连";
  }
  updateControls();
}

// Keep button boundaries ordered across async invokes. Never queue old
// movements behind a click or replay them across a new grant.
async function drain() {
  if (writing) return;
  writing = true;
  try {
    while (!closed && queue.length) {
      const command = queue.shift()!;
      if (command.epoch !== epoch) continue;
      if (command.button >= 1 && command.button <= 3) {
        if (command.pressed) forwarded.add(command.button);
        else forwarded.delete(command.button);
      }
      try { await invoke("display_pointer", { pointer: command }); }
      catch {
        // The native grant may already be revoked while the UI is drawing.
        if (epoch === command.epoch) {
          inputEnabled = false;
          held.clear();
          queue.length = 0;
          updateControls();
        }
      }
    }
  } finally { writing = false; }
}
function send(point: Point, button: number, pressed: boolean) {
  last = point;
  const command = { ...point, epoch, button, pressed };
  if (button === 0 && queue.at(-1)?.button === 0) queue.pop();
  if (queue.length >= 128) { finish("failed"); return; }
  queue.push(command);
  void drain();
}
function release() {
  // Drop unsent clicks on blur or lock, retaining releases for downs that
  // already crossed the IPC boundary.
  if (last && inputEnabled && !localLocked) {
    queue.length = 0;
    for (const button of [...forwarded]) send(last, button, false);
  }
  held.clear();
}
function locationInPicture(event: MouseEvent) {
  if (closed || !inputEnabled || localLocked || !status.hidden ||
      canvas.width !== width || canvas.height !== height) return null;
  const box = canvas.getBoundingClientRect();
  return pointer(event.clientX - box.left, event.clientY - box.top, box.width, box.height, width, height);
}

canvas.onpointerdown = event => {
  const at = locationInPicture(event);
  if (!at || event.button < 0 || event.button > 2 || !event.isPrimary) return;
  event.preventDefault();
  if (canvas.hasPointerCapture?.(event.pointerId) === false && event.isTrusted) canvas.setPointerCapture(event.pointerId);
  held.add(event.button + 1);
  send(at, event.button + 1, true);
};
canvas.onpointermove = event => {
  if (!event.isPrimary) return;
  const at = locationInPicture(event);
  if (at) send(at, 0, false);
};
canvas.onpointerup = event => {
  if (!event.isPrimary || !held.delete(event.button + 1)) return;
  // A captured drag ending over a letterbox releases at its last valid pixel.
  const at = locationInPicture(event) ?? last;
  if (at) send(at, event.button + 1, false);
};
canvas.onpointercancel = release;
canvas.onlostpointercapture = () => { if (held.size) release(); };
canvas.addEventListener("wheel", event => {
  event.preventDefault();
  const at = locationInPicture(event);
  if (!at) return;
  if (event.deltaY) send(at, event.deltaY < 0 ? 4 : 5, true);
  if (event.deltaX) send(at, event.deltaX < 0 ? 6 : 7, true);
}, { passive: false });
window.addEventListener("blur", release);
root.onpointermove = event => { if (event.clientY <= 12) showControls(); };
root.oncontextmenu = event => event.preventDefault();
lock.onclick = () => {
  if (!inputEnabled) return;
  release();
  localLocked = !localLocked;
  updateControls();
  showControls();
};
exit.onclick = () => finish("exit");
window.addEventListener("keydown", event => {
  if (event.key === "Escape") finish("exit");
  if (event.key === "F8") { event.preventDefault(); showControls(); }
  if (event.key === "F5" || (event.ctrlKey && event.code === "KeyR")) event.preventDefault();
});

// Keep at most one IPC acknowledgement in flight. A late decode from a retired
// stream must never hide the reconnect message or acknowledge its replacement.
let latest = 0;
let sending = false;
async function painted(ticket: number) {
  latest = ticket;
  if (sending) return;
  sending = true;
  try {
    while (latest && !closed) {
      const current = latest;
      latest = 0;
      await invoke("display_notice", { notice: { kind: "painted", ticket: current } });
    }
  } catch {
    finish("failed");
  } finally {
    sending = false;
  }
}

async function decode(frame: Record<string, unknown>, payload?: Uint8Array) {
  const surface = metadata(frame);
  const fresh = stream !== frame.stream_id;
  const packet = inspectFrame(frame, surface, fresh, payload);
  if (!context || !packet || typeof frame.ticket !== "number" || !Number.isSafeInteger(frame.ticket) || frame.ticket < 1) throw Error("invalid_frame");
  if (fresh) {
    resetDecoder();
    const config = { codec: packet.codec!, optimizeForLatency: true };
    if (!(await VideoDecoder.isConfigSupported(config)).supported) throw Error("unsupported_codec");
    if (closed) return;
    const { width, height } = surface;
    const current = new VideoDecoder({
      output: image => {
        try {
          if (closed || current !== decoder) return;
          if (image.displayWidth < width || image.displayWidth > width + 1 ||
              image.displayHeight < height || image.displayHeight > height + 1) throw Error("invalid_size");
          if (canvas.width !== width || canvas.height !== height) {
            canvas.width = width;
            canvas.height = height;
          }
          context.drawImage(image, 0, 0, width, height, 0, 0, width, height);
          status.hidden = true;
          void painted(image.timestamp);
        } catch {
          finish("failed");
        } finally {
          image.close();
        }
      },
      error: () => { if (current === decoder) finish("failed"); },
    });
    decoder = current;
    stream = Number(frame.stream_id);
    current.configure(config);
  }
  // Apply backpressure before pulling the next frame. Dropping a compressed
  // delta frame would break all of its dependants.
  while (decoder && decoder.decodeQueueSize >= 4) await new Promise(resolve => setTimeout(resolve, 5));
  if (!closed) decoder!.decode(new EncodedVideoChunk({
    type: packet.key ? "key" : "delta", timestamp: frame.ticket, data: packet.data,
  }));
}

async function receive() {
  try {
    if (!context || typeof VideoDecoder === "undefined") throw Error("decoder_unavailable");
    while (!closed) {
      const message = decodeIpcEvent(await invoke<ArrayBuffer>("display_next"));
      if (closed || !message) break;
      const { event, payload } = message;
      if (event.type === "display.surface") {
        useSurface(event);
        showControls();
      } else if (event.type === "reconnecting") {
        useSurface();
        resetDecoder();
        status.textContent = "连接中断，正在重连…";
        status.hidden = false;
      } else if (event.type === "frame") {
        await decode(event, payload);
      } else throw Error("invalid_message");
    }
  } catch {
    finish("failed");
  }
}
void receive();
