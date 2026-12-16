package dev.playtogether;

import android.content.Context;
import android.view.MotionEvent;
import android.view.View;

/**
 * Winlator-style mouse surface with two pointer modes:
 *
 *   REL (touchpad)  — finger deltas move the cursor, trackpad-style.
 *                     tap = left click, two-finger tap = right click,
 *                     two close fingers = scroll, two far fingers = drag.
 *   ABS (direct)    — the cursor jumps to the touch point; holding
 *                     touches = left button held, two-finger tap =
 *                     right click at that point.
 *
 * The caller wires the listener into PtNative; event math lives here.
 */
public class TouchPad extends View {

    public interface Listener {
        void moveRel(int dx, int dy);          // pixel deltas (REL mode)
        void moveAbs(float nx, float ny);      // normalized 0..65535 (ABS)
        void button(int btn, boolean down);    // 0=LMB 1=RMB 2=MMB
        void scroll(int dx, int dy);           // wheel notches
    }

    /** REL = relative/touchpad, ABS = absolute/direct-touch. */
    public static final int MODE_REL = 0, MODE_ABS = 1;

    private static final long TAP_MS = 200;
    private static final float TAP_TRAVEL = 14f;      // px
    private static final float ACCEL_THRESH = 6f;
    private static final float ACCEL = 1.5f;
    private static final float DRAG_SEPARATION = 350f; // px — far 2-finger = drag
    private static final int SCROLL_STEP = 40;         // px per wheel notch

    private Listener listener;
    private int mode = MODE_REL;

    // Visible sub-region of the host screen (normalized) — the video
    // view is zoomed to it, so ABS touches must be remapped into it.
    private float regL, regT, regR = 1f, regB = 1f;

    // Finger bookkeeping.
    private float downX, downY, lastX, lastY;
    private long downT;
    private boolean moved;                  // exceeded tap travel
    private boolean dragging;               // far-two-finger drag in REL
    private int scrollAcc;
    private float sepX, sepY;               // second-finger last pos
    private int primaryId = -1, secondId = -1;
    private boolean absHolding;             // ABS: finger down => LMB held
    private long twoFingerDownT;            // ABS 2-finger tap detection
    private float sepDownX, sepDownY;

    public TouchPad(Context ctx) { super(ctx); }

    public void setListener(Listener l) { listener = l; }
    public void setMode(int m) { mode = m; }
    public int getMode() { return mode; }

    /** Which part of the host screen is zoomed on-screen; ABS
     * coordinates are mapped through it so taps stay accurate. */
    public void setRegion(float l, float t, float r, float b) {
        regL = l; regT = t; regR = r; regB = b;
    }

    private void norm(float x, float y, float[] out) {
        float nx = x / Math.max(1, getWidth());
        float ny = y / Math.max(1, getHeight());
        out[0] = (regL + nx * (regR - regL)) * 65535f;
        out[1] = (regT + ny * (regB - regT)) * 65535f;
    }

