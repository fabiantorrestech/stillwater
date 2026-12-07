// Stillwater browser extension — background script.
//
// It holds no rules of its own: the local Stillwater watcher
// (ws://127.0.0.1:47600) decides. The extension reports what you are
// looking at, redirects blocked tabs to the block page, and keeps the last
// network rules installed so plain-domain rules survive a watcher restart.
// (The one block it makes itself is the Reddit 18+ check that the
// "Reddit: no NSFW" pack asks of the content script.)
// No data ever leaves this computer.
"use strict";

const api = globalThis.browser ?? globalThis.chrome;
const IS_FIREFOX = typeof globalThis.browser !== "undefined" && api.runtime.getURL("").startsWith("moz-extension://");
const WS_URL = "ws://127.0.0.1:47600";
const BLOCK_PAGE = api.runtime.getURL("pages/block.html");
const CHECK_TIMEOUT_MS = 3000;
const FAIL_CLOSED_AFTER_MS = 60_000;
const FAIL_CLOSED_RULE_ID = 1;

let ws = null;
let connected = false;
// Fail-closed state outlives the service worker: Chromium stops an idle
// worker (there is no WebSocket traffic while the watcher is down) and the
// alarm starts a fresh copy, which must still know since when the link has
// been down and whether the service asked for fail-closed.
// `disconnectedSince` lasts the browser session (session storage where there
// is one); `failClosed` is the service's setting, kept in local storage.
const linkArea = api.storage.session ?? api.storage.local;
let disconnectedSince = null; // ms; null while connected
let everConnected = false; // since this copy started
let failClosed = false;
let failClosedHeard = false; // told by the service since this copy started
let failClosedActive = false;

function setDisconnectedSince(t) {
  disconnectedSince = t;
  linkArea.set({ disconnectedSince: t }).catch(() => {});
}

const linkStateLoaded = (async () => {
  try {
    const [{ failClosed: fc }, { disconnectedSince: ds }] = await Promise.all([
      api.storage.local.get("failClosed"),
      linkArea.get("disconnectedSince"),
    ]);
    if (!failClosedHeard) failClosed = !!fc;
    if (!everConnected) {
      if (typeof ds === "number" && ds > 0 && ds <= Date.now()) disconnectedSince = ds;
      else setDisconnectedSince(Date.now());
    }
  } catch {
    if (!everConnected && disconnectedSince == null) disconnectedSince = Date.now();
  }
  try {
    const rules = (await api.declarativeNetRequest?.getDynamicRules()) ?? [];
    failClosedActive = rules.some((r) => r.id === FAIL_CLOSED_RULE_ID);
  } catch {
    /* no network rules here */
  }
})();
let reqSeq = 0;
const pending = new Map(); // req -> resolve
let features = {};
let retryMs = 1000;

function browserName() {
  if (IS_FIREFOX) return "firefox";
  if (navigator.brave) return "brave";
  const ua = navigator.userAgentData?.brands?.map((b) => b.brand.toLowerCase()) ?? [];
  if (ua.some((b) => b.includes("brave"))) return "brave";
  if (ua.some((b) => b.includes("google chrome"))) return "chrome";
  return "chromium";
}

async function incognitoAllowed() {
  try {
    return await api.extension.isAllowedIncognitoAccess();
  } catch {
    return false;
  }
}

async function installType() {
  try {
    return (await api.management.getSelf()).installType ?? "";
  } catch {
    return "";
  }
}

function send(msg) {
  if (ws && ws.readyState === WebSocket.OPEN) {
    ws.send(JSON.stringify(msg));
    return true;
  }
  return false;
}

// ---------------------------------------------------------------- connection

