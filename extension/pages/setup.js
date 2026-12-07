"use strict";
const api = globalThis.browser ?? globalThis.chrome;
async function refresh() {
  try {
    const f = await api.runtime.sendMessage({ type: "get-features" });
    const off = (f?.features?.private_windows ?? "disabled") === "disabled";
    document.getElementById("off").hidden = !off;
    document.getElementById("steps").hidden = off;
    const s = await api.runtime.sendMessage({ type: "status" });
    const el = document.getElementById("status");
    if (s.browser === "chrome" || s.browser === "chromium") document.getElementById("ext-url").textContent = "chrome://extensions";
    el.className = s.incognito ? "ok" : "bad";
    if (s.incognito) {
      document.querySelector("#steps h1").textContent = "All set";
      document.querySelector("#steps ol").hidden = true;
    }
    el.textContent = (s.incognito ? "Stillwater's extension has been allowed in incognito windows! Carry on. (:" : "not yet allowed in private windows") + (s.connected ? " • connected to Stillwater" : " • not connected to Stillwater");
  } catch {
    /* retry */
  }
}
refresh();
setInterval(refresh, 2000);
