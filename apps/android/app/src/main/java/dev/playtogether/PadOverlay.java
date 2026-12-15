package dev.playtogether;

import android.content.Context;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.graphics.Canvas;
import android.graphics.Paint;
import android.graphics.RectF;
import android.util.SparseArray;
import android.view.MotionEvent;
import android.view.View;

/**
 * On-screen gamepad drawn with CC0 "Xelu Controller Prompts" assets
 * (public domain — thoseawesomeguys.com/prompts), the same prompt set
 * used by most emulator overlays. Feeds whole-state XInput reports
 * through the listener; the host maps them onto a virtual Xbox 360 pad
 * (ViGEm). Touches that land outside every control return false so the
 * video view underneath still gets plain mouse touches.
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

    private static final int C_NONE = 0, C_LSTICK = 1, C_RSTICK = 2, C_BTN = 3, C_DPAD = 4;

    private static final int C_FILL_IDLE = 0x28101824;
    private static final int C_FILL_HELD = 0xA0384656;
    private static final int C_STICK_ZONE = 0x18FFFFFF;
    private static final int C_STICK_RING = 0x60FFFFFF;

    private final Paint fill = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final Paint stroke = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final Paint img = new Paint(Paint.ANTI_ALIAS_FLAG | Paint.FILTER_BITMAP_FLAG);
    private Listener listener;

    // Whole pad state.
    private int buttons, lt, rt, lx, ly, rx, ry;

    // Per-pointer assignment: pointerId -> control kind; buttons/dpad
    // pack an index as kind<<16 | idx.
    private final SparseArray<Integer> assign = new SparseArray<>();

    // Floating-stick bases; -1 while no finger owns the stick.
    private float lBaseX = -1, lBaseY = -1, rBaseX = -1, rBaseY = -1;
    private int lOwner = -1, rOwner = -1;

    // Button-art templates — same XInput wiring, different prompt skin.
    public static final int TPL_XBOX = 0, TPL_PS = 1;

    // Icon keys — resolved to a Bitmap per template by iconFor().
    private static final int IC_LT = 0, IC_RT = 1, IC_LB = 2, IC_RB = 3,
            IC_BACK = 4, IC_L3 = 5, IC_R3 = 6, IC_START = 7,
            IC_Y = 8, IC_X = 9, IC_B = 10, IC_A = 11;

    private int template = TPL_XBOX;

    private static class Btn {
        RectF rect;         // hit region
        RectF iconRect;     // icon draw region (centered inside rect)
        int bit;            // XInput bit, 0 = analog trigger
        int key;            // IC_* — re-resolved when the template swaps
        boolean trigger;    // index 0/1 drive lt/rt
        boolean held;
        Bitmap bmp;
    }
    private final Btn[] btns = new Btn[12];
    private final Bitmap bmpDpad;
    private final Bitmap bmpLStick, bmpRStick;
    private final RectF dpadZone = new RectF();  // whole cross; quadrant decides bit
    private int dpadBits = 0;
    private int w, h, mind;

    private Bitmap res(int id) {
        return BitmapFactory.decodeResource(getResources(), id);
    }

    public PadOverlay(Context ctx) {
        super(ctx);
        fill.setStyle(Paint.Style.FILL);
        stroke.setStyle(Paint.Style.STROKE);
        bmpDpad = res(R.drawable.pad_dpad);
        bmpLStick = res(R.drawable.pad_lstick);
        bmpRStick = res(R.drawable.pad_rstick);
        for (int i = 0; i < btns.length; i++) btns[i] = new Btn();
    }

    public void setListener(Listener l) { listener = l; }

    /** Swap the prompt skin (TPL_XBOX / TPL_PS); wiring stays XInput. */
    public void setTemplate(int t) {
        if (t == template) return;
        template = t;
        for (Btn b : btns)
            if (b.rect != null) b.bmp = iconFor(b.key);
        postInvalidate();
    }

    private void btn(int i, float l, float t, float r, float b, int key,
                     int bit, boolean trigger) {
        Btn btn = btns[i];
        btn.rect = new RectF(l * w, t * h, r * w, b * h);
        // Icon keeps its square aspect centered in the hit region.
        float iw = Math.min(btn.rect.width(), btn.rect.height());
        btn.iconRect = new RectF(0, 0, iw, iw);
        btn.iconRect.offset(btn.rect.centerX() - iw / 2, btn.rect.centerY() - iw / 2);
        btn.bit = bit;
        btn.key = key;
        btn.trigger = trigger;
        btn.bmp = iconFor(key);
    }

    private Bitmap iconFor(int key) {
        if (template == TPL_PS) return psIcon(key);
        return res(xboxRes(key));
    }

    private static int xboxRes(int key) {
        switch (key) {
            case IC_LT: return R.drawable.pad_lt;
            case IC_RT: return R.drawable.pad_rt;
            case IC_LB: return R.drawable.pad_lb;
            case IC_RB: return R.drawable.pad_rb;
            case IC_BACK: return R.drawable.pad_back;
            case IC_L3: return R.drawable.pad_l3;
            case IC_R3: return R.drawable.pad_r3;
            case IC_START: return R.drawable.pad_start;
            case IC_Y: return R.drawable.pad_y;
            case IC_X: return R.drawable.pad_x;
            case IC_B: return R.drawable.pad_b;
            default: return R.drawable.pad_a;
        }
    }

    // ---- PlayStation prompts, drawn to a bitmap --------------------
    // Face keys are the classic colored outlines; shoulders/meta are
    // white text labels (L1/L2/R1/R2, SELECT, START).

    private Bitmap psIcon(int key) {
        switch (key) {
            case IC_A: return psShape(0xFF3B82F6, 'x');   // cross, blue
            case IC_B: return psShape(0xFFEF5350, 'o');   // circle, red
            case IC_X: return psShape(0xFFEC6FA8, 's');   // square, pink
            case IC_Y: return psShape(0xFF4ADE80, 't');   // triangle, green
            case IC_LT: return psText("L2");
            case IC_RT: return psText("R2");
            case IC_LB: return psText("L1");
            case IC_RB: return psText("R1");
            case IC_BACK: return psText("SELECT");
            case IC_START: return psText("START");
            case IC_L3: return psText("L3");
            default: return psText("R3");
        }
    }

    private Bitmap psShape(int color, char shape) {
        int s = 128;
        Bitmap bmp = Bitmap.createBitmap(s, s, Bitmap.Config.ARGB_8888);
        Canvas c = new Canvas(bmp);
        Paint p = new Paint(Paint.ANTI_ALIAS_FLAG);
        p.setColor(color);
        p.setStyle(Paint.Style.STROKE);
        p.setStrokeWidth(s * 0.11f);
        p.setStrokeCap(Paint.Cap.ROUND);
        p.setStrokeJoin(Paint.Join.ROUND);
        float lo = s * 0.28f, hi = s * 0.72f, mid = s * 0.5f;
        switch (shape) {
            case 'x':
                c.drawLine(lo, lo, hi, hi, p);
                c.drawLine(lo, hi, hi, lo, p);
                break;
            case 'o':
                c.drawCircle(mid, mid, (hi - lo) / 2f, p);
                break;
            case 's':
                c.drawRect(lo, lo, hi, hi, p);
                break;
            default: // 't'
                android.graphics.Path tri = new android.graphics.Path();
                tri.moveTo(mid, lo);
                tri.lineTo(hi, hi);
                tri.lineTo(lo, hi);
                tri.close();
                c.drawPath(tri, p);
        }
        return bmp;
    }

    private Bitmap psText(String s) {
        int size = 128;
        Bitmap bmp = Bitmap.createBitmap(size, size, Bitmap.Config.ARGB_8888);
        Canvas c = new Canvas(bmp);
        Paint p = new Paint(Paint.ANTI_ALIAS_FLAG);
        p.setColor(0xFFFFFFFF);
        p.setTextAlign(Paint.Align.CENTER);
        p.setTypeface(android.graphics.Typeface.DEFAULT_BOLD);
        float ts = size * 0.30f;
        p.setTextSize(ts);
        while (p.measureText(s) > size * 0.92f) {
            ts *= 0.88f;
            p.setTextSize(ts);
        }
        float y = size / 2f - (p.descent() + p.ascent()) / 2f;
        c.drawText(s, size / 2f, y, p);
        return bmp;
    }

    @Override
    protected void onSizeChanged(int nw, int nh, int ow, int oh) {
        w = nw; h = nh; mind = Math.min(w, h);
        stroke.setStrokeWidth(Math.max(2f, mind * 0.005f));
        // Shoulder triggers + bumpers.
        btn(0, 0.005f, 0.005f, 0.175f, 0.105f, IC_LT, 0, true);
        btn(1, 0.825f, 0.005f, 0.995f, 0.105f, IC_RT, 0, true);
        btn(2, 0.005f, 0.115f, 0.135f, 0.215f, IC_LB, B_L1, false);
        btn(3, 0.865f, 0.115f, 0.995f, 0.215f, IC_RB, B_R1, false);
        // Meta row: back, l3, r3, start.
        btn(4, 0.355f, 0.02f, 0.425f, 0.13f, IC_BACK, B_BACK, false);
        btn(5, 0.435f, 0.03f, 0.495f, 0.125f, IC_L3, B_LTHUMB, false);
        btn(6, 0.505f, 0.03f, 0.565f, 0.125f, IC_R3, B_RTHUMB, false);
        btn(7, 0.575f, 0.02f, 0.645f, 0.13f, IC_START, B_START, false);
        // ABXY diamond, right-center.
        btn(8, 0.815f, 0.26f, 0.885f, 0.36f, IC_Y, B_Y, false);
        btn(9, 0.735f, 0.35f, 0.805f, 0.45f, IC_X, B_X, false);
        btn(10, 0.895f, 0.35f, 0.965f, 0.45f, IC_B, B_B, false);
        btn(11, 0.815f, 0.44f, 0.885f, 0.54f, IC_A, B_A, false);
        // D-pad cross, left-center — one zone, 4 direction quadrants.
        dpadZone.set(0.045f * w, 0.27f * h, 0.045f * w + 0.22f * h, 0.49f * h);
    }

    /** D-pad direction bits for a point inside the cross zone. */
    private int dpadBitsAt(float x, float y) {
        float cx = dpadZone.centerX(), cy = dpadZone.centerY();
        float dx = x - cx, dy = y - cy;
        int bits = 0;
        float dead = dpadZone.width() * 0.10f; // small dead center
        if (dy < -dead) bits |= B_UP;
        if (dy > dead) bits |= B_DOWN;
        if (dx < -dead) bits |= B_LEFT;
        if (dx > dead) bits |= B_RIGHT;
        return bits;
    }

    private int stickZone(float x, float y) {
        // Bottom quadrants own the floating sticks.
        if (y > 0.45f * h) {
            if (x < 0.42f * w) return C_LSTICK;
            if (x > 0.58f * w) return C_RSTICK;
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

    private void applyBtn(int i, boolean down) {
        Btn b = btns[i];
        if (b.trigger) {
            if (i == 0) lt = down ? 255 : 0; else rt = down ? 255 : 0;
            return;
        }
        buttons = down ? buttons | b.bit : buttons & ~b.bit;
    }

    private void applyDpad(int newBits) {
        buttons = (buttons & ~(B_UP | B_DOWN | B_LEFT | B_RIGHT)) | newBits;
        dpadBits = newBits;
    }

    @Override
    public boolean onTouchEvent(MotionEvent ev) {
        int idx = ev.getActionIndex();
        int pid = ev.getPointerId(idx);
        float x = ev.getX(idx), y = ev.getY(idx);
        switch (ev.getActionMasked()) {
            case MotionEvent.ACTION_DOWN:
            case MotionEvent.ACTION_POINTER_DOWN: {
                for (int i = 0; i < 12; i++) {
                    if (btns[i].rect != null && btns[i].rect.contains(x, y)) {
                        assign.put(pid, C_BTN << 16 | i);
                        btns[i].held = true;
                        applyBtn(i, true);
                        emit();
                        return true;
                    }
                }
                if (dpadZone.contains(x, y)) {
                    assign.put(pid, C_DPAD);
                    applyDpad(dpadBitsAt(x, y));
                    emit();
                    return true;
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
                    if (a == C_LSTICK || a == C_RSTICK) {
                        updateStick(a, ev.getX(i), ev.getY(i));
                        used = true;
                    } else if (a == C_DPAD) {
                        applyDpad(dpadBitsAt(ev.getX(i), ev.getY(i)));
                        used = true;
                    } else if (a >> 16 == C_BTN) {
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
                } else if (a == C_DPAD) {
                    applyDpad(0);
                } else {
                    int i = a & 0xffff;
                    btns[i].held = false;
                    applyBtn(i, false);
                }
                emit();
                return true;
            }
        }
        return true;
    }

    @Override
    protected void onDraw(Canvas c) {
        // Idle stick-zone hints so users can find the floating sticks.
        drawIdleStickHint(c, 0.21f * w, 0.75f * h, lBaseX >= 0, bmpLStick);
        drawIdleStickHint(c, 0.79f * w, 0.75f * h, rBaseX >= 0, bmpRStick);

        // Buttons — dark disc backdrop + white prompt icon; held = lit.
        for (int i = 0; i < 12; i++) {
            Btn b = btns[i];
            if (b.bmp == null) continue;
            fill.setColor(b.held ? C_FILL_HELD : C_FILL_IDLE);
            float r = b.iconRect.width() * (b.held ? 0.62f : 0.58f);
            c.drawCircle(b.iconRect.centerX(), b.iconRect.centerY(), r, fill);
            img.setAlpha(b.held ? 255 : 215);
            c.drawBitmap(b.bmp, null, b.iconRect, img);
        }

        // D-pad: cross image + per-direction held glow.
        fill.setColor(dpadBits != 0 ? C_FILL_HELD : C_FILL_IDLE);
        c.drawCircle(dpadZone.centerX(), dpadZone.centerY(),
                dpadZone.width() * 0.5f, fill);
        img.setAlpha(215);
        c.drawBitmap(bmpDpad, null, dpadZone, img);
        if (dpadBits != 0) {
            // Highlight the held quadrant with an accent wedge.
            fill.setColor(0x804C8DFF);
            float cx = dpadZone.centerX(), cy = dpadZone.centerY(),
                    r = dpadZone.width() * 0.44f;
            if ((dpadBits & B_UP) != 0)
                c.drawCircle(cx, cy - r * 0.5f, r * 0.28f, fill);
            if ((dpadBits & B_DOWN) != 0)
                c.drawCircle(cx, cy + r * 0.5f, r * 0.28f, fill);
            if ((dpadBits & B_LEFT) != 0)
                c.drawCircle(cx - r * 0.5f, cy, r * 0.28f, fill);
            if ((dpadBits & B_RIGHT) != 0)
                c.drawCircle(cx + r * 0.5f, cy, r * 0.28f, fill);
        }

        // Sticks — prompt icon knob on a floating base.
        drawStick(c, lBaseX, lBaseY, lx, ly, bmpLStick);
        drawStick(c, rBaseX, rBaseY, rx, ry, bmpRStick);
    }

    private void drawIdleStickHint(Canvas c, float cx, float cy, boolean owned,
                                   Bitmap icon) {
        if (owned) return;
        float r = mind * 0.14f;
        fill.setColor(C_STICK_ZONE);
        c.drawCircle(cx, cy, r, fill);
        stroke.setColor(C_STICK_ZONE);
        c.drawCircle(cx, cy, r, stroke);
        img.setAlpha(90);
        float iw = r * 1.2f;
        c.drawBitmap(icon, null,
                new RectF(cx - iw / 2, cy - iw / 2, cx + iw / 2, cy + iw / 2), img);
        img.setAlpha(255);
    }

    private void drawStick(Canvas c, float bx, float by, int sx, int sy,
                           Bitmap icon) {
        if (bx < 0) return;
        float range = mind * 0.14f, knob = mind * 0.065f;
        fill.setColor(C_STICK_ZONE);
        c.drawCircle(bx, by, range, fill);
        stroke.setColor(C_STICK_RING);
        c.drawCircle(bx, by, range, stroke);
        float kx = bx + sx / 32767f * range, ky = by - sy / 32767f * range;
        fill.setColor(0x60101824);
        c.drawCircle(kx, ky, knob * 1.15f, fill);
        img.setAlpha(255);
        c.drawBitmap(icon, null,
                new RectF(kx - knob, ky - knob, kx + knob, ky + knob), img);
    }
}
