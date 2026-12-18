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

import org.json.JSONArray;
import org.json.JSONObject;

/**
 * On-screen gamepad drawn with CC0 "Xelu Controller Prompts" assets
 * (public domain — thoseawesomeguys.com/prompts). Feeds whole-state
 * XInput reports through the listener; the host maps them onto a
 * virtual Xbox 360 pad (ViGEm).
 *
 * Every control's position, scale, and the pad's overall opacity are
 * user-editable (see setEditing) and persist as JSON. Button actions
 * are remappable — the icon follows whatever XInput bit it sends.
 * Touches outside every control return false so the video view still
 * gets plain mouse touches.
 */
public class PadOverlay extends View {

    public interface Listener {
        void onPad(int buttons, int lt, int rt, int lx, int ly, int rx, int ry);
    }

    /** Edit-mode hook: lets the activity enable/disable toolbar bits. */
    public interface EditListener {
        void onSelect(int ctl, boolean remappable);
    }

    // XInput button bits — same layout as MainActivity/host injector.
    static final int B_UP = 0x0001, B_DOWN = 0x0002, B_LEFT = 0x0004, B_RIGHT = 0x0008,
            B_START = 0x0010, B_BACK = 0x0020, B_LTHUMB = 0x0040, B_RTHUMB = 0x0080,
            B_L1 = 0x0100, B_R1 = 0x0200, B_A = 0x1000, B_B = 0x2000,
            B_X = 0x4000, B_Y = 0x8000;

    // Actions a button slot can be remapped to (index into ACTIONS).
    static final String[] ACTION_NAMES = {
            "A", "B", "X", "Y", "L1", "R1", "L3", "R3", "START", "BACK"};
    static final int[] ACTION_BITS = {
            B_A, B_B, B_X, B_Y, B_L1, B_R1, B_LTHUMB, B_RTHUMB, B_START, B_BACK};

    private static final int C_NONE = 0, C_LSTICK = 1, C_RSTICK = 2, C_BTN = 3, C_DPAD = 4;

    // Control slots: 0..11 buttons, then dpad + the two sticks.
    static final int CTL_DPAD = 12, CTL_LSTICK = 13, CTL_RSTICK = 14, CTL_COUNT = 15;

    // Prompt skins; Nintendo also repositions the face diamond.
    public static final int TPL_XBOX = 0, TPL_PS = 1, TPL_NINTENDO = 2;

    // Icon keys — resolved to a Bitmap per template by iconFor().
    private static final int IC_LT = 0, IC_RT = 1, IC_LB = 2, IC_RB = 3,
            IC_BACK = 4, IC_L3 = 5, IC_R3 = 6, IC_START = 7,
            IC_Y = 8, IC_X = 9, IC_B = 10, IC_A = 11;

    private static final int C_FILL_IDLE = 0x28101824;
    private static final int C_FILL_HELD = 0xA0384656;
    private static final int C_STICK_ZONE = 0x18FFFFFF;
    private static final int C_STICK_RING = 0x60FFFFFF;
    private static final int C_SEL = 0x804C8DFF;

    private final Paint fill = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final Paint stroke = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final Paint img = new Paint(Paint.ANTI_ALIAS_FLAG | Paint.FILTER_BITMAP_FLAG);
    private Listener listener;
    private EditListener editListener;

    private int buttons, lt, rt, lx, ly, rx, ry;
    private final SparseArray<Integer> assign = new SparseArray<>();
    private int lOwner = -1, rOwner = -1;
    private int dpadBits = 0;

    /** Button slots: action key, sent bit, held state, icon. */
    private static class Btn {
        int key;
        int bit;
        boolean trigger;
        boolean held;
        Bitmap bmp;
    }
    private final Btn[] btns = new Btn[12];

