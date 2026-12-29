// @vitest-environment happy-dom
import { afterEach, expect, it, vi } from "vitest";
import { ipcEvent } from "./ipc-fixture";
import fixture from "../../../tests/fixtures/native-video.json";

const invoke = vi.hoisted(() => vi.fn());
vi.mock("@tauri-apps/api/core", () => ({ invoke }));

afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  vi.useRealTimers();
  document.body.replaceChildren();
});

it("maps only painted pixels, releases drags and keeps a local lock across a new grant", async () => {
  vi.useFakeTimers();
  document.body.innerHTML = '<div id="app"></div>';
  vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue({ drawImage() {} } as any);
  vi.stubGlobal("VideoDecoder", class {
    static async isConfigSupported() { return {supported: true}; }
    constructor(private options: VideoDecoderInit) {}
    configure() {}
    close() {}
    decode(chunk: EncodedVideoChunk) {
      this.options.output({ displayWidth:640, displayHeight:480, timestamp:chunk.timestamp, close() {} } as VideoFrame);
    }
  });
  vi.stubGlobal("EncodedVideoChunk", class { constructor(data: object) { Object.assign(this, data); } });
  let receive!: (data: ArrayBuffer) => void;
  const sent: any[] = [];
  const notices: any[] = [];
  invoke.mockImplementation(async (name, args) => {
    if (name === "display_next") return new Promise(resolve => { receive = resolve; });
    if (name === "display_pointer") sent.push(args.pointer);
    else if (name === "display_notice") notices.push(args.notice);
    else throw Error("unexpected command");
  });
  await import("../src/display");
  const canvas = document.querySelector("canvas")!;
  const lock = document.querySelector<HTMLButtonElement>("#lock")!;
  const root = document.querySelector("#app")!;
  vi.spyOn(canvas, "getBoundingClientRect").mockReturnValue(new DOMRect(10,20,1000,600));
  async function grant(epoch: number, enabled: boolean) {
    receive(ipcEvent({type:"display.surface",width:640,height:480,scale:2,logical_width:320,
      logical_height:240,epoch,input_enabled:enabled}));
    await vi.advanceTimersByTimeAsync(0);
  }
  function pointer(kind: string, x: number, y: number, button = 0) {
    canvas.dispatchEvent(new PointerEvent(kind, {isPrimary:true, pointerId:1, clientX:x, clientY:y, button, bubbles:true}));
  }
  function wheel(x: number) {
    // happy-dom's WheelEvent currently omits inherited mouse coordinates.
    const event = new WheelEvent("wheel", { deltaY:1, deltaX:-1 });
    Object.defineProperties(event, { clientX: {value:x}, clientY:{value:320} });
    canvas.dispatchEvent(event);
  }
  await grant(1,false);
  receive(ipcEvent({type:"frame",ticket:1,window_id:1,codec:"h264",stream_id:1,key_frame:true,
    width:640,height:480,geometry_revision:1,encoded_width:640,encoded_height:480},fixture.frames[0]));
  await vi.advanceTimersByTimeAsync(0);
  expect(notices).toEqual([{kind:"painted",ticket:1}]);
  expect(root.textContent).toContain("640×480 · HiDPI 2×");
  expect(lock.hidden).toBe(true);
  pointer("pointerdown",510,320);
  wheel(510);
  await grant(2,true);
  expect(root.textContent).toContain("触控已开启");
  pointer("pointerdown",109,320);
  pointer("pointermove",910,320);
  wheel(90);
  expect(sent).toEqual([]);
  pointer("pointerdown",510,320,2);
  pointer("pointermove",909,619);
  pointer("pointerup",930,620,2);
  wheel(110);
  await vi.advanceTimersByTimeAsync(0);
  expect(sent).toEqual([
    {epoch:2,x:320,y:240,button:3,pressed:true},
    {epoch:2,x:639,y:479,button:0,pressed:false},
    {epoch:2,x:639,y:479,button:3,pressed:false},
    {epoch:2,x:0,y:240,button:5,pressed:true},
    {epoch:2,x:0,y:240,button:6,pressed:true},
  ]);
  pointer("pointerdown",510,320);
  lock.click();
  await vi.advanceTimersByTimeAsync(0);
  expect(sent.at(-1)).toMatchObject({button:1,pressed:false});
  const count = sent.length;
  pointer("pointerdown",510,320);
  wheel(510);
  await grant(3,false);
  await grant(4,true);
  expect(root.textContent).toContain("触控已锁定");
  pointer("pointerdown",510,320);
  expect(sent).toHaveLength(count);
  lock.click();
  pointer("pointerdown",510,320);
  await vi.advanceTimersByTimeAsync(0);
  expect(sent.at(-1)).toMatchObject({epoch:4,button:1,pressed:true});
  receive(ipcEvent({type:"reconnecting"}));
  await vi.advanceTimersByTimeAsync(2500);
  pointer("pointerup",510,320);
  expect(sent).toHaveLength(count+1);
  expect(root.classList.contains("controls")).toBe(false);
  pointer("pointermove",510,4);
  expect(root.classList.contains("controls")).toBe(true);
  document.querySelector<HTMLButtonElement>("#exit")!.click();
  expect(notices.at(-1)).toEqual({kind:"exit"});
});
