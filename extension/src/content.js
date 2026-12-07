// Stillwater content script: tells the background which YouTube channel a
// page belongs to, and applies page features (feed/Shorts hiding packs).
"use strict";
(() => {
  const api = globalThis.browser ?? globalThis.chrome;
  const host = location.hostname;
  let features = {};
  let styleEl = null;

  // ---------------------------------------------------------------- features

  function hostMatches(h, list) {
    return list.some((d) => h === d || h.endsWith("." + d));
  }

  // ---------------------------------------------------------------- overlay

  // A block page shown on top of the page (rules set to "overlay"): the page
  // keeps its state underneath but cannot be seen, scrolled or heard.
  let overlayHost = null;
  let overlaySrc = null;
  let overlayTimer = null;

  function attachOverlay() {
    if (!overlaySrc) return;
    if (!overlayHost) {
      overlayHost = document.createElement("stillwater-overlay");
      const root = overlayHost.attachShadow({ mode: "closed" });
      const frame = document.createElement("iframe");
      frame.src = overlaySrc;
      frame.setAttribute("style", "border:0;width:100%;height:100%;display:block;background:#1e1f22");
      root.appendChild(frame);
    }
    overlayHost.setAttribute(
      "style",
      "all:initial;position:fixed!important;inset:0!important;z-index:2147483647!important;display:block!important;" +
        "width:100vw!important;height:100vh!important;opacity:1!important;visibility:visible!important",
    );
    if (!overlayHost.isConnected) document.documentElement.appendChild(overlayHost);
    document.documentElement.style.setProperty("overflow", "hidden", "important");
  }

  function quietPage() {
    for (const m of document.querySelectorAll("video, audio")) {
      if (!m.paused) m.pause();
    }
    attachOverlay(); // put it back if the page removed it
  }

  function showOverlay(src) {
    if (overlaySrc === src && overlayHost?.isConnected) return;
    if (overlayHost && overlaySrc !== src) {
      overlayHost.remove();
      overlayHost = null;
    }
    overlaySrc = src;
    attachOverlay();
    quietPage();
    clearInterval(overlayTimer);
    overlayTimer = setInterval(quietPage, 500);
  }

  function hideOverlay() {
    overlaySrc = null;
    clearInterval(overlayTimer);
    overlayTimer = null;
    overlayHost?.remove();
    overlayHost = null;
    document.documentElement.style.removeProperty("overflow");
  }

  new MutationObserver(() => {
    if (overlaySrc && !overlayHost?.isConnected) attachOverlay();
  }).observe(document.documentElement, { childList: true });

  api.runtime.sendMessage({ type: "overlay-query" }).then((r) => {
    if (r?.src) showOverlay(r.src);
  }).catch(() => {});

  // ---------------------------------------------------------------- image blur

  const MIN_SIDE = 128;
  const MAX_TRIES = 6;
  let blurStyle = null;
  let imageObserver = null;
  const seen = new WeakMap(); // img -> src being judged

  function blurCss() {
    return "img:not([data-sw-ok]):not([data-sw-small]){filter:blur(28px)!important;}" +
      "img[data-sw-blur]{filter:blur(28px)!important;}";
  }

  function judge(img, tries = 0) {
    const src = img.currentSrc || img.src;
    if (!src) return;
    if (img.naturalWidth && img.naturalWidth < MIN_SIDE && img.naturalHeight < MIN_SIDE) {
      img.dataset.swSmall = "1";
      return;
    }
    if (/\.svg(\?|#|$)/i.test(src) || src.startsWith("data:image/svg")) {
      img.dataset.swOk = "1"; // vector logo or icon
      return;
    }
    seen.set(img, src);
    const msg = { type: "classify", url: null, dataUrl: null };
    if (src.startsWith("blob:")) {
      // Page-made images: draw them here (same origin, so readable).
      try {
        const c = document.createElement("canvas");
        const scale = Math.min(1, 384 / Math.max(img.naturalWidth, img.naturalHeight));
        c.width = Math.max(1, Math.round(img.naturalWidth * scale));
        c.height = Math.max(1, Math.round(img.naturalHeight * scale));
        c.getContext("2d").drawImage(img, 0, 0, c.width, c.height);
        msg.dataUrl = c.toDataURL("image/jpeg", 0.85);
      } catch {
        return; // stays blurred
      }
    } else {
      msg.url = src;
    }
    api.runtime.sendMessage(msg).then((r) => {
      if (seen.get(img) !== src) return; // changed meanwhile
      const v = r?.verdict;
      if (v === "show" || v === "skip") {
        delete img.dataset.swBlur;
        img.dataset.swOk = "1";
      } else if (v === "blur") {
        img.dataset.swBlur = "1";
      } else if (tries < MAX_TRIES) {
        setTimeout(() => judge(img, tries + 1), 4000 * (tries + 1));
      }
    }).catch(() => {});
  }

  function watchImage(img) {
    if (!imageObserver) return;
    imageObserver.observe(img);
  }

  function startImageFilter() {
    if (blurStyle) return;
    blurStyle = document.createElement("style");
    blurStyle.dataset.stillwater = "blur";
    blurStyle.textContent = blurCss();
    (document.head ?? document.documentElement).appendChild(blurStyle);
    imageObserver = new IntersectionObserver((entries) => {
      for (const e of entries) {
        if (!e.isIntersecting) continue;
        const img = e.target;
        imageObserver.unobserve(img);
        if (img.complete && img.naturalWidth) judge(img);
        else img.addEventListener("load", () => judge(img), { once: true });
      }
    }, { rootMargin: "300px" });
    document.querySelectorAll("img").forEach(watchImage);
  }

  function stopImageFilter() {
    blurStyle?.remove();
    blurStyle = null;
    imageObserver?.disconnect();
    imageObserver = null;
    document.querySelectorAll("img[data-sw-blur]").forEach((i) => delete i.dataset.swBlur);
  }

  new MutationObserver((muts) => {
    if (!imageObserver) return;
    for (const m of muts) {
      if (m.type === "attributes" && m.target.tagName === "IMG") {
        const img = m.target;
        delete img.dataset.swOk;
        delete img.dataset.swBlur;
        delete img.dataset.swSmall;
        watchImage(img);
        continue;
      }
      for (const n of m.addedNodes) {
        if (n.nodeType !== 1) continue;
        if (n.tagName === "IMG") watchImage(n);
        else n.querySelectorAll?.("img").forEach(watchImage);
      }
    }
  }).observe(document.documentElement, { childList: true, subtree: true, attributes: true, attributeFilter: ["src", "srcset"] });

  function applyFeatures() {
    if (features.image_filter) {
      document.documentElement.removeAttribute("data-sw-noblur");
      startImageFilter();
    } else {
      // Lift the early stylesheet if it was injected before the filter was turned off.
      document.documentElement.setAttribute("data-sw-noblur", "");
      stopImageFilter();
    }
    const css = (features.packs ?? [])
      .filter((p) => hostMatches(host, p.hosts ?? []))
      .map((p) => `/* ${p.id} */\n${p.css}`)
      .join("\n");
    if (!css) {
      styleEl?.remove();
      styleEl = null;
      return;
    }
    if (!styleEl) {
      styleEl = document.createElement("style");
      styleEl.dataset.stillwater = "packs";
    }
    styleEl.textContent = css;
    const root = document.head ?? document.documentElement;
    if (root && styleEl.parentNode !== root) root.appendChild(styleEl);
    // Redirects that packs ask for (e.g. YouTube Shorts → normal player).
    for (const p of features.packs ?? []) {
      if (!hostMatches(host, p.hosts ?? [])) continue;
      if (p.nsfw_check === "reddit") checkRedditNsfw(p.name);
      for (const r of p.redirects ?? []) {
        const m = location.pathname.match(new RegExp(r.from));
        if (m) {
          location.replace(r.to.replace(/\$(\d)/g, (_, i) => m[Number(i)] ?? ""));
          return;
        }
      }
    }
  }

  // A subreddit marked 18+ gets the block page (Reddit NSFW pack).
  const nsfwChecked = new Map(); // subreddit -> over18
  async function checkRedditNsfw(packName) {
    const m = location.pathname.match(/^\/r\/([A-Za-z0-9_]+)/);
    if (!m) return;
    const sub = m[1].toLowerCase();
    let over18 = nsfwChecked.get(sub);
    if (over18 === undefined) {
      try {
        const r = await fetch(`/r/${sub}/about.json`, { credentials: "omit" });
        over18 = !!(await r.json())?.data?.over18;
      } catch {
        over18 = false;
      }
      nsfwChecked.set(sub, over18);
    }
    if (over18) {
      // `reason` marks a block the extension made itself: the block page
      // re-checks it here, not with the Stillwater service.
      const q = new URLSearchParams({ url: location.href, name: packName, reason: "reddit_nsfw" });
      location.replace(api.runtime.getURL(`pages/block.html?${q}`));
    }
  }

  // Single-page sites change address without loading a page.
  let lastHref = location.href;
  setInterval(() => {
    if (location.href !== lastHref) {
      lastHref = location.href;
      applyFeatures();
    }
  }, 700);

  // Keep our style element in place if the page rebuilds <head>.
  new MutationObserver(() => {
    if (styleEl && !styleEl.isConnected) applyFeatures();
    if (blurStyle && !blurStyle.isConnected) (document.head ?? document.documentElement).appendChild(blurStyle);
  }).observe(document.documentElement, { childList: true, subtree: true });

  api.runtime.onMessage.addListener((msg) => {
    if (msg?.type === "overlay") showOverlay(msg.src);
    if (msg?.type === "overlay-off") hideOverlay();
    if (msg?.type === "features") {
      features = msg.features ?? {};
      applyFeatures();
    }
  });
  api.runtime.sendMessage({ type: "get-features" }).then((r) => {
    features = r?.features ?? {};
    applyFeatures();
  }).catch(() => {});

  // ---------------------------------------------------------------- YouTube channels

  if (!hostMatches(host, ["youtube.com"])) return;
  let last = null;

  function currentChannel() {
    const p = location.pathname;
    const direct = p.match(/^\/(@[^/]+)/);
    if (direct) return decodeURIComponent(direct[1]);
    const sel = [
      "ytd-watch-metadata ytd-channel-name a[href^='/@']",
      "ytd-video-owner-renderer a[href^='/@']",
      "ytd-reel-player-overlay-renderer a[href^='/@']",
      "yt-reel-channel-bar-view-model a[href^='/@']",
      "link[itemprop='url'][href*='/@']",
    ];
    for (const s of sel) {
      const a = document.querySelector(s);
      const href = a?.getAttribute("href") ?? "";
      const m = href.match(/\/(@[^/?]+)/);
      if (m) return decodeURIComponent(m[1]);
    }
    const id = document.querySelector("meta[itemprop='channelId']")?.getAttribute("content");
    return id || null;
  }

  // The channel is sent with the address it was found on: it only counts
  // for that page.
  function report() {
    const c = currentChannel();
    const key = `${location.href}|${c}`;
    if (c && key !== last) {
      last = key;
      api.runtime.sendMessage({ type: "channel", channel: c, href: location.href }).catch(() => {});
    }
  }

  document.addEventListener("yt-navigate-finish", () => {
    last = null;
    report();
    applyFeatures();
  });
  setInterval(report, 1500);
})();
