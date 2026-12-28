"""A passive fullscreen surface for one explicitly accepted paired display offer."""
import json
import os
from pathlib import Path
import sys
import threading
import time
import uuid

sys.path.insert(0, str(Path(__file__).resolve().parent))
from runtime import register_receiver
from wire import Wire, request
from display_stream import DisplayResume, receive_display
from windowhost import Gtk, Gdk, GLib, Video
import gi
gi.require_version('GdkX11', '3.0')
from gi.repository import GdkX11, Gio


class ScreenReceiver:
    def __init__(self, peer, offer):
        self.peer, self.offer = 'quic:' + peer, offer
        self.resume = DisplayResume()
        self.stopped = threading.Event()
        self.lock = threading.Lock()
        self.wire = None
        self.pending = self.pixels = None
        self.presentation = None
        self.paint_queued = False
        self.received_picture = False
        self.last_status = None
        self.generation = 0
        self.failed = False
        self.exit_timeout = None
        self.bus = None
        self.registration_attempts = 0
        # Keep the image above the published app without activating it.
        # The entire surface consumes local clicks, including the exit button.
        self.window = Gtk.Window(type=Gtk.WindowType.POPUP)
        self.window.set_title('屏幕扩展 · 窗渡 PaneFerry')
        self.window.set_accept_focus(False)
        self.window.set_focus_on_map(False)
        self.window.set_decorated(False)
        screen = Gdk.Display.get_default()
        self.monitor = screen.get_primary_monitor() or screen.get_monitor(0)
        if not self.monitor:
            raise ValueError('display_unavailable')
        screen.connect('monitor-removed', self.monitor_removed)
        self.monitor.connect('notify::geometry', lambda *_: self.place())
        self.view = Gtk.DrawingArea()
        self.view.connect('draw', self.draw)
        overlay = Gtk.Overlay()
        overlay.add(self.view)
        self.exit_button = Gtk.Button(label='退出副屏')
        self.exit_button.set_halign(Gtk.Align.END)
        self.exit_button.set_valign(Gtk.Align.START)
        self.exit_button.connect('clicked', self.close)
        overlay.add_overlay(self.exit_button)
        self.integration_notice = Gtk.Label(label='同时操作本机原桌面窗口需要启用窗渡 GNOME 扩展 v15。')
        self.integration_notice.set_halign(Gtk.Align.CENTER)
        self.integration_notice.set_valign(Gtk.Align.START)
        self.integration_notice.set_no_show_all(True)
        overlay.add_overlay(self.integration_notice)
        self.reconnect_notice = Gtk.Label(label='连接中断，正在重连…')
        self.reconnect_notice.set_valign(Gtk.Align.END)
        self.reconnect_notice.set_no_show_all(True)
        overlay.add_overlay(self.reconnect_notice)
        self.window.add(overlay)
        # The source pointer is already in the video. Scope the local cursor
        # to this window so other monitors and the desktop keep their own.
        self.blank_cursor = Gdk.Cursor.new_for_display(screen, Gdk.CursorType.BLANK_CURSOR)
        self.cursor_timeout = None
        self.window.add_events(Gdk.EventMask.POINTER_MOTION_MASK)
        self.window.connect('map', self.map_cursor)
        self.window.connect('motion-notify-event', self.local_motion)
        # A crossing can be the only event when landing on the exit button.
        self.window.connect('enter-notify-event', self.local_motion)
        self.exit_button.connect('enter-notify-event', self.local_motion)
        self.exit_button.connect('leave-notify-event', self.local_motion)
        self.window.connect('unmap', self.restore_cursor)
        self.window.connect('delete-event', self.close)
        self.window.connect('map', self.register_screen)
        self.place()

    def map_cursor(self, _window):
        # XWayland can report a stale position until the first crossing.
        self.cursor_position = None
        self.hide_cursor()

    def local_motion(self, _widget, event):
        if not self.window.get_mapped():
            return False
        position = (int(event.x_root), int(event.y_root))
        previous = self.cursor_position
        self.cursor_position = position
        # The initial enter and its matching motion are generated on map.
        if position == previous or (previous is None and event.type == Gdk.EventType.ENTER_NOTIFY):
            return False
        if self.cursor_timeout is None:
            self.window.get_window().set_cursor(None)
        else:
            GLib.source_remove(self.cursor_timeout)
        self.cursor_timeout = GLib.timeout_add(2000, self.hide_cursor)
        return False

    def hide_cursor(self):
        self.cursor_timeout = None
        self.window.get_window().set_cursor(self.blank_cursor)
        return False

    def restore_cursor(self, window):
        if self.cursor_timeout is not None:
            GLib.source_remove(self.cursor_timeout)
            self.cursor_timeout = None
        window.get_window().set_cursor(None)

    def place(self):
        area = self.monitor.get_geometry()
        self.window.move(area.x, area.y)
        self.window.set_size_request(area.width, area.height)
        self.window.resize(area.width, area.height)

    def monitor_removed(self, _display, monitor):
        if monitor == self.monitor:
            self.close()

    def register_screen(self, *_):
        if self.stopped.is_set() or os.environ.get('XDG_SESSION_TYPE') != 'wayland':
            return False
        try:
            self.bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)
            xid = GdkX11.X11Window.get_xid(self.window.get_window())
            request = json.dumps(dict(op='extension_display.begin', xid=xid))
            self.bus.call('io.paneferry.Windows', '/io/paneferry/Windows', 'io.paneferry.Windows1',
                          'Call', GLib.Variant('(s)', (request,)), GLib.VariantType('(s)'),
                          Gio.DBusCallFlags.NO_AUTO_START, 1500, None, self.registered)
        except GLib.Error:
            self.integration_notice.show()
        return False

    def registered(self, bus, response):
        try:
            value = json.loads(bus.call_finish(response).unpack()[0])
            if value.get('error') == 'window_unavailable' and self.registration_attempts < 10:
                self.registration_attempts += 1
                GLib.timeout_add(150, self.register_screen)
            elif 'result' not in value:
                self.integration_notice.show()
        except (GLib.Error, ValueError):
            self.integration_notice.show()

    def draw(self, widget, ctx):
        ctx.set_source_rgb(0, 0, 0)
        ctx.paint()
        if self.pixels:
            width, height = self.pixels.get_width(), self.pixels.get_height()
            area = widget.get_allocation()
            scale = min(area.width / width, area.height / height)
            ctx.translate((area.width - width * scale) / 2, (area.height - height * scale) / 2)
            ctx.scale(scale, scale)
            Gdk.cairo_set_source_pixbuf(ctx, self.pixels, 0, 0)
            ctx.paint()
            if self.presentation is not None:
                feedback, frame_id = self.presentation
                self.presentation = None
                feedback.painted(frame_id)
        return False

    def image(self, pixels, generation, feedback=None, frame_id=None):
        with self.lock:
            if self.stopped.is_set() or self.generation != generation:
                return
            self.pending = (pixels, feedback, frame_id)
            self.received_picture = True
            if self.paint_queued:
                return
            self.paint_queued = True
        GLib.idle_add(self.paint)

    def report_status(self, status):
        # The launcher reads only transitions from this private, nonblocking
        # socket. An absent or closed launcher must never stall GTK.
        if status == self.last_status or self.stopped.is_set():
            return False
        self.last_status = status
        if status == b'R':
            self.reconnect_notice.show()
        else:
            self.reconnect_notice.hide()
        if os.environ.get('PANEFERRY_DISPLAY_STATUS') == '1':
            try:
                os.write(1, status)
            except OSError:
                pass
        return False

    def paint(self):
        with self.lock:
            pending, self.pending = self.pending, None
            self.paint_queued = False
        if pending is not None and not self.stopped.is_set():
            self.pixels, feedback, frame_id = pending
            self.presentation = (feedback, frame_id) if feedback and frame_id is not None else None
            self.report_status(b'A')
            if not self.window.get_visible():
                self.window.show_all()
            self.view.queue_draw()
        return False

    def run(self):
        reconnect_until = None
        retry_delay = 0.25
        while not self.stopped.is_set():
            wire = None
            try:
                wire = Wire(self.peer)
                self.wire = wire
                if self.stopped.is_set():
                    break
                binary_active = wire.negotiate_binary_frames()
                generation = self.generation
                receive_display(wire, self.offer, self.stopped,
                                lambda feedback: Video(lambda pixels, frame, epoch=generation:
                                                       self.image(pixels, epoch, feedback, frame)),
                                resume=self.resume, binary_active=binary_active)
                break
            except (OSError, EOFError, ValueError, GLib.Error, KeyError, TypeError) as error:
                if self.stopped.is_set():
                    break
                if not isinstance(error, (OSError, EOFError)) and str(error) != 'session_controlled':
                    self.failed = True
                    break
                if reconnect_until is None or self.received_picture:
                    # Older sources can keep the previous QUIC connection
                    # occupied for its full 30-second idle timeout.
                    legacy = self.received_picture and not self.resume.attempt
                    reconnect_until = time.monotonic() + (35 if legacy else 18)
                    retry_delay = 0.25
                    GLib.idle_add(self.report_status, b'R')
                self.received_picture = False
            finally:
                self.wire = None
                if wire:
                    wire.close()
                with self.lock:
                    self.generation += 1
                    self.pending = None
                    self.paint_queued = False
            remaining = reconnect_until - time.monotonic()
            if remaining <= retry_delay:
                self.failed = True
                break
            self.stopped.wait(retry_delay)
            retry_delay = min(1.0, retry_delay * 2)
        if not self.stopped.is_set():
            GLib.idle_add(self.finish)

    def finish(self):
        self.stopped.set()
        if self.exit_timeout:
            GLib.source_remove(self.exit_timeout)
            self.exit_timeout = None
        self.window.hide()
        if Gtk.main_level():
            Gtk.main_quit()
        return False

    def close(self, *_):
        if self.stopped.is_set():
            return False
        self.stopped.set()
        self.window.hide()
        wire = self.wire
        if wire:
            wire.interrupt()
        # A control socket closed immediately after writing can lose the
        # release to EOF in the local router. Wait for a separate confirmed
        # release, with a short bound if the device has disappeared.
        def release():
            try:
                request(self.peer, 'display.extension.release', 'display.extension.status',
                        offer=self.offer, **self.resume.release_fields())
            except (OSError, EOFError, ValueError):
                pass
            GLib.idle_add(self.finish)
        self.exit_timeout = GLib.timeout_add(1800, self.finish)
        threading.Thread(target=release, daemon=True).start()
        return False

    def start(self):
        # The launcher owns the write end; its exit also detaches this receiver.
        GLib.io_add_watch(0, GLib.IO_IN | GLib.IO_HUP | GLib.IO_ERR, self.close)
        threading.Thread(target=self.run, daemon=True).start()
        Gtk.main()
        return 1 if self.failed else 0


if __name__ == '__main__':
    if len(sys.argv) != 3 or any(str(uuid.UUID(value)) != value for value in sys.argv[1:]):
        sys.exit(2)
    register_receiver()
    sys.exit(ScreenReceiver(*sys.argv[1:]).start())
