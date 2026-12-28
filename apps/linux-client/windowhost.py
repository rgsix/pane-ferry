"""Ubuntu native window receiver. No browser canvas or whole-desktop stream."""
import base64
import json
import math
import cairo
import queue
import subprocess
import threading
import time
import uuid
import gi
gi.require_version('Gtk', '3.0')
gi.require_version('Gst', '1.0')
gi.require_version('GstApp', '1.0')
from gi.repository import Gtk, Gdk, GLib, GdkPixbuf, Gst
import clipboard
import clipboard_transfer
from wire import Wire, message
from video_color import carrier_size, negotiate, unpack_nv12

Gst.init(None)


def automatic_video_fps(refresh_millihz, publisher_max=90):
    refresh = refresh_millihz if type(refresh_millihz) is int and refresh_millihz > 0 else 60_000
    limit = publisher_max if type(publisher_max) is int and 1 <= publisher_max <= 90 else 90
    return min(max(1, round(refresh / 1000)), limit)


def bounds(width, height, max_pixels=8_000_000):
    return type(width) is int and type(height) is int and 0 < width <= 4096 and 0 < height <= 4096 and width * height <= max_pixels


def presentation(value):
    source = value.get('presentation')
    if source is None:
        source = dict(x=value.get('x',0), y=value.get('y',0), width=value['width'], height=value['height'],
                      kind={'popup':'popup','dialog':'dialog'}.get(value.get('role'),'window'), order=0)
    if not isinstance(source,dict) or source.get('kind') not in ('window','dialog','popup','menu','tooltip','passive'):
        raise ValueError('protocol_error')
    for key in ('x','y','width','height'):
        item=source.get(key)
        if type(item) not in (float,int) or not math.isfinite(item): raise ValueError('protocol_error')
        if (key in ('x','y') and abs(item)>10_000_000) or (key in ('width','height') and not 0<item<=32768): raise ValueError('protocol_error')
    return source


def parse_access_unit(data):
    """Scan Annex B once. Only SPS/PPS need to outlive the input buffer."""
    params = []
    idr = False
    marker = data.find(b'\0\0\1')
    while marker >= 0:
        start = marker + 3
        marker = data.find(b'\0\0\1', start)
        end = len(data) if marker < 0 else marker
        if marker >= 0 and end > start and data[end - 1] == 0:
            end -= 1  # four-byte start code
        if start < end:
            kind = data[start] & 31
            if kind in (7, 8):
                params.append(data[start:end])
            elif kind == 5:
                idr = True
    return tuple(params), idr


def check_sps(data, width, height, max_pixels=8_000_000):
    params, _ = parse_access_unit(data)
    return validate_sps(params, width, height, max_pixels)


