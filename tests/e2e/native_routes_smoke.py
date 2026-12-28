#!/usr/bin/env python3
"""Exercise actual Python device routes over three QUIC nodes, without GTK."""
from pathlib import Path
import json
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import time
import uuid
root = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(root/'apps/linux-client'))
import wire
from display_stream import receive_display
binary = root/'target/debug/paneferry-network'
subprocess.run(['cargo', 'build', '-p', 'paneferry-network'], cwd=root, check=True)
with tempfile.TemporaryDirectory(prefix='rwn-routes-', dir='/tmp') as temporary:
    state = Path(temporary)
    processes, listeners = [], []
    wire.STATE = state/'a'
    offer = str(uuid.uuid4())
    surface = dict(window_id=1, role='desktop', width=640, height=480, geometry_revision=1, visible=True)

    def publisher(path, name):
        path.parent.mkdir(parents=True, exist_ok=True)
        listener = socket.socket(socket.AF_UNIX)
        listener.bind(str(path)); listener.listen(); listeners.append(listener)
        def serve():
            while True:
                try: client, _ = listener.accept()
                except OSError: return
                def handle(client):
                    try:
                        with client, client.makefile('rb') as stream:
                            def send(kind, **fields):
                                client.sendall(json.dumps(dict(type=kind, version=1, name=name, **fields)).encode()+b'\n')
                            for line in stream:
                                event = json.loads(line)
                                kind = event['type']
                                if name == 'b' and kind == 'hello':
                                    send('hello', capabilities=['display.extension.source.v1','video.keyframe'])
                                elif name == 'b' and kind == 'video.enable':
                                    send('video.ready', codec='h264')
                                elif name == 'b' and kind in ('display.extension.attach', 'display.extension.release'):
                                    if event.get('offer') != offer or event.get('peer_id') != ids[0]:
                                        send('error', code='session_expired')
                                    elif kind == 'display.extension.attach':
                                        send('session.snapshot', session_id=offer, mode='extension', windows=[surface])
                                        send('frame', session_id=offer, codec='h264', key_frame=True,
                                             stream_id=1, encoded_width=640, encoded_height=480, data='AAAAAWWI', **surface)
                                    else:
                                        send('session.exited', session_id=offer)
                                else:
                                    send(kind)
                    except OSError: pass
                threading.Thread(target=handle, args=(client,), daemon=True).start()
        threading.Thread(target=serve, daemon=True).start()

    def manage(directory, **body):
        with socket.socket(socket.AF_UNIX) as client:
            client.settimeout(10); client.connect(str(directory/'control.sock'))
            client.sendall(json.dumps(body).encode()+b'\n')
            response = json.loads(client.makefile('rb').readline())
            assert 'error' not in response, response
            return response

    try:
        directories = [wire.STATE/'network', state/'b', state/'c']
        for directory, name in zip(directories, ['a', 'b', 'c']):
            path = state/(name+'.sock'); publisher(path, name)
            processes.append(subprocess.Popen([str(binary), 'serve', '--state', str(directory),
                '--publisher', str(path), '--listen', '127.0.0.1:0'], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL))
        for directory in directories:
            deadline = time.monotonic()+10
            while True:
                try: manage(directory, op='status'); break
                except OSError:
                    assert time.monotonic() < deadline
                    time.sleep(.02)
        ids = [manage(d, op='status')['device_id'] for d in directories]
        for directory in directories[1:]:
            remote = manage(directory, op='status')
            manage(directories[0], op='pair', invitation=manage(directory, op='invite')['invitation'], address=remote['listen'])
        deadline = time.monotonic()+5
        while not all((directories[0]/('r-'+peer+'.sock')).exists() for peer in ids[1:]):
            assert time.monotonic() < deadline
            time.sleep(.02)
        # A stale reverse-route record must never appear or provide a fallback.
        generation = uuid.uuid4().hex
        old_path = wire.STATE/'peers'/('p'+generation+'.sock')
        publisher(old_path, 'legacy')
        wire.save(wire.STATE/'peers'/(ids[1]+'.json'), dict(version=1, device_id=ids[1], name='legacy', generation=generation, socket=str(old_path)))
        assert len(wire.peers()) == 2
        for peer, name in zip(ids[1:], ['b', 'c']):
            assert wire.request('quic:'+peer, 'app.list')['name'] == name
        try: wire.route(ids[1]); raise AssertionError('legacy device route accepted')
        except ValueError: pass
        # Reverse calls use the same paired relationship, not a return tunnel.
        bridge = subprocess.Popen([str(binary), 'bridge', '--socket', str(directories[1]/('r-'+ids[0]+'.sock'))], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        processes.append(bridge)
        bridge.stdin.write(b'{"type":"hello","version":1}\n'); bridge.stdin.flush()
        assert json.loads(bridge.stdout.readline())['name'] == 'a'
        # Keep the B -> A application connection open while A receives B's
        # display stream. Only the H.264 decoder is replaced in this fixture.
        display_wire = wire.Wire('quic:' + ids[1])
        binary_active = display_wire.negotiate_binary_frames()
        assert binary_active
        delivered = []
        class FrameSink:
            def push(self, frame, payload):
                assert 'data' not in frame and 'png' not in frame
                delivered.append(payload)
                bridge.stdin.write(b'{"type":"input.key.logical","version":1,"window_id":2,"key":"F9","pressed":true}\n')
                bridge.stdin.flush()
                assert json.loads(bridge.stdout.readline())['type'] == 'input.key.logical'
                display_wire.send(type='display.extension.release', offer=offer)
            def close(self):
                pass
        def timeout(*_):
            raise TimeoutError('display stream fixture timed out')
        previous = signal.signal(signal.SIGALRM, timeout)
        try:
            signal.alarm(15)
            receive_display(display_wire, offer, threading.Event(), lambda _: FrameSink(), binary_active=binary_active)
        finally:
            signal.alarm(0)
            signal.signal(signal.SIGALRM, previous)
            display_wire.close()
        assert delivered == [b'\0\0\0\1\x65\x88']
        print('PASS paired display attach, reverse application input, raw local frame from a legacy source and release over QUIC')
        manage(directories[0], op='revoke', device_id=ids[1])
        bridge.wait(timeout=5)  # Parent intentionally still holds stdin open.
        bridge.stdin.close(); bridge.stdout.close()
        try: wire.request('quic:'+ids[1], 'app.list'); raise AssertionError('revoked route accepted')
        except ValueError: pass
        assert wire.request('quic:'+ids[2], 'app.list')['name'] == 'c'
        print('PASS: three QUIC nodes; bidirectional Python routes; two peers isolated; revocation preserves other peer; legacy records ignored, no fallback')
    finally:
        for process in processes:
            if process.poll() is None: process.terminate()
            process.wait(timeout=5)
        for listener in listeners: listener.close()
