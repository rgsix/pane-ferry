#!/usr/bin/env python3
"""Real GTK/GStreamer receiver against an isolated protocol fixture, under Xvfb."""
import base64
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import threading
import time
import uuid
from unittest.mock import patch

root=Path(__file__).resolve().parents[2]
temporary=tempfile.TemporaryDirectory(prefix='lra-rx-')
os.environ['HOME']=temporary.name
sys.path.insert(0,str(root/'apps/linux-client'))
from wire import STATE,private,save,Wire
import clipboard
import clipboard_transfer
clipboard_transfer.helper_binary=lambda _:root/'target/debug/paneferry-network'
from windowhost import Gtk,Gdk,GLib,Gst,GdkPixbuf,Video,Viewer,check_sps,automatic_video_fps
from screen_extension import ScreenReceiver

path=Path(temporary.name)/'publisher.sock'
pipeline=Gst.parse_launch('videotestsrc num-buffers=1 ! video/x-raw,format=I420,width=640,height=480,framerate=30/1 ! openh264enc ! h264parse config-interval=-1 ! video/x-h264,stream-format=byte-stream,alignment=au ! appsink name=out sync=false')
pipeline.set_state(Gst.State.PLAYING)
sample=pipeline.get_by_name('out').emit('try-pull-sample',5*Gst.SECOND)
assert sample,'video fixture encoder unavailable'
buffer=sample.get_buffer();raw=buffer.extract_dup(0,buffer.get_size());pipeline.set_state(Gst.State.NULL)
class PublisherFixture:
    def __init__(self, path, qos=False, remote_only=False):
        self.qos=qos; self.remote_only=remote_only; self.legacy=False;self.transfer_id=None
        self.listener=socket.socket(socket.AF_UNIX);self.listener.bind(str(path));self.listener.listen()
        self.events=[];self.connections=[];self.members={42:dict(window_id=42,title='fixture',width=640,height=480,geometry_revision=1,scale_factor=1)}
        threading.Thread(target=self.serve,daemon=True).start()
    def serve(self):
        while not stop.is_set():
            try: sock,_=self.listener.accept()
            except OSError:return
            self.connections.append(sock)
            threading.Thread(target=self.client,args=(sock,len(self.connections)),daemon=True).start()
    def client(self,sock,stream):
        wire=sock.makefile('rb');seq=0;frame_number=0
        def send(kind,**fields):
            nonlocal seq
            seq+=1;body=dict(type=kind,version=1,session_id='fixture',seq=seq);body.update(fields)
            sock.sendall((json.dumps(body)+'\n').encode())
        def frame(wid, session='fixture'):
            nonlocal frame_number
            frame_number+=1
            identity=dict(frame_id=frame_number) if self.qos else {}
            send('frame',session_id=session,window_id=wid,width=640,height=480,encoded_width=640,encoded_height=480,geometry_revision=1,stream_id=stream,key_frame=True,codec='h264',data=base64.b64encode(raw).decode(),**identity)
        try:
            for line in wire:
                event=json.loads(line);kind=event['type'];self.events.append(event)
                if kind=='hello':send('hello',capabilities=['native.h264','display.extension.source.v1','display.extension.resume.v1']+(['input.key','clipboard.copy','clipboard.bundle'] if self.legacy else ['input.key.logical'])+(['video.qos','video.activity','display.extension.feedback.v1'] if self.qos else [])+(['clipboard.remote-only'] if self.remote_only else []),**({'video_max_fps':75} if self.qos else {}))
                elif kind=='node.info':send('node.info',sharing_enabled=True)
                elif kind=='video.enable':send('video.ready',codec='h264')
                elif kind=='display.extension.attach':
                    assert event['peer_id'] == local['device_id']
                    send('session.snapshot',session_id=event['offer'],mode='extension',
                         windows=[dict(self.members[42],role='desktop')])
                    frame_number=600
                    frame(42,event['offer'])
                elif kind=='display.extension.release':
                    send('display.extension.status',offer=None)
                    return
                elif kind=='video.activity':send('video.activity.changed',state=event['state'],session_id='')
                elif kind=='session.resume':
                    self.controller_socket=sock
                    send('session.snapshot',windows=list(self.members.values()))
                    for wid in self.members:frame(wid)
                elif kind=='clipboard.inline.copy' and event['request_id']=='copy-error-child':send('error',code='clipboard_copy_failed',window_id=event['window_id'])
                elif kind=='clipboard.inline.copy' and event['request_id']=='copy-error-legacy':send('error',code='clipboard_copy_failed')
                elif kind=='clipboard.inline.copy':send('clipboard.inline.data',window_id=event['window_id'],request_id=event['request_id'],bundle=dict(kind='text',text='中文剪贴板 fixture'))
                elif kind=='clipboard.copy.bundle':send('clipboard.bundle',window_id=event['window_id'],request_id=event['request_id'],transfer_id=self.transfer_id)
                elif kind=='input.key.logical' and event['key']=='F2' and event['pressed'] and 43 not in self.members:
                    self.members[43]=dict(window_id=43,parent_id=42,title='preview',role='popup',width=640,height=480,geometry_revision=1,scale_factor=1,presentation=dict(x=200,y=100,width=320,height=240,kind='menu',order=1))
                    send('window.created',**self.members[43]);frame(43)
                elif kind=='window.close.request' and event['window_id']==43:
                    self.members.pop(43,None);send('window.destroyed',window_id=43)
                    frame(43)  # A delayed frame must never resurrect a closed child.
        except OSError:pass
        finally:wire.close();sock.close()
    def close(self):
        self.listener.close()
        for sock in self.connections:
            try:sock.shutdown(socket.SHUT_RDWR)
            except OSError:pass
