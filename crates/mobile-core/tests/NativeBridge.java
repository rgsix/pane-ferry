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
    private final CountDownLatch stopped = new CountDownLatch(2);

    public void onEvent(String event) {
        if (event.contains("\"state\":\"stopped\"")) stopped.countDown();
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
        if (!b.frames.await(10, TimeUnit.SECONDS)) throw new AssertionError("frame callbacks");
        b.nativeClose(b.session);
        try {
            b.nativeCommand(b.session, focus);
            throw new AssertionError("stale handle");
        } catch (IllegalStateException e) {
            if (!"invalid_handle".equals(e.getMessage())) throw e;
        }
        long display = b.nativeOpenDisplay(client, args[2], "display-1", b);
        try {
            b.nativeCommand(display, focus);
            throw new AssertionError("display input");
        } catch (IllegalStateException e) {
            if (!"read_only".equals(e.getMessage())) throw e;
        }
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
