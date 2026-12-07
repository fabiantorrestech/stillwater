"use strict";
const api = globalThis.browser ?? globalThis.chrome;
const q = new URLSearchParams(location.search);
const $ = (id) => document.getElementById(id);

// The blocked address: `url`, or, when a network rule sent the tab here,
// the fragment (`block.html?item=…#https://site/path`). Only web addresses.
function webAddress(s) {
  try {
    const u = new URL(s);
    return ["http:", "https:", "file:"].includes(u.protocol) ? u.href : "";
  } catch {
    return "";
  }
}
const url = webAddress(q.get("url") || location.hash.slice(1));
// In a frame of another page (a network rule on a frame) rather than a tab
// or a cover: never turns into a prompt there.
const embedded = window.top !== window && !q.get("overlay");

// What the page shows, from its address: the rule, the service's reason
// (re-entry wait), when it ends and whether it is a prompt. When the block
// as it stands now differs, the page is replaced by a fresh one.
const blockKind = (p) => [p.get("item") ?? "", p.get("why") ?? "", p.get("until") ?? "", p.get("prompt") ? 1 : 0].join("|");

// Not too often in this tab for `key`: a network rule that is not lifted yet
// (or one stricter than the rule itself) sends the address straight back
// here. The first time at once, then after 15 s, 30 s, … up to 10 min;
// after a quiet spell, at once again.
function notTooOften(key, ms) {
  try {
    const k = `stillwater:${key}`;
    const now = Date.now();
    const last = JSON.parse(sessionStorage.getItem(k) ?? "null");
    let n = 0;
    if (last && Number.isFinite(last.t) && Number.isFinite(last.n)) {
      const gap = Math.min(ms * 2 ** last.n, 600_000);
      if (now - last.t < gap) return false;
      n = now - last.t < gap + 60_000 ? last.n + 1 : 0;
    }
    sessionStorage.setItem(k, JSON.stringify({ t: now, n }));
  } catch {
    /* no storage: go ahead */
  }
  return true;
}

if (q.get("offline")) {
  $("title").textContent = "Stillwater is not responding";
  $("url").textContent = "Browsing is paused until the Stillwater service is back. It restarts by itself; if this lasts, check `systemctl status stillwater-watch`.";
  if (url) $("foot").textContent = "This page opens by itself once Stillwater is back and it is not blocked.";
  else $("foot").hidden = true;
} else {
  // Without the address the page cannot check again or reopen it.
  if (!url) $("foot").hidden = true;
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
  // The service's reason for the block (`why`; not `reason`, which marks a
  // block the extension made itself). "reentry": a re-entry wait, and
  // `until` is when you may come back.
  const reentry = q.get("why") === "reentry";
  if (until && !Number.isNaN(Date.parse(until))) {
    const end = new Date(until);
    const el = $("until");
    el.hidden = false;
    let ended = false;
    const render = () => {
      const s = Math.max(0, Math.round((end - Date.now()) / 1000));
      if (s === 0 && !ended) {
        // Over: see at once what comes next (open, a prompt, another block),
        // and again shortly in case Stillwater has not caught up yet.
        ended = true;
        setTimeout(poll, 300);
        setTimeout(poll, 3000);
      }
      const h = Math.floor(s / 3600), m = Math.floor((s % 3600) / 60), sec = s % 60;
      const left = h ? `${h}h ${String(m).padStart(2, "0")}m` : `${m}m ${String(sec).padStart(2, "0")}s`;
      const at = Object.assign(document.createElement("strong"), { textContent: end.toLocaleTimeString([], { hour: "numeric", minute: "2-digit", hour12: !clock24 }) });
      if (reentry) el.replaceChildren("You can come back at ", at, ` (re-entry wait) — ${left} left`);
      else el.replaceChildren("Ends at ", at, ` — ${left} left`);
    };
    render();
    setInterval(render, 1000);
  }
}

// Breaks the rule allows: the Stillwater tray asks for the code.
const breakMinutes = Number(q.get("break") ?? 0);
if (breakMinutes > 0 && !q.get("offline") && !q.get("prompt")) {
  $("break-box").hidden = false;
  $("take-break").textContent = `Take a ${breakMinutes}-minute break…`;
  $("take-break").addEventListener("click", () => {
    api.runtime.sendMessage({ type: "ask-break", item: q.get("item") }).catch(() => {});
    $("break-note").hidden = false;
  });
}

