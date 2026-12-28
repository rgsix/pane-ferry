import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import {decodeIpcEvent,metadata,pointer,resizePixels,sourceSize,keysym,logicalKey,annexB,spsInfo,inspectFrame} from '../src/receiver-core.ts';
import {ipcEvent} from './ipc-fixture.ts';
const fixture=JSON.parse(fs.readFileSync(new URL('../../../tests/fixtures/native-video.json',import.meta.url)));
const window=metadata({window_id:1,width:640,height:480,geometry_revision:1,title:'测试'});
function frame(index=0){return {window_id:1,codec:'h264',width:640,height:480,encoded_width:640,encoded_height:480,stream_id:1,key_frame:index===0,geometry_revision:1,data:fixture.frames[index]};}
test('letterbox bars never click a remote window; drags clamp to source edges',()=>{
  assert.equal(pointer(1,250,1000,500,640,480),null);
  assert.deepEqual(pointer(500,250,1000,500,640,480),{x:320,y:240});
  assert.deepEqual(pointer(-30,700,1000,500,640,480,true),{x:0,y:479});
  assert.equal(pointer(0,0,0,500,640,480),null);
});
test('logical resize preserves aspect ratio under protocol pixel budget',()=>{
  assert.deepEqual(resizePixels(1280,720),{width:1280,height:720});
  const scaled=metadata({window_id:1,width:1280,height:960,geometry_revision:1,scale_factor:2});
  assert.deepEqual(resizePixels(640,480,scaled.scale_factor),{width:1280,height:960});
  assert.throws(()=>metadata({...scaled,scale_factor:3}));
  const size=resizePixels(7680,4320);assert.ok(size.width<=4096&&size.height<=2160&&size.width*size.height<=8_000_000);
  assert.ok(Math.abs(size.width/size.height-16/9)<.002);
});
test('original picture follows source dimensions and density without local DPI',()=>{
  assert.deepEqual(sourceSize(window),{width:640,height:480});
  assert.deepEqual(sourceSize(metadata({...window,width:1600,height:1200,scale_factor:2})),{width:800,height:600});
});
test('desktop metadata retains fixed-screen mode and accepts portrait monitors',()=>{
  const screen=metadata({window_id:1,width:1440,height:2560,geometry_revision:1,surface_type:'desktop'});
  assert.equal(screen.desktop,true);
  assert.equal(window.desktop,false);
  assert.deepEqual(pointer(360,640,720,1280,screen.width,screen.height),{x:720,y:1280});
  assert.throws(()=>metadata({window_id:1,width:4096,height:4096,geometry_revision:1,surface_type:'desktop'}));
});
test('real Annex B fixture begins with validated SPS, PPS and IDR',()=>{
  const info=spsInfo(annexB(Uint8Array.from(Buffer.from(fixture.frames[0],'base64'))).find(n=>(n[0]&31)===7));
  assert.deepEqual(info,{width:640,height:480,codec:'avc1.42c01e'});
  assert.equal(inspectFrame(frame(),window,true).key,true);
  for(let i=1;i<fixture.frames.length;i++)assert.equal(inspectFrame(frame(i),window,false).key,false);
});
test('raw IPC reads UTF-8 byte lengths and shares the payload buffer through frame inspection',()=>{
  const control={type:'window.created',title:'窗渡 🪟'};
  assert.deepEqual(decodeIpcEvent(ipcEvent(control)),{event:control});
  for(const index of fixture.frames.keys()){
    const {data,...fields}=frame(index);
    const meta={...fields,type:'frame',title:control.title};
    const raw=ipcEvent(meta,data);
    const padded=new Uint8Array(raw.byteLength+7);
    padded.set(new Uint8Array(raw),3);
    for(const input of [raw,padded.subarray(3,-4)]){
      const {event,payload}=decodeIpcEvent(input);
      assert.deepEqual(event,meta);
      assert.equal(payload.buffer,input.buffer??input);
      assert.deepEqual(payload,new Uint8Array(Buffer.from(data,'base64')));
      const packet=inspectFrame(event,window,index===0,payload);
      assert.equal(packet.data,payload);
      assert.deepEqual(packet,inspectFrame(frame(index),window,index===0));
    }
  }
});
test('empty IPC ends the stream and malformed metadata never reaches the decoder',()=>{
  for(const raw of [undefined,null,new ArrayBuffer(0),new Uint8Array()])assert.equal(decodeIpcEvent(raw),null);
  for(const raw of [
    new Uint8Array(3),new Uint8Array(4),new Uint8Array([255,255,255,255,123,125]),
    new Uint8Array([0,0,0,1,123]),ipcEvent({type:'frame'}).slice(0,-1),
    ipcEvent(null),ipcEvent([]),ipcEvent('frame'),ipcEvent(1),
  ])assert.throws(()=>decodeIpcEvent(raw));
  const invalidUtf8=new Uint8Array(ipcEvent({title:'x'}));
  invalidUtf8[invalidUtf8.length-3]=255;
  assert.throws(()=>decodeIpcEvent(invalidUtf8));
});
test('binary video rejects data conflicts, invalid sizes and missing keyframes',()=>{
  const {data,...meta}=frame();
  const payload=new Uint8Array(Buffer.from(data,'base64'));
  for(const value of [data,null,''])assert.throws(()=>inspectFrame({...meta,data:value},window,true,payload),/invalid_video/);
  for(const bytes of [undefined,new Uint8Array(),new Uint8Array(12*1024*1024+1)]){
    assert.throws(()=>inspectFrame(meta,window,true,bytes),/invalid_video/);
  }
  const delta=new Uint8Array(Buffer.from(fixture.frames[1],'base64'));
  assert.throws(()=>inspectFrame({...meta,key_frame:false},window,true,delta),/missing_keyframe/);
});
test('reconnect cannot start on dependent frames or accept changed geometry',()=>{
  assert.throws(()=>inspectFrame(frame(1),window,true),/missing_keyframe/);
  assert.equal(inspectFrame({...frame(),geometry_revision:2},window,true),null);
  assert.throws(()=>inspectFrame({...frame(),encoded_width:641},window,true));
  assert.throws(()=>inspectFrame({...frame(),width:320},window,true));
  assert.throws(()=>inspectFrame({...frame(),data:'AAAAAWf/////'},window,true));
  assert.throws(()=>inspectFrame({...frame(),stream_id:0},window,true));
  assert.throws(()=>metadata({window_id:1,width:8192,height:480,geometry_revision:1}));
});
test('navigation, right modifiers and shortcuts use the existing keysym wire format',()=>{
  assert.equal(keysym('Control','ControlRight'),0xffe4);
  assert.equal(keysym('ArrowLeft','ArrowLeft'),0xff51);
  assert.equal(keysym('F12','F12'),0xffc9);
  assert.equal(keysym('c','KeyC'),99);
  assert.equal(keysym('Process',''),null);
});
test('Mac logical input uses GTK names and preserves shortcut physical keys',()=>{
  assert.equal(logicalKey('Control','ControlRight'),'Control_R');
  assert.equal(logicalKey('Enter','Enter'),'Return');
  assert.equal(logicalKey('ArrowLeft','ArrowLeft'),'Left');
  assert.equal(logicalKey('!','Digit1'),'1');
  assert.equal(logicalKey(':','Semicolon'),'semicolon');
  assert.equal(logicalKey('Process',''),null);
});
