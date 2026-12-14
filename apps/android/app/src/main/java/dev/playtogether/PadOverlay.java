package dev.playtogether;

import android.content.Context;
import android.graphics.Canvas;
import android.graphics.Color;
import android.graphics.Paint;
import android.graphics.RectF;
import android.util.SparseArray;
import android.view.MotionEvent;
import android.view.View;

/**
 * On-screen twin-stick gamepad. Feeds whole-state XInput reports through
 * the listener; the host maps them onto a virtual Xbox 360 pad (ViGEm).
 * Touches that land outside every control return false so the video view
 * underneath still gets plain mouse touches.
 */
public class PadOverlay extends View {

    public interface Listener {
        void onPad(int buttons, int lt, int rt, int lx, int ly, int rx, int ry);
    }

    // XInput button bits — same layout as MainActivity/host injector.
    static final int B_UP = 0x0001, B_DOWN = 0x0002, B_LEFT = 0x0004, B_RIGHT = 0x0008,
            B_START = 0x0010, B_BACK = 0x0020, B_LTHUMB = 0x0040, B_RTHUMB = 0x0080,
            B_L1 = 0x0100, B_R1 = 0x0200, B_A = 0x1000, B_B = 0x2000,
            B_X = 0x4000, B_Y = 0x8000;

    private static final int C_NONE = 0, C_LSTICK = 1, C_RSTICK = 2, C_BTN = 3;

    // Palette — Xbox face-button accents over translucent dark fills.
    private static final int C_FILL_IDLE = 0x38101824;
    private static final int C_FILL_HELD = 0x90384656;
    private static final int C_STROKE_IDLE = 0x66FFFFFF;
    private static final int C_STROKE_HELD = 0xFFFFFFFF;
    private static final int C_STICK_ZONE = 0x18FFFFFF;
    private static final int C_STICK_BASE = 0x30FFFFFF;
    private static final int C_STICK_RING = 0x90FFFFFF;
    private static final int C_STICK_KNOB = 0xE04C8DFF;

    private final Paint fill = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final Paint stroke = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final Paint text = new Paint(Paint.ANTI_ALIAS_FLAG);
    private Listener listener;

    // Whole pad state.
    private int buttons, lt, rt, lx, ly, rx, ry;

    // Per-pointer assignment: pointerId -> control kind. Buttons reuse the
    // pointer's assigned Button entry index encoded as C_BTN<<16 | idx.
    private final SparseArray<Integer> assign = new SparseArray<>();

    // Floating-stick bases; -1 while no finger owns the stick.
    private float lBaseX = -1, lBaseY = -1, rBaseX = -1, rBaseY = -1;
    private int lOwner = -1, rOwner = -1;

    // Static button regions, rebuilt on size change.
    private static class Btn {
        RectF rect; float cx, cy, r; int bit; String label; boolean round;
        int accent; boolean held;
    }
    private final Btn[] btns = new Btn[10];
    private int w, h, mind;

    public PadOverlay(Context ctx) {
        super(ctx);
        fill.setStyle(Paint.Style.FILL);
        stroke.setStyle(Paint.Style.STROKE);
        text.setColor(Color.WHITE);
        text.setTextAlign(Paint.Align.CENTER);
        text.setFakeBoldText(true);
        for (int i = 0; i < btns.length; i++) btns[i] = new Btn();
    }

    public void setListener(Listener l) { listener = l; }

