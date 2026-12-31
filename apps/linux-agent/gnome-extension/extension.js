import Clutter from 'gi://Clutter';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import Meta from 'gi://Meta';
import Mtk from 'gi://Mtk';
import Shell from 'gi://Shell';
import St from 'gi://St';
import {Extension} from 'resource:///org/gnome/shell/extensions/extension.js';
import * as Main from 'resource:///org/gnome/shell/ui/main.js';
import {VirtualOutput, applicationOutputSize, BridgeTimers} from './virtualOutput.js';
import {ApplicationScene} from './applicationScene.js';
import {LocalPointer} from './localPointer.js';
import {TextInput} from './textInput.js';
import {ClickCopy} from './clickCopy.js';
import {windowKind, preservesPopupFocus} from './windowPresentation.js';

// No Eval, shell commands or desktop scaling. Leases
// belong to the unique D-Bus sender, and die when that helper disconnects.
const XML = `<node><interface name="io.paneferry.Windows1"><method name="Call"><arg type="s" direction="in"/><arg type="s" direction="out"/></method></interface></node>`;
const bridgeVersion = 18;

function cancelClicks(lease) {
    lease.clickPress?.destroy();
    lease.clickPress = null;
    for (const click of lease.clickCopies?.values() ?? []) click.destroy();
    lease.clickCopies?.clear();
}

function exceedsCapture(info, width = info.width, height = info.height) {
    return width > info.max_width || height > info.max_height;
}

function validSize(width, height) {
    return [width, height].every(value => Number.isInteger(value) && value >= 1 && value <= 4096) &&
        width * height <= 8000000;
}

function requireOutputSize(limits, width, height) {
    const {scale} = limits;
    if (![1, 2].includes(scale) ||
        (width + limits.buffer_width - limits.width) * scale > applicationOutputSize[0] ||
        (height + limits.buffer_height - limits.height) * scale > applicationOutputSize[1])
        throw new Error('resolution_limited');
}

function discreteInput(request) {
    switch (request.op) {
    case 'pointer_target':
    case 'locate_x11':
    case 'scene_point':
        return !!(request.button || request.focus);
    case 'check_input':
        return request.motion !== true;
    case 'focus':
    case 'commit_text':
    case 'keyboard_target':
    case 'set_text':
    case 'get_text':
        return true;
    default:
        return null;
    }
}

