"""Receive one paired extended display using the existing H.264 decoder."""
import threading
import uuid

from video_color import carrier_size


class DisplayResume:
    """One instance per accepted offer, shared by its successive connections."""
    def __init__(self):
        self.receiver_id = str(uuid.uuid4())
        self.attempt = 0

    def attach_fields(self, capabilities):
        if 'display.extension.resume.v1' not in capabilities:
            return {}
        self.attempt += 1
        return dict(receiver_id=self.receiver_id, attempt=self.attempt)

    def release_fields(self):
        return dict(receiver_id=self.receiver_id) if self.attempt else {}


class DisplayFeedback:
    """One writer per attachment. A blocked socket must never stall GTK."""
    def __init__(self, wire):
        self.wire = wire
        self.condition = threading.Condition()
        self.latest = None
        self.closed = False
        self.failed = threading.Event()
        threading.Thread(target=self.run, daemon=True).start()

    def painted(self, frame_id):
        with self.condition:
            if not self.closed:
                # Acknowledging a later picture also retires older frames.
                self.latest = frame_id
                self.condition.notify()

    def close(self):
        with self.condition:
            self.closed = True
            self.latest = None
            self.condition.notify()

    def run(self):
        while True:
            with self.condition:
                self.condition.wait_for(lambda: self.closed or self.latest is not None)
                if self.closed:
                    return
                frame_id, self.latest = self.latest, None
            try:
                self.wire.send(type='video.feedback', frame_id=frame_id)
            except (OSError, EOFError, ValueError):
                # A partial write cannot be retried on this stream. Wake the
                # owning receiver so it can reattach to the same offer.
                with self.condition:
                    if self.closed:
                        return
                    self.closed = True
                    self.latest = None
                    self.failed.set()
                self.wire.interrupt()
                return


def receive_display(wire, offer, stopped, open_video, *, resume=None, binary_active=False):
    if 'display.extension.source.v1' not in wire.capabilities:
        raise ValueError('display_extension_unavailable')
    # Earlier sources advertised video.qos for application windows only.
    feedback_enabled = ('video.qos' in wire.capabilities and
                        'display.extension.feedback.v1' in wire.capabilities)
    wire.send(type='video.enable', codec='h264', max_fps=60,
              **({'feedback': True} if feedback_enabled else {}))
    if wire.until('video.ready').get('codec') != 'h264':
        raise ValueError('invalid_extension_codec')
    if stopped.is_set():
        return
    fields = resume.attach_fields(wire.capabilities) if resume is not None else {}
    wire.send(type='display.extension.attach', offer=offer, **fields)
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
    feedback = DisplayFeedback(wire) if feedback_enabled else None
    video = None
    try:
        video = open_video(feedback)
        while not stopped.is_set():
            event, payload = wire.read_message(binary_active=binary_active)
            if event.get('session_id') != offer:
                raise ValueError('wrong_session')
            kind = event.get('type')
            if kind == 'session.exited':
                return
            if kind == 'error':
                raise ValueError('capture_failed')
            # shutdown wakes an idle read, but a busy wire may still have
            # complete frames buffered in userspace.
            if feedback is not None and feedback.failed.is_set():
                raise ConnectionError('connection_lost')
            if (kind != 'frame' or event.get('codec') != 'h264'
                    or any(type(event.get(key)) is not int or event[key] != surface[key]
                           for key in ('window_id', 'geometry_revision', 'width', 'height'))
                    or type(event.get('stream_id')) is not int or not 0 < event['stream_id'] < 2**64
                    or type(event.get('key_frame')) is not bool):
                raise ValueError('invalid_extension_frame')
            video.push(event, payload)
    finally:
        if feedback is not None:
            feedback.close()
        if video is not None:
            video.close()