function connect() {
  if (ws && (ws.readyState === WebSocket.OPEN || ws.readyState === WebSocket.CONNECTING)) return;
  try {
    ws = new WebSocket(WS_URL);
  } catch {
    scheduleReconnect();
    return;
  }
  ws.onopen = async () => {
    connected = true;
    everConnected = true;
    retryMs = 1000;
    setDisconnectedSince(null);
    await linkStateLoaded;
    await setFailClosed(false);
    send({
      type: "hello",
      browser: browserName(),
      version: api.runtime.getManifest().version,
      incognito_allowed: await incognitoAllowed(),
      install_type: await installType(),
    });
    reportActive();
  };
  ws.onmessage = (ev) => {
    let m;
    try {
      m = JSON.parse(ev.data);
    } catch {
      return;
    }
    onMessage(m);
  };
  ws.onclose = () => {
    // Failed attempts do not restart the count: a copy that has not
    // connected keeps the time an earlier copy lost the link (or its start).
    if (connected) setDisconnectedSince(Date.now());
    connected = false;
    for (const resolve of pending.values()) resolve(null);
    pending.clear();
    for (const resolve of pendingImages.values()) resolve("retry");
    pendingImages.clear();
    for (const resolve of pendingSessions.values()) resolve({ ok: false, message: "Stillwater disconnected" });
    pendingSessions.clear();
    scheduleReconnect();
  };
  ws.onerror = () => {};
}

function scheduleReconnect() {
  setTimeout(connect, retryMs);
  retryMs = Math.min(retryMs * 2, 5000);
}

// Stillwater installed a newer copy of this extension: ask the browser to
// fetch it now instead of at its next periodic check (hours away).
function newer(a, b) {
  const pa = String(a).split(".").map(Number), pb = String(b).split(".").map(Number);
  for (let i = 0; i < Math.max(pa.length, pb.length); i++) {
    if ((pa[i] || 0) !== (pb[i] || 0)) return (pa[i] || 0) > (pb[i] || 0);
  }
  return false;
}
async function maybeUpdate(latest) {
  if (!latest || !newer(latest, api.runtime.getManifest().version) || !api.runtime.requestUpdateCheck) return;
  const { lastUpdateCheck = 0 } = await api.storage.local.get("lastUpdateCheck");
  if (Date.now() - lastUpdateCheck < 10 * 60 * 1000) return;
  await api.storage.local.set({ lastUpdateCheck: Date.now() });
  try {
    await api.runtime.requestUpdateCheck();
  } catch {
    /* throttled or unsupported */
  }
}
api.runtime.onUpdateAvailable?.addListener(() => api.runtime.reload());

async function onMessage(m) {
  switch (m.type) {
    case "verdict": {
      const resolve = pending.get(m.req);
      if (resolve) {
        pending.delete(m.req);
        resolve(m);
      }
      break;
    }
    case "rules": {
      const fc = !!m.fail_closed;
      failClosedHeard = true;
      if (fc !== failClosed) api.storage.local.set({ failClosed: fc }).catch(() => {});
      failClosed = fc;
      await linkStateLoaded;
      await installRules(m.rules);
      break;
    }
    case "recheck":
      recheckAll();
      break;
    case "features":
      featuresHeard = true;
      features = m.features ?? {};
      maybeUpdate(features.extension_version);
      await api.storage.local.set({ features });
      await syncEarlyBlur();
      broadcastFeatures();
      maybeShowSetup();
      break;
    case "ping":
      send({ type: "pong", nonce: m.nonce });
      break;
    case "session_result": {
      const resolve = pendingSessions.get(m.req);
      if (resolve) {
        pendingSessions.delete(m.req);
        resolve({ ok: !!m.ok, message: m.message ?? "" });
      }
      break;
    }
    case "image_verdict": {
      const resolve = pendingImages.get(m.req);
      if (resolve) {
        pendingImages.delete(m.req);
        resolve(m.verdict);
      }
      break;
    }
  }
}

// ---------------------------------------------------------------- network rules

