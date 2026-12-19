<script>
  import { invoke } from "@tauri-apps/api/core";
  import { listen } from "@tauri-apps/api/event";
  import { onMount, onDestroy } from "svelte";
  import {
    Monitor, Gamepad2, Keyboard, Mouse, Clipboard, Copy, Check, Settings,
    RefreshCw, Users, Wifi, Globe, Square, Play, History, X,
  } from "@lucide/svelte";

  // ---- engine (join side) ---------------------------------------------
  let engineReady = $state(false);
  let state = $state("idle"); // idle | connecting | connected | disconnected | error
  let lastError = $state("");
  let stats = $state(null);
  let summary = $state(null);

  // ---- join form -------------------------------------------------------
  let code = $state(""); // kode teman, atau ip:port untuk LAN
  let pin = $state("");
  let name = $state("player");
  let lanHosts = $state([]);
  let scanning = $state(false);
  let recent = $state([]); // [{label, host}] — terakhir dipakai
  let lastHost = $state("");
  let pinEl = $state(null);
  let codeEl = $state(null);

  // ---- host mode -------------------------------------------------------
  let hostPhase = $state("idle"); // idle | starting | live
  let hostId = $state("");
  let hostPin = $state("");
  let hostPeers = $state(0);
  let hostError = $state("");
  let hostStatus = $state(""); // warning dari rendezvous ("" = bersih)
  let hostSlow = $state(false); // starting kelamaan -> tawarkan retry
  let hostSlowTimer = null;
  let hostStopping = false;
  // Apa yang boleh dipakai tamu, kualitas video, audio yang disenyapkan.
  let allowMouse = $state(true);
  let allowKbd = $state(true);
  let allowPad = $state(true);
  let allowClipboard = $state(true);
  let joinClipboard = $state(true);
  let audioApps = $state([]);
  let muteApp = $state("");
  let quality = $state("seimbang");

  // ---- ui --------------------------------------------------------------
  let page = $state("computers"); // computers | settings
  let copied = $state(""); // "code" | "pin" | "all" — feedback sesaat
  let saved = $state(false);
  let loaded = $state(false);

  // `:` di kolom kode = dial langsung (LAN) — pengguna melihat jalurnya
  // sebelum menekan tombol.
  const joinPath = $derived(code.trim().includes(":") ? "lan" : "internet");
  const busy = $derived(state === "connecting" || state === "connected");
  const canJoin = $derived(engineReady && code.trim().length > 0 && !busy);

  const STATE_LABEL = {
    idle: "Siap",
    connecting: "Menghubungkan…",
    connected: "Tersambung",
    disconnected: "Terputus",
    error: "Gagal",
  };

  // Pesan mentah dari engine → kalimat yang bisa ditindaklanjuti.
  function friendly(raw) {
    const s = String(raw ?? "").toLowerCase();
    if (s.includes("changed") && s.includes("refusing"))
      return "Sertifikat host berubah — host baru/diinstal ulang, atau ada penyadapan. Kalau kamu yakin host-nya benar: Pengaturan → Keamanan → Lupakan host.";
    if (s.includes("too many wrong pin"))
      return "Terlalu banyak PIN salah — coba lagi sebentar lagi.";
    if (s.includes("pin") && (s.includes("wrong") || s.includes("pairing")))
      return "PIN salah, atau perangkat ini belum dipairing ke host.";
    if (s.includes("timed out") || s.includes("timeout"))
      return "Waktu habis — host tidak bisa dijangkau.";
    if (s.includes("session full") || s.includes("host is full"))
      return "Host penuh — tunggu ada pemain yang keluar.";
    return String(raw);
  }

  const status = $derived.by(() => {
    if (lastError) return { tone: "err", text: friendly(lastError) };
    if (stats && state === "connected") {
      return {
        tone: "ok",
        text: `${stats.fps.toFixed(0)} fps · ${stats.latency_ms.toFixed(0)} ms · ${stats.rtt_ms} ms rtt`,
      };
    }
    if (state !== "idle") {
      return {
        tone: state === "connected" ? "ok" : "info",
        text: STATE_LABEL[state] ?? state,
      };
    }
    return null;
  });

  let unlisten = [];
  let stopWaves = () => {};
  let saveTimer = 0;
  let copyTimer = 0;

  // ---- latar bergelombang (aurora, terinspirasi XMB) ----------------------
  let bg;

  const WAVES = [
    // baseY  amp  k(rad/px)  speed  phase  color
    { b: 0.62, a: 46, k: 0.0042, s: 0.5, p: 0.0, c: "rgba(47,109,246,0.13)" },
    { b: 0.72, a: 62, k: 0.0031, s: 0.34, p: 2.1, c: "rgba(90,140,250,0.09)" },
    { b: 0.82, a: 78, k: 0.0024, s: 0.22, p: 4.4, c: "rgba(140,170,255,0.06)" },
  ];

  function startWaves(canvas) {
    const ctx = canvas.getContext("2d");
    const still = matchMedia("(prefers-reduced-motion: reduce)").matches;
    let w = 0, h = 0, raf = 0;
    const t0 = performance.now();
    const resize = () => {
      const dpr = Math.min(window.devicePixelRatio || 1, 2);
      w = canvas.clientWidth;
      h = canvas.clientHeight;
      canvas.width = Math.round(w * dpr);
      canvas.height = Math.round(h * dpr);
      ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
      if (still) draw(t0);
    };
    const ro = new ResizeObserver(resize);
    ro.observe(canvas);
    function draw(now) {
      const t = (now - t0) / 1000;
      ctx.clearRect(0, 0, w, h);
      for (const wv of WAVES) {
        ctx.beginPath();
        ctx.moveTo(0, h);
        for (let x = 0; x <= w + 8; x += 8) {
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
    }
    const loop = (now) => {
      draw(now);
      raf = requestAnimationFrame(loop);
    };
    // Berhenti menggambar saat jendela disembunyikan (mis. saat streaming).
    const onVis = () => {
      cancelAnimationFrame(raf);
      if (!document.hidden && !still) raf = requestAnimationFrame(loop);
    };
    document.addEventListener("visibilitychange", onVis);
    if (!still) raf = requestAnimationFrame(loop);
    return () => {
      cancelAnimationFrame(raf);
      document.removeEventListener("visibilitychange", onVis);
      ro.disconnect();
    };
  }

  function newPin() {
    // CSPRNG, rejection-sampled supaya tiap PIN sama peluangnya.
    const buf = new Uint32Array(1);
    const limit = 0x100000000 - (0x100000000 % 900000);
    do {
      crypto.getRandomValues(buf);
    } while (buf[0] >= limit);
    return String(100000 + (buf[0] % 900000));
  }

  onMount(async () => {
    try {
      const cfg = await invoke("get_config");
      if (cfg.player_name) name = cfg.player_name;
      if (cfg.last_host) {
        code = cfg.last_host;
        lastHost = cfg.last_host;
      }
      if (Array.isArray(cfg.hosts)) recent = cfg.hosts.slice(0, 5);
      const s = cfg.settings;
      if (s) {
        allowMouse = s.allow_mouse ?? true;
        allowKbd = s.allow_kbd ?? true;
        allowPad = s.allow_pad ?? true;
        allowClipboard = s.allow_clipboard ?? true;
        joinClipboard = s.join_clipboard ?? true;
        quality = s.quality || "seimbang";
        muteApp = s.mute_app || "";
      }
    } catch (e) {
      console.warn("config load", e);
    }
    loaded = true;
    unlisten.push(
      await listen("engine://event", (ev) => {
        const m = ev.payload;
        if (m.type === "engine_ready") engineReady = true;
        else if (m.type === "state") {
          state = m.state;
          if (m.state !== "error") lastError = "";
          if (m.state === "connecting") stats = null;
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
          lastError = "Mesin streaming berhenti mendadak";
        }
      }),
      await listen("host://event", (ev) => {
        const m = ev.payload;
        if (m.type === "ready") {
          hostId = m.host_id;
          hostPhase = "live";
        } else if (m.type === "peer") {
          // `line` = entri log host ("client joined" / "client left");
          // lencana mengikuti jumlah yang sedang tersambung.
          hostPeers = Math.max(
            0,
            hostPeers + (m.line.includes("left") ? -1 : 1),
          );
        } else if (m.type === "status") {
          hostStatus = m.text;
        } else if (m.type === "exit") {
          if (hostPhase !== "idle" && !hostStopping) {
            hostError =
              "Host berhenti mendadak — mungkin port 9777 dipakai proses lain";
          }
          hostPhase = "idle";
          hostId = "";
          hostPeers = 0;
          hostStatus = "";
          hostSlow = false;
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
    scan(); // isi rak LAN saat dibuka
    stopWaves = startWaves(bg);
  });

  onDestroy(() => {
    unlisten.forEach((u) => u());
    stopWaves();
    clearTimeout(saveTimer);
    clearTimeout(copyTimer);
  });

  // ---- simpan otomatis ---------------------------------------------------
  async function persist() {
    try {
      await invoke("save_ui_config", {
        config: {
          hosts: recent,
          last_host: lastHost || null,
          player_name: name.trim() || "player",
          settings: {
            allow_mouse: allowMouse,
            allow_kbd: allowKbd,
            allow_pad: allowPad,
            allow_clipboard: allowClipboard,
            join_clipboard: joinClipboard,
            quality,
            mute_app: muteApp,
          },
        },
      });
      saved = true;
      setTimeout(() => (saved = false), 1800);
    } catch (e) {
      console.warn("save config", e);
    }
  }

  $effect(() => {
    // Dependensi: apa pun yang termasuk konfigurasi tersimpan.
    void [
      name, allowMouse, allowKbd, allowPad, allowClipboard, joinClipboard,
      quality, muteApp, lastHost, recent.length, recent[0]?.host,
    ];
    if (!loaded) return;
    clearTimeout(saveTimer);
    saveTimer = setTimeout(persist, 500);
  });

  // ---- actions ---------------------------------------------------------
  // Sesi WASAPI muncul belakangan — app baru tampil setelah bersuara —
  // jadi daftar disegarkan tiap kali pemilih dibuka.
  function refreshAudioApps() {
    invoke("audio_apps")
      .then((apps) => (audioApps = apps))
      .catch(() => {});
  }

  async function startHost(keepPin = false) {
    hostError = "";
    hostPeers = 0;
    hostStatus = "";
    hostSlow = false;
    hostStopping = false;
    clearTimeout(hostSlowTimer);
    // Siapkan host bisa lambat kalau server kode sedang down — tampilkan
    // opsi retry setelah 15 detik daripada spinner selamanya.
    hostSlowTimer = setTimeout(() => {
      if (hostPhase === "starting") hostSlow = true;
    }, 15000);
    if (!keepPin) hostPin = newPin();
    hostPhase = "starting";
    try {
      await invoke("host_start", {
        pin: hostPin,
        name: name.trim() || "pc",
        allowMouse,
        allowKbd,
        allowPad,
        allowClipboard,
        muteApp: muteApp || null,
        quality,
      });
    } catch (e) {
      hostError = String(e);
      hostPhase = "idle";
    }
  }

  // "Coba lagi": respawn pt-host agar registrasi ke server kode langsung
  // diulang — tidak menunggu backoff internal (bisa sampai 30 dtk).
  async function retryHost() {
    hostStopping = true;
    try {
      await invoke("host_stop");
    } catch {}
    hostPhase = "idle";
    await startHost(true);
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
    hostPeers = 0;
    hostStatus = "";
    hostSlow = false;
    clearTimeout(hostSlowTimer);
  }

  async function connect() {
    if (!canJoin) return;
    lastError = "";
    summary = null;
    const target = code.trim();
    const config = {
      name: name.trim() || "player",
      show: true,
      watch: true,
      pad: true,
      pin: pin.trim() || null,
      force_relay: false,
      direct: null,
      signaling: null,
      host: target,
      pad_index: null,
      identity_dir: null,
      no_clipboard: !joinClipboard,
    };
    try {
      await invoke("session_start", { config });
      lastHost = target;
      remember(target);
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
    // Jaga-jaga bila engine tidak membalas — jangan berputar selamanya.
    setTimeout(() => (scanning = false), 6000);
  }

  function remember(target) {
    const label =
      lanHosts.find((h) => h.addrs?.includes(target))?.name ?? target;
    recent = [
      { label, host: target },
      ...recent.filter((r) => r.host !== target),
    ].slice(0, 5);
  }

  function forget(host) {
    recent = recent.filter((r) => r.host !== host);
  }

  // PC LAN yang ditemukan: isi alamatnya, lalu pindah ke kolom PIN.
  function joinLan(h) {
    code = h.addrs[0] ?? h.host_id;
    pin = "";
    pinEl?.focus();
  }

  function pickRecent(r) {
    code = r.host;
    pin = "";
    pinEl?.focus();
  }

  function flash(what) {
    copied = what;
    clearTimeout(copyTimer);
    copyTimer = setTimeout(() => (copied = ""), 1600);
  }

  async function copy(text, what) {
    try {
      await navigator.clipboard.writeText(text);
      flash(what);
    } catch {
      /* clipboard bisa ditolak webview — abaikan */
    }
  }

  let forgetArmed = $state(false);
  let forgotten = $state(false);
  async function forgetHosts() {
    if (!forgetArmed) {
      // Dua langkah: klik pertama hanya meminta konfirmasi.
      forgetArmed = true;
      setTimeout(() => (forgetArmed = false), 4000);
      return;
    }
    forgetArmed = false;
    try {
      await invoke("forget_hosts");
      forgotten = true;
      setTimeout(() => (forgotten = false), 2500);
    } catch (e) {
      lastError = String(e);
    }
  }

  function onPinInput(e) {
    pin = e.currentTarget.value.replace(/\D/g, "").slice(0, 8);
  }

  function onJoinKey(e) {
    if (e.key === "Enter") connect();
  }

  // Kalau jendela stream ditutup, munculkan launcher lagi.
  $effect(() => {
    if (state === "disconnected" || state === "error") {
      invoke("set_streaming", { streaming: false }).catch(() => {});
    }
  });
</script>

<div class="app">
  <canvas bind:this={bg} class="bg-waves" aria-hidden="true"></canvas>

  <!-- ============ SIDEBAR ============ -->
  <nav class="rail" aria-label="Navigasi">
    <img class="rail-logo" src="/icon.png" alt="Play Together" />
    <button
      class="rail-btn"
      class:on={page === "computers"}
      onclick={() => (page = "computers")}
      aria-label="Komputer"
      aria-current={page === "computers" ? "page" : undefined}
    >
      <Monitor size={20} strokeWidth={1.8} />
      <span>Komputer</span>
    </button>
    <button
      class="rail-btn"
      class:on={page === "settings"}
      onclick={() => (page = "settings")}
      aria-label="Pengaturan"
      aria-current={page === "settings" ? "page" : undefined}
    >
      <Settings size={20} strokeWidth={1.8} />
      <span>Pengaturan</span>
    </button>
  </nav>

  <main>
    {#if page === "computers"}
      <!-- ============ KOMPUTER ============ -->
      <header class="head">
        <div>
          <h1>Komputer</h1>
          <p class="sub">
            Main bareng lewat desktop jarak jauh berlatensi rendah — bagikan PC
            ini, atau gabung ke PC teman.
          </p>
        </div>
        <div class="head-actions">
          <span class="pill" class:ok={engineReady}>
            <i></i>{engineReady ? "Mesin siap" : "Menyiapkan mesin…"}
          </span>
          <button class="ghost small" onclick={scan} disabled={scanning}>
            <RefreshCw size={14} class={scanning ? "spin" : ""} />
            {scanning ? "Mencari…" : "Cari ulang"}
          </button>
        </div>
      </header>

      <section class="shelf" aria-label="Daftar komputer">
        <!-- PC INI -->
        <article class="pc own" class:live={hostPhase === "live"}>
          <div class="pc-top">
            <Monitor size={34} strokeWidth={1.3} class="pc-icon" />
            {#if hostPhase === "live"}
              <span class="badge live"><i></i>LIVE</span>
            {/if}
          </div>
          <div class="pc-name">PC INI</div>
          <div class="pc-sub">{name.trim() || "Kamu"}</div>

          {#if hostPhase === "idle"}
            <p class="pc-hint">
              Bagikan layar dan kontrol PC ini ke teman lewat kode + PIN.
            </p>
            <button class="primary-btn" onclick={() => startHost()}>
              <Play size={15} /> Bagikan
            </button>
          {:else if hostPhase === "starting"}
            <div class="center"><span class="spinner"></span></div>
            <p class="pc-hint">Menyiapkan host…</p>
            {#if hostStatus}
              <p class="peers warn-status"><X size={13} /> {hostStatus}</p>
            {/if}
            {#if hostSlow || hostStatus}
              <button class="ghost small wide" onclick={retryHost}>
                <RefreshCw size={13} /> Coba lagi
              </button>
            {/if}
          {:else}
            <div class="share-kv">
              <div class="kv">
                <small>KODE</small>
                <button
                  class="code-btn"
                  onclick={() => copy(hostId, "code")}
                  title="Salin kode"
                >
                  <span class="code">{hostId || "…"}</span>
                  {#if copied === "code"}<Check size={14} />{:else}<Copy size={14} />{/if}
                </button>
              </div>
              <div class="kv">
                <small>PIN</small>
                <button
                  class="code-btn"
                  onclick={() => copy(hostPin, "pin")}
                  title="Salin PIN"
                >
                  <span class="code">{hostPin}</span>
                  {#if copied === "pin"}<Check size={14} />{:else}<Copy size={14} />{/if}
                </button>
              </div>
            </div>
            <button
              class="ghost small wide"
              onclick={() => copy(`${hostId} / PIN ${hostPin}`, "all")}
            >
              {#if copied === "all"}<Check size={13} /> Tersalin{:else}<Copy size={13} /> Salin kode + PIN{/if}
            </button>
            <p class="pc-hint">
              PIN hanya ditanya ke perangkat baru — perangkat yang sudah pernah
              tersambung langsung masuk.
            </p>
            <p class="peers">
              <Users size={14} />
              {hostPeers > 0 ? `${hostPeers} pemain terhubung` : "Menunggu pemain…"}
            </p>
            {#if hostStatus}
              <p class="peers warn-status"><X size={13} /> {hostStatus}</p>
              <button class="ghost small wide" onclick={retryHost}>
                <RefreshCw size={13} /> Coba sambung ulang
              </button>
            {/if}
            <button class="danger" onclick={stopHost}>
              <Square size={13} /> Berhenti
            </button>
          {/if}
          {#if hostError}<p class="error">{hostError}</p>{/if}
        </article>

        <!-- PC lain di WiFi yang sama -->
        {#each lanHosts as h (h.host_id + (h.addrs[0] ?? ""))}
          <article class="pc" class:selected={code === (h.addrs[0] ?? h.host_id)}>
            <div class="pc-top">
              <Monitor size={34} strokeWidth={1.3} class="pc-icon" />
              <span class="badge"><Wifi size={11} /> LAN</span>
            </div>
            <div class="pc-name" title={h.name ?? h.host_id}>{h.name ?? h.host_id}</div>
            <div class="pc-sub">{h.addrs[0] ?? ""}</div>
            <button class="primary-btn" onclick={() => joinLan(h)} disabled={busy}>
              Sambung
            </button>
          </article>
        {/each}
        {#if scanning && lanHosts.length === 0}
          <article class="pc placeholder" aria-live="polite">
            <span class="spinner"></span>
            <div class="pc-sub">Mencari PC di WiFi ini…</div>
          </article>
        {:else if !scanning && lanHosts.length === 0}
          <article class="pc placeholder">
            <Wifi size={28} strokeWidth={1.3} class="pc-icon" />
            <div class="pc-sub">
              Belum ada PC lain di WiFi ini. Untuk PC di internet, masukkan kode
              dari teman di bawah.
            </div>
          </article>
        {/if}
      </section>

      {#if recent.length}
        <section class="recent" aria-label="Terakhir dipakai">
          <h2><History size={13} /> Terakhir dipakai</h2>
          <div class="chips">
            {#each recent as r (r.host)}
              <span class="chip" class:on={code === r.host}>
                <button class="chip-main" onclick={() => pickRecent(r)} title={r.host}>
                  {r.label}
                </button>
                <button class="chip-x" onclick={() => forget(r.host)} aria-label="Hapus {r.label}">
                  <X size={12} />
                </button>
              </span>
            {/each}
          </div>
        </section>
      {/if}

      <div class="spacer"></div>

      <!-- ============ BAR GABUNG ============ -->
      <div class="joinbar">
        <div class="field code-field">
          <input
            bind:this={codeEl}
            bind:value={code}
            onkeydown={onJoinKey}
            placeholder={joinPath === "lan"
              ? "Alamat langsung ip:port"
              : "Kode dari teman, atau ip:port untuk LAN"}
            autocomplete="off"
            spellcheck="false"
            aria-label="Kode atau alamat host"
          />
          {#if code.trim()}
            <span class="path" class:lan={joinPath === "lan"}>
              {#if joinPath === "lan"}<Wifi size={11} /> LAN{:else}<Globe size={11} /> INTERNET{/if}
            </span>
          {/if}
        </div>
        <input
          class="pin"
          bind:this={pinEl}
          value={pin}
          oninput={onPinInput}
          onkeydown={onJoinKey}
          placeholder="PIN"
          inputmode="numeric"
          maxlength="8"
          autocomplete="off"
          aria-label="PIN"
        />
        {#if busy}
          <button class="danger join" onclick={disconnect}>
            {state === "connecting" ? "Batal" : "Putuskan"}
          </button>
        {:else}
          <button class="join" onclick={connect} disabled={!canJoin}>
            {engineReady ? "Gabung" : "Menyiapkan…"}
          </button>
        {/if}
      </div>

      <p class="status-line" aria-live="polite">
        {#if status}
          <span class="dot {status.tone}"></span>
          <span class:error={status.tone === "err"}>{status.text}</span>
        {:else}
          <span class="dim">PIN cukup diisi sekali — perangkat ini diingat host.</span>
        {/if}
      </p>

      {#if summary}
        <div class="card summary">
          <h3>Sesi terakhir</h3>
          <div class="sum-grid">
            <div><b>{summary.duration_secs.toFixed(0)} s</b><small>durasi</small></div>
            <div><b>{summary.frames}</b><small>frame</small></div>
            <div><b>{summary.avg_latency_ms.toFixed(1)} ms</b><small>rata-rata latensi</small></div>
            <div><b>{summary.peak_latency_ms.toFixed(0)} ms</b><small>puncak latensi</small></div>
          </div>
        </div>
      {/if}
    {:else}
      <!-- ============ PENGATURAN ============ -->
      <header class="head">
        <div>
          <h1>Pengaturan</h1>
          <p class="sub">Profil kamu dan aturan saat PC ini dibagikan.</p>
        </div>
        <span class="saved" class:on={saved}><Check size={13} /> Tersimpan</span>
      </header>

      <div class="cols">
        <div class="card form">
          <h3>Profil</h3>
          <label>
            Nama kamu
            <input bind:value={name} maxlength="32" placeholder="Nama pemain" />
          </label>
        </div>

        <div class="card form">
          <h3>Saat berbagi</h3>
          <div class="grants" role="group" aria-label="Izin tamu">
            <span class="grants-title">Teman boleh pakai</span>
            <label class="switch">
              <input type="checkbox" bind:checked={allowMouse} />
              <Mouse size={16} /> <span class="sw-text">Mouse</span>
              <i class="track"></i>
            </label>
            <label class="switch">
              <input type="checkbox" bind:checked={allowKbd} />
              <Keyboard size={16} /> <span class="sw-text">Keyboard</span>
              <i class="track"></i>
            </label>
            <label class="switch">
              <input type="checkbox" bind:checked={allowPad} />
              <Gamepad2 size={16} /> <span class="sw-text">Gamepad</span>
              <i class="track"></i>
            </label>
            <label class="switch">
              <input type="checkbox" bind:checked={allowClipboard} />
              <Clipboard size={16} /> <span class="sw-text">Clipboard teks</span>
              <i class="track"></i>
            </label>
          </div>
          <p class="dim">
            Izin berlaku untuk semua tamu. Perubahan berlaku saat kamu menekan
            <b>Bagikan</b> berikutnya.
          </p>
          <label>
            Senyapkan audio dari (teman tidak dengar, kamu tetap dengar)
            <select bind:value={muteApp} onfocus={refreshAudioApps}>
              <option value="">Tidak ada</option>
              {#each audioApps as a}
                <option value={a.name}>{a.name}</option>
              {/each}
              {#if muteApp && !audioApps.some((a) => a.name === muteApp)}
                <option value={muteApp}>{muteApp}</option>
              {/if}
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
          <h3>Saat bergabung</h3>
          <label class="switch">
            <input type="checkbox" bind:checked={joinClipboard} />
            <Clipboard size={16} /> <span class="sw-text">Sinkronkan clipboard teks</span>
            <i class="track"></i>
          </label>
        </div>

        <div class="card form">
          <h3>Keamanan</h3>
          <p class="dim">
            Sertifikat tiap host diingat pada koneksi pertama. Kalau sebuah host
            memang diinstal ulang, lupakan dulu supaya bisa tersambung lagi.
          </p>
          <button
            class="ghost inline"
            class:warn={forgetArmed}
            onclick={forgetHosts}
          >
            {#if forgotten}<Check size={14} /> Dilupakan{:else if forgetArmed}Klik lagi untuk konfirmasi{:else}Lupakan semua host tepercaya{/if}
          </button>
        </div>

        <div class="card form">
          <h3>Jaringan</h3>
          <button class="ghost inline" onclick={scan} disabled={scanning}>
            <RefreshCw size={14} class={scanning ? "spin" : ""} />
            {scanning ? "Mencari…" : "Cari ulang PC di WiFi ini"}
          </button>
          <p class="dim">
            {lanHosts.length} PC ditemukan · Mesin {engineReady ? "siap" : "belum siap"}
          </p>
        </div>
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

  /* ---- sidebar ---- */
  .rail {
    width: 72px;
    flex: none;
    background: rgba(8, 11, 17, 0.88);
    backdrop-filter: blur(8px);
    border-right: 1px solid var(--border);
    display: flex;
    flex-direction: column;
    align-items: center;
    padding: 16px 0;
    gap: 6px;
  }
  .rail-logo {
    width: 38px;
    height: 38px;
    border-radius: 10px;
    margin-bottom: 14px;
  }
  .rail-btn {
    width: 56px;
    padding: 8px 0 7px;
    border-radius: 10px;
    background: transparent;
    color: var(--text-dim);
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: 4px;
    font-size: 10px;
    letter-spacing: 0.02em;
  }
  .rail-btn:hover:not(:disabled) {
    background: #151d2b;
    color: var(--text);
  }
  .rail-btn.on {
    background: var(--accent-soft);
    color: var(--accent);
  }

  /* ---- halaman ---- */
  main {
    flex: 1;
    display: flex;
    flex-direction: column;
    padding: 26px 32px 18px;
    min-width: 0;
    max-width: 1100px;
    margin: 0 auto;
  }
  .head {
    display: flex;
    justify-content: space-between;
    align-items: flex-start;
    gap: 16px;
    margin-bottom: 20px;
  }
  h1 {
    font-size: 26px;
    margin: 0;
    font-weight: 300;
    letter-spacing: 0.005em;
  }
  .sub {
    color: var(--text-dim);
    font-size: 13px;
    margin: 6px 0 0;
    line-height: 1.45;
    max-width: 52ch;
  }
  .head-actions {
    display: flex;
    align-items: center;
    gap: 10px;
    flex: none;
  }
  .pill {
    display: inline-flex;
    align-items: center;
    gap: 7px;
    font-size: 11.5px;
    color: var(--text-dim);
    padding: 6px 11px;
    border: 1px solid var(--border);
    border-radius: 999px;
    background: rgba(17, 24, 35, 0.7);
    white-space: nowrap;
  }
  .pill i {
    width: 7px;
    height: 7px;
    border-radius: 50%;
    background: var(--warn);
  }
  .pill.ok i {
    background: var(--ok);
    box-shadow: 0 0 8px var(--ok);
  }
  .small {
    padding: 7px 12px;
    font-size: 12.5px;
    display: inline-flex;
    align-items: center;
    gap: 7px;
  }
  .small.wide {
    width: 100%;
    justify-content: center;
  }
  :global(.spin) {
    animation: spin 0.9s linear infinite;
  }

  /* ---- rak komputer ---- */
  .shelf {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(214px, 1fr));
    gap: 14px;
    align-items: stretch;
  }
  .pc {
    position: relative;
    min-height: 214px;
    background: var(--bg-card);
    border: 1px solid var(--border);
    border-radius: var(--radius);
    padding: 16px 14px 14px;
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: 8px;
    text-align: center;
    transition:
      border-color 0.15s,
      background 0.15s,
      transform 0.15s;
  }
  .pc:hover {
    background: var(--bg-card-hover);
    border-color: var(--border-strong);
  }
  .pc.selected {
    border-color: var(--accent);
    box-shadow: 0 0 0 3px var(--accent-soft);
  }
  .pc.live {
    border-color: var(--ok);
    box-shadow: 0 0 0 3px var(--ok-soft);
    grid-column: span 2;
  }
  .pc-top {
    position: relative;
    width: 100%;
    display: flex;
    justify-content: center;
    padding-top: 4px;
  }
  .pc :global(.pc-icon) {
    color: var(--text-dim);
  }
  .pc-name {
    font-size: 12px;
    font-weight: 700;
    letter-spacing: 0.08em;
    max-width: 100%;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .pc-sub {
    font-size: 11.5px;
    color: var(--text-dim);
    word-break: break-all;
    line-height: 1.4;
  }
  .pc-hint {
    margin: 0;
    font-size: 11px;
    color: var(--text-dim);
    line-height: 1.4;
  }
  .pc.placeholder {
    justify-content: center;
    color: var(--text-dim);
    border-style: dashed;
    background: transparent;
  }
  .pc.placeholder:hover {
    background: transparent;
    border-color: var(--border);
  }
  .center {
    flex: 1;
    display: flex;
    align-items: center;
  }
  .badge {
    position: absolute;
    top: 0;
    right: 0;
    display: inline-flex;
    align-items: center;
    gap: 4px;
    font-size: 9px;
    font-weight: 700;
    letter-spacing: 0.1em;
    padding: 3px 7px;
    border-radius: 6px;
    background: var(--ok-soft);
    color: var(--ok);
  }
  .badge.live i {
    width: 6px;
    height: 6px;
    border-radius: 50%;
    background: var(--ok);
    animation: pulse 1.6s ease-in-out infinite;
  }
  .primary-btn,
  .pc .danger {
    margin-top: auto;
    width: 100%;
    padding: 10px;
    font-weight: 700;
    letter-spacing: 0.03em;
    font-size: 13px;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    gap: 8px;
  }
  .warn-status {
    color: #e0a44c;
    font-size: 11px;
    word-break: break-word;
  }
  .share-kv {
    display: grid;
    grid-template-columns: 1.4fr 1fr;
    gap: 10px;
    width: 100%;
    text-align: left;
  }
  .kv small {
    color: var(--text-dim);
    font-size: 9px;
    letter-spacing: 0.12em;
  }
  .code-btn {
    width: 100%;
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 6px;
    padding: 6px 9px;
    background: var(--bg-input);
    border: 1px solid var(--border);
    color: var(--text-dim);
    margin-top: 3px;
  }
  .code-btn:hover:not(:disabled) {
    background: var(--bg-input);
    border-color: var(--accent);
    color: var(--accent);
  }
  .code {
    font-family: "Cascadia Mono", Consolas, monospace;
    font-size: 17px;
    font-weight: 700;
    color: var(--accent);
    letter-spacing: 0.04em;
  }
  .peers {
    display: inline-flex;
    align-items: center;
    gap: 7px;
    margin: 0;
    font-size: 12px;
    color: var(--text-dim);
  }

  /* ---- terakhir dipakai ---- */
  .recent {
    margin-top: 18px;
  }
  .recent h2 {
    display: flex;
    align-items: center;
    gap: 6px;
    margin: 0 0 8px;
    font-size: 11px;
    font-weight: 600;
    letter-spacing: 0.08em;
    text-transform: uppercase;
    color: var(--text-dim);
  }
  .chips {
    display: flex;
    flex-wrap: wrap;
    gap: 8px;
  }
  .chip {
    display: inline-flex;
    align-items: stretch;
    background: var(--bg-card);
    border: 1px solid var(--border);
    border-radius: 999px;
    overflow: hidden;
  }
  .chip.on {
    border-color: var(--accent);
  }
  .chip button {
    background: transparent;
    color: var(--text);
    border-radius: 0;
    padding: 6px 10px;
    font-size: 12px;
  }
  .chip button:hover:not(:disabled) {
    background: var(--bg-card-hover);
  }
  .chip-main {
    max-width: 200px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    padding-right: 6px !important;
  }
  .chip-x {
    display: inline-flex;
    align-items: center;
    color: var(--text-dim) !important;
    padding-left: 4px !important;
  }

  .spacer {
    flex: 1;
    min-height: 16px;
  }

  /* ---- bar gabung ---- */
  .joinbar {
    display: flex;
    gap: 8px;
    align-items: center;
    padding: 10px;
    background: rgba(17, 24, 35, 0.85);
    backdrop-filter: blur(8px);
    border: 1px solid var(--border);
    border-radius: var(--radius);
  }
  .field {
    position: relative;
    flex: 1;
    min-width: 0;
  }
  .field input {
    padding-right: 92px;
  }
  .path {
    position: absolute;
    right: 8px;
    top: 50%;
    transform: translateY(-50%);
    display: inline-flex;
    align-items: center;
    gap: 4px;
    font-size: 9.5px;
    font-weight: 700;
    letter-spacing: 0.08em;
    padding: 4px 8px;
    border-radius: 6px;
    background: var(--accent-soft);
    color: var(--accent);
    pointer-events: none;
  }
  .path.lan {
    background: var(--ok-soft);
    color: var(--ok);
  }
  .joinbar .pin {
    flex: 0 0 100px;
    text-align: center;
    font-family: "Cascadia Mono", Consolas, monospace;
  }
  .joinbar .pin:not(:placeholder-shown) {
    letter-spacing: 0.18em;
  }
  .join {
    flex: none;
    padding: 10px 24px;
    font-weight: 700;
    min-width: 108px;
  }

  /* ---- status ---- */
  .status-line {
    margin: 10px 4px 0;
    font-size: 12px;
    color: var(--text-dim);
    min-height: 18px;
    display: flex;
    align-items: center;
    gap: 8px;
  }
  .dot {
    width: 8px;
    height: 8px;
    border-radius: 50%;
    flex: none;
    background: var(--text-dim);
  }
  .dot.ok {
    background: var(--ok);
  }
  .dot.info {
    background: var(--accent);
    animation: pulse 1.2s ease-in-out infinite;
  }
  .dot.err {
    background: var(--danger);
  }

  /* ---- kartu ---- */
  .card {
    background: var(--bg-card);
    border: 1px solid var(--border);
    border-radius: var(--radius);
    padding: 16px 18px;
    display: flex;
    flex-direction: column;
    gap: 12px;
  }
  .cols {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(300px, 1fr));
    gap: 14px;
    align-items: start;
  }
  .form h3,
  .summary h3 {
    margin: 0;
    font-size: 14px;
    font-weight: 600;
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
    gap: 2px;
  }
  .grants-title {
    font-size: 12px;
    color: var(--text-dim);
    margin-bottom: 4px;
  }

  /* saklar */
  .switch {
    position: relative;
    flex-direction: row;
    align-items: center;
    gap: 10px;
    padding: 8px 4px;
    color: var(--text);
    font-size: 13px;
    cursor: pointer;
    border-radius: 8px;
  }
  .switch:hover {
    background: rgba(255, 255, 255, 0.03);
  }
  .switch :global(svg) {
    color: var(--text-dim);
    flex: none;
  }
  .sw-text {
    flex: 1;
  }
  .switch input {
    position: absolute;
    opacity: 0;
    width: 1px;
    height: 1px;
  }
  .track {
    position: relative;
    flex: none;
    width: 36px;
    height: 20px;
    border-radius: 999px;
    background: var(--border-strong);
    transition: background 0.15s;
  }
  .track::after {
    content: "";
    position: absolute;
    top: 2px;
    left: 2px;
    width: 16px;
    height: 16px;
    border-radius: 50%;
    background: #fff;
    transition: transform 0.15s;
  }
  .switch input:checked ~ .track {
    background: var(--accent);
  }
  .switch input:checked ~ .track::after {
    transform: translateX(16px);
  }
  .switch input:focus-visible ~ .track {
    outline: 2px solid var(--accent);
    outline-offset: 2px;
  }

  .ghost.inline {
    display: inline-flex;
    align-items: center;
    gap: 8px;
    align-self: flex-start;
    font-size: 13px;
  }
  .ghost.warn {
    border-color: var(--danger);
    color: var(--danger);
  }
  .dim {
    color: var(--text-dim);
    font-size: 12px;
    margin: 0;
    line-height: 1.45;
  }
  .error {
    color: var(--danger);
    font-size: 12px;
    margin: 0;
    line-height: 1.4;
  }
  .saved {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    font-size: 12px;
    color: var(--ok);
    opacity: 0;
    transition: opacity 0.25s;
  }
  .saved.on {
    opacity: 1;
  }
  .spinner {
    width: 26px;
    height: 26px;
    border-radius: 50%;
    border: 3px solid var(--border);
    border-top-color: var(--accent);
    animation: spin 0.8s linear infinite;
    margin: auto;
  }
  .summary {
    margin-top: 12px;
  }
  .sum-grid {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(110px, 1fr));
    gap: 12px;
  }
  .sum-grid div {
    display: flex;
    flex-direction: column;
    gap: 2px;
  }
  .sum-grid b {
    font-size: 17px;
    font-weight: 600;
  }
  .sum-grid small {
    color: var(--text-dim);
    font-size: 11px;
  }

  @keyframes spin {
    to {
      transform: rotate(360deg);
    }
  }
  @keyframes pulse {
    50% {
      opacity: 0.35;
    }
  }

  /* ---- layar sempit: rail pindah ke bawah ---- */
  @media (max-width: 720px) {
    .app {
      display: block;
    }
    .rail {
      position: fixed;
      left: 0;
      right: 0;
      bottom: 0;
      z-index: 10;
      width: 100%;
      flex-direction: row;
      justify-content: center;
      padding: 6px 0 8px;
      gap: 18px;
      border-right: none;
      border-top: 1px solid var(--border);
    }
    .rail-logo {
      display: none;
    }
    .rail-btn {
      width: 96px;
    }
    main {
      min-height: 100vh;
      padding: 18px 16px 84px;
      width: 100%;
    }
    .head {
      flex-direction: column;
      gap: 12px;
    }
    .pc.live {
      grid-column: auto;
    }
    .joinbar {
      flex-wrap: wrap;
    }
    .field {
      flex: 1 1 100%;
    }
    .joinbar .pin {
      flex: 1;
    }
  }
</style>
