<script>
  import { invoke } from "@tauri-apps/api/core";
  import { listen } from "@tauri-apps/api/event";
  import { onMount, onDestroy } from "svelte";
  import {
    Monitor, Gamepad2, Keyboard, Copy, Settings, RefreshCw,
  } from "@lucide/svelte";

  // ---- engine (join side) ---------------------------------------------
  let engineReady = $state(false);
  let state = $state("idle"); // idle | connecting | connected | disconnected | error
  let lastError = $state("");
  let stats = $state(null);
  let summary = $state(null);

  // ---- join form -------------------------------------------------------
  let code = $state(""); // teman → host_id (pt-xxxx-…)
  let pin = $state("");
  let name = $state("player");
  let lanHosts = $state([]);
  let scanning = $state(false);
  let advanced = $state(false);

  // ---- host mode -------------------------------------------------------
  // null = home, "form" = confirm, "live" = sharing
  let hostPhase = $state("idle"); // idle | starting | live
  let hostId = $state("");
  let hostPin = $state("");
  let hostPeers = $state(0);
  let hostError = $state("");
  let hostStopping = false;
  // Channels the host lets guests use.
  let allowMouse = $state(true);
  let allowKbd = $state(true);
  let allowPad = $state(true);
  let audioApps = $state([]);
  let muteApp = $state("");
  let quality = $state("seimbang");

  // ---- navigation ------------------------------------------------------
  let page = $state("computers"); // computers | settings

  // `:` in the code field = direct dial — the user sees which path a join
  // will take before pressing the button.
  const joinPath = $derived(code.trim().includes(":") ? "lan" : "internet");

  let unlisten = [];
  let stopWaves = () => {};

  // ---- animated background (aurora wave, XMB-inspired) -------------------
  let bg;

  const WAVES = [
    // baseY  amp  k(rad/px)  speed  phase  color
    { b: 0.60, a: 46, k: 0.0042, s: 0.50, p: 0.0, c: "rgba(47,109,246,0.14)" },
    { b: 0.70, a: 62, k: 0.0031, s: 0.34, p: 2.1, c: "rgba(90,140,250,0.10)" },
    { b: 0.80, a: 78, k: 0.0024, s: 0.22, p: 4.4, c: "rgba(140,170,255,0.07)" },
  ];

  function startWaves(canvas) {
    const ctx = canvas.getContext("2d");
    let w = 0, h = 0, raf = 0;
    const t0 = performance.now();
    const ro = new ResizeObserver(() => {
      w = canvas.width = canvas.clientWidth;
      h = canvas.height = canvas.clientHeight;
    });
    ro.observe(canvas);
    const draw = (now) => {
      const t = (now - t0) / 1000;
      ctx.clearRect(0, 0, w, h);
      for (const wv of WAVES) {
        ctx.beginPath();
        ctx.moveTo(0, h);
        for (let x = 0; x <= w; x += 8) {
          const y =
            wv.b * h +
            wv.a * Math.sin(x * wv.k + t * wv.s + wv.p) +
            wv.a * 0.35 * Math.sin(x * wv.k * 2.7 - t * wv.s * 1.6);
          ctx.lineTo(x, y);
        }
        ctx.lineTo(w, h);
        ctx.closePath();
        ctx.fillStyle = wv.c;
        ctx.fill();
      }
      raf = requestAnimationFrame(draw);
    };
    raf = requestAnimationFrame(draw);
    return () => {
      cancelAnimationFrame(raf);
      ro.disconnect();
    };
  }

  function newPin() {
    // CSPRNG, rejection-sampled so every PIN is equally likely.
    const buf = new Uint32Array(1);
    const limit = 0x100000000 - (0x100000000 % 9000);
    do {
      crypto.getRandomValues(buf);
    } while (buf[0] >= limit);
    return String(1000 + (buf[0] % 9000));
  }

  onMount(async () => {
    try {
      const cfg = await invoke("get_config");
      if (cfg.player_name) name = cfg.player_name;
      if (cfg.last_host) code = cfg.last_host;
    } catch (e) {
      console.warn("config load", e);
    }
    unlisten.push(
      await listen("engine://event", (ev) => {
        const m = ev.payload;
        if (m.type === "engine_ready") engineReady = true;
        else if (m.type === "state") {
          state = m.state;
          if (m.state !== "error") lastError = "";
        } else if (m.type === "stats") stats = m;
        else if (m.type === "session_summary") summary = m;
        else if (m.type === "error") lastError = m.message;
        else if (m.type === "hosts") {
          lanHosts = m.hosts;
          scanning = false;
        }
      }),
      await listen("engine://exit", () => {
        engineReady = false;
        if (state === "connecting" || state === "connected") {
          state = "error";
          lastError = "Streaming engine berhenti mendadak";
        }
      }),
      await listen("host://event", (ev) => {
        const m = ev.payload;
        if (m.type === "ready") {
          hostId = m.host_id;
          hostPhase = "live";
        } else if (m.type === "peer") {
          // `line` is the host log entry — "client joined" / "client
          // left"; keep the badge at the live count, not join history.
          hostPeers = Math.max(
            0,
            hostPeers + (m.line.includes("left") ? -1 : 1),
          );
        } else if (m.type === "exit") {
          if (hostPhase !== "idle" && !hostStopping) {
            hostError =
              "Host berhenti mendadak — mungkin port 9777 dipakai proses lain";
          }
          hostPhase = "idle";
          hostId = "";
          hostStopping = false;
        }
      })
    );
    try {
      await invoke("engine_start");
    } catch (e) {
      lastError = String(e);
    }
    refreshAudioApps();
    scan(); // fill the LAN shelf on open
    stopWaves = startWaves(bg);
  });

  onDestroy(() => {
    unlisten.forEach((u) => u());
    stopWaves();
  });

  // ---- actions ---------------------------------------------------------
  // WASAPI sessions appear lazily — an app only shows up after it has
  // made a sound — so re-enumerate whenever the picker is opened.
  function refreshAudioApps() {
    invoke("audio_apps")
      .then((apps) => (audioApps = apps))
      .catch(() => {});
  }

  async function startHost() {
    hostError = "";
    hostPeers = 0;
    hostStopping = false;
    hostPin = newPin();
    hostPhase = "starting";
    try {
      await invoke("host_start", {
        pin: hostPin,
        name: name || "pc",
        allowMouse,
        allowKbd,
        allowPad,
        muteApp: muteApp || null,
        quality,
      });
    } catch (e) {
      hostError = String(e);
      hostPhase = "idle";
    }
  }

  async function stopHost() {
    hostStopping = true;
    try {
      await invoke("host_stop");
    } catch (e) {
      hostError = String(e);
    }
    hostPhase = "idle";
    hostId = "";
  }

  async function connect() {
    lastError = "";
    summary = null;
    const config = {
      name,
      show: true,
      watch: true,
      pad: true,
      pin: pin || null,
      force_relay: false,
      direct: null,
      signaling: null,
      host: code.trim(),
      pad_index: null,
      identity_dir: null,
    };
    try {
      await invoke("session_start", { config });
      await invoke("save_ui_config", {
        config: {
          hosts: [],
          last_host: code || null,
          player_name: name,
        },
      });
      await invoke("set_streaming", { streaming: true });
    } catch (e) {
      lastError = String(e);
    }
  }

  async function disconnect() {
    try {
      await invoke("session_stop");
    } finally {
      await invoke("set_streaming", { streaming: false }).catch(() => {});
    }
  }

  async function scan() {
    scanning = true;
    try {
      await invoke("discover");
    } catch (e) {
      lastError = String(e);
      scanning = false;
    }
  }

  // A discovered LAN host dials straight to its address — no rendezvous.
  function joinLan(h) {
    code = h.addrs[0] ?? h.host_id;
    pin = "";
  }

  function copyCode() {
    navigator.clipboard?.writeText(`${hostId} / PIN ${hostPin}`).catch(() => {});
  }

  // Kalau stream window ditutup, munculkan launcher lagi.
  $effect(() => {
    if (state === "disconnected" || state === "error") {
      invoke("set_streaming", { streaming: false }).catch(() => {});
    }
  });