// The watcher's redirect rules send a blocked address to
// `/pages/block.html?item=…` (it does not know this copy's extension id), so
// the page would not know which address was blocked. Rewrite them to carry
// the address in the fragment (`…#https://site/path`): the block page then
// reopens it when the block ends, and asks for the countdown or prompt.
// The substitution replaces what the regex matched, so it matches the whole
// address.
function withAddress(rule) {
  const path = rule?.action?.redirect?.extensionPath;
  if (typeof path !== "string" || !path.startsWith("/pages/block.html") || path.includes("#")) return rule;
  const cond = rule.condition ?? {};
  if (cond.urlFilter || (cond.regexFilter && cond.regexFilter !== "^https?://")) return rule;
  // In a substitution `\0` is the whole match and a backslash must be doubled.
  const target = api.runtime.getURL(path.slice(1)).replace(/\\/g, "\\\\") + "#\\0";
  return {
    ...rule,
    action: { type: "redirect", redirect: { regexSubstitution: target } },
    condition: { ...cond, regexFilter: "^https?://.*" },
  };
}

async function installRules(rules) {
  const dnr = api.declarativeNetRequest;
  if (!dnr || !Array.isArray(rules)) return;
  const update = async (addRules) => {
    const existing = await dnr.getDynamicRules();
    const keep = failClosedActive ? [FAIL_CLOSED_RULE_ID] : [];
    await dnr.updateDynamicRules({
      removeRuleIds: existing.map((r) => r.id).filter((id) => !keep.includes(id)),
      addRules,
    });
  };
  try {
    await update(rules.map(withAddress));
  } catch (e) {
    // A browser that refuses the rewritten rules still gets the plain ones.
    console.warn("network rules with the address refused", e);
    await update(rules);
  }
}

async function setFailClosed(on) {
  const dnr = api.declarativeNetRequest;
  if (!dnr || on === failClosedActive) return;
  failClosedActive = on;
  if (on) {
    const rule = {
      id: FAIL_CLOSED_RULE_ID,
      priority: 100,
      action: { type: "redirect", redirect: { extensionPath: "/pages/block.html?offline=1" } },
      condition: { regexFilter: "^https?://", resourceTypes: ["main_frame"] },
    };
    // With the address, the page reopens it once Stillwater is back.
    await dnr
      .updateDynamicRules({ removeRuleIds: [FAIL_CLOSED_RULE_ID], addRules: [withAddress(rule)] })
      .catch(() => dnr.updateDynamicRules({ removeRuleIds: [FAIL_CLOSED_RULE_ID], addRules: [rule] }));
  } else {
    await dnr.updateDynamicRules({ removeRuleIds: [FAIL_CLOSED_RULE_ID] });
  }
}

// ---------------------------------------------------------------- checking pages

function checkable(url) {
  return typeof url === "string" && (url.startsWith("http://") || url.startsWith("https://") || url.startsWith("file://"));
}

function ask(url, title, channel) {
  return new Promise((resolve) => {
    const req = ++reqSeq;
    if (!send({ type: "check", req, url, title: title ?? null, channel: channel ?? null })) {
      resolve(null);
      return;
    }
    pending.set(req, resolve);
    setTimeout(() => {
      if (pending.delete(req)) resolve(null);
    }, CHECK_TIMEOUT_MS);
  });
}

// `ctx` is what the page was checked with besides its address (title,
// YouTube channel): the block page asks again with the same facts, or a
// title- or channel-based rule would look lifted and send it straight back.
// The service's own `reason` for a block (e.g. "reentry": a re-entry wait,
// `until` is when you may come back) goes in `why`, not `reason`: `reason`
// marks a block the extension made itself and is re-checked here, never
// with the service.
function blockPageUrl(url, page, overlay = false, ctx = {}) {
  const p = new URLSearchParams({ url });
  if (overlay) p.set("overlay", "1");
  if (ctx.title) p.set("t", String(ctx.title).slice(0, 500));
  if (ctx.channel) p.set("ch", String(ctx.channel));
  if (page) {
    p.set("item", String(page.item));
    p.set("name", page.name);
    if (page.until) p.set("until", page.until);
    if (typeof page.reason === "string" && page.reason) p.set("why", page.reason);
    if (page.prompt) p.set("prompt", JSON.stringify(page.prompt));
    if (page.break_minutes) p.set("break", String(page.break_minutes));
    for (const r of page.reminders ?? []) p.append("r", r);
  }
  return `${BLOCK_PAGE}?${p}`;
}

