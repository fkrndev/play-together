package dev.playtogether;

/** JNI surface implemented by libptandroid (crates/android). */
public final class PtNative {
    static {
        System.loadLibrary("pt_android");
    }

    /**
     * QUIC session to `host:port` (or a share code); `pin` pairs when asked,
     * `name` is the player name shown in the host's roster. Handle, 0 = failure.
     */
    public static native long nativeConnect(
            String identityDir, String hostAddr, String pin, String name);

    /** Next reassembled Annex-B AU, or null on timeout/close. */
    public static native byte[] nativeNextAu(long h, int timeoutMs);

    /** Next Opus packet, or null on timeout/close. */
    public static native byte[] nativeNextAudio(long h, int timeoutMs);

    /** Counters + session info as a short string (logcat debug only). */
    public static native String nativeStats(long h);

    /** User-facing perf: "<fps> <rtt_ms>" — the only numbers shown on screen. */
    public static native String nativePerf(long h);

    /** Stream codec: 0=h264, 1=hevc, -1 until the host announces it. */
    public static native int nativeCodec(long h);

    /**
     * Host input grants, bitmask: bit0 = mouse, bit1 = keyboard,
     * bit2 = gamepad. Defaults to 0x7 until the host's InputGrants
     * message arrives.
     */
    public static native int nativeGrants(long h);

    /** PS/2 set-1 scancode key state. */
    public static native void nativeKey(long h, int scancode, boolean down);

    /** Absolute pointer position, normalized 0..65535. */
    public static native void nativeMouseAbs(long h, int x, int y);

    /** Relative pointer delta — touchpad-style movement. */
    public static native void nativeMouseRel(long h, int dx, int dy);

    /** Unicode text (soft keyboard input; host replays as unicode keys). */
    public static native void nativeText(long h, String text);

    /** Mouse button index 0..7, pressed/released. */
    public static native void nativeMouseButton(long h, int button, boolean down);

    /** Scroll wheel in ±120-per-notch units (positive dy = up). */
    public static native void nativeWheel(long h, int dx, int dy);

    /** XInput-style pad state: 16-bit buttons, 0..255 triggers, ±32767 sticks. */
    public static native void nativeGamepad(
            long h, int buttons, int lt, int rt, int lx, int ly, int rx, int ry);

    /** Session exists and the connection hasn't died — false = tear down. */
    public static native boolean nativeAlive(long h);

    /** Take the next host→client clipboard text; null when none pending. */
    public static native String nativeClipboard(long h);

    /** Push local clipboard text to the host (relayed to other viewers). */
    public static native void nativeSendClipboard(long h, String text);

    /** Last connect failure detail, "" when none. */
    public static native String nativeLastError();

    /** Ask the host for a keyframe. */
    public static native void nativeRequestIdr(long h);

    /** End the session and drop the handle. */
    public static native void nativeClose(long h);
}
