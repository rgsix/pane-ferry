"""Device-scoped RWP connections and private local state for the unified app."""
import json
import os
from pathlib import Path
import socket
import select
import time
import stat
import struct
import threading
import uuid

STATE = Path.home() / '.local/state/lan-remoteapp'
LIMIT = 16 * 1024 * 1024
LOCAL_FRAME_HEADER = struct.Struct('>4sII')
MAX_FRAME_META = 65_536
MAX_FRAME_PAYLOAD = 12 * 1024 * 1024


def _unique_object(pairs):
    value = dict(pairs)
    if len(value) != len(pairs):
        raise ValueError('duplicate_field')
    return value


def _invalid_constant(_):
    raise ValueError('invalid_message')


def _event(data):
    try:
        value = json.loads(data.decode('utf-8'), object_pairs_hook=_unique_object,
                           parse_constant=_invalid_constant)
    except RecursionError as error:
        raise ValueError('invalid_message') from error
    if not isinstance(value, dict) or type(value.get('version')) is not int or value['version'] != 1:
        raise ValueError('protocol_version')
    return value


def private(path):
    path.mkdir(parents=True, exist_ok=True, mode=0o700)
    if path.is_symlink() or not path.is_dir():
        raise ValueError('invalid_private_directory')
    path.chmod(0o700)


def save(path, value):
    private(path.parent)
    temporary = path.with_name('.save-' + uuid.uuid4().hex)
    try:
        with open(temporary, 'x', opener=lambda p, f: os.open(p, f, 0o600)) as out:
            json.dump(value, out, ensure_ascii=False)
            out.flush(); os.fsync(out.fileno())
        os.replace(temporary, path)
    finally:
        temporary.unlink(missing_ok=True)


def peers():
    result = []
    path = STATE / 'network/peers.json'
    try:
        if not path.is_symlink() and path.stat().st_size <= 1024 * 1024:
            values = json.loads(path.read_text())
            for identity, peer in list(values.items())[:32]:
                if str(uuid.UUID(identity)) == identity and peer['device_id'] == identity:
                    result.append(dict(device_id=identity, connection_id='quic:'+identity,
                        name=peer['name'], address=peer['address'], transport='quic', generation=identity))
    except (OSError, ValueError, KeyError, TypeError, AttributeError):
        pass
    return result


def route(peer_id):
    # Every receiver is bound to one paired UUID. Legacy return routes are ignored.
    if not isinstance(peer_id, str) or not peer_id.startswith('quic:'):
        raise ValueError('invalid_device')
    identity = peer_id[5:]
    if str(uuid.UUID(identity)) != identity or not any(p.get('connection_id') == peer_id for p in peers()):
        raise ValueError('invalid_device')
    expected = STATE / 'network' / ('r-' + identity + '.sock')
    metadata = expected.lstat()
    if not stat.S_ISSOCK(metadata.st_mode) or metadata.st_uid != os.getuid():
        raise ValueError('invalid_route')
    return expected