    // Default geometry per slot: cx/cy as fraction of (w,h), size as
    // fraction of min(w,h) — hit region + icon are square.
    private static final float[][] DEF = {
            {0.09f, 0.06f, 0.17f},   // 0 LT
            {0.91f, 0.06f, 0.17f},   // 1 RT
            {0.07f, 0.17f, 0.15f},   // 2 LB
            {0.93f, 0.17f, 0.15f},   // 3 RB
            {0.39f, 0.075f, 0.11f},  // 4 BACK
            {0.465f, 0.0775f, 0.10f},// 5 L3
            {0.535f, 0.0775f, 0.10f},// 6 R3
            {0.61f, 0.075f, 0.11f},  // 7 START
            {0.85f, 0.31f, 0.11f},   // 8 top face
            {0.77f, 0.40f, 0.11f},   // 9 left face
            {0.93f, 0.40f, 0.11f},   // 10 right face
            {0.85f, 0.49f, 0.11f},   // 11 bottom face
            {0.155f, 0.38f, 0.26f},  // 12 dpad
            {0.21f, 0.75f, 0.30f},   // 13 lstick
            {0.79f, 0.75f, 0.30f},   // 14 rstick
    };

    // Face-diamond action placement per template — Nintendo mirrors
    // Xbox: its X is top, A right, B bottom, Y left.
    private static final int[][] FACE_KEYS = {
            {IC_Y, IC_X, IC_B, IC_A},   // xbox: top,left,right,bottom
            {IC_Y, IC_X, IC_B, IC_A},   // ps: same layout
            {IC_X, IC_Y, IC_A, IC_B},   // nintendo diamond
    };
    private static final int[][] FACE_BITS = {
            {B_Y, B_X, B_B, B_A},
            {B_Y, B_X, B_B, B_A},
            {B_X, B_Y, B_A, B_B},
    };

    private int template = TPL_XBOX;

    // Custom layout: per-slot center offset (fraction of w/h) + scale.
    private final float[] dx = new float[CTL_COUNT];
    private final float[] dy = new float[CTL_COUNT];
    private final float[] sc = new float[CTL_COUNT];
    private float alpha = 1f;
    private boolean editing;
    private int selected = -1;

    private int w, h, mind;
    private Bitmap bmpDpad, bmpLStick, bmpRStick;

    @Override
    protected void onSizeChanged(int nw, int nh, int ow, int oh) {
        w = nw; h = nh; mind = Math.min(nw, nh);
    }

    private Bitmap res(int id) {
        return BitmapFactory.decodeResource(getResources(), id);
    }

    public PadOverlay(Context ctx) {
        super(ctx);
        fill.setStyle(Paint.Style.FILL);
        stroke.setStyle(Paint.Style.STROKE);
        for (int i = 0; i < btns.length; i++) btns[i] = new Btn();
        java.util.Arrays.fill(sc, 1f);
        applySkin();
    }

    public void setListener(Listener l) { listener = l; }
    public void setEditListener(EditListener l) { editListener = l; }

    /** Swap the prompt skin; face-button slots follow that pad's
     * diamond and reset to its defaults. */
    public void setTemplate(int t) {
        if (t == template) return;
        template = t;
        applySkin();
        // Custom positions for the face keys belong to the old layout —
        // snapping the diamond keeps the skin consistent.
        for (int i = 8; i <= 11; i++) { dx[i] = dy[i] = 0; sc[i] = 1f; }
        postInvalidate();
    }

    public boolean isEditing() { return editing; }

    /** Let go of everything: a cancelled gesture, a hidden overlay or a
     * lost window must not leave buttons or sticks held on the host. */
    private void releaseAll() {
        boolean any = assign.size() > 0 || buttons != 0 || lt != 0 || rt != 0
                || lx != 0 || ly != 0 || rx != 0 || ry != 0;
        assign.clear();
        buttons = 0; lt = rt = lx = ly = rx = ry = 0;
        dpadBits = 0;
        lOwner = rOwner = -1;
        for (Btn b : btns) b.held = false;
        if (any && !editing) emit();
        else postInvalidate();
    }

    @Override
    protected void onVisibilityChanged(View changed, int visibility) {
        super.onVisibilityChanged(changed, visibility);
        if (visibility != View.VISIBLE) releaseAll();
    }

    @Override
    protected void onDetachedFromWindow() {
        releaseAll();
        super.onDetachedFromWindow();
    }

    public void setEditing(boolean e) {
        editing = e;
        selected = -1;
        assign.clear();
        buttons = 0; lt = rt = lx = ly = rx = ry = 0;
        dpadBits = 0;
        lOwner = rOwner = -1;
        for (Btn b : btns) b.held = false;
        postInvalidate();
        if (e && editListener != null) editListener.onSelect(-1, false);
    }

