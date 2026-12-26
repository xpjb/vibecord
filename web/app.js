const overlay = document.getElementById("overlay");
const statusEl = document.getElementById("status");
const barEl = document.getElementById("bar");
const errorEl = document.getElementById("error");
const retryEl = document.getElementById("retry");

let failed = false;
let ready = false;

function fail(msg) {
  if (failed) return;
  failed = true;
  overlay.hidden = false;
  barEl.hidden = true;
  retryEl.hidden = false;
  statusEl.textContent = "Failed to start";
  errorEl.textContent = msg instanceof Error ? msg.message : String(msg ?? "");
}

window.addEventListener("error", (ev) => fail(ev.error ?? ev.message));
window.addEventListener("unhandledrejection", (ev) => fail(ev.reason));

function bindVisualViewport() {
  let settleTimer = null;
  let syncing = false;
  let lastApplied = "";
  const sync = (fromWindowResize = false) => {
    if (syncing) return;
    syncing = true;
    try {
      const vv = window.visualViewport;
      const canvas = document.querySelector("canvas");
      // On Android Chrome/Brave, interactive-widget=resizes-content shrinks window.innerHeight
      // cleanly to the exact keyboard top; forcing vv.height there leaves a ~48dp bottom gap.
      // On iOS Safari (which ignores interactive-widget), vv.height shrinks well below innerHeight.
      let applied;
      if (vv && window.innerHeight - vv.height > 80) {
        const h = `${Math.round(vv.height)}px`;
        const top = `${Math.round(vv.offsetTop)}px`;
        applied = `${h}|${top}`;
        document.documentElement.style.height = h;
        document.body.style.height = h;
        document.body.style.top = top;
        if (canvas) {
          canvas.style.height = h;
          canvas.style.top = top;
        }
      } else {
        applied = "full";
        document.documentElement.style.height = "";
        document.body.style.height = "";
        document.body.style.top = "";
        if (canvas) {
          canvas.style.height = "100%";
          canvas.style.top = "0";
        }
      }
      window.scrollTo(0, 0);
      if (!fromWindowResize && applied !== lastApplied) {
        lastApplied = applied;
        window.dispatchEvent(new Event("resize"));
      } else {
        lastApplied = applied;
      }
    } finally {
      syncing = false;
    }
  };
  const scheduleSync = () => {
    sync(false);
    if (settleTimer) clearTimeout(settleTimer);
    settleTimer = setTimeout(() => sync(false), 180);
  };
  if (window.visualViewport) {
    window.visualViewport.addEventListener("resize", scheduleSync);
    window.visualViewport.addEventListener("scroll", scheduleSync);
  }
  window.addEventListener("resize", () => sync(true));
  window.addEventListener("focusin", scheduleSync);
  window.addEventListener("focusout", scheduleSync);
  sync(true);
}

async function fetchWithProgress(url, onBytes) {
  for (let attempt = 0; attempt < 4; attempt++) {
    try {
      const res = await fetch(url);
      if (!res.ok) throw new Error(`${url} (${res.status})`);
      if (!res.body) {
        const bytes = new Uint8Array(await res.arrayBuffer());
        onBytes(bytes.byteLength);
        return bytes;
      }
      const reader = res.body.getReader();
      const parts = [];
      let received = 0;
      while (true) {
        const { done, value } = await reader.read();
        if (done) break;
        if (!value || value.byteLength === 0) continue;
        parts.push(value);
        received += value.byteLength;
        onBytes(received);
      }
      const out = new Uint8Array(received);
      let off = 0;
      for (const p of parts) {
        out.set(p, off);
        off += p.byteLength;
      }
      return out;
    } catch (err) {
      if (attempt === 3) throw err;
      statusEl.textContent = "Retrying…";
      await new Promise((r) => setTimeout(r, 800 * (attempt + 1)));
    }
  }
}