    @Override
    protected void onSizeChanged(int nw, int nh, int ow, int oh) {
        w = nw; h = nh; mind = Math.min(w, h);
        float ts = mind * 0.045f;
        text.setTextSize(ts);
        stroke.setStrokeWidth(Math.max(2f, mind * 0.006f));
        // Top shoulder bars.
        rect(0, 0.00f, 0.00f, 0.18f, 0.15f, 0, "LT", 0xFF8B98A8);      // index 0: analog lt
        rect(1, 0.82f, 0.00f, 1.00f, 0.15f, 0, "RT", 0xFF8B98A8);      // index 1: analog rt
        rect(2, 0.00f, 0.16f, 0.13f, 0.26f, B_L1, "LB", 0xFF8B98A8);
        rect(3, 0.87f, 0.16f, 1.00f, 0.26f, B_R1, "RB", 0xFF8B98A8);
        // Start / Back.
        circ(4, 0.66f, 0.10f, 0.032f, B_START, "▶", 0xFF3FB950);
        circ(5, 0.34f, 0.10f, 0.032f, B_BACK, "◀", 0xFF8B98A8);
        // ABXY diamond, right-center — Xbox colors.
        circ(6, 0.845f, 0.34f, 0.040f, B_Y, "Y", 0xFFE8C547);
        circ(7, 0.765f, 0.44f, 0.040f, B_X, "X", 0xFF4C8DFF);
        circ(8, 0.925f, 0.44f, 0.040f, B_B, "B", 0xFFF85149);
        circ(9, 0.845f, 0.54f, 0.040f, B_A, "A", 0xFF3FB950);
    }

    private void rect(int i, float l, float t, float r, float b, int bit, String s, int accent) {
        btns[i].rect = new RectF(l * w, t * h, r * w, b * h);
        btns[i].round = false; btns[i].bit = bit; btns[i].label = s;
        btns[i].accent = accent;
    }

    private void circ(int i, float cx, float cy, float rf, int bit, String s, int accent) {
        btns[i].cx = cx * w; btns[i].cy = cy * h; btns[i].r = rf * w;
        btns[i].round = true; btns[i].bit = bit; btns[i].label = s;
        btns[i].accent = accent;
    }

    private boolean hit(Btn b, float x, float y) {
        if (b.round) {
            float dx = x - b.cx, dy = y - b.cy;
            return dx * dx + dy * dy <= b.r * b.r;
        }
        return b.rect != null && b.rect.contains(x, y);
    }

    private int stickZone(float x, float y) {
        // Bottom-left quadrant owns the left stick, bottom-right below the
        // buttons owns the right stick. Everything is a floating origin.
        if (y > 0.45f * h) {
            if (x < 0.42f * w) return C_LSTICK;
            if (x > 0.55f * w) return C_RSTICK;
        }
        return C_NONE;
    }

    private void emit() {
        postInvalidate();
        if (listener != null) listener.onPad(buttons, lt, rt, lx, ly, rx, ry);
    }

    private void updateStick(int ctl, float x, float y) {
        float baseX = ctl == C_LSTICK ? lBaseX : rBaseX;
        float baseY = ctl == C_LSTICK ? lBaseY : rBaseY;
        float range = mind * 0.14f;
        int nx = Math.round(clamp((x - baseX) / range) * 32767f);
        int ny = Math.round(clamp(-(y - baseY) / range) * 32767f);
        if (ctl == C_LSTICK) { lx = nx; ly = ny; } else { rx = nx; ry = ny; }
    }

    private static float clamp(float v) {
        return v < -1f ? -1f : v > 1f ? 1f : v;
    }

    @Override
    public boolean onTouchEvent(MotionEvent ev) {
        int idx = ev.getActionIndex();
        int pid = ev.getPointerId(idx);
        float x = ev.getX(idx), y = ev.getY(idx);
        switch (ev.getActionMasked()) {
            case MotionEvent.ACTION_DOWN:
            case MotionEvent.ACTION_POINTER_DOWN: {
                for (int i = 0; i < btns.length; i++) {
                    if (hit(btns[i], x, y)) {
                        assign.put(pid, C_BTN << 16 | i);
                        btns[i].held = true;
                        applyBtn(i, true);
                        emit();
                        return true;
                    }
                }
                int ctl = stickZone(x, y);
                if (ctl == C_LSTICK && lOwner < 0) {
                    lOwner = pid; lBaseX = x; lBaseY = y;
                    assign.put(pid, C_LSTICK);
                    return true;
                }
                if (ctl == C_RSTICK && rOwner < 0) {
                    rOwner = pid; rBaseX = x; rBaseY = y;
                    assign.put(pid, C_RSTICK);
                    return true;
                }
                return false;
            }
            case MotionEvent.ACTION_MOVE: {
                boolean used = false;
                for (int i = 0; i < ev.getPointerCount(); i++) {
                    int p = ev.getPointerId(i);
                    Integer a = assign.get(p);
                    if (a == null) continue;
                    int kind = a >> 16 == 0 ? a : C_BTN;
                    if (a == C_LSTICK || a == C_RSTICK) {
                        updateStick(a, ev.getX(i), ev.getY(i));
                        used = true;
                    } else if (kind == C_BTN) {
                        btns[a & 0xffff].held = true;
                        used = true;
                    }
                }
                if (used) { emit(); return true; }
                return false;
            }
            case MotionEvent.ACTION_UP:
            case MotionEvent.ACTION_POINTER_UP:
            case MotionEvent.ACTION_CANCEL: {
                Integer a = assign.get(pid);
                if (a == null) return false;
                assign.delete(pid);
                if (a == C_LSTICK) {
                    lOwner = -1; lBaseX = lBaseY = -1; lx = ly = 0;
                } else if (a == C_RSTICK) {
                    rOwner = -1; rBaseX = rBaseY = -1; rx = ry = 0;
                } else {
                    btns[a & 0xffff].held = false;
                    applyBtn(a & 0xffff, false);
                }
                emit();
                return true;
            }
        }
        return true;
    }