const lastChecked = new Map(); // tabId -> "url|title|channel"
const overlaid = new Set(); // tabs currently covered by an overlay
const lastGood = new Map(); // tabId -> last address found not blocked there

// Ask the tab's content script to cover (or uncover) the page. It may not
// be loaded yet on a fresh navigation, so retry a few times.
async function setOverlay(tabId, src) {
  for (let i = 0; i < 10; i++) {
    try {
      await api.tabs.sendMessage(tabId, src ? { type: "overlay", src } : { type: "overlay-off" });
      return true;
    } catch {
      await new Promise((r) => setTimeout(r, 300));
    }
  }
  return false;
}

async function checkTab(tab, force = false) {
  if (!tab || tab.id === undefined || !checkable(tab.url)) return;
  const channel = channelOf(tab);
  const key = `${tab.url}|${tab.title ?? ""}|${channel ?? ""}`;
  if (!force && lastChecked.get(tab.id) === key) return;
  lastChecked.set(tab.id, key);
  const v = await ask(tab.url, tab.title, channel);
  const ctx = { title: tab.title, channel };
  if (v && !v.block) lastGood.set(tab.id, tab.url);
  if (v?.block && v.page?.overlay) {
    overlaid.add(tab.id);
    if (!(await setOverlay(tab.id, blockPageUrl(tab.url, v.page, true, ctx)))) {
      // No content script (e.g. a store page): fall back to the block page.
      overlaid.delete(tab.id);
      api.tabs.update(tab.id, { url: blockPageUrl(tab.url, v.page, false, ctx) }).catch(() => {});
    }
  } else if (v?.block) {
    overlaid.delete(tab.id);
    try {
      await api.tabs.update(tab.id, { url: blockPageUrl(tab.url, v.page, false, ctx) });
    } catch {
      /* tab closed */
    }
  } else if (v && overlaid.delete(tab.id)) {
    setOverlay(tab.id, null);
  } else if (v && force) {
    // `overlaid` is lost when the worker restarts: uncover anyway (the
    // content script ignores this when nothing is covered).
    api.tabs.sendMessage(tab.id, { type: "overlay-off" }).catch(() => {});
  }
}

async function recheckAll() {
  lastChecked.clear();
  const tabs = await api.tabs.query({});
  for (const t of tabs) checkTab(t, true);
  // Block pages are extension pages, which checkTab skips: ask them to look
  // again now (a block may have ended or turned into a prompt).
  try {
    Promise.resolve(api.runtime.sendMessage({ type: "recheck-page" })).catch(() => {});
  } catch {
    /* no block page open */
  }
}

api.tabs.onUpdated.addListener((tabId, info, tab) => {
  if (info.url || info.title || info.status === "loading") checkTab(tab);
  if (info.audible !== undefined) reportActive();
});
api.tabs.onActivated.addListener(() => reportActive());
api.tabs.onRemoved.addListener((tabId) => {
  lastChecked.delete(tabId);
  overlaid.delete(tabId);
  lastGood.delete(tabId);
  channels.delete(tabId);
});
api.windows.onFocusChanged.addListener(() => reportActive());

// ---------------------------------------------------------------- usage reporting

async function reportActive() {
  if (!connected) return;
  let tab = null;
  let focused = false;
  try {
    const win = await api.windows.getLastFocused({ populate: false });
    focused = !!win?.focused;
    [tab] = await api.tabs.query({ active: true, windowId: win.id });
  } catch {
    /* no windows */
  }
  send({
    type: "active",
    url: tab && checkable(tab.url) ? tab.url : null,
    title: tab?.title ?? null,
    audible: !!tab?.audible,
    focused,
    private: !!tab?.incognito,
    incognito_allowed: await incognitoAllowed(),
  });
}

