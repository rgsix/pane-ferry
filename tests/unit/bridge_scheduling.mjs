import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import vm from 'node:vm';
import {windowKind, preservesPopupFocus} from '../../apps/linux-agent/gnome-extension/windowPresentation.js';

const source = readFileSync(new URL('../../apps/linux-agent/gnome-extension/extension.js', import.meta.url), 'utf8')
    .replace(/^import .*;\n/gm, '').replace('export default class', 'class');
const timerSource = readFileSync(new URL('../../apps/linux-agent/gnome-extension/virtualOutput.js', import.meta.url), 'utf8')
    .replace(/^import .*;\n/gm, '').replace(/^export /gm, '');
const types = {NORMAL: 0, POPUP_MENU: 1, DESKTOP: 2, DOCK: 3};
let now = 1;
function fixture(native = false, VirtualOutput, ClickCopy) {
    const root = {get_client_type: () => native ? 1 : 2, get_pid: () => 123,
        get_id: () => 7, get_stable_sequence: () => 7, get_window_type: () => types.NORMAL,
        connect: () => 1, disconnect: () => {},
        get_monitor: () => 1,
        get_compositor_private: () => ({get_resource_scale: () => 1}),
        get_transient_for: () => null, is_override_redirect: () => false,
        get_frame_rect: () => ({x: 0, y: 0, width: 800, height: 600}),
        get_client_content_rect: () => ({x: 0, y: 0, width: 800, height: 600}),
        stage_to_protocol_rect: rect => rect,
        get_work_area_current_monitor: () => ({x: 0, y: 0, width: 1920, height: 1080})};
    const main = {sessionMode: {isLocked: false, currentMode: 'user'}, activateWindow(w) {
        activations.push(w); display.focus_window = w;
    }};
    const activations = [], windows = [root];
    const stage = {get_actor_at_pos: () => ({meta_window: root}), get_key_focus: () => null};
    const display = {focus_window: null, sort_windows_by_stacking: value => value};
    let nextTimer = 0;
    const timers = new Map();
    const GLib = {get_monotonic_time: () => ++now, uuid_string_random: () => 'token-' + ++now,
        Variant: class { constructor(_signature, value) { this.value = value; } },
        PRIORITY_DEFAULT: 0, SOURCE_REMOVE: false, SOURCE_CONTINUE: true,
        timeout_add(_priority, ms, callback) {
            timers.set(++nextTimer, {ms, callback});
            return nextTimer;
        },
        source_remove(id) { assert.ok(timers.delete(id), 'removed an inactive timer'); },
    };
    const BridgeTimers = vm.runInNewContext(timerSource + '\nBridgeTimers;', {GLib});
    const reads = [];
    const St = {ClipboardType: {CLIPBOARD: 0}, Clipboard: {get_default: () => ({
        get_text: (_type, callback) => reads.push(callback),
    })}};
    const Gio = {
        DBusExportedObject: {wrapJSObject: () => ({export() {}, unexport() {}})},
        DBus: {session: {signal_subscribe: () => 1, signal_unsubscribe() {}}},
        bus_own_name_on_connection: () => 1, bus_unown_name() {},
        BusNameOwnerFlags: {NONE: 0}, DBusSignalFlags: {NONE: 0},
    };
    const ShellBridge = vm.runInNewContext(source + '\nPaneFerry;', {
        Extension: class {}, Gio, GLib, BridgeTimers, St, LocalPointer: class {destroy() {}}, TextInput: class {destroy() {}},
        Meta: {WindowClientType: {WAYLAND: 1, X11: 2}, WindowType: types},
        Shell: {WindowTracker: {get_default: () => ({get_window_app: () => null})}},
        Clutter: {PickMode: {REACTIVE: 1}}, TextEncoder,
        Main: main, global: {get_window_actors: () => windows.map(meta_window => ({meta_window})), display, stage},
        windowKind, preservesPopupFocus, VirtualOutput, ClickCopy, applicationOutputSize: [4352, 2432], console,
    });
    const bridge = new ShellBridge();
    bridge.localPointer = {localActive: () => false};
    bridge.describe = w => ({window_id: w.get_stable_sequence()});
    const lease = {owner: ':test', root, output: native ? {} : null, lastUse: 0};
    bridge.leases = new Map([['token', lease]]);
    function call(op, extra = {}, owner = ':test') {
        const replies = [];
        const promise = bridge.CallAsync([JSON.stringify({op, token: 'token', window_id: 7, ...extra})], {
            get_sender: () => owner, return_value: value => replies.push(JSON.parse(value.value[0])),
        });
        return {promise, replies};
    }
    return {bridge, lease, root, main, display, stage, activations, windows, call, timers, reads};
}
{
    const {bridge, root, display, call, activations} = fixture(true);
    delete bridge.describe; // Exercise the real inventory metadata.
    display.get_monitor_geometry = root.get_work_area_current_monitor;
    root.get_buffer_rect = root.get_frame_rect;
    root.get_wm_class = root.get_title = () => 'Preview';
    for (const [focus, minimized, expected] of [[null, false, false], [root, false, true], [root, true, false]]) {
        display.focus_window = focus;
        root.minimized = minimized;
        const request = call('list');
        await request.promise;
        assert.equal(request.replies[0].result[0].focused, expected);
    }
    assert.equal(activations.length, 0);
}
for (const native of [false, true]) {
    const f = fixture(native);
    f.bridge.ensureOutput = () => { throw new Error('ready lease must not await output setup'); };
    for (const [op, extra] of [['scope', {}], ['focus', {}], ['locate_x11', {x: 12, y: 34, width: 800, height: 600}]]) {
        const c = f.call(op, extra);
        assert.equal(c.replies.length, 1, `${op}: ready bridge yielded a shell turn`);
        assert.ok(c.replies[0].result);
        await c.promise;
    }
    assert.ok(f.lease.lastUse > 0, 'fast requests must keep the output active');
    assert.equal(f.activations.length, 1);
    let c = f.call('focus', {}, ':foreign');
    assert.equal(c.replies[0].error, 'window_unavailable'); await c.promise;
    f.main.sessionMode.isLocked = true;
    c = f.call('focus'); assert.equal(c.replies[0].error, 'desktop_locked'); await c.promise;
    f.main.sessionMode.isLocked = false; f.lease.cancelled = true;
    c = f.call('focus'); assert.equal(c.replies[0].error, 'window_unavailable'); await c.promise;
}
for (const state of ['opening', 'suspending']) for (const cancelled of [false, true]) {
    const f = fixture(true);
    let resolve;
    f.lease[state] = new Promise(done => { resolve = done; });
    const c = f.call('focus');
    assert.equal(c.replies.length, 0, 'opening output must stay asynchronous');
    if (cancelled) { f.lease.cancelled = true; f.bridge.leases.delete('token'); }
    resolve(); await c.promise;
    assert.equal(c.replies.length, 1);
    assert.equal(c.replies[0].error, cancelled ? 'window_unavailable' : undefined);
    assert.equal(f.activations.length, cancelled ? 0 : 1);
}
{
    const f = fixture(true); f.lease.output = null;
    let resolve, called = 0;
    f.bridge.ensureOutput = () => { called++; return new Promise(done => { resolve = done; }); };
    const c = f.call('scope');
    assert.equal(called, 1); assert.equal(c.replies.length, 0);
    resolve(); await c.promise; assert.ok(c.replies[0].result);
}
const f = fixture();
const popup = {...f.root, get_window_type: () => types.POPUP_MENU, get_transient_for: () => f.root};
f.windows.push(popup); f.display.focus_window = popup;
const c = f.call('focus'); await c.promise;
assert.ok(c.replies[0].result); assert.equal(f.activations.length, 0);
console.log('PASS: ready X11/Wayland bridge replies without a Promise turn; opening/cancelled output, ownership, desktop lock and popup rules retained');

