package io.lanremoteapp.android.nativebridge;

import java.io.BufferedReader;
import java.io.InputStreamReader;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.LinkedBlockingQueue;

// Run only via the host-jni loopback test. The invitation is read from an
// anonymous pipe, never from the process arguments or the environment.
public final class NativeBridge {
    native long nativeCreate(String directory, String name);
    native String nativeClient(long client, String request);
    native long nativeOpenWindow(long client, String request, NativeBridge callbacks);
    native long nativeOpenDisplay(long client, String peer, String offer, NativeBridge callbacks);
    native long nativeOpenAudio(long client, String peer, AudioSink callbacks);
    native String nativeCommand(long session, String request);
    native void nativeClose(long handle);

    static final class AudioSink {
        final int frameSamples;
        AudioSink(int frameSamples) { this.frameSamples = frameSamples; }
        final CountDownLatch pcm = new CountDownLatch(1);
        final CountDownLatch continuous = new CountDownLatch(2);
        final LinkedBlockingQueue<String> modes = new LinkedBlockingQueue<>();

        void expect(String state, String mode, boolean supported, String reason) throws Exception {
            String event = modes.poll(5, TimeUnit.SECONDS);
            if (event == null || !event.contains("\"state\":\"" + state + "\"")
                    || !event.contains("\"mode\":\"" + mode + "\"")
                    || !event.contains("\"takeover_supported\":" + supported)
                    || !event.contains("\"reason\":" + (reason == null ? "null" : "\"" + reason + "\"")))
                throw new AssertionError("unexpected audio mode " + event);
            if (state.equals("connected") || state.equals("reconnected")) {
                int samples = state.equals("reconnected") ? 480 : frameSamples;
                if (!event.contains("\"backend\":\"callback\"") || !event.contains("\"frame_samples\":" + samples))
                    throw new AssertionError("missing output diagnostics");
            }
        }
        final CountDownLatch recovered = new CountDownLatch(1);
        final CountDownLatch closed = new CountDownLatch(1);
        boolean connected, interrupted;

        public void onEvent(String event) {
            if (!event.contains("\"type\":\"mobile.audio\"")) return;
            if (event.contains("\"mode\":")) modes.add(event);
            if (event.contains("\"state\":\"connected\"")) connected = true;
            if (event.contains("\"state\":\"reconnecting\"")) interrupted = true;
            if (interrupted && event.contains("\"state\":\"reconnected\"")) recovered.countDown();
            if (event.contains("\"state\":\"stopped\"")) closed.countDown();
        }

        public void onAudioFrame(byte[] samples) {
            if (!connected || samples.length != frameSamples * 4) return;
            for (int i = 0; i < samples.length; i += 2) {
                short value = (short)((samples[i] & 255) | (samples[i + 1] << 8));
                if (Math.abs(value) > 1024) {
                    pcm.countDown();
                    continuous.countDown();
                    return;
                }
            }
        }
    }

    private volatile long session;
    private final CountDownLatch frames = new CountDownLatch(64);
    private final CountDownLatch stopped = new CountDownLatch(3);
    private final CountDownLatch takeover = new CountDownLatch(1);
    private final CountDownLatch adaptive = new CountDownLatch(1);
    private final CountDownLatch paused = new CountDownLatch(1);
    private final CountDownLatch retina = new CountDownLatch(1);
    private final CountDownLatch revoked = new CountDownLatch(1);
    private final CountDownLatch isolated = new CountDownLatch(1);
    private final CountDownLatch reclaimed = new CountDownLatch(1);