// ---------------------------------------------------------------- image filter

const IMAGE_SIZE = 384;
const pendingImages = new Map(); // req -> resolve(verdict)
const imageVerdicts = new Map(); // url -> "show" | "blur"
let imageSlots = 4;
const imageWaiters = [];

async function withSlot(fn) {
  if (imageSlots === 0) await new Promise((r) => imageWaiters.push(r));
  imageSlots--;
  try {
    return await fn();
  } finally {
    imageSlots++;
    imageWaiters.shift()?.();
  }
}

function toBase64(buf) {
  const bytes = new Uint8Array(buf);
  let s = "";
  for (let i = 0; i < bytes.length; i += 0x8000) s += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
  return btoa(s);
}

// Downsize to at most IMAGE_SIZE px and encode as JPEG.
async function shrink(blob) {
  const bmp = await createImageBitmap(blob);
  const scale = Math.min(1, IMAGE_SIZE / Math.max(bmp.width, bmp.height));
  const w = Math.max(1, Math.round(bmp.width * scale));
  const h = Math.max(1, Math.round(bmp.height * scale));
  const canvas = new OffscreenCanvas(w, h);
  canvas.getContext("2d").drawImage(bmp, 0, 0, w, h);
  bmp.close?.();
  const out = await canvas.convertToBlob({ type: "image/jpeg", quality: 0.85 });
  return toBase64(await out.arrayBuffer());
}

const pendingSessions = new Map(); // req -> resolve

function startSession(item, minutes, intent) {
  return new Promise((resolve) => {
    const req = ++reqSeq;
    if (!send({ type: "start_session", req, item, minutes, intent })) {
      resolve({ ok: false, message: "Stillwater is not connected" });
      return;
    }
    pendingSessions.set(req, resolve);
    setTimeout(() => {
      if (pendingSessions.delete(req)) resolve({ ok: false, message: "No answer from Stillwater; try again" });
    }, 10_000);
  });
}

function askImage(data) {
  return new Promise((resolve) => {
    const req = ++reqSeq;
    if (!send({ type: "image", req, data })) {
      resolve("retry");
      return;
    }
    pendingImages.set(req, resolve);
    setTimeout(() => {
      if (pendingImages.delete(req)) resolve("retry");
    }, 30_000);
  });
}

// url (http/https/data) or a data URL the page drew itself.
async function classifyImage(url, dataUrl) {
  const key = url || dataUrl;
  const known = imageVerdicts.get(key);
  if (known) return known;
  if (!features.image_filter) return "skip";
  const verdict = await withSlot(async () => {
    let blob;
    try {
      blob = await (await fetch(dataUrl || url, { credentials: "include" })).blob();
    } catch {
      return "retry"; // network trouble: try again later
    }
    // Vector graphics are logos and icons, and workers cannot decode them.
    if (blob.type.includes("svg")) return "skip";
    let data;
    try {
      data = await shrink(blob);
    } catch {
      return "skip"; // not a decodable picture (broken or unsupported format)
    }
    return askImage(data);
  });
  if (verdict !== "retry") {
    if (imageVerdicts.size > 5000) imageVerdicts.clear();
    imageVerdicts.set(key, verdict);
  }
  return verdict;
}

// ---------------------------------------------------------------- content scripts

// tabId -> { url, channel }: the YouTube channel the content script found
// on that address. A channel only counts for the address it was seen on, so
// after a blocked video the next page in the tab (home, another channel's
// video) is not judged by the old channel.
const channels = new Map();

function samePage(a, b) {
  return typeof a === "string" && typeof b === "string" && a.split("#")[0] === b.split("#")[0];
}

function channelOf(tab) {
  const c = channels.get(tab.id);
  return c && samePage(c.url, tab.url) ? c.channel : null;
}

