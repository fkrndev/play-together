package dev.playtogether;

import android.content.Context;
import android.graphics.drawable.GradientDrawable;
import android.view.Gravity;
import android.view.MotionEvent;
import android.view.View;
import android.widget.LinearLayout;
import android.widget.TextView;

import java.util.HashSet;

/**
 * Our own on-screen keyboard — Android's IME can be dismissed by the
 * user or the system mid-game, so session typing uses this instead.
 *
 * Keys emit real PS/2 set-1 scancode down/up pairs (bit 16 marks
 * extended keys, same convention as the physical-keyboard path).
 * Shift/Ctrl/Alt/Win are latching toggles — tap once to hold the
 * modifier down on the host, tap again to release — so combos and
 * hold-to-sprint both work. Caps Lock sends a single tap (the host
 * toggles it).
 */
public class VirtualKeyboard extends LinearLayout {

    public interface Listener {
        void key(int scancode, boolean down);
    }

    private Listener listener;
    private final HashSet<Integer> latched = new HashSet<>();
    private final java.util.HashMap<View, Integer> keyViews =
            new java.util.HashMap<>();

    private static class K {
        final String label;
        final int sc;
        final float weight;
        final boolean mod;
        K(String l, int s, float w, boolean m) {
            label = l; sc = s; weight = w; mod = m;
        }
        K(String l, int s, float w) { this(l, s, w, false); }
    }

    private static final int E = 0x10000; // extended-scancode flag

    // Physical-keyboard layout, PS/2 set-1 scancodes.
    private static final K[][] ROWS = {
            {
                    new K("Esc", 0x01, 1.5f),
                    new K("1", 0x02, 1f), new K("2", 0x03, 1f),
                    new K("3", 0x04, 1f), new K("4", 0x05, 1f),
                    new K("5", 0x06, 1f), new K("6", 0x07, 1f),
                    new K("7", 0x08, 1f), new K("8", 0x09, 1f),
                    new K("9", 0x0A, 1f), new K("0", 0x0B, 1f),
                    new K("-", 0x0C, 1f), new K("=", 0x0D, 1f),
                    new K("⌫", 0x0E, 1.6f),
            },
            {
                    new K("⇥", 0x0F, 1.6f),
                    new K("q", 0x10, 1f), new K("w", 0x11, 1f),
                    new K("e", 0x12, 1f), new K("r", 0x13, 1f),
                    new K("t", 0x14, 1f), new K("y", 0x15, 1f),
                    new K("u", 0x16, 1f), new K("i", 0x17, 1f),
                    new K("o", 0x18, 1f), new K("p", 0x19, 1f),
                    new K("[", 0x1A, 1f), new K("]", 0x1B, 1f),
                    new K("\\", 0x2B, 1.5f),
            },
            {
                    new K("⇪", 0x3A, 1.9f, true),
                    new K("a", 0x1E, 1f), new K("s", 0x1F, 1f),
                    new K("d", 0x20, 1f), new K("f", 0x21, 1f),
                    new K("g", 0x22, 1f), new K("h", 0x23, 1f),
                    new K("j", 0x24, 1f), new K("k", 0x25, 1f),
                    new K("l", 0x26, 1f), new K(";", 0x27, 1f),
                    new K("'", 0x28, 1f),
                    new K("↵", 0x1C, 1.9f),
            },
            {
                    new K("⇧", 0x2A, 2.4f, true),
                    new K("z", 0x2C, 1f), new K("x", 0x2D, 1f),
                    new K("c", 0x2E, 1f), new K("v", 0x2F, 1f),
                    new K("b", 0x30, 1f), new K("n", 0x31, 1f),
                    new K("m", 0x32, 1f), new K(",", 0x33, 1f),
                    new K(".", 0x34, 1f), new K("/", 0x35, 1f),
                    new K("⇧", 0x36, 2.4f, true),
            },
            {
                    new K("Ctrl", 0x1D, 1.7f, true),
                    new K("⊞", E | 0x5B, 1.5f, true),
                    new K("Alt", 0x38, 1.5f, true),
                    new K(" ", 0x39, 5.4f),
                    new K("←", E | 0x4B, 1.2f),
                    new K("↑", E | 0x48, 1.2f),
                    new K("↓", E | 0x50, 1.2f),
                    new K("→", E | 0x4D, 1.2f),
            },
    };

    private int dp(float v) {
        return Math.round(v * getResources().getDisplayMetrics().density);
    }

    private GradientDrawable keyBg(int color) {
        GradientDrawable d = new GradientDrawable();
        d.setColor(color);
        d.setCornerRadius(dp(6));
        d.setStroke(Math.max(1, dp(1)), 0xFF2A3648);
        return d;
    }

    public VirtualKeyboard(Context ctx) {
        super(ctx);
        setOrientation(VERTICAL);
        setBackgroundColor(0xE60B111C);
        setPadding(dp(6), dp(6), dp(6), dp(8));
        for (K[] row : ROWS) {
            LinearLayout rl = new LinearLayout(ctx);
            rl.setOrientation(HORIZONTAL);
            for (K k : row) {
                TextView b = new TextView(ctx);
                b.setText(k.label);
                b.setTextSize(12);
                b.setTextColor(0xFFC9D4E0);
                b.setGravity(Gravity.CENTER);
                b.setBackground(keyBg(0xFF1A2332));
                LayoutParams lp = new LayoutParams(
                        0, dp(36), k.weight);
                lp.setMargins(dp(2), dp(2), dp(2), dp(2));
                rl.addView(b, lp);
                bind(b, k);
            }
            addView(rl);
        }
    }

    public void setListener(Listener l) { listener = l; }

    private void bind(TextView b, K k) {
        if (k.mod && k.sc != 0x3A) { // latching modifier
            keyViews.put(b, k.sc);
        }
        b.setOnTouchListener((v, ev) -> {
            int act = ev.getActionMasked();
            if (act == MotionEvent.ACTION_DOWN) {
                press(k, b);
            } else if (act == MotionEvent.ACTION_UP
                    || act == MotionEvent.ACTION_CANCEL) {
                release(k, b);
            }
            return true;
        });
    }

    private void press(K k, TextView b) {
        if (listener == null) return;
        if (k.sc == 0x3A) {              // CapsLock: tap, host toggles
            listener.key(k.sc, true);
            listener.key(k.sc, false);
            b.setBackground(keyBg(0xFF2A4454));
            return;
        }
        if (k.mod) {                     // tap toggles latch on/off
            if (latched.contains(k.sc)) {
                latched.remove(k.sc);
                listener.key(k.sc, false);
                b.setBackground(keyBg(0xFF1A2332));
            } else {
                latched.add(k.sc);
                listener.key(k.sc, true);
                b.setBackground(keyBg(0xFF166534));
            }
            return;
        }
        listener.key(k.sc, true);
        b.setBackground(keyBg(0xFF2A4454));
    }

    private void release(K k, TextView b) {
        if (k.mod) return;               // latch state owns its look
        if (k.sc != 0x3A && listener != null)
            listener.key(k.sc, false);
        b.setBackground(keyBg(0xFF1A2332));
    }

    /** Drop every latched modifier — session end / hide. */
    public void releaseAll() {
        for (int sc : latched)
            if (listener != null) listener.key(sc, false);
        latched.clear();
        for (java.util.Map.Entry<View, Integer> e : keyViews.entrySet())
            e.getKey().setBackground(keyBg(0xFF1A2332));
    }
}