class Wire:
    def __init__(self, peer_id=None, local=False):
        self.socket = socket.socket(socket.AF_UNIX)
        self.socket.settimeout(15)
        self.socket.connect(str(STATE / 'agent.sock' if local else route(peer_id)))
        self.socket.setblocking(False)
        self.buffer = bytearray()
        self.lock = threading.Lock()
        self.send(type='hello')
        hello = self.read(timeout=15)
        if hello.get('type') != 'hello':
            raise ValueError('invalid_hello')
        self.capabilities = hello.get('capabilities', [])
        advertised = hello.get('video_max_fps')
        self.video_max_fps = advertised if type(advertised) is int and 1 <= advertised <= 90 else 90

    def send(self, **value):
        data = json.dumps(dict(value, version=1), ensure_ascii=False, separators=(',', ':')).encode() + b'\n'
        if len(data) > LIMIT:
            raise ValueError('message_too_large')
        with self.lock:
            deadline = time.monotonic() + 15
            remaining = memoryview(data)
            while remaining:
                wait = deadline - time.monotonic()
                if wait <= 0 or not select.select([], [self.socket], [], wait)[1]:
                    raise TimeoutError('connection_lost')
                try: count = self.socket.send(remaining)
                except BlockingIOError: continue
                if not count: raise EOFError('connection_lost')
                remaining = remaining[count:]

    def negotiate_binary_frames(self, hello=None):
        capabilities = self.capabilities if hello is None else hello.get('capabilities', [])
        if not isinstance(capabilities, list) or 'local.binary_frame.v1' not in capabilities:
            return False
        self.send(type='local.binary_frame.enable')
        ready, _ = self._read_packet(15, False)
        if ready != {'version': 1, 'type': 'local.binary_frame.ready'}:
            raise ValueError('invalid_binary_ready')
        return True

    def _receive(self, count, deadline):
        while True:
            wait = deadline - time.monotonic() if deadline is not None else None
            if wait is not None and wait <= 0: raise TimeoutError('connection_lost')
            if not select.select([self.socket], [], [], wait)[0]: raise TimeoutError('connection_lost')
            try: chunk = self.socket.recv(min(65536, count))
            except BlockingIOError: continue
            if not chunk: raise EOFError('connection_lost')
            self._received_at = time.monotonic()
            self.buffer.extend(chunk)
            return

    def _take(self, count, deadline):
        while len(self.buffer) < count:
            self._receive(count - len(self.buffer), deadline)
        with memoryview(self.buffer) as view:
            data = bytes(view[:count])
        del self.buffer[:count]
        return data

    def _read_packet(self, timeout, binary_active):
        # A quiet desktop can be idle indefinitely. A prefetched next record
        # starts at the read that delivered it, even across the ready newline.
        deadline = time.monotonic() + timeout if timeout is not None else None
        if not self.buffer:
            self._receive(LOCAL_FRAME_HEADER.size, deadline)
        partial = getattr(self, '_received_at', time.monotonic()) + 15
        deadline = partial if deadline is None else min(deadline, partial)
        if self.buffer[0] == 0:
            if not binary_active:
                raise ValueError('binary_frame_not_negotiated')
            header = self._take(LOCAL_FRAME_HEADER.size, deadline)
            magic, meta_len, payload_len = LOCAL_FRAME_HEADER.unpack(header)
            if (magic != b'\0PFB' or not 1 <= meta_len <= MAX_FRAME_META
                    or not 1 <= payload_len <= MAX_FRAME_PAYLOAD):
                raise ValueError('invalid_frame_header')
            meta = _event(self._take(meta_len, deadline))
            if meta.get('type') != 'frame' or 'data' in meta or 'png' in meta:
                raise ValueError('invalid_frame_metadata')
            return meta, self._take(payload_len, deadline)

        scanned = 0
        while True:
            newline = self.buffer.find(b'\n', scanned)
            if newline >= 0:
                if newline >= LIMIT: raise ValueError('invalid_message')
                line = self._take(newline, deadline)
                del self.buffer[:1]
                return _event(line), None
            scanned = len(self.buffer)
            if scanned >= LIMIT: raise ValueError('invalid_message')
            self._receive(LIMIT - scanned, deadline)

    def read_message(self, timeout=None, binary_active=False):
        event, payload = self._read_packet(timeout, binary_active)
        if event.get('type') in ('local.binary_frame.ready', 'local.binary_frame.enable'):
            raise ValueError('unexpected_handshake')
        if binary_active and event.get('type') == 'frame' and payload is None:
            raise ValueError('expected_binary_frame')
        return event, payload

    def read(self, timeout=None):
        return self.read_message(timeout=timeout)[0]

    def until(self, kind):
        deadline = time.monotonic() + 15
        for _ in range(64):
            value = self.read(timeout=max(0, deadline - time.monotonic()))
            if value.get('type') == 'error':
                raise ValueError(value.get('code', 'remote_error'))
            if value.get('type') == kind:
                return value
        raise ValueError('protocol_error')

    def interrupt(self):
        """Wake a blocked reader. Its owner closes the descriptor on exit."""
        try:
            self.socket.shutdown(socket.SHUT_RDWR)
        except OSError:
            pass

    def close(self):
        self.interrupt()
        # shutdown wakes an in-flight sender before the owner retires its fd.
        with self.lock:
            self.socket.close()


