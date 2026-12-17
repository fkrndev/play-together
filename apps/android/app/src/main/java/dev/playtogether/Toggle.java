package dev.playtogether;

import android.animation.ValueAnimator;
import android.content.Context;
import android.graphics.Canvas;
import android.graphics.Color;
import android.graphics.Paint;
import android.graphics.RectF;
import android.view.View;

/**
 * Small on/off switch drawn by hand. The app's window theme is the legacy
 * fullscreen one, where the stock {@code Switch} renders as an "ON"/"OFF"
 * text label instead of a track and thumb.
 */
final class Toggle extends View {
    interface Listener {
        void onChanged(boolean on);
    }

    private static final int OFF = 0xFF2A3648, ON = 0xFF3D7BFF;

    private final Paint paint = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final RectF rect = new RectF();
    private final float density;
    private boolean on;
    private float pos; // 0 = off, 1 = on
    private Listener listener;
    private ValueAnimator anim;

    Toggle(Context c, boolean on) {
        super(c);
        density = c.getResources().getDisplayMetrics().density;
        this.on = on;
        this.pos = on ? 1f : 0f;
        setClickable(true);
        setOnClickListener(v -> toggle());
    }

    void setListener(Listener l) {
        listener = l;
    }

    boolean isChecked() {
        return on;
    }

    void toggle() {
        on = !on;
        if (anim != null) anim.cancel();
        anim = ValueAnimator.ofFloat(pos, on ? 1f : 0f);
        anim.setDuration(140);
        anim.addUpdateListener(a -> {
            pos = (float) a.getAnimatedValue();
            invalidate();
        });
        anim.start();
        if (listener != null) listener.onChanged(on);
    }

    @Override
    protected void onMeasure(int w, int h) {
        setMeasuredDimension((int) (44 * density), (int) (26 * density));
    }

    @Override
    protected void onDraw(Canvas canvas) {
        float w = getWidth(), h = getHeight();
        paint.setColor(blend(OFF, ON, pos));
        rect.set(0, 0, w, h);
        canvas.drawRoundRect(rect, h / 2, h / 2, paint);
        float pad = 3 * density, d = h - 2 * pad;
        float x = pad + (w - 2 * pad - d) * pos;
        paint.setColor(0xFFFFFFFF);
        canvas.drawCircle(x + d / 2, h / 2, d / 2, paint);
    }

    private static int blend(int a, int b, float t) {
        return Color.argb(255,
                (int) (Color.red(a) + (Color.red(b) - Color.red(a)) * t),
                (int) (Color.green(a) + (Color.green(b) - Color.green(a)) * t),
                (int) (Color.blue(a) + (Color.blue(b) - Color.blue(a)) * t));
    }
}
