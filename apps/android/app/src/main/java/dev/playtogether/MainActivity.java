package dev.playtogether;

import android.app.Activity;
import android.media.MediaCodec;
import android.media.MediaCodecInfo;
import android.media.MediaFormat;
import android.media.AudioAttributes;
import android.media.AudioFormat;
import android.media.AudioManager;
import android.media.AudioTrack;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.view.InputDevice;
import android.view.KeyEvent;
import android.view.MotionEvent;
import android.view.Surface;
import android.view.SurfaceHolder;
import android.view.SurfaceView;
import android.view.View;
import android.widget.Button;
import android.widget.EditText;
import android.widget.LinearLayout;
import android.widget.TextView;
import android.widget.FrameLayout;

import java.nio.ByteBuffer;

/**
 * Streams video via MediaCodec onto a SurfaceView, audio (best effort)
 * through MediaCodec opus → AudioTrack, and forwards touch + gamepad as
 * remote input events through the Rust core.
 */
public class MainActivity extends Activity implements SurfaceHolder.Callback {

    private SurfaceView surfaceView;
    private android.widget.ScrollView homeScroll;
    private LinearLayout homePanel;
    private EditText hostField;
    private EditText pinField;
    private Button connectBtn;
    private Button disconnectBtn;
    private TextView statsView;
    private TextView errView;
    private PadOverlay padOverlay;
    private android.content.SharedPreferences prefs;

    private volatile long session = 0;
    private volatile boolean running = false;
    private volatile Surface surface;
    private volatile long aIn = 0, aPcm = 0;
    private volatile long aOut = 0;
    private volatile String aFmt = "?";
    private Thread videoThread;
    private Thread audioThread;
    private final Handler handler = new Handler(Looper.getMainLooper());

    // Accumulated XInput-style gamepad state.
    private int padButtons = 0;
    private int padLt = 0, padRt = 0;
    private int padLx = 0, padLy = 0, padRx = 0, padRy = 0;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        FrameLayout root = new FrameLayout(this);