for (const native of [false, true]) {
    let monitor = 1, opened = 0, restored = 0;
    const f = fixture(native, class {
        async open(scale, beforeMove) {
            assert.equal(scale, 1);
            beforeMove();
            monitor = 2; opened++;
        }
        async close() { monitor = 1; restored++; }
        contains() { return false; }
    });
    f.root.get_monitor = () => monitor;
    f.lease.output = null;
    f.lease.onDesktop = f.lease.preferDesktop = native;
    f.lease.scale = native ? 1 : 2;
    f.bridge.receiverScreen = {owner: ':receiver', window: {get_monitor: () => 1, disconnect() {}}, unmanaged: 1};
    await f.call('scope').promise;
    assert.equal(opened, 0, 'catalogue reads must not move a published app');
    f.bridge.localPointer.localActive = () => true;
    let request = f.call('focus'); await request.promise;
    assert.equal(request.replies[0].error, 'local_input_active');
    assert.equal(opened, 0);
    f.bridge.localPointer.localActive = () => false;
    request = f.call('focus'); await request.promise;
    assert.ok(request.replies[0].result);
    assert.equal(opened, 1);
    assert.equal(monitor, 2, 'the active app receives input off the physical receiver screen');
    assert.equal(f.display.focus_window, f.root);
    await f.call('focus').promise;
    assert.equal(opened, 1, 'reuse the output for subsequent input');
    await f.call('extension_display.end', {}, ':other').promise;
    assert.equal(restored, 0);
    await f.call('extension_display.end', {}, ':receiver').promise;
    assert.equal(restored, 1);
    assert.equal(monitor, 1);
    assert.equal(f.lease.scale, native ? 1 : 2);
    assert.equal(f.lease.onDesktop, native);
}
console.log('PASS: accepted display preserves concurrent XWayland and Wayland app focus and restores their outputs');

