<script>
  import { invoke } from "@tauri-apps/api/core";
  import { listen } from "@tauri-apps/api/event";
  import { onMount, onDestroy } from "svelte";
  import {
    Play, Monitor, Gamepad2, Keyboard, Copy, ChevronRight, ChevronDown,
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
  let allowKbd = $state(true);
  let allowPad = $state(true);
  let audioApps = $state([]);
  let muteApp = $state("");

  let unlisten = [];

  function newPin() {
    return String(Math.floor(1000 + Math.random() * 9000));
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
          lastError = "streaming engine berhenti mendadak";
        }
      }),
      await listen("host://event", (ev) => {
        const m = ev.payload;
        if (m.type === "ready") {
          hostId = m.host_id;
          hostPhase = "live";
        } else if (m.type === "peer") {
          hostPeers += 1;
        } else if (m.type === "exit") {
          if (hostPhase !== "idle" && !hostStopping) {
            hostError =
              "host berhenti mendadak — mungkin port 9777 dipakai proses lain";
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
    invoke("audio_apps")
      .then((apps) => (audioApps = apps))
      .catch(() => {});
  });

  onDestroy(() => unlisten.forEach((u) => u()));

  // ---- actions ---------------------------------------------------------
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
        allowKbd,
        allowPad,
        muteApp: muteApp || null,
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

<div class="page">
  <header>
    <span class="logo"><Play size={16} fill="#fff" strokeWidth={0} /></span>
    <h1>Play Together</h1>
  </header>

  <main>
    {#if hostPhase === "idle"}
      <!-- ============ HOME: dua pilihan besar ============ -->
      <div class="choices">
        <div class="card choice">
          <span class="icon"><Monitor size={34} strokeWidth={1.6} /></span>
          <h2>Mainkan di PC ini</h2>
          <p>Bagikan layar PC ini supaya teman bisa nonton & ikut main.</p>
          <div class="grants">
            <span>teman boleh pakai:</span>
            <label class="check">
              <input type="checkbox" bind:checked={allowKbd} />
              <Keyboard size={16} />
              mouse + keyboard
            </label>
            <label class="check">
              <input type="checkbox" bind:checked={allowPad} />
              <Gamepad2 size={16} />
              gamepad
            </label>
          </div>
          <label class="mute">
            bisukan audio dari (teman tidak dengar, kamu tetap dengar)
            <select bind:value={muteApp}>
              <option value="">tidak ada</option>
              {#each audioApps as a}
                <option value={a.name}>{a.name}</option>
              {/each}
            </select>
          </label>
          <button class="wide" onclick={startHost}>MULAI BERBAGI</button>
          {#if hostError}<p class="error">{hostError}</p>{/if}
        </div>

        <div class="card choice">
          <span class="icon"><Gamepad2 size={34} strokeWidth={1.6} /></span>
          <h2>Gabung ke teman</h2>
          <p>Masukkan kode dari PC teman untuk nonton atau ikut main.</p>
          <label>
            Kode dari teman
            <input bind:value={code} placeholder="contoh: u5nuuadh" />
          </label>
          <div class="grid2">
            <label>
              PIN
              <input bind:value={pin} placeholder="4 angka" />
            </label>
            <label>
              Nama kamu
              <input bind:value={name} placeholder="player" />
            </label>
          </div>
          {#if lastError}<p class="error">{lastError}</p>{/if}
          {#if state === "connected" || state === "connecting"}
            <button class="danger wide" onclick={disconnect}>
              {state === "connecting" ? "Batal" : "Putuskan"}
            </button>
          {:else}
            <button class="wide" onclick={connect} disabled={!engineReady}>
              {engineReady ? "GABUNG" : "menyiapkan…"}
            </button>
          {/if}
        </div>
      </div>

      <button class="link" onclick={() => (advanced = !advanced)}>
        {#if advanced}<ChevronDown size={13} />{:else}<ChevronRight size={13} />{/if}
        {advanced ? " sembunyikan lanjutan" : " opsi lanjutan"}
      </button>
      {#if advanced}
        <div class="card">
          <button class="ghost" onclick={scan} disabled={scanning}>
            {scanning ? "mencari…" : "Cari PC di WiFi yang sama"}
          </button>
          {#if lanHosts.length}
            <ul class="host-list">
              {#each lanHosts as h}
                <li>
                  <button class="ghost" onclick={() => (code = h.host_id)}>
                    {h.name ?? h.host_id}
                    <small>{h.addrs.join(", ")}</small>
                  </button>
                </li>
              {/each}
            </ul>
          {/if}
        </div>
      {/if}
    {:else if hostPhase === "starting"}
      <!-- ============ MODE HOST: STARTING ============ -->
      <div class="card live center">
        <span class="spinner"></span>
        <h2>Menyalakan berbagi…</h2>
        <p class="dim">mendaftarkan PC ini — biasanya beberapa detik</p>
      </div>
    {:else}
      <!-- ============ MODE HOST LIVE ============ -->
      <div class="card live">
        <h2>PC ini sedang dibagikan</h2>
        <p class="dim">Suruh teman pilih <b>Gabung ke teman</b>, lalu masukkan:</p>
        <div class="share-code">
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
          <Copy size={14} />
          salin kode
        </button>
        <p class="dim">
          {hostPeers > 0 ? `${hostPeers} pemain terhubung` : "menunggu pemain…"}
        </p>
        <button class="danger wide" onclick={stopHost}>BERHENTI BERBAGI</button>
        {#if hostError}<p class="error">{hostError}</p>{/if}
      </div>
    {/if}

    <p class="status-line">
      {#if stats}
        {stats.fps.toFixed(0)} fps · {stats.latency_ms.toFixed(0)} ms ·
        {stats.rtt_ms} ms rtt
      {:else if state !== "idle"}
        {state === "connecting" ? "menghubungkan…" : state}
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
  </main>
</div>

<style>
  .page {
    max-width: 640px;
    margin: 0 auto;
    padding: 20px 20px;
    min-height: 100vh;
    display: flex;
    flex-direction: column;
  }
  header {
    display: flex;
    align-items: center;
    gap: 10px;
    margin-bottom: 8px;
  }
  .logo {
    width: 28px;
    height: 28px;
    border-radius: 50%;
    background: var(--accent);
    display: inline-flex;
    align-items: center;
    justify-content: center;
    color: #fff;
    flex: none;
  }
  main {
    flex: 1;
    display: flex;
    flex-direction: column;
    justify-content: center;
  }
  h1 {
    font-size: 19px;
    margin: 0;
    letter-spacing: 0.02em;
    font-weight: 600;
  }
  .choices {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: 14px;
  }
  @media (max-width: 560px) {
    .choices {
      grid-template-columns: 1fr;
    }
  }
  .card {
    background: var(--bg-card);
    border: 1px solid var(--border);
    border-radius: 12px;
    padding: 18px;
    display: flex;
    flex-direction: column;
    gap: 12px;
  }
  .choice .icon {
    color: var(--accent);
    display: inline-flex;
    margin-bottom: 2px;
  }
  .choice h2 {
    margin: 0;
    font-size: 16px;
    font-weight: 600;
  }
  .choice p {
    margin: 0;
    font-size: 13px;
    color: var(--text-dim);
    min-height: 34px;
  }
  label {
    display: flex;
    flex-direction: column;
    gap: 6px;
    font-size: 12px;
    color: var(--text-dim);
  }
  .grid2 {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: 10px;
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
  .copy {
    display: inline-flex;
    align-items: center;
    gap: 8px;
    align-self: center;
    border-radius: 8px;
  }
  .spinner {
    width: 30px;
    height: 30px;
    border-radius: 50%;
    border: 3px solid var(--border);
    border-top-color: var(--accent);
    animation: spin 0.8s linear infinite;
  }
  @keyframes spin {
    to { transform: rotate(360deg); }
  }
  .live.center {
    align-items: center;
    text-align: center;
    padding: 34px 18px;
    gap: 10px;
  }
  .grants input[type="checkbox"] {
    accent-color: var(--accent);
    width: 15px;
    height: 15px;
  }
  .wide {
    width: 100%;
    padding: 12px;
    font-weight: 700;
    letter-spacing: 0.03em;
  }
  .error {
    color: var(--danger);
    font-size: 13px;
    margin: 0;
  }
  .link {
    background: none;
    border: none;
    color: var(--text-dim);
    font-size: 12px;
    padding: 10px 2px;
    cursor: pointer;
    text-align: left;
    display: inline-flex;
    align-items: center;
  }
  .ghost {
    background: transparent;
    border: 1px solid var(--border);
    padding: 8px 12px;
    color: var(--text);
  }
  .host-list {
    list-style: none;
    margin: 0;
    padding: 0;
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  .host-list button {
    width: 100%;
    text-align: left;
  }
  .host-list small {
    display: block;
    color: var(--text-dim);
  }
  .live h2 {
    margin: 0;
    font-size: 16px;
  }
  .dim {
    color: var(--text-dim);
    font-size: 13px;
    margin: 0;
  }
  .share-code {
    display: grid;
    grid-template-columns: 2fr 1fr;
    gap: 12px;
  }
  .share-code small {
    color: var(--text-dim);
    font-size: 11px;
    letter-spacing: 0.1em;
  }
  .code {
    font-family: monospace;
    font-size: 20px;
    font-weight: 700;
    color: var(--accent);
    word-break: break-all;
  }
  .status-line {
    margin: 14px 4px 0;
    font-size: 13px;
    color: var(--text-dim);
    min-height: 18px;
  }
  .summary {
    margin-top: 12px;
  }
  .summary h3 {
    margin: 0 0 4px;
    font-size: 14px;
  }
  .summary p {
    margin: 0;
    font-size: 13px;
    color: var(--text-dim);
  }
</style>