    // ---- layout persistence -----------------------------------------

    /** JSON: {"alpha":0.9,"ctl":[[dx,dy,sc],...15],"map":[bit,...12]}. */
    public String serialize() {
        try {
            JSONObject o = new JSONObject();
            o.put("v", 1);
            o.put("alpha", (double) alpha);
            JSONArray c = new JSONArray();
            for (int i = 0; i < CTL_COUNT; i++)
                c.put(new JSONArray()
                        .put((double) dx[i]).put((double) dy[i]).put((double) sc[i]));
            o.put("ctl", c);
            JSONArray m = new JSONArray();
            for (Btn b : btns) m.put(b.bit);
            o.put("map", m);
            return o.toString();
        } catch (org.json.JSONException e) {
            return "";
        }
    }

    public void restore(String json) {
        try {
            JSONObject o = new JSONObject(json);
            alpha = (float) o.optDouble("alpha", 1.0);
            JSONArray c = o.optJSONArray("ctl");
            if (c != null) {
                for (int i = 0; i < CTL_COUNT && i < c.length(); i++) {
                    JSONArray p = c.optJSONArray(i);
                    if (p == null) continue;
                    dx[i] = (float) p.optDouble(0, 0);
                    dy[i] = (float) p.optDouble(1, 0);
                    sc[i] = (float) p.optDouble(2, 1);
                }
            }
            JSONArray m = o.optJSONArray("map");
            if (m != null) {
                for (int i = 0; i < btns.length && i < m.length(); i++) {
                    if (btns[i].trigger) continue; // LT/RT keep identity
                    btns[i].bit = m.optInt(i, btns[i].bit);
                    btns[i].key = keyForBit(btns[i].bit);
                    btns[i].bmp = iconFor(btns[i].key);
                }
            }
        } catch (org.json.JSONException ignored) {
        }
        postInvalidate();
    }

    // ---- edit-mode operations ----------------------------------------

    public int selected() { return selected; }

    /** true when the selected control accepts an action remap. */
    public boolean selectedRemappable() {
        return selected >= 0 && selected < 12 && !btns[selected].trigger;
    }

    /** Scale the selected control; pass it through EditListener refresh. */
    public void nudgeSelected(float factor) {
        if (selected < 0) return;
        sc[selected] = Math.max(0.5f, Math.min(2.5f, sc[selected] * factor));
        postInvalidate();
    }

    /** 0.2..1.0 opacity for the whole pad. */
    public void setPadAlpha(float a) {
        alpha = Math.max(0.2f, Math.min(1f, a));
        postInvalidate();
    }
    public float padAlpha() { return alpha; }

    /** Current action index (ACTION_NAMES) of the selected button. */
    public int selectedAction() {
        if (!selectedRemappable()) return -1;
        for (int i = 0; i < ACTION_BITS.length; i++)
            if (ACTION_BITS[i] == btns[selected].bit) return i;
        return -1;
    }

    /** Point the selected button at another action — icon follows. */
    public void remapSelected(int actionIdx) {
        if (!selectedRemappable()) return;
        Btn b = btns[selected];
        b.bit = ACTION_BITS[actionIdx];
        b.key = keyForBit(b.bit);
        b.bmp = iconFor(b.key);
        postInvalidate();
    }

    public void resetLayout() {
        java.util.Arrays.fill(dx, 0);
        java.util.Arrays.fill(dy, 0);
        java.util.Arrays.fill(sc, 1f);
        alpha = 1f;
        applySkin();
        selected = -1;
        postInvalidate();
    }

    // ---- templates ----------------------------------------------------