export default class PaneFerry extends Extension {
    enable() {
        this.leases = new Map();
        this.localPointer = new LocalPointer();
        this.textInput = new TextInput();
        this.timers = new BridgeTimers();
        this.idleTimer = 0;
        this.object = Gio.DBusExportedObject.wrapJSObject(XML, this);
        this.object.export(Gio.DBus.session, '/io/paneferry/Windows');
        this.name = Gio.bus_own_name_on_connection(Gio.DBus.session, 'io.paneferry.Windows', Gio.BusNameOwnerFlags.NONE, null, null);
        this.ownerSignal = Gio.DBus.session.signal_subscribe('org.freedesktop.DBus', 'org.freedesktop.DBus', 'NameOwnerChanged', '/org/freedesktop/DBus', null, Gio.DBusSignalFlags.NONE,
            (_c, _s, _p, _i, _n, params) => {
                const [name, , owner] = params.deep_unpack();
                if (!owner && this.receiverScreen?.owner === name) this.endReceiverScreen();
                if (!owner) for (const [token, lease] of this.leases) if (lease.owner === name) this.release(token);
            });
    }
    disable() {
        this.endReceiverScreen();
        this.stopIdleTimer();
        this.timers.disable();
        this.textInput?.destroy();
        if (this.ownerSignal) Gio.DBus.session.signal_unsubscribe(this.ownerSignal);
        if (this.name) Gio.bus_unown_name(this.name);
        this.object?.unexport();
        for (const token of this.leases?.keys() ?? []) this.release(token);
        this.localPointer?.destroy();
        this.object = null; this.ownerSignal = 0; this.name = 0;
    }
    addLease(token, lease) {
        this.leases.set(token, lease);
        if (this.idleTimer) return;
        this.idleTimer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 500, () => {
            const now = GLib.get_monotonic_time();
            for (const lease of this.leases.values()) {
                if (lease.desktop) continue;
                // GNOME may place a newly opened unrelated application on the
                // focused window's monitor. Keep private outputs scoped to their
                // root/transients, returning such arrivals to the source monitor.
                if (lease.output?.connector && !lease.opening) {
                    const allowed = this.scope(lease.root, !!lease.canvas);
                    for (const window of this.windows()) {
                        if (lease.output.contains(window) && !allowed.includes(window)) lease.output.rehome(window);
                    }
                }
                if (!lease.opening && now - lease.lastUse > 3000000) {
                    this.discardPrepared(lease);
                    if (lease.output) this.suspendOutput(lease);
                }
            }
            return GLib.SOURCE_CONTINUE;
        });
    }
    stopIdleTimer() {
        if (this.idleTimer) GLib.source_remove(this.idleTimer);
        this.idleTimer = 0;
    }
    release(token) {
        const lease = this.leases.get(token);
        this.leases.delete(token);
        if (!this.leases.size) this.stopIdleTimer();
        if (lease) {
            lease.cancelled = true;
            cancelClicks(lease);
            this.discardPrepared(lease);
        }
        if (lease?.unmanaged) lease.root.disconnect(lease.unmanaged);
        if (lease?.scene) lease.scene.close();
        else lease?.output?.close();
    }
    suspendOutput(lease) {
        const closing = lease.scene ? lease.scene.close() : lease.output.close();
        lease.output = null;
        lease.scene = null;
        if (lease.receiverPlacement) {
            lease.scale = lease.receiverPlacement.scale;
            lease.receiverPlacement = null;
        }
        // The source is restored by close(). The next ordinary capture must
        // decide again using its current monitor, geometry and local focus.
        lease.onDesktop = lease.preferDesktop;
        lease.suspending = closing.finally(() => { lease.suspending = null; });
    }
    discardPrepared(lease) {
        if (!lease.prepared) return;
        lease.retiring = lease.prepared.output.close().finally(() => { lease.retiring = null; });
        lease.prepared = null;
    }
    requireOutputSlot() {
        if ([...this.leases.values()].filter(l => l.output || l.opening || l.prepared || l.suspending || l.retiring).length >= 4)
            throw new Error('session_limit');
    }
    takePreparedOutput(lease, scale, resizeWindow) {
        if (lease.prepared && lease.prepared.scale !== scale) this.discardPrepared(lease);
        if (lease.retiring) throw new Error('capture_pending');
        if (!lease.prepared) {
            this.requireOutputSlot();
            const output = new VirtualOutput(lease.root, null, this.localPointer, this.timers);
            const prepared = {output, scale};
            lease.prepared = prepared;
            // D-Bus provisioning can outlast the calling helper or controller.
            // Completion only publishes readiness. A later live scope commits the move.
            output.prepare(scale).then(() => { prepared.ready = true; }, error => { prepared.error = error; });
        }
        const prepared = lease.prepared;
        if (resizeWindow) {
            prepared.resizeWindow = resizeWindow;
            prepared.lastResize = GLib.get_monotonic_time();
        }
        if (prepared.error) {
            this.discardPrepared(lease);
            throw prepared.error;
        }
        if (!prepared.ready) throw new Error('capture_pending');
        lease.prepared = null;
        return prepared.output;
    }
    prepareOutput(lease) {
        lease.lastUse = GLib.get_monotonic_time();
        if (lease.cancelled) throw new Error('window_unavailable');
        if (lease.receiverPlacement && lease.opening) return lease.opening;
        // Awaiting even an already-resolved Promise yields to the shell's main
        // loop. Input and geometry queries need no such turn when this lease
        // has no Wayland output to provision, or its output is already ready.
        if (lease.onDesktop) return lease.suspending ?? null;
        if ((!lease.canvas && lease.root.get_client_type() !== Meta.WindowClientType.WAYLAND) ||
            (lease.output && !lease.opening && !lease.suspending)) return null;
        return this.ensureOutput(lease);
    }
    async ensureOutput(lease, beforeMove, forReceiver = false) {
        lease.lastUse = GLib.get_monotonic_time();
        if (!forReceiver && !lease.canvas && lease.root.get_client_type() !== Meta.WindowClientType.WAYLAND) return;
        if (lease.suspending) await lease.suspending;
        if (lease.cancelled) throw new Error('window_unavailable');
        if (lease.opening) { await lease.opening; return; }
        if (lease.output) return;
        this.requireOutputSlot();
        lease.opening = (async () => {
            for (const other of this.leases.values()) {
                if (other !== lease && other.output?.contains(lease.root)) {
                    other.output.rehome(lease.root);
                    await this.timers.delay(25);
                }
            }
            if (lease.cancelled) throw new Error('window_unavailable');
            lease.output = new VirtualOutput(lease.root, lease.canvas, this.localPointer, this.timers);
            await lease.output.open(lease.scale, beforeMove);
            if (lease.cancelled) throw new Error('window_unavailable');
            if (lease.canvas) {
                lease.scene = new ApplicationScene(lease.output, () => this.scope(lease.root, true));
                lease.scene.starting = lease.scene.start();
                await lease.scene.starting;
            }
        })();
        try { await lease.opening; }
        catch (error) {
            if (lease.scene) lease.scene.close();
            else lease.output?.close();
            lease.scene = null; lease.output = null; throw error;
        }
        finally { lease.opening = null; lease.lastUse = GLib.get_monotonic_time(); }
    }
    async promoteOutput(lease, limits, width, height, beforeMove, resizeWindow) {
        const {scale} = limits;
        requireOutputSize(limits, width, height);
        const prepared = lease.deferCapture ? this.takePreparedOutput(lease, scale, resizeWindow) : null;
        // Reuse this output until the lease goes idle and restores the source.
        const previousScale = lease.scale;
        lease.onDesktop = false;
        lease.scale = scale;
        try {
            if (prepared) {
                lease.output = prepared;
                lease.opening = prepared.place(scale);
                try { await lease.opening; }
                finally { lease.opening = null; }
            } else await this.ensureOutput(lease, beforeMove);
        }
        catch (error) {
            if (prepared) this.suspendOutput(lease);
            lease.onDesktop = true;
            lease.scale = previousScale;
            throw error;
        }
    }
    windows() {
        return global.get_window_actors().map(actor => actor.meta_window)
            .filter(w => w && w.get_pid() > 0 && ![Meta.WindowType.DESKTOP, Meta.WindowType.DOCK].includes(w.get_window_type()));
    }
    describe(w, order = 0) {
        const frame = w.get_frame_rect();
        const buffer = w.get_buffer_rect();
        const client = w.get_client_content_rect();
        const monitor = global.display.get_monitor_geometry(w.get_monitor());
        const parent = w.get_transient_for();
        const app = Shell.WindowTracker.get_default().get_window_app(w);
        return {bridge_version: bridgeVersion, id: String(w.get_id()), window_id: w.get_stable_sequence(), pid: w.get_pid(),
            window_kind: windowKind(w, Meta.WindowType), stack_order: order,
            app_id: app?.get_id() ?? '', name: app?.get_name() ?? w.get_wm_class() ?? '',
            title: Array.from(w.get_title() ?? '').slice(0, 256).join(''), native: w.get_client_type() === Meta.WindowClientType.WAYLAND,
            xwindow: w.get_client_type() === Meta.WindowClientType.X11 ? w.xwindow : null,
            x: frame.x, y: frame.y, width: frame.width, height: frame.height,
            client_x: client.x, client_y: client.y, client_width: client.width, client_height: client.height,
            buffer_x: buffer.x, buffer_y: buffer.y, buffer_width: buffer.width, buffer_height: buffer.height,
            capture_size: [monitor.width, monitor.height],
            max_width: monitor.width - (buffer.width - frame.width), max_height: monitor.height - (buffer.height - frame.height),
            parent_id: parent?.get_stable_sequence() ?? null, minimized: w.minimized,
            focused: !w.minimized && global.display.focus_window === w,
            scale: w.get_compositor_private()?.get_resource_scale() ?? 1};
    }
    scope(root, composed = false) {
        // X11 geometry leases serve the XComposite backend, which cannot
        // capture native Wayland transients (for example portal dialogs).
        // Stop at that boundary, including any descendants owned by the native
        // dialog. Its independent PipeWire lease can capture the whole subtree.
        // Composed scenes clone compositor actors and can include native portal
        // dialogs. Ordinary XComposite leases must retain their X11 boundary.
        const x11Only = !composed && root?.get_client_type() === Meta.WindowClientType.X11;
        return this.windows().filter(w => {
            const seen = new Set();
            for (let at = w; at && !seen.has(at); at = at.get_transient_for()) {
                if (x11Only && at.get_client_type() !== Meta.WindowClientType.X11) return false;
                if (at === root) return true;
                seen.add(at);
            }
            return false;
        });
    }
    focusWindow(w, scope) {
        const kind = windowKind(w, Meta.WindowType);
        if (!['tooltip', 'passive', 'menu', 'popup'].includes(kind) &&
            !preservesPopupFocus(w, global.display.focus_window, scope, Meta.WindowType)) Main.activateWindow(w);
    }
    requireIdleInput(discrete) {
        if (discrete !== null && this.localPointer.localActive(discrete)) throw new Error('local_input_active');
    }
    pendingCopiesBeforeFocus(lease) {
        const reads = [];
        for (const other of this.leases.values()) {
            if (other === lease || !other.clickCopies) continue;
            for (const click of other.clickCopies.values()) {
                const done = click.untilTaken();
                if (done) reads.push(done);
            }
        }
        return reads.length ? Promise.all(reads) : null;
    }
    requireIdleFocus(lease) {
        if (this.scope(lease.root).includes(global.display.focus_window)) this.requireIdleInput(true);
    }
    desktopPoint(w, r) {
        const frame = w.get_frame_rect();
        const scale = w.get_compositor_private()?.get_resource_scale() ?? 1;
        if (w.minimized || ![r.x, r.y, r.width, r.height].every(Number.isInteger) ||
            r.width !== Math.round(frame.width * scale) || r.height !== Math.round(frame.height * scale) ||
            r.x < 0 || r.y < 0 || r.x >= r.width || r.y >= r.height) return {blocked: true};
        const x = frame.x + Math.floor(r.x * frame.width / r.width);
        const y = frame.y + Math.floor(r.y * frame.height / r.height);
        // RecordWindow sees the selected window's own texture even when it is
        // covered. Pointer input must still hit that exact window on the seat.
        let actor = global.stage.get_actor_at_pos(Clutter.PickMode.REACTIVE, x, y);
        while (actor && !actor.meta_window) actor = actor.get_parent();
        return actor?.meta_window === w ? {point: {x, y}} : {blocked: true};
    }
    async beginReceiverScreen(owner, xid) {
        if (!Number.isInteger(xid) || xid <= 0 || xid > 0xffffffff) throw new Error('invalid_request');
        const exported = this.object;
        // Resolve the caller on the bus, never accept a claimed PID or select a
        // monitor by name. Only the caller's own mapped XWayland surface counts.
        const [pid] = await new Promise((resolve, reject) => Gio.DBus.session.call(
            'org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus', 'GetConnectionUnixProcessID',
            new GLib.Variant('(s)', [owner]), new GLib.VariantType('(u)'), Gio.DBusCallFlags.NONE, 1000, null,
            (bus, response) => {
                try { resolve(bus.call_finish(response).deep_unpack()); } catch (error) { reject(error); }
            }));
        const window = global.get_window_actors().map(a => a.meta_window).find(w => w &&
            w.get_pid() === pid && w.get_client_type() === Meta.WindowClientType.X11 && w.xwindow === xid);
        if (!exported || this.object !== exported || !window || window.get_monitor() < 0)
            throw new Error('window_unavailable');
        if (this.receiverScreen?.window === window && this.receiverScreen.owner === owner) return {};
        if (this.receiverScreen) throw new Error('session_controlled');
        this.receiverScreen = {owner, window, unmanaged: window.connect('unmanaged', () => this.endReceiverScreen())};
        return {};
    }
    endReceiverScreen() {
        const screen = this.receiverScreen;
        if (!screen) return;
        this.receiverScreen = null;
        screen.window.disconnect(screen.unmanaged);
        for (const lease of this.leases.values()) {
            if (lease.receiverPlacement?.screen !== screen) continue;
            const restore = () => {
                if (!lease.cancelled && lease.receiverPlacement?.screen === screen && lease.output)
                    this.suspendOutput(lease);
            };
            if (lease.opening) lease.opening.then(restore, () => {});
            else restore();
        }
    }
    async prepareReceiverInput(lease, discrete) {
        const screen = this.receiverScreen;
        if (!screen || discrete === null || lease.cancelled || lease.canvas) return;
        if (lease.opening) await lease.opening;
        if (lease.suspending) await lease.suspending;
        if (this.receiverScreen !== screen || lease.cancelled || lease.output ||
            screen.window.get_monitor() !== lease.root.get_monitor()) return;
        if (lease.retiring || lease.prepared || lease.receiverPlacement) throw new Error('capture_pending');
        // Only move an actively controlled app when the receiver covers its
        // real monitor. The visible fullscreen surface remains input-opaque.
        const placement = {screen, scale: lease.scale};
        lease.receiverPlacement = placement;
        const oldDesktop = lease.onDesktop;
        lease.onDesktop = false;
        lease.scale = lease.root.get_compositor_private()?.get_resource_scale() === 2 ? 2 : 1;
        try {
            await this.ensureOutput(lease, () => {
                if (lease.cancelled || this.receiverScreen !== screen) throw new Error('window_unavailable');
                this.requireIdleInput(discrete);
            }, true);
        } catch (error) {
            if (lease.receiverPlacement === placement) {
                lease.receiverPlacement = null;
                lease.scale = placement.scale;
                lease.onDesktop = oldDesktop;
            }
            throw error;
        }
    }
    observeClick(lease, request, target, result) {
        const press = lease.clickPress;
        lease.clickPress = null;
        const id = request.copy_request_id;
        const start = request.click_press === true;
        if (result.blocked || (!start && (request.focus || typeof id !== 'string' ||
            !/^[a-zA-Z0-9_-]{1,100}$/.test(id)))) {
            press?.destroy();
            return;
        }
        const valid = () => this.leases.get(request.token) === lease && !lease.cancelled &&
            !Main.sessionMode.isLocked && !global.stage.get_key_focus() &&
            !this.localPointer.localActive(true) && global.display.focus_window === target &&
            this.scope(lease.root, !!lease.canvas).includes(target);
        if (target?.get_client_type() !== Meta.WindowClientType.WAYLAND || !valid()) {
            press?.destroy();
            return;
        }
        const copies = lease.clickCopies ??= new Map();
        if (start || request.click_press === undefined) {
            // Older agents only notify the bridge on release.
            for (const click of copies.values()) click.seal();
            press?.destroy();
            if (start) {
                lease.clickPress = new ClickCopy(null, request.window_id, valid);
                return;
            }
        }
        let click;
        if (request.click_press === undefined) {
            click = new ClickCopy(id, request.window_id, valid);
        } else {
            if (!press?.release(id, request.window_id)) return;
            click = press;
        }
        copies.get(id)?.destroy();
        copies.set(id, click);
        if (copies.size > 8) {
            const oldest = copies.keys().next().value;
            copies.get(oldest).destroy();
            copies.delete(oldest);
        }
        result.click_armed = true;
    }
    setClipboardText(text) {
        for (const lease of this.leases.values()) cancelClicks(lease);
        if (typeof text !== 'string' || new TextEncoder().encode(text).length > 8192 || text.includes('\0')) throw new Error('invalid_text');
        St.Clipboard.get_default().set_text(St.ClipboardType.CLIPBOARD, text);
        return {};
    }
    readClipboardText() {
        return new Promise((resolve, reject) => {
            let timer = 0;
            const fail = () => {
                timer = 0; reject(new Error('clipboard_copy_failed')); return GLib.SOURCE_REMOVE;
            };
            timer = this.timers.add(1500, fail, fail);
            if (!timer) return;
            St.Clipboard.get_default().get_text(St.ClipboardType.CLIPBOARD, (_c, text) => {
                if (!timer) return;
                this.timers.remove(timer); timer = 0;
                if (new TextEncoder().encode(text ?? '').length > 8192 || text?.includes('\0')) reject(new Error('invalid_text'));
                else resolve({text: text ?? ''});
            });
        });
    }
    adaptiveGeometry(lease, r) {
        // Query or modify only a live compositor object on this lease. Never
        // activate a window or provision/promote a private capture output here.
        if (lease.desktop || lease.canvas || lease.cancelled || !this.windows().includes(lease.root))
            throw new Error('window_unavailable');
        const w = this.scope(lease.root).find(window => window.get_stable_sequence() === r.window_id);
        if (!w || String(w.get_id()) !== r.id || w.get_pid() !== r.pid ||
            w.get_client_type() !== Meta.WindowClientType.WAYLAND) throw new Error('window_unavailable');
        if (r.op === 'adaptive_place') {
            if (w.is_fullscreen()) throw new Error('unsupported_fullscreen');
            if (!validSize(r.width, r.height)) throw new Error('invalid_dimensions');
            let {width, height, x, y} = r;
            if (r.restore === true) {
                if (![x, y].every(n => Number.isInteger(n) && n >= -2147483648 && n <= 2147483647))
                    throw new Error('invalid_dimensions');
            } else {
                this.requireIdleInput(true);
                const area = w.get_work_area_current_monitor(), rect = w.get_frame_rect();
                const limits = this.describe(w);
                width = Math.min(width, area.width, limits.max_width);
                height = Math.min(height, area.height, limits.max_height);
                if (!validSize(width, height)) throw new Error('resolution_limited');
                x = Math.max(area.x, Math.min(rect.x, area.x + area.width - width));
                y = Math.max(area.y, Math.min(rect.y, area.y + area.height - height));
            }
            w.unmaximize();
            w.move_resize_frame(true, x, y, width, height);
        }
        const {x, y, width, height} = w.get_frame_rect();
        return {x, y, width, height, fullscreen: w.is_fullscreen()};
    }
    async CallAsync([encoded], invocation) {
        let result;
        try {
            if (encoded.length > 65536) throw new Error('invalid_request');
            const r = JSON.parse(encoded);
            const owner = invocation.get_sender();
            if (Main.sessionMode.isLocked || (Main.sessionMode.currentMode !== 'user' && Main.sessionMode.parentMode !== 'user')) throw new Error('desktop_locked');
            if (r.op === 'extension_display.begin') result = await this.beginReceiverScreen(owner, r.xid);
            else if (r.op === 'extension_display.end') {
                if (this.receiverScreen?.owner === owner) this.endReceiverScreen();
                result = {};
            }
            else if (r.op === 'list') result = global.display.sort_windows_by_stacking(this.windows()).slice(0, 128).map((w, order) => this.describe(w, order));
            else if (r.op === 'activate_app') {
                if (typeof r.desktop_id !== 'string' || r.desktop_id.length > 1024 ||
                    !r.desktop_id.endsWith('.desktop') || r.desktop_id.includes('/') ||
                    r.desktop_id.includes('\\') || r.desktop_id.includes('\0')) throw new Error('invalid_request');
                const app = Shell.AppSystem.get_default().lookup_app(r.desktop_id);
                if (!app?.get_app_info()?.should_show()) throw new Error('desktop_application_unavailable');
                app.activate();
                result = {};
            }
            else if (r.op === 'acquire') {
                const root = this.windows().find(w => String(w.get_id()) === r.id && w.get_pid() === r.pid);
                if (!root) throw new Error('window_unavailable');
                const selected = this.scope(root, !!r.scene);
                if ([...this.leases.values()].some(l => this.scope(l.root, !!l.canvas).some(w => selected.includes(w)))) throw new Error('session_controlled');
                if (this.leases.size >= 16) throw new Error('session_limit');
                const token = GLib.uuid_string_random();
                if (r.scene && (![r.scene.width, r.scene.height].every(Number.isInteger) ||
                    r.scene.width < 640 || r.scene.height < 480 || r.scene.width > 4096 || r.scene.height > 4096 ||
                    r.scene.width * r.scene.height > 8000000 || r.scene.width % (r.scale ?? 2) || r.scene.height % (r.scale ?? 2)))
                    throw new Error('invalid_dimensions');
                const scale = r.scale ?? 2;
                const window = r.in_place === true && scale === 1 && !r.scene &&
                    root.get_client_type() === Meta.WindowClientType.WAYLAND ? this.describe(root) : null;
                const deferCapture = !!window && r.defer_capture === true;
                const onDesktop = !!window && (deferCapture || !exceedsCapture(window));
                const lease = {owner, root, output: null, scale, canvas: r.scene ?? null, preferDesktop: !!window, onDesktop, deferCapture};
                this.addLease(token, lease);
                try {
                    lease.unmanaged = root.connect('unmanaged', () => this.release(token));
                    const ready = this.prepareOutput(lease);
                    if (ready) await ready;
                } catch (error) { this.release(token); throw error; }
                if (this.leases.get(token) !== lease) throw new Error('window_unavailable');
                result = {token, on_desktop: onDesktop, window: onDesktop ? window : this.describe(root)};
            } else if (r.op === 'acquire_desktop') {
                if (this.leases.size >= 16) throw new Error('session_limit');
                const token = GLib.uuid_string_random();
                this.addLease(token, {owner, desktop: true, root: null, output: null});
                result = {token};
            } else {
                const lease = this.leases.get(r.token);
                if (!lease || lease.owner !== owner) throw new Error('window_unavailable');
                if (r.op === 'release') { this.release(r.token); result = {}; }
                else if (r.op === 'adaptive_geometry' || r.op === 'adaptive_place') {
                    result = this.adaptiveGeometry(lease, r);
                }
                else if (r.op === 'take_click_copy' && !lease.desktop) {
                    // Taking an existing result must never focus a window,
                    // prepare an output or read the current clipboard.
                    const click = lease.clickCopies?.get(r.copy_request_id);
                    result = click?.take(r.copy_request_id, r.window_id) ?? {};
                    if (click && click.windowId === r.window_id && !result.pending)
                        lease.clickCopies.delete(r.copy_request_id);
                }
                else if (lease.desktop) {
                    if (r.op === 'set_text') result = this.setClipboardText(r.text);
                    else if (r.op === 'get_text') result = await this.readClipboardText();
                    else if (r.op === 'commit_text') {
                        if (typeof r.text !== 'string' || !r.text || new TextEncoder().encode(r.text).length > 8192 || r.text.includes('\0')) throw new Error('invalid_text');
                        const focused = global.display.focus_window;
                        if (!focused || !this.windows().includes(focused)) throw new Error('window_unavailable');
                        const method = await this.textInput.commit(focused, r.text, () => this.leases.get(r.token) === lease &&
                            !Main.sessionMode.isLocked && this.windows().includes(focused));
                        result = {method};
                    } else throw new Error('invalid_request');
                }
                else {
                    if (!this.windows().includes(lease.root)) throw new Error('window_unavailable');
                    const discrete = discreteInput(r);
                    // A suppressed input must not reopen or move a private
                    // output. Check again if setup yielded to local input.
                    this.requireIdleInput(discrete);
                    if (r.op === 'focus' || (r.op === 'pointer_target' && r.focus)) {
                        const reads = this.pendingCopiesBeforeFocus(lease);
                        if (reads) {
                            await reads;
                            if (Main.sessionMode.isLocked) throw new Error('desktop_locked');
                            if (this.leases.get(r.token) !== lease || !this.windows().includes(lease.root))
                                throw new Error('window_unavailable');
                            this.requireIdleInput(discrete);
                        }
                    }
                    if (this.receiverScreen && discrete !== null) {
                        await this.prepareReceiverInput(lease, discrete);
                        this.requireIdleInput(discrete);
                    }
                    if (lease.deferCapture && lease.suspending && (r.op === 'scope' || r.op === 'resize')) throw new Error('capture_pending');
                    const ready = r.op === 'check_input' ? null : this.prepareOutput(lease);
                    if (ready) { await ready; this.requireIdleInput(discrete); }
                    if (this.leases.get(r.token) !== lease) throw new Error('window_unavailable');
                    const scope = this.scope(lease.root, !!lease.canvas);
                    let w = r.xwindow ? scope.find(window => window.get_client_type() === Meta.WindowClientType.X11 && window.xwindow === r.xwindow)
                        : scope.find(window => window.get_stable_sequence() === r.window_id);
                    if (r.op === 'check_input') result = {};
                    else if (r.op === 'scene') {
                        if (!lease.scene) throw new Error('invalid_request');
                        result = lease.scene.info();
                    } else if (r.op === 'scene_point') {
                        if (!lease.scene) throw new Error('invalid_request');
                        result = lease.scene.point(r.x, r.y, r.width, r.height);
                    } else if (r.op === 'pointer_target') {
                        if (!w) throw new Error('window_unavailable');
                        if (lease.scene) {
                            if (r.focus) lease.scene.focus();
                            result = lease.scene.point(r.x, r.y, r.width, r.height);
                        } else {
                            if (r.focus) this.focusWindow(w, scope);
                            result = lease.onDesktop ? this.desktopPoint(w, r) : this.describe(w);
                        }
                        if (r.button === 1) {
                            try {
                                this.observeClick(lease, r, lease.scene ? global.display.focus_window : w, result);
                            } catch {
                                // Clipboard failures must never suppress a pointer release.
                                cancelClicks(lease);
                            }
                        }
                    } else if (r.op === 'scope') {
                        const describeScope = windows => global.display.sort_windows_by_stacking(windows)
                            .slice(0, 16).map((window, order) => this.describe(window, order));
                        result = describeScope(scope);
                        if (lease.onDesktop && r.capture_lookup !== true) {
                            const rootId = lease.root.get_stable_sequence();
                            const root = result.find(info => info.window_id === rootId);
                            if (root && exceedsCapture(root)) {
                                if (!validSize(root.width * root.scale, root.height * root.scale))
                                    throw new Error('resolution_limited');
                                // Ubuntu may resize the original window while detached or
                                // move it to a smaller monitor. Rebuild capture on a fitting
                                // output once local input in this window has gone idle.
                                const requireIdleFocus = () => this.requireIdleFocus(lease);
                                requireIdleFocus();
                                await this.promoteOutput(lease, root, root.width, root.height, requireIdleFocus);
                                if (this.leases.get(r.token) !== lease) throw new Error('window_unavailable');
                                result = describeScope(this.scope(lease.root));
                            } else if (lease.prepared && (!scope.includes(lease.prepared.resizeWindow) ||
                                GLib.get_monotonic_time() - lease.prepared.lastResize > 3000000)) {
                                this.discardPrepared(lease);
                            }
                        }
                    }
                    else {
                        if (lease.scene && r.op === 'commit_text') w = lease.scene.focus();
                        if (!w) throw new Error('window_unavailable');
                        if (r.op === 'resize' || r.op === 'resize_x11') {
                            if (lease.scene) throw new Error('resolution_limited');
                            if (!validSize(r.width, r.height)) throw new Error('invalid_dimensions');
                            if (w.get_client_type() === Meta.WindowClientType.WAYLAND) {
                                let limits = this.describe(w);
                                if (lease.onDesktop && exceedsCapture(limits, r.width, r.height)) {
                                    if (lease.deferCapture) this.requireIdleFocus(lease);
                                    await this.promoteOutput(lease, limits, r.width, r.height, null, w);
                                    if (this.leases.get(r.token) !== lease || !this.scope(lease.root).includes(w))
                                        throw new Error('window_unavailable');
                                    limits = this.describe(w);
                                } else if (lease.prepared?.resizeWindow === w) this.discardPrepared(lease);
                                if (exceedsCapture(limits, r.width, r.height)) throw new Error('resolution_limited');
                            }
                            if (w.is_fullscreen()) w.unmake_fullscreen();
                            w.unmaximize();
                            // Unmaximizing can synchronously restore a different
                            // frame. Compare frame/client rectangles from the
                            // same state, not the old maximized outer bounds.
                            const rect = w.get_frame_rect();
                            // This is an explicit controller resize. Mutter otherwise
                            // clamps programmatic requests to the physical work area.
                            let width = r.width, height = r.height;
                            if (r.op === 'resize_x11') {
                                const client = w.get_client_content_rect();
                                const wanted = w.protocol_to_stage_rect(new Mtk.Rectangle({x: 0, y: 0, width, height}));
                                width = wanted.width + rect.width - client.width;
                                height = wanted.height + rect.height - client.height;
                            }
                            // Mutter can publish the new capture crop before a
                            // Wayland client has painted the enlarged buffer.
                            // Prime each private output with one distinct
                            // configure; a repeated identical size is ignored.
                            const output = lease.output;
                            lease.primedWindows ??= new Map();
                            const windowId = w.get_stable_sequence();
                            if (w.get_client_type() === Meta.WindowClientType.WAYLAND &&
                                output && lease.primedWindows.get(windowId) !== output) {
                                w.move_resize_frame(true, rect.x, rect.y,
                                    width > 1 ? width - 1 : width + 1,
                                    height > 1 ? height - 1 : height + 1);
                                await this.timers.delay(250);
                                if (this.leases.get(r.token) !== lease || lease.output !== output ||
                                    !this.windows().includes(w)) throw new Error('window_unavailable');
                                lease.primedWindows.set(windowId, output);
                            }
                            w.move_resize_frame(true, rect.x, rect.y, width, height);
                            result = this.describe(w);
                        } else if (r.op === 'locate_x11') {
                            if (![r.x, r.y, r.width, r.height].every(Number.isInteger) || r.x < 0 || r.y < 0 || r.x >= r.width || r.y >= r.height) throw new Error('invalid_dimensions');
                            const frame = w.get_frame_rect();
                            let client = w.get_client_content_rect();
                            const pixels = w.stage_to_protocol_rect(client);
                            if (pixels.width !== r.width || pixels.height !== r.height) throw new Error('window_unavailable');
                            const area = w.get_work_area_current_monitor();
                            let x = client.x + r.x * client.width / r.width;
                            let y = client.y + r.y * client.height / r.height;
                            const dx = Math.max(area.x + 8, Math.min(x, area.x + area.width - 9)) - x;
                            const dy = Math.max(area.y + 8, Math.min(y, area.y + area.height - 9)) - y;
                            if (dx || dy) {
                                // Pan only the selected oversized window, so EIS
                                // can reach its off-screen controls without clipping.
                                w.move_frame(true, Math.round(frame.x + dx), Math.round(frame.y + dy));
                                client = w.get_client_content_rect();
                                x = client.x + r.x * client.width / r.width;
                                y = client.y + r.y * client.height / r.height;
                            }
                            if (x < area.x || y < area.y || x >= area.x + area.width || y >= area.y + area.height) throw new Error('window_unavailable');
                            result = {x: Math.round(x), y: Math.round(y)};
                        } else if (r.op === 'focus') {
                            if (lease.scene) lease.scene.focus();
                            else this.focusWindow(w, scope);
                            if (lease.onDesktop && !scope.includes(global.display.focus_window))
                                throw new Error('window_unavailable');
                            result = {};
                        }
                        else if (r.op === 'close') { w.delete(global.get_current_time()); result = {}; }
                        else if (r.op === 'commit_text') {
                            if (typeof r.text !== 'string' || !r.text || new TextEncoder().encode(r.text).length > 8192 || r.text.includes('\0')) throw new Error('invalid_text');
                            const method = await this.textInput.commit(w, r.text, () => {
                                this.requireIdleInput(true);
                                return this.leases.get(r.token) === lease && !Main.sessionMode.isLocked &&
                                    this.scope(lease.root, !!lease.canvas).includes(w);
                            }, r.allow_keyboard === true);
                            result = method === 'keyboard'
                                ? {method, window_id: w.get_stable_sequence(), pid: w.get_pid(),
                                    focus_serial: this.textInput.focusSerial} : {method};
                        } else if (r.op === 'keyboard_target') {
                            // Recheck without activating a window. A local focus change
                            // while preparing a key sequence must abort delivery.
                            this.textInput.focused(w, () => w.get_pid() === r.pid, r.focus_serial);
                            const modifiers = global.get_pointer()[2];
                            const mask = Clutter.ModifierType;
                            if (Main.inputMethod.currentFocus || modifiers & (mask.CONTROL_MASK | mask.MOD1_MASK |
                                mask.SUPER_MASK | mask.SHIFT_MASK | mask.LOCK_MASK | mask.MOD5_MASK))
                                throw new Error('wayland_text_unavailable');
                            result = {ready: true};
                        } else if (r.op === 'set_text') {
                            result = this.setClipboardText(r.text);
                        } else if (r.op === 'get_text') {
                            result = await this.readClipboardText();
                        } else throw new Error('invalid_request');
                    }
                }
            }
            invocation.return_value(new GLib.Variant('(s)', [JSON.stringify({result})]));
        } catch (error) {
            const allowed = ['unsupported_fullscreen', 'desktop_locked', 'desktop_application_unavailable', 'window_unavailable', 'session_controlled', 'session_limit', 'invalid_request', 'invalid_dimensions', 'invalid_text', 'clipboard_copy_failed', 'resolution_limited', 'wayland_text_unavailable', 'local_input_active', 'capture_pending'];
            if (!allowed.includes(error.message)) console.error(`PaneFerry compositor API: ${error.message}
${error.stack}`);
            invocation.return_value(new GLib.Variant('(s)', [JSON.stringify({error: allowed.includes(error.message) ? error.message : 'wayland_bridge_failed'})]));
        }
    }
}