async function cachedAsset(cache, key, url, contentType, onBytes) {
  if (cache) {
    try {
      const hit = await cache.match(key);
      if (hit) {
        const bytes = new Uint8Array(await hit.arrayBuffer());
        onBytes(bytes.byteLength);
        return bytes;
      }
    } catch {}
  }
  const bytes = await fetchWithProgress(url, onBytes);
  if (cache) {
    try {
      await cache.put(key, new Response(bytes, { headers: { "Content-Type": contentType } }));
    } catch {}
  }
  return bytes;
}

async function boot() {
  if (!navigator.gpu) {
    fail("WebGPU is required.");
    return;
  }
  try {
    const [mod, manifest] = await Promise.all([
      import("./pkg/app.js"),
      fetch("./pkg/manifest.json", { cache: "no-cache" })
        .then((r) => (r.ok ? r.json() : null))
        .catch(() => null),
    ]);

    const assets = [
      { id: "wasm", url: "./pkg/app_bg.wasm", mime: "application/wasm" },
      { id: "sans", url: "./fonts/sans.ttf", mime: "font/ttf" },
      { id: "bold", url: "./fonts/sans-bold.ttf", mime: "font/ttf" },
      { id: "italic", url: "./fonts/sans-italic.ttf", mime: "font/ttf" },
      { id: "mono", url: "./fonts/mono.ttf", mime: "font/ttf" },
      { id: "emoji", url: "./fonts/emoji.ttf", mime: "font/ttf" },
    ];

    let cache = null;
    if (typeof caches !== "undefined") {
      try {
        cache = await caches.open("vibecord-assets-v1");
        if (manifest) {
          const valid = new Set(
            assets.map((a) => new URL(`${a.url}?v=${manifest[a.id]?.hash || ""}`, location.href).href)
          );
          for (const req of await cache.keys()) {
            if (!valid.has(req.url)) await cache.delete(req);
          }
        }
      } catch {
        cache = null;
      }
    }

    const total = manifest
      ? assets.reduce((sum, a) => sum + (manifest[a.id]?.bytes || 0), 0)
      : 0;
    const loaded = new Map();
    const update = (id, n) => {
      loaded.set(id, n);
      let sum = 0;
      for (const v of loaded.values()) sum += v;
      if (total > 0) {
        const ratio = Math.min(1, sum / total);
        barEl.value = ratio;
        statusEl.textContent = `Loading… ${Math.floor(ratio * 100)}%`;
      }
    };

    const [wasm, sans, bold, italic, mono, emoji] = await Promise.all(
      assets.map((a) => {
        const ver = manifest?.[a.id]?.hash || "";
        const keyUrl = new URL(ver ? `${a.url}?v=${ver}` : a.url, location.href).href;
        return cachedAsset(cache, keyUrl, ver ? `${a.url}?v=${ver}` : a.url, a.mime, (n) =>
          update(a.id, n)
        );
      })
    );

    barEl.removeAttribute("value");
    statusEl.textContent = "Starting…";
    await mod.default({
      module_or_path: new Response(wasm, { headers: { "Content-Type": "application/wasm" } }),
    });
    window.addEventListener(
      "chad-ready",
      () => {
        if (failed) return;
        ready = true;
        overlay.hidden = true;
        const focusCanvas = () => {
          const canvas = document.querySelector("canvas");
          if (!canvas) return;
          if (canvas.tabIndex < 0) canvas.tabIndex = 0;
          if (!canvas.dataset.vcMiddleBound) {
            canvas.dataset.vcMiddleBound = "1";
            canvas.addEventListener("mousedown", (e) => {
              if (e.button === 1) e.preventDefault();
            });
          }
          canvas.focus({ preventScroll: true });
        };
        focusCanvas();
        requestAnimationFrame(focusCanvas);
      },
      { once: true }
    );
    window.addEventListener("focus", () => {
      if (!ready) return;
      const active = document.activeElement;
      if (!active || active === document.body || active === document.documentElement) {
        const canvas = document.querySelector("canvas");
        if (canvas) canvas.focus({ preventScroll: true });
      }
    });
    mod.start_web(sans, bold, italic, mono, emoji);
  } catch (err) {
    fail(err);
  }
}

bindVisualViewport();
boot();