stop=threading.Event();network_processes=[]
fixture=PublisherFixture(path,qos=True);other_path=Path(temporary.name)/'other.sock';other=PublisherFixture(other_path,remote_only=True)
events,connections=fixture.events,fixture.connections
binary=Path(os.environ.get('CARGO_TARGET_DIR', root/'target'))/'debug/paneferry-network'
def manage(directory,**body):
    with socket.socket(socket.AF_UNIX) as client:
        client.settimeout(10);client.connect(str(directory/'control.sock'))
        client.sendall(json.dumps(body).encode()+b'\n')
        result=json.loads(client.makefile('rb').readline())
        assert 'error' not in result,result
        return result
directories=[STATE/'network',Path(temporary.name)/'publisher-network',Path(temporary.name)/'other-network']
for index,directory in enumerate(directories):
    network_processes.append(subprocess.Popen([str(binary),'serve','--state',str(directory),'--publisher',str(other_path if index==2 else path),'--bulk-agent',str(root/'target/debug/paneferry-agent'),'--listen','127.0.0.1:0'],stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL))
for directory in directories:
    deadline=time.monotonic()+10
    while not (directory/'control.sock').exists():
        assert time.monotonic()<deadline;time.sleep(.02)
remote=manage(directories[1],op='status')
local=manage(directories[0],op='status')
manage(directories[0],op='pair',invitation=manage(directories[1],op='invite')['invitation'],address=remote['listen'])
peer='quic:'+remote['device_id']
remote_other=manage(directories[2],op='status')
manage(directories[0],op='pair',invitation=manage(directories[2],op='invite')['invitation'],address=remote_other['listen'])
other_peer='quic:'+remote_other['device_id']
deadline=time.monotonic()+5
while not (directories[0]/('r-'+remote['device_id']+'.sock')).exists():
    assert time.monotonic()<deadline;time.sleep(.02)
sys.path.insert(0,str(root/'tests/fixtures'))
from legacy_linux_manager import Manager
from types import SimpleNamespace
opened=[]
manager=SimpleNamespace(activate=lambda *_:None,open_viewer=lambda *a,**kw:opened.append((a,kw)))
for invalid in [peer[5:], 'legacy:'+peer[5:], 'quic:invalid', peer.upper()]:
    command=SimpleNamespace(get_arguments=lambda value=invalid:['paneferry','--peer',value,'--session','fixture'])
    assert Manager.command_line(manager,None,command)==1
