package io.lanremoteapp.android.nativebridge;

import java.io.BufferedReader;
import java.io.InputStreamReader;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;

// Run only via the host-jni loopback test. The invitation is read from an
// anonymous pipe, never from the process arguments or the environment.
public final class NativeBridge {
    native long nativeCreate(String directory, String name);
    native String nativeClient(long client, String request);
    native long nativeOpenWindow(long client, String request, NativeBridge callbacks);
    native long nativeOpenDisplay(long client, String peer, String offer, NativeBridge callbacks);
    native String nativeCommand(long session, String request);
    native void nativeClose(long handle);

    private volatile long session;
    private final CountDownLatch frames = new CountDownLatch(64);
    private final CountDownLatch stopped = new CountDownLatch(3);
    private final CountDownLatch adaptive = new CountDownLatch(1);
    private final CountDownLatch paused = new CountDownLatch(1);
    private final CountDownLatch retina = new CountDownLatch(1);
    private final CountDownLatch revoked = new CountDownLatch(1);

    public void onEvent(String event) {
        if (event.contains("\"state\":\"stopped\"")) stopped.countDown();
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

    private void expectRejected(long display, String command, String code) {
        try {
            nativeCommand(display, command);
            throw new AssertionError("unexpected display command");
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
        String pair = new BufferedReader(new InputStreamReader(System.in)).readLine();
        if (pair.contains("\"address\"") || !b.nativeClient(client, pair).contains(args[2]))
            throw new AssertionError("pair without address");
        String open = "{\"peer_id\":\"" + args[2]
            + "\",\"target\":{\"type\":\"resume_session\",\"session_id\":\"existing\"}}";
        b.session = b.nativeOpenWindow(client, open, b);
        String focus = "{\"op\":\"focus_window\",\"window_id\":1}";
        b.nativeCommand(b.session, focus);
        if (!b.adaptive.await(5, TimeUnit.SECONDS)) throw new AssertionError("adaptive negotiation");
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