// Gentle prompt: wait, say why, choose how long, go in.
const promptInfo = (() => {
  try {
    return JSON.parse(q.get("prompt") ?? "null");
  } catch {
    return null;
  }
})();
if (promptInfo && !q.get("offline")) {
  const item = q.get("item");
  $("title").textContent = `“${q.get("name") ?? "This site"}” — are you sure?`;
  $("prompt").hidden = false;
  $("foot").hidden = true;
  // Start the wait (the daemon keeps it if it is already running).
  api.runtime.sendMessage({ type: "open-prompt", item }).catch(() => {});
  const fmt = (m) => (m >= 60 ? `${Math.floor(m / 60)} h${m % 60 ? ` ${m % 60} min` : ""}` : `${m} min`);
  // An allowance with no time budget (e.g. "unlimited") sends no
  // remaining_secs: then there is nothing "left" to show or cap by.
  const remaining = Number.isFinite(promptInfo.remaining_secs) ? Math.max(0, promptInfo.remaining_secs) : null;
  let cap = Number.isFinite(promptInfo.max_minutes) && promptInfo.max_minutes > 0 ? Math.floor(promptInfo.max_minutes) : 240;
  if (remaining != null) cap = Math.max(1, Math.min(cap, Math.ceil(remaining / 60)));
  const choices = [...new Set([1, 2, 5, 10, 15, 20, 30, 45, 60, 90, 120, 180, 240, cap])].filter((m) => m <= cap).sort((a, b) => a - b);
  for (const m of choices) $("minutes").append(new Option(fmt(m), String(m)));
  $("minutes").value = String(choices.includes(10) ? 10 : choices[choices.length - 1]);
  const bits = [];
  if (remaining != null) bits.push(remaining < 60 ? "Under a minute of your allowance left" : `${fmt(Math.floor(remaining / 60))} of your allowance left`);
  if (Number.isFinite(promptInfo.sessions_left)) bits.push(`${promptInfo.sessions_left} ${promptInfo.sessions_left === 1 ? "visit" : "visits"} left today`);
  $("left").textContent = bits.join(" · ");
  if (promptInfo.ask_intent && promptInfo.min_intent_chars > 1) {
    $("intent-label").textContent = `What are you here to do? (at least ${promptInfo.min_intent_chars} characters)`;
    const count = () => {
      const n = [...$("intent").value.trim()].length;
      $("left").textContent = `${n} / ${promptInfo.min_intent_chars} characters` + (bits.length ? ` · ${bits.join(" · ")}` : "");
    };
    $("intent").addEventListener("input", count);
    count();
  }
  if (!promptInfo.ask_intent) {
    $("intent").hidden = true;
    $("intent-label").hidden = true;
  }
  const started = promptInfo.wait_started ? Date.parse(promptInfo.wait_started) : NaN;
  const end = (Number.isFinite(started) ? started : Date.now()) + (Number(promptInfo.wait_secs) || 0) * 1000;
  const span = (s) => {
    const d = Math.floor(s / 86400), h = Math.floor((s % 86400) / 3600), m = Math.floor((s % 3600) / 60), sec = s % 60;
    if (d) return `${d} d ${h} h`;
    if (h) return `${h} h ${String(m).padStart(2, "0")} min`;
    if (m) return `${m} min ${String(sec).padStart(2, "0")} s`;
    return `${sec} s`;
  };
  const tick = () => {
    const s = Math.ceil((end - Date.now()) / 1000);
    if (s > 0) {
      $("wait").textContent = `You can continue in ${span(s)}.` + (s > 120 ? " You can leave and come back; the wait keeps running." : "");
      setTimeout(tick, 250);
    } else {
      $("breath").textContent = "Still want to go in?";
      $("wait").textContent = "";
      $("prompt-form").hidden = false;
      if (promptInfo.ask_intent) $("intent").focus();
    }
  };
  tick();
  // Not history.back(): the entry before may be the blocked address, which
  // bounces straight back here. The background opens the last page found
  // not blocked in this tab, or a new tab page.
  $("leave").addEventListener("click", async () => {
    const r = await api.runtime.sendMessage({ type: "leave", url }).catch(() => null);
    if (!r?.ok && !q.get("overlay")) location.replace("about:blank");
  });
  $("prompt-form").addEventListener("submit", async (ev) => {
    ev.preventDefault();
    const intent = $("intent").value.trim();
    const min = Math.max(1, promptInfo.min_intent_chars ?? 1);
    if (promptInfo.ask_intent && [...intent].length < min) {
      $("prompt-error").textContent = `Say what you are here to do in at least ${min} characters (${[...intent].length} so far).`;
      $("prompt-error").hidden = false;
      return;
    }
    $("go").disabled = true;
    const r = await api.runtime.sendMessage({ type: "start-session", item, minutes: Number($("minutes").value), intent }).catch(() => null);
    if (r?.ok) {
      $("breath").textContent = "Go ahead. Stillwater will tell you when the time is up.";
      $("prompt-form").hidden = true;
      if (!q.get("overlay") && url) setTimeout(() => location.replace(url), 700);
    } else {
      $("go").disabled = false;
      $("prompt-error").textContent = r?.message ? r.message[0].toUpperCase() + r.message.slice(1) + "." : "Could not reach Stillwater.";
      $("prompt-error").hidden = false;
    }
  });
}

// Go back to the page once it is no longer blocked, and follow changes to
// the block (a re-entry wait ended and the rule is now behind a prompt, an
// allowance renewed, a countdown appeared). (As an overlay the content
// script does this for the cover.) The question goes to whoever blocked the
// page: a block the extension made itself carries a `reason` and is
// re-checked by the extension; otherwise the Stillwater service is asked,
// with the title and YouTube channel the page was blocked on.
async function poll() {
  if (!url || q.get("overlay")) return;
  let r;
  try {
    r = await api.runtime.sendMessage({
      type: "still-blocked",
      url,
      reason: q.get("reason"),
      title: q.get("t"),
      channel: q.get("ch"),
    });
  } catch {
    return; // background asleep
  }
  if (r?.blocked === false) {
    if (notTooOften(`reopen:${url}`, 15_000)) location.replace(url);
  } else if (r?.blocked === true && typeof r.href === "string" && !embedded && !q.get("reason")) {
    let next;
    try {
      next = new URL(r.href);
    } catch {
      return;
    }
    if (next.origin !== location.origin || next.pathname !== location.pathname) return;
    if ((q.get("offline") || blockKind(next.searchParams) !== blockKind(q)) && notTooOften(`swap:${url}`, 3000)) {
      location.replace(next.href);
    }
  }
}
poll();
setInterval(poll, 10000);
// The background asks when Stillwater says the rules changed.
api.runtime.onMessage.addListener((m) => {
  if (m?.type === "recheck-page") setTimeout(poll, 200 + Math.random() * 800);
});
