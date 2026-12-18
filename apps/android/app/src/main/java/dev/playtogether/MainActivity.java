package dev.playtogether;

import android.app.Activity;
import android.content.ClipData;
import android.content.ClipboardManager;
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
import android.widget.ImageButton;
import android.widget.ImageView;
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
    private WaveView waveView;
    private EditText hostField;
    private EditText pinField;
    private Button connectBtn;
    private FrameLayout.LayoutParams statsLp;
    private TextView statsView, statusView;
    private int stallTicks;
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
    private Thread clipThread;
    // Last clipboard text seen/applied — suppresses send↔apply loops.
    private volatile String lastClip = "";
    private final Handler handler = new Handler(Looper.getMainLooper());

    // ---- control modes -----------------------------------------------
    // InputGrants bitmask: bit0 = mouse, bit1 = keyboard, bit2 = pad.
    // Two exclusive modes — CONSOLE shows the pad overlay, PC runs
    // the mouse+keyboard touch layer; they are never both active.
    private static final int MODE_CONSOLE = 0, MODE_PC = 1;
    private int controlMode = -1;
    private FrameLayout root;
    private TouchPad touchPad;
    private TextView kbdFab, rmbBtn;
    private android.widget.ImageView touchBtn, cursorBtn, cursorView;
    private LinearLayout fabBar;
    private boolean imeUp;
    private float cursorX = -1, cursorY = -1;
    // Client-side view zoom — scales the video surface only; never
    // sent to the host.
    private float viewScale = 1f, viewTx = 0f, viewTy = 0f;
    private static final int MOUSE_TOUCH = 0, MOUSE_CURSOR = 1;
    private int mouseMode = MOUSE_CURSOR;
    private Button remapBtn, gearBtn;
    private View menuSheet;             // open modal menu, if any
    private String editorSnapshot = "";
    private TextView tplValue;
    private LinearLayout editBar, settingsPanel;
    private android.widget.ScrollView settingsScroll;
    private LinearLayout recentRow;
    private android.widget.HorizontalScrollView recentScroll;
    private TextView recentLabel;
    private boolean clipSync = true;
    private volatile int grants = 0x7;
    private int padTpl = PadOverlay.TPL_PS;
    private boolean kbdVisible = false;
    private boolean editorOpen = false;
    private boolean backDownOurs = false;

    // LAN hosts discovered via NSD — serviceName (= host_id) →
    // [display name, ip:port], refreshed into `lanList` rows.
    private LinearLayout lanList;
    private LanScan lanScan;
    private final java.util.LinkedHashMap<String, String[]> lanHosts =
            new java.util.LinkedHashMap<>();

    // Overlay pad state, kept separate from the physical pad so neither
    // wipes the other — emitted reports merge both.
    private int ovrButtons, ovrLt, ovrRt, ovrLx, ovrLy, ovrRx, ovrRy;
    private int phyButtons, phyLt, phyRt, phyLx, phyLy, phyRx, phyRy;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        root = new FrameLayout(this);

        // The surface doubles as the soft-keyboard target: it advertises
        // an InputConnection so IME text lands as Unicode on the host.
        surfaceView = new SurfaceView(this) {
            @Override public boolean onCheckIsTextEditor() { return true; }
            @Override public android.view.inputmethod.InputConnection
                    onCreateInputConnection(android.view.inputmethod.EditorInfo outAttrs) {
                outAttrs.inputType = android.text.InputType.TYPE_CLASS_TEXT
                        | android.text.InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS;
                outAttrs.imeOptions =
                        android.view.inputmethod.EditorInfo.IME_FLAG_NO_EXTRACT_UI;
                return new android.view.inputmethod.BaseInputConnection(this, false) {
                    @Override public boolean commitText(CharSequence t, int c) {
                        if (session != 0)
                            PtNative.nativeText(session, t.toString());
                        return true;
                    }
                    @Override public boolean deleteSurroundingText(int b, int a) {
                        sendScancode(0x0E); // backspace
                        return true;
                    }
                    @Override public boolean sendKeyEvent(KeyEvent e) {
                        if (e.getAction() == KeyEvent.ACTION_DOWN) {
                            Integer sc = SCANCODES.get(e.getKeyCode());
                            if (sc != null) sendScancode(sc);
                            else if (e.getKeyCode() == KeyEvent.KEYCODE_ENTER)
                                sendScancode(0x1C);
                        }
                        return true;
                    }
                };
            }
        };
        surfaceView.setFocusableInTouchMode(true);
        surfaceView.getHolder().addCallback(this);
        root.addView(surfaceView, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.MATCH_PARENT));

        touchPad = new TouchPad(this);
        touchPad.setVisibility(View.GONE);
        touchPad.setListener(new TouchPad.Listener() {
            @Override public void moveRel(int dx, int dy) {
                // The client draws the cursor, so the host cursor must
                // land exactly on it — send the drawn position as an
                // absolute move, not a relative delta. Otherwise the
                // two pointers drift and clicks land off-target.
                // cursorX/Y live in *video* space so the pointer stays
                // glued to its spot while the view is zoomed/panned.
                if (cursorX < 0) {
                    cursorX = root.getWidth() / 2f;
                    cursorY = root.getHeight() / 2f;
                }
                cursorX = Math.max(0, Math.min(root.getWidth(),
                        cursorX + dx / viewScale));
                cursorY = Math.max(0, Math.min(root.getHeight(),
                        cursorY + dy / viewScale));
                placeCursor();
                if (session != 0) {
                    PtNative.nativeMouseAbs(session,
                            (int) (cursorX * 65535f / Math.max(1, root.getWidth())),
                            (int) (cursorY * 65535f / Math.max(1, root.getHeight())));
                }
            }
            @Override public void moveAbs(float nx, float ny) {
                if (session != 0)
                    PtNative.nativeMouseAbs(session, (int) nx, (int) ny);
            }
            @Override public void button(int btn, boolean down) {
                if (session != 0) PtNative.nativeMouseButton(session, btn, down);
            }
            @Override public void scroll(int dx, int dy) {
                if (session != 0) sendWheel(dy);
            }
            @Override public void pinch(float factor, float cx, float cy) {
                viewPinch(factor, cx, cy);
            }
            @Override public void pan(float dx, float dy) {
                viewPan(dx, dy);
            }
        });
        root.addView(touchPad, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.MATCH_PARENT));

        // Pad overlay sits above the touch layer — touches on a
        // control are gamepad input, touches in the gaps fall
        // through to the mouse layer underneath (Winlator model:
        // both are live at once, not either/or modes).
        padOverlay = new PadOverlay(this);
        padOverlay.setListener(this::onPadOverlay);
        padOverlay.setVisibility(View.GONE);
        root.addView(padOverlay, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.MATCH_PARENT));

        prefs = getSharedPreferences("pt", MODE_PRIVATE);
        padTpl = prefs.getInt("pad_tpl", PadOverlay.TPL_PS);
        controlMode = prefs.getInt("ctl_mode", -1);
        mouseMode = prefs.getInt("mouse_mode", MOUSE_CURSOR);
        clipSync = prefs.getBoolean("clip_sync", true);
        padOverlay.setTemplate(padTpl);
        String savedLayout = prefs.getString("pad_layout", "");
        if (!savedLayout.isEmpty()) padOverlay.restore(savedLayout);
        padOverlay.setEditListener((ctl, remappable) -> {
            if (remapBtn == null) return;
            remapBtn.setEnabled(remappable);
            int a = padOverlay.selectedAction();
            remapBtn.setText(remappable && a >= 0
                    ? "Aksi: " + PadOverlay.ACTION_NAMES[a] : "Aksi");
        });

        statsView = new TextView(this);
        statsView.setTextColor(0xFF4ADE80);
        statsView.setTextSize(11);
        statsView.setTypeface(android.graphics.Typeface.MONOSPACE);
        statsView.setGravity(android.view.Gravity.RIGHT);
        // Top-right corner, stacked "60 fps / 30 ms", no background —
        // a soft shadow keeps it readable over bright scenes.
        statsView.setShadowLayer(4f, 0, 0, 0xCC000000);
        statsLp = new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.WRAP_CONTENT,
                FrameLayout.LayoutParams.WRAP_CONTENT,
                android.view.Gravity.TOP | android.view.Gravity.END);
        statsLp.setMargins(0, dp(10), dp(10), 0);
        statsView.setLayoutParams(statsLp);
        root.addView(statsView);

        // Center-screen status while the first frame is still inbound —
        // without it the pre-keyframe phase is just a black screen.
        statusView = new TextView(this);
        statusView.setTextColor(0xFFC9D4E0);
        statusView.setTextSize(13);
        statusView.setBackground(strokedPill(0xB0101824, 0x55384656, 14));
        statusView.setPadding(dp(16), dp(8), dp(16), dp(8));
        statusView.setGravity(android.view.Gravity.CENTER);
        statusView.setLayoutParams(new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.WRAP_CONTENT,
                FrameLayout.LayoutParams.WRAP_CONTENT,
                android.view.Gravity.CENTER));
        statusView.setVisibility(View.GONE);
        root.addView(statusView);

        // Track real IME visibility so the floating ⌨ button and the
        // pause-menu row show the true state even after the user
        // swipes the keyboard away.
        root.getViewTreeObserver().addOnGlobalLayoutListener(() -> {
            android.graphics.Rect r = new android.graphics.Rect();
            root.getWindowVisibleDisplayFrame(r);
            imeUp = root.getHeight() - r.bottom > dp(100);
            kbdVisible = imeUp;
        });

        // Bottom-center floating cluster: [⌨ keyboard][✋ touch][➤ cursor]
        // — keyboard re-opens a dismissed IME, the other two switch the
        // mouse surface between direct-touch and trackpad modes.
        fabBar = new LinearLayout(this);
        fabBar.setOrientation(LinearLayout.HORIZONTAL);
        fabBar.setGravity(android.view.Gravity.CENTER);
        fabBar.setVisibility(View.GONE);

        kbdFab = new TextView(this);
        kbdFab.setText("⌨");
        kbdFab.setTextSize(20);
        kbdFab.setTextColor(0xFFC9D4E0);
        kbdFab.setGravity(android.view.Gravity.CENTER);
        kbdFab.setBackground(strokedPill(0xB0101824, 0x55384656, 26));
        kbdFab.setAlpha(0.75f);
        kbdFab.setOnClickListener(v -> toggleKeyboard());
        fabBar.addView(kbdFab, fabLp());

        touchBtn = modeFab(R.drawable.ic_touch,
                () -> setMouseMode(MOUSE_TOUCH));
        cursorBtn = modeFab(R.drawable.ic_cursor,
                () -> setMouseMode(MOUSE_CURSOR));
        fabBar.addView(touchBtn, fabLp());
        fabBar.addView(cursorBtn, fabLp());

        FrameLayout.LayoutParams fbLp = new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.WRAP_CONTENT,
                FrameLayout.LayoutParams.WRAP_CONTENT,
                android.view.Gravity.BOTTOM
                        | android.view.Gravity.CENTER_HORIZONTAL);
        fbLp.setMargins(0, 0, 0, dp(14));
        root.addView(fabBar, fbLp);

        // Right-click trigger for trackpad mode — taps are left click,
        // so a dedicated button covers the RMB gesture.
        rmbBtn = new TextView(this);
        rmbBtn.setText("R");
        rmbBtn.setTextSize(16);
        rmbBtn.setTextColor(0xFFC9D4E0);
        rmbBtn.setGravity(android.view.Gravity.CENTER);
        rmbBtn.setBackground(strokedPill(0xB0101824, 0x55384656, 26));
        rmbBtn.setAlpha(0.75f);
        rmbBtn.setVisibility(View.GONE);
        rmbBtn.setOnClickListener(v -> {
            if (session != 0) {
                PtNative.nativeMouseButton(session, 1, true);
                PtNative.nativeMouseButton(session, 1, false);
            }
        });
        FrameLayout.LayoutParams rmbLp = new FrameLayout.LayoutParams(
                dp(46), dp(46),
                android.view.Gravity.BOTTOM | android.view.Gravity.RIGHT);
        rmbLp.setMargins(0, 0, dp(12), dp(14));
        root.addView(rmbBtn, rmbLp);

        // Client-drawn cursor — the captured video has no pointer, so
        // trackpad mode tracks and shows its own.
        cursorView = new android.widget.ImageView(this);
        cursorView.setImageResource(R.drawable.ic_cursor);
        cursorView.setColorFilter(0xFFFFFFFF);
        cursorView.setVisibility(View.GONE);
        root.addView(cursorView, new FrameLayout.LayoutParams(
                dp(22), dp(22)));

        // Pad layout editor bar — bottom-center while editing.
        editBar = new LinearLayout(this);
        editBar.setOrientation(LinearLayout.HORIZONTAL);
        editBar.setGravity(android.view.Gravity.CENTER_VERTICAL);
        editBar.setBackground(strokedPill(0xB0101824, 0x55384656, 20));
        editBar.setPadding(dp(8), dp(4), dp(8), dp(4));
        FrameLayout.LayoutParams ebLp = new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.WRAP_CONTENT,
                FrameLayout.LayoutParams.WRAP_CONTENT,
                android.view.Gravity.BOTTOM
                        | android.view.Gravity.CENTER_HORIZONTAL);
        ebLp.setMargins(0, 0, 0, dp(10));
        editBar.setLayoutParams(ebLp);
        editBar.setVisibility(View.GONE);
        // In-memory until "Selesai" — that's what makes "Batal" work.
        editBar.addView(modeBtn("−",
                v -> padOverlay.nudgeSelected(1f / 1.1f)));
        editBar.addView(modeBtn("+",
                v -> padOverlay.nudgeSelected(1.1f)));
        TextView alphaLbl = new TextView(this);
        alphaLbl.setText("Transparan");
        alphaLbl.setTextSize(11);
        alphaLbl.setTextColor(0xFF8B98A8);
        alphaLbl.setPadding(dp(8), 0, dp(2), 0);
        editBar.addView(alphaLbl);
        android.widget.SeekBar alphaBar = new android.widget.SeekBar(this);
        alphaBar.setMax(80); // progress + 20 = alpha percent
        alphaBar.setProgress(
                (int) (padOverlay.padAlpha() * 100) - 20);
        alphaBar.setOnSeekBarChangeListener(
                new android.widget.SeekBar.OnSeekBarChangeListener() {
                    public void onProgressChanged(
                            android.widget.SeekBar s, int p, boolean u) {
                        if (u) padOverlay.setPadAlpha((p + 20) / 100f);
                    }
                    public void onStartTrackingTouch(
                            android.widget.SeekBar s) {}
                    public void onStopTrackingTouch(
                            android.widget.SeekBar s) {}
                });
        editBar.addView(alphaBar, new LinearLayout.LayoutParams(
                dp(120), LinearLayout.LayoutParams.WRAP_CONTENT));
        remapBtn = modeBtn("Aksi", this::showRemapMenu);
        remapBtn.setEnabled(false);
        editBar.addView(remapBtn);
        editBar.addView(modeBtn("Reset", v -> {
            padOverlay.resetLayout();
            alphaBar.setProgress(80);
            remapBtn.setText("Aksi");
            remapBtn.setEnabled(false);
        }));
        Button batalBtn = modeBtn("Batal", v -> closePadEditor(false));
        batalBtn.setTextColor(0xFFFFFFFF);
        batalBtn.setBackground(strokedPill(0xFF991B1B, 0xFFDC2626, 16));
        editBar.addView(batalBtn);
        Button doneBtn = modeBtn("Selesai", v -> closePadEditor(true));
        doneBtn.setTextColor(0xFFFFFFFF);
        doneBtn.setBackground(strokedPill(0xFF166534, 0xFF22C55E, 16));
        editBar.addView(doneBtn);
        root.addView(editBar);

        // ---- home screen -------------------------------------------
        // Compact spacing on landscape/short screens so nothing clips.
        boolean land = getResources().getConfiguration().orientation
                == android.content.res.Configuration.ORIENTATION_LANDSCAPE;

        homePanel = new LinearLayout(this);
        homePanel.setOrientation(LinearLayout.VERTICAL);
        homePanel.setGravity(android.view.Gravity.CENTER);
        homePanel.setPadding(dp(24), dp(land ? 12 : 24), dp(24), dp(land ? 12 : 24));
        // Transparent — the animated WaveView behind supplies the wash.
        homePanel.setBackground(null);
        // Scrollable so the form still fits in landscape/small screens.
        homeScroll = new android.widget.ScrollView(this);
        homeScroll.addView(homePanel, new android.widget.ScrollView.LayoutParams(
                android.widget.ScrollView.LayoutParams.MATCH_PARENT,
                android.widget.ScrollView.LayoutParams.WRAP_CONTENT));
        homeScroll.setFillViewport(true);
        // Animated home background — must sit ABOVE the SurfaceView hole
        // (views added before a SurfaceView are punched through and never
        // drawn) but below the home panel. Hidden during sessions.
        waveView = new WaveView(this);
        root.addView(waveView, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.MATCH_PARENT));
        root.addView(homeScroll, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.MATCH_PARENT));

        // Gear — top-right corner of the home screen, icon only.
        gearBtn = new Button(this);
        gearBtn.setText("⚙");
        gearBtn.setTextSize(20);
        gearBtn.setTextColor(0xFF8B98A8);
        gearBtn.setAllCaps(false);
        gearBtn.setMinWidth(0);
        gearBtn.setMinHeight(0);
        gearBtn.setMinimumWidth(0);
        gearBtn.setMinimumHeight(0);
        gearBtn.setPadding(dp(10), dp(6), dp(10), dp(6));
        gearBtn.setBackground(strokedPill(0x3315202E, 0x55384656, 14));
        gearBtn.setOnClickListener(
                v -> settingsScroll.setVisibility(View.VISIBLE));
        FrameLayout.LayoutParams gearLp = new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.WRAP_CONTENT,
                FrameLayout.LayoutParams.WRAP_CONTENT,
                android.view.Gravity.TOP | android.view.Gravity.END);
        gearLp.setMargins(0, dp(14), dp(14), 0);
        root.addView(gearBtn, gearLp);

        // ---- settings page -------------------------------------------
        // Sits above the home screen; hidden rows expand as features
        // land. Gamepad template + the layout editor live here so the
        // in-session remote bar stays minimal.
        settingsPanel = new LinearLayout(this);
        settingsPanel.setOrientation(LinearLayout.VERTICAL);
        settingsPanel.setGravity(android.view.Gravity.CENTER_HORIZONTAL);
        settingsPanel.setPadding(dp(20), dp(20), dp(20), dp(24));
        settingsScroll = new android.widget.ScrollView(this);
        settingsScroll.setBackgroundColor(0xFF0B111C);
        settingsScroll.setFillViewport(true);
        settingsScroll.setVisibility(View.GONE);
        settingsScroll.addView(settingsPanel,
                new android.widget.ScrollView.LayoutParams(
                        android.widget.ScrollView.LayoutParams.MATCH_PARENT,
                        android.widget.ScrollView.LayoutParams.WRAP_CONTENT));
        root.addView(settingsScroll, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.MATCH_PARENT));

        int setW = Math.min(land ? dp(860) : dp(440),
                getResources().getDisplayMetrics().widthPixels - dp(40));

        LinearLayout setHead = new LinearLayout(this);
        setHead.setOrientation(LinearLayout.HORIZONTAL);
        setHead.setGravity(android.view.Gravity.CENTER_VERTICAL);
        TextView back = new TextView(this);
        back.setText("‹");
        back.setTextSize(30);
        back.setTextColor(0xFF8B98A8);
        back.setPadding(dp(8), 0, dp(16), dp(4));
        back.setOnClickListener(
                v -> settingsScroll.setVisibility(View.GONE));
        setHead.addView(back);
        TextView setTitle = new TextView(this);
        setTitle.setText("PENGATURAN");
        setTitle.setTextSize(17);
        setTitle.setTypeface(null, android.graphics.Typeface.BOLD);
        setTitle.setTextColor(0xFFFFFFFF);
        setTitle.setLetterSpacing(0.12f);
        setHead.addView(setTitle);
        settingsPanel.addView(setHead, new LinearLayout.LayoutParams(
                setW, LinearLayout.LayoutParams.WRAP_CONTENT));

        // Landscape: two columns side by side; portrait: one column.
        int gap = dp(24);
        int colW = land
                ? Math.min(dp(420), (setW - gap) / 2) : setW;
        LinearLayout cols = new LinearLayout(this);
        cols.setOrientation(land
                ? LinearLayout.HORIZONTAL : LinearLayout.VERTICAL);
        LinearLayout colA = new LinearLayout(this);
        colA.setOrientation(LinearLayout.VERTICAL);
        cols.addView(colA, new LinearLayout.LayoutParams(
                colW, LinearLayout.LayoutParams.WRAP_CONTENT));
        LinearLayout colB = colA;
        if (land) {
            colB = new LinearLayout(this);
            colB.setOrientation(LinearLayout.VERTICAL);
            LinearLayout.LayoutParams bl = new LinearLayout.LayoutParams(
                    colW, LinearLayout.LayoutParams.WRAP_CONTENT);
            bl.setMargins(gap, 0, 0, 0);
            cols.addView(colB, bl);
        }
        settingsPanel.addView(cols, new LinearLayout.LayoutParams(
                land ? colW * 2 + gap : setW,
                LinearLayout.LayoutParams.WRAP_CONTENT));

        // -- profile
        TextView secProfile = fieldLabel("PROFIL");
        secProfile.setPadding(dp(4), dp(20), 0, dp(6));
        colA.addView(secProfile, new LinearLayout.LayoutParams(
                colW, LinearLayout.LayoutParams.WRAP_CONTENT));
        EditText nameField = field(deviceName());
        nameField.setText(prefs.getString("dev_name", ""));
        nameField.setFilters(new android.text.InputFilter[]{
                new android.text.InputFilter.LengthFilter(32)});
        nameField.setImeOptions(
                android.view.inputmethod.EditorInfo.IME_ACTION_DONE
                        | android.view.inputmethod.EditorInfo.IME_FLAG_NO_EXTRACT_UI);
        nameField.addTextChangedListener(new android.text.TextWatcher() {
            @Override public void beforeTextChanged(
                    CharSequence c, int a, int b, int d) {}
            @Override public void onTextChanged(
                    CharSequence c, int a, int b, int d) {}
            @Override public void afterTextChanged(android.text.Editable e) {
                prefs.edit().putString("dev_name", e.toString().trim()).apply();
            }
        });
        colA.addView(nameField, new LinearLayout.LayoutParams(
                colW, LinearLayout.LayoutParams.WRAP_CONTENT));
        TextView nameHint = new TextView(this);
        nameHint.setText("Nama yang tampil di daftar pemain host");
        nameHint.setTextSize(10);
        nameHint.setTextColor(0xFF5B6674);
        nameHint.setPadding(dp(4), dp(4), 0, 0);
        colA.addView(nameHint, new LinearLayout.LayoutParams(
                colW, LinearLayout.LayoutParams.WRAP_CONTENT));

        // -- controls
        TextView secCtl = fieldLabel("KONTROL");
        secCtl.setPadding(dp(4), dp(20), 0, dp(6));
        colA.addView(secCtl, new LinearLayout.LayoutParams(
                colW, LinearLayout.LayoutParams.WRAP_CONTENT));
        // template gamepad → dropdown
        LinearLayout tplRow = settingsRow(
                "Template gamepad", "Skin tombol on-screen");
        tplValue = new TextView(this);
        tplValue.setText(padTplName());
        tplValue.setTextSize(13);
        tplValue.setTextColor(0xFF4ADE80);
        tplRow.addView(tplValue);
        tplRow.setOnClickListener(this::showPadTplMenu);
        colA.addView(tplRow, new LinearLayout.LayoutParams(
                colW, LinearLayout.LayoutParams.WRAP_CONTENT));
        // layout editor
        LinearLayout layRow = settingsRow(
                "Layout gamepad",
                "Posisi · ukuran · transparan · remap tombol");
        TextView chev = new TextView(this);
        chev.setText("›");
        chev.setTextSize(20);
        chev.setTextColor(0xFF8B98A8);
        layRow.addView(chev);
        layRow.setOnClickListener(v -> openPadEditor());
        LinearLayout.LayoutParams layLp = new LinearLayout.LayoutParams(
                colW, LinearLayout.LayoutParams.WRAP_CONTENT);
        layLp.setMargins(0, dp(10), 0, 0);
        colA.addView(layRow, layLp);

        // -- connection
        TextView secNet = fieldLabel("KONEKSI");
        secNet.setPadding(dp(4), dp(20), 0, dp(6));
        colB.addView(secNet, new LinearLayout.LayoutParams(
                colW, LinearLayout.LayoutParams.WRAP_CONTENT));
        colB.addView(switchRow("Sinkronkan clipboard",
                "Salin teks antara HP dan PC host", clipSync, on -> {
                    clipSync = on;
                    prefs.edit().putBoolean("clip_sync", on).apply();
                }), new LinearLayout.LayoutParams(
                colW, LinearLayout.LayoutParams.WRAP_CONTENT));
        LinearLayout forgetRow = settingsRow("Lupakan host tepercaya",
                "Pakai kalau host diinstal ulang dan sertifikatnya berubah");
        TextView chev2 = new TextView(this);
        chev2.setText("›");
        chev2.setTextSize(20);
        chev2.setTextColor(0xFF8B98A8);
        forgetRow.addView(chev2);
        forgetRow.setOnClickListener(v -> {
            java.util.List<MenuRow> rows = new java.util.ArrayList<>();
            rows.add(new MenuRow("Ya, lupakan semua", false, true,
                    this::forgetHosts, R.drawable.ic_close));
            rows.add(new MenuRow("Batal", false, false, () -> {}));
            showMenuSheet("Lupakan semua host tepercaya?", rows);
        });
        LinearLayout.LayoutParams forgetLp = new LinearLayout.LayoutParams(
                colW, LinearLayout.LayoutParams.WRAP_CONTENT);
        forgetLp.setMargins(0, dp(10), 0, 0);
        colB.addView(forgetRow, forgetLp);

        TextView ver = new TextView(this);
        ver.setText("Play Together v" + versionName());
        ver.setTextSize(10);
        ver.setTextColor(0xFF5B6674);
        ver.setGravity(android.view.Gravity.CENTER);
        colB.addView(ver, new LinearLayout.LayoutParams(
                colW, LinearLayout.LayoutParams.WRAP_CONTENT));
        ((LinearLayout.LayoutParams) ver.getLayoutParams())
                .setMargins(0, dp(24), 0, 0);

        // Logo: app icon (hidden in landscape).
        if (!land) {
            ImageView logo = new ImageView(this);
            logo.setImageResource(R.mipmap.ic_launcher);
            homePanel.addView(logo, new LinearLayout.LayoutParams(dp(84), dp(84)));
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
        sub.setText("Main bareng, dari mana aja");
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

        hostField = field("Kode atau ip:port");
        hostField.setText(prefs.getString("last_host", ""));
        hostField.setInputType(android.text.InputType.TYPE_CLASS_TEXT
                | android.text.InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
                | android.text.InputType.TYPE_TEXT_VARIATION_URI);
        hostField.setImeOptions(
                android.view.inputmethod.EditorInfo.IME_ACTION_NEXT
                        | android.view.inputmethod.EditorInfo.IME_FLAG_NO_EXTRACT_UI);
        pinField = field("PIN (6 angka)");
        pinField.setInputType(android.text.InputType.TYPE_CLASS_NUMBER);
        pinField.setFilters(new android.text.InputFilter[]{
                new android.text.InputFilter.LengthFilter(8)});
        pinField.setImeOptions(
                android.view.inputmethod.EditorInfo.IME_ACTION_GO
                        | android.view.inputmethod.EditorInfo.IME_FLAG_NO_EXTRACT_UI);
        pinField.setOnEditorActionListener((tv, action, ev) -> {
            connectBtn.performClick();
            return true;
        });
        // The PIN is a one-time pairing secret: never persisted. Drop any
        // copy an older build stored.
        prefs.edit().remove("last_pin").apply();

        if (land) {
            // Landscape: host + pin side by side to save vertical space.
            LinearLayout row = new LinearLayout(this);
            row.setOrientation(LinearLayout.HORIZONTAL);
            LinearLayout colH = new LinearLayout(this);
            colH.setOrientation(LinearLayout.VERTICAL);
            colH.addView(codeLabel());
            colH.addView(hostField, margin(dp(0), dp(6), dp(0), 0));
            LinearLayout.LayoutParams colLp = new LinearLayout.LayoutParams(
                    0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f);
            row.addView(colH, colLp);
            LinearLayout colP = new LinearLayout(this);
            colP.setOrientation(LinearLayout.VERTICAL);
            colP.setPadding(dp(12), 0, 0, 0);
            colP.addView(fieldLabel("PIN"));
            colP.addView(pinField, margin(dp(0), dp(6), dp(0), dp(2)));
            TextView pinHint = new TextView(this);
            pinHint.setText("Kosongkan kalau sudah pernah tersambung");
            pinHint.setTextSize(9);
            pinHint.setTextColor(0xFF5B6674);
            colP.addView(pinHint);
            LinearLayout.LayoutParams colPp = new LinearLayout.LayoutParams(
                    0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f);
            row.addView(colP, colPp);
            card.addView(row, margin(dp(0), 0, dp(0), dp(14)));
        } else {
            card.addView(codeLabel());
            card.addView(hostField, margin(dp(0), dp(6), dp(0), dp(14)));
            card.addView(fieldLabel("PIN"));
            card.addView(pinField, margin(dp(0), dp(6), dp(0), dp(4)));
            TextView pinHint = new TextView(this);
            pinHint.setText("Hanya untuk perangkat baru — kosongkan kalau sudah pernah tersambung");
            pinHint.setTextSize(10);
            pinHint.setTextColor(0xFF5B6674);
            card.addView(pinHint, margin(dp(2), 0, dp(0), dp(18)));
        }

        connectBtn = new Button(this);
        connectBtn.setText(CONNECT_LABEL);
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
        errView.setVisibility(View.GONE);
        errView.addTextChangedListener(new android.text.TextWatcher() {
            @Override public void beforeTextChanged(
                    CharSequence c, int a, int b, int d) {}
            @Override public void onTextChanged(
                    CharSequence c, int a, int b, int d) {}
            @Override public void afterTextChanged(android.text.Editable e) {
                errView.setVisibility(e.length() == 0
                        ? View.GONE : View.VISIBLE);
            }
        });
        card.addView(errView, margin(dp(0), dp(12), dp(0), 0));

        // Recently used hosts — tap to refill, long-press to forget.
        recentLabel = fieldLabel("TERAKHIR DIPAKAI");
        recentLabel.setPadding(0, dp(18), 0, dp(2));
        homePanel.addView(recentLabel, new LinearLayout.LayoutParams(
                cardW, LinearLayout.LayoutParams.WRAP_CONTENT));
        recentScroll = new android.widget.HorizontalScrollView(this);
        recentScroll.setHorizontalScrollBarEnabled(false);
        recentRow = new LinearLayout(this);
        recentRow.setOrientation(LinearLayout.HORIZONTAL);
        recentScroll.addView(recentRow);
        homePanel.addView(recentScroll, new LinearLayout.LayoutParams(
                cardW, LinearLayout.LayoutParams.WRAP_CONTENT));
        refreshRecent();

        TextView lanLabel = fieldLabel("PERANGKAT DI LAN");
        lanLabel.setPadding(0, dp(18), 0, 0);
        homePanel.addView(lanLabel, new LinearLayout.LayoutParams(
                cardW, LinearLayout.LayoutParams.WRAP_CONTENT));
        lanList = new LinearLayout(this);
        lanList.setOrientation(LinearLayout.VERTICAL);
        homePanel.addView(lanList, new LinearLayout.LayoutParams(
                cardW, LinearLayout.LayoutParams.WRAP_CONTENT));
        refreshLanList();

        if (!land) {
            TextView foot = new TextView(this);
            foot.setText("Sentuh di luar kontrol = mouse · tombol kembali = menu jeda");
            foot.setTextSize(11);
            foot.setTextColor(0xFF5B6674);
            LinearLayout.LayoutParams footLp = new LinearLayout.LayoutParams(
                    LinearLayout.LayoutParams.WRAP_CONTENT,
                    LinearLayout.LayoutParams.WRAP_CONTENT);
            footLp.setMargins(0, dp(20), 0, 0);
            homePanel.addView(foot, footLp);
        }

        setContentView(root);
        // Home screen: pan the window so a focused field stays above the
        // keyboard (the fullscreen theme never resizes).
        getWindow().setSoftInputMode(
                android.view.WindowManager.LayoutParams.SOFT_INPUT_ADJUST_PAN);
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

        lanScan = new LanScan(this, handler, new LanScan.Listener() {
            public void onHost(String key, String name, String addr) {
                lanHosts.put(key, new String[]{name, addr});
                refreshLanList();
            }
            public void onLost(String key) {
                if (lanHosts.remove(key) != null) refreshLanList();
            }
        });
        lanScan.start();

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

    }

    // ---- ui helpers -------------------------------------------------

    /** `"aus=42"` → 42 from the compact stats string; -1 if missing. */
    private static long statNum(String line, String key) {
        int i = line.indexOf(key + "=");
        if (i < 0) return -1;
        i += key.length() + 1;
        int j = i;
        while (j < line.length() && Character.isDigit(line.charAt(j))) j++;
        try {
            return Long.parseLong(line.substring(i, j));
        } catch (NumberFormatException e) {
            return -1;
        }
    }

    /** Raw connect errors → one-line Bahasa hints users can act on. */
    private String friendlyError(String raw) {
        if (raw == null) raw = "";
        String s = raw.toLowerCase();
        if (s.contains("changed") && s.contains("refusing"))
            return "Sertifikat host berubah. Kalau host memang diinstal ulang, "
                    + "buka Pengaturan → Lupakan host tepercaya";
        if (s.contains("too many"))
            return "Terlalu banyak PIN salah — coba lagi sebentar lagi";
        if (s.contains("full"))
            return "Host penuh — tunggu ada pemain yang keluar";
        if (s.contains("pin") || s.contains("pairing"))
            return "PIN salah atau perangkat belum dipairing ke host";
        if (s.contains("registered") || s.contains("unknown host"))
            return "Kode tidak dikenali — host sedang tidak berbagi";
        if (s.contains("timed out") || s.contains("timeout"))
            return "Timeout — host tidak bisa dijangkau";
        if (s.contains("refused"))
            return "Koneksi ditolak oleh host";
        return "Gagal connect: " + raw;
    }

    /** One row per discovered LAN host: name + a join shortcut. */
    private void refreshLanList() {
        lanList.removeAllViews();
        if (lanHosts.isEmpty()) {
            TextView empty = new TextView(this);
            empty.setText("Mencari host di jaringan ini…");
            empty.setTextSize(12);
            empty.setTextColor(0xFF5B6674);
            lanList.addView(empty, margin(0, dp(8), 0, 0));
            return;
        }
        for (java.util.Map.Entry<String, String[]> e : lanHosts.entrySet()) {
            String[] h = e.getValue();
            LinearLayout row = new LinearLayout(this);
            row.setOrientation(LinearLayout.HORIZONTAL);
            row.setGravity(android.view.Gravity.CENTER_VERTICAL);
            row.setBackground(ripple(strokedPill(0xFF151D2B, 0xFF2A3648, 14), 14));
            row.setPadding(dp(14), dp(6), dp(8), dp(6));
            LinearLayout col = new LinearLayout(this);
            col.setOrientation(LinearLayout.VERTICAL);
            TextView name = new TextView(this);
            name.setText(h[0]);
            name.setTextColor(0xFFE8EDF2);
            name.setTextSize(14);
            name.setSingleLine(true);
            col.addView(name);
            TextView sub = new TextView(this);
            sub.setText(h[1]);
            sub.setTextColor(0xFF5B6674);
            sub.setTextSize(10);
            col.addView(sub);
            row.addView(col, new LinearLayout.LayoutParams(
                    0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f));
            Button join = new Button(this);
            join.setText("Gabung");
            join.setTextSize(12);
            join.setTypeface(null, android.graphics.Typeface.BOLD);
            join.setTextColor(0xFFFFFFFF);
            join.setAllCaps(false);
            join.setMinHeight(dp(36));
            join.setMinimumHeight(dp(36));
            join.setPadding(dp(16), 0, dp(16), 0);
            join.setBackground(connectBg());
            String addr = h[1];
            join.setOnClickListener(v -> {
                hostField.setText(addr);
                startSession(addr, pinField.getText().toString().trim());
            });
            row.addView(join);
            lanList.addView(row, margin(0, dp(8), 0, 0));
        }
    }

    private static final String CONNECT_LABEL = "Gabung";

    private void toast(String msg) {
        android.widget.Toast.makeText(this, msg,
                android.widget.Toast.LENGTH_SHORT).show();
    }

    private String versionName() {
        try {
            String v = getPackageManager()
                    .getPackageInfo(getPackageName(), 0).versionName;
            return v == null ? "0.1" : v;
        } catch (Exception e) {
            return "?";
        }
    }

    /** Name shown in the host's roster: the user's choice, else the model. */
    private String playerName() {
        String n = prefs.getString("dev_name", "").trim();
        StringBuilder b = new StringBuilder();
        for (int i = 0; i < n.length() && b.length() < 32; i++) {
            char c = n.charAt(i);
            if (!Character.isISOControl(c)) b.append(c);
        }
        return b.length() > 0 ? b.toString() : deviceName();
    }

    /** Forget every pinned host certificate. */
    private void forgetHosts() {
        java.io.File f = new java.io.File(getFilesDir(), "id/known_hosts.txt");
        if (!f.exists() || f.delete()) {
            toast("Host tepercaya dilupakan");
        } else {
            toast("Gagal menghapus daftar host tepercaya");
        }
    }

    /** "KODE" caption with a paste shortcut that reads a shared invite. */
    private View codeLabel() {
        LinearLayout row = new LinearLayout(this);
        row.setOrientation(LinearLayout.HORIZONTAL);
        row.setGravity(android.view.Gravity.CENTER_VERTICAL);
        row.addView(fieldLabel("KODE"), new LinearLayout.LayoutParams(
                0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f));
        TextView paste = new TextView(this);
        paste.setText("Tempel");
        paste.setTextSize(11);
        paste.setTypeface(null, android.graphics.Typeface.BOLD);
        paste.setTextColor(0xFF4C8DFF);
        paste.setPadding(dp(10), 0, dp(2), 0);
        paste.setOnClickListener(v -> pasteInvite());
        row.addView(paste);
        return row;
    }

    /** Fill code (+ PIN) from the clipboard, e.g. "k3h7q2mx / PIN 927813". */
    private void pasteInvite() {
        String text = "";
        try {
            ClipboardManager cm =
                    (ClipboardManager) getSystemService(CLIPBOARD_SERVICE);
            if (cm.hasPrimaryClip()) {
                ClipData c = cm.getPrimaryClip();
                if (c != null && c.getItemCount() > 0
                        && c.getItemAt(0).getText() != null) {
                    text = c.getItemAt(0).getText().toString();
                }
            }
        } catch (Exception ignored) {}
        Invite inv = Invite.parse(text);
        if (inv == null) {
            toast("Tidak ada kode di clipboard");
            return;
        }
        hostField.setText(inv.host);
        if (inv.pin != null) {
            pinField.setText(inv.pin);
            toast("Kode dan PIN ditempel");
        } else {
            pinField.requestFocus();
            toast("Kode ditempel");
        }
    }

    // ---- recent hosts -----------------------------------------------

    private java.util.List<String> recentHosts() {
        java.util.List<String> out = new java.util.ArrayList<>();
        for (String r : prefs.getString("recent", "").split("\n")) {
            if (!r.trim().isEmpty()) out.add(r.trim());
        }
        return out;
    }

    private void saveRecent(java.util.List<String> list) {
        prefs.edit().putString("recent", android.text.TextUtils.join("\n",
                list.subList(0, Math.min(5, list.size())))).apply();
    }

    private void rememberRecent(String addr) {
        java.util.List<String> l = recentHosts();
        l.remove(addr);
        l.add(0, addr);
        saveRecent(l);
    }

    private void refreshRecent() {
        if (recentRow == null) return;
        recentRow.removeAllViews();
        java.util.List<String> l = recentHosts();
        int vis = l.isEmpty() ? View.GONE : View.VISIBLE;
        recentLabel.setVisibility(vis);
        recentScroll.setVisibility(vis);
        for (String addr : l) {
            TextView chip = new TextView(this);
            chip.setText(addr);
            chip.setTextSize(12);
            chip.setTextColor(0xFFC9D4E0);
            chip.setSingleLine(true);
            chip.setPadding(dp(14), dp(8), dp(14), dp(8));
            chip.setBackground(ripple(
                    strokedPill(0xFF151D2B, 0xFF2A3648, 16), 16));
            chip.setOnClickListener(v -> {
                hostField.setText(addr);
                pinField.requestFocus();
            });
            chip.setOnLongClickListener(v -> {
                java.util.List<String> cur = recentHosts();
                cur.remove(addr);
                saveRecent(cur);
                refreshRecent();
                toast("Dihapus dari daftar");
                return true;
            });
            recentRow.addView(chip, margin(0, dp(8), dp(8), 0));
            // margin() is MATCH_PARENT wide; a chip must wrap.
            chip.getLayoutParams().width =
                    LinearLayout.LayoutParams.WRAP_CONTENT;
        }
    }

    /** Settings row with a trailing switch. */
    private LinearLayout switchRow(String title, String sub, boolean on,
                                   java.util.function.Consumer<Boolean> cb) {
        LinearLayout row = settingsRow(title, sub);
        Toggle sw = new Toggle(this, on);
        sw.setListener(c -> cb.accept(c));
        row.addView(sw);
        row.setOnClickListener(v -> sw.toggle());
        return row;
    }

    /** Touch feedback clipped to the rounded shape of {@code bg}. */
    private android.graphics.drawable.Drawable ripple(
            android.graphics.drawable.Drawable bg, int rDp) {
        return new android.graphics.drawable.RippleDrawable(
                android.content.res.ColorStateList.valueOf(0x33FFFFFF),
                bg, pill(0xFFFFFFFF, rDp));
    }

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

    /** Settings row: [title + hint] column then a slot for a trailing
     * widget (value label or chevron) added by the caller. */
    private LinearLayout settingsRow(String title, String sub) {
        LinearLayout row = new LinearLayout(this);
        row.setOrientation(LinearLayout.HORIZONTAL);
        row.setGravity(android.view.Gravity.CENTER_VERTICAL);
        row.setBackground(ripple(strokedPill(0xFF151D2B, 0xFF2A3648, 14), 14));
        row.setPadding(dp(16), dp(14), dp(16), dp(14));
        LinearLayout col = new LinearLayout(this);
        col.setOrientation(LinearLayout.VERTICAL);
        TextView t = new TextView(this);
        t.setText(title);
        t.setTextSize(14);
        t.setTextColor(0xFFFFFFFF);
        col.addView(t);
        TextView s = new TextView(this);
        s.setText(sub);
        s.setTextSize(11);
        s.setTextColor(0xFF5B6674);
        col.addView(s);
        row.addView(col, new LinearLayout.LayoutParams(
                0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f));
        return row;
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

    // ---- control-mode helpers ----------------------------------------

    private ImageButton iconBtn(int resId, View.OnClickListener l) {
        ImageButton b = new ImageButton(this);
        b.setImageResource(resId);
        b.setColorFilter(0xFF8B98A8);
        b.setPadding(dp(10), dp(6), dp(10), dp(6));
        b.setBackground(null);
        b.setOnClickListener(l);
        return b;
    }

    private Button modeBtn(String label, View.OnClickListener l) {
        Button b = new Button(this);
        b.setText(label);
        b.setTextSize(13);
        b.setTextColor(0xFFFFFFFF);
        b.setAllCaps(false);
        b.setMinWidth(0);
        b.setMinimumWidth(0);
        b.setPadding(dp(12), dp(4), dp(12), dp(4));
        b.setBackground(null);
        b.setOnClickListener(l);
        return b;
    }

    /** Apply the current grants + chosen mode to the overlay surfaces. */
    private void applyControls() {
        boolean hasMouse = (grants & 1) != 0,
                hasKbd = (grants & 2) != 0,
                hasPad = (grants & 4) != 0;
        boolean hasPc = hasMouse || hasKbd;
        if (session == 0) {
            padOverlay.setVisibility(View.GONE);
            touchPad.setVisibility(View.GONE);
            fabBar.setVisibility(View.GONE);
            rmbBtn.setVisibility(View.GONE);
            cursorView.setVisibility(View.GONE);
            hideKeyboard();
            if (viewScale != 1f) {
                viewScale = 1f; viewTx = viewTy = 0;
                applyViewTransform();
            }
            return;
        }
        // Pick a legal mode if none / current one got revoked.
        if (controlMode == MODE_CONSOLE && !hasPad) controlMode = -1;
        if (controlMode == MODE_PC && !hasPc) controlMode = -1;
        if (controlMode < 0) {
            controlMode = hasPad ? MODE_CONSOLE
                    : hasPc ? MODE_PC : -1;
        }
        boolean pc = controlMode == MODE_PC;
        if (!pc && viewScale != 1f) {
            // Zoom lives only in touch mode — console mode shows the
            // full picture again.
            viewScale = 1f; viewTx = viewTy = 0;
            applyViewTransform();
        }
        padOverlay.setVisibility(pc ? View.GONE : View.VISIBLE);
        touchPad.setVisibility(pc && hasMouse
                ? View.VISIBLE : View.GONE);

        // Floating cluster: keyboard chip needs the kbd grant, the
        // two mouse-mode chips need the mouse grant.
        fabBar.setVisibility(pc ? View.VISIBLE : View.GONE);
        kbdFab.setVisibility(hasKbd ? View.VISIBLE : View.GONE);
        touchBtn.setVisibility(hasMouse ? View.VISIBLE : View.GONE);
        cursorBtn.setVisibility(hasMouse ? View.VISIBLE : View.GONE);
        touchBtn.setAlpha(mouseMode == MOUSE_TOUCH ? 1f : 0.45f);
        cursorBtn.setAlpha(mouseMode == MOUSE_CURSOR ? 1f : 0.45f);
        touchPad.setMode(mouseMode == MOUSE_TOUCH
                ? TouchPad.MODE_TOUCH : TouchPad.MODE_CURSOR);

        // Trackpad mode: own cursor + a right-click chip. Direct
        // touch needs neither — taps already click where they land.
        boolean cursorMode = pc && hasMouse && mouseMode == MOUSE_CURSOR;
        rmbBtn.setVisibility(cursorMode ? View.VISIBLE : View.GONE);
        if (cursorMode) {
            if (cursorX < 0) {
                cursorX = root.getWidth() / 2f;
                cursorY = root.getHeight() / 2f;
                cursorView.setTranslationX(cursorX);
                cursorView.setTranslationY(cursorY);
            }
            cursorView.setVisibility(View.VISIBLE);
        } else {
            cursorView.setVisibility(View.GONE);
            cursorX = -1;
        }

        if (!(pc && hasKbd)) hideKeyboard();
    }

    private void setMode(int mode) {
        controlMode = mode;
        prefs.edit().putInt("ctl_mode", mode).apply();
        applyControls();
    }

    private String padTplName() {
        switch (padTpl) {
            case PadOverlay.TPL_PS: return "PS5";
            case PadOverlay.TPL_NINTENDO: return "Switch";
            default: return "Xbox";
        }
    }

    // ---- modal menu sheet ---------------------------------------------
    //
    // PPSSPP-style overlay menu: dim scrim + a rounded card of rows.
    // Used for every "dropdown" in the app — the stock PopupMenu is
    // white/system-styled and clashes with the dark UI.

    private static class MenuRow {
        final String label;
        final boolean checked, danger;
        final Runnable action;
        final int icon;             // drawable res, 0 = none
        MenuRow(String l, boolean c, boolean d, Runnable a) {
            this(l, c, d, a, 0);
        }
        MenuRow(String l, boolean c, boolean d, Runnable a, int i) {
            label = l; checked = c; danger = d; action = a; icon = i;
        }
    }

    private void showMenuSheet(String title,
                             java.util.List<MenuRow> rows) {
        dismissMenu();
        FrameLayout scrim = new FrameLayout(this);
        scrim.setBackgroundColor(0xB3000000);
        LinearLayout card = new LinearLayout(this);
        card.setOrientation(LinearLayout.VERTICAL);
        card.setBackground(strokedPill(0xF0151D2B, 0xFF2A3648, 16));
        card.setPadding(dp(10), dp(10), dp(10), dp(10));
        int cardW = Math.min(dp(340),
                getResources().getDisplayMetrics().widthPixels - dp(80));
        scrim.addView(card, new FrameLayout.LayoutParams(
                cardW, FrameLayout.LayoutParams.WRAP_CONTENT,
                android.view.Gravity.CENTER));
        if (title != null) {
            TextView t = new TextView(this);
            t.setText(title);
            t.setTextSize(15);
            t.setTypeface(null, android.graphics.Typeface.BOLD);
            t.setTextColor(0xFF8B98A8);
            t.setLetterSpacing(0.10f);
            t.setPadding(dp(8), dp(4), dp(8), dp(10));
            card.addView(t);
        }
        for (MenuRow r : rows) {
            LinearLayout row = new LinearLayout(this);
            row.setOrientation(LinearLayout.HORIZONTAL);
            row.setGravity(android.view.Gravity.CENTER_VERTICAL);
            row.setPadding(dp(14), dp(12), dp(14), dp(12));
            if (r.icon != 0) {
                android.widget.ImageView ic =
                        new android.widget.ImageView(this);
                ic.setImageResource(r.icon);
                ic.setColorFilter(r.danger ? 0xFFF87171 : 0xFFC9D4E0);
                LinearLayout.LayoutParams ilp =
                        new LinearLayout.LayoutParams(dp(20), dp(20));
                ilp.setMargins(0, 0, dp(12), 0);
                row.addView(ic, ilp);
            }
            TextView lbl = new TextView(this);
            lbl.setText(r.label);
            lbl.setTextSize(14);
            lbl.setTextColor(r.danger ? 0xFFF87171 : 0xFFFFFFFF);
            row.addView(lbl, new LinearLayout.LayoutParams(
                    0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f));
            if (r.checked) {
                TextView c = new TextView(this);
                c.setText("✓");
                c.setTextSize(15);
                c.setTextColor(0xFF4ADE80);
                row.addView(c);
            }
            row.setOnClickListener(v -> {
                r.action.run();
                dismissMenu();
            });
            card.addView(row);
        }
        scrim.setOnClickListener(v -> dismissMenu());
        root.addView(scrim, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.MATCH_PARENT));
        menuSheet = scrim;
    }

    private void dismissMenu() {
        if (menuSheet != null) {
            root.removeView(menuSheet);
            menuSheet = null;
        }
    }

    /** Back during a session — pause menu instead of an instant exit. */
    private void showPauseMenu() {
        boolean hasMouse = (grants & 1) != 0,
                hasKbd = (grants & 2) != 0,
                hasPad = (grants & 4) != 0;
        java.util.List<MenuRow> rows = new java.util.ArrayList<>();
        if (hasPad) rows.add(new MenuRow("Mode console",
                controlMode == MODE_CONSOLE, false,
                () -> setMode(MODE_CONSOLE), R.drawable.ic_gamepad));
        if (hasMouse || hasKbd) {
            String what = hasMouse && hasKbd ? "(Mouse + keyboard)"
                    : hasMouse ? "(Mouse only)" : "(Keyboard only)";
            rows.add(new MenuRow("Mode PC  " + what,
                    controlMode == MODE_PC, false,
                    () -> setMode(MODE_PC), R.drawable.ic_mouse));
        }
        if (controlMode == MODE_PC && hasKbd) {
            rows.add(new MenuRow("Keyboard", kbdVisible, false,
                    this::toggleKeyboard, R.drawable.ic_keyboard));
        }
        rows.add(new MenuRow("Keluar stream", false, true,
                this::stopSession, R.drawable.ic_close));
        showMenuSheet("PAUSED", rows);
    }

    /** Pad skin picker — same XInput wiring, different button art. */
    private void showPadTplMenu(View anchor) {
        java.util.List<MenuRow> rows = new java.util.ArrayList<>();
        String[] names = {"PS5", "Xbox", "Nintendo"};
        int[] tpls = {PadOverlay.TPL_PS, PadOverlay.TPL_XBOX,
                PadOverlay.TPL_NINTENDO};
        for (int i = 0; i < names.length; i++) {
            int t = tpls[i];
            rows.add(new MenuRow(names[i], padTpl == t, false, () -> {
                padTpl = t;
                padOverlay.setTemplate(t);
                tplValue.setText(padTplName());
                prefs.edit().putInt("pad_tpl", padTpl).apply();
            }));
        }
        showMenuSheet("Template gamepad", rows);
    }

    // ---- pad layout editor (opened from settings) ---------------------

    private void openPadEditor() {
        editorOpen = true;
        editorSnapshot = padOverlay.serialize();
        settingsScroll.setVisibility(View.GONE);
        homeScroll.setVisibility(View.GONE);
        waveView.setVisibility(View.GONE);
        gearBtn.setVisibility(View.GONE);
        padOverlay.bringToFront();
        editBar.bringToFront();
        padOverlay.setVisibility(View.VISIBLE);
        padOverlay.setEditing(true);
        editBar.setVisibility(View.VISIBLE);
        android.widget.Toast.makeText(this,
                "Geser kontrol untuk memindahkan — tap untuk memilih",
                android.widget.Toast.LENGTH_SHORT).show();
    }

    /** save=false restores the snapshot taken on open (batal). */
    private void closePadEditor(boolean save) {
        editorOpen = false;
        if (save) savePadLayout();
        else if (!editorSnapshot.isEmpty())
            padOverlay.restore(editorSnapshot);
        padOverlay.setEditing(false);
        editBar.setVisibility(View.GONE);
        if (session == 0) {
            padOverlay.setVisibility(View.GONE);
            homeScroll.setVisibility(View.VISIBLE);
            waveView.setVisibility(View.VISIBLE);
            gearBtn.setVisibility(View.VISIBLE);
        } else {
            applyControls();
        }
    }

    private void savePadLayout() {
        prefs.edit()
                .putString("pad_layout", padOverlay.serialize())
                .apply();
    }

    /** Reassign the XInput action of the selected button slot. */
    private void showRemapMenu(View anchor) {
        if (!padOverlay.selectedRemappable()) return;
        int cur = padOverlay.selectedAction();
        java.util.List<MenuRow> rows = new java.util.ArrayList<>();
        for (int i = 0; i < PadOverlay.ACTION_NAMES.length; i++) {
            int a = i;
            rows.add(new MenuRow(PadOverlay.ACTION_NAMES[i],
                    i == cur, false, () -> {
                        padOverlay.remapSelected(a);
                        remapBtn.setText("Aksi: "
                                + PadOverlay.ACTION_NAMES[a]);
                    }));
        }
        showMenuSheet("Ubah aksi tombol", rows);
    }

    /** Round 46dp icon chip for the floating bar. */
    private android.widget.ImageView modeFab(int icon, Runnable onTap) {
        android.widget.ImageView b = new android.widget.ImageView(this);
        b.setImageResource(icon);
        b.setColorFilter(0xFFC9D4E0);
        b.setScaleType(android.widget.ImageView.ScaleType.CENTER);
        b.setPadding(dp(11), dp(11), dp(11), dp(11));
        b.setBackground(strokedPill(0xB0101824, 0x55384656, 26));
        b.setAlpha(0.75f);
        b.setOnClickListener(v -> onTap.run());
        return b;
    }

    private LinearLayout.LayoutParams fabLp() {
        LinearLayout.LayoutParams lp =
                new LinearLayout.LayoutParams(dp(46), dp(46));
        lp.setMargins(dp(5), 0, dp(5), 0);
        return lp;
    }

    /** Zoom the rendered video around the pinch centroid. */
    private void viewPinch(float factor, float cx, float cy) {
        float ns = Math.max(1f, Math.min(4f, viewScale * factor));
        // Keep the video point under the centroid fixed.
        viewTx = cx - (cx - viewTx) * ns / viewScale;
        viewTy = cy - (cy - viewTy) * ns / viewScale;
        viewScale = ns;
        clampViewTrans();
        applyViewTransform();
    }

    private void viewPan(float dx, float dy) {
        viewTx += dx;
        viewTy += dy;
        clampViewTrans();
        applyViewTransform();
    }

    private void clampViewTrans() {
        float w = root.getWidth(), h = root.getHeight();
        viewTx = Math.max(w * (1 - viewScale), Math.min(0, viewTx));
        viewTy = Math.max(h * (1 - viewScale), Math.min(0, viewTy));
        if (viewScale <= 1.001f) { viewScale = 1f; viewTx = viewTy = 0; }
    }

    private void applyViewTransform() {
        surfaceView.setPivotX(0);
        surfaceView.setPivotY(0);
        surfaceView.setScaleX(viewScale);
        surfaceView.setScaleY(viewScale);
        surfaceView.setTranslationX(viewTx);
        surfaceView.setTranslationY(viewTy);
        touchPad.setViewTransform(viewScale, viewTx, viewTy);
        placeCursor();
    }

    /** Position the drawn cursor — video coords → view coords. */
    private void placeCursor() {
        if (cursorX < 0) return;
        cursorView.setTranslationX(cursorX * viewScale + viewTx);
        cursorView.setTranslationY(cursorY * viewScale + viewTy);
    }

    private void setMouseMode(int m) {
        mouseMode = m;
        prefs.edit().putInt("mouse_mode", m).apply();
        // View zoom is a touch-mode feature — leaving it resets the
        // picture back to full view.
        if (m != MOUSE_TOUCH && viewScale != 1f) {
            viewScale = 1f; viewTx = viewTy = 0;
            applyViewTransform();
        }
        applyControls();
    }

    private void toggleKeyboard() {
        android.view.inputmethod.InputMethodManager imm =
                (android.view.inputmethod.InputMethodManager)
                        getSystemService(INPUT_METHOD_SERVICE);
        if (imeUp) {
            imm.hideSoftInputFromWindow(
                    surfaceView.getWindowToken(), 0);
        } else {
            surfaceView.requestFocus();
            imm.showSoftInput(surfaceView,
                    android.view.inputmethod.InputMethodManager
                            .SHOW_IMPLICIT);
        }
    }

    private void hideKeyboard() {
        android.view.inputmethod.InputMethodManager imm =
                (android.view.inputmethod.InputMethodManager)
                        getSystemService(INPUT_METHOD_SERVICE);
        imm.hideSoftInputFromWindow(surfaceView.getWindowToken(), 0);
    }

    /** One press+release of a PS/2 set-1 scancode (bit16 = extended). */
    private void sendScancode(int sc) {
        if (session == 0) return;
        PtNative.nativeKey(session, sc, true);
        PtNative.nativeKey(session, sc, false);
    }

    /** Mouse wheel — dy in notches (positive = scroll up). */
    private void sendWheel(int notches) {
        if (session != 0)
            PtNative.nativeWheel(session, 0, notches * 120);
    }

    /** Name shown in the host's player roster. */
    private static String deviceName() {
        String m = android.os.Build.MODEL;
        return (m == null || m.trim().isEmpty()) ? "android" : m.trim();
    }

    private void startSession(String addr, String pin) {
        if (session != 0) return;
        if (addr.isEmpty()) {
            errView.setText("Isi kode atau alamat host dulu");
            hostField.requestFocus();
            return;
        }
        errView.setText("");
        android.view.inputmethod.InputMethodManager imm =
                (android.view.inputmethod.InputMethodManager)
                        getSystemService(INPUT_METHOD_SERVICE);
        if (imm != null) imm.hideSoftInputFromWindow(root.getWindowToken(), 0);
        connectBtn.setEnabled(false);
        connectBtn.setText("Menghubungkan…");
        final String idDir = getFilesDir().getAbsolutePath() + "/id";
        new Thread(() -> {
            long h = PtNative.nativeConnect(idDir, addr, pin, playerName());
            if (h == 0) {
                handler.post(() -> {
                    errView.setText(
                            friendlyError(PtNative.nativeLastError()));
                    connectBtn.setEnabled(true);
                    connectBtn.setText(CONNECT_LABEL);
                });
                return;
            }
            session = h;
            running = true;
            grants = PtNative.nativeGrants(h); // may upgrade once msg lands
            prefs.edit()
                    .putString("last_host", addr)
                    .apply();
            rememberRecent(addr);
            handler.post(() -> {
                refreshRecent();
                getWindow().setSoftInputMode(android.view.WindowManager
                        .LayoutParams.SOFT_INPUT_ADJUST_UNSPECIFIED);
                if (editorOpen) closePadEditor(true);
                dismissMenu();
                settingsScroll.setVisibility(View.GONE);
                gearBtn.setVisibility(View.GONE);
                homeScroll.setVisibility(View.GONE);
                waveView.setVisibility(View.GONE);
                errView.setText("");
                statusView.setText("Menghubungkan ke host…");
                statusView.setVisibility(View.VISIBLE);
                applyControls();
            });
            startVideo(h);
            startAudio(h);
            if (clipSync) startClipboard(h);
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
        ovrButtons = phyButtons = 0;
        ovrLt = ovrRt = ovrLx = ovrLy = ovrRx = ovrRy = 0;
        phyLt = phyRt = phyLx = phyLy = phyRx = phyRy = 0;
        controlMode = -1;
        grants = 0x7;
        lastClip = "";
        dismissMenu();
        handler.post(this::applyControls);
        getWindow().setSoftInputMode(
                android.view.WindowManager.LayoutParams.SOFT_INPUT_ADJUST_PAN);
        homeScroll.setVisibility(View.VISIBLE);
        waveView.setVisibility(View.VISIBLE);
        gearBtn.setVisibility(View.VISIBLE);
        statsView.setText("");
        stallTicks = 0;
        statusView.setVisibility(View.GONE);
        connectBtn.setEnabled(true);
        connectBtn.setText(CONNECT_LABEL);
    }

    // ---- video -----------------------------------------------------

    /** Upper bound for one access unit fed to the decoder. */
    private static final int MAX_AU_BYTES = 4 * 1024 * 1024;
    private long lastIdrAsk = 0;

    /** A decoder for `mime` rendering to `target`, tuned for low latency. */
    private MediaCodec openVideoDecoder(String mime, Surface target,
                                        boolean adaptive) throws java.io.IOException {
        MediaCodec c = MediaCodec.createDecoderByType(mime);
        try {
            MediaFormat fmt = MediaFormat.createVideoFormat(mime, 1280, 720);
            // The default input buffer is sized for 720p; a high-bitrate
            // keyframe is larger and would overflow it.
            fmt.setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, MAX_AU_BYTES);
            // The host tags its streams BT.709 limited range; say so, in
            // case a bitstream carries no colour description.
            fmt.setInteger(MediaFormat.KEY_COLOR_STANDARD,
                    MediaFormat.COLOR_STANDARD_BT709);
            fmt.setInteger(MediaFormat.KEY_COLOR_RANGE,
                    MediaFormat.COLOR_RANGE_LIMITED);
            fmt.setInteger(MediaFormat.KEY_COLOR_TRANSFER,
                    MediaFormat.COLOR_TRANSFER_SDR_VIDEO);
            // Realtime priority + the low-latency decode mode (API 30+;
            // older decoders ignore the unknown key).
            fmt.setInteger(MediaFormat.KEY_PRIORITY, 0);
            fmt.setInteger("low-latency", 1);
            if (adaptive) {
                // Lets the decoder follow a host resolution change without
                // being reconfigured.
                fmt.setInteger(MediaFormat.KEY_MAX_WIDTH, 3840);
                fmt.setInteger(MediaFormat.KEY_MAX_HEIGHT, 2160);
            }
            c.configure(fmt, target, null, 0);
            c.start();
            return c;
        } catch (RuntimeException e) {
            c.release();
            throw e;
        }
    }

    private void startVideo(long h) {
        videoThread = new Thread(() -> {
            MediaCodec codec = null;
            // The surface the codec currently renders to. The activity's
            // Surface is destroyed when the app goes to the background and
            // a new one appears on return — the codec must follow it, or
            // the picture stays frozen after the user comes back.
            Surface bound = null;
            Surface failed = null;
            try {
                while (surface == null && running) Thread.sleep(20);
                // Wait for the host's codec announce (≤3 s), then pick
                // the matching decoder mime — h264 by default.
                int vc = -1;
                // The host announces within ~5 s of a join.
                for (int i = 0; i < 300 && vc < 0 && running; i++) {
                    vc = PtNative.nativeCodec(h);
                    if (vc < 0) Thread.sleep(20);
                }
                bound = surface;
                if (bound == null || !running) return;
                String mime = vc == 1 ? "video/hevc" : "video/avc";
                try {
                    codec = openVideoDecoder(mime, bound, true);
                } catch (RuntimeException e) {
                    android.util.Log.w("pt", "adaptive decoder refused: " + e);
                    codec = openVideoDecoder(mime, bound, false);
                }
                MediaCodec.BufferInfo info = new MediaCodec.BufferInfo();
                long pts = 0;
                while (running) {
                    Surface cur = surface;
                    if (cur != null && cur != bound && cur != failed) {
                        try {
                            codec.setOutputSurface(cur);
                            bound = cur;
                            // Frames decoded while nothing was on screen are
                            // gone; start the picture from a keyframe.
                            PtNative.nativeRequestIdr(h);
                        } catch (RuntimeException e) {
                            android.util.Log.w("pt", "setOutputSurface: " + e);
                            failed = cur;
                        }
                    }
                    boolean render = cur != null && cur == bound;
                    byte[] au = PtNative.nativeNextAu(h, 10);
                    if (au == null) {
                        int out = codec.dequeueOutputBuffer(info, 3000);
                        if (out >= 0) codec.releaseOutputBuffer(out, render);
                        continue;
                    }
                    int idx = codec.dequeueInputBuffer(10000);
                    boolean queued = false;
                    if (idx >= 0) {
                        ByteBuffer buf = codec.getInputBuffer(idx);
                        buf.clear();
                        if (au.length <= buf.capacity()) {
                            buf.put(au);
                            codec.queueInputBuffer(idx, 0, au.length, pts += 33333, 0);
                            queued = true;
                        } else {
                            codec.queueInputBuffer(idx, 0, 0, 0, 0);
                        }
                    }
                    if (!queued) {
                        // A dropped AU is a hole in the reference chain:
                        // ask for a fresh keyframe (rate-limited).
                        long now = android.os.SystemClock.elapsedRealtime();
                        if (now - lastIdrAsk > 500) {
                            lastIdrAsk = now;
                            PtNative.nativeRequestIdr(h);
                        }
                    }
                    for (;;) {
                        int out = codec.dequeueOutputBuffer(info, 0);
                        if (out < 0) break;
                        codec.releaseOutputBuffer(out, render);
                    }
                }
            } catch (Exception e) {
                handler.post(() -> errView.setText("Video: " + e));
            } finally {
                if (codec != null) try { codec.stop(); codec.release(); } catch (Exception ignored) {}
            }
        });
        videoThread.start();
    }

    // ---- audio (best effort: opus → AudioTrack) ---------------------

    /** Playout track: ~30-40 ms buffer, game usage. */
    private AudioTrack newAudioTrack() {
        return new AudioTrack.Builder()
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
    }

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
                            "Audio off: decoder Opus tidak ada di HP ini",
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
                track = newAudioTrack();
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
                            int wrote = track.write(b, 0, b.length);
                            if (wrote < 0) {
                                // Headphones unplugged / Bluetooth dropped:
                                // the track is dead (ERROR_DEAD_OBJECT) and
                                // would stay silent forever. Rebuild it on
                                // the new route.
                                android.util.Log.w("pt", "AudioTrack write " + wrote + " — rebuilding");
                                try { track.release(); } catch (Exception ignored) {}
                                Thread.sleep(150);
                                track = newAudioTrack();
                                track.play();
                            } else {
                                aPcm += wrote;
                                aOut++;
                            }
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

    // ---- shared text clipboard --------------------------------------

    /**
     * Clipboard bridge while a session runs: inbound host clips arrive
     * via nativeClipboard (take-once) and are set on the system
     * clipboard; local copies are polled and pushed to the host.
     * `lastClip` suppresses the send↔apply loop both ways.
     */
    private void startClipboard(long h) {
        final ClipboardManager cm =
                (ClipboardManager) getSystemService(CLIPBOARD_SERVICE);
        clipThread = new Thread(() -> {
            // Absorb the pre-session clip so only CHANGES during the
            // session are pushed — joining must not dump whatever the
            // user had lying on the device clipboard to the host.
            try {
                if (cm.hasPrimaryClip()) {
                    ClipData c0 = cm.getPrimaryClip();
                    if (c0 != null && c0.getItemCount() > 0
                            && c0.getItemAt(0).getText() != null) {
                        lastClip = c0.getItemAt(0).getText().toString();
                    }
                }
            } catch (Exception ignored) {}
            while (running) {
                String remote = PtNative.nativeClipboard(h);
                if (remote != null && !remote.isEmpty()
                        && !remote.equals(lastClip)) {
                    lastClip = remote;
                    handler.post(() -> cm.setPrimaryClip(
                            ClipData.newPlainText("play-together", remote)));
                    // The set lands on the main thread — give it a beat
                    // so the read below can't push our own clip back.
                    try { Thread.sleep(250); } catch (InterruptedException e) { return; }
                    continue;
                }
                try {
                    if (cm.hasPrimaryClip()) {
                        ClipData clip = cm.getPrimaryClip();
                        if (clip != null && clip.getItemCount() > 0) {
                            CharSequence t = clip.getItemAt(0).getText();
                            if (t != null) {
                                String s = t.toString();
                                if (!s.isEmpty() && !s.equals(lastClip)) {
                                    lastClip = s;
                                    PtNative.nativeSendClipboard(h, s);
                                }
                            }
                        }
                    }
                } catch (Exception e) {
                    android.util.Log.w("pt", "clipboard read: " + e);
                }
                try { Thread.sleep(700); } catch (InterruptedException e) { return; }
            }
        });
        clipThread.start();
    }

    // ---- stats ------------------------------------------------------

    private final Runnable statsTick = new Runnable() {
        @Override public void run() {
            if (session != 0) {
                // Connection died underneath us — say so and fold back
                // to home instead of leaving a frozen last frame.
                if (!PtNative.nativeAlive(session)) {
                    android.util.Log.w("pt", "connection lost");
                    android.widget.Toast.makeText(MainActivity.this,
                            "Koneksi putus",
                            android.widget.Toast.LENGTH_LONG).show();
                    stopSession();
                    return;
                }
                // Full counters go to logcat; users only see fps + latency.
                String raw = PtNative.nativeStats(session);
                android.util.Log.i("pt",
                        raw
                        + " a_in=" + aIn + " a_out=" + aOut + " a_pcm=" + aPcm
                        + " [" + aFmt + "]");
                String[] p = PtNative.nativePerf(session).split(" ");
                if (p.length < 2) p = new String[]{"0", "0"}; // session just closed
                statsView.setText(p[0] + " fps\n" + p[1] + " ms");
                // Pre-first-frame stage text so the black screen explains
                // itself; aus>0 means at least one frame has been drawn.
                long aus = statNum(raw, "aus"), shards = statNum(raw, "shards");
                int fps;
                try {
                    fps = Integer.parseInt(p[0]);
                } catch (NumberFormatException e) {
                    fps = -1;
                }
                if (aus <= 0) {
                    stallTicks = 0;
                    statusView.setText(shards <= 0
                            ? "Menghubungkan ke host…"
                            : "Menunggu keyframe dari host…");
                    statusView.setVisibility(View.VISIBLE);
                } else if (fps <= 0) {
                    // Mid-session stall — could also be a genuinely
                    // static host screen, so wait a few ticks before
                    // calling it a freeze.
                    if (++stallTicks >= 3) {
                        statusView.setText("Memulihkan stream…");
                        statusView.setVisibility(View.VISIBLE);
                    }
                } else {
                    stallTicks = 0;
                    statusView.setVisibility(View.GONE);
                }
                int g = PtNative.nativeGrants(session);
                if (g != grants) {
                    grants = g;
                    applyControls();
                }
            }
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

    /** Merge overlay + physical pad state and push one XInput report. */
    private void padChanged() {
        if (session != 0) {
            PtNative.nativeGamepad(session,
                    ovrButtons | phyButtons,
                    Math.max(ovrLt, phyLt), Math.max(ovrRt, phyRt),
                    phyLx != 0 ? phyLx : ovrLx,
                    phyLy != 0 ? phyLy : ovrLy,
                    phyRx != 0 ? phyRx : ovrRx,
                    phyRy != 0 ? phyRy : ovrRy);
        }
    }

    /** On-screen pad pushes whole-state reports; merged in padChanged. */
    private void onPadOverlay(int b, int lt, int rt, int lx, int ly, int rx, int ry) {
        ovrButtons = b;
        ovrLt = lt; ovrRt = rt;
        ovrLx = lx; ovrLy = ly; ovrRx = rx; ovrRy = ry;
        padChanged();
    }

    /** True when the key event comes from a gamepad/joystick device. */
    private static boolean isPadSource(KeyEvent ev) {
        InputDevice d = ev.getDevice();
        return d == null
                || (d.getSources() & InputDevice.SOURCE_GAMEPAD) != 0
                || (d.getSources() & InputDevice.SOURCE_JOYSTICK) != 0;
    }

    @Override
    public boolean dispatchKeyEvent(KeyEvent event) {
        int code = event.getKeyCode();
        // Back walks UI layers regardless of session state — handled
        // before the session==0 early-out or the matching UP after a
        // stopSession() would fall through to the system and exit.
        if (code == KeyEvent.KEYCODE_BACK) {
            if (event.getAction() == KeyEvent.ACTION_DOWN) {
                if (menuSheet != null) {
                    dismissMenu();
                    backDownOurs = true;
                    return true;
                }
                if (editorOpen) {
                    closePadEditor(false);
                    backDownOurs = true;
                    return true;
                }
                if (settingsScroll.getVisibility() == View.VISIBLE) {
                    settingsScroll.setVisibility(View.GONE);
                    backDownOurs = true;
                    return true;
                }
                if (session != 0) {
                    // Back opens the PPSSPP-style pause menu — the
                    // explicit "Keluar stream" row is what disconnects.
                    showPauseMenu();
                    backDownOurs = true;
                    return true;
                }
                return super.dispatchKeyEvent(event); // home → default
            }
            // We consumed the DOWN, so the paired UP is ours too —
            // swallow it or it would reach the system and finish().
            if (backDownOurs) { backDownOurs = false; return true; }
            return super.dispatchKeyEvent(event);
        }
        if (session == 0) return super.dispatchKeyEvent(event);
        // Hardware volume keys stay with the system — they are not the
        // host's keyboard, and swallowing them left no way to adjust the
        // stream's loudness.
        if (code == KeyEvent.KEYCODE_VOLUME_UP
                || code == KeyEvent.KEYCODE_VOLUME_DOWN
                || code == KeyEvent.KEYCODE_VOLUME_MUTE) {
            return super.dispatchKeyEvent(event);
        }
        boolean down = event.getAction() == KeyEvent.ACTION_DOWN
                || event.getAction() == KeyEvent.ACTION_MULTIPLE;
        if (event.getAction() != KeyEvent.ACTION_DOWN
                && event.getAction() != KeyEvent.ACTION_UP) {
            return super.dispatchKeyEvent(event);
        }
        // Triggers may arrive as buttons on some pads.
        if (code == KeyEvent.KEYCODE_BUTTON_L2) {
            phyLt = down ? 255 : 0; padChanged(); return true;
        }
        if (code == KeyEvent.KEYCODE_BUTTON_R2) {
            phyRt = down ? 255 : 0; padChanged(); return true;
        }
        int bit = mapButton(code);
        if (bit != 0 && isPadSource(event)) {
            phyButtons = down ? phyButtons | bit : phyButtons & ~bit;
            padChanged();
            return true;
        }
        if (!isPadSource(event)) {
            // Physical keyboard (USB/BT): PS/2 set-1 scancode.
            Integer sc = SCANCODES.get(code);
            if (sc != null) {
                if (session != 0) PtNative.nativeKey(session, sc, down);
                return true;
            }
            return true; // swallow other keys during a session
        }
        return super.dispatchKeyEvent(event);
    }

    @Override
    public boolean onGenericMotionEvent(MotionEvent event) {
        if ((event.getSource() & InputDevice.SOURCE_JOYSTICK) != 0
                && event.getAction() == MotionEvent.ACTION_MOVE) {
            phyLx = stick(event.getAxisValue(MotionEvent.AXIS_X));
            phyLy = stick(-event.getAxisValue(MotionEvent.AXIS_Y));
            phyRx = stick(event.getAxisValue(MotionEvent.AXIS_Z));
            phyRy = stick(-event.getAxisValue(MotionEvent.AXIS_RZ));
            phyLt = trig(event.getAxisValue(MotionEvent.AXIS_LTRIGGER));
            phyRt = trig(event.getAxisValue(MotionEvent.AXIS_RTRIGGER));
            // Some pads report triggers as GAS/BRAKE instead.
            if (phyLt == 0)
                phyLt = trig(event.getAxisValue(MotionEvent.AXIS_BRAKE));
            if (phyRt == 0)
                phyRt = trig(event.getAxisValue(MotionEvent.AXIS_GAS));
            // Hat switch = dpad on many pads.
            float hx = event.getAxisValue(MotionEvent.AXIS_HAT_X);
            float hy = event.getAxisValue(MotionEvent.AXIS_HAT_Y);
            int hat = 0;
            if (hy < -0.5f) hat |= B_UP;
            if (hy > 0.5f) hat |= B_DOWN;
            if (hx < -0.5f) hat |= B_LEFT;
            if (hx > 0.5f) hat |= B_RIGHT;
            phyButtons = (phyButtons
                    & ~(B_UP | B_DOWN | B_LEFT | B_RIGHT)) | hat;
            padChanged();
            return true;
        }
        return super.onGenericMotionEvent(event);
    }

    /** Radial-free per-axis deadzone so a resting stick that reads ±0.05
     * doesn't drift the host's camera. The live range is rescaled to the
     * full ±32767. */
    private static int stick(float v) {
        final float dead = 0.12f;
        float a = Math.abs(v);
        if (a < dead) return 0;
        float scaled = Math.min(1f, (a - dead) / (1f - dead));
        return Math.round(Math.signum(v) * scaled * 32767f);
    }

    private static int trig(float v) {
        return Math.max(0, Math.min(255, Math.round(v * 255f)));
    }

    /**
     * Android keyCode → PS/2 set-1 scancode for physical keyboards.
     * Bit16 marks extended keys (E0 prefix) — the host's injector turns
     * it into KEYEVENTF_EXTENDEDKEY.
     */
    private static final java.util.HashMap<Integer, Integer> SCANCODES =
            new java.util.HashMap<>();
    static {
        int[] letter = {
                0x1E, 0x30, 0x2E, 0x20, 0x12, 0x21, 0x22, 0x23, 0x17,
                0x24, 0x25, 0x26, 0x32, 0x31, 0x18, 0x19, 0x10, 0x13,
                0x1F, 0x14, 0x16, 0x2F, 0x11, 0x2D, 0x15, 0x2C};
        for (int i = 0; i < 26; i++)
            SCANCODES.put(KeyEvent.KEYCODE_A + i, letter[i]);
        for (int i = 0; i <= 9; i++)  // KEYCODE_0..9 → 0=0x0B, 1..9=0x02..0x0A
            SCANCODES.put(KeyEvent.KEYCODE_0 + i, i == 0 ? 0x0B : 0x01 + i);
        int[][] m = {
                {KeyEvent.KEYCODE_ENTER, 0x1C},
                {KeyEvent.KEYCODE_ESCAPE, 0x01},
                {KeyEvent.KEYCODE_DEL, 0x0E},            // backspace
                {KeyEvent.KEYCODE_TAB, 0x0F},
                {KeyEvent.KEYCODE_SPACE, 0x39},
                {KeyEvent.KEYCODE_MINUS, 0x0C},
                {KeyEvent.KEYCODE_EQUALS, 0x0D},
                {KeyEvent.KEYCODE_LEFT_BRACKET, 0x1A},
                {KeyEvent.KEYCODE_RIGHT_BRACKET, 0x1B},
                {KeyEvent.KEYCODE_BACKSLASH, 0x2B},
                {KeyEvent.KEYCODE_SEMICOLON, 0x27},
                {KeyEvent.KEYCODE_APOSTROPHE, 0x28},
                {KeyEvent.KEYCODE_GRAVE, 0x29},
                {KeyEvent.KEYCODE_COMMA, 0x33},
                {KeyEvent.KEYCODE_PERIOD, 0x34},
                {KeyEvent.KEYCODE_SLASH, 0x35},
                {KeyEvent.KEYCODE_SHIFT_LEFT, 0x2A},
                {KeyEvent.KEYCODE_SHIFT_RIGHT, 0x36},
                {KeyEvent.KEYCODE_CTRL_LEFT, 0x1D},
                {KeyEvent.KEYCODE_CTRL_RIGHT, 0x10000 | 0x1D},
                {KeyEvent.KEYCODE_ALT_LEFT, 0x38},
                {KeyEvent.KEYCODE_ALT_RIGHT, 0x10000 | 0x38},
                {KeyEvent.KEYCODE_META_LEFT, 0x10000 | 0x5B},
                {KeyEvent.KEYCODE_META_RIGHT, 0x10000 | 0x5C},
                {KeyEvent.KEYCODE_DPAD_UP, 0x10000 | 0x48},
                {KeyEvent.KEYCODE_DPAD_DOWN, 0x10000 | 0x50},
                {KeyEvent.KEYCODE_DPAD_LEFT, 0x10000 | 0x4B},
                {KeyEvent.KEYCODE_DPAD_RIGHT, 0x10000 | 0x4D},
                {KeyEvent.KEYCODE_FORWARD_DEL, 0x10000 | 0x53},
                {KeyEvent.KEYCODE_INSERT, 0x10000 | 0x52},
                {KeyEvent.KEYCODE_MOVE_HOME, 0x10000 | 0x47},
                {KeyEvent.KEYCODE_MOVE_END, 0x10000 | 0x4F},
                {KeyEvent.KEYCODE_PAGE_UP, 0x10000 | 0x49},
                {KeyEvent.KEYCODE_PAGE_DOWN, 0x10000 | 0x51},
                {KeyEvent.KEYCODE_CAPS_LOCK, 0x3A},
                {KeyEvent.KEYCODE_NUM_LOCK, 0x45},
                {KeyEvent.KEYCODE_SCROLL_LOCK, 0x46},
                {KeyEvent.KEYCODE_BREAK, 0x10000 | 0x46}, // Pause
        };
        for (int[] kv : m) SCANCODES.put(kv[0], kv[1]);
        for (int i = 0; i < 10; i++)   // F1..F10 = 0x3B..0x44
            SCANCODES.put(KeyEvent.KEYCODE_F1 + i, 0x3B + i);
        SCANCODES.put(KeyEvent.KEYCODE_F11, 0x57);
        SCANCODES.put(KeyEvent.KEYCODE_F12, 0x58);
        SCANCODES.put(KeyEvent.KEYCODE_NUMPAD_1, 0x4F);
        SCANCODES.put(KeyEvent.KEYCODE_NUMPAD_2, 0x50);
        SCANCODES.put(KeyEvent.KEYCODE_NUMPAD_3, 0x51);
        SCANCODES.put(KeyEvent.KEYCODE_NUMPAD_4, 0x4B);
        SCANCODES.put(KeyEvent.KEYCODE_NUMPAD_5, 0x4C);
        SCANCODES.put(KeyEvent.KEYCODE_NUMPAD_6, 0x4D);
        SCANCODES.put(KeyEvent.KEYCODE_NUMPAD_7, 0x47);
        SCANCODES.put(KeyEvent.KEYCODE_NUMPAD_8, 0x48);
        SCANCODES.put(KeyEvent.KEYCODE_NUMPAD_9, 0x49);
        SCANCODES.put(KeyEvent.KEYCODE_NUMPAD_0, 0x52);
        SCANCODES.put(KeyEvent.KEYCODE_NUMPAD_DOT, 0x53);
        SCANCODES.put(KeyEvent.KEYCODE_NUMPAD_DIVIDE, 0x10000 | 0x35);
        SCANCODES.put(KeyEvent.KEYCODE_NUMPAD_MULTIPLY, 0x37);
        SCANCODES.put(KeyEvent.KEYCODE_NUMPAD_SUBTRACT, 0x4A);
        SCANCODES.put(KeyEvent.KEYCODE_NUMPAD_ADD, 0x4E);
        SCANCODES.put(KeyEvent.KEYCODE_NUMPAD_ENTER, 0x10000 | 0x1C);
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
        if (lanScan != null) lanScan.stop();
        running = false;
        if (session != 0) {
            PtNative.nativeClose(session);
            session = 0;
        }
        super.onDestroy();
    }
}