    private void applySkin() {
        boolean ps = template == TPL_PS;
        boolean sw = template == TPL_NINTENDO;
        bmpDpad = res(sw ? R.drawable.pad_sw_dpad
                : ps ? R.drawable.pad_ps_dpad : R.drawable.pad_dpad);
        bmpLStick = res(sw ? R.drawable.pad_sw_lstick
                : ps ? R.drawable.pad_ps_lstick : R.drawable.pad_lstick);
        bmpRStick = res(sw ? R.drawable.pad_sw_rstick
                : ps ? R.drawable.pad_ps_rstick : R.drawable.pad_rstick);
        // Shoulders + meta row — same across templates (icons differ).
        int[] keys = {IC_LT, IC_RT, IC_LB, IC_RB, IC_BACK, IC_L3, IC_R3, IC_START};
        int[] bits = {0, 0, B_L1, B_R1, B_BACK, B_LTHUMB, B_RTHUMB, B_START};
        for (int i = 0; i < 8; i++) {
            btns[i].key = keys[i];
            btns[i].bit = bits[i];
            btns[i].trigger = i < 2;
            btns[i].bmp = iconFor(keys[i]);
        }
        // Face diamond per template.
        for (int i = 0; i < 4; i++) {
            btns[8 + i].key = FACE_KEYS[template][i];
            btns[8 + i].bit = FACE_BITS[template][i];
            btns[8 + i].trigger = false;
            btns[8 + i].bmp = iconFor(FACE_KEYS[template][i]);
        }
    }

    private static int keyForBit(int bit) {
        switch (bit) {
            case B_A: return IC_A;
            case B_B: return IC_B;
            case B_X: return IC_X;
            case B_Y: return IC_Y;
            case B_L1: return IC_LB;
            case B_R1: return IC_RB;
            case B_LTHUMB: return IC_L3;
            case B_RTHUMB: return IC_R3;
            case B_START: return IC_START;
            default: return IC_BACK;
        }
    }

