package dev.playtogether;

import android.content.Context;
import android.view.MotionEvent;
import android.view.View;

/**
 * Mouse surface with two pointer modes:
 *
 *   TOUCH (hand)    — direct touch: finger down clicks where it lands;
 *                     the OS cursor is not the model here. Two fingers
 *                     sliding together = scroll (natural direction),
 *                     two fingers spreading/pinching = zoom (Ctrl+wheel).
 *   CURSOR (pointer)— trackpad-style: finger deltas move a cursor that
 *                     the caller draws on screen. tap = left click,
 *                     two-finger tap = right click, two close fingers
 *                     = scroll, two far fingers = drag.
 *
 * The caller wires the listener into PtNative; event math lives here.
 */
public class TouchPad extends View {

    public interface Listener {
        void moveRel(int dx, int dy);          // pixel deltas (CURSOR)
        void moveAbs(float nx, float ny);      // normalized 0..65535 (TOUCH)
        void button(int btn, boolean down);    // 0=LMB 1=RMB 2=MMB
        void scroll(int dx, int dy);           // wheel notches
        void pinch(float factor, float cx, float cy); // client view zoom
        void pan(float dx, float dy);          // pan the zoomed view
    }

    /** TOUCH = direct-touch click, CURSOR = trackpad with visible cursor. */
    public static final int MODE_TOUCH = 0, MODE_CURSOR = 1;

    private static final long TAP_MS = 200;
    private static final long DBL_MS = 350;           // double-tap window
    private static final float DBL_TRAVEL = 40f;      // px snap radius
    private static final float TAP_TRAVEL = 14f;      // px
    private static final float ACCEL_THRESH = 6f;
    private static final float ACCEL = 1.5f;
    private static final float DRAG_SEPARATION = 350f; // px — far 2-finger = drag
    private static final int SCROLL_STEP = 40;         // px per wheel notch
    private static final int ZOOM_STEP = 60;           // px of pinch per zoom notch
    // TOUCH mode presses the left button only after this long, once the
    // finger moves, or on lift — pressing at touch-down made the first of
    // two scroll/zoom fingers click the host before the second landed.
    private static final long PRESS_DELAY_MS = 70;

    private Listener listener;
    private int mode = MODE_CURSOR;
    // Client-side view transform (pinch zoom): the video is drawn
    // scaled/panned, so touch points must be mapped back through the
    // inverse before they become normalized host coordinates.
    private float vScale = 1f, vTx = 0f, vTy = 0f;

    // Finger bookkeeping.
    private float downX, downY, lastX, lastY;
    private long downT;
    private boolean moved;                  // exceeded tap travel
    private boolean dragging;               // far-two-finger drag in CURSOR
    private int scrollAcc, zoomAcc;
    private float prevSep;                  // two-finger separation last move
    private float sepDownX, sepDownY;
    private int primaryId = -1, secondId = -1;
    private boolean absHolding;             // TOUCH: finger down => LMB held
    private boolean pressPending;           // TOUCH: LMB press not sent yet
    private final Runnable pressNow = this::firePress;
    private boolean tapDrag;                // CURSOR: 2nd tap held = LMB held
    private long twoFingerDownT;            // 2-finger tap detection
    private float lastTapX, lastTapY;
    private long lastTapT = -9999;

    public TouchPad(Context ctx) { super(ctx); }

    public void setListener(Listener l) { listener = l; }
    public void setMode(int m) {
        if (mode == m) return;
        mode = m;
        releaseHeld();
    }
    public int getMode() { return mode; }

    /** Send the deferred TOUCH-mode left press, if still pending. */
    private void firePress() {
        removeCallbacks(pressNow);
        if (!pressPending) return;
        pressPending = false;
        listener.button(0, true);
        absHolding = true;
    }

    private void cancelPress() {
        removeCallbacks(pressNow);
        pressPending = false;
    }

    private void releaseHeld() {
        cancelPress();
        if (dragging) { listener.button(0, false); dragging = false; }
        if (absHolding) { listener.button(0, false); absHolding = false; }
        if (tapDrag) { listener.button(0, false); tapDrag = false; }
    }

    public void setViewTransform(float scale, float tx, float ty) {
        vScale = scale; vTx = tx; vTy = ty;
    }

