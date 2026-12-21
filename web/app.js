const overlay = document.getElementById("overlay");
const title = document.getElementById("title");
const detail = document.getElementById("detail");
const errorEl = document.getElementById("error");

function fail(msg, err) {
  overlay.hidden = false;
  title.textContent = msg;
  detail.textContent = "WebGPU is required to run the web client.";
  errorEl.textContent = err instanceof Error ? err.message : String(err ?? "");
}

async function fetchBytes(url) {
  const res = await fetch(url);
  if (!res.ok) throw new Error(`Failed to fetch ${url} (${res.status})`);
  return new Uint8Array(await res.arrayBuffer());
}

async function fetchInfo() {
  try {
    const res = await fetch("./api/info");
    if (res.ok) {
      const info = await res.json();
      if (info && info.server_name) {
        document.title = info.server_name;
        title.textContent = `Starting ${info.server_name}`;
      }
    }
  } catch {}
}

async function boot() {
  await fetchInfo();
  if (!navigator.gpu) {
    fail("WebGPU unavailable", "Use a WebGPU-capable browser with hardware acceleration enabled.");
    return;
  }
  try {
    const [mod, sans, bold, italic, mono] = await Promise.all([
      import("./pkg/app.js"),
      fetchBytes("./fonts/sans.ttf"),
      fetchBytes("./fonts/sans-bold.ttf"),
      fetchBytes("./fonts/sans-italic.ttf"),
      fetchBytes("./fonts/mono.ttf"),
    ]);
    await mod.default();
    window.addEventListener("chad-ready", () => {
      overlay.hidden = true;
    }, { once: true });
    mod.start_web(sans, bold, italic, mono);
  } catch (err) {
    fail("Client failed to start", err);
  }
}

function bindVisualViewport() {
  const sync = () => {
    const h = window.visualViewport ? window.visualViewport.height : window.innerHeight;
    document.documentElement.style.height = `${Math.round(h)}px`;
    document.body.style.height = `${Math.round(h)}px`;
    window.scrollTo(0, 0);
    window.dispatchEvent(new Event("resize"));
  };
  if (window.visualViewport) {
    window.visualViewport.addEventListener("resize", sync);
    window.visualViewport.addEventListener("scroll", sync);
    sync();
  }
}

bindVisualViewport();
boot();
