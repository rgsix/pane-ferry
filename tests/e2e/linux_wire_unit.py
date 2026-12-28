#!/usr/bin/env python3
"""Actual sockets: idle desktop survives; requests and partial bodies expire."""
import json, struct, sys, socket, threading, time
from pathlib import Path
from unittest.mock import Mock, patch
sys.path.insert(0, str(Path(__file__).resolve().parents[2] / 'apps/linux-client'))
from wire import Wire

def pair():
    left, right = socket.socketpair()
    wire = Wire.__new__(Wire); wire.socket = left; left.setblocking(False)
    wire.buffer = bytearray(); wire.lock = threading.Lock()
    return wire, right

wire, other = pair()
received = []
thread = threading.Thread(target=lambda: received.append(wire.read())); thread.start()
time.sleep(16)
assert thread.is_alive(), 'idle stream must outlive the old 15 second timeout'
other.sendall(b'{"version":1,"type":"frame"}\n')
thread.join(2); assert received[0]['type'] == 'frame'
wire.close(); other.close()
wire, other = pair()
try:
    wire.read(timeout=.03)
    raise AssertionError('request timeout missing')
except TimeoutError: pass
# An already partial body must have an absolute deadline even with no request deadline.
wire.buffer.extend(b'{')
real_select = __import__('select').select
with patch('wire.select.select', return_value=([], [], [])) as wait:
    try:
        wire.read(); raise AssertionError('partial body timeout missing')
    except TimeoutError: pass
    assert 0 < wait.call_args.args[3] <= 15
wire.close(); other.close()
print('PASS idle stream, request deadline, partial packet deadline')

# Count bytes visited instead of relying on wall-clock microbenchmarks.
class TracedBuffer(bytearray):
    scanned = 0
    def find(self, target, start=0):
        end = super().find(target, start)
        self.scanned += (len(self) if end == -1 else end + 1) - start
        return end

wire, other = pair()
wire.buffer = TracedBuffer()
payload = b'{"version":1,"data":"' + b'a' * (2 * 1024 * 1024) + b'"}\n{"version":1,"type":"next"}\n'
sender = threading.Thread(target=other.sendall, args=(payload,))
sender.start()
assert len(wire.read(timeout=3)['data']) == 2 * 1024 * 1024
assert wire.read(timeout=3)['type'] == 'next'
sender.join(2)
assert wire.buffer.scanned == len(payload)
wire.close(); other.close()

wire, other = pair()
interrupted = threading.Event()
def reader():
    try: wire.read()
    except EOFError: interrupted.set()
thread = threading.Thread(target=reader)
thread.start()
wire.interrupt()
thread.join(2)
assert interrupted.is_set() and wire.socket.fileno() >= 0
wire.close(); other.close()
assert wire.socket.fileno() == -1
print('PASS linear scan across fragmented lines, buffered next line and interrupt without fd close')

hello = {'version': 1, 'type': 'hello', 'capabilities': ['local.binary_frame.v1']}
ready = b'{"version":1,"type":"local.binary_frame.ready"}\n'
meta = b'{"version":1,"type":"frame","seq":2,"codec":"h264","window_id":1}'
raw = b'\0\n\xff{\0PFB'
control = b'{"version":1,"type":"window.destroyed","seq":3}\n'
def header(m, p):
    return struct.pack('>4sII', b'\0PFB', m, p)

wire, other = pair()
assert not wire.negotiate_binary_frames({'capabilities': ['native.h264']})
assert not real_select([other], [], [], 0)[0]
other.sendall(b'{"version":1,"type":"frame","data":"AA=="}\n')
assert wire.read_message() == ({'version':1, 'type':'frame', 'data':'AA=='}, None)
other.sendall(ready + header(len(meta), len(raw)) + meta + raw + control)
assert wire.negotiate_binary_frames(hello)
assert json.loads(other.recv(4096)) == {'type': 'local.binary_frame.enable', 'version': 1}
assert wire.read_message(binary_active=True) == (json.loads(meta), raw)
assert wire.read_message(binary_active=True) == (json.loads(control), None)
wire.close(); other.close()
print('PASS legacy JSON, exact binary handshake, buffered ready/frame/control boundaries and embedded newlines')