    private void norm(float x, float y, float[] out) {
        out[0] = ((x - vTx) / vScale) * 65535f / Math.max(1, getWidth());
        out[1] = ((y - vTy) / vScale) * 65535f / Math.max(1, getHeight());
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
                moved = false; dragging = false;
                scrollAcc = 0; zoomAcc = 0;
                boolean dbl = ev.getEventTime() - lastTapT < DBL_MS
                        && Math.hypot(x - lastTapX, y - lastTapY)
                            < DBL_TRAVEL;
                if (mode == MODE_TOUCH) {
                    float[] n = new float[2];
                    // Snap a second tap onto the first tap's spot —
                    // small finger jitter would otherwise land outside
                    // Windows' ~4px double-click box and kill selection.
                    norm(dbl ? lastTapX : x, dbl ? lastTapY : y, n);
                    listener.moveAbs(n[0], n[1]);
                    pressPending = true;
                    postDelayed(pressNow, PRESS_DELAY_MS);
                } else if (dbl) {
                    // Tap-drag: second tap held presses LMB — this
                    // down+the prior tap = a double-click, and the drag
                    // that follows selects (e.g. text).
                    listener.button(0, true);
                    tapDrag = true;
                }
                return true;
            }
            case MotionEvent.ACTION_POINTER_DOWN: {
                if (ev.getPointerCount() == 2 && pid != primaryId) {
                    secondId = pid;
                    sepDownX = x; sepDownY = y;
                    prevSep = (float) Math.hypot(x - downX, y - downY);
                    twoFingerDownT = ev.getEventTime();
                    scrollAcc = 0; zoomAcc = 0;
                    cancelPress(); // a two-finger gesture, not a click
                    if (absHolding) {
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
                // The finger is dragging: the press must be down by now.
                if (moved && secondId < 0) firePress();

                if (secondId >= 0) {
                    int si = ev.findPointerIndex(secondId);
                    if (si >= 0) {
                        float sx = ev.getX(si), sy = ev.getY(si);
                        float sep = (float) Math.hypot(sx - px, sy - py);
                        if (mode == MODE_CURSOR) {
                            float sepDown = (float) Math.hypot(
                                    sepDownX - downX, sepDownY - downY);
                            if (sep >= DRAG_SEPARATION) {
                                // Far fingers: hold LMB and move = drag.
                                if (!dragging) {
                                    dragging = true;
                                    listener.button(0, true);
                                }
                                relMove(ddx, ddy);
                            } else if (sepDown < DRAG_SEPARATION) {
                                if (vScale > 1.01f) {
                                    listener.pan(ddx, ddy);
                                } else {
                                    scrollAcc += (int) ddy;
                                    emitScroll();
                                }
                            }
                        } else {
                            // TOUCH: separation change = client-side
                            // view zoom (never sent to the host); once
                            // zoomed the two-finger drag pans instead
                            // of scrolling.
                            float factor = prevSep > 1 ? sep / prevSep : 1f;
                            if (Math.abs(factor - 1f) > 0.02f) {
                                listener.pinch(factor,
                                        (px + sx) / 2f, (py + sy) / 2f);
                            }
                            if (vScale > 1.01f) {
                                listener.pan(ddx, ddy);
                            } else {
                                scrollAcc += (int) ddy;
                                emitScroll();
                            }
                        }
                        prevSep = sep;
                    }
                    return true;
                }

                if (mode == MODE_CURSOR) {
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
                    if (ev.getEventTime() - twoFingerDownT < TAP_MS && !moved) {
                        // Two-finger tap = right click at the primary finger.
                        if (mode == MODE_TOUCH) {
                            float[] n = new float[2];
                            norm(lastX, lastY, n);
                            listener.moveAbs(n[0], n[1]);
                        }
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
                        downX = lastX; downY = lastY;
                        downT = ev.getEventTime();
                    }
                }
                return true;
            }
            case MotionEvent.ACTION_UP:
            case MotionEvent.ACTION_CANCEL: {
                boolean cancelled = ev.getActionMasked() == MotionEvent.ACTION_CANCEL;
                boolean wasTapDrag = tapDrag;
                // A tap lifts before the delayed press fired: press now so
                // releaseHeld() below completes the click.
                if (!cancelled && secondId < 0 && pid == primaryId) firePress();
                releaseHeld();
                if (cancelled) {
                    // The system took the gesture away — no tap, no click.
                    primaryId = -1; secondId = -1; moved = false;
                    return true;
                }
                if (!moved && ev.getEventTime() - downT < TAP_MS
                        && secondId < 0 && pid == primaryId) {
                    lastTapX = x; lastTapY = y;
                    lastTapT = ev.getEventTime();
                    // Single tap = left click (CURSOR; TOUCH held already).
                    if (mode == MODE_CURSOR && !wasTapDrag) {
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

    /** Natural scroll direction — content follows the fingers. */
    private void emitScroll() {
        while (scrollAcc >= SCROLL_STEP) {
            scrollAcc -= SCROLL_STEP;
            listener.scroll(0, 1);
        }
        while (scrollAcc <= -SCROLL_STEP) {
            scrollAcc += SCROLL_STEP;
            listener.scroll(0, -1);
        }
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