    private Bitmap iconFor(int key) {
        int id;
        if (template == TPL_PS) id = psRes(key);
        else if (template == TPL_NINTENDO) id = swRes(key);
        else id = xboxRes(key);
        return res(id);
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

    private static int psRes(int key) {
        switch (key) {
            case IC_LT: return R.drawable.pad_ps_l2;
            case IC_RT: return R.drawable.pad_ps_r2;
            case IC_LB: return R.drawable.pad_ps_l1;
            case IC_RB: return R.drawable.pad_ps_r1;
            case IC_BACK: return R.drawable.pad_ps_share;
            case IC_L3: return R.drawable.pad_ps_l3;
            case IC_R3: return R.drawable.pad_ps_r3;
            case IC_START: return R.drawable.pad_ps_options;
            case IC_Y: return R.drawable.pad_ps_triangle;
            case IC_X: return R.drawable.pad_ps_square;
            case IC_B: return R.drawable.pad_ps_circle;
            default: return R.drawable.pad_ps_cross;
        }
    }

    private static int swRes(int key) {
        switch (key) {
            case IC_LT: return R.drawable.pad_sw_zl;
            case IC_RT: return R.drawable.pad_sw_zr;
            case IC_LB: return R.drawable.pad_sw_l;
            case IC_RB: return R.drawable.pad_sw_r;
            case IC_BACK: return R.drawable.pad_sw_minus;
            case IC_L3: return R.drawable.pad_sw_l3;
            case IC_R3: return R.drawable.pad_sw_r3;
            case IC_START: return R.drawable.pad_sw_plus;
            case IC_Y: return R.drawable.pad_sw_y;
            case IC_X: return R.drawable.pad_sw_x;
            case IC_B: return R.drawable.pad_sw_b;
            default: return R.drawable.pad_sw_a;
        }
    }

    // ---- geometry ------------------------------------------------------

    /** Hit rect for a control: default geo + user offset/scale. */
    private RectF ctlRect(int i) {
        float[] d = DEF[i];
        float cx = (d[0] + dx[i]) * w, cy = (d[1] + dy[i]) * h;
        float r = d[2] * sc[i] * mind / 2f;
        return new RectF(cx - r, cy - r, cx + r, cy + r);
    }

    /** D-pad direction bits for a point inside the cross zone. */
    private int dpadBitsAt(float x, float y) {
        RectF z = ctlRect(CTL_DPAD);
        float cx = z.centerX(), cy = z.centerY();
        int bits = 0;
        float dead = z.width() * 0.10f;
        if (y - cy < -dead) bits |= B_UP;
        if (y - cy > dead) bits |= B_DOWN;
        if (x - cx < -dead) bits |= B_LEFT;
        if (x - cx > dead) bits |= B_RIGHT;
        return bits;
    }

    private int ctlAt(float x, float y) {
        for (int i = 0; i < 12; i++)
            if (ctlRect(i).contains(x, y)) return i;
        if (ctlRect(CTL_DPAD).contains(x, y)) return CTL_DPAD;
        if (ctlRect(CTL_LSTICK).contains(x, y)) return CTL_LSTICK;
        if (ctlRect(CTL_RSTICK).contains(x, y)) return CTL_RSTICK;
        return -1;
    }

    // ---- input ---------------------------------------------------------

    private void emit() {
        postInvalidate();
        if (listener != null) listener.onPad(buttons, lt, rt, lx, ly, rx, ry);
    }

    private void updateStick(int ctl, float x, float y) {
        RectF z = ctlRect(ctl);
        float range = z.width() * 0.5f;
        int nx = Math.round(clamp((x - z.centerX()) / range) * 32767f);
        int ny = Math.round(clamp(-(y - z.centerY()) / range) * 32767f);
        if (ctl == CTL_LSTICK) { lx = nx; ly = ny; } else { rx = nx; ry = ny; }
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

        if (editing) {
            switch (ev.getActionMasked()) {
                case MotionEvent.ACTION_DOWN:
                case MotionEvent.ACTION_POINTER_DOWN: {
                    int ctl = ctlAt(x, y);
                    if (ctl < 0) return false;
                    selected = ctl;
                    assign.put(pid, ctl | 0x10000);
                    postInvalidate();
                    if (editListener != null)
                        editListener.onSelect(ctl, selectedRemappable());
                    return true;
                }
                case MotionEvent.ACTION_MOVE: {
                    boolean used = false;
                    for (int i = 0; i < ev.getPointerCount(); i++) {
                        Integer a = assign.get(ev.getPointerId(i));
                        if (a == null || (a & 0x10000) == 0) continue;
                        int ctl = a & 0xffff;
                        dx[ctl] = clampedOffset(
                                ev.getX(i) / w, DEF[ctl][0]);
                        dy[ctl] = clampedOffset(
                                ev.getY(i) / h, DEF[ctl][1]);
                        used = true;
                    }
                    if (used) { postInvalidate(); return true; }
                    return false;
                }
                case MotionEvent.ACTION_CANCEL:
                    assign.clear();
                    return true;
                case MotionEvent.ACTION_UP:
                case MotionEvent.ACTION_POINTER_UP:
                    assign.delete(pid);
                    return true;
            }
            return true;
        }

        switch (ev.getActionMasked()) {
            case MotionEvent.ACTION_DOWN:
            case MotionEvent.ACTION_POINTER_DOWN: {
                int ctl = ctlAt(x, y);
                if (ctl < 0) return false;
                if (ctl < 12) {
                    assign.put(pid, C_BTN << 16 | ctl);
                    btns[ctl].held = true;
                    applyBtn(ctl, true);
                } else if (ctl == CTL_DPAD) {
                    assign.put(pid, C_DPAD);
                    applyDpad(dpadBitsAt(x, y));
                } else if (ctl == CTL_LSTICK && lOwner < 0) {
                    lOwner = pid;
                    assign.put(pid, C_LSTICK);
                    updateStick(CTL_LSTICK, x, y);
                } else if (ctl == CTL_RSTICK && rOwner < 0) {
                    rOwner = pid;
                    assign.put(pid, C_RSTICK);
                    updateStick(CTL_RSTICK, x, y);
                } else {
                    return false;
                }
                emit();
                return true;
            }
            case MotionEvent.ACTION_MOVE: {
                boolean used = false;
                for (int i = 0; i < ev.getPointerCount(); i++) {
                    int p = ev.getPointerId(i);
                    Integer a = assign.get(p);
                    if (a == null) continue;
                    if (a == C_LSTICK || a == C_RSTICK) {
                        int ctl = a == C_LSTICK ? CTL_LSTICK : CTL_RSTICK;
                        updateStick(ctl, ev.getX(i), ev.getY(i));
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
            case MotionEvent.ACTION_CANCEL:
                // Every pointer is cancelled at once (system gesture, palm
                // rejection) — releasing just `pid` would leave the rest
                // of the buttons stuck down.
                releaseAll();
                return true;
            case MotionEvent.ACTION_UP:
            case MotionEvent.ACTION_POINTER_UP: {
                Integer a = assign.get(pid);
                if (a == null) return false;
                assign.delete(pid);
                if (a == C_LSTICK) {
                    lOwner = -1; lx = ly = 0;
                } else if (a == C_RSTICK) {
                    rOwner = -1; rx = ry = 0;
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

    /** Drag offset clamped so the control's center stays on-screen. */
    private static float clampedOffset(float pos, float base) {
        return Math.max(0.03f, Math.min(0.97f, pos)) - base;
    }

    // ---- draw -----------------------------------------------------------

    @Override
    protected void onDraw(Canvas c) {
        int iconAlpha = (int) (215 * alpha);

        for (int i = 0; i < 12; i++) {
            Btn b = btns[i];
            if (b.bmp == null) continue;
            RectF r = ctlRect(i);
            RectF icon = new RectF();
            float iw = r.width();
            icon.set(r.centerX() - iw / 2, r.centerY() - iw / 2,
                    r.centerX() + iw / 2, r.centerY() + iw / 2);
            fill.setColor(b.held ? C_FILL_HELD : C_FILL_IDLE);
            c.drawCircle(icon.centerX(), icon.centerY(),
                    iw * (b.held ? 0.62f : 0.58f), fill);
            img.setAlpha(b.held ? (int) (255 * alpha) : iconAlpha);
            c.drawBitmap(b.bmp, null, icon, img);
            if (editing && selected == i) drawSel(c, icon);
        }

        // D-pad: cross image + per-direction held glow.
        RectF dz = ctlRect(CTL_DPAD);
        fill.setColor(dpadBits != 0 ? C_FILL_HELD : C_FILL_IDLE);
        c.drawCircle(dz.centerX(), dz.centerY(), dz.width() * 0.5f, fill);
        img.setAlpha(iconAlpha);
        c.drawBitmap(bmpDpad, null, dz, img);
        if (dpadBits != 0) {
            fill.setColor(0x804C8DFF);
            float cx = dz.centerX(), cy = dz.centerY(), r = dz.width() * 0.44f;
            if ((dpadBits & B_UP) != 0)
                c.drawCircle(cx, cy - r * 0.5f, r * 0.28f, fill);
            if ((dpadBits & B_DOWN) != 0)
                c.drawCircle(cx, cy + r * 0.5f, r * 0.28f, fill);
            if ((dpadBits & B_LEFT) != 0)
                c.drawCircle(cx - r * 0.5f, cy, r * 0.28f, fill);
            if ((dpadBits & B_RIGHT) != 0)
                c.drawCircle(cx + r * 0.5f, cy, r * 0.28f, fill);
        }
        if (editing && selected == CTL_DPAD) drawSel(c, dz);

        drawStick(c, CTL_LSTICK, lx, ly, bmpLStick);
        drawStick(c, CTL_RSTICK, rx, ry, bmpRStick);
    }

    private void drawSel(Canvas c, RectF r) {
        stroke.setColor(C_SEL);
        stroke.setStrokeWidth(Math.max(3f, mind * 0.006f));
        c.drawCircle(r.centerX(), r.centerY(), r.width() * 0.56f, stroke);
        stroke.setStrokeWidth(Math.max(2f, mind * 0.005f));
    }

    private void drawStick(Canvas c, int ctl, int sx, int sy, Bitmap icon) {
        RectF z = ctlRect(ctl);
        float cx = z.centerX(), cy = z.centerY(), r = z.width() * 0.5f;
        fill.setColor(C_STICK_ZONE);
        c.drawCircle(cx, cy, r, fill);
        stroke.setColor(editing && selected == ctl ? C_SEL : C_STICK_RING);
        c.drawCircle(cx, cy, r, stroke);
        float knob = mind * 0.065f;
        float kx = cx + sx / 32767f * r, ky = cy - sy / 32767f * r;
        fill.setColor(0x60101824);
        c.drawCircle(kx, ky, knob * 1.15f, fill);
        img.setAlpha((int) (220 * alpha));
        c.drawBitmap(icon, null,
                new RectF(kx - knob, ky - knob, kx + knob, ky + knob), img);
    }
}