    public void onEvent(String event) {
        if (event.contains("\"state\":\"stopped\"")) stopped.countDown();
        if (event.contains("\"type\":\"mobile.state\"") && event.contains("\"audio_takeover\":true"))
            takeover.countDown();
        if (event.contains("\"state\":\"connected\"") && event.contains("\"concurrent_window\":true")
                && event.contains("\"launch_mode\":\"isolated\"")) isolated.countDown();
        if (event.contains("\"state\":\"stopped\"") && event.contains("\"code\":\"session_exited\""))
            reclaimed.countDown();
        if (event.contains("\"state\":\"connected\"") && event.contains("\"adaptive_window\":true"))
            adaptive.countDown();
        if (event.contains("\"type\":\"window.adaptive.state\"") && event.contains("\"state\":\"paused_local\"")
                && event.contains("\"window_id\":1")) paused.countDown();
        if (event.contains("\"mode\":\"extension\"") && event.contains("\"input_enabled\":true")
                && event.contains("\"scale\":2") && event.contains("\"width\":2400")
                && event.contains("\"logical_width\":1200") && event.contains("\"logical_height\":720"))
            retina.countDown();
        if (event.contains("\"type\":\"display.extension.input\"") && event.contains("\"allow_input\":false"))
            revoked.countDown();
    }

    private void expectRejected(long handle, String command, String code) {
        try {
            nativeCommand(handle, command);
            throw new AssertionError("unexpected command");
        } catch (IllegalStateException e) {
            if (!code.equals(e.getMessage())) throw e;
        }
    }

    public void onVideoFrame(String meta, byte[] bytes) {
        if (bytes.length != 51 || bytes[3] != 1 || bytes[4] != 0x67 || meta.contains("\"data\"")) return;
        long id = 65 - frames.getCount();
        nativeCommand(session, "{\"op\":\"ack_frame\",\"frame_id\":" + id + "}");
        frames.countDown();
    }