# Same explicit terminal rejections as transport::Error::retry_same_request.
TERMINAL_LAUNCH_ERRORS = frozenset((
    'existing_process_unavailable', 'existing_process_mismatch', 'existing_window_unavailable',
    'application_multiple_windows', 'application_start_failed', 'wayland_bridge_unavailable',
    'wayland_bridge_outdated', 'wayland_capture_unavailable', 'session_expired', 'session_exited',
    'request_id_conflict', 'app_not_approved', 'desktop_application_unavailable',
    'window_unavailable', 'unsupported_fullscreen',
    'launch_mode_unavailable', 'desktop_launch_unavailable', 'desktop_secrets_unavailable',
    'session_limit', 'request_history_limit',
))


def request(peer_id, kind, expected=None, local=False, **fields):
    wire = Wire(peer_id, local=local)
    try:
        wire.send(type=kind, **fields)
        return wire.until(expected or kind)
    finally:
        wire.close()


MESSAGES = {
    'wayland_bridge_unavailable': '请在 Ubuntu 启用窗渡 GNOME 扩展，再刷新运行窗口；不会另建浏览器配置。',
    'wayland_bridge_failed': 'Wayland 窗口接口暂不可用，请检查窗渡 GNOME 扩展。',
    'wayland_bridge_outdated': 'Ubuntu 仍在运行旧版窗口扩展。保存远端工作后，注销并重新登录以启用新版；当前应用不会自动关闭。',
    'wayland_capture_unavailable': 'Wayland 窗口采集未就绪，请检查 PipeWire 与 GStreamer。',
    'resolution_limited': '请求尺寸超出 Wayland 采集范围，请缩小窗口或选择较低分辨率。',
    'window_size_unavailable': '应用窗口的尺寸约束超出采集范围，原会话已保留。',
    'window_resize_failed': '应用窗口未接受尺寸调整，请调整窗口设置后重试。',
    'wayland_binary_clipboard_unavailable': '当前 Wayland 窗口仅支持文字剪贴板。',
    'wayland_cut_unavailable': '当前 Wayland 窗口暂不支持远程剪切，请使用复制；远端内容未删除。',
    'wayland_text_unavailable': '当前输入框不支持直接输入，请使用粘贴；输入未自动重试。',
    'network_operation_failed': '配对操作未完成，请检查设备地址、邀请有效期和设备身份。',
    'network_unavailable': '直接连接组件未就绪，请检查 UDP 42424 端口。',
    'sharing_disabled': '对方已停止共享，应用仍在原设备运行。',
    'screen_recording_required': '请在 Mac 的 窗渡 PaneFerry 中允许录屏。',
    'accessibility_required': '请在 Mac 的 窗渡 PaneFerry 中允许辅助功能。',
    'application_multiple_windows': '该应用已有多个窗口，请从运行窗口列表选择。',
    'application_start_failed': '应用在产生窗口前已退出，请检查已有实例或启动兼容性。',
    'application_window_pending': '应用尚未产生窗口，会话已保留，请稍后重试。',
    'session_exited': '原应用窗口已关闭。', 'session_expired': '原会话已结束，请刷新窗口列表。',
    'session_controlled': '此窗口已有控制端，请先断开原连接。',
    'desktop_secrets_unavailable': '应用需要 Ubuntu 桌面密钥服务，请确认桌面已登录且已安装 xdg-dbus-proxy。',
    'desktop_locked': '远端桌面已锁定，解锁后重连。',
    'clipboard_invalid': '剪贴板格式不可用或超过 8 MiB / 256 项限制。',
    'clipboard_copy_failed': '应用没有提供选中的内容。',
    'capture_failed': '远端窗口采集或编码失败，请检查发布端状态。',
    'input_focus_required': '请在远端前台打开所选窗口；弹窗需另行处理。',
    'input_unavailable': '远端未接受输入，请检查应用权限。',
    'input_unsupported': '此按键暂不支持。',
    'window_unavailable': '原窗口暂时不可用，请刷新后重试。',
}


def message(error):
    # Never show arbitrary remote strings, paths, stderr or private content.
    return MESSAGES.get(str(error), '连接暂时不可用，正在等待设备恢复。')