{
    let resume, moves = 0;
    const f = fixture(false, class {
        async open(_scale, beforeMove) {
            await new Promise(resolve => { resume = resolve; });
            beforeMove(); moves++;
        }
        async close() {}
    });
    f.lease.scale = 1;
    f.bridge.receiverScreen = {owner: ':receiver', window: {get_monitor: () => 1, disconnect() {}}};
    const first = f.call('focus'), concurrent = f.call('check_input');
    assert.equal(concurrent.replies.length, 0);
    await f.call('extension_display.end', {}, ':receiver').promise;
    resume();
    await Promise.all([first.promise, concurrent.promise]);
    assert.equal(first.replies[0].error, 'window_unavailable');
    assert.equal(concurrent.replies[0].error, 'window_unavailable');
    assert.equal(moves, 0);
    assert.equal(f.lease.receiverPlacement, null);
}

// Run the actual lease acquisition and access checks on mixed-protocol trees.
// X11 -> native dialog -> X11 child must belong to two disjoint capture scopes.
for (const nativeFirst of [false, true]) {
    const f = fixture();
    function child(id, native, parent) {
        const window = {...f.root, get_id: () => id, get_stable_sequence: () => id,
            get_client_type: () => native ? 1 : 2, get_transient_for: () => parent};
        f.windows.push(window); return window;
    }
    const menu = child(8, false, f.root);
    const dialog = child(9, true, f.root);
    const nestedX11 = child(10, false, dialog);
    const nestedNative = child(11, true, nestedX11);
    const unrelated = child(12, true, null);
    assert.deepEqual(Array.from(f.bridge.scope(f.root)), [f.root, menu]);
    assert.deepEqual(Array.from(f.bridge.scope(dialog)), [dialog, nestedX11, nestedNative]);
    f.bridge.leases.clear();
    f.bridge.ensureOutput = lease => { lease.output = {close() {}}; return null; };
    const tokens = new Map();
    for (const root of nativeFirst ? [dialog, f.root] : [f.root, dialog]) {
        const result = f.call('acquire', {id: String(root.get_id()), pid: 123});
        await result.promise;
        assert.ok(result.replies[0].result, JSON.stringify(result.replies));
        tokens.set(root, result.replies[0].result.token);
    }
    for (const root of [f.root, menu, dialog, nestedX11, nestedNative]) {
        const duplicate = f.call('acquire', {id: String(root.get_id()), pid: 123}, ':another');
        await duplicate.promise; assert.equal(duplicate.replies[0].error, 'session_controlled');
    }
    for (const [owner, target, allowed] of [[f.root, menu, true], [dialog, nestedX11, true],
        [f.root, dialog, false], [f.root, nestedX11, false], [dialog, f.root, false], [dialog, unrelated, false]]) {
        const access = f.call('focus', {token: tokens.get(owner), window_id: target.get_stable_sequence()});
        await access.promise;
        assert.equal(access.replies[0].error, allowed ? undefined : 'window_unavailable');
    }
    const foreign = f.call('scope', {token: tokens.get(dialog)}, ':another');
    await foreign.promise; assert.equal(foreign.replies[0].error, 'window_unavailable');
    const cycle = child(13, false, null); cycle.get_transient_for = () => cycle;
    assert.ok(!f.bridge.scope(f.root).includes(cycle));
}
console.log('PASS: mixed X11/Wayland leases follow capture capability in both acquisition orders; native subtrees, duplicate protection and input boundaries retained');

