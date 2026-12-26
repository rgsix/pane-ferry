// Exercise fail-closed scene ownership with delayed/failed compositor teardown.
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import vm from 'node:vm';
const code = readFileSync(new URL('../../apps/linux-agent/gnome-extension/applicationScene.js', import.meta.url), 'utf8')
  .replace(/^import .*;\n/gm, '').replace(/^export /gm, '');
const timerCode = readFileSync(new URL('../../apps/linux-agent/gnome-extension/virtualOutput.js', import.meta.url), 'utf8')
  .replace(/^import .*;\n/gm, '').replace(/^export /gm, '');
class Actor {
  constructor(properties = {}) { Object.assign(this, properties); this.children = []; this.visible = true; this.positions = 0; this.sizes = 0; this.restacks = 0; this.width = 100; this.height = 100; }
  add_child(child) { this.children.push(child); child.parent = this; this.added?.(); }
  get_parent() { return this.parent; }
  get_children() { return this.children; }
  get_last_child() { return this.children.at(-1); }
  set_child_above_sibling(child) { this.restacks++; this.children = this.children.filter(c => c !== child); this.children.push(child); }
  set_position(x,y) { this.positions++; this.x=x; this.y=y; }
  set_size(width,height) { this.sizes++; this.width=width;this.height=height; }
  hide() { this.visible=false; } show() { this.visible=true; }
  destroy() {
    this.destroyed = true;
    if (this.parent) this.parent.children = this.parent.children.filter(c => c !== this);
  }
  connect(name, callback) { this.handlers ??= new Map(); const id=this.handlers.size+1; this.handlers.set(id,{name,callback}); if(name==='child-added')this.added=callback; return id; }
  disconnect(id) { assert.ok(this.handlers.delete(id)); }
  emit(name) { for (const h of this.handlers.values()) if (h.name === name) h.callback(); }
}
function fixture() {
  const rect = {x:0,y:0,width:100,height:100}, area = {...rect};
  const root = {get_buffer_rect:()=>rect, get_transient_for:()=>null, minimized:false};
  const actor = new Actor({meta_window:root}); root.get_compositor_private=()=>actor;
  const stranger = {get_buffer_rect:()=>({x:0,y:0,width:100,height:100}), minimized:false};
  const foreign = new Actor({meta_window:stranger});
  const stage = new Actor();stage.get_actor_at_pos=()=>actor;
  let visibleWindows=[root], allActors=[actor], monitor=0, fail=false;
  const output = {connector:'Meta-1',scale:1,manager:new Actor({get_monitor_for_connector:()=>monitor}), requireRoot:()=>root,close:async()=>{}};
  const timers=[], calls=[];
  const Gio={DBusCallFlags:{NO_AUTO_START:0},DBusSignalFlags:{NONE:0},DBus:{session:{
    call(_b,_p,_i,method,_params,_rt,_flags,_timeout,_cancel,callback){
      calls.push({method,covered:stage.get_last_child()?.background_color?.alpha===255});
      queueMicrotask(()=>callback({call_finish:()=>({deep_unpack:()=>[method==='CreateSession'?'/session':'/stream']})},{}));
    }, signal_subscribe:()=>1,signal_unsubscribe:()=>{},
  }}};
  const GLib={Variant:class{},PRIORITY_DEFAULT:0,SOURCE_CONTINUE:true,SOURCE_REMOVE:false,timeout_add:(_p,_ms,callback)=>timers.push(callback),
    source_remove(id) { assert.ok(timers[id-1]); timers[id-1]=null; }};
  const BridgeTimers = vm.runInNewContext(timerCode+'\nBridgeTimers', {GLib});
  output.timers = new BridgeTimers();
  const Main={sessionMode:{isLocked:false},overview:{hide(){}},activateWindow(){}};
  let scans=0;
  const display=new Actor({get_monitor_geometry:()=>area,sort_windows_by_stacking:scope=>scope,focus_window:root});
  const manager = new Actor();
  const global={stage,get_window_actors:()=>allActors,display,window_manager:manager};
  const Scene=vm.runInNewContext(code+'\nApplicationScene',{Clutter:{Actor,Clone:Actor,PickMode:{REACTIVE:1}},Cogl:{Color:class{constructor(p){Object.assign(this,p)}}},Gio,GLib,Main,global});
  const scene=new Scene(output,()=>{scans++;if(fail)throw Error('gone');return visibleWindows;});
  return {scene,stage,root,foreign,Main,calls,timers,output,actor,display,manager,area,rect,
    paint:()=>stage.emit('before-update'),scans:()=>scans, scope:(v)=>visibleWindows=v,actors:(v)=>allActors=v,
    fail:()=>fail=true,removeMonitor:()=>monitor=-1};
}
{
  const f=fixture(); await f.scene.start();
  assert.ok(f.calls.every(c=>c.covered),'all recording calls occur after opaque cover');
  f.stage.add_child(new Actor()); assert.equal(f.stage.get_last_child(),f.scene.cover);
  assert.equal(f.scene.clones.size,1);
  f.Main.sessionMode.isLocked=true;f.scene.update();assert.equal(f.scene.clones.size,0);
  assert.equal(f.scene.cover.visible,true);assert.equal(f.scene.cover.background_color.alpha,255);
  f.Main.sessionMode.isLocked=false;f.scene.update();assert.equal(f.scene.clones.size,1);
  f.fail();f.scene.update();assert.ok([...f.scene.clones.values()].every(c=>!c.visible));
  await f.scene.close();assert.notEqual(f.scene.cover.destroyed,true,'failed monitor removal keeps opaque cover');
  assert.equal(f.scene.disposeTimer, 1);
  assert.equal(f.timers[0](), true);
  f.removeMonitor();assert.equal(f.timers[0](), false);assert.equal(f.scene.cover.destroyed,true);
  assert.equal(f.scene.disposeTimer, 0);assert.equal(f.output.timers.sources.size, 0);
  assert.equal(f.manager.handlers.size + f.display.handlers.size + f.stage.handlers.size, 0);
}
{
  const f=fixture();f.actors([f.foreign]);
  assert.throws(()=>f.scene.point(20,20,100,100),/window_unavailable/,'foreign actor overlapping a grab cannot receive hidden clicks');
  f.actors([]);assert.deepEqual({...f.scene.point(20,20,100,100)},{x:20,y:20});
  assert.equal(f.scene.cover.visible,true);
  assert.throws(()=>f.scene.point(-1,20,100,100),/window_unavailable/);
  f.removeMonitor();await f.scene.close();
}
console.log('PASS: opaque-before-recording, stage stacking, lock/source loss, fail-closed teardown and foreign input exclusion');

