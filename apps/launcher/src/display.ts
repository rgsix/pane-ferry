import { invoke } from "@tauri-apps/api/core";
import { decodeIpcEvent, inspectFrame, metadata } from "./receiver-core";
import "./display.css";

const root = document.querySelector<HTMLDivElement>("#app")!;
root.innerHTML = `<canvas aria-label="扩展桌面"></canvas>
  <div role="status">正在连接扩展桌面…</div>
  <button type="button" title="退出副屏 (Esc)">退出副屏</button>`;
const canvas = root.querySelector("canvas")!;
const status = root.querySelector<HTMLElement>('[role="status"]')!;
const exit = root.querySelector("button")!;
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

// Input is local and only controls the overlay. The source owns its pointer.
function showControls() {
  root.classList.add("controls");
  clearTimeout(hideControls);
  hideControls = window.setTimeout(() => root.classList.remove("controls"), 2000);
}
root.onpointermove = event => {
  if (event.movementX || event.movementY) showControls();
};
root.onpointerdown = showControls;
root.oncontextmenu = event => event.preventDefault();
exit.onclick = () => finish("exit");
window.addEventListener("keydown", event => {
  if (event.key === "Escape") finish("exit");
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
      if (event.type === "reconnecting") {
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