        surfaceView = new SurfaceView(this);
        surfaceView.getHolder().addCallback(this);
        root.addView(surfaceView, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.MATCH_PARENT));

        padOverlay = new PadOverlay(this);
        padOverlay.setListener(this::onPadOverlay);
        root.addView(padOverlay, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.MATCH_PARENT));

        prefs = getSharedPreferences("pt", MODE_PRIVATE);

        statsView = new TextView(this);
        statsView.setTextColor(0xFF4ADE80);
        statsView.setTextSize(11);
        statsView.setTypeface(android.graphics.Typeface.MONOSPACE);
        statsView.setBackground(strokedPill(0xB0101824, 0x55384656, 16));
        statsView.setPadding(dp(12), dp(6), dp(12), dp(6));
        FrameLayout.LayoutParams stLp = new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.WRAP_CONTENT,
                FrameLayout.LayoutParams.WRAP_CONTENT,
                android.view.Gravity.TOP | android.view.Gravity.END);
        stLp.setMargins(0, dp(10), dp(10), 0);
        statsView.setLayoutParams(stLp);
        root.addView(statsView);

        disconnectBtn = new Button(this);
        disconnectBtn.setText("✕");
        disconnectBtn.setTextSize(16);
        disconnectBtn.setTextColor(0xFFFFFFFF);
        disconnectBtn.setBackground(strokedPill(0xB0101824, 0x66FFFFFF, 22));
        FrameLayout.LayoutParams dcLp = new FrameLayout.LayoutParams(
                dp(44), dp(44), android.view.Gravity.TOP | android.view.Gravity.START);
        dcLp.setMargins(dp(10), dp(10), 0, 0);
        disconnectBtn.setLayoutParams(dcLp);
        disconnectBtn.setVisibility(View.GONE);
        disconnectBtn.setOnClickListener(v -> stopSession());
        root.addView(disconnectBtn);

        // ---- home screen -------------------------------------------
        // Compact spacing on landscape/short screens so nothing clips.
        boolean land = getResources().getConfiguration().orientation
                == android.content.res.Configuration.ORIENTATION_LANDSCAPE;

        homePanel = new LinearLayout(this);
        homePanel.setOrientation(LinearLayout.VERTICAL);
        homePanel.setGravity(android.view.Gravity.CENTER);
        homePanel.setPadding(dp(24), dp(land ? 12 : 24), dp(24), dp(land ? 12 : 24));
        android.graphics.drawable.GradientDrawable bg =
                new android.graphics.drawable.GradientDrawable(
                        android.graphics.drawable.GradientDrawable.Orientation.TL_BR,
                        new int[]{0xFF0A0E14, 0xFF0D1420, 0xFF111A2E});
        homePanel.setBackground(bg);
        // Scrollable so the form still fits in landscape/small screens.
        homeScroll = new android.widget.ScrollView(this);
        homeScroll.addView(homePanel, new android.widget.ScrollView.LayoutParams(
                android.widget.ScrollView.LayoutParams.MATCH_PARENT,
                android.widget.ScrollView.LayoutParams.WRAP_CONTENT));
        homeScroll.setFillViewport(true);
        root.addView(homeScroll, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.MATCH_PARENT));

        // Logo: blue disc with a white play triangle (hidden in landscape).
        if (!land) {
            android.graphics.drawable.GradientDrawable logoBg =
                    new android.graphics.drawable.GradientDrawable();
            logoBg.setShape(android.graphics.drawable.GradientDrawable.OVAL);
            logoBg.setColor(0xFF3D7BFF);
            TextView logo = new TextView(this);
            logo.setText("▶");
            logo.setTextSize(30);
            logo.setTextColor(0xFFFFFFFF);
            logo.setGravity(android.view.Gravity.CENTER);
            logo.setBackground(logoBg);
            homePanel.addView(logo, new LinearLayout.LayoutParams(dp(76), dp(76)));
        }

        TextView title = new TextView(this);
        title.setText("PLAY TOGETHER");
        title.setTextSize(land ? 19 : 24);
        title.setTypeface(null, android.graphics.Typeface.BOLD);
        title.setTextColor(0xFFFFFFFF);
        title.setLetterSpacing(0.12f);
        LinearLayout.LayoutParams titleLp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.WRAP_CONTENT,
                LinearLayout.LayoutParams.WRAP_CONTENT);
        titleLp.setMargins(0, dp(land ? 4 : 16), 0, 0);
        homePanel.addView(title, titleLp);

        TextView sub = new TextView(this);
        sub.setText("main bareng, dari mana aja");
        sub.setTextSize(13);
        sub.setTextColor(0xFF8B98A8);
        LinearLayout.LayoutParams subLp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.WRAP_CONTENT,
                LinearLayout.LayoutParams.WRAP_CONTENT);
        subLp.setMargins(0, dp(2), 0, dp(land ? 14 : 32));
        homePanel.addView(sub, subLp);

        LinearLayout card = new LinearLayout(this);
        card.setOrientation(LinearLayout.VERTICAL);
        card.setBackground(strokedPill(0xFF151D2B, 0xFF2A3648, 16));
        card.setPadding(dp(20), dp(20), dp(20), dp(20));
        int cardW = Math.min(dp(440),
                getResources().getDisplayMetrics().widthPixels - dp(48));
        homePanel.addView(card, new LinearLayout.LayoutParams(
                cardW, LinearLayout.LayoutParams.WRAP_CONTENT));

        hostField = field("kode 8 huruf dari teman");
        hostField.setText(prefs.getString("last_host", "10.0.2.2:9777"));
        pinField = field("pin 4 angka");
        pinField.setText(prefs.getString("last_pin", ""));

        if (land) {
            // Landscape: host + pin side by side to save vertical space.
            LinearLayout row = new LinearLayout(this);
            row.setOrientation(LinearLayout.HORIZONTAL);
            LinearLayout colH = new LinearLayout(this);
            colH.setOrientation(LinearLayout.VERTICAL);
            colH.addView(fieldLabel("HOST"));
            colH.addView(hostField, margin(dp(0), dp(6), dp(0), 0));
            LinearLayout.LayoutParams colLp = new LinearLayout.LayoutParams(
                    0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f);
            row.addView(colH, colLp);
            LinearLayout colP = new LinearLayout(this);
            colP.setOrientation(LinearLayout.VERTICAL);
            colP.setPadding(dp(12), 0, 0, 0);
            colP.addView(fieldLabel("PIN"));
            colP.addView(pinField, margin(dp(0), dp(6), dp(0), 0));
            LinearLayout.LayoutParams colPp = new LinearLayout.LayoutParams(
                    0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f);
            row.addView(colP, colPp);
            card.addView(row, margin(dp(0), 0, dp(0), dp(14)));
        } else {
            card.addView(fieldLabel("HOST"));
            card.addView(hostField, margin(dp(0), dp(6), dp(0), dp(14)));
            card.addView(fieldLabel("PIN"));
            card.addView(pinField, margin(dp(0), dp(6), dp(0), dp(18)));
        }

        connectBtn = new Button(this);
        connectBtn.setText("CONNECT");
        connectBtn.setTextSize(15);
        connectBtn.setTypeface(null, android.graphics.Typeface.BOLD);
        connectBtn.setTextColor(0xFFFFFFFF);
        connectBtn.setLetterSpacing(0.08f);
        connectBtn.setAllCaps(false);
        connectBtn.setMinHeight(dp(48));
        connectBtn.setBackground(connectBg());
        card.addView(connectBtn, margin(dp(0), dp(0), dp(0), 0));

        errView = new TextView(this);
        errView.setTextColor(0xFFFF8080);
        errView.setTextSize(13);
        errView.setGravity(android.view.Gravity.CENTER);
        card.addView(errView, margin(dp(0), dp(12), dp(0), 0));

        if (!land) {
            TextView foot = new TextView(this);
            foot.setText("input: sentuh di luar kontrol = mouse");
            foot.setTextSize(11);
            foot.setTextColor(0xFF5B6674);
            LinearLayout.LayoutParams footLp = new LinearLayout.LayoutParams(
                    LinearLayout.LayoutParams.WRAP_CONTENT,
                    LinearLayout.LayoutParams.WRAP_CONTENT);
            footLp.setMargins(0, dp(20), 0, 0);
            homePanel.addView(foot, footLp);
        }

        setContentView(root);
        getWindow().setStatusBarColor(0xFF0A0E14);
        getWindow().getDecorView().setSystemUiVisibility(
                View.SYSTEM_UI_FLAG_IMMERSIVE_STICKY
                        | View.SYSTEM_UI_FLAG_FULLSCREEN
                        | View.SYSTEM_UI_FLAG_HIDE_NAVIGATION
                        | View.SYSTEM_UI_FLAG_LAYOUT_STABLE);
        getWindow().addFlags(android.view.WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);

        connectBtn.setOnClickListener(v -> startSession(
                hostField.getText().toString().trim(),
                pinField.getText().toString().trim()));

        // Headless hook: `am start -e connect <addr> -e pin <pin>` where
        // <addr> is `host:port` (direct) or `host_id@signaling:port` (WAN).
        String autoAddr = getIntent().getStringExtra("connect");
        if (autoAddr != null && !autoAddr.isEmpty()) {
            hostField.setText(autoAddr);
            String autoPin = getIntent().getStringExtra("pin");
            if (autoPin != null) pinField.setText(autoPin);
            String pin = autoPin == null ? "" : autoPin;
            handler.postDelayed(() -> startSession(autoAddr, pin), 500);
        }

        surfaceView.setOnTouchListener((v, ev) -> {
            int w = v.getWidth(), hgt = v.getHeight();
            int x = (int) (ev.getX() * 65535f / Math.max(1, w));
            int y = (int) (ev.getY() * 65535f / Math.max(1, hgt));
            switch (ev.getActionMasked()) {
                case MotionEvent.ACTION_DOWN:
                    sendPadOrMouse(x, y, true);
                    break;
                case MotionEvent.ACTION_MOVE:
                    if (session != 0) PtNative.nativeMouseAbs(session, x, y);
                    break;
                case MotionEvent.ACTION_UP:
                case MotionEvent.ACTION_CANCEL:
                    sendPadOrMouse(x, y, false);
                    break;
            }
            return true;
        });
    }

    // ---- ui helpers -------------------------------------------------

    private int dp(int v) {
        return (int) (v * getResources().getDisplayMetrics().density + 0.5f);
    }

    private android.graphics.drawable.GradientDrawable pill(int color, int rDp) {
        android.graphics.drawable.GradientDrawable d =
                new android.graphics.drawable.GradientDrawable();
        d.setColor(color);
        d.setCornerRadius(dp(rDp));
        return d;
    }

    private android.graphics.drawable.GradientDrawable strokedPill(
            int color, int strokeColor, int rDp) {
        android.graphics.drawable.GradientDrawable d = pill(color, rDp);
        d.setStroke(Math.max(1, dp(1)), strokeColor);
        return d;
    }

    private android.graphics.drawable.StateListDrawable connectBg() {
        android.graphics.drawable.StateListDrawable s =
                new android.graphics.drawable.StateListDrawable();
        s.addState(new int[]{android.R.attr.state_pressed},
                pill(0xFF2F63CC, 12));
        s.addState(new int[]{-android.R.attr.state_enabled},
                pill(0xFF2A3648, 12));
        s.addState(new int[]{}, pill(0xFF3D7BFF, 12));
        return s;
    }

    private TextView fieldLabel(String s) {
        TextView t = new TextView(this);
        t.setText(s);
        t.setTextSize(11);
        t.setTypeface(null, android.graphics.Typeface.BOLD);
        t.setTextColor(0xFF8B98A8);
        t.setLetterSpacing(0.10f);
        return t;
    }

    private LinearLayout.LayoutParams margin(int l, int t, int r, int b) {
        LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                LinearLayout.LayoutParams.WRAP_CONTENT);
        lp.setMargins(l, t, r, b);
        return lp;
    }

    private EditText field(String hint) {
        EditText e = new EditText(this);
        e.setHint(hint);
        e.setHintTextColor(0xFF5B6674);
        e.setTextColor(0xFFFFFFFF);
        e.setTextSize(14);
        e.setSingleLine();
        e.setBackground(strokedPill(0xFF0D1117, 0xFF2A3648, 10));
        e.setPadding(dp(14), dp(12), dp(14), dp(12));
        return e;
    }

    private void sendPadOrMouse(int x, int y, boolean down) {
        if (session == 0) return;
        PtNative.nativeMouseAbs(session, x, y);
        PtNative.nativeMouseButton(session, 0, down);
    }

    private void startSession(String addr, String pin) {
        if (session != 0) return;
        errView.setText("");
        connectBtn.setEnabled(false);
        connectBtn.setText("CONNECTING…");
        final String idDir = getFilesDir().getAbsolutePath() + "/id";
        new Thread(() -> {
            long h = PtNative.nativeConnect(idDir, addr, pin);
            if (h == 0) {
                handler.post(() -> {
                    errView.setText(
                            "connect failed: " + PtNative.nativeLastError());
                    connectBtn.setEnabled(true);
                    connectBtn.setText("CONNECT");
                });
                return;
            }
            session = h;
            running = true;
            prefs.edit()
                    .putString("last_host", addr)
                    .putString("last_pin", pin)
                    .apply();
            handler.post(() -> {
                homeScroll.setVisibility(View.GONE);
                disconnectBtn.setVisibility(View.VISIBLE);
                errView.setText("");
            });
            startVideo(h);
            startAudio(h);
            handler.post(statsTick);
        }).start();
    }

    /** Drop the session and return to the home screen. */
    private void stopSession() {
        running = false;
        if (session != 0) {
            long h = session;
            session = 0;
            new Thread(() -> PtNative.nativeClose(h)).start();
        }
        padButtons = 0;
        padLt = padRt = padLx = padLy = padRx = padRy = 0;
        homeScroll.setVisibility(View.VISIBLE);
        disconnectBtn.setVisibility(View.GONE);
        statsView.setText("");
        connectBtn.setEnabled(true);
        connectBtn.setText("CONNECT");
    }

    // ---- video -----------------------------------------------------

    private void startVideo(long h) {
        videoThread = new Thread(() -> {
            MediaCodec codec = null;
            try {
                while (surface == null && running) Thread.sleep(20);
                // Wait for the host's codec announce (≤3 s), then pick
                // the matching decoder mime — h264 by default.
                int vc = -1;
                for (int i = 0; i < 150 && vc < 0 && running; i++) {
                    vc = PtNative.nativeCodec(h);
                    if (vc < 0) Thread.sleep(20);
                }
                String mime = vc == 1 ? "video/hevc" : "video/avc";
                codec = MediaCodec.createDecoderByType(mime);
                MediaFormat fmt = MediaFormat.createVideoFormat(mime, 1280, 720);
                codec.configure(fmt, surface, null, 0);
                codec.start();
                MediaCodec.BufferInfo info = new MediaCodec.BufferInfo();
                long pts = 0;
                while (running) {
                    byte[] au = PtNative.nativeNextAu(h, 10);
                    if (au == null) {
                        int out = codec.dequeueOutputBuffer(info, 3000);
                        if (out >= 0) codec.releaseOutputBuffer(out, true);
                        continue;
                    }
                    int idx = codec.dequeueInputBuffer(10000);
                    if (idx >= 0) {
                        ByteBuffer buf = codec.getInputBuffer(idx);
                        buf.clear();
                        buf.put(au);
                        codec.queueInputBuffer(idx, 0, au.length, pts += 33333, 0);
                    }
                    for (;;) {
                        int out = codec.dequeueOutputBuffer(info, 0);
                        if (out < 0) break;
                        codec.releaseOutputBuffer(out, true);
                    }
                }
            } catch (Exception e) {
                handler.post(() -> errView.setText("video: " + e));
            } finally {
                if (codec != null) try { codec.stop(); codec.release(); } catch (Exception ignored) {}
            }
        });
        videoThread.start();
    }

    // ---- audio (best effort: opus → AudioTrack) ---------------------

    private void startAudio(long h) {
        audioThread = new Thread(() -> {
            MediaCodec codec = null;
            AudioTrack track = null;
            try {
                // Not every device ships an Opus decoder — check first.
                boolean hasOpus = false;
                for (MediaCodecInfo ci :
                        new android.media.MediaCodecList(
                                android.media.MediaCodecList.ALL_CODECS)
                                .getCodecInfos()) {
                    if (ci.isEncoder()) continue;
                    for (String t : ci.getSupportedTypes()) {
                        if (t.equalsIgnoreCase("audio/opus")) hasOpus = true;
                    }
                }
                if (!hasOpus) {
                    android.util.Log.w("pt", "no opus decoder on this device");
                    handler.post(() -> android.widget.Toast.makeText(this,
                            "audio off: decoder opus tidak ada di HP ini",
                            android.widget.Toast.LENGTH_LONG).show());
                    return;
                }
                codec = MediaCodec.createDecoderByType("audio/opus");
                MediaFormat fmt = MediaFormat.createAudioFormat(
                        "audio/opus", 48000, 2);
                // MediaCodec requires the Opus ID header as csd-0:
                // "OpusHead", v1, 2ch, pre_skip=312, rate=48k, gain=0, map=0.
                byte[] opusHead = {
                        'O', 'p', 'u', 's', 'H', 'e', 'a', 'd',
                        1, 2, 0x38, 0x01, 0, 0, 0, 0, 0, 0, 0
                };
                fmt.setByteBuffer("csd-0", ByteBuffer.wrap(opusHead));
                // Android's C2 Opus decoder also wants codec delay +
                // seek preroll (int64 LE, ns) — without them it eats
                // input and emits nothing on several devices.
                java.nio.ByteBuffer cd = java.nio.ByteBuffer.allocate(8)
                        .order(java.nio.ByteOrder.LITTLE_ENDIAN);
                cd.putLong(6_500_000L); // codec delay: 312 samples @48k
                cd.flip();
                fmt.setByteBuffer("csd-1", cd);
                java.nio.ByteBuffer sp = java.nio.ByteBuffer.allocate(8)
                        .order(java.nio.ByteOrder.LITTLE_ENDIAN);
                sp.putLong(80_000_000L); // seek preroll: 80 ms
                sp.flip();
                fmt.setByteBuffer("csd-2", sp);
                codec.configure(fmt, null, null, 0);
                codec.start();
                track = new AudioTrack.Builder()
                        .setAudioAttributes(new AudioAttributes.Builder()
                                .setUsage(AudioAttributes.USAGE_GAME)
                                .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
                                .build())
                        .setAudioFormat(new AudioFormat.Builder()
                                .setSampleRate(48000)
                                .setChannelMask(AudioFormat.CHANNEL_OUT_STEREO)
                                .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                                .build())
                        // ~30-40 ms of playout buffer — a 1 s buffer
                        // makes audio lag visibly behind the video.
                        .setBufferSizeInBytes(Math.max(
                                AudioTrack.getMinBufferSize(48000,
                                        AudioFormat.CHANNEL_OUT_STEREO,
                                        AudioFormat.ENCODING_PCM_16BIT) * 2,
                                8 * 1024))
                        .setTransferMode(AudioTrack.MODE_STREAM)
                        .build();
                track.play();
                MediaCodec.BufferInfo info = new MediaCodec.BufferInfo();
                long pts = 0;
                // Pending frames between the session queue and the
                // codec. Anything queued longer than ~120 ms is stale —
                // drop it, because leftover backlog = constant audio
                // lag behind the video.
                java.util.ArrayDeque<byte[]> pending = new java.util.ArrayDeque<>();
                while (running) {
                    byte[] pkt = PtNative.nativeNextAudio(h, 20);
                    if (pkt != null) pending.add(pkt);
                    byte[] p;
                    while ((p = PtNative.nativeNextAudio(h, 0)) != null) pending.add(p);
                    while (pending.size() > 12) pending.pollFirst();
                    while (!pending.isEmpty()) {
                        int idx = codec.dequeueInputBuffer(0);
                        if (idx < 0) break;
                        byte[] fr = pending.pollFirst();
                        ByteBuffer buf = codec.getInputBuffer(idx);
                        buf.clear();
                        buf.put(fr);
                        codec.queueInputBuffer(idx, 0, fr.length, pts += 10000, 0);
                        aIn++;
                    }
                    for (;;) {
                        int out = codec.dequeueOutputBuffer(info, 0);
                        if (out == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
                            aFmt = codec.getOutputFormat().toString();
                            continue;
                        }
                        if (out < 0) break;
                        ByteBuffer pcm = codec.getOutputBuffer(out);
                        if (pcm != null && info.size > 0) {
                            byte[] b = new byte[info.size];
                            pcm.position(info.offset);
                            pcm.get(b);
                            track.write(b, 0, b.length);
                            aPcm += b.length;
                            aOut++;
                        }
                        codec.releaseOutputBuffer(out, false);
                    }
                }
            } catch (Exception e) {
                android.util.Log.e("pt", "audio thread died", e);
                handler.post(() -> android.widget.Toast.makeText(this,
                        "audio error: " + e,
                        android.widget.Toast.LENGTH_LONG).show());
            } finally {
                if (codec != null) try { codec.stop(); codec.release(); } catch (Exception ignored) {}
                if (track != null) try { track.stop(); track.release(); } catch (Exception ignored) {}
            }
        });
        audioThread.start();
    }

    // ---- stats ------------------------------------------------------

    private final Runnable statsTick = new Runnable() {
        @Override public void run() {
            if (session != 0) statsView.setText(PtNative.nativeStats(session)
                    + "  a_in=" + aIn + " a_out=" + aOut + " a_pcm=" + aPcm
                    + " [" + aFmt + "]");
            if (running) handler.postDelayed(this, 1000);
        }
    };

    // ---- gamepad ----------------------------------------------------

    /** XInput button bits, matching the host injector's layout. */
    private static final int B_UP = 0x0001, B_DOWN = 0x0002, B_LEFT = 0x0004, B_RIGHT = 0x0008,
            B_START = 0x0010, B_BACK = 0x0020, B_LTHUMB = 0x0040, B_RTHUMB = 0x0080,
            B_L1 = 0x0100, B_R1 = 0x0200, B_A = 0x1000, B_B = 0x2000,
            B_X = 0x4000, B_Y = 0x8000;

    private static int mapButton(int keyCode) {
        switch (keyCode) {
            case KeyEvent.KEYCODE_BUTTON_A: return B_A;
            case KeyEvent.KEYCODE_BUTTON_B: return B_B;
            case KeyEvent.KEYCODE_BUTTON_X: return B_X;
            case KeyEvent.KEYCODE_BUTTON_Y: return B_Y;
            case KeyEvent.KEYCODE_BUTTON_L1: return B_L1;
            case KeyEvent.KEYCODE_BUTTON_R1: return B_R1;
            case KeyEvent.KEYCODE_BUTTON_START: return B_START;
            case KeyEvent.KEYCODE_BUTTON_SELECT: return B_BACK;
            case KeyEvent.KEYCODE_BUTTON_THUMBL: return B_LTHUMB;
            case KeyEvent.KEYCODE_BUTTON_THUMBR: return B_RTHUMB;
            case KeyEvent.KEYCODE_DPAD_UP: return B_UP;
            case KeyEvent.KEYCODE_DPAD_DOWN: return B_DOWN;
            case KeyEvent.KEYCODE_DPAD_LEFT: return B_LEFT;
            case KeyEvent.KEYCODE_DPAD_RIGHT: return B_RIGHT;
            default: return 0;
        }
    }

    private void padChanged() {
        if (session != 0) {
            PtNative.nativeGamepad(session, padButtons, padLt, padRt,
                    padLx, padLy, padRx, padRy);
        }
    }

    /** On-screen pad pushes whole-state reports; fold into our fields. */
    private void onPadOverlay(int b, int lt, int rt, int lx, int ly, int rx, int ry) {
        padButtons = b;
        padLt = lt; padRt = rt;
        padLx = lx; padLy = ly; padRx = rx; padRy = ry;
        padChanged();
    }

    @Override
    public boolean onKeyDown(int keyCode, KeyEvent event) {
        int bit = mapButton(keyCode);
        if (bit != 0) {
            padButtons |= bit;
            padChanged();
            return true;
        }
        return super.onKeyDown(keyCode, event);
    }

    @Override
    public boolean onKeyUp(int keyCode, KeyEvent event) {
        int bit = mapButton(keyCode);
        if (bit != 0) {
            padButtons &= ~bit;
            padChanged();
            return true;
        }
        return super.onKeyUp(keyCode, event);
    }

    @Override
    public boolean onGenericMotionEvent(MotionEvent event) {
        if ((event.getSource() & InputDevice.SOURCE_JOYSTICK) != 0
                && event.getAction() == MotionEvent.ACTION_MOVE) {
            padLx = stick(event.getAxisValue(MotionEvent.AXIS_X));
            padLy = stick(-event.getAxisValue(MotionEvent.AXIS_Y));
            padRx = stick(event.getAxisValue(MotionEvent.AXIS_Z));
            padRy = stick(-event.getAxisValue(MotionEvent.AXIS_RZ));
            padLt = trig(event.getAxisValue(MotionEvent.AXIS_LTRIGGER));
            padRt = trig(event.getAxisValue(MotionEvent.AXIS_RTRIGGER));
            padChanged();
            return true;
        }
        return super.onGenericMotionEvent(event);
    }

    private static int stick(float v) {
        return Math.round(v * 32767f);
    }

    private static int trig(float v) {
        return Math.max(0, Math.min(255, Math.round(v * 255f)));
    }

    // ---- lifecycle --------------------------------------------------

    @Override
    public void surfaceCreated(SurfaceHolder holder) {
        surface = holder.getSurface();
    }

    @Override
    public void surfaceChanged(SurfaceHolder holder, int f, int w, int h) {}

    @Override
    public void surfaceDestroyed(SurfaceHolder holder) {
        surface = null;
    }

    @Override
    protected void onDestroy() {
        running = false;
        if (session != 0) {
            PtNative.nativeClose(session);
            session = 0;
        }
        super.onDestroy();
    }
}
