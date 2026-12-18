// Open /tests/display-smoke.html with the launcher's dev server.
// The source is a local H.264 fixture. Only the Tauri IPC boundary is mocked.
import { mockIPC, mockWindows } from "@tauri-apps/api/mocks";
import fixture from "../../../tests/fixtures/native-video.json";

const events: Record<string, unknown>[] = [];
const notices: {kind: string; ticket?: number}[] = [];
const unexpected: string[] = [];
let waiting: ((value: Record<string, unknown>) => void) | undefined;
function push(event: Record<string, unknown>) {
  if (!waiting) { events.push(event); return; }
  const resume = waiting;
  waiting = undefined;
  resume(event);
}
function picture(ticket: number, delta = false) {
  push({type:"frame", window_id:7, codec:"h264", stream_id:ticket, geometry_revision:2,
    width:640, height:480, encoded_width:640, encoded_height:480, key_frame:!delta,
    data:fixture.frames[delta ? 1 : 0], ticket});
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
async function run() {
  await import("../src/display");
  const canvas = document.querySelector("canvas")!;
  const status = document.querySelector<HTMLElement>('[role="status"]')!;
  const button = document.querySelector("button")!;
  const root = document.querySelector<HTMLElement>("#app")!;
  check(getComputedStyle(root).cursor === "none", "cursor visible at rest");
  check(getComputedStyle(canvas).objectFit === "contain", "aspect ratio is not preserved");
  picture(1);
  await until(() => notices.some(n => n.kind === "painted" && n.ticket === 1), "no decoded picture");
  const pixel = canvas.getContext("2d")!.getImageData(320, 240, 1, 1).data;
  check(pixel[0]>200 && pixel[1]<30 && pixel[2]<30 && status.hidden, "expected a painted red fixture");
  push({type:"reconnecting"});
  await until(() => !status.hidden && status.textContent!.includes("重连"), "no reconnect notice");
  window.dispatchEvent(new KeyboardEvent("keydown",{key:"a"}));
  window.dispatchEvent(new ClipboardEvent("paste"));
  canvas.dispatchEvent(new PointerEvent("pointermove",{bubbles:true,movementX:4}));
  canvas.dispatchEvent(new PointerEvent("pointerdown",{bubbles:true}));
  check(getComputedStyle(button).opacity === "1", "exit control is hidden on movement");
  const mode = new URL(location.href).searchParams.get("mode");
  if (mode === "delta") {
    picture(2, true);
    await until(() => notices.some(n => n.kind === "failed"), "accepted dependent frame after reconnect");
    check(!notices.some(n => n.ticket === 2), "invalid frame acknowledged");
  } else {
    picture(2);
    await until(() => notices.some(n => n.kind === "painted" && n.ticket === 2), "no picture after reconnect");
    check(status.hidden, "notice remained over recovered video");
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
