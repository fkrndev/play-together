package dev.playtogether;

import android.content.Context;
import android.graphics.Canvas;
import android.graphics.LinearGradient;
import android.graphics.Paint;
import android.graphics.Path;
import android.graphics.Shader;
import android.view.View;

/**
 * Home-screen background: a dark diagonal gradient plus three slowly
 * drifting sine ribbons in low-alpha brand blue — our own take on the
 * XMB wave, tuned for dark mode. Draws itself via a frame callback and
 * sleeps while hidden.
 */
public class WaveView extends View {

    // Per-wave params: vertical anchor, amplitude, wavelength factor,
    // speed (rad/s), phase, color.
    private static final float[][] WAVES = {
        // baseY(h)  amp(px)  k(rad/px)  speed   phase   color(0xAARRGGBB)
        {0.58f,      52f,     0.0080f,   0.50f,  0.0f},
        {0.70f,      70f,     0.0060f,   0.34f,  2.1f},
        {0.82f,      88f,     0.0044f,   0.22f,  4.4f},
    };
    private static final int[] COLORS = {
        0x302F6DF6,  // brand blue  ~19%
        0x265A8CFA,  // mid blue    ~15%
        0x1C8CAAFF,  // pale blue   ~11%
    };
    private static final int STEP = 10; // px between curve samples

    private final Paint fill = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final Paint bg = new Paint();
    private final Path path = new Path();
    private float t;
    private long lastNs;
    private boolean running;

    private final Runnable tick = new Runnable() {
        @Override public void run() {
            long now = System.nanoTime();
            t += (now - lastNs) / 1e9f;
            lastNs = now;
            invalidate();
            if (running) postOnAnimation(this);
        }
    };

    public WaveView(Context ctx) {
        super(ctx);
        fill.setStyle(Paint.Style.FILL);
    }

    @Override protected void onVisibilityChanged(
            View v, int visibility) {
        super.onVisibilityChanged(v, visibility);
        boolean want = visibility == VISIBLE && isAttachedToWindow();
        if (want && !running) {
            running = true;
            lastNs = System.nanoTime();
            postOnAnimation(tick);
        } else if (!want) {
            running = false;
        }
    }

    @Override protected void onDetachedFromWindow() {
        running = false;
        super.onDetachedFromWindow();
    }

    @Override protected void onDraw(Canvas c) {
        int w = getWidth(), h = getHeight();
        if (w == 0 || h == 0) return;

        // Same palette the old flat panel used, kept as the base wash.
        bg.setShader(new LinearGradient(0, 0, w * 0.35f, h,
                new int[]{0xFF0A0E14, 0xFF0D1420, 0xFF111A2E},
                null, Shader.TileMode.CLAMP));
        c.drawRect(0, 0, w, h, bg);

        // Two close harmonics per wave keep the curve from looking like
        // a textbook sine.
        for (int i = 0; i < WAVES.length; i++) {
            float[] p = WAVES[i];
            float base = p[0] * h, amp = p[1], k = p[2],
                  speed = p[3], phase = p[4];
            path.reset();
            path.moveTo(0, h);
            for (int x = 0; x <= w; x += STEP) {
                float y = base
                        + amp * (float) Math.sin(x * k + t * speed + phase)
                        + amp * 0.35f
                          * (float) Math.sin(x * k * 2.7f - t * speed * 1.6f);
                path.lineTo(x, y);
            }
            path.lineTo(w, h);
            path.close();
            fill.setColor(COLORS[i]);
            c.drawPath(path, fill);
        }
    }
}
