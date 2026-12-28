#!/usr/bin/env python3
"""Exercise production parsing without loading a decoder for hostile streams."""
import ast, sys, re, json, base64
from pathlib import Path
root = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(root / 'apps/linux-client'))
import wire, clipboard
from display_stream import DisplayFeedback, DisplayResume, receive_display
import os
import queue
import tempfile
import threading
import time
import uuid
from threading import Event
from types import SimpleNamespace
from video_color import carrier_size
from unittest.mock import Mock, patch
source = ast.parse((root/'apps/linux-client/windowhost.py').read_text())
namespace = dict(base64=base64, threading=threading, carrier_size=carrier_size, time=time)
symbols = ('bounds', 'parse_access_unit', 'check_sps', 'validate_sps', 'Video', 'Viewer')
exec(compile(ast.Module(body=[n for n in source.body if isinstance(n, (ast.FunctionDef, ast.ClassDef))
                              and n.name in symbols], type_ignores=[]), '<production>', 'exec'), namespace)
def ue(n):
    bits = bin(n+1)[2:]; return '0'*(len(bits)-1)+bits
def sps(width, height, crop_right=0, refs=1, profile=66, chroma=1, depth=0):
    bits = f'{profile:08b}'+'0'*8+f'{40:08b}'+ue(0)
    if profile == 100: bits += ue(chroma)+ue(depth)+ue(depth)+'00'
    bits += ue(0)+ue(0)+ue(0)+ue(refs)+'0'+ue(width//16-1)+ue(height//16-1)+'11'
    bits += ('1'+ue(0)+ue(crop_right)+ue(0)+ue(0)) if crop_right else '0'
    bits+='1'; bits+='0'*((-len(bits))%8)
    raw=bytes(int(bits[i:i+8],2) for i in range(0,len(bits),8))
    return b'\0\0\1\x67'+raw.replace(b'\0\0',b'\0\0\3')
check = namespace['check_sps']
assert check(sps(640,480),640,480)
assert check(sps(640,480,profile=100),640,480)
for path in (root/'tests/fixtures').glob('windows-444*.json'):
    frame=json.loads(path.read_text())
    assert check(base64.b64decode(frame['data']),frame['encoded_width'],frame['encoded_height']),path
assert not check(b'\0\0\1\x65abc',640,480)
for data,w,h in [(sps(65536,16,(65536-16)//2),16,16),(sps(4096,1920,refs=16),4096,1920),(sps(640,480),320,240),
                 (sps(640,480,profile=100,chroma=3),640,480),(sps(640,480,profile=100,depth=2),640,480)]:
    try: check(data,w,h); raise AssertionError('unsafe SPS accepted')
    except ValueError: pass
class Board:
    def connect(self, signal, callback): self.changed=callback
board=Board();clipboard.watch(board)
token=clipboard.begin_copy();board.changed(board,None)
assert token != clipboard.generation, 'external owner change must invalidate a pending copy'
text=(root/'crates/transport/src/lib.rs').read_text().split('pub fn retry_same_request')[1].split('_ => true')[0]
assert wire.TERMINAL_LAUNCH_ERRORS == set(re.findall(r'"([a-z_]+)"',text))
surface = dict(window_id=1, role='desktop', width=1920, height=1080, geometry_revision=1)
snapshot = dict(session_id='offer', mode='extension', windows=[surface])
frame = dict(type='frame', session_id='offer', codec='h264', key_frame=True, stream_id=1, **surface)
for announcement, sample in [
    (dict(snapshot, mode='desktop'), frame), (dict(snapshot, session_id='previous'), frame),
    (dict(snapshot, windows=[surface, surface]), frame), (snapshot, dict(frame, session_id='previous')),
    (snapshot, dict(frame, window_id=2)), (snapshot, dict(frame, geometry_revision=True)),
]:
    stream = Mock(capabilities=['display.extension.source.v1'])
    stream.until.side_effect = [{'codec':'h264'}, announcement]
    stream.read_message.side_effect = [(sample, None), (dict(type='session.exited', session_id='offer'), None)]
    decoder = Mock()
    try: receive_display(stream, 'offer', Event(), lambda _: decoder)
    except ValueError: pass
    else: raise AssertionError('accepted an unrelated display or surface')
    decoder.push.assert_not_called()

for extras, expected in [([], False), (['video.qos'], False),
                         (['display.extension.feedback.v1'], False),
                         (['video.qos', 'display.extension.feedback.v1'], True)]:
    stream = Mock(capabilities=['display.extension.source.v1', *extras])
    stream.until.side_effect = [{'codec':'h264'}, snapshot]
    stream.read_message.return_value = (dict(type='session.exited', session_id='offer'), None)
    opened = []
    receive_display(stream, 'offer', Event(), lambda writer: opened.append(writer) or Mock())
    enable = stream.send.call_args_list[0].kwargs
    assert enable == dict(type='video.enable', codec='h264', max_fps=60, **({'feedback': True} if expected else {}))
    assert (opened[0] is not None) == expected
    if expected:
        assert opened[0].closed

# The receiver owns one identity even if the first snapshot is lost. Old
# sources reject unknown fields, including on a separate release connection.
resume = DisplayResume()
legacy = Mock(capabilities=['display.extension.source.v1'])
legacy.until.side_effect = [{'codec':'h264'}, snapshot]
legacy.read_message.return_value = (dict(type='session.exited', session_id='offer'), None)
receive_display(legacy, 'offer', Event(), lambda _: Mock(), resume=resume)
assert legacy.send.call_args_list[1].kwargs == dict(type='display.extension.attach', offer='offer')
assert resume.release_fields() == {}
for attempt in (1, 2):
    stream = Mock(capabilities=['display.extension.source.v1', 'display.extension.resume.v1'])
    stream.until.side_effect = [{'codec':'h264'}, EOFError() if attempt == 1 else snapshot]
    stream.read_message.return_value = (dict(type='session.exited', session_id='offer'), None)
    try: receive_display(stream, 'offer', Event(), lambda _: Mock(), resume=resume)
    except EOFError: assert attempt == 1
    assert stream.send.call_args_list[1].kwargs == dict(type='display.extension.attach', offer='offer',
                                                       receiver_id=resume.receiver_id, attempt=attempt)
assert resume.release_fields() == dict(receiver_id=resume.receiver_id)
assert resume.receiver_id != DisplayResume().receiver_id
print('PASS receiver identity, lost snapshot retry and legacy attach/release')

# Simulate a stalled transport while GTK finishes painting two more frames.
entered, resume, complete = Event(), Event(), Event()
sent = []
def blocked_send(**body):
    sent.append(body)
    if len(sent) == 1:
        entered.set()
        resume.wait(2)
    else:
        complete.set()
writer = DisplayFeedback(Mock(send=blocked_send))
writer.painted(1)
assert entered.wait(2)
writer.painted(2)
writer.painted(3)
resume.set()
assert complete.wait(2)
writer.close()
writer.painted(4)
assert sent == [dict(type='video.feedback', frame_id=i) for i in (1, 3)]
print('PASS extension feedback capability negotiation and bounded paint notifications')

# A failed writer cannot leave the receiver decoding buffered frames forever.
for error in (TimeoutError, EOFError, BrokenPipeError, ValueError):
    interrupted = Event()
    stream = Mock(capabilities=['display.extension.source.v1', 'video.qos', 'display.extension.feedback.v1'])
    stream.until.side_effect = [{'codec':'h264'}, snapshot]
    stream.read_message.side_effect = [(frame, None), (frame, None), (dict(type='session.exited', session_id='offer'), None)]
    stream.interrupt.side_effect = interrupted.set
    stream.send.side_effect = [None, None, error('connection_lost')]
    def open_sink(writer):
        def push(_, payload):
            assert payload is None
            writer.painted(1)
            assert interrupted.wait(2)
            writer.painted(2)
        return Mock(push=Mock(side_effect=push))
    try: receive_display(stream, 'offer', Event(), open_sink)
    except ConnectionError: pass
    else: raise AssertionError('feedback failure did not request reattachment')
    stream.interrupt.assert_called_once_with()
    assert stream.send.call_count == 3 and stream.read_message.call_count == 2
print('PASS failed extension feedback interrupts only its own stream and discards buffered frames')
print('PASS coded size, DPB, absent SPS, external clipboard owner, shared terminal-error policy')
print('PASS extension receiver rejects unrelated sessions, modes, extra surfaces and stale geometry')

# Exercise the production pipeline bookkeeping with deterministic sink timing.
access = b'\0' + sps(16, 16) + b'\0\0\0\1\x68pps\0\0\1\x65idr'
params, idr = namespace['parse_access_unit'](access)
assert params == (sps(16, 16)[3:], b'\x68pps') and idr
assert namespace['parse_access_unit'](b'\0\0\1\x41abc\0\0\1') == ((), False)
assert namespace['parse_access_unit'](b'\0\0\1\x41\0\0\3\1\x65') == ((), False)
try: check(access + sps(32, 16), 16, 16)
except ValueError: pass
else: raise AssertionError('second invalid SPS ignored')
gst = Mock(SECOND=1_000_000_000)
gst.Buffer.new_wrapped.side_effect = lambda data: SimpleNamespace()
namespace.update(Gst=gst, GLib=Mock(), GdkPixbuf=Mock())
pictures = []
video = namespace['Video'](lambda _pixels, frame_id: pictures.append(frame_id))
video.source.emit.return_value = gst.FlowReturn.OK
event = dict(stream_id=1, width=16, height=16, encoded_width=16, encoded_height=16,
             data=base64.b64encode(access), key_frame=True)
raw_event = {key: value for key, value in event.items() if key != 'data'}
with patch.object(base64, 'b64decode', side_effect=AssertionError('binary payload decoded as Base64')):
    video.push(raw_event, access)
    assert gst.Buffer.new_wrapped.call_args.args[0] is access
    for invalid in [b'', b'not Annex B', bytearray(access), sps(32,16) + b'\0\0\1\x65idr']:
        try: video.push(raw_event, invalid)
        except ValueError: pass
        else: raise AssertionError('invalid raw H.264 payload accepted')
print('PASS binary access units skip Base64 and preserve Annex B, SPS and byte type checks')
def submit(stream, frame_id):
    video.push(dict(event, stream_id=stream, frame_id=frame_id))
    return video.source.emit.call_args.args[1].pts
def decoded(pts):
    sample = Mock()
    sample.get_caps.return_value.get_structure.return_value.get_value.return_value = 16
    buffer = sample.get_buffer.return_value
    buffer.pts = pts
    buffer.extract_dup.return_value = bytes(16 * 16 * 3)
    return sample

dropped = submit(1, 10)
second = submit(1, 11)
video.sample(Mock(emit=Mock(return_value=decoded(second))))
assert pictures == [11]
replacement = submit(2, 12)
assert replacement > second > dropped and video.generation == 2
stale = decoded(dropped)
video.deliver_rgb(stale)
stale.get_caps.assert_not_called()
assert pictures == [11] and replacement in video.frame_ids
video.color_sample(Mock(emit=Mock(return_value=decoded(replacement))))
video.deliver_rgb(decoded(replacement))
assert pictures == [11, 12]
video.deliver_rgb(decoded(submit(2, None)))
assert pictures == [11, 12, None], 'frames without feedback IDs must remain visible'
interrupted = decoded(submit(2, 13))
interrupted.get_buffer.return_value.extract_dup.side_effect = lambda *_: (submit(3, 14), bytes(16 * 16 * 3))[1]
video.deliver_rgb(interrupted)
assert pictures == [11, 12, None], 'old pixels escaped a concurrent generation change'
for i in range(150): submit(3, i+15)
assert len(video.frame_ids) == 128
video.close()
assert not video.frame_ids and video.size is None
print('PASS mixed Annex B boundaries, SPS validation, dropped frames, PTS generations and bounded feedback')

# Close while a reader still holds the last successfully applied membership.
Viewer = namespace['Viewer']
viewer = Viewer.__new__(Viewer)
viewer.owner = viewer
viewer.members = {1: viewer}
viewer.epoch, viewer.window_id = 1, 1
viewer.closed, viewer.wire, viewer.window = Event(), Mock(), Mock()
viewer.metadata, viewer.layout_overlays, viewer.refresh_activity, viewer.destroy_local = Mock(), Mock(), Mock(), Mock()
snapshot = viewer.apply_members({1: {}}, 1)
viewer.close()
assert snapshot[1] is viewer and not viewer.members
viewer.wire.interrupt.assert_called_once_with()
viewer.destroy_local.assert_called_once_with()
namespace['GLib'].idle_add.side_effect = lambda callback: callback()
late = Mock()
try: viewer.on_ui(late)
except EOFError: pass
else: raise AssertionError('late UI dispatch accepted after close')
late.assert_not_called()

screen = ast.parse((root/'apps/linux-client/screen_extension.py').read_text())
receiver = next(n for n in screen.body if isinstance(n, ast.ClassDef) and n.name == 'ScreenReceiver')
screen_env = dict(GLib=Mock(), threading=Mock())
exec(compile(ast.Module(body=[receiver], type_ignores=[]), '<screen receiver>', 'exec'), screen_env)
ScreenReceiver = screen_env['ScreenReceiver']
receiver = ScreenReceiver.__new__(ScreenReceiver)
receiver.stopped, receiver.window, receiver.wire = Event(), Mock(), Mock()
receiver.close()
receiver.wire.interrupt.assert_called_once_with()
receiver.wire.close.assert_not_called()
print('PASS GTK membership snapshot, stale dispatch rejection and screen owner-only fd close')

# Execute both production receiver loops without Gtk. The fake decoder sees
# the original bytes and the connection negotiates before its first video request.
for extension in (False, True):
    for binary in (False, True):
        stream = Mock(capabilities=['native.h264', 'input.key', 'display.extension.source.v1']
                      + (['local.binary_frame.v1'] if binary else []), video_max_fps=60)
        stream.negotiate_binary_frames.return_value = binary
        stream.until.side_effect = [{'codec':'h264'}, dict(session_id='offer', mode='extension', windows=[surface])]
        sample = dict(frame) if binary else dict(frame, data=base64.b64encode(access))
        payload = access if binary else None
        stream.read_message.side_effect = [(sample, payload), (dict(type='session.exited', session_id='offer'), None)]
        decoder = Mock()
        env = dict(Wire=Mock(return_value=stream), Video=Mock(return_value=decoder),
                   GLib=SimpleNamespace(Error=RuntimeError, idle_add=Mock()))
        if extension:
            receiver = ScreenReceiver.__new__(ScreenReceiver)
            receiver.stopped, receiver.lock = Event(), threading.Lock()
            receiver.offer, receiver.peer, receiver.generation, receiver.resume = 'offer', 'peer', 1, DisplayResume()
            with patch.dict(screen_env, **env, receive_display=receive_display):
                receiver.run()
        else:
            viewer = Viewer.__new__(Viewer)
            viewer.closed, viewer.epoch, viewer.peer_id, viewer.session_id = Event(), 0, 'peer', 'offer'
            viewer.requested_fps, viewer.video_color_requested = 60, '420'
            viewer.outbound, viewer.videos = queue.Queue(), {}
            viewer.on_ui = Mock(return_value={1: viewer})
            with patch.dict(namespace, **env, queue=queue, message=wire.message,
                            negotiate=Mock(return_value='420'), presentation=Mock()):
                viewer.run()
            assert viewer.closed.is_set()
        assert stream.method_calls[0][0] == 'negotiate_binary_frames'
        assert stream.send.call_args_list[0].kwargs['type'] == 'video.enable'
        assert stream.read_message.call_count == 2
        assert all(call.kwargs == {'binary_active': binary} for call in stream.read_message.call_args_list)
        decoder.push.assert_called_once_with(sample, payload)
        decoder.close.assert_called_once_with()
        stream.close.assert_called_once_with()
print('PASS application and extended display negotiate before video.enable and forward raw or legacy frames')

with tempfile.TemporaryDirectory() as state, patch.object(clipboard, 'STATE', Path(state)):
    cache = Path(state) / 'Clipboard'
    cache.mkdir()
    def saved(age, size):
        directory = cache / uuid.uuid4().hex
        directory.mkdir()
        (directory/'nested').mkdir()
        (directory/'nested'/'file').write_bytes(bytes(size))
        changed = time.time() - age
        os.utime(directory, (changed, changed))
        return directory

    active = saved(clipboard.CACHE_AGE + 10, 4)
    expired = saved(clipboard.CACHE_AGE + 5, 2)
    oldest, newest = saved(30, 3), saved(10, 2)
    original = Path(state)/'original'
    original.mkdir()
    (original/'file').write_bytes(b'local')
    link = cache / uuid.uuid4().hex
    link.symlink_to(original, target_is_directory=True)
    unmanaged = cache/'notes'
    unmanaged.mkdir()
    board = Mock()
    board.wait_for_uris.return_value = [(active/'nested'/'file').as_uri()]
    entries = [('new', False, b'xyz')]
    with patch.object(clipboard, 'CACHE_BYTES', 9):
        with clipboard.file_snapshot(board, entries) as directory:
            assert (directory/'new').read_bytes() == b'xyz'
            assert (directory/'new').stat().st_mode & 0o777 == 0o600
            assert cache.stat().st_mode & 0o777 == 0o700
        assert active.exists() and newest.exists() and not expired.exists() and not oldest.exists()
    with patch.object(clipboard, 'CACHE_SNAPSHOTS', 2), patch.object(clipboard, 'active_snapshot', active):
        board.wait_for_uris.return_value = []
        with clipboard.file_snapshot(board, entries) as newest:
            assert active.exists() and not directory.exists()
    with patch.object(clipboard, 'CACHE_BYTES', 5), patch.object(clipboard, 'active_snapshot', active):
        try:
            with clipboard.file_snapshot(board, entries):
                raise AssertionError('protected files displaced by an oversized write')
        except ValueError: pass
    assert active.exists() and link.is_symlink() and (original/'file').read_bytes() == b'local' and unmanaged.exists()
    board.wait_for_uris.return_value = [(active/'nested'/'file').as_uri()]
    before = set(cache.iterdir())
    try:
        with clipboard.file_snapshot(board, entries):
            raise OSError('selection acquisition failed')
    except OSError: pass
    assert set(cache.iterdir()) == before
print('PASS clipboard byte/count/age limits, active URI and owner pins, symlink safety and rollback')

# Selection ownership can be lost after a new snapshot has already been pinned.
with tempfile.TemporaryDirectory() as state, patch.object(clipboard, 'STATE', Path(state)):
    gtk = Mock()
    owners = [Mock(), Mock(), Mock()]
    gtk.Invisible.side_effect = owners
    gtk.selection_owner_set.side_effect = [True, True, False]
    board = Mock()
    board.wait_for_uris.return_value = []
    bundle = dict(kind='files', entries=[dict(path='data', size=1, directory=False, data='YQ==')])
    with patch.dict(sys.modules, {'gi': Mock(), 'gi.repository': SimpleNamespace(Gtk=gtk, Gdk=Mock(), GdkPixbuf=Mock())}):
        clipboard.write(board, bundle)
        first = clipboard.active_snapshot
        clipboard.write(board, bundle)
        second = clipboard.active_snapshot
        owners[0].connect.call_args.args[1]()
        assert first != second and clipboard.active_snapshot == second
        try: clipboard.write(board, bundle)
        except ValueError: pass
        else: raise AssertionError('failed selection acquisition accepted')
        assert set(second.parent.iterdir()) == {first, second}
        assert clipboard.active_snapshot == second
        owners[1].connect.call_args.args[1]()
        assert clipboard.active_snapshot is None
print('PASS delayed selection clear protects the new snapshot and failed acquisition rolls back')
