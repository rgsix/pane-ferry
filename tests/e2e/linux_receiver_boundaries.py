#!/usr/bin/env python3
"""Exercise production parsing without loading a decoder for hostile streams."""
import ast, sys, re, json, base64
from pathlib import Path
root = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(root / 'apps/linux-client'))
import wire, clipboard
from display_stream import DisplayFeedback, DisplayResume, receive_display
from threading import Event
from unittest.mock import Mock
source = ast.parse((root/'apps/linux-client/windowhost.py').read_text())
namespace = {}
exec(compile(ast.Module(body=[n for n in source.body if isinstance(n,ast.FunctionDef) and n.name in ('bounds','check_sps','parameter_sets')], type_ignores=[]), '<production>', 'exec'), namespace)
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
    stream.read.side_effect = [sample, dict(type='session.exited', session_id='offer')]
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
    stream.read.return_value = dict(type='session.exited', session_id='offer')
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
legacy.read.return_value = dict(type='session.exited', session_id='offer')
receive_display(legacy, 'offer', Event(), lambda _: Mock(), resume=resume)
assert legacy.send.call_args_list[1].kwargs == dict(type='display.extension.attach', offer='offer')
assert resume.release_fields() == {}
for attempt in (1, 2):
    stream = Mock(capabilities=['display.extension.source.v1', 'display.extension.resume.v1'])
    stream.until.side_effect = [{'codec':'h264'}, EOFError() if attempt == 1 else snapshot]
    stream.read.return_value = dict(type='session.exited', session_id='offer')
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
    stream.read.side_effect = [frame, frame, dict(type='session.exited', session_id='offer')]
    stream.interrupt.side_effect = interrupted.set
    stream.send.side_effect = [None, None, error('connection_lost')]
    def open_sink(writer):
        def push(_):
            writer.painted(1)
            assert interrupted.wait(2)
            writer.painted(2)
        return Mock(push=Mock(side_effect=push))
    try: receive_display(stream, 'offer', Event(), open_sink)
    except ConnectionError: pass
    else: raise AssertionError('feedback failure did not request reattachment')
    stream.interrupt.assert_called_once_with()
    assert stream.send.call_count == 3 and stream.read.call_count == 2
print('PASS failed extension feedback interrupts only its own stream and discards buffered frames')
print('PASS coded size, DPB, absent SPS, external clipboard owner, shared terminal-error policy')
print('PASS extension receiver rejects unrelated sessions, modes, extra surfaces and stale geometry')