for (const scene of [false, true]) {
    const f = fixture(true);
    let guarded = true;
    let located = 0;
    f.bridge.localPointer = {localActive(discrete) { assert.equal(discrete, true); return guarded; }};
    if (scene) {
        f.lease.output = {connector: 'Meta-0', manager: {get_monitor_for_connector: () => 1}};
        f.lease.scene = {focus: () => f.activations.push(f.root), point: () => { located++; return {x: 20, y: 30}; }};
    }
    const pointer = {x: 20, y: 30, width: 800, height: 600, focus: true};
    let c = f.call('pointer_target', pointer);
    assert.deepEqual(c.replies, [{error: 'local_input_active'}]);
    await c.promise;
    assert.equal(f.activations.length, 0);
    assert.equal(located, 0);
    c = f.call('pointer_target', pointer, ':foreign');
    assert.equal(c.replies[0].error, 'window_unavailable');
    await c.promise;
    guarded = false;
    c = f.call('pointer_target', {...pointer, window_id: 1234});
    assert.equal(c.replies[0].error, 'window_unavailable');
    await c.promise;
    c = f.call('pointer_target', pointer);
    assert.deepEqual(c.replies, [{result: scene ? {x: 20, y: 30} : {window_id: 7}}]);
    await c.promise;
    assert.equal(f.activations.length, 1);
    assert.equal(located, Number(scene));
}
console.log('PASS: pointer priority and scoped geometry share a synchronous call; blocked clicks leave focus alone');

{
    const f = fixture(true);
    f.bridge.describe = () => ({width: 800, height: 600, max_width: 1600, max_height: 900});
    f.bridge.leases.clear();
    f.bridge.ensureOutput = () => { throw new Error('ordinary window should stay on its monitor'); };
    const acquired = f.call('acquire', {id: '7', pid: 123, scale: 1, in_place: true});
    assert.equal(acquired.replies[0].result.on_desktop, true);
    await acquired.promise;
    const token = acquired.replies[0].result.token;
    const point = {token, x: 8, y: 30, width: 800, height: 600};
    let localActive = false;
    f.bridge.localPointer = {localActive: () => localActive};
    const result = f.call('pointer_target', point);
    assert.deepEqual(result.replies, [{result: {point: {x: 8, y: 30}}}]);
    await result.promise;
    const foreign = {...f.root, get_stable_sequence: () => 8};
    f.stage.get_actor_at_pos = () => ({meta_window: foreign});
    assert.deepEqual(f.call('pointer_target', point).replies, [{result: {blocked: true}}]);
    localActive = true;
    assert.deepEqual(f.call('pointer_target', {...point, focus: true}).replies, [{error: 'local_input_active'}]);
    assert.equal(f.activations.length, 0);
}
console.log('PASS: ordinary Wayland stays on its monitor; covered coordinates and an active local pointer block injection');