    public static void main(String[] args) throws Exception {
        System.load(args[0]);
        NativeBridge b = new NativeBridge();
        long client = b.nativeCreate(args[1], "JVM 测试");
        try {
            b.nativeCreate(args[1], "second client");
            throw new AssertionError("duplicate client");
        } catch (IllegalStateException e) {
            if (!"service_locked".equals(e.getMessage())) throw e;
        }
        BufferedReader input = new BufferedReader(new InputStreamReader(System.in));
        String pair = input.readLine();
        if (pair.contains("\"address\"") || !b.nativeClient(client, pair).contains(args[2]))
            throw new AssertionError("pair without address");
        if (!b.nativeClient(client, input.readLine()).contains(args[3])) throw new AssertionError("legacy pair");
        String catalog = "{\"op\":\"list_remote_overview\",\"peer_id\":\"" + args[2] + "\"}";
        if (!b.nativeClient(client, catalog).contains("\"concurrent_window\":true"))
            throw new AssertionError("concurrent window catalog");
        String poll = catalog.replace("list_remote_overview", "display_extension_status");
        String invite = b.nativeClient(client, poll);
        if (!invite.contains("\"offer\":\"display-1\"") || invite.contains("\"apps\"")
                || !b.nativeClient(client, poll.replace(args[2], args[3])).equals("{\"extension\":null}"))
            throw new AssertionError("display status without catalog");
        String audioCatalog = catalog.replace("list_remote_overview", "list_remote");
        String modern = b.nativeClient(client, audioCatalog);
        String old = b.nativeClient(client, audioCatalog.replace(args[2], args[3]));
        if (!modern.contains("\"system_audio\":true") || !modern.contains("\"audio_takeover\":true")
                || !old.contains("\"system_audio\":true") || !old.contains("\"audio_takeover\":false"))
            throw new AssertionError("audio capability");
        String take = "{\"op\":\"set_audio_mode\",\"mode\":\"takeover\"}";
        String listen = take.replace("takeover", "listen");
        AudioSink oldSound = new AudioSink(480);
        long oldAudio = b.nativeOpenAudio(client, args[3], oldSound);
        oldSound.expect("connected", "listen", false, null);
        if (!oldSound.pcm.await(5, TimeUnit.SECONDS)) throw new AssertionError("legacy PCM");
        b.nativeCommand(oldAudio, take);
        oldSound.expect("mode_changed", "listen", false, "unsupported");
        b.nativeClose(oldAudio);

        AudioSink sound = new AudioSink(240);
        String options = "{\"peer_id\":\"" + args[2] + "\",\"mode\":\"takeover\"}";
        long audio = b.nativeOpenAudio(client, options, sound);
        sound.expect("connected", "takeover", true, null);
        if (!sound.pcm.await(5, TimeUnit.SECONDS)) throw new AssertionError("PCM callback");
        b.expectRejected(audio, take.replace("takeover", "unknown"), "invalid_request");
        String pause = "{\"op\":\"set_audio_paused\",\"paused\":true}";
        b.expectRejected(audio, pause.replace("true", "1"), "invalid_request");
        if (!"{}".equals(b.nativeCommand(audio, pause))) throw new AssertionError("pause command");
        if (!"{}".equals(b.nativeCommand(audio, listen))) throw new AssertionError("listen command");
        sound.expect("mode_changed", "listen", true, null);
        if (sound.continuous.await(30, TimeUnit.MILLISECONDS)) throw new AssertionError("PCM during pause");
        b.nativeCommand(audio, pause.replace("true", "false"));
        b.nativeCommand(audio, take);
        sound.expect("mode_changed", "takeover", true, null);
        if (!sound.continuous.await(5, TimeUnit.SECONDS)) throw new AssertionError("PCM after switch");
        sound.expect("mode_changed", "listen", true, "local_override");
        b.nativeCommand(audio, take);
        sound.expect("mode_changed", "listen", true, "busy");
        b.nativeCommand(audio, take);
        sound.expect("mode_changed", "takeover", true, null);
        sound.expect("mode_changed", "listen", true, "reclaimed");
        String open = "{\"peer_id\":\"" + args[2]
            + "\",\"target\":{\"type\":\"resume_session\",\"session_id\":\"existing\"}}";
        b.session = b.nativeOpenWindow(client, open, b);
        String focus = "{\"op\":\"focus_window\",\"window_id\":1}";
        b.expectRejected(audio, focus, "invalid_handle");
        if (!sound.recovered.await(5, TimeUnit.SECONDS)) throw new AssertionError("audio recovery");
        sound.expect("reconnected", "listen", true, null);
        if (!b.takeover.await(5, TimeUnit.SECONDS)) throw new AssertionError("mobile.state takeover");
        b.expectRejected(b.session, take, "invalid_handle");
        b.expectRejected(b.session, pause, "invalid_handle");
        b.nativeClose(audio);
        b.nativeClose(audio);
        if (sound.closed.getCount() != 0) throw new AssertionError("audio still running");
        b.nativeCommand(b.session, focus);
        if (!b.adaptive.await(5, TimeUnit.SECONDS)) throw new AssertionError("adaptive negotiation");
        if (!b.isolated.await(5, TimeUnit.SECONDS)) throw new AssertionError("snapshot mode");
        String resize = "{\"op\":\"resize\",\"window_id\":1,\"width\":900,\"height\":1440,\"adaptive\":true,\"force\":true}";
        b.expectRejected(b.session, resize.replace("true", "1"), "invalid_request");
        b.expectRejected(b.session, "{\"op\":\"restore_window\",\"window_id\":null}", "invalid_request");
        b.nativeCommand(b.session, resize);
        if (!b.paused.await(5, TimeUnit.SECONDS)) throw new AssertionError("adaptive pause");
        b.nativeCommand(b.session, "{\"op\":\"restore_window\",\"window_id\":1}");
        b.nativeCommand(b.session, "{\"op\":\"restore_window\"}");
        if (!b.frames.await(10, TimeUnit.SECONDS)) throw new AssertionError("frame callbacks");
        b.nativeClose(b.session);
        try {
            b.nativeCommand(b.session, focus);
            throw new AssertionError("stale handle");
        } catch (IllegalStateException e) {
            if (!"invalid_handle".equals(e.getMessage())) throw e;
        }
        try {
            b.nativeOpenDisplay(client, args[2], "{\"offer\":\"display-1\",\"scale\":2.0}", b);
            throw new AssertionError("floating point scale");
        } catch (IllegalStateException e) {
            if (!"invalid_request".equals(e.getMessage())) throw e;
        }
        String pointer = "{\"op\":\"send_pointer\",\"window_id\":1,\"x\":2000,\"y\":800,\"button\":1,\"pressed\":true}";
        long display = b.nativeOpenDisplay(client, args[2], "display-1", b);
        b.expectRejected(display, focus, "read_only");
        b.expectRejected(display, resize, "read_only");
        b.expectRejected(display, "{\"op\":\"restore_window\"}", "read_only");
        b.expectRejected(display, pointer, "read_only");
        b.nativeClose(display);

        display = b.nativeOpenDisplay(client, args[2],
            "{\"offer\":\"display-1\",\"width\":2560,\"height\":1600,\"scale\":2}", b);
        if (!b.retina.await(5, TimeUnit.SECONDS)) throw new AssertionError("display snapshot");
        for (String command : new String[] {
            focus,
            "{\"op\":\"send_key\",\"window_id\":1,\"keysym\":65,\"logical_key\":\"A\",\"pressed\":true}",
            "{\"op\":\"commit_text\",\"window_id\":1,\"text\":\"test\"}",
            "{\"op\":\"copy_clipboard\",\"window_id\":1}",
            "{\"op\":\"paste_clipboard\",\"window_id\":1,\"text\":\"test\"}",
            "{\"op\":\"configure_window\",\"window_id\":1,\"width\":900,\"height\":600}"
        }) b.expectRejected(display, command, "read_only");
        b.expectRejected(display, pointer.replace("\"window_id\":1", "\"window_id\":2"), "invalid_pointer");
        b.nativeCommand(display, pointer);
        if (!b.revoked.await(5, TimeUnit.SECONDS)) throw new AssertionError("display revoke");
        b.expectRejected(display, pointer, "read_only");
        b.nativeClose(display);
        if (!b.stopped.await(5, TimeUnit.SECONDS)) throw new AssertionError("stopped callbacks");

        NativeBridge window = new NativeBridge();
        String attach = "{\"peer_id\":\"" + args[2]
            + "\",\"target\":{\"type\":\"attach_window\",\"id\":\"window-42-100-1\",\"isolated\":true}}";
        String activate = "{\"op\":\"focus\",\"window_id\":1,\"activate\":true}";
        long handle = b.nativeOpenWindow(client, attach, window);
        if (!window.isolated.await(5, TimeUnit.SECONDS)) throw new AssertionError("started mode");
        b.expectRejected(handle, activate.replace("true", "1"), "invalid_request");
        b.nativeCommand(handle, activate);
        if (!window.reclaimed.await(5, TimeUnit.SECONDS)) throw new AssertionError("host reclaim");
        b.expectRejected(handle, activate, "session_inactive");
        b.nativeClose(handle);
        String legacy = attach.replace(args[2], args[3]);
        try {
            b.nativeOpenWindow(client, legacy, window);
            throw new AssertionError("unsupported isolation");
        } catch (IllegalStateException e) {
            if (!"unsupported_capability".equals(e.getMessage())) throw e;
        }
        handle = b.nativeOpenWindow(client, legacy.replace(",\"isolated\":true", ""), new NativeBridge());
        b.nativeCommand(handle, activate);
        b.nativeClose(handle);
        String nearby = b.nativeClient(client, "{\"op\":\"discover_lan\"}");
        if (!nearby.startsWith("{\"devices\":[") || !nearby.endsWith("]}"))
            throw new AssertionError("discover_lan");
        try {
            b.nativeClient(client, "{\"op\":\"discover_lan\",\"address\":\"127.0.0.1\"}");
            throw new AssertionError("unexpected discovery fields");
        } catch (IllegalStateException e) {
            if (!"invalid_request".equals(e.getMessage())) throw e;
        }
        b.nativeClose(client);
    }
}
