// Open /tests/display-smoke.html with the launcher's dev server.
// The source is a local H.264 fixture. Only the Tauri IPC boundary is mocked.
import { mockIPC, mockWindows } from "@tauri-apps/api/mocks";
import fixture from "../../../tests/fixtures/native-video.json";
import { ipcEvent } from "./ipc-fixture";

const events: ArrayBuffer[] = [];
const notices: {kind: string; ticket?: number}[] = [];
const unexpected: string[] = [];
let waiting: ((value: ArrayBuffer) => void) | undefined;
function push(event: ArrayBuffer) {
  if (!waiting) { events.push(event); return; }
  const resume = waiting;
  waiting = undefined;
  resume(event);
}
function picture(stream: number, ticket: number, index: number) {
  push(ipcEvent({type:"frame", window_id:1, codec:"h264", stream_id:stream, geometry_revision:2,
    width:640, height:480, encoded_width:640, encoded_height:480, key_frame:index === 0,
    ticket}, fixture.frames[index]));
}
mockWindows("display-test");
mockIPC((command, args) => {
  if (command === "display_next") return events.shift() ?? new Promise(resolve => { waiting = resolve; });
  if (command === "display_notice") { notices.push((args as any).notice); return; }
  unexpected.push(command);
});

function check(ok: boolean, message: string) { if (!ok) throw Error(message); }
async function until(check: () => boolean, message: string) {
  const start = performance.now();
  while (!check()) {
    if (performance.now()-start > 5000 || notices.some(n => n.kind === "failed")) throw Error(message);
    await new Promise(resolve => setTimeout(resolve, 15));
  }
}
function localInput(canvas: HTMLCanvasElement) {
  canvas.dispatchEvent(new KeyboardEvent("keydown", {key:"a", bubbles:true}));
  canvas.dispatchEvent(new ClipboardEvent("paste", {bubbles:true}));
  canvas.dispatchEvent(new PointerEvent("pointermove", {bubbles:true, movementX:4}));
  canvas.dispatchEvent(new PointerEvent("pointerdown", {bubbles:true}));
}

async function play(canvas: HTMLCanvasElement, status: HTMLElement, firstTicket: number) {
  const context = canvas.getContext("2d")!;
  check(fixture.frames.length >= 3, "expected a keyframe and multiple dependent frames");
  for (const index of fixture.frames.keys()) {
    const ticket = firstTicket + index;
    // All frames are red. Clear the sample so an old picture can't count
    // as a new paint. Pace by ACK to exclude legitimate coalesced feedback.
    context.clearRect(320, 240, 1, 1);
    picture(firstTicket, ticket, index);
    await until(() => notices.length >= ticket, "no paint for ticket " + ticket);
    const notice = notices[ticket - 1];
    check(notice.kind === "painted" && notice.ticket === ticket, "out-of-order paint " + ticket);
    const pixel = context.getImageData(320, 240, 1, 1).data;
    check(pixel[0]>200 && pixel[1]<30 && pixel[2]<30 && status.hidden, "missing picture " + ticket);
    if (index === 1) localInput(canvas);
  }
  return firstTicket + fixture.frames.length;
}

async function run() {
  await import("../src/display");
  const canvas = document.querySelector("canvas")!;
  const status = document.querySelector<HTMLElement>('[role="status"]')!;
  const button = document.querySelector<HTMLButtonElement>("#exit")!;
  const root = document.querySelector<HTMLElement>("#app")!;
  check(getComputedStyle(root).cursor === "none", "cursor visible at rest");
  check(getComputedStyle(canvas).objectFit === "contain", "aspect ratio is not preserved");
  const next = await play(canvas, status, 1);
  push(ipcEvent({type:"reconnecting"}));
  await until(() => !status.hidden && status.textContent!.includes("重连"), "no reconnect notice");
  localInput(canvas);
  await until(() => getComputedStyle(button.parentElement!).opacity === "1", "exit control is hidden at the top edge");
  const mode = new URL(location.href).searchParams.get("mode");
  if (mode === "delta") {
    picture(next, next, 1);
    await until(() => notices.some(n => n.kind === "failed"), "accepted dependent frame after reconnect");
    check(!notices.some(n => n.ticket === next), "invalid frame acknowledged");
  } else {
    await play(canvas, status, next);
    if (mode === "escape") {
      await until(() => getComputedStyle(root).cursor === "none", "idle pointer did not disappear");
      window.dispatchEvent(new KeyboardEvent("keydown", {key:"Escape"}));
    } else button.click();
    await until(() => notices.some(n => n.kind === "exit"), "exit was ignored");
  }
  check(unexpected.length === 0 && notices.every(n => ["painted", "exit", "failed"].includes(n.kind)), "unexpected command");
  document.title = "PASS";
}
run().catch(e => { document.title = "FAIL " + e; });