{
    let active = false, armed = 0, cancelled = 0;
    class Click {
        constructor(id, window, valid) {
            armed++; this.id = id; this.windowId = window; this.valid = valid;
        }
        take(id, window) { return this.id === id && this.windowId === window && this.valid() ? {text: 'link'} : {}; }
        release(id, window) { this.id = id; return this.windowId === window && this.valid(); }
        seal() {}
        destroy() { cancelled++; }
    }
    const f = fixture(true, null, Click);
    f.lease.onDesktop = true;
    f.lease.output = null;
    f.display.focus_window = f.root;
    f.bridge.localPointer = {localActive: () => active};
    const point = {x: 8, y: 30, width: 800, height: 600, button: 1, focus: false, copy_request_id: 'click'};
    const take = (extra = {}, who) => f.call('take_click_copy', {copy_request_id: 'click', ...extra}, who).replies[0];
    assert.deepEqual(take(), {result: {}});
    assert.equal(f.call('pointer_target', point).replies[0].result.click_armed, true);
    assert.deepEqual(take({}, ':foreign'), {error: 'window_unavailable'});
    assert.deepEqual(take({window_id: 9}), {result: {}});
    assert.deepEqual(take({copy_request_id: 'wrong'}), {result: {}});
    assert.deepEqual(take(), {result: {text: 'link'}});
    f.stage.get_key_focus = () => ({});
    assert.deepEqual(take(), {result: {}});
    f.stage.get_key_focus = () => null;
    active = true;
    assert.deepEqual(take(), {result: {}});
    active = false;
    for (const id of ['button', 'field']) {
        f.call('pointer_target', {...point, click_press: true, focus: true, copy_request_id: null});
        const up = f.call('pointer_target', {...point, click_press: false, copy_request_id: id});
        assert.equal(up.replies[0].result.click_armed, true);
    }
    assert.deepEqual(take({copy_request_id: 'button'}), {result: {text: 'link'}});
    assert.deepEqual(take({copy_request_id: 'button'}), {result: {}});
    f.stage.get_actor_at_pos = () => ({meta_window: {}});
    assert.deepEqual(f.call('pointer_target', point).replies, [{result: {blocked: true}}]);
    assert.equal(armed, 3);
    f.bridge.release('token');
    assert.equal(cancelled, 1);
}
console.log('PASS: click-copy result requires the matching active native lease, focused window and idle local seat');

for (const action of ['focus', 'pointer_target', 'local', 'locked', 'closed']) {
    const f = fixture(true);
    const previous = {...f.root, get_stable_sequence: () => 8};
    f.display.focus_window = previous;
    let complete;
    const result = new Promise(resolve => { complete = resolve; });
    const source = {root: previous, owner: ':source', clickCopies: new Map([
        ['button', {windowId: 8, untilTaken: () => result, take() { complete(); return {text: 'link'}; }}],
    ])};
    f.bridge.leases.set('previous', source);
    f.lease.clickCopies = new Map([['own', {untilTaken: () => assert.fail('cannot wait for our own RPC')} ]]);
    const move = f.call(action === 'pointer_target' ? action : 'focus', {focus: true, button: 1});
    assert.equal(move.replies.length, 0);
    assert.equal(f.display.focus_window, previous);
    const take = f.call('take_click_copy', {token: 'previous', window_id: 8, copy_request_id: 'button'}, ':source');
    assert.deepEqual(take.replies, [{result: {text: 'link'}}]);
    if (action === 'local') f.bridge.localPointer.localActive = () => true;
    if (action === 'locked') f.main.sessionMode.isLocked = true;
    if (action === 'closed') f.bridge.leases.delete('token');
    await move.promise;
    if (['focus', 'pointer_target'].includes(action)) {
        assert.equal(f.display.focus_window, f.root);
    } else {
        assert.ok(move.replies[0].error);
        assert.equal(f.display.focus_window, previous);
    }
}
console.log('PASS: a second app waits for the click result before taking focus and rechecks local priority');