</script>

<div class="app">
  <canvas bind:this={bg} class="bg-waves"></canvas>
  <!-- ============ SIDEBAR (Parsec-style icon rail) ============ -->
  <nav class="rail">
    <img class="rail-logo" src="/icon.png" alt="Play Together" />
    <button
      class="rail-btn"
      class:on={page === "computers"}
      onclick={() => (page = "computers")}
      title="Computers"
    >
      <Monitor size={20} strokeWidth={1.8} />
    </button>
    <button
      class="rail-btn"
      class:on={page === "settings"}
      onclick={() => (page = "settings")}
      title="Settings"
    >
      <Settings size={20} strokeWidth={1.8} />
    </button>
  </nav>

  <main>
    {#if page === "computers"}
      <!-- ============ COMPUTERS ============ -->
      <h1>Computers</h1>
      <p class="sub">
        Hubungkan ke PC kamu atau PC teman dalam mode desktop latensi rendah.
        <button class="reload" onclick={scan} disabled={scanning}>
          <RefreshCw size={12} />
          {scanning ? "Mencari…" : "Reload"}
        </button>
      </p>

      <div class="shelf">
        <!-- PC INI -->
        <div class="pc" class:live={hostPhase === "live"}>
          <Monitor size={40} strokeWidth={1.2} class="pc-icon" />
          <div class="pc-name">PC INI</div>
          <div class="pc-sub">{name || "Kamu"}</div>

          {#if hostPhase === "idle"}
            <button class="share" onclick={startHost}>SHARE</button>
          {:else if hostPhase === "starting"}
            <span class="spinner"></span>
          {:else}
            <div class="share-kv">
              <div>
                <small>KODE</small>
                <div class="code">{hostId || "…"}</div>
              </div>
              <div>
                <small>PIN</small>
                <div class="code">{hostPin}</div>
              </div>
            </div>
            <button class="ghost copy" onclick={copyCode}>
              <Copy size={13} />
              Salin kode
            </button>
            <p class="hint">PIN hanya ditanya ke perangkat baru —
              perangkat yang sudah pernah tersambung langsung masuk.</p>
            <p class="peers">
              {hostPeers > 0 ? `${hostPeers} Pemain terhubung` : "Menunggu pemain…"}
            </p>
            <button class="danger share" onclick={stopHost}>STOP</button>
          {/if}
          {#if hostError}<p class="error">{hostError}</p>{/if}
        </div>

        <!-- PC lain di WiFi yang sama -->
        {#each lanHosts as h}
          <div class="pc">
            <span class="badge">LAN</span>
            <Monitor size={40} strokeWidth={1.2} class="pc-icon" />
            <div class="pc-name">{h.name ?? h.host_id}</div>
            <div class="pc-sub">{h.addrs[0] ?? ""}</div>
            <button class="share" onclick={() => joinLan(h)}>CONNECT</button>
          </div>
        {/each}
        {#if scanning && lanHosts.length === 0}
          <div class="pc placeholder">
            <span class="spinner"></span>
            <div class="pc-sub">Mencari PC di WiFi ini…</div>
          </div>
        {/if}
      </div>

      <div class="spacer"></div>

      <!-- join bar ala Parsec: pojok kanan bawah -->
      <div class="joinbar">
        <input
          bind:value={code}
          placeholder={joinPath === "lan"
            ? "Langsung ke ip:port — LAN"
            : "Kode dari teman atau ip:port — WAN"}
        />
        <input class="pin" bind:value={pin} placeholder="PIN" />
        {#if state === "connected" || state === "connecting"}
          <button class="danger join" onclick={disconnect}>
            {state === "connecting" ? "Batal" : "Putuskan"}
          </button>
        {:else}
          <button class="join" onclick={connect} disabled={!engineReady}>
            {engineReady ? "Join" : "Menyiapkan…"}
          </button>
        {/if}
      </div>

      <p class="status-line">
        {#if lastError}
          <span class="error">{lastError}</span>
        {:else if stats}
          {stats.fps.toFixed(0)} fps · {stats.latency_ms.toFixed(0)} ms ·
          {stats.rtt_ms} ms rtt
        {:else if state !== "idle"}
          {state === "connecting" ? "Menghubungkan…" : state}
        {/if}
      </p>

      {#if summary}
        <div class="card summary">
          <h3>Sesi terakhir</h3>
          <p>
            {summary.duration_secs.toFixed(0)}s · {summary.frames} frame ·
            rata-rata {summary.avg_latency_ms.toFixed(1)} ms
          </p>
        </div>
      {/if}
    {:else}
      <!-- ============ SETTINGS ============ -->
      <h1>Settings</h1>
      <p class="sub">Profil kamu dan opsi saat PC ini dibagikan.</p>

      <div class="card form">
        <label>
          Nama kamu
          <input bind:value={name} placeholder="Nama" />
        </label>
      </div>

      <div class="card form">
        <h3>Saat berbagi</h3>
        <div class="grants">
          <span>Teman boleh pakai:</span>
          <label class="check">
            <input type="checkbox" bind:checked={allowMouse} />
            <Monitor size={16} />
            Mouse
          </label>
          <label class="check">
            <input type="checkbox" bind:checked={allowKbd} />
            <Keyboard size={16} />
            Keyboard
          </label>
          <label class="check">
            <input type="checkbox" bind:checked={allowPad} />
            <Gamepad2 size={16} />
            Gamepad
          </label>
        </div>
        <label>
          Bisukan audio dari (teman tidak dengar, kamu tetap dengar)
          <select bind:value={muteApp} onfocus={refreshAudioApps}>
            <option value="">Tidak ada</option>
            {#each audioApps as a}
              <option value={a.name}>{a.name}</option>
            {/each}
          </select>
        </label>
        <label>
          Kualitas video
          <select bind:value={quality}>
            <option value="hemat">Hemat — 3 Mbps · 30 fps</option>
            <option value="seimbang">Seimbang — 8 Mbps · 30 fps</option>
            <option value="tajam">Tajam — 15 Mbps · 60 fps</option>
          </select>
        </label>
      </div>

      <div class="card form">
        <h3>Jaringan</h3>
        <button class="ghost inline" onclick={scan} disabled={scanning}>
          <RefreshCw size={14} />
          {scanning ? "Mencari…" : "Cari ulang PC di WiFi ini"}
        </button>
        <p class="dim">
          {lanHosts.length} PC ditemukan · Engine {engineReady ? "siap" : "belum siap"}
        </p>
      </div>
    {/if}
  </main>
</div>

<style>
  .app {
    display: flex;
    min-height: 100vh;
    position: relative;
  }
  .bg-waves {
    position: fixed;
    inset: 0;
    width: 100%;
    height: 100%;
    pointer-events: none;
    z-index: 0;
  }
  .rail,
  main {
    position: relative;
    z-index: 1;
  }

  /* ---- sidebar rail ---- */
  .rail {
    width: 64px;
    flex: none;
    background: #0b0f16;
    border-right: 1px solid var(--border);
    display: flex;
    flex-direction: column;
    align-items: center;
    padding: 14px 0;
    gap: 6px;
  }
  .rail-logo {
    width: 36px;
    height: 36px;
    border-radius: 9px;
    margin-bottom: 14px;
  }
  .rail-btn {
    width: 42px;
    height: 42px;
    border-radius: 10px;
    border: none;
    background: transparent;
    color: var(--text-dim);
    display: inline-flex;
    align-items: center;
    justify-content: center;
    cursor: pointer;
    padding: 0;
  }
  .rail-btn:hover {
    background: #151d2b;
    color: var(--text);
  }
  .rail-btn.on {
    background: #1a2740;
    color: var(--accent);
  }

  /* ---- page ---- */
  main {
    flex: 1;
    display: flex;
    flex-direction: column;
    padding: 26px 30px 18px;
    min-width: 0;
  }
  h1 {
    font-size: 24px;
    margin: 0;
    font-weight: 300;
    letter-spacing: 0.01em;
  }
  .sub {
    color: var(--text-dim);
    font-size: 13px;
    margin: 6px 0 20px;
    display: flex;
    align-items: center;
    justify-content: space-between;
  }
  .reload {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    background: transparent;
    border: none;
    color: var(--accent);
    font-size: 12px;
    cursor: pointer;
    padding: 4px 6px;
    border-radius: 6px;
  }
  .reload:hover {
    background: #151d2b;
  }
  .reload:disabled {
    color: var(--text-dim);
  }

  /* ---- computer shelf ---- */
  .shelf {
    display: flex;
    gap: 14px;
    flex-wrap: wrap;
  }
  .pc {
    position: relative;
    width: 196px;
    min-height: 210px;
    background: var(--bg-card);
    border: 1px solid var(--border);
    border-radius: 10px;
    padding: 18px 14px 14px;
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: 8px;
    text-align: center;
  }
  .pc :global(.pc-icon) {
    color: var(--text-dim);
    margin: 8px 0 2px;
  }
  .pc-name {
    font-size: 12px;
    font-weight: 700;
    letter-spacing: 0.08em;
  }
  .pc-sub {
    font-size: 11px;
    color: var(--text-dim);
    word-break: break-all;
  }
  .pc.live {
    border-color: var(--accent);
    width: 240px;
  }
  .pc.placeholder {
    justify-content: center;
    color: var(--text-dim);
  }
  .badge {
    position: absolute;
    top: 10px;
    right: 10px;
    font-size: 9px;
    font-weight: 700;
    letter-spacing: 0.1em;
    padding: 3px 7px;
    border-radius: 6px;
    background: #14341f;
    color: #4ade80;
  }
  .share {
    margin-top: auto;
    width: 100%;
    padding: 10px;
    font-weight: 700;
    letter-spacing: 0.04em;
    font-size: 13px;
  }
  .share-kv {
    display: grid;
    grid-template-columns: 1.4fr 1fr;
    gap: 10px;
    width: 100%;
    text-align: left;
  }
  .share-kv small {
    color: var(--text-dim);
    font-size: 9px;
    letter-spacing: 0.12em;
  }
  .code {
    font-family: monospace;
    font-size: 19px;
    font-weight: 700;
    color: var(--accent);
    word-break: break-all;
  }
  .copy {
    display: inline-flex;
    align-items: center;
    gap: 7px;
    font-size: 12px;
    border-radius: 8px;
  }
  .hint {
    margin: 0;
    font-size: 10.5px;
    color: var(--text-dim);
    opacity: 0.75;
    line-height: 1.35;
  }
  .peers {
    margin: 0;
    font-size: 12px;
    color: var(--text-dim);
  }

  .spacer {
    flex: 1;
  }

  /* ---- join bar ---- */
  .joinbar {
    display: flex;
    gap: 8px;
    align-items: center;
    margin-top: 16px;
  }
  .joinbar input {
    flex: 1;
  }
  .joinbar .pin {
    flex: 0 0 92px;
  }
  .path {
    flex: none;
    font-size: 10px;
    font-weight: 700;
    letter-spacing: 0.08em;
    padding: 5px 9px;
    border-radius: 6px;
    background: #1a2740;
    color: var(--accent);
    white-space: nowrap;
  }
  .path.lan {
    background: #14341f;
    color: #4ade80;
  }
  .join {
    flex: none;
    padding: 10px 22px;
    font-weight: 700;
  }

  /* ---- shared bits ---- */
  .card {
    background: var(--bg-card);
    border: 1px solid var(--border);
    border-radius: 12px;
    padding: 16px 18px;
    display: flex;
    flex-direction: column;
    gap: 12px;
    margin-bottom: 12px;
  }
  .form h3 {
    margin: 0;
    font-size: 14px;
  }
  label {
    display: flex;
    flex-direction: column;
    gap: 6px;
    font-size: 12px;
    color: var(--text-dim);
  }
  .grants {
    display: flex;
    flex-direction: column;
    gap: 6px;
    font-size: 12px;
    color: var(--text-dim);
  }
  .grants .check {
    flex-direction: row;
    align-items: center;
    gap: 8px;
    color: var(--text);
    font-size: 13px;
    cursor: pointer;
  }
  .grants .check :global(svg) {
    color: var(--text-dim);
    flex: none;
  }
  .grants input[type="checkbox"] {
    accent-color: var(--accent);
    width: 15px;
    height: 15px;
  }
  .ghost {
    background: transparent;
    border: 1px solid var(--border);
    padding: 8px 12px;
    color: var(--text);
  }
  .ghost.inline {
    display: inline-flex;
    align-items: center;
    gap: 8px;
    align-self: flex-start;
    font-size: 13px;
    border-radius: 8px;
  }
  .dim {
    color: var(--text-dim);
    font-size: 12px;
    margin: 0;
  }
  .error {
    color: var(--danger);
    font-size: 12px;
    margin: 0;
  }
  .status-line {
    margin: 8px 2px 0;
    font-size: 12px;
    color: var(--text-dim);
    min-height: 16px;
  }
  .spinner {
    width: 28px;
    height: 28px;
    border-radius: 50%;
    border: 3px solid var(--border);
    border-top-color: var(--accent);
    animation: spin 0.8s linear infinite;
    margin: auto;
  }
  @keyframes spin {
    to {
      transform: rotate(360deg);
    }
  }
  .summary {
    margin-top: 10px;
  }
  .summary h3 {
    margin: 0 0 4px;
    font-size: 13px;
  }
  .summary p {
    margin: 0;
    font-size: 12px;
    color: var(--text-dim);
  }
</style>
