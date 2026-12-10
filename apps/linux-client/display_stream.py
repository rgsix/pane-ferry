"""Receive one paired extended display using the existing H.264 decoder."""
from video_color import carrier_size


def receive_display(wire, offer, stopped, open_video):
    if 'display.extension.source.v1' not in wire.capabilities:
        raise ValueError('display_extension_unavailable')
    wire.send(type='video.enable', codec='h264', max_fps=60)
    if wire.until('video.ready').get('codec') != 'h264':
        raise ValueError('invalid_extension_codec')
    if stopped.is_set():
        return
    wire.send(type='display.extension.attach', offer=offer)
    snapshot = wire.until('session.snapshot')
    windows = snapshot.get('windows')
    if (snapshot.get('session_id') != offer or snapshot.get('mode') != 'extension'
            or not isinstance(windows, list) or len(windows) != 1):
        raise ValueError('invalid_extension')
    surface = windows[0]
    if (not isinstance(surface, dict) or surface.get('role') != 'desktop'
            or type(surface.get('window_id')) is not int or not 0 < surface['window_id'] < 2**32
            or type(surface.get('geometry_revision')) is not int or surface['geometry_revision'] < 1):
        raise ValueError('invalid_extension')
    carrier_size(surface.get('width'), surface.get('height'))
    video = open_video()
    try:
        while not stopped.is_set():
            event = wire.read()
            if event.get('session_id') != offer:
                raise ValueError('wrong_session')
            kind = event.get('type')
            if kind == 'session.exited':
                return
            if kind == 'error':
                raise ValueError('capture_failed')
            if (kind != 'frame' or event.get('codec') != 'h264'
                    or any(type(event.get(key)) is not int or event[key] != surface[key]
                           for key in ('window_id', 'geometry_revision', 'width', 'height'))
                    or type(event.get('stream_id')) is not int or not 0 < event['stream_id'] < 2**64
                    or type(event.get('key_frame')) is not bool):
                raise ValueError('invalid_extension_frame')
            video.push(event)
    finally:
        video.close()
