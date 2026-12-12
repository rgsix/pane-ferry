import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import vm from 'node:vm';

const source = readFileSync(new URL('../../apps/linux-agent/gnome-extension/clickCopy.js', import.meta.url), 'utf8')
    .replace(/^import .*;$/gm, '').replace('export class', 'class');
let time = 0, next = 0;
const timers = new Map();
const GLib = {
    get_monotonic_time: () => time,
    source_remove: id => timers.delete(id),
    timeout_add(_priority, ms, fn) { timers.set(++next, {at: time + ms * 1000, fn}); return next; },
};
function advance(ms) {
    time += ms * 1000;
    for (const [id, {at, fn}] of timers) if (at <= time) { timers.delete(id); fn(); }
}
function signals(name) {
    const listeners = new Map();
    return {
        listeners,
        connect(key, fn) { assert.equal(name, key); listeners.set(++next, fn); return next; },
        disconnect(id) { assert.ok(listeners.delete(id)); },
        emit(...args) { for (const fn of listeners.values()) fn(this, ...args); },
    };
}
const selection = signals('owner-changed');
const display = {...signals('notify::focus-window'), get_selection: () => selection};
const ClickCopy = vm.runInNewContext(source + '\nClickCopy;', {
    GLib, TextDecoder, global: {display},
    Gio: {Cancellable: class { cancel() { this.cancelled = true; }}},
    Meta: {SelectionType: {SELECTION_CLIPBOARD: 1}},
    GObject: {type_name_from_instance: s => s.type},
});
function offer(value = 'https://example.org/中文') {
    const bytes = typeof value === 'string' ? new TextEncoder().encode(value) : value;
    let offset = 0;
    const stream = {
        read_bytes_async(limit, priority, cancel, cb) {
            assert.ok(!cancel.cancelled);
            const chunk = bytes.slice(offset, offset + Math.min(371, limit));
            offset += chunk.length;
            cb(this, {get_size: () => chunk.length, get_data: () => chunk});
        },
        read_bytes_finish: value => value,
        close() { this.closed = true; },
    };
    return {
        type: 'MetaSelectionSourceWayland', reads: 0, active: true, stream,
        is_active() { return this.active; },
        get_mimetypes: () => ['text/plain;charset=utf-8', 'text/html'],
        read_async(mime, cancel, cb) {
            assert.equal(mime, 'text/plain;charset=utf-8');
            this.reads++;
            cb(this, stream);
        },
        read_finish: value => value,
    };
}
const flush = () => new Promise(resolve => setImmediate(resolve));
const begin = (valid = () => true) => new ClickCopy('id', 7, valid);
function clean() {
    assert.equal(selection.listeners.size + display.listeners.size + timers.size, 0);
}
for (const outcome of ['release', 'drag', 'other window', 'timeout', 'focus lost']) {
    const click = new ClickCopy(null, 7, () => true), link = offer('press link');
    selection.emit(1, link);
    assert.equal(link.reads, 0);
    advance(outcome === 'timeout' ? 2001 : 450);
    if (outcome === 'drag') click.destroy();
    if (outcome === 'focus lost') display.emit();
    assert.equal(click.release('id', outcome === 'other window' ? 8 : 7), outcome === 'release');
    await flush();
    assert.equal(link.reads, outcome === 'release' ? 1 : 0);
    assert.equal(click.take('id', 7).text, outcome === 'release' ? 'press link' : undefined);
    clean();
}
{
    const button = begin(), link = offer();
    let resume;
    link.read_async = (_mime, _cancel, cb) => { resume = () => cb(link, link.stream); };
    selection.emit(1, link);
    button.seal();
    const field = new ClickCopy(null, 7, () => true);
    assert.ok(field.release('field', 7));
    advance(301);
    assert.equal(field.take('field', 7).unchanged, true);
    resume();
    await flush();
    assert.equal(button.take('id', 7).text, 'https://example.org/中文');
    clean();
}
{
    const click = begin();
    const taken = click.untilTaken();
    advance(301);
    await taken;
    assert.equal(click.untilTaken(), null);
    assert.equal(click.take('id', 7).unchanged, true);
    assert.equal(click.take('id', 7).unchanged, undefined);
    clean();
}
{
    const click = begin(), link = offer();
    assert.equal(click.take('id', 7).pending, true);
    selection.emit(0, link); // PRIMARY is not CLIPBOARD.
    selection.emit(1, null);
    assert.equal(link.reads, 0);
    selection.emit(1, link);
    await flush();
    let done = false;
    const finished = click.untilTaken().then(() => { done = true; });
    await flush();
    assert.equal(done, false);
    assert.equal(click.take('unrelated', 7).text, undefined);
    assert.equal(click.take('id', 5).text, undefined);
    assert.equal(click.take('id', 7).text, 'https://example.org/中文');
    await finished;
    assert.ok(done);
    assert.equal(click.take('id', 7).text, undefined);
    assert.ok(link.stream.closed && link.reads === 1);
    clean();
}
for (const value of ['', 'a\0b', 'x'.repeat(8193), new Uint8Array([0xc0, 0xff]), 'x'.repeat(8192)]) {
    const click = begin();
    selection.emit(1, offer(value));
    await flush();
    assert.equal(click.take('id', 7).text, value.length === 8192 ? value : undefined);
    clean();
}
for (const reason of ['focus', 'timeout', 'local', 'superseded', 'inactive', 'shell', 'file', 'disconnect']) {
    let valid = true;
    const click = begin(() => valid), item = offer();
    if (reason === 'focus') display.emit();
    if (reason === 'timeout') advance(301);
    if (reason === 'local') valid = false;
    if (reason === 'shell') item.type = 'MetaSelectionSourceMemory';
    if (reason === 'file') item.get_mimetypes = () => ['text/uri-list'];
    selection.emit(1, item);
    if (reason === 'superseded') selection.emit(1, offer('replacement'));
    if (reason === 'inactive') item.active = false;
    if (reason === 'disconnect') click.destroy();
    await flush();
    assert.equal(click.take('id', 7).text, undefined, reason);
    if (['focus', 'timeout', 'local', 'shell', 'file'].includes(reason)) assert.equal(item.reads, 0);
    clean();
}
console.log('PASS: one-shot Wayland text offers, size, expiry, focus loss, replacement and cleanup');