function hostMatches(h, list) {
  return list.some((d) => h === d || h.endsWith("." + d));
}

// Blocks the extension makes on its own, without the Stillwater service,
// are re-checked here rather than asked of the service (which knows nothing
// of them and would always say "not blocked").
//   reddit_nsfw: a subreddit marked 18+, while the "Reddit: no NSFW" pack is on.
// Returns true/false, or null when it cannot tell yet.
async function extensionStillBlocks(reason, url) {
  await featuresLoaded;
  if (reason === "reddit_nsfw") {
    if (!Array.isArray(features.packs)) return null; // never heard the settings
    let host;
    try {
      host = new URL(url).hostname.toLowerCase();
    } catch {
      return null;
    }
    return features.packs.some((p) => p?.nsfw_check === "reddit" && hostMatches(host, p.hosts ?? []));
  }
  return null; // a reason this copy does not know: stay blocked
}

async function stillBlocked(msg) {
  // Fail-closed still on: reopening the address would come straight back.
  await linkStateLoaded;
  if (!checkable(msg.url) || failClosedActive) return { blocked: null, connected };
  if (msg.reason) return { blocked: await extensionStillBlocks(String(msg.reason), msg.url), connected };
  const v = await ask(msg.url, msg.title ?? null, msg.channel ?? null);
  const r = { blocked: v ? !!v.block : null, connected };
  // The block as it stands now (rule, countdown, re-entry wait, prompt):
  // the page swaps itself for `href` when that differs from what it shows,
  // e.g. a re-entry wait ended and the rule is now behind a prompt.
  if (v?.block && v.page) {
    r.page = v.page;
    r.href = blockPageUrl(msg.url, v.page, false, { title: msg.title, channel: msg.channel });
  }
  return r;
}

// "Never mind" on a block page: leave without going back to the blocked
// address (going back could land on it and bounce to the block page). Go to
// the last page found not blocked in this tab, else a new tab page.
async function leaveTab(tabId, blockedUrl) {
  const prev = lastGood.get(tabId);
  const targets = [];
  if (prev && !samePage(prev, blockedUrl)) targets.push(prev);
  targets.push(IS_FIREFOX ? "about:newtab" : "chrome://newtab/", "about:blank");
  for (const url of targets) {
    try {
      await api.tabs.update(tabId, { url });
      return { ok: true };
    } catch {
      /* not allowed here: try the next */
    }
  }
  return { ok: false };
}

function broadcastFeatures() {
  api.tabs.query({}).then((tabs) => {
    for (const t of tabs) {
      api.tabs.sendMessage(t.id, { type: "features", features }).catch(() => {});
    }
  });
}

api.runtime.onMessage.addListener((msg, sender, sendResponse) => {
  if (msg?.type === "channel" && sender.tab) {
    const url = typeof msg.href === "string" ? msg.href : sender.tab.url;
    const prev = channels.get(sender.tab.id);
    if (!prev || prev.channel !== msg.channel || !samePage(prev.url, url)) {
      channels.set(sender.tab.id, { url, channel: msg.channel });
      checkTab(sender.tab, true);
    }
    return false;
  }
  if (msg?.type === "classify") {
    classifyImage(msg.url, msg.dataUrl).then((verdict) => sendResponse({ verdict }));
    return true;
  }
  if (msg?.type === "get-features") {
    // also used by the setup page
    sendResponse({ features });
    return false;
  }
  if (msg?.type === "overlay-query" && sender?.tab) {
    // A page just loaded, or a covered page checks again: should it be
    // covered? `known` is false when Stillwater did not answer.
    const tab = sender.tab;
    const channel = channelOf(tab);
    ask(tab.url, tab.title, channel).then((v) => {
      if (v?.block && v.page?.overlay) {
        overlaid.add(tab.id);
        sendResponse({ src: blockPageUrl(tab.url, v.page, true, { title: tab.title, channel }), known: true });
      } else {
        if (v) overlaid.delete(tab.id);
        sendResponse({ src: null, known: !!v });
        // A covered page whose rule now redirects instead of covering.
        if (msg.recheck && v?.block) {
          api.tabs.update(tab.id, { url: blockPageUrl(tab.url, v.page, false, { title: tab.title, channel }) }).catch(() => {});
        }
      }
    });
    return true;
  }
  if (msg?.type === "leave" && sender?.tab) {
    leaveTab(sender.tab.id, String(msg.url ?? "")).then(sendResponse);
    return true;
  }
  if (msg?.type === "ask-break") {
    send({ type: "ask_break", item: Number(msg.item) });
    return false;
  }
  if (msg?.type === "open-prompt") {
    send({ type: "open_prompt", item: Number(msg.item) });
    return false;
  }
  if (msg?.type === "start-session") {
    startSession(Number(msg.item), Number(msg.minutes), String(msg.intent ?? "")).then(sendResponse);
    return true;
  }
  if (msg?.type === "still-blocked") {
    // From the block page: is this address still blocked? Asked of whoever
    // blocked it: the extension itself (`reason`) or the Stillwater service.
    stillBlocked(msg).then(sendResponse);
    return true;
  }
  if (msg?.type === "status") {
    incognitoAllowed().then((incognito) => sendResponse({ connected, incognito, browser: browserName() }));
    return true;
  }
  return false;
});