for invalid in [
        b'{"type":"local.binary_frame.ready","version":2}\n',
        b'{"type":"local.binary_frame.ready","version":true}\n',
        b'{"type":"local.binary_frame.ready","version":1.0}\n',
        b'{"type":"local.binary_frame.ready","version":1,"seq":1}\n',
        b'{"type":"local.binary_frame.ready","version":1,"version":1}\n',
        b'{"type":"video.ready","version":1}\n', b'\0', ready[:-1]]:
    wire, other = pair()
    other.sendall(invalid); other.shutdown(socket.SHUT_WR)
    try: wire.negotiate_binary_frames(hello)
    except (ValueError, EOFError): pass
    else: raise AssertionError('invalid binary ready accepted')
    wire.close(); other.close()

def reject(data, active=True):
    wire, other = pair()
    wire.buffer.extend(data)
    # No pending input is needed to reject these prefixes. In particular,
    # invalid metadata must fail before requesting even one payload byte.
    with patch.object(wire, '_receive', side_effect=AssertionError('unexpected body read')):
        try: wire.read_message(binary_active=active)
        except ValueError: pass
        else: raise AssertionError('invalid packet accepted')
    wire.close(); other.close()

reject(b'\0', False)
reject(ready, False)
reject(ready)
reject(b'{"type":"frame","version":1,"data":"AA=="}\n')
reject(b'\0PFZ' + header(1,1)[4:])
for m,p in [(0,1),(1,0),(65537,1),(1,12*1024*1024+1),(2**32-1,2**32-1)]:
    reject(header(m,p))
for invalid in [
        b'[]', b'null', b'{', b'\xff', b'{"version":true,"type":"frame"}',
        b'{"version":1.0,"type":"frame"}', b'{"version":2,"type":"frame"}',
        b'{"version":1,"type":"hello"}', b'{"version":1,"type":"frame","data":null}',
        b'{"version":1,"type":"frame","png":""}', b'{"version":1,"type":"frame","x":NaN}',
        b'{"version":1,"type":"frame","seq":1,"\\u0073eq":2}', meta + b'{}',
        meta.decode().encode('utf-16')]:
    reject(header(len(invalid), 12*1024*1024) + invalid)
print('PASS unsolicited/invalid ready, unnegotiated NUL, bad header and ambiguous metadata rejected before body reads')

wire, other = pair()
maximum_meta = meta.ljust(65536)
maximum_payload = raw * (12 * 1024 * 1024 // len(raw))
assert len(maximum_payload) == 12 * 1024 * 1024
def send_maximum():
    for byte in header(len(maximum_meta), len(maximum_payload)):
        other.sendall(bytes([byte]))
    other.sendall(maximum_meta)
    other.sendall(maximum_payload)
    other.sendall(control)
sender = threading.Thread(target=send_maximum)
sender.start()
assert wire.read_message(binary_active=True) == (json.loads(meta), maximum_payload)
assert wire.read() == json.loads(control)
sender.join(2)
wire.close(); other.close()

# Advance time on every fragment. Neither a complete header nor a complete
# metadata object can restart the 15-second budget for this packet.
wire = Wire.__new__(Wire)
wire.buffer = bytearray()
wire.socket = Mock()
wire.socket.recv.side_effect = [b'\0', header(len(meta), len(raw))[1:], meta, raw[:1]]
now, waits = [100.0], []
def slow_read(readable, _, __, wait):
    waits.append(wait)
    now[0] += 5
    return readable, [], []
with patch('wire.select.select', slow_read), patch('wire.time.monotonic', lambda: now[0]):
    try: wire.read_message(binary_active=True)
    except TimeoutError: pass
    else: raise AssertionError('fragmentation extended the frame deadline')
assert waits == [None, 15, 10, 5], waits
print('PASS maximum binary lengths, fragmentation and a single absolute deadline from the first byte')
