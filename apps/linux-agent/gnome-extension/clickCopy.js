import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import GObject from 'gi://GObject';
import Meta from 'gi://Meta';

const maxBytes = 8192;

// Read this exact offer, never the clipboard that happens to be current when
// an asynchronous callback runs. One extra byte distinguishes overflow from EOF.
async function readOffer(source, mime, cancel) {
    const stream = await new Promise((resolve, reject) => {
        source.read_async(mime, cancel, (owner, result) => {
            try { resolve(owner.read_finish(result)); } catch (e) { reject(e); }
        });
    });
    try {
        const data = new Uint8Array(maxBytes + 1);
        let size = 0;
        while (size <= maxBytes) {
            const bytes = await new Promise((resolve, reject) => {
                stream.read_bytes_async(data.length - size, GLib.PRIORITY_DEFAULT, cancel, (s, result) => {
                    try { resolve(s.read_bytes_finish(result)); } catch (e) { reject(e); }
                });
            });
            if (!bytes.get_size()) break;
            data.set(bytes.get_data(), size);
            size += bytes.get_size();
        }
        if (!size || size > maxBytes) return null;
        const text = new TextDecoder('utf-8', {fatal: true}).decode(data.subarray(0, size));
        return text && !text.includes('\0') ? text : null;
    } finally {
        stream.close(null);
    }
}

// A press may retain a new offer, but only a matched release permits a read.
// Mutter accepts native data-device selections only from its focused client.
export class ClickCopy {
    constructor(id, windowId, valid) {
        this.id = id;
        this.windowId = windowId;
        this.valid = valid;
        this.cancel = new Gio.Cancellable();
        this.selection = global.display.get_selection();
        this.started = GLib.get_monotonic_time();
        try {
            this.signal = this.selection.connect('owner-changed', (_s, kind, source) => {
                if (kind === Meta.SelectionType.SELECTION_CLIPBOARD && source)
                    this.changed(source).catch(() => this.destroy());
            });
            this.focusSignal = global.display.connect('notify::focus-window', () => this.destroy());
            this.expire(id ? 300 : 2000);
        } catch (e) {
            this.destroy();
            throw e;
        }
    }

    expire(ms) {
        if (this.timer) GLib.source_remove(this.timer);
        this.timer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, () => {
            this.timer = 0;
            try { this.unchanged = !!this.id && !this.source && this.valid(); }
            finally { this.destroy(); }
            return GLib.SOURCE_REMOVE;
        });
    }

    release(id, windowId) {
        if (this.closed || this.id || this.windowId !== windowId || !this.valid() ||
            GLib.get_monotonic_time() - this.started > 2000000) {
            this.destroy();
            return false;
        }
        this.id = id;
        this.started = GLib.get_monotonic_time();
        if (this.source) this.read(this.source).catch(() => this.destroy());
        else this.expire(300);
        return true;
    }

    // Stop attributing offers to this gesture when the next one begins.
    // Keep an already-started read alive under the original focus checks.
    seal() {
        if (this.closed || !this.signal) return;
        this.selection.disconnect(this.signal);
        this.signal = 0;
        if (!this.source) {
            this.unchanged = this.valid();
            this.destroy();
        }
    }

    // Only a different lease can wait here. The originating agent must
    // remain free to collect this result, or let the existing timer expire.
    untilTaken() {
        if (this.closed) return null;
        this.completion ??= new Promise(resolve => { this.settle = resolve; });
        return this.completion;
    }

    async changed(source) {
        const elapsed = GLib.get_monotonic_time() - this.started;
        if (this.closed || this.source || elapsed > (this.id ? 300000 : 2000000) ||
            !this.valid() || !source.is_active() ||
            GObject.type_name_from_instance(source) !== 'MetaSelectionSourceWayland')
            return this.destroy();
        this.source = source;
        if (this.id) await this.read(source);
    }

    async read(source) {
        if (!source.is_active() || !this.valid()) return this.destroy();
        const types = source.get_mimetypes();
        const mime = types.find(t => /^text\/plain\s*;\s*charset\s*=\s*utf-8$/i.test(t)) ??
            ['UTF8_STRING', 'text/plain'].find(t => types.includes(t));
        if (!mime) return this.destroy();
        this.expire(400);
        const text = await readOffer(source, mime, this.cancel);
        if (this.closed || !text || !source.is_active() || !this.valid()) return this.destroy();
        this.text = text;
    }

    take(id, windowId) {
        if (this.id !== id || this.windowId !== windowId) return {};
        if (this.unchanged) {
            this.unchanged = false;
            return {unchanged: true};
        }
        if (this.closed) return {};
        if (!this.valid() || (this.source && !this.source.is_active())) {
            this.destroy();
            return {};
        }
        if (!this.text) return {pending: true};
        const text = this.text;
        this.destroy();
        return {text};
    }

    destroy() {
        if (this.closed) return;
        this.closed = true;
        this.settle?.();
        this.settle = null;
        this.cancel.cancel();
        if (this.signal) this.selection.disconnect(this.signal);
        if (this.focusSignal) global.display.disconnect(this.focusSignal);
        if (this.timer) GLib.source_remove(this.timer);
        this.text = this.source = this.valid = null;
    }
}