assert not opened
command=SimpleNamespace(get_arguments=lambda:['paneferry','--peer',peer,'--session','fixture'])
assert Manager.command_line(manager,None,command)==0 and opened[0][0][0]==peer
app=Gtk.Application(application_id='dev.lra.ReceiverFixture');app.register(None)
viewer=Viewer(app,peer,'fixture',session_id='fixture')
other_viewer=None
def until(predicate,timeout=8):
    deadline=time.monotonic()+timeout
    while not predicate():
        assert time.monotonic()<deadline,'condition timed out'
        while Gtk.events_pending():Gtk.main_iteration_do(False)
        time.sleep(.01)
try:
    received=[]
    decoder=Video(lambda pixels,frame_id: received.append(frame_id))
    try:
        decoder.push(dict(width=640,height=480,encoded_width=640,encoded_height=480,
            stream_id=7,key_frame=True,data=base64.b64encode(raw).decode(),frame_id=73))
        until(lambda:received)
        assert received==[73], 'decoder must acknowledge the displayed frame ID'
    finally:decoder.close()
    until(lambda:viewer.ready and viewer.pixels is not None)
    assert (viewer.pixels.get_width(),viewer.pixels.get_height())==(640,480)
    offer = str(uuid.uuid4())
    secondary = ScreenReceiver(peer[5:], offer)
    attempts = []
    class TimeoutOnce(Wire):
        def send(self, **event):
            if event['type'] == 'video.feedback':
                attempts.append(self)
                if len(attempts) == 1:
                    raise TimeoutError('connection_lost')
            return super().send(**event)
    try:
        with patch('screen_extension.Wire', TimeoutOnce):
            threading.Thread(target=secondary.run, daemon=True).start()
            until(lambda: secondary.window.get_visible() and secondary.pixels is not None)
            assert not secondary.window.get_accept_focus()
            assert (secondary.pixels.get_width(),secondary.pixels.get_height())==(640,480)
            until(lambda: secondary.last_status == b'R' and secondary.reconnect_notice.get_visible())
            until(lambda:any(e['type']=='video.feedback' and e['frame_id']==601 for e in events))
            assert secondary.last_status == b'A' and not secondary.reconnect_notice.get_visible()
            assert len(attempts) == 2 and attempts[0] is not attempts[1]
            assert attempts[0].socket.fileno() == -1 and secondary.wire is attempts[1]
            attaches = [e for e in events if e['type']=='display.extension.attach']
            assert [e['offer'] for e in attaches] == [offer, offer]
            assert [e['attempt'] for e in attaches] == [1, 2]
            assert {e['receiver_id'] for e in attaches} == {secondary.resume.receiver_id}
            print('PASS: feedback timeout on an idle display reattaches the same offer and resumes drawing')
        surface = secondary.window.get_window()
        assert surface.get_cursor() == secondary.blank_cursor
        # Dispatch to our own GTK widgets without moving the user's pointer.
        secondary.map_cursor(secondary.window)
        crossing = Gdk.Event.new(Gdk.EventType.ENTER_NOTIFY)
        crossing.x_root, crossing.y_root = 42, 37
        secondary.window.emit('enter-notify-event', crossing)
        motion = Gdk.Event.new(Gdk.EventType.MOTION_NOTIFY)
        motion.x_root, motion.y_root = crossing.x_root, crossing.y_root
        secondary.window.emit('motion-notify-event', motion)
        assert surface.get_cursor() == secondary.blank_cursor, 'stationary pointer became visible'
        motion.x_root += 1
        secondary.window.emit('motion-notify-event', motion)
        assert surface.get_cursor() is None
        first = time.monotonic()
        until(lambda: time.monotonic() - first >= 0.8)
        motion.x_root += 1
        secondary.window.emit('motion-notify-event', motion)
        until(lambda: time.monotonic() - first >= 2.1)
        assert surface.get_cursor() is None, 'a stale timer hid the moving pointer'
        until(lambda: surface.get_cursor() == secondary.blank_cursor, timeout=1.5)
        crossing.x_root, crossing.y_root = motion.x_root + 1, motion.y_root
        secondary.exit_button.emit('enter-notify-event', crossing)
        assert surface.get_cursor() is None
        secondary.view.queue_draw()
        viewer.send_key('F9',True); viewer.send_key('F9',False)
        until(lambda:len([e for e in events if e.get('key')=='F9']) == 2)
    finally:
        secondary.close()
    assert surface.get_cursor() is None and secondary.cursor_timeout is None
    print('PASS: receiver hides only its local pointer, renews idle timeout and restores on exit')
    until(lambda:any(e['type']=='display.extension.release' and e['offer']==offer and
                     e.get('receiver_id')==secondary.resume.receiver_id for e in events))
    assert sum(e['type']=='video.feedback' and e['frame_id']==601 for e in events)==1
    print('PASS: display-extension acknowledgement follows GTK drawing and is not replayed on redraw')
    assert viewer.ready and not viewer.closed.is_set()
    assert viewer.qos_supported and viewer.max_fps==automatic_video_fps(viewer.refresh_millihz,75)
    until(lambda:any(e['type']=='video.feedback' and e['frame_id']==1 for e in events))
    assert any(e['type']=='video.enable' and e['max_fps']==viewer.max_fps and e['feedback'] is True for e in events)
    viewer.metadata(dict(fixture.members[42],visible=False),viewer.epoch)
    assert viewer.window.get_visible() and viewer.restore_button.get_visible(),'a hidden source must keep a usable receiver'
    viewer.restore_button.clicked()
    until(lambda:any(e['type']=='window.focus' and e['window_id']==42 for e in events))
    viewer.metadata(fixture.members[42],viewer.epoch)
    assert not viewer.restore_button.get_visible()
    native=viewer.window.get_window
    viewer.window.get_window=lambda:SimpleNamespace(get_state=lambda:Gdk.WindowState.ICONIFIED)
    viewer.refresh_activity();viewer.window.get_window=native
    until(lambda:any(e['type']=='video.activity' and e['state']=='suspended' for e in events))
    assert all('window_id' not in e for e in events if e['type']=='video.activity')
    viewer.refresh_activity()
    until(lambda:[e for e in events if e['type']=='video.activity'][-1]['state']!='suspended')
    toolbar = viewer.restore_button.get_parent()
    visible_controls = [child for child in toolbar.get_children() if child.get_visible()]
    viewer.metadata(dict(fixture.members[42], page_scale_supported=True, page_scale_factor=1), viewer.epoch)
    assert [child for child in toolbar.get_children() if child.get_visible()] == visible_controls
    assert automatic_video_fps(0)==60 and automatic_video_fps(120_000)==90
    viewer.refresh_video_rate(120_000)
    until(lambda:any(e['type']=='video.configure' and e['max_fps']==75 for e in events))
    viewer.refresh_video_rate(50_000)
    until(lambda:any(e['type']=='video.configure' and e['max_fps']==50 for e in events))
    viewer.im.emit('commit','中文🙂')
    until(lambda:any(e['type']=='input.text.commit' and e['text']=='中文🙂' for e in events))
    viewer.send(type='input.key.logical',key='Return',pressed=True)
    viewer.send(type='input.key.logical',key='Return',pressed=False)
    viewer.logical_keys=False
    viewer.send_key('Return',True); viewer.send_key('Return',False)
    until(lambda:len([e for e in events if e['type']=='input.key'])==2)
    assert all(e['keysym']==Gdk.KEY_Return for e in events if e['type']=='input.key')
    viewer.logical_keys=True
    viewer.send(type='input.pointer',x=120,y=150,button=1,pressed=True)
    viewer.send(type='input.pointer',x=120,y=150,button=1,pressed=False)
    until(lambda:len([e for e in events if e['type']=='input.pointer'])==2)
    before=len([e for e in events if e['type']=='input.pointer'])
    scroll=SimpleNamespace(direction=Gdk.ScrollDirection.SMOOTH,x=120,y=150,get_scroll_deltas=lambda:(True,0.0,.25))
    for _ in range(4):viewer.scroll(viewer.view,scroll)
    until(lambda:len([e for e in events if e['type']=='input.pointer'])==before+2)
    assert [e for e in events if e['type']=='input.pointer'][-2]['button']==5,'smooth scrolling must accumulate fractional deltas'
    viewer.copy_request=('copy-test',clipboard.begin_copy())
    viewer.send(type='clipboard.inline.copy',request_id='copy-test',cut=False)
    until(lambda:viewer.copy_request is None)
    assert Gtk.Clipboard.get(Gdk.SELECTION_CLIPBOARD).wait_for_text()=='中文剪贴板 fixture'
    viewer.paste();until(lambda:any(e['type']=='clipboard.inline.paste' for e in events))
    board=Gtk.Clipboard.get(Gdk.SELECTION_CLIPBOARD)
    image=GdkPixbuf.Pixbuf.new(GdkPixbuf.Colorspace.RGB,True,8,32,24);image.fill(0x3a8050ff)
    board.set_image(image)
    image_bundle=clipboard.read(board);assert image_bundle['kind']=='image'
    clipboard.write(board,image_bundle)
    assert (board.wait_for_image().get_width(),board.wait_for_image().get_height())==(32,24)
    file_bundle=dict(kind='files',entries=[dict(path='folder',size=0,directory=True),dict(path='folder/中文.txt',size=3,directory=False,data=base64.b64encode(b'abc').decode())])
    clipboard.write(board,file_bundle)
    uris=board.wait_for_uris();assert len(uris)==1 and uris[0].endswith('/folder')
    copied=clipboard.read(board);assert copied['kind']=='files' and copied['entries'][1]['data']==base64.b64encode(b'abc').decode()
    viewer.paste();until(lambda:any(e['type']=='clipboard.inline.paste' and e['bundle']['kind']=='files' for e in events))
    try:check_sps(raw,4096,4096);raise AssertionError('false SPS dimensions accepted')
    except ValueError:pass
    for malicious in ['../file','/file','a//b','a\\b']:
        try:clipboard.validate(dict(kind='files',entries=[dict(path=malicious,size=0,directory=False,data='')]));raise AssertionError('unsafe file accepted')
        except ValueError:pass
    for bad in [[{}], [dict(window_id=1,width=1,height=1,geometry_revision=1,parent_id=1)],
                [dict(window_id=1,width=1,height=1,geometry_revision=1)]*2,
                [dict(window_id=i+1,width=2000,height=2000,geometry_revision=1) for i in range(5)]]:
        try:Viewer.validate_windows(bad);raise AssertionError('invalid membership accepted')
        except ValueError:pass
    other_viewer=Viewer(app,other_peer,'other fixture',session_id='fixture')
    until(lambda:other_viewer.ready and other_viewer.pixels is not None)
    assert not other_viewer.qos_supported and '固定 60 fps' in other_viewer.rate_label.get_text()
    assert other_viewer.remote_clipboard_shortcuts
    for key, pressed in [(Gdk.KEY_Control_L, True), (Gdk.KEY_c, True), (Gdk.KEY_c, False), (Gdk.KEY_Control_L, False)]:
        other_viewer.key(SimpleNamespace(keyval=key, state=Gdk.ModifierType.CONTROL_MASK), pressed)
    until(lambda:len([e for e in other.events if e['type']=='input.key.logical'])==4)
    assert not any(e['type'].startswith('clipboard.') for e in other.events), 'Windows remote-only copy must not access the controller clipboard'
    assert not other_viewer.pressed and other_viewer.copy_request is None
    # A desktop/scene is a fixed canvas: letterbox locally, never resize source.
    metadata=dict(other.members[42],surface_type='desktop',role='desktop')
    other_viewer.metadata(metadata,other_viewer.epoch)
    other_viewer.window.resize(1100,600)
    until(lambda:other_viewer.view.get_allocation().width>1000)
    before=len([e for e in other.events if e['type']=='window.configure'])
    deadline_for_resize=time.monotonic()+.2
    until(lambda:time.monotonic()>deadline_for_resize)
    assert len([e for e in other.events if e['type']=='window.configure'])==before
    x,y,w,h=other_viewer.content_rect()
    assert x>0 and abs(w/h-640/480)<.001
    pointer_count=lambda:len([e for e in other.events if e['type']=='input.pointer'])
    before=pointer_count()
    other_viewer.pointer(SimpleNamespace(x=0,y=20),1,True)
    other_viewer.pointer(SimpleNamespace(x=0,y=20),1,False)
    other_viewer.pointer(SimpleNamespace(x=x+w/2,y=y+h/2),1,True)
    other_viewer.pointer(SimpleNamespace(x=0,y=20),1,False)
    until(lambda:pointer_count()==before+2)
    sent=[e for e in other.events if e['type']=='input.pointer'][-2:]
    assert abs(sent[0]['x']-320)<=1 and abs(sent[0]['y']-240)<=1
    assert not sent[1]['pressed'] and not other_viewer.buttons
    other_viewer.metadata(other.members[42],other_viewer.epoch)

    assert viewer.members is not other_viewer.members and viewer.window_id==other_viewer.window_id==42
    viewer.send(type='input.key.logical',key='F2',pressed=True)
    viewer.send(type='input.key.logical',key='F2',pressed=False)
    until(lambda:43 in viewer.members and viewer.members[43].pixels is not None)
    child=viewer.members[43]
    assert child.window.get_transient_for() is viewer.window and set(other_viewer.members)=={42}
    assert child.overlay and not child.window.get_decorated() and not child.window.get_accept_focus()
    assert not any(e['type']=='window.configure' and e.get('window_id')==43 for e in events), 'popup presentation must not resize the source'
    allocation=viewer.view.get_allocation()
    assert abs(child.window.get_size().width-allocation.width/2)<=2
    assert abs(child.window.get_size().height-allocation.height/2)<=2
    child.im.emit('commit','preview child input')
    until(lambda:any(e['type']=='input.text.commit' and e['window_id']==43 for e in events))
    assert not any(e['type']=='input.text.commit' for e in other.events)
    viewer.copy_request=('root-pending',clipboard.begin_copy())
    child.copy_request=('copy-error-child',clipboard.begin_copy())
    child.send(type='clipboard.inline.copy',request_id='copy-error-child',cut=False)
    until(lambda:child.copy_request is None)
    assert viewer.copy_request is not None, 'a child error canceled another window request'
    child.copy_request=('copy-error-legacy',clipboard.begin_copy())
    child.send(type='clipboard.inline.copy',request_id='copy-error-legacy',cut=False)
    until(lambda:child.copy_request is None and viewer.copy_request is None)
    root_native,child_native=viewer.window,child.window
    previous_connections=len(connections)
    fixture.controller_socket.shutdown(socket.SHUT_RDWR)
    until(lambda:len(connections)>previous_connections and viewer.ready and child.ready and child.pixels is not None,timeout=12)
    assert viewer.window is root_native and viewer.members[43].window is child_native, 'reconnect replaced native windows'
    assert all(e['session_id']=='fixture' for e in events if e['type']=='session.resume')
    assert len([e for e in events if e['type']=='input.text.commit'])==2,'input replayed after reconnect'
    assert not any(e['type']=='app.launch' for e in events),'resume relaunched app'
    other_viewer.send(type='input.key.logical',key='F2',pressed=True)
    other_viewer.send(type='input.key.logical',key='F2',pressed=False)
    until(lambda:43 in other_viewer.members and other_viewer.members[43].pixels is not None)
    assert other_viewer.members[43] is not child and other_viewer.members[43].window.get_transient_for() is other_viewer.window
    child.close()
    until(lambda:43 not in viewer.members)
    assert viewer.ready and not viewer.closed.is_set() and other_viewer.members[43].ready
    child.im.emit('commit','stale input')
    assert child.closed.is_set()
    old_epoch=viewer.epoch
    child.image(viewer.pixels,old_epoch,child.revision,object())
    assert child.pending_image is None, 'closed window accepted a late decoded image'
    # The same XID can be reused after a destruction boundary; history is not a live quota.
    for _ in range(130):
        viewer.send(type='input.key.logical',key='F2',pressed=True)
        viewer.send(type='input.key.logical',key='F2',pressed=False)
        until(lambda:43 in viewer.members and viewer.members[43].pixels is not None)
        viewer.members[43].close()
        until(lambda:43 not in viewer.members)
    # Renegotiate the Linux numeric-key/binary-clipboard contract on reconnect.
    fixture.transfer_id=clipboard_transfer.upload(peer,file_bundle);fixture.legacy=True
    fixture.controller_socket.shutdown(socket.SHUT_RDWR)
    until(lambda:viewer.ready and not viewer.logical_keys and viewer.bundle_clipboard,timeout=12)
    viewer.send_key('Return',True);viewer.send_key('Return',False)
    until(lambda:len([e for e in events if e['type']=='input.key'])>=4)
    viewer.key(SimpleNamespace(keyval=Gdk.KEY_c,state=Gdk.ModifierType.CONTROL_MASK),True)
    until(lambda:any(e['type']=='clipboard.copy.bundle' for e in events) and viewer.copy_request is None)
    assert board.wait_for_uris(), 'Linux file copy did not update the local clipboard'
    viewer.paste();until(lambda:any(e['type']=='clipboard.paste.bundle' for e in events))
    pasted=[e for e in events if e['type']=='clipboard.paste.bundle'][-1]
    assert clipboard_transfer.download(peer,pasted['transfer_id'])==file_bundle
    fixture.transfer_id=clipboard_transfer.upload(peer,image_bundle)
    viewer.key(SimpleNamespace(keyval=Gdk.KEY_c,state=Gdk.ModifierType.CONTROL_MASK),True)
    until(lambda:len([e for e in events if e['type']=='clipboard.copy.bundle'])==2 and viewer.copy_request is None)
    assert board.wait_for_image().get_width()==32
    viewer.paste();until(lambda:len([e for e in events if e['type']=='clipboard.paste.bundle'])==2)
    pasted=[e for e in events if e['type']=='clipboard.paste.bundle'][-1]
    assert clipboard_transfer.download(peer,pasted['transfer_id'])==image_bundle
    board.set_text('Linux 文字',-1);viewer.paste()
    until(lambda:any(e['type']=='clipboard.paste' and e['text']=='Linux 文字' for e in events))
    other_viewer.close();viewer.close();until(lambda:viewer.closed.is_set())
    assert [e['window_id'] for e in events if e['type']=='window.close.request']==[43]*131
    assert not any(e['type']=='window.close.request' for e in other.events), 'main close unexpectedly closed a remote window'
    print('Native QUIC: PASS: real GTK image, H.264/SPS bounds, IM/keys/pointer, text/image/file clipboard and reconnect without replay')
    print('Native QUIC: PASS: associated windows, per-window input and child close, native-window retention on reconnect, late-frame rejection, three paired devices with identical session/window IDs')
    print('Native QUIC: PASS: Linux keysym negotiation; text, image and unicode directory/file clipboard over an independent binary QUIC stream')
finally:
    viewer.close()
    if other_viewer:other_viewer.close()
    stop.set();fixture.close();other.close()
    for process in network_processes:
        process.terminate();process.wait(timeout=5)
    temporary.cleanup()