def validate_sps(units, width, height, max_pixels):
    """Validate every SPS before permitting a decoder to allocate buffers."""
    found = False
    for unit in units:
        if not unit or unit[0] & 31 != 7:
            continue
        found = True
        payload = unit[1:].replace(b'\0\0\3', b'\0\0')
        bits = ''.join(f'{value:08b}' for value in payload)
        offset = 0
        def read(n):
            nonlocal offset
            if n > 64 or offset + n > len(bits):
                raise ValueError('invalid_video')
            result = int(bits[offset:offset+n] or '0', 2); offset += n
            return result
        def ue():
            count = 0
            while read(1) == 0:
                count += 1
                if count > 24:
                    raise ValueError('invalid_video')
            return (1 << count) - 1 + read(count)
        profile = read(8); read(16)
        if ue() > 31: raise ValueError('invalid_video')
        if profile == 100:
            # High profile adds chroma/depth/scaling fields before frame_num.
            # Windows uses 8-bit 4:2:0 High + CABAC even for atlas carriers.
            if ue() != 1 or ue() != 0 or ue() != 0:
                raise ValueError('invalid_video')
            read(1)
            if read(1):
                for index in range(8):
                    if not read(1): continue
                    last = next_scale = 8
                    for _ in range(16 if index < 6 else 64):
                        if next_scale:
                            code = ue()
                            delta = (code + 1) // 2 if code % 2 else -(code // 2)
                            if not -128 <= delta <= 127: raise ValueError('invalid_video')
                            next_scale = (last + delta + 256) % 256
                        last = next_scale or last
        elif profile not in (66, 77, 88):
            raise ValueError('invalid_video')
        if ue() > 12: raise ValueError('invalid_video')
        order = ue()
        if order == 0:
            if ue() > 12: raise ValueError('invalid_video')
        elif order == 1:
            read(1); ue(); ue()
            count = ue()
            if count > 255: raise ValueError('invalid_video')
            for _ in range(count): ue()
        elif order > 2:
            raise ValueError('invalid_video')
        references = ue()
        if references > 16: raise ValueError('invalid_video')
        read(1)
        w = (ue() + 1) * 16; h = (ue() + 1) * 16
        frame = read(1)
        if not frame:
            read(1); h *= 2
        # Cropping cannot justify allocating an enormous coded picture/DPB.
        if w > ((width + 15) // 16) * 16 or h > ((height + 31) // 32) * 32 or w > 4096 or h > 4096 or w*h > max_pixels + 200_000 or w*h*max(1,references) > max_pixels * 4:
            raise ValueError('invalid_video')
        read(1)
        if read(1):
            left, right, top, bottom = ue(), ue(), ue(), ue()
            w -= (left + right) * 2
            h -= (top + bottom) * 2 * (2 - frame)
        if (w, h) != (width, height) or not bounds(w, h, max_pixels):
            raise ValueError('invalid_video')

    return found


class Video:
    def __init__(self, receive, color='420'):
        decoder = 'avdec_h264' if Gst.ElementFactory.find('avdec_h264') else 'openh264dec'
        if not Gst.ElementFactory.find(decoder):
            raise ValueError('video_decoder_unavailable')
        self.receive = receive
        if color not in ('420','444-atlas-v1','444-atlas-v2','444-atlas-v3'): raise ValueError('invalid_video')
        self.color = color
        self.color_pipeline = None
        self.stream = None; self.size = None; self.parameters = ()
        self.frame_ids_lock = threading.Lock()
        self.frame_ids = {}
        self.generation = 0
        self.next_pts = 0
        output = 'NV12' if color != '420' else 'RGB'
        self.pipeline = Gst.parse_launch('appsrc name=source is-live=true format=time block=true max-buffers=4 '
            'caps=video/x-h264,stream-format=byte-stream,alignment=au ! h264parse ! ' + decoder +
            ' ! videoconvert ! video/x-raw,format=' + output + ' ! appsink name=sink emit-signals=true sync=false max-buffers=1 drop=true')
        self.source = self.pipeline.get_by_name('source')
        self.pipeline.get_by_name('sink').connect('new-sample', self.sample)
        if color != '420':
            self.color_pipeline = Gst.parse_launch('appsrc name=source is-live=true format=time block=true max-buffers=1 ! videoconvert ! video/x-raw,format=RGB ! appsink name=sink emit-signals=true sync=false max-buffers=1 drop=true enable-last-sample=false')
            self.color_source = self.color_pipeline.get_by_name('source')
            self.color_pipeline.get_by_name('sink').connect('new-sample', self.color_sample)
        self.pipeline.set_state(Gst.State.PLAYING)

    def push(self, event, payload=None):
        width, height = event.get('width'), event.get('height')
        encoded = carrier_size(width,height,self.color)
        if event.get('color','420') != self.color or (event.get('encoded_width'), event.get('encoded_height')) != encoded:
            raise ValueError('invalid_video')
        data = payload if payload is not None else base64.b64decode(event['data'], validate=True)
        if not isinstance(data, bytes) or len(data) > 12 * 1024 * 1024 or not data.startswith((b'\0\0\1', b'\0\0\0\1')):
            raise ValueError('invalid_video')
        params, idr = parse_access_unit(data)
        sps = validate_sps(params, *encoded, max_pixels=8_000_000 if self.color=='420' else 16_000_000)
        frame_id = event.get('frame_id')
        if frame_id is not None and (type(frame_id) is not int or not 0 < frame_id < 2**64):
            raise ValueError('invalid_video')
        new_stream = event['stream_id'] != self.stream
        with self.frame_ids_lock:
            if not new_stream and self.size != (width, height):
                raise ValueError('invalid_video')
        if new_stream or (params and params != self.parameters):
            if not event.get('key_frame') or not idr or not sps or not any(unit[0] & 31 == 8 for unit in params):
                raise ValueError('invalid_video')
        if event.get('key_frame') and not idr:
            raise ValueError('invalid_video')
        if new_stream:
            self.reset_frames()
            self.pipeline.set_state(Gst.State.READY)
            if self.color_pipeline:
                self.color_pipeline.set_state(Gst.State.READY)
                self.color_source.set_property('caps',Gst.Caps.from_string(f'video/x-raw,format=Y444,colorimetry=bt601,width={width+width%2},height={height+height%2},framerate=90/1'))
                self.color_pipeline.set_state(Gst.State.PLAYING)
            self.pipeline.set_state(Gst.State.PLAYING)
            self.stream = event['stream_id']
        if params: self.parameters = params
        buffer = Gst.Buffer.new_wrapped(data)
        with self.frame_ids_lock:
            self.size = width, height
            # Never reuse a PTS across READY/PLAYING transitions. Either sink
            # can still have a delayed sample, including one with no feedback ID.
            self.next_pts += Gst.SECOND // 90
            buffer.pts = self.next_pts
            buffer.duration = Gst.SECOND // 90
            if len(self.frame_ids) >= 128:
                self.frame_ids.pop(next(iter(self.frame_ids)))
            self.frame_ids[buffer.pts] = (self.generation, frame_id)
        if self.source.emit('push-buffer', buffer) != Gst.FlowReturn.OK:
            raise ValueError('video_decoder_failed')

    def reset_frames(self):
        # Never hold this lock across set_state or push-buffer: either can
        # wait for a streaming callback on another thread.
        with self.frame_ids_lock:
            self.generation += 1
            self.size = None
            self.frame_ids.clear()

    def frame_size(self, pts):
        with self.frame_ids_lock:
            entry = self.frame_ids.get(pts)
            return self.size if entry and entry[0] == self.generation else None

    def sample(self, sink):
        sample = sink.emit('pull-sample')
        if not sample:
            return Gst.FlowReturn.OK
        if not self.color_pipeline:
            return self.deliver_rgb(sample)
        buffer = sample.get_buffer()
        size = self.frame_size(buffer.pts)
        if size is None:
            return Gst.FlowReturn.OK
        caps = sample.get_caps().get_structure(0)
        width, height = caps.get_value('width'), caps.get_value('height')
        w, h = size
        if (width, height) != carrier_size(w, h, self.color):
            return Gst.FlowReturn.ERROR
        raw = buffer.extract_dup(0, buffer.get_size())
        try:
            unpacked = unpack_nv12(raw, (width+3)&~3, w, h, self.color)
        except ValueError:
            return Gst.FlowReturn.ERROR
        packed = Gst.Buffer.new_wrapped(unpacked)
        packed.pts, packed.duration = buffer.pts, buffer.duration
        if self.frame_size(buffer.pts) is None:
            return Gst.FlowReturn.OK
        return self.color_source.emit('push-buffer', packed)

    def color_sample(self, sink):
        sample = sink.emit('pull-sample')
        return self.deliver_rgb(sample) if sample else Gst.FlowReturn.OK

    def deliver_rgb(self, sample):
        buffer = sample.get_buffer()
        size = self.frame_size(buffer.pts)
        if size is None:
            return Gst.FlowReturn.OK
        caps = sample.get_caps().get_structure(0)
        width, height = caps.get_value('width'), caps.get_value('height')
        w, h = size
        if (width, height) != (w+w%2, h+h%2):
            return Gst.FlowReturn.ERROR
        raw = buffer.extract_dup(0, buffer.get_size())
        stride = ((width * 3 + 3) // 4) * 4
        if len(raw) < stride * height:
            return Gst.FlowReturn.ERROR
        pixels = GdkPixbuf.Pixbuf.new_from_bytes(GLib.Bytes.new(raw), GdkPixbuf.Colorspace.RGB, False, 8, width, height, stride)
        pixels = pixels.new_subpixbuf(0, 0, w, h)
        # Reset may have invalidated this sample while the pixels were copied.
        with self.frame_ids_lock:
            entry = self.frame_ids.pop(buffer.pts, None)
            if entry is None or entry[0] != self.generation:
                return Gst.FlowReturn.OK
        self.receive(pixels, entry[1])
        return Gst.FlowReturn.OK

    def close(self):
        self.reset_frames()
        self.pipeline.set_state(Gst.State.NULL)
        if self.color_pipeline: self.color_pipeline.set_state(Gst.State.NULL)


class Viewer:
    def __init__(self, application, peer_id, name, session_id=None, app_id=None, owner=None, metadata=None):
        clipboard.watch(Gtk.Clipboard.get(Gdk.SELECTION_CLIPBOARD))
        self.owner = owner or self
        self.application = application
        self.members = {} if owner is None else owner.members
        self.frame_token = None; self.destroyed = False
        self.peer_id, self.name = peer_id, name
        self.session_id, self.app_id = session_id, app_id
        self.request_id = uuid.uuid4().hex
        self.closed = threading.Event(); self.ready = False
        self.outbound = queue.Queue(maxsize=128) if owner is None else owner.outbound
        self.window_id = None; self.revision = 0; self.width = 0; self.height = 0
        self.pressed = set(); self.videos = {}; self.wire = None
        self.buttons = set(); self.fixed_canvas = False; self.source_size=owner.source_size if owner is not None else getattr(application,'source_size',False)
        self.scroll_remainder=[0.0,0.0]
        self.display_lock = threading.Lock(); self.pending_image = None; self.display_scheduled = False
        self.presented_frame_id = None
        if owner is None:
            self.video_color_requested = getattr(application,'video_color','420')
            self.video_color = '420'
            self.max_fps = 60; self.configured_fps = None; self.qos_supported = False
            self.requested_fps = getattr(application, 'requested_fps', None)
            self.remote_clipboard_shortcuts = False
            self.logical_keys = True; self.text_clipboard = False
            self.bundle_clipboard=False
            self.clipboard_jobs=queue.Queue(maxsize=4)
            threading.Thread(target=self.clipboard_worker,daemon=True).start()
            self.activity_supported=False; self.current_activity=None
            self.publisher_max_fps = 90; self.refresh_millihz = 0; self.monitor_timer = None
            self.pending_feedback = None; self.feedback_timer = None; self.last_feedback_at = 0
            self.last_feedback_id = 0
        self.copy_request = None; self.waiting_paste = False; self.resize_timer = None
        self.last_requested = None; self.epoch = 0
        self.presentation = presentation(metadata) if metadata else dict(x=0,y=0,width=900,height=650,kind='window',order=0)
        self.overlay = owner is not None and self.presentation['kind'] in ('popup','menu','tooltip','passive')
        self.passive = self.presentation['kind'] in ('tooltip','passive')
        self.window = Gtk.Window(type=Gtk.WindowType.POPUP) if self.overlay else Gtk.ApplicationWindow(application=application, title=name + ' · 连接中')
        if self.overlay:
            self.window.set_decorated(False); self.window.set_resizable(False)
            self.window.set_accept_focus(False); self.window.set_focus_on_map(False)
            self.window.set_skip_taskbar_hint(True); self.window.set_skip_pager_hint(True)
            self.window.set_type_hint(Gdk.WindowTypeHint.TOOLTIP if self.passive else Gdk.WindowTypeHint.POPUP_MENU)
        self.window.set_wmclass('paneferry-receiver', 'PaneFerry')
        self.background_start = owner.background_start if owner is not None else bool(getattr(application, 'background_start', False))
        if self.background_start: self.window.set_focus_on_map(False)
        self.window.set_default_size(max(1,int(self.presentation['width'])) if self.overlay else 900,
                                     max(1,int(self.presentation['height'])) if self.overlay else 650)
        self.box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL)
        self.notice = Gtk.Label(label='正在连接 ' + name)
        self.view = Gtk.DrawingArea(); self.view.set_can_focus(not self.passive)
        if self.passive:
            self.window.connect('realize', lambda widget: widget.get_window().input_shape_combine_region(cairo.Region(),0,0))
        self.box.pack_start(self.notice, False, False, 0)
        if self.overlay: self.notice.set_no_show_all(True); self.notice.hide()
        self.rate_label = None
        self.fullscreen = False
        self.restore_button = None
        if owner is None:
            self.rate_label = Gtk.Label(label='帧率：自动协商中')
            toolbar=Gtk.Box(spacing=10);toolbar.pack_start(self.rate_label,True,True,0)
            self.restore_button=Gtk.Button(label='恢复源窗口');self.restore_button.set_no_show_all(True)
            self.restore_button.connect('clicked',lambda *_:self.send(type='window.focus'))
            toolbar.pack_start(self.restore_button,False,False,0)
            fullscreen=Gtk.Button(label='全屏');fullscreen.connect('clicked',self.toggle_fullscreen)
            toolbar.pack_start(fullscreen,False,False,0);self.box.pack_start(toolbar,False,False,0)
        self.box.pack_start(self.view, True, True, 0)
        self.window.add(self.box)
        self.pixels = None; self.preedit = ''; self.anchor = (30, 30)
        self.im = Gtk.IMMulticontext(); self.im.set_use_preedit(True)
        self.im.connect('commit', lambda context, text: self.send(type='input.text.commit', text=text))
        self.im.connect('preedit-changed', self.preedit_changed)
        self.view.add_events(Gdk.EventMask.POINTER_MOTION_MASK | Gdk.EventMask.BUTTON_PRESS_MASK | Gdk.EventMask.BUTTON_RELEASE_MASK |
            Gdk.EventMask.SCROLL_MASK | Gdk.EventMask.SMOOTH_SCROLL_MASK | Gdk.EventMask.KEY_PRESS_MASK | Gdk.EventMask.KEY_RELEASE_MASK | Gdk.EventMask.FOCUS_CHANGE_MASK)
        self.view.connect('realize', lambda widget: self.im.set_client_window(widget.get_window()))
        self.view.connect('draw', self.draw)
        self.view.connect('size-allocate', self.allocated)
        self.view.connect('button-press-event', lambda widget, event: self.pointer(event, event.button, True))
        self.view.connect('button-release-event', lambda widget, event: self.pointer(event, event.button, False))
        self.view.connect('motion-notify-event', lambda widget, event: self.pointer(event, 0, False))
        self.view.connect('scroll-event', self.scroll)
        self.view.connect('key-press-event', lambda widget, event: self.key(event, True))
        self.view.connect('key-release-event', lambda widget, event: self.key(event, False))
        self.view.connect('focus-in-event', lambda *args: self.im.focus_in() or self.send(type='window.focus'))
        self.view.connect('focus-out-event', self.focus_out)
        self.window.connect('delete-event', self.close)
        self.window.connect('window-state-event',lambda *_:self.owner.refresh_activity())
        self.window.connect('notify::is-active',lambda *_:self.owner.refresh_activity())
        if owner is None:
            self.window.connect('configure-event', lambda *_: (self.layout_overlays(), self.refresh_video_rate(), False)[2])
        if not self.overlay:
            self.window.show_all()
            if not self.background_start: self.view.grab_focus()
        if owner is None:
            self.refresh_video_rate()
            self.monitor_timer = GLib.timeout_add_seconds(2, self.refresh_video_rate)
            threading.Thread(target=self.run, daemon=True).start()

    def preedit_changed(self, context):
        self.preedit = context.get_preedit_string()[0]; self.view.queue_draw()

    def toggle_fullscreen(self,*_):
        self.fullscreen=not self.fullscreen
        if self.fullscreen:self.window.fullscreen()
        else:self.window.unfullscreen()

    def refresh_activity(self):
        if not self.ready or not self.activity_supported or self.closed.is_set():return False
        native=self.window.get_window()
        minimized=native and native.get_state() & Gdk.WindowState.ICONIFIED
        activity='suspended' if minimized else ('foreground' if any(v.window.is_active() for v in self.members.values()) else 'background')
        if activity!=self.current_activity:
            try:self.outbound.put_nowait((self.epoch,dict(type='video.activity',state=activity)))
            except queue.Full:return False
            self.current_activity=activity
        return False

    def draw(self, widget, context):
        allocation = widget.get_allocation()
        context.set_source_rgb(0.1, 0.11, 0.12); context.paint()
        if self.pixels:
            x,y,w,h = self.content_rect()
            context.save(); context.translate(x,y); context.scale(w / self.pixels.get_width(), h / self.pixels.get_height())
            Gdk.cairo_set_source_pixbuf(context, self.pixels, 0, 0); context.paint(); context.restore()
            if self.presented_frame_id is not None:
                self.owner.feedback(self.presented_frame_id); self.presented_frame_id = None
        if self.preedit:
            x, y = self.anchor
            context.set_source_rgb(1, 1, 1); context.rectangle(x, y, min(300, len(self.preedit)*20+20), 28); context.fill()
            context.set_source_rgb(0, 0, 0); context.move_to(x+5, y+20); context.set_font_size(18); context.show_text(self.preedit)
        return False

    def content_rect(self):
        allocation = self.view.get_allocation()
        w,h = max(1,allocation.width),max(1,allocation.height)
        if (self.fixed_canvas or self.source_size) and self.width and self.height:
            scale = min(w/self.width,h/self.height)
            cw,ch = self.width*scale,self.height*scale
            return (w-cw)/2,(h-ch)/2,cw,ch
        return 0,0,w,h

    def image(self, pixels, epoch, revision, token, frame_id=None):
        if epoch != self.owner.epoch or revision != self.revision or token is not self.frame_token or self.closed.is_set():
            return
        with self.display_lock:
            self.pending_image = (pixels, epoch, revision, token, frame_id)
            if self.display_scheduled:
                return
            self.display_scheduled = True
        GLib.idle_add(self.display)

    def display(self):
        with self.display_lock:
            pending = self.pending_image; self.pending_image = None; self.display_scheduled = False
        if not self.closed.is_set() and pending:
            pixels, epoch, revision, token, frame_id = pending
            if epoch == self.owner.epoch and revision == self.revision and token is self.frame_token:
                self.pixels = pixels; self.presented_frame_id = frame_id; self.view.queue_draw()
        return False

    def status(self, text):
        if not self.destroyed:
            self.notice.set_text(text)
        return False

    def refresh_video_rate(self, refresh_millihz=None):
        if self.closed.is_set(): return False
        if refresh_millihz is None:
            try:
                native = self.window.get_window()
                monitor = native.get_display().get_monitor_at_window(native)
                refresh_millihz = monitor.get_refresh_rate() if monitor else 0
            except (AttributeError, GLib.Error):
                refresh_millihz = 0
        self.refresh_millihz = refresh_millihz
        selected = min(self.requested_fps, self.publisher_max_fps) if self.requested_fps in (30, 60) else automatic_video_fps(refresh_millihz, self.publisher_max_fps)
        self.max_fps = selected
        if self.qos_supported:
            shown_hz = round(refresh_millihz / 1000) if refresh_millihz > 0 else 60
            self.rate_label.set_text(f'帧率：{"自动" if self.requested_fps is None else str(self.requested_fps) + " 帧/秒"} · 屏幕 {shown_hz} Hz · 上限 {selected} fps')
            if self.ready and selected != self.configured_fps:
                try: self.outbound.put_nowait((self.epoch, dict(type='video.configure', max_fps=selected)))
                except queue.Full: self.status('帧率自动调整未发送，正在重试')
                else: self.configured_fps = selected
        else:
            self.rate_label.set_text('帧率：远端固定 60 fps' if self.ready else '帧率：自动协商中')
        return True

    def feedback(self, frame_id):
        if not self.qos_supported or self.closed.is_set() or frame_id <= self.last_feedback_id: return
        self.pending_feedback = max(frame_id, self.pending_feedback or 0)
        if self.feedback_timer is None:
            remaining = max(1, int((.05 - (time.monotonic() - self.last_feedback_at)) * 1000))
            self.feedback_timer = GLib.timeout_add(remaining, self.flush_feedback)

    def flush_feedback(self):
        self.feedback_timer = None
        frame_id = self.pending_feedback; self.pending_feedback = None
        if frame_id is not None and self.qos_supported and not self.closed.is_set():
            try:
                self.outbound.put_nowait((self.epoch, dict(type='video.feedback', frame_id=frame_id)))
                self.last_feedback_id = frame_id; self.last_feedback_at = time.monotonic()
            except queue.Full: pass
        return False

    def send(self, **value):
        if not self.ready or self.window_id is None or self.closed.is_set() or self.owner.closed.is_set():
            return False
        value['window_id'] = self.window_id
        try:
            self.outbound.put_nowait((self.owner.epoch, value))
        except queue.Full:
            # Never drop a key-up while keeping later input. Reattach cleanly.
            wire = self.owner.wire
            if wire: wire.interrupt()
        return False

    def metadata(self, value, epoch):
        if epoch != self.owner.epoch or self.closed.is_set():
            return False
        self.presentation = presentation(value)
        self.fixed_canvas = value.get('surface_type') in ('desktop','session') or value.get('role') in ('desktop','session')
        self.window_id = value['window_id']; self.width = value['width']; self.height = value['height']; self.revision = value['geometry_revision']
        self.window.set_title(str(value.get('title', self.name))[:512] + ' · ' + self.name)
        self.ready = True
        self.status('已连接 · H.264 · ' + ('关闭此窗口仅断开连接' if self is self.owner else '关闭此窗口将关闭远程预览'))
        if self is self.owner:
            self.window.show_all()
            if not value.get('visible',True):
                self.restore_button.show();self.status('源窗口已隐藏或最小化，点击“恢复源窗口”继续操作')
            else:self.restore_button.hide()
        elif value.get('visible', True) and not self.overlay: self.window.show_all()
        else: self.window.hide()
        self.allocated(self.view, self.view.get_allocation())
        return False

    def on_ui(self, action, *args):
        """Serialize membership changes before allowing frames or input for them."""
        done = threading.Event(); result = []
        epoch = self.epoch
        def apply():
            try:
                if self.closed.is_set() or self.epoch != epoch:
                    raise EOFError('connection_lost')
                result.append((True, action(*args)))
            except Exception as error: result.append((False, error))
            finally: done.set()
            return False
        GLib.idle_add(apply)
        deadline = time.monotonic() + 10
        while not done.wait(.05):
            if self.closed.is_set() or time.monotonic() > deadline:
                raise EOFError('connection_lost')
        ok, value = result[0]
        if not ok: raise value
        return value

    @staticmethod
    def validate_windows(values):
        if not isinstance(values, list) or not 1 <= len(values) <= 16:
            raise ValueError('protocol_error')
        catalog = {}
        pixels = 0
        for value in values:
            if not isinstance(value, dict): raise ValueError('protocol_error')
            wid = value.get('window_id'); revision = value.get('geometry_revision')
            if type(wid) is not int or not 0 < wid <= 0xffffffff or wid in catalog or type(revision) is not int or not 0 < revision < 2**64 or not bounds(value.get('width'), value.get('height')):
                raise ValueError('protocol_error')
            presentation(value)
            pixels += value['width'] * value['height']; catalog[wid] = value
        if pixels > 16_000_000:
            raise ValueError('protocol_error')
        for wid, value in catalog.items():
            seen = {wid}; parent = value.get('parent_id')
            while parent is not None:
                if type(parent) is not int or parent not in catalog or parent in seen:
                    raise ValueError('protocol_error')
                seen.add(parent); parent = catalog[parent].get('parent_id')
        return catalog

    def apply_members(self, catalog, epoch):
        if epoch != self.epoch or self.closed.is_set(): raise EOFError('connection_lost')
        if self.window_id is None:
            self.window_id = next((wid for wid, value in catalog.items() if value.get('parent_id') is None), None)
        if self.window_id not in catalog:
            raise ValueError('session_exited')
        for wid in list(self.members):
            if wid not in catalog:
                self.members.pop(wid).destroy_local()
        for wid, metadata in catalog.items():
            viewer = self.members.get(wid)
            if viewer is None:
                viewer = self if wid == self.window_id else type(self)(self.application, self.peer_id, self.name, session_id=self.session_id, owner=self, metadata=metadata)
                self.members[wid] = viewer
            viewer.metadata(metadata, epoch)
        for wid, metadata in catalog.items():
            parent = self.members.get(metadata.get('parent_id'))
            self.members[wid].window.set_transient_for(parent.window if parent else None)
        self.catalog = catalog
        self.layout_overlays()
        self.refresh_activity()
        # GTK owns the live table. A reader keeps this snapshot until the next
        # ordered window update, even if the UI closes and clears the group.
        return self.members.copy()

    def layout_overlays(self):
        catalog=getattr(self,'catalog',{})
        def depth(wid):
            count=0
            while catalog.get(wid,{}).get('parent_id') is not None:
                count+=1;wid=catalog[wid]['parent_id']
            return count
        for wid in sorted(catalog,key=depth):
            metadata=catalog[wid]
            viewer = self.members.get(wid); parent = self.members.get(metadata.get('parent_id'))
            if not viewer or not viewer.overlay or not parent or not parent.view.get_window(): continue
            origin = parent.view.get_window().get_origin()[-2:]
            left,top,width,height=parent.content_rect(); source=parent.presentation; target=viewer.presentation
            sx,sy = width/source['width'],height/source['height']
            viewer.window.move(round(origin[0]+left+(target['x']-source['x'])*sx),round(origin[1]+top+(target['y']-source['y'])*sy))
            viewer.window.resize(max(1,round(target['width']*sx)),max(1,round(target['height']*sy)))
            if metadata.get('visible',True) and parent.window.get_visible(): viewer.window.show_all()
            else: viewer.window.hide()

    def invalidate(self, text):
        if self.destroyed: return False
        self.qos_supported = False
        if self is self.owner: self.configured_fps = None
        self.current_activity=None
        if self.rate_label: self.rate_label.set_text('帧率：重新协商中')
        if self.feedback_timer is not None:
            GLib.source_remove(self.feedback_timer); self.feedback_timer = None
        self.pending_feedback = None; self.last_feedback_id = 0
        for viewer in list(self.members.values()) or [self]:
            viewer.ready = False; viewer.frame_token = None; viewer.last_requested = None
            viewer.presented_frame_id = None
            viewer.pressed.clear(); viewer.buttons.clear(); viewer.cancel_copy(); viewer.status(text)
            with viewer.display_lock: viewer.pending_image = None
        return False

    def allocated(self, widget, allocation):
        self.owner.layout_overlays()
        if self.resize_timer:
            GLib.source_remove(self.resize_timer); self.resize_timer = None
        if self.overlay or self.fixed_canvas or self.source_size: return
        def resize():
            self.resize_timer = None
            scale = widget.get_scale_factor()
            width, height = allocation.width*scale, allocation.height*scale
            ratio = min(1, 4096/max(1,width), 4096/max(1,height), (8_000_000/max(1,width*height))**0.5)
            target = max(1,int(width*ratio)), max(1,int(height*ratio))
            if self.ready and not self.fixed_canvas and not self.source_size and target != self.last_requested:
                self.last_requested = target
                self.send(type='window.configure', width=target[0], height=target[1])
            return False
        self.resize_timer = GLib.timeout_add(100, resize)

    def pointer(self, event, button, pressed):
        if self.passive or not self.ready or not self.width:
            return True
        left,top,cw,ch = self.content_rect()
        inside = left <= event.x < left+cw and top <= event.y < top+ch
        if not inside and not self.buttons: return True
        if pressed and not inside: return True
        if pressed:
            self.view.grab_focus(); self.anchor = (int(event.x), int(event.y))
            rect = Gdk.Rectangle(); rect.x, rect.y, rect.width, rect.height = int(event.x), int(event.y), 1, 24
            self.im.set_cursor_location(rect)
        x = max(0, min(self.width-1, int((event.x-left)*self.width/cw)))
        y = max(0, min(self.height-1, int((event.y-top)*self.height/ch)))
        if button in (1,2,3):
            if pressed: self.buttons.add(button)
            else: self.buttons.discard(button)
        self.send(type='input.pointer', x=x, y=y, button=button, pressed=pressed)
        return True

    def scroll(self, widget, event):
        button = {Gdk.ScrollDirection.UP:4, Gdk.ScrollDirection.DOWN:5, Gdk.ScrollDirection.LEFT:6, Gdk.ScrollDirection.RIGHT:7}.get(event.direction)
        if button is not None:
            self.pointer(event,button,True);self.pointer(event,button,False)
        else:
            valid,dx,dy=event.get_scroll_deltas()
            if not valid or not math.isfinite(dx) or not math.isfinite(dy):return True
            for axis,delta in enumerate((dx,dy)):
                total=self.scroll_remainder[axis]+max(-12.0,min(12.0,delta))
                steps=math.trunc(total);self.scroll_remainder[axis]=total-steps
                button=((6 if steps<0 else 7) if axis==0 else (4 if steps<0 else 5))
                for _ in range(abs(steps)):
                    self.pointer(event,button,True);self.pointer(event,button,False)
        return True

    def release_keys(self):
        for key in self.pressed.copy():
            self.send_key(key,False)
        self.pressed.clear()
        for button in self.buttons.copy():
            self.send(type='input.pointer',x=0,y=0,button=button,pressed=False)
        self.buttons.clear()

    def send_key(self,name,pressed):
        if self.owner.logical_keys:
            self.send(type='input.key.logical',key=name,pressed=pressed)
        else:
            self.send(type='input.key',keysym=Gdk.keyval_from_name(name),pressed=pressed)

    def clipboard_worker(self):
        while not self.closed.is_set():
            try:viewer,epoch,operation,complete=self.clipboard_jobs.get(timeout=.2)
            except queue.Empty:continue
            if viewer.closed.is_set() or epoch!=self.epoch:continue
            try:result=operation();error=None
            except (OSError,ValueError,EOFError,KeyError,TypeError,AttributeError,subprocess.SubprocessError) as failure:
                result=None;error=failure
            def apply(viewer=viewer,epoch=epoch,complete=complete,result=result,error=error):
                if not viewer.closed.is_set() and epoch==self.epoch:
                    if error:viewer.cancel_copy();viewer.status(message('clipboard_invalid'))
                    else:complete(result)
                return False
            GLib.idle_add(apply)

    def clipboard_job(self,operation,complete):
        try:self.owner.clipboard_jobs.put_nowait((self,self.owner.epoch,operation,complete))
        except queue.Full:self.cancel_copy();self.status(message('clipboard_invalid'))

    def clipboard_command(self,**fields):
        self.clipboard_job(lambda:fields,lambda value:self.send(**value))

    def focus_out(self, *args):
        self.im.focus_out(); self.im.reset(); self.release_keys()
        self.scroll_remainder=[0.0,0.0]
        return False

    def key(self, event, pressed):
        name = Gdk.keyval_name(event.keyval) or ''
        control = event.state & Gdk.ModifierType.CONTROL_MASK
        if pressed and control and name.lower() in ('c', 'x', 'v') and not self.owner.remote_clipboard_shortcuts:
            self.release_keys()
            if name.lower() == 'v':
                if self.copy_request:
                    self.waiting_paste = True
                else:
                    self.paste()
            else:
                request_id = uuid.uuid4().hex
                self.copy_request = (request_id, clipboard.begin_copy())
                if self.owner.text_clipboard:
                    if self.owner.bundle_clipboard:
                        self.clipboard_command(type='clipboard.copy.bundle',request_id=request_id,cut=name.lower()=='x')
                    else:self.clipboard_command(type='clipboard.cut' if name.lower()=='x' else 'clipboard.copy',request_id=request_id)
                else:
                    self.clipboard_command(type='clipboard.inline.copy', request_id=request_id, cut=name.lower() == 'x')
            return True
        if not control and self.im.filter_keypress(event):
            return True
        if name:
            if pressed:
                self.pressed.add(name)
            else:
                if name not in self.pressed:
                    return True
                self.pressed.remove(name)
            self.send_key(name,pressed)
        return True

    def paste(self):
        try:
            bundle = clipboard.read(Gtk.Clipboard.get(Gdk.SELECTION_CLIPBOARD))
            if self.owner.text_clipboard:
                if bundle['kind']=='text':self.clipboard_command(type='clipboard.paste',text=bundle['text'])
                elif self.owner.bundle_clipboard:
                    self.clipboard_job(lambda:clipboard_transfer.upload(self.peer_id,bundle),lambda identity:self.send(type='clipboard.paste.bundle',transfer_id=identity))
                else:raise ValueError('clipboard_invalid')
            else:
                self.clipboard_command(type='clipboard.inline.paste', bundle=bundle)
        except (ValueError, OSError, GLib.Error):
            self.status(message('clipboard_invalid'))

    def copied(self, event):
        pending = self.copy_request
        if not pending or event.get('request_id') != pending[0] or event.get('window_id') != self.window_id:
            return False
        self.copy_request = None
        if pending[1] == clipboard.generation:
            try:
                clipboard.write(Gtk.Clipboard.get(Gdk.SELECTION_CLIPBOARD), event['bundle'])
            except (ValueError, OSError, GLib.Error):
                self.status(message('clipboard_invalid')); self.waiting_paste = False
        if self.waiting_paste:
            self.waiting_paste = False; self.paste()
        return False

    def run(self):
        attempt = 0
        while not self.closed.is_set():
            self.epoch += 1; epoch = self.epoch
            wire = None; sender_stop = threading.Event(); sender = None
            catalog = {}; failure = message('connection_lost')
            try:
                wire = Wire(self.peer_id); self.wire = wire
                if self.closed.is_set(): break
                if not {'input.key.logical','input.key'}.intersection(wire.capabilities) or 'native.h264' not in wire.capabilities:
                    raise ValueError('protocol_error')
                binary_active = wire.negotiate_binary_frames()
                self.logical_keys = 'input.key.logical' in wire.capabilities
                self.text_clipboard = 'clipboard.copy' in wire.capabilities and 'clipboard.inline' not in wire.capabilities
                self.bundle_clipboard='clipboard.bundle' in wire.capabilities
                self.qos_supported = 'video.qos' in wire.capabilities
                self.activity_supported='video.activity' in wire.capabilities
                self.remote_clipboard_shortcuts = 'clipboard.remote-only' in wire.capabilities
                self.publisher_max_fps = wire.video_max_fps
                self.max_fps = min(self.requested_fps, self.publisher_max_fps) if self.requested_fps in (30, 60) else automatic_video_fps(self.refresh_millihz, self.publisher_max_fps)
                self.video_color = negotiate(self.video_color_requested,wire.capabilities)
                color_fields = {'color':self.video_color} if self.video_color != '420' else {}
                if self.qos_supported:
                    wire.send(type='video.enable', codec='h264', max_fps=self.max_fps, feedback=True, **color_fields)
                    self.configured_fps = self.max_fps
                else:
                    wire.send(type='video.enable', codec='h264', **color_fields)
                    self.configured_fps = None
                ready=wire.until('video.ready')
                if ready.get('color','420') != self.video_color: raise ValueError('invalid_video')
                if not self.session_id:
                    wire.send(type='app.launch', app_id=self.app_id, request_id=self.request_id, backend='native', attach=False)
                    self.session_id = wire.until('session.started')['session_id']
                wire.send(type='session.resume', session_id=self.session_id)
                snapshot = wire.until('session.snapshot')
                if snapshot['session_id'] != self.session_id or not snapshot.get('windows'):
                    raise ValueError('session_exited')
                catalog = self.validate_windows(snapshot['windows'])
                members = self.on_ui(self.apply_members, catalog, epoch)
                self.on_ui(self.refresh_video_rate)
                attempt = 0
                def send_loop(wire=wire, sender_stop=sender_stop):
                    while not sender_stop.is_set() and not self.closed.is_set():
                        try: queued_epoch, value = self.outbound.get(timeout=.2)
                        except queue.Empty: continue
                        if queued_epoch != epoch: continue
                        if value['type'] not in ('video.configure', 'video.feedback','video.activity') and value.get('window_id') not in catalog: continue
                        try: wire.send(**value)
                        except (OSError, EOFError, ValueError):
                            wire.interrupt()
                            return
                sender = threading.Thread(target=send_loop, daemon=True); sender.start()
                while not self.closed.is_set():
                    event, payload = wire.read_message(binary_active=binary_active)
                    if self.closed.is_set(): break
                    kind = event.get('type'); wid = event.get('window_id')
                    if event.get('session_id') not in ('', self.session_id) or (kind not in ('error','video.activity.changed') and event.get('session_id') != self.session_id):
                        raise ValueError('wrong_session')
                    if kind=='video.activity.changed':
                        if event.get('state') not in ('foreground','background','suspended'):raise ValueError('protocol_error')
                        continue
                    if kind == 'frame':
                        metadata = catalog.get(wid)
                        if metadata is None or event.get('geometry_revision') != metadata['geometry_revision']:
                            continue
                        if (event.get('width'), event.get('height')) != (metadata['width'], metadata['height']) or event.get('codec') != 'h264':
                            raise ValueError('invalid_video')
                        if type(event.get('stream_id')) is not int or not 0 < event['stream_id'] < 2**64 or type(event.get('key_frame')) is not bool:
                            raise ValueError('invalid_video')
                        revision = metadata['geometry_revision']
                        video = self.videos.get(wid)
                        stamp = (revision, event.get('stream_id'))
                        if video is None or video.stamp != stamp:
                            if video: video.close()
                            viewer = members[wid]; token = object()
                            self.on_ui(setattr, viewer, 'frame_token', token)
                            video = self.videos[wid] = Video(lambda pixels, frame_id, viewer=viewer, epoch=epoch, revision=revision, token=token: viewer.image(pixels, epoch, revision, token, frame_id),self.video_color)
                            video.stamp = stamp
                        video.push(event, payload)
                    elif kind in ('window.created', 'window.metadata'):
                        if kind == 'window.metadata' and wid not in catalog: continue
                        if wid in catalog and event.get('geometry_revision', 0) < catalog[wid]['geometry_revision']: continue
                        updated = dict(catalog); updated[wid] = event
                        updated = self.validate_windows(list(updated.values()))
                        members = self.on_ui(self.apply_members, updated, epoch); catalog = updated
                    elif kind == 'window.destroyed':
                        if wid not in catalog: continue
                        if wid == self.window_id: raise ValueError('session_exited')
                        removed = {wid}
                        while True:
                            descendants = {key for key, value in catalog.items() if value.get('parent_id') in removed}
                            if descendants <= removed: break
                            removed |= descendants
                        catalog = {key: value for key, value in catalog.items() if key not in removed}
                        for key in removed:
                            video = self.videos.pop(key, None)
                            if video: video.close()
                        members = self.on_ui(self.apply_members, catalog, epoch)
                    elif kind == 'session.exited':
                        raise ValueError('session_exited')
                    elif kind == 'input.authorization':
                        status={'pending':'请在远端桌面确认输入授权','denied':'远端输入授权被拒绝，请在远端重新授权','paused':'远端输入已暂停','ready':'已连接 · 输入已授权'}.get(event.get('state'))
                        if status:self.on_ui(self.status,status)
                    elif kind == 'clipboard.inline.data':
                        if wid in catalog: self.on_ui(members[wid].copied, event)
                    elif kind == 'clipboard.data':
                        if wid in catalog:
                            event['bundle'] = dict(kind='text',text=event.get('text'))
                            self.on_ui(members[wid].copied,event)
                    elif kind == 'clipboard.bundle':
                        if wid in catalog:
                            viewer=members[wid]
                            def download(event=dict(event),peer=self.peer_id):
                                event['bundle']=clipboard_transfer.download(peer,event.get('transfer_id'));return event
                            self.on_ui(viewer.clipboard_job,download,viewer.copied)
                    elif kind == 'error':
                        code = event.get('code', '')
                        viewer = members.get(wid, self)
                        self.on_ui(viewer.status, message(code))
                        if code in ('session_exited', 'session_expired', 'sharing_disabled', 'desktop_locked'):
                            raise ValueError(code)
                        if code.startswith('clipboard_'):
                            if wid in catalog: self.on_ui(viewer.cancel_copy)
                            else:
                                for member in list(members.values()): self.on_ui(member.cancel_copy)
            except (OSError, ValueError, EOFError, KeyError, TypeError, GLib.Error) as error:
                self.epoch += 1; failure = message(error)
                if str(error) in ('session_exited', 'session_expired', 'session_controlled', 'sharing_disabled', 'protocol_error', 'wrong_session'):
                    self.closed.set()
            finally:
                sender_stop.set(); self.epoch += 1
                if wire: wire.close()
                if sender: sender.join(timeout=1)
                self.wire = None
                for video in self.videos.values(): video.close()
                self.videos.clear()
                while not self.outbound.empty():
                    try: self.outbound.get_nowait()
                    except queue.Empty: break
                GLib.idle_add(self.invalidate, failure)
            if not self.closed.is_set():
                self.closed.wait([1, 2, 4, 8, 15][min(attempt, 4)]); attempt += 1

    def cancel_copy(self):
        self.copy_request = None; self.waiting_paste = False
        return False

    def destroy_local(self):
        self.ready = False; self.closed.set(); self.frame_token = None; self.destroyed = True
        if self is self.owner and self.monitor_timer is not None:
            GLib.source_remove(self.monitor_timer); self.monitor_timer = None
        if self.resize_timer:
            GLib.source_remove(self.resize_timer); self.resize_timer = None
        self.cancel_copy(); self.window.destroy()

    def close(self, *args):
        if self is not self.owner:
            self.release_keys(); self.send(type='window.close.request')
            return True
        self.ready = False; self.closed.set()
        wire = self.wire
        if wire: wire.interrupt()
        for viewer in list(self.members.values()):
            if viewer is not self: viewer.destroy_local()
        self.members.clear(); self.destroy_local()
        return True