{
    const f = fixture(true);
    Object.assign(f.lease, {preferDesktop: true, onDesktop: true, output: null, scale: 1});
    f.display.focus_window = f.root;
    f.bridge.localPointer.localActive = () => true;
    let width = 800, maxWidth = 1548, openings = 0;
    f.bridge.describe = () => ({window_id: 7, width, height: 760, buffer_width: width + 52,
        buffer_height: 812, max_width: maxWidth, max_height: 848, scale: 1});
    f.bridge.ensureOutput = async (lease, beforeMove) => {
        openings++;
        await Promise.resolve();
        beforeMove();
        lease.output = {close: async () => { maxWidth = 1548; }};
        maxWidth = 4300;
    };
    assert.equal(f.call('scope').replies[0].result[0].width, 800);
    width = 1600;
    assert.equal(f.call('scope', {capture_lookup: true}).replies[0].result[0].max_width, 1548);
    assert.deepEqual(f.call('scope').replies, [{error: 'local_input_active'}]);
    assert.equal(openings, 0);

    // Local focus can change during asynchronous output setup.
    const otherWindow = {...f.root};
    f.display.focus_window = otherWindow;
    const interrupted = f.call('scope');
    f.display.focus_window = f.root;
    await interrupted.promise;
    assert.deepEqual(interrupted.replies, [{error: 'local_input_active'}]);
    assert.equal(f.lease.onDesktop, true);

    f.display.focus_window = otherWindow;
    const promoted = f.call('scope');
    assert.equal(promoted.replies.length, 0);
    await promoted.promise;
    assert.equal(f.lease.onDesktop, false);
    assert.equal(promoted.replies[0].result[0].max_width, 4300);
    assert.equal(f.call('scope').replies[0].result[0].width, 1600);
    assert.equal(openings, 2);
    assert.equal(f.display.focus_window, otherWindow);
    assert.deepEqual(f.activations, []);

    f.bridge.suspendOutput(f.lease);
    await f.lease.suspending;
    width = 720;
    f.display.focus_window = f.root;
    assert.equal(f.call('scope').replies[0].result[0].width, 720);
    width = 1600;
    assert.deepEqual(f.call('scope').replies, [{error: 'local_input_active'}]);
    assert.equal(openings, 2, 'a restored source must be checked before another placement');
}
console.log('PASS: a reused Wayland lease recovers an oversized original without taking local focus');

for (const conclusion of ['place', 'shrink', 'release']) {
    let finish, opens = 0, moves = 0, closes = 0, width = 1600;
    class Output {
        prepare() { opens++; return new Promise(resolve => { finish = resolve; }); }
        async place() { moves++; }
        async close() { closes++; }
    }
    const f = fixture(true, Output);
    f.bridge.leases.clear();
    f.bridge.describe = () => ({window_id: 7, width, height: 760, buffer_width: width + 52,
        buffer_height: 812, max_width: moves ? 4300 : 1548, max_height: 848, scale: 1});
    async function call(op, extra) {
        const c = f.call(op, extra);
        await c.promise;
        return c.replies[0];
    }
    const acquired = await call('acquire', {id: '7', pid: 123, in_place: true, defer_capture: true, scale: 1});
    assert.equal(acquired.result.on_desktop, true);
    const token = {token: acquired.result.token};
    assert.equal(opens, 0);
    assert.deepEqual(await call('scope', token), {error: 'capture_pending'});
    assert.deepEqual(await call('scope', token), {error: 'capture_pending'});
    assert.equal(opens, 1);
    if (conclusion === 'release') {
        await call('release', token); finish(); await Promise.resolve();
        assert.equal(closes, 1); assert.equal(moves, 0); continue;
    }
    finish(); await Promise.resolve();
    assert.equal(moves, 0, 'allocation alone must never move a window');
    assert.ok((await call('scope', {...token, capture_lookup: true})).result);
    f.display.focus_window = f.root;
    f.bridge.localPointer.localActive = () => true;
    assert.deepEqual(await call('scope', token), {error: 'local_input_active'});
    assert.equal(moves, 0);
    if (conclusion === 'shrink') width = 720;
    f.bridge.localPointer.localActive = () => false;
    assert.ok((await call('scope', token)).result);
    assert.equal(moves, conclusion === 'place' ? 1 : 0);
    await call('release', token);
    assert.equal(closes, 1);
}
console.log('PASS: pending output polls retain ownership, require a live caller to move, and discard unused outputs');