    @Override
    public boolean onTouchEvent(MotionEvent ev) {
        if (listener == null) return true;
        int idx = ev.getActionIndex();
        int pid = ev.getPointerId(idx);
        float x = ev.getX(idx), y = ev.getY(idx);
        switch (ev.getActionMasked()) {
            case MotionEvent.ACTION_DOWN: {
                primaryId = pid; secondId = -1;
                downX = lastX = x; downY = lastY = y;
                downT = ev.getEventTime();
                moved = false; dragging = false; scrollAcc = 0;
                if (mode == MODE_ABS) {
                    float[] n = new float[2];
                    norm(x, y, n);
                    listener.moveAbs(n[0], n[1]);
                    listener.button(0, true);
                    absHolding = true;
                }
                return true;
            }
            case MotionEvent.ACTION_POINTER_DOWN: {
                if (ev.getPointerCount() == 2 && pid != primaryId) {
                    secondId = pid;
                    sepX = sepDownX = x; sepY = sepDownY = y;
                    twoFingerDownT = ev.getEventTime();
                    if (mode == MODE_ABS && absHolding) {
                        // Release LMB before evaluating the gesture.
                        listener.button(0, false);
                        absHolding = false;
                    }
                }
                return true;
            }
            case MotionEvent.ACTION_MOVE: {
                if (primaryId < 0) return true;
                int pi = ev.findPointerIndex(primaryId);
                if (pi < 0) return true;
                float px = ev.getX(pi), py = ev.getY(pi);
                if (Math.abs(px - downX) > TAP_TRAVEL ||
                        Math.abs(py - downY) > TAP_TRAVEL) {
                    moved = true;
                }
                float ddx = px - lastX, ddy = py - lastY;
                lastX = px; lastY = py;

                if (secondId >= 0) {
                    int si = ev.findPointerIndex(secondId);
                    if (si >= 0) {
                        float sx = ev.getX(si), sy = ev.getY(si);
                        float sep = (float) Math.hypot(sx - px, sy - py);
                        float sepDown = (float) Math.hypot(sepDownX - downX,
                                sepDownY - downY);
                        if (mode == MODE_REL) {
                            if (sep >= DRAG_SEPARATION) {
                                // Far fingers: hold LMB and move = drag.
                                if (!dragging) {
                                    dragging = true;
                                    listener.button(0, true);
                                }
                                relMove(ddx, ddy);
                            } else if (sepDown < DRAG_SEPARATION) {
                                // Close fingers: vertical delta = scroll.
                                scrollAcc += (int) ddy;
                                while (scrollAcc >= SCROLL_STEP) {
                                    scrollAcc -= SCROLL_STEP;
                                    listener.scroll(0, -1);
                                }
                                while (scrollAcc <= -SCROLL_STEP) {
                                    scrollAcc += SCROLL_STEP;
                                    listener.scroll(0, 1);
                                }
                            }
                        }
                        sepX = sx; sepY = sy;
                    }
                    return true;
                }

                if (mode == MODE_REL) {
                    relMove(ddx, ddy);
                } else {
                    float[] n = new float[2];
                    norm(px, py, n);
                    listener.moveAbs(n[0], n[1]);
                }
                return true;
            }
            case MotionEvent.ACTION_POINTER_UP: {
                if (pid == secondId) {
                    if (mode == MODE_ABS &&
                            ev.getEventTime() - twoFingerDownT < TAP_MS && !moved) {
                        // Two-finger tap = right click at the primary finger.
                        float[] n = new float[2];
                        norm(lastX, lastY, n);
                        listener.moveAbs(n[0], n[1]);
                        listener.button(1, true);
                        listener.button(1, false);
                    }
                    secondId = -1;
                } else if (pid == primaryId) {
                    primaryId = secondId;
                    secondId = -1;
                    int ni = ev.findPointerIndex(primaryId);
                    if (ni >= 0) {
                        lastX = ev.getX(ni); lastY = ev.getY(ni);
                    }
                }
                return true;
            }
            case MotionEvent.ACTION_UP:
            case MotionEvent.ACTION_CANCEL: {
                if (dragging) listener.button(0, false);
                if (absHolding) {
                    listener.button(0, false);
                    absHolding = false;
                }
                if (!moved && ev.getEventTime() - downT < TAP_MS
                        && secondId < 0 && pid == primaryId) {
                    // Single tap = left click (REL; ABS held already).
                    if (mode == MODE_REL) {
                        listener.button(0, true);
                        listener.button(0, false);
                    }
                }
                primaryId = -1; secondId = -1; moved = false;
                return true;
            }
        }
        return true;
    }

    /** Trackpad delta with Winlator-style acceleration curve. */
    private void relMove(float dx, float dy) {
        float mag = (float) Math.hypot(dx, dy);
        if (mag > ACCEL_THRESH) {
            dx *= ACCEL; dy *= ACCEL;
        }
        listener.moveRel(Math.round(dx), Math.round(dy));
    }
}
