import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import vm from 'node:vm';

const source = readFileSync(new URL('../../apps/linux-agent/gnome-extension/textInput.js', import.meta.url), 'utf8')
    .replace(/^import .*;$/gm, '').replace('export class', 'class');
const target = {};
let focusChanged;
const display = {
    focus_window: target,
    connect(name, fn) { assert.equal(name, 'notify::focus-window'); focusChanged = fn; return 3; },
    disconnect(id) { assert.equal(id, 3); focusChanged = null; },
};
let afterFrame, timeout, stall = false, shellFocus = false;
const stage = {
    connect(name, fn) { assert.equal(name, 'after-update'); afterFrame = fn; return 1; },
    disconnect() { afterFrame = null; },
    schedule_update() { queueMicrotask(stall ? timeout : afterFrame); },
    get_key_focus() { return shellFocus; },
};
const GLib = {
    timeout_add(_priority, _ms, fn) { timeout = fn; return 2; },
    source_remove() { timeout = null; },
    idle_add(_priority, fn) { queueMicrotask(fn); },
};
const sent = [];
const inputMethod = {currentFocus: {}, commit(text) { sent.push(text); }};
const TextInput = vm.runInNewContext(source + '\nTextInput;', {global: {display, stage}, GLib, Main: {inputMethod}});
const input = new TextInput();
const commit = (allow = true, valid = () => true) => input.commit(target, '中a', valid, allow);
assert.equal(await commit(), 'text-input');
inputMethod.commit = () => { throw new Error('uncertain_delivery'); };
await assert.rejects(commit(), /uncertain_delivery/);
inputMethod.currentFocus = null;
await assert.rejects(commit(false), /wayland_text_unavailable/);
assert.equal(await commit(), 'keyboard');
const serial = input.focusSerial;
const returning = commit();
display.focus_window = {};
focusChanged();
display.focus_window = target;
focusChanged();
assert.throws(() => input.focused(target, () => true, serial), /window_unavailable/);
await assert.rejects(returning, /window_unavailable/);
await assert.rejects(commit(true, () => false), /window_unavailable/);
const pending = commit();
display.focus_window = {};
await assert.rejects(pending, /window_unavailable/);
display.focus_window = target;
shellFocus = true;
await assert.rejects(commit(), /window_unavailable/);
shellFocus = false;
stall = true;
await assert.rejects(commit(), /wayland_text_unavailable/);
stall = false;
input.destroy();
assert.equal(focusChanged, null);
await assert.rejects(commit(), /window_unavailable/);
assert.deepEqual(sent, ['中a']);
console.log('PASS: Wayland text delivery uses one verified path and never replays uncertain commits');
