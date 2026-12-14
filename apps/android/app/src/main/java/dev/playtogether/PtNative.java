package dev.playtogether;

/** JNI surface implemented by libptandroid (crates/android). */
public final class PtNative {
    static {
        System.loadLibrary("pt_android");
    }

    /** QUIC session to `host:port`; `pin` pairs when asked. Handle, 0 = failure. */
    public static native long nativeConnect(String identityDir, String hostAddr, String pin);

    /** Next reassembled Annex-B AU, or null on timeout/close. */
    public static native byte[] nativeNextAu(long h, int timeoutMs);

    /** Next Opus packet, or null on timeout/close. */
    public static native byte[] nativeNextAudio(long h, int timeoutMs);

    /** Counters + session info as a short string. */
    public static native String nativeStats(long h);

    /** Stream codec: 0=h264, 1=hevc, -1 until the host announces it. */
    public static native int nativeCodec(long h);

    /** PS/2 set-1 scancode key state. */
    public static native void nativeKey(long h, int scancode, boolean down);

    /** Absolute pointer position, normalized 0..65535. */
    public static native void nativeMouseAbs(long h, int x, int y);

    /** Mouse button index 0..7, pressed/released. */
    public static native void nativeMouseButton(long h, int button, boolean down);

    /** XInput-style pad state: 16-bit buttons, 0..255 triggers, ±32767 sticks. */
    public static native void nativeGamepad(
            long h, int buttons, int lt, int rt, int lx, int ly, int rx, int ry);

    /** Last connect failure detail, "" when none. */
    public static native String nativeLastError();

    /** Ask the host for a keyframe. */
    public static native void nativeRequestIdr(long h);

    /** End the session and drop the handle. */
    public static native void nativeClose(long h);
}