for (const native of [true, false]) {
    const f = fixture(native);
    f.lease.onDesktop = native;
    f.display.focus_window = {...f.root, get_stable_sequence: () => 99};
    let localActive = true;
    f.bridge.localPointer.localActive = discrete => discrete && localActive;
    f.bridge.setClipboardText = () => assert.fail('a blocked paste must leave the clipboard alone');
    f.bridge.textInput = {commit: () => assert.fail('blocked text must not reach the input method')};
    const point = {x: 12, y: 34, width: 800, height: 600};
    for (const [op, extra] of [['focus', {}], ['commit_text', {text: '远端输入'}], ['set_text', {text: '粘贴'}],
        ['check_input', {}], [native ? 'pointer_target' : 'locate_x11', {...point, button: 1}]]) {
        const c = f.call(op, extra);
        assert.deepEqual(c.replies, [{error: 'local_input_active'}]);
        await c.promise;
    }
    assert.equal(f.display.focus_window.get_stable_sequence(), 99);
    assert.deepEqual(f.activations, []);
    assert.ok(f.call('scope').replies[0].result);
    // Motion uses the short priority interval. An action requires more idle time.
    assert.deepEqual(f.call(native ? 'pointer_target' : 'locate_x11', point).replies,
        [{result: native ? {point: {x: 12, y: 34}} : {x: 12, y: 34}}]);
    localActive = false;
    assert.deepEqual(f.call('focus').replies, [{result: {}}]);
    assert.equal(f.display.focus_window, f.root);
}

{
    const f = fixture(true);
    let localActive = false;
    f.bridge.localPointer.localActive = () => localActive;
    f.bridge.textInput = {async commit(_window, _text, valid) {
        await Promise.resolve();
        valid();
        assert.fail('text must recheck local input after waiting for the stage');
    }};
    const c = f.call('commit_text', {text: '远端输入'});
    localActive = true;
    await c.promise;
    assert.deepEqual(c.replies, [{error: 'local_input_active'}]);
}

{
    const f = fixture(true);
    let localActive = false;
    let ready;
    f.bridge.localPointer.localActive = () => localActive;
    f.lease.opening = new Promise(resolve => { ready = resolve; });
    const c = f.call('focus');
    assert.deepEqual(c.replies, []);
    localActive = true;
    ready();
    await c.promise;
    assert.deepEqual(c.replies, [{error: 'local_input_active'}]);
    assert.deepEqual(f.activations, []);
}
console.log('PASS: local input protects focus, clicks and clipboard in both app paths; priority is checked again after async setup');