// ---------------------------------------------------------------- watchdog

// Service workers can be stopped; alarms wake them so the link comes back.
api.alarms.create("stillwater-keepalive", { periodInMinutes: 0.5 });
api.alarms.onAlarm.addListener(() => tick());

async function tick() {
  connect();
  reportActive();
  await linkStateLoaded;
  if (!connected && failClosed && disconnectedSince != null && Date.now() - disconnectedSince > FAIL_CLOSED_AFTER_MS) {
    await setFailClosed(true);
  }
}
setInterval(tick, 5000);

// Private windows allowed but this extension not allowed in them: show
// how to fix it (once per browser session).
let setupShown = false;
async function maybeShowSetup() {
  if (setupShown || IS_FIREFOX || features.private_windows !== "with_extension") return;
  if (await incognitoAllowed()) return;
  setupShown = true;
  api.tabs.create({ url: api.runtime.getURL("pages/setup.html") });
}

// Blur pictures from the first paint while the image filter is on: a
// stylesheet registered for document_start, before the content script has
// heard the settings.
let earlyBlur = null; // Firefox registration handle, or true on Chromium
async function syncEarlyBlur() {
  const want = !!features.image_filter;
  if (want === !!earlyBlur) return;
  const spec = { matches: ["http://*/*", "https://*/*"], css: ["pages/blur-early.css"], runAt: "document_start" };
  try {
    if (IS_FIREFOX) {
      if (want) earlyBlur = await browser.contentScripts.register({ ...spec, css: [{ file: spec.css[0] }] });
      else { await earlyBlur.unregister(); earlyBlur = null; }
    } else if (want) {
      await api.scripting.unregisterContentScripts({ ids: ["sw-blur"] }).catch(() => {});
      await api.scripting.registerContentScripts([{ id: "sw-blur", ...spec, runAt: "document_start", persistAcrossSessions: true }]);
      earlyBlur = true;
    } else {
      await api.scripting.unregisterContentScripts({ ids: ["sw-blur"] }).catch(() => {});
      earlyBlur = null;
    }
  } catch (e) {
    console.warn("early blur", e);
  }
}

let featuresHeard = false; // from the service, since this copy started
const featuresLoaded = api.storage.local.get("features").then((s) => {
  if (!featuresHeard) features = s.features ?? {};
}).catch(() => {});
featuresLoaded.then(async () => {
  if (!IS_FIREFOX) {
    const regs = await api.scripting.getRegisteredContentScripts({ ids: ["sw-blur"] }).catch(() => []);
    earlyBlur = regs.length ? true : null;
  }
  await syncEarlyBlur();
});
connect();
