import GLib from 'gi://GLib';
import * as Main from 'resource:///org/gnome/shell/ui/main.js';

function drained() {
    // Let queued Clutter input events run before acknowledging the commit. The
    // following key/click must not overtake text on the client's Wayland socket.
    return new Promise(resolve => GLib.idle_add(GLib.PRIORITY_DEFAULT_IDLE, () => {
        resolve(); return GLib.SOURCE_REMOVE;
    }));
}

function stageDrained() {
    // EIS acknowledges backend processing before the stage's queued keys are
    // delivered during its next update. An idle alone can run before that frame.
    return new Promise((resolve, reject) => {
        let handler = 0;
        const timer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 1000, () => {
            global.stage.disconnect(handler);
            reject(new Error('wayland_text_unavailable'));
            return GLib.SOURCE_REMOVE;
        });
        handler = global.stage.connect('after-update', () => {
            global.stage.disconnect(handler);
            GLib.source_remove(timer);
            resolve();
        });
        global.stage.schedule_update();
    });
}

export class TextInput {
    constructor() {
        this.pending = Promise.resolve();
        this.closed = false;
        this.focusSerial = 0;
        this.focusSignal = global.display.connect('notify::focus-window', () => this.focusSerial++);
    }

    commit(window, text, valid, allowKeyboard = false) {
        const serial = this.focusSerial;
        const job = this.pending.then(() => this.deliver(window, text, valid, allowKeyboard, serial));
        this.pending = job.catch(() => {});
        return job;
    }

    focused(window, valid, serial = this.focusSerial) {
        if (this.closed || serial !== this.focusSerial || !valid() ||
            global.display.focus_window !== window || global.stage.get_key_focus())
            throw new Error('window_unavailable');
    }

    async deliver(window, text, valid, allowKeyboard, serial) {
        await stageDrained();
        await drained();
        this.focused(window, valid, serial);
        if (Main.inputMethod.currentFocus) {
            // The controller already performed composition. Deliver the final
            // UTF-8 text through the compositor's text-input protocol, without
            // re-composing it through the source machine's IM or clipboard.
            Main.inputMethod.commit(text);
            await drained();
            return 'text-input';
        }
        // Only this pre-delivery branch can authorize a keyboard alternative.
        // A timeout or exception after commit must never replay the text.
        if (allowKeyboard) return 'keyboard';
        throw new Error('wayland_text_unavailable');
    }

    destroy() {
        this.closed = true;
        if (this.focusSignal) global.display.disconnect(this.focusSignal);
        this.focusSignal = 0;
    }
}
