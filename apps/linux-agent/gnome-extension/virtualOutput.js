import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

const BUS = 'org.gnome.Mutter.ScreenCast';
const PATH = '/org/gnome/Mutter/ScreenCast';
const SESSION = `${BUS}.Session`;
export const applicationOutputSize = [4352, 2432];
let provisioning = Promise.resolve();

function call(path, iface, method, parameters = null) {
    return new Promise((resolve, reject) => {
        Gio.DBus.session.call(BUS, path, iface, method, parameters, null,
            Gio.DBusCallFlags.NO_AUTO_START, 3000, null, (connection, result) => {
                try { resolve(connection.call_finish(result).deep_unpack()); }
                catch (error) { reject(error); }
            });
    });
}

// One group per enable(), shared by live leases and outputs already detached
// for asynchronous teardown. Cancelling a wait must also settle its Promise.
export class BridgeTimers {
    constructor() {
        this.sources = new Map();
        this.disabled = false;
    }

    add(milliseconds, callback, cancelled) {
        if (this.disabled) {
            cancelled();
            return 0;
        }
        const id = GLib.timeout_add(GLib.PRIORITY_DEFAULT, milliseconds, () => {
            let again = GLib.SOURCE_REMOVE;
            try {
                again = callback();
                return again;
            } finally {
                if (again !== GLib.SOURCE_CONTINUE) this.sources.delete(id);
            }
        });
        this.sources.set(id, cancelled);
        return id;
    }

    delay(milliseconds) {
        return new Promise(resolve => this.add(milliseconds, () => {
            resolve();
            return GLib.SOURCE_REMOVE;
        }, resolve));
    }

    remove(id) {
        if (this.sources.delete(id)) GLib.source_remove(id);
    }

    disable() {
        this.disabled = true;
        for (const [id, cancelled] of this.sources) {
            this.remove(id);
            try { cancelled(); }
            catch (error) { console.error('PaneFerry timer cleanup failed', error); }
        }
    }
}

// A private output changes the selected client's Wayland output scale, so the
// client redraws its own buffers. No screenshot resampling or application flags.
// RecordWindow still captures only the leased window, never this whole output.
export class VirtualOutput {
    constructor(root, canvas, localPointer, timers = new BridgeTimers()) {
        this.timers = timers;
        this.canvas = canvas;
        this.localPointer = localPointer;
        if (root.get_monitor() < 0) throw new Error('window_unavailable');
        this.root = root;
        this.manager = global.backend.get_monitor_manager();
        this.path = null;
        this.connector = null;
        this.cancelled = false;
        // A Meta.Window JS wrapper can outlive its native monitor/workspace.
        // Keep this observer independent of the lease, including while an idle
        // release has detached the output and async teardown is still pending.
        this.observedRoot = root;
        this.unmanaging = root.connect('unmanaging', () => {
            this.cancelled = true;
            this.root = null;
        });
    }

    liveRoot() {
        return this.root && this.root.get_monitor() >= 0 ? this.root : null;
    }

    requireRoot() {
        const root = this.liveRoot();
        if (this.cancelled || this.timers.disabled || !root) throw new Error('window_unavailable');
        return root;
    }

    open(scale = 2, beforeMove) {
        return this.prepare(scale, () => {
            beforeMove?.();
            return this.place(scale);
        });
    }

    prepare(scale, onReady) {
        // Serialize output discovery: two controllers must not claim each
        // other's connector while their asynchronous D-Bus calls overlap.
        if (this.opening) return this.opening;
        this.opening = provisioning.then(() => this.create(scale, onReady));
        provisioning = this.opening.catch(() => {});
        return this.opening;
    }

    async create(scale, onReady) {
        try {
            if (![1, 2].includes(scale)) throw new Error('invalid_dimensions');
            this.requireRoot();
            const before = new Set(this.manager.get_monitors().map(m => m.get_connector()));
            [this.path] = await call(PATH, BUS, 'CreateSession', new GLib.Variant('(a{sv})', [{}]));
            this.requireRoot();
            // Fixed envelope avoids output hotplug during every live resize.
            // It includes headroom for shadows around the 4096x2160 viewport.
            const mode = {size: new GLib.Variant('(uu)', this.canvas ? [this.canvas.width, this.canvas.height] : applicationOutputSize),
                'refresh-rate': new GLib.Variant('d', 60),
                'is-preferred': new GLib.Variant('b', true),
                'preferred-scale': new GLib.Variant('d', scale)};
            await call(this.path, SESSION, 'RecordVirtual', new GLib.Variant('(a{sv})', [{
                'cursor-mode': new GLib.Variant('u', 0),
                'modes': new GLib.Variant('aa{sv}', [mode]),
            }]));
            this.requireRoot();
            await call(this.path, SESSION, 'Start');
            for (let attempt = 0; attempt < 40; attempt++) {
                this.requireRoot();
                const added = this.manager.get_monitors().filter(m => !before.has(m.get_connector()));
                if (added.length === 1) {
                    const connector = added[0].get_connector();
                    const index = this.manager.get_monitor_for_connector(connector);
                    if (index >= 0) {
                        this.connector = connector;
                        this.unwatchPointer = this.localPointer.watchOutput(added[0]);
                        if (onReady) await onReady();
                        return;
                    }
                }
                await this.timers.delay(25);
            }
            throw new Error('wayland_capture_unavailable');
        } catch (error) {
            await this.destroy();
            throw error;
        }
    }