{
    const f = fixture();
    f.bridge.enable();
    assert.equal(f.timers.size, 0, 'enable must not start idle polling');
    const first = f.call('acquire', {id:'7', pid:123}).replies[0].result.token;
    const idle = f.bridge.idleTimer;
    assert.equal(f.timers.get(idle).ms, 500);
    const second = f.call('acquire_desktop').replies[0].result.token;
    assert.equal(f.timers.size, 1);
    assert.equal(f.timers.get(idle).callback(), true);
    f.bridge.release(first);
    assert.equal(f.bridge.idleTimer, idle);
    f.bridge.release(second);
    assert.equal(f.timers.size, 0);
    assert.equal(f.bridge.idleTimer, 0);
    const next = f.call('acquire_desktop').replies[0].result.token;
    assert.notEqual(f.bridge.idleTimer, idle);
    const retiring = f.bridge.timers.delay(25);
    f.bridge.release(next);
    assert.equal(f.timers.size, 1, 'detached output still owns its removal wait');
    const previous = f.bridge.timers;
    f.bridge.disable();
    assert.equal(f.timers.size, 0);
    await retiring;
    f.bridge.enable();
    await previous.delay(25);
    assert.equal(f.timers.size, 0, 'a late D-Bus reply must not schedule an old timer after re-enable');
    f.call('acquire_desktop');
    assert.equal(f.timers.size, 1);
    f.bridge.disable();
    assert.equal(f.timers.size, 0);
    assert.equal(f.bridge.leases.size, 0);
}
console.log('PASS: idle timer follows first and last lease, disable cancels detached waits across re-enable');

{
    const f = fixture();
    f.bridge.enable();
    const read = f.bridge.readClipboardText();
    f.reads.shift()(null, 'ok');
    assert.equal((await read).text, 'ok');
    assert.equal(f.timers.size, 0);
    const pending = assert.rejects(f.bridge.readClipboardText(), /clipboard_copy_failed/);
    assert.equal(f.timers.size, 1);
    f.bridge.disable();
    await pending;
    assert.equal(f.timers.size, 0);
    f.reads.shift()(null, 'late');
    assert.equal(f.timers.size, 0);
}
console.log('PASS: clipboard read timeout is removed on reply and rejected once on disable');

{
    const f = fixture(true);
    f.lease.output = null;
    f.bridge.ensureOutput = () => { throw new Error('adaptive placement must stay on desktop'); };
    f.bridge.describe = () => ({max_width: 1920, max_height: 1080});
    let fullscreen = true, moves = 0;
    f.root.is_fullscreen = () => fullscreen;
    f.root.unmaximize = () => assert.equal(fullscreen, false);
    f.root.move_resize_frame = (user, x, y, width, height) => {
        assert.equal(user, true);
        moves++;
        f.root.get_frame_rect = () => ({x, y, width, height});
    };
    const identity = {id: '7', pid: 123}, resize = {...identity, width: 800, height: 1600};
    const query = f.call('adaptive_geometry', identity);
    assert.equal(query.replies[0].result.fullscreen, true);
    assert.equal(f.call('adaptive_place', resize).replies[0].error, 'unsupported_fullscreen');
    fullscreen = false;
    assert.equal(f.call('adaptive_place', {...resize, pid: 456}).replies[0].error, 'window_unavailable');
    assert.equal(f.call('adaptive_place', {...resize, id: '8'}).replies[0].error, 'window_unavailable');
    assert.equal(f.call('adaptive_place', resize, ':other').replies[0].error, 'window_unavailable');
    f.bridge.localPointer.localActive = () => true;
    assert.equal(f.call('adaptive_place', resize).replies[0].error, 'local_input_active');
    assert.equal(moves, 0);
    f.bridge.localPointer.localActive = () => false;
    assert.equal(f.call('adaptive_place', resize).replies[0].result.height, 1080);
    const restore = {...identity, x: -800, y: 20, width: 720, height: 640, restore: true};
    const actual = f.call('adaptive_place', restore).replies[0].result;
    assert.deepEqual(actual, {x: -800, y: 20, width: 720, height: 640, fullscreen: false});
    assert.equal(moves, 2);
    assert.equal(f.activations.length, 0);
    console.log('PASS: scoped in-place adaptive geometry, fullscreen and local input precedence');
}
