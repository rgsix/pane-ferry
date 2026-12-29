// @vitest-environment happy-dom
import { afterEach, expect, it, vi } from "vitest";
import { ipcEvent } from "./ipc-fixture";

const { invoke, close } = vi.hoisted(() => ({ invoke: vi.fn(), close: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({invoke}));
vi.mock("@tauri-apps/api/window", () => ({getCurrentWindow: () => ({setTitle:vi.fn(),close})}));
vi.mock("@tauri-apps/api/dpi", () => ({LogicalSize:class {}}));

afterEach(() => {
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  vi.useRealTimers();
  document.body.replaceChildren();
});

it("requests foreground only once for an explicit activation, and stops on reclaim", async () => {
  vi.useFakeTimers();
  vi.stubGlobal("VideoDecoder", class {});
  vi.spyOn(HTMLCanvasElement.prototype,"getContext").mockReturnValue({clearRect() {}} as any);
  document.body.innerHTML='<div id="app"></div>';
  const sent: any[]=[];
  const replies: ((msg: ArrayBuffer) => void)[]=[];
  let opens=0;
  invoke.mockImplementation(async (cmd: string, args: any) => {
    if (cmd === "receiver_open") {
      ++opens;
      const concurrent = opens !== 1;
      return {
        epoch:opens, launch_mode:opens === 2 ? "desktop" : "isolated",
        concurrent_window:concurrent, capabilities:concurrent ? ["window.concurrent.v1"] : ["app.launch_mode"],
        selected_fps:60, max_fps:60, picture_mode:"adapt",
        snapshot:{windows:[7,8].map(window_id=>({window_id,width:640,height:480,geometry_revision:1}))},
      };
    }
    if (cmd === "receiver_send") sent.push(args.body);
    if (cmd === "receiver_next") return new Promise(resolve=>replies.push(resolve));
  });
  await import("../src/receiver");
  const button = document.querySelector<HTMLButtonElement>("#activate")!;
  const retry = document.querySelector<HTMLButtonElement>("#retry")!;
  for (let i=0;i<2;i++) {
    await vi.advanceTimersByTimeAsync(0);
    expect(button.hidden).toBe(true);
    button.click();
    retry.click();
  }
  await vi.advanceTimersByTimeAsync(0);
  expect(button.hidden).toBe(false);
  expect(document.querySelector<HTMLElement>("#isolation")!.hidden).toBe(false);
  const members = document.querySelector<HTMLSelectElement>("#members")!;
  members.value="8";
  members.dispatchEvent(new Event("change"));
  button.click();
  members.value="7";
  members.dispatchEvent(new Event("change"));
  await vi.advanceTimersByTimeAsync(0);
  expect(sent.filter(body=>body.activate!==undefined)).toEqual([{type:"window.focus",window_id:8,activate:true}]);
  expect(sent.at(-1)).toEqual({type:"window.focus",window_id:7});
  replies.at(-1)!(ipcEvent({type:"session.exited"}));
  await vi.advanceTimersByTimeAsync(4000);
  expect(button.hidden).toBe(true);
  expect(document.querySelector("#status")!.textContent).toContain("收回");
  expect(invoke).toHaveBeenCalledWith("receiver_disconnect",{detach:false});
  expect(close).toHaveBeenCalledOnce();
  expect(opens).toBe(3);
});