    async place(scale) {
        const root = this.requireRoot();
        const index = this.manager.get_monitor_for_connector(this.connector);
        if (index < 0) throw new Error('wayland_capture_unavailable');
        // The source may have moved or resized while RecordVirtual was queued.
        // Remember exactly what this placement will have to restore.
        this.original = root.get_frame_rect();
        const buffer = root.get_buffer_rect();
        this.maximized = root.get_maximize_flags();
        this.fullscreen = root.is_fullscreen();
        this.originalConnector = this.manager.get_monitors().find(m =>
            this.manager.get_monitor_for_connector(m.get_connector()) === root.get_monitor())?.get_connector();
        this.moved = true;
        if (this.fullscreen) root.unmake_fullscreen();
        this.requireRoot().unmaximize();
        this.requireRoot().move_to_monitor(index);
        if (this.canvas) this.requireRoot().maximize();
        else {
            const area = this.requireRoot().get_work_area_for_monitor(index);
            const monitor = global.display.get_monitor_geometry(index);
            const width = Math.min(this.original.width,
                Math.max(1, monitor.width - Math.max(0, buffer.width - this.original.width)));
            const height = Math.min(this.original.height,
                Math.max(1, monitor.height - Math.max(0, buffer.height - this.original.height)));
            // The inset positions a window; only the capture envelope
            // (including decorations) constrains its dimensions.
            const x = area.x + Math.max(0, Math.min(48, Math.floor((area.width - width) / 2)));
            const y = area.y + Math.max(0, Math.min(48, Math.floor((area.height - height) / 2)));
            this.requireRoot().move_resize_frame(true, x, y, width, height);
        }
        for (let repaint = 0; repaint < 40; repaint++) {
            if (this.requireRoot().get_compositor_private()?.get_resource_scale() === scale) {
                this.scale = scale;
                return;
            }
            await this.timers.delay(25);
        }
        throw new Error('wayland_capture_unavailable');
    }

    close() {
        this.cancelled = true;
        if (!this.closing) this.closing = (async () => {
            try { await this.opening; } catch { /* A failed acquisition already unwound. */ }
            // Do not reuse a connector until the preceding teardown finishes.
            const closing = provisioning.then(() => this.destroy());
            provisioning = closing.catch(() => {});
            await closing;
        })();
        return this.closing;
    }

    contains(window) {
        const index = this.connector ? this.manager.get_monitor_for_connector(this.connector) : -1;
        return index >= 0 && window.get_monitor() === index;
    }

    rehome(window) {
        const index = this.originalConnector ? this.manager.get_monitor_for_connector(this.originalConnector) : -1;
        if (index >= 0 && window.get_monitor() >= 0) window.move_to_monitor(index);
    }

    async destroy() {
        const connector = this.connector;
        const path = this.path;
        this.connector = null;
        this.path = null;
        try {
            const index = this.originalConnector ? this.manager.get_monitor_for_connector(this.originalConnector) : -1;
            // move_to_monitor dereferences the current native monitor in
            // Mutter. A try/catch cannot catch its SIGSEGV on an unmanaged root.
            if (index >= 0 && this.moved && this.liveRoot()) {
                this.liveRoot().move_to_monitor(index);
                const r = this.original;
                this.liveRoot()?.move_resize_frame(true, r.x, r.y, r.width, r.height);
                if (this.maximized) this.liveRoot()?.maximize();
                if (this.fullscreen) this.liveRoot()?.make_fullscreen();
            }
        } catch { /* Still release the output if restoring geometry fails. */ }
        finally {
            if (this.unmanaging) this.observedRoot.disconnect(this.unmanaging);
            this.unmanaging = 0;
            this.observedRoot = null;
            this.root = null;
        }
        if (path) {
            try { await call(path, SESSION, 'Stop'); } catch { /* Already stopped. */ }
            // Mutter can reply before removing the monitor from the layout.
            for (let attempt = 0; connector && !this.timers.disabled && attempt < 80; attempt++) {
                if (this.manager.get_monitor_for_connector(connector) < 0) break;
                await this.timers.delay(25);
            }
        }
        this.unwatchPointer?.();
        this.unwatchPointer = null;
    }
}