{
  const f = fixture();
  const cover = f.scene.cover, clone = f.scene.clones.get(f.root);
  const counts = () => [cover.positions, cover.sizes, cover.restacks, clone.positions, f.scans()];
  const initial = counts();
  for (let frame = 0; frame < 100; frame++) f.paint();
  assert.deepEqual(counts(), initial, 'unchanged paint must not rebuild the scope, restack or write geometry');
  f.rect.x = 9;
  f.paint();
  assert.equal(clone.x, 9);
  assert.equal(clone.positions, initial[3]+1);
  f.area.x = 5;
  f.area.width = 125;
  f.paint();
  assert.equal(clone.x, 4);
  assert.equal(cover.width, 125);
  assert.equal(cover.sizes, initial[1]+1);
  f.actor.width = 0; f.paint(); assert.equal(clone.visible, false);
  f.actor.width = 100; f.paint(); assert.equal(clone.visible, true);
  f.actor.visible = false; f.paint(); assert.equal(clone.visible, false);
  f.actor.visible = true;
  const popup = {...f.root, get_transient_for:()=>f.root, get_compositor_private:()=>popupActor};
  const popupActor = new Actor({meta_window:popup});
  f.scope([f.root, popup]); f.manager.emit('map'); f.paint();
  assert.equal(cover.get_last_child().source, popupActor);
  f.scope([popup, f.root]); f.display.emit('restacked'); f.paint();
  assert.equal(cover.get_last_child(), clone);
  popup.get_transient_for = () => null;
  f.scope([f.root]); f.paint();
  assert.equal(f.scene.clones.size, 1, 'reparented transient cannot survive the next paint');
  f.root.minimized = true; f.paint(); assert.equal(f.scene.clones.size, 0);
  f.root.minimized = false; f.paint(); assert.equal(f.scene.clones.size, 1);
  f.Main.sessionMode.isLocked = true; f.paint(); assert.equal(f.scene.clones.size, 0);
  f.Main.sessionMode.isLocked = false; f.paint(); assert.equal(f.scene.clones.size, 1);
  f.root.get_compositor_private = () => null;
  f.paint(); assert.equal(f.scene.clones.size, 0, 'lost sources must not leave stale clones');
  f.removeMonitor(); await f.scene.close();
}
console.log('PASS: 100 unchanged paints skip scope and layout writes; geometry, visibility, stacking and scope changes remain live');

for (const beforeClose of [false, true]) {
  const f = fixture();
  if (beforeClose) f.output.timers.disable();
  await f.scene.close();
  f.output.timers.disable();
  assert.equal(f.scene.disposeTimer, 0);
  assert.equal(f.timers.filter(Boolean).length, 0);
  assert.notEqual(f.scene.cover.destroyed, true, 'disable must not expose a monitor still present');
  f.removeMonitor();
  f.output.manager.emit('monitors-changed');
  assert.equal(f.scene.cover.destroyed, true);
  assert.equal(f.stage.handlers.size + f.output.manager.handlers.size, 0);
}
console.log('PASS: disabling during or after scene cleanup cancels polling without uncovering a live output');