    private void applyBtn(int i, boolean down) {
        if (i == 0) { lt = down ? 255 : 0; return; }
        if (i == 1) { rt = down ? 255 : 0; return; }
        int bit = btns[i].bit;
        buttons = down ? buttons | bit : buttons & ~bit;
    }

    @Override
    protected void onDraw(Canvas c) {
        // Idle stick-zone hints so users can find the floating sticks.
        drawIdleStickHint(c, 0.21f * w, 0.72f * h, lBaseX >= 0);
        drawIdleStickHint(c, 0.79f * w, 0.72f * h, rBaseX >= 0);

        // Shoulder/buttons.
        for (Btn b : btns) {
            fill.setColor(b.held ? C_FILL_HELD : C_FILL_IDLE);
            stroke.setColor(b.held ? C_STROKE_HELD : C_STROKE_IDLE);
            if (b.round) {
                c.drawCircle(b.cx, b.cy, b.r, fill);
                stroke.setColor(b.held ? C_STROKE_HELD : b.accent);
                c.drawCircle(b.cx, b.cy, b.r, stroke);
                text.setColor(b.held ? Color.WHITE : b.accent);
                c.drawText(b.label, b.cx, b.cy + b.r * 0.36f, text);
            } else {
                c.drawRoundRect(b.rect, 14, 14, fill);
                c.drawRoundRect(b.rect, 14, 14, stroke);
                text.setColor(b.held ? Color.WHITE : b.accent);
                c.drawText(b.label, b.rect.centerX(),
                        b.rect.centerY() + b.rect.height() * 0.18f, text);
            }
        }
        text.setColor(Color.WHITE);

        // Sticks — drawn while a finger owns them (floating base).
        drawStick(c, lBaseX, lBaseY, lx, ly);
        drawStick(c, rBaseX, rBaseY, rx, ry);
    }

    private void drawIdleStickHint(Canvas c, float cx, float cy, boolean owned) {
        if (owned) return;
        float r = mind * 0.14f;
        fill.setColor(C_STICK_ZONE);
        c.drawCircle(cx, cy, r, fill);
        stroke.setColor(C_STICK_ZONE);
        c.drawCircle(cx, cy, r, stroke);
        fill.setColor(C_STICK_ZONE);
        c.drawCircle(cx, cy, mind * 0.05f, fill);
    }

    private void drawStick(Canvas c, float bx, float by, int sx, int sy) {
        if (bx < 0) return;
        float range = mind * 0.14f, knob = mind * 0.055f;
        fill.setColor(C_STICK_BASE);
        c.drawCircle(bx, by, range, fill);
        stroke.setColor(C_STICK_RING);
        c.drawCircle(bx, by, range, stroke);
        float kx = bx + sx / 32767f * range, ky = by - sy / 32767f * range;
        fill.setColor(C_STICK_KNOB);
        c.drawCircle(kx, ky, knob, fill);
        stroke.setColor(C_STROKE_HELD);
        c.drawCircle(kx, ky, knob, stroke);
    }
}
