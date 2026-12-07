"use strict";
const api = globalThis.browser ?? globalThis.chrome;
const q = new URLSearchParams(location.search);
const url = q.get("url") ?? "";
const $ = (id) => document.getElementById(id);

if (q.get("offline")) {
  $("title").textContent = "Stillwater is not responding";
  $("url").textContent = "Browsing is paused until the Stillwater service is back. It restarts by itself; if this lasts, check `systemctl status stillwater-watch`.";
  $("foot").hidden = true;
} else {
  const name = q.get("name");
  if (name) $("title").textContent = `Blocked by “${name}”`;
  try {
    $("url").textContent = url ? new URL(url).host + new URL(url).pathname : "";
  } catch {
    $("url").textContent = url;
  }
  const reminders = q.getAll("r");
  if (reminders.length) {
    $("reminders-box").hidden = false;
    for (const r of reminders) {
      const li = document.createElement("li");
      li.textContent = r;
      $("reminders").appendChild(li);
    }
  }
  const until = q.get("until");
  let clock24 = false;
  api.runtime.sendMessage({ type: "get-features" }).then((r) => {
    clock24 = !!r?.features?.clock_24h;
  }).catch(() => {});
  if (until) {
    const end = new Date(until);
    const el = $("until");
    el.hidden = false;
    const render = () => {
      const s = Math.max(0, Math.round((end - Date.now()) / 1000));
      const h = Math.floor(s / 3600), m = Math.floor((s % 3600) / 60), sec = s % 60;
      const left = h ? `${h}h ${String(m).padStart(2, "0")}m` : `${m}m ${String(sec).padStart(2, "0")}s`;
      el.replaceChildren("Ends at ", Object.assign(document.createElement("strong"), { textContent: end.toLocaleTimeString([], { hour: "numeric", minute: "2-digit", hour12: !clock24 }) }), ` — ${left} left`);
    };
    render();
    setInterval(render, 1000);
  }
}

// Go back to the page once it is no longer blocked. (As an overlay the
// background takes the cover off instead.)
async function poll() {
  if (!url || q.get("overlay")) return;
  try {
    const r = await api.runtime.sendMessage({ type: "still-blocked", url });
    if (r && r.blocked === false) location.replace(url);
  } catch {
    /* background asleep */
  }
}
setInterval(poll, 10000);
