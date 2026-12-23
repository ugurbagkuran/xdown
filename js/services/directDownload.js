// Tarayici ici 0 MB sunucu egress (Azure kotasi harcamayan) direkt indirici & Cloudflare Worker Relay yardimcisi

export const CLOUDFLARE_WORKER_SOURCE = `// xdown Free Cloudflare Worker Relay (0 MB Azure Egress)
// Kurulum: Cloudflare Dashboard -> Workers & Pages -> Create Worker -> Bu kodu yapistirip Deploy edin.
// Opsiyonel guvenlik: Settings -> Variables -> RELAY_SECRET adli bir gizli degisken ekleyin.
// Ucretsiz plan: Gunde 100.000 istek, sinirsiz bant genisligi (egress), kredi karti gerekmez.

const DEFAULT_UA =
  "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

const MAX_REDIRECTS = 5;

function corsHeaders(extra = {}) {
  return {
    "Access-Control-Allow-Origin": "*",
    "Access-Control-Allow-Methods": "GET, HEAD, OPTIONS",
    "Access-Control-Allow-Headers": "Range, X-Relay-Token, Content-Type",
    "Access-Control-Expose-Headers":
      "Content-Length, Content-Range, Accept-Ranges, Content-Type, Content-Disposition",
    ...extra,
  };
}

function isBlockedIpv4(a, b, c, d) {
  if (
    a < 0 || a > 255 ||
    b < 0 || b > 255 ||
    c < 0 || c > 255 ||
    d < 0 || d > 255
  ) {
    return true;
  }
  if (a === 0 || a === 10 || a === 127) return true;
  if (a === 100 && b >= 64 && b <= 127) return true;
  if (a === 169 && b === 254) return true;
  if (a === 172 && b >= 16 && b <= 31) return true;
  if (a === 192 && b === 168) return true;
  if (a === 198 && (b === 18 || b === 19)) return true;
  if (a >= 224) return true;
  return false;
}

function isBlockedHost(hostname) {
  const h = String(hostname || "")
    .toLowerCase()
    .replace(/^\\[|\\]$/g, "")
    .replace(/\\.+$/, "");
  if (!h) return true;
  if (
    h === "localhost" ||
    h.endsWith(".localhost") ||
    h === "0.0.0.0" ||
    h.endsWith(".local") ||
    h.endsWith(".internal") ||
    h.endsWith(".arpa")
  ) {
    return true;
  }

  const ipv4 = h.match(/^(\\d{1,3})\\.(\\d{1,3})\\.(\\d{1,3})\\.(\\d{1,3})$/);
  if (ipv4) {
    return isBlockedIpv4(
      Number(ipv4[1]),
      Number(ipv4[2]),
      Number(ipv4[3]),
      Number(ipv4[4])
    );
  }

  if (h.includes(":")) {
    if (
      h === "::" ||
      h === "::1" ||
      h === "0:0:0:0:0:0:0:0" ||
      h === "0:0:0:0:0:0:0:1"
    ) {
      return true;
    }
    if (h.startsWith("::ffff:")) {
      const mapped = h.slice("::ffff:".length);
      const dq = mapped.match(/^(\\d{1,3})\\.(\\d{1,3})\\.(\\d{1,3})\\.(\\d{1,3})$/);
      if (dq) {
        return isBlockedIpv4(
          Number(dq[1]),
          Number(dq[2]),
          Number(dq[3]),
          Number(dq[4])
        );
      }
      const hex = mapped.match(/^([0-9a-f]{1,4}):([0-9a-f]{1,4})$/);
      if (hex) {
        const hi = parseInt(hex[1], 16);
        const lo = parseInt(hex[2], 16);
        return isBlockedIpv4((hi >> 8) & 255, hi & 255, (lo >> 8) & 255, lo & 255);
      }
      return true;
    }
    if (
      /^fe[89ab][0-9a-f]:/.test(h) ||
      /^f[cd][0-9a-f]{2}:/.test(h) ||
      /^ff[0-9a-f]{2}:/.test(h) ||
      /^64:ff9b:/.test(h)
    ) {
      return true;
    }
  }

  return false;
}

function checkAuth(request, url, env) {
  const secret = (env && env.RELAY_SECRET ? String(env.RELAY_SECRET) : "").trim();
  if (!secret) return true;
  const given = (
    request.headers.get("X-Relay-Token") ||
    url.searchParams.get("token") ||
    ""
  ).trim();
  return given === secret;
}

function safeDisposition(name) {
  const clean = String(name || "video.mp4").replace(/[\\r\\n"/\\\\]+/g, "_").trim() || "video.mp4";
  const ascii = clean.replace(/[^\\x20-\\x7e]/g, "_");
  const encoded = encodeURIComponent(clean);
  return \`attachment; filename="\${ascii}"; filename*=UTF-8''\${encoded}\`;
}

export default {
  async fetch(request, env) {
    const url = new URL(request.url);

    if (request.method === "OPTIONS") {
      return new Response(null, { status: 204, headers: corsHeaders() });
    }

    if (request.method !== "GET" && request.method !== "HEAD") {
      return new Response("Method Not Allowed", { status: 405, headers: corsHeaders() });
    }

    const hasSecret = Boolean(env && env.RELAY_SECRET && String(env.RELAY_SECRET).trim());

    if (url.pathname === "/health") {
      if (!checkAuth(request, url, env)) {
        return new Response(JSON.stringify({ ok: false, error: "Unauthorized" }), {
          status: 401,
          headers: corsHeaders({ "Content-Type": "application/json; charset=utf-8" }),
        });
      }
      return new Response(
        JSON.stringify({ ok: true, service: "xdown-relay", authRequired: hasSecret }),
        {
          status: 200,
          headers: corsHeaders({ "Content-Type": "application/json; charset=utf-8" }),
        }
      );
    }

    if (!checkAuth(request, url, env)) {
      return new Response(JSON.stringify({ ok: false, error: "Unauthorized" }), {
        status: 401,
        headers: corsHeaders({ "Content-Type": "application/json; charset=utf-8" }),
      });
    }

    const targetRaw = (url.searchParams.get("url") || "").trim();
    if (!targetRaw) {
      return new Response(
        JSON.stringify({ ok: true, service: "xdown-relay", usage: "/?url=<https_url>&ref=<referer>&name=<filename>" }),
        {
          status: 200,
          headers: corsHeaders({ "Content-Type": "application/json; charset=utf-8" }),
        }
      );
    }

    let currentUrl;
    try {
      currentUrl = new URL(targetRaw);
    } catch {
      return new Response(JSON.stringify({ ok: false, error: "Invalid target URL" }), {
        status: 400,
        headers: corsHeaders({ "Content-Type": "application/json; charset=utf-8" }),
      });
    }

    if (currentUrl.protocol !== "http:" && currentUrl.protocol !== "https:") {
      return new Response(JSON.stringify({ ok: false, error: "Unsupported protocol" }), {
        status: 400,
        headers: corsHeaders({ "Content-Type": "application/json; charset=utf-8" }),
      });
    }
    if (isBlockedHost(currentUrl.hostname)) {
      return new Response(JSON.stringify({ ok: false, error: "Blocked target host" }), {
        status: 403,
        headers: corsHeaders({ "Content-Type": "application/json; charset=utf-8" }),
      });
    }

    const headers = new Headers();
    headers.set("User-Agent", DEFAULT_UA);
    const range = request.headers.get("Range");
    if (range) headers.set("Range", range);

    const ref = (url.searchParams.get("ref") || "").trim();
    if (ref) {
      try {
        const refUrl = new URL(ref);
        if (refUrl.protocol === "http:" || refUrl.protocol === "https:") {
          headers.set("Referer", ref);
          headers.set("Origin", refUrl.origin);
        }
      } catch {
        // Ignore invalid referer
      }
    }

    let upstream = null;
    try {
      for (let hop = 0; hop <= MAX_REDIRECTS; hop++) {
        upstream = await fetch(currentUrl.toString(), {
          method: request.method,
          headers,
          redirect: "manual",
        });

        const isRedirect =
          upstream.status === 301 ||
          upstream.status === 302 ||
          upstream.status === 303 ||
          upstream.status === 307 ||
          upstream.status === 308;
        const location = upstream.headers.get("Location");

        if (!isRedirect || !location) {
          break;
        }

        try {
          if (upstream.body) await upstream.body.cancel();
        } catch {
          // Ignore cancel error
        }

        if (hop === MAX_REDIRECTS) {
          return new Response(JSON.stringify({ ok: false, error: "Too many redirects" }), {
            status: 502,
            headers: corsHeaders({ "Content-Type": "application/json; charset=utf-8" }),
          });
        }

        let nextUrl;
        try {
          nextUrl = new URL(location, currentUrl);
        } catch {
          return new Response(JSON.stringify({ ok: false, error: "Invalid redirect URL" }), {
            status: 502,
            headers: corsHeaders({ "Content-Type": "application/json; charset=utf-8" }),
          });
        }

        if (nextUrl.protocol !== "http:" && nextUrl.protocol !== "https:") {
          return new Response(JSON.stringify({ ok: false, error: "Blocked redirect protocol" }), {
            status: 403,
            headers: corsHeaders({ "Content-Type": "application/json; charset=utf-8" }),
          });
        }
        if (isBlockedHost(nextUrl.hostname)) {
          return new Response(JSON.stringify({ ok: false, error: "Blocked redirect host" }), {
            status: 403,
            headers: corsHeaders({ "Content-Type": "application/json; charset=utf-8" }),
          });
        }

        currentUrl = nextUrl;
      }
    } catch (err) {
      return new Response(
        JSON.stringify({ ok: false, error: \`Upstream error: \${err && err.message ? err.message : err}\` }),
        {
          status: 502,
          headers: corsHeaders({ "Content-Type": "application/json; charset=utf-8" }),
        }
      );
    }

    const outHeaders = new Headers(corsHeaders());
    for (const h of ["content-type", "content-length", "content-range", "accept-ranges", "cache-control"]) {
      const v = upstream.headers.get(h);
      if (v) outHeaders.set(h, v);
    }
    outHeaders.set("X-Content-Type-Options", "nosniff");
    const ctype = upstream.headers.get("content-type") || "";
    if (/html|svg/i.test(ctype)) {
      outHeaders.set("Content-Security-Policy", "sandbox");
    }
    const dlName = (url.searchParams.get("name") || "").trim();
    if (dlName) {
      outHeaders.set("Content-Disposition", safeDisposition(dlName));
    }

    return new Response(upstream.body, {
      status: upstream.status,
      headers: outHeaders,
    });
  },
};
`;

export function normalizeRelayBase(raw) {
  return String(raw || "").trim().replace(/\/+$/, "");
}

export function buildRelayUrl(relayUrl, relayToken, targetUrl, referer = "", downloadName = "", includeTokenInQuery = true) {
  const base = normalizeRelayBase(relayUrl);
  if (!base) return "";
  const params = new URLSearchParams();
  params.set("url", String(targetUrl || ""));
  if (referer) params.set("ref", String(referer));
  if (downloadName) params.set("name", String(downloadName));
  if (includeTokenInQuery && relayToken) params.set("token", String(relayToken).trim());
  return `${base}/?${params.toString()}`;
}

export async function testRelayConnection(relayUrl, relayToken = "") {
  const base = normalizeRelayBase(relayUrl);
  if (!base) return { ok: false, error: "Relay URL boş." };
  let parsed;
  try {
    parsed = new URL(base);
    if (parsed.protocol !== "https:" && parsed.protocol !== "http:") {
      return { ok: false, error: "URL http:// veya https:// ile başlamalı." };
    }
  } catch (_) {
    return { ok: false, error: "Geçersiz URL biçimi." };
  }

  const ctrl = new AbortController();
  const timer = setTimeout(() => ctrl.abort(), 8000);
  try {
    const headers = {};
    if (relayToken && String(relayToken).trim()) {
      headers["X-Relay-Token"] = String(relayToken).trim();
    }
    const res = await fetch(`${base}/health`, {
      method: "GET",
      headers,
      signal: ctrl.signal,
    });
    const text = await res.text();
    let data = null;
    try { data = JSON.parse(text); } catch (_) {}
    if (!res.ok) {
      return {
        ok: false,
        error: (data && data.error) || `HTTP ${res.status}`,
      };
    }
    if (!data || data.ok !== true) {
      return { ok: false, error: "Relay beklenmeyen yanıt döndü." };
    }
    return { ok: true, authRequired: Boolean(data.authRequired) };
  } catch (err) {
    if (err && err.name === "AbortError") {
      return { ok: false, error: "Relay yanıt vermedi (8 sn zaman aşımı)." };
    }
    return { ok: false, error: (err && err.message) || "Bağlantı hatası." };
  } finally {
    clearTimeout(timer);
  }
}

function hexToBytes(hexStr) {
  const clean = String(hexStr || "").trim().replace(/^0x/i, "");
  const padded = clean.length % 2 === 1 ? `0${clean}` : clean;
  const out = new Uint8Array(padded.length / 2);
  for (let i = 0; i < out.length; i++) {
    out[i] = parseInt(padded.slice(i * 2, i * 2 + 2), 16) || 0;
  }
  return out;
}

function buildAesIv(ivHex, mediaSequence, segmentIndex) {
  const clean = String(ivHex || "").trim().replace(/^0x/i, "");
  const iv = new Uint8Array(16);
  if (clean) {
    const padded = clean.length < 32 ? clean.padStart(32, "0") : clean.slice(-32);
    iv.set(hexToBytes(padded).subarray(0, 16), 0);
    return iv;
  }
  const seq = BigInt(mediaSequence || 0) + BigInt(segmentIndex || 0);
  const view = new DataView(iv.buffer);
  view.setBigUint64(8, seq, false);
  return iv;
}

export async function decryptSegment(rawUint8, method, key, iv, stripBytes, mediaSequence, segmentIndex, cachedCryptoKey = null) {
  const m = String(method || "none").toLowerCase();
  if (m === "none" || m === "") return rawUint8;
  if (m === "strip") {
    const n = Number(stripBytes) || 0;
    return n >= rawUint8.length ? new Uint8Array(0) : rawUint8.subarray(n);
  }
  if (m === "xor") {
    const keyStr = String(key || "0").trim();
    let keyBytes;
    if (/^0x/i.test(keyStr)) {
      keyBytes = hexToBytes(keyStr);
    } else if (/^\d+$/.test(keyStr)) {
      keyBytes = new Uint8Array([parseInt(keyStr, 10) & 0xff]);
    } else {
      keyBytes = new TextEncoder().encode(keyStr);
    }
    if (!keyBytes.length) return rawUint8;
    const out = new Uint8Array(rawUint8.length);
    for (let i = 0; i < rawUint8.length; i++) {
      out[i] = rawUint8[i] ^ keyBytes[i % keyBytes.length];
    }
    return out;
  }
  if (m === "aes-128") {
    if (!globalThis.crypto || !globalThis.crypto.subtle) {
      throw new Error("AES-128 şifre çözme için HTTPS (güvenli bağlantı) gerekir.");
    }
    let cryptoKey = cachedCryptoKey;
    if (!cryptoKey) {
      const keyBytes = hexToBytes(key);
      if (keyBytes.length !== 16) throw new Error("AES-128 anahtarı 16 byte olmalı.");
      cryptoKey = await globalThis.crypto.subtle.importKey("raw", keyBytes, { name: "AES-CBC" }, false, ["decrypt"]);
    }
    const ivBytes = buildAesIv(iv, mediaSequence, segmentIndex);
    const decrypted = await globalThis.crypto.subtle.decrypt({ name: "AES-CBC", iv: ivBytes }, cryptoKey, rawUint8);
    return new Uint8Array(decrypted);
  }
  return rawUint8;
}

export function isFmp4Buffer(u8) {
  if (!u8 || u8.length < 8) return false;
  const sig = String.fromCharCode(u8[4], u8[5], u8[6], u8[7]);
  return sig === "ftyp" || sig === "styp" || sig === "moof" || sig === "moov" || sig === "sidx" || sig === "mdat";
}

function triggerBrowserDownload(blob, fileName) {
  const objUrl = URL.createObjectURL(blob);
  const a = document.createElement("a");
  a.href = objUrl;
  a.download = fileName;
  a.style.display = "none";
  document.body.appendChild(a);
  a.click();
  setTimeout(() => {
    a.remove();
    try { URL.revokeObjectURL(objUrl); } catch (_) {}
  }, 60000);
}

function sleepAbortable(ms, signal) {
  return new Promise((resolve, reject) => {
    if (signal && signal.aborted) {
      reject(new DOMException("Aborted", "AbortError"));
      return;
    }
    const t = setTimeout(() => {
      if (signal) signal.removeEventListener("abort", onAbort);
      resolve();
    }, ms);
    const onAbort = () => {
      clearTimeout(t);
      reject(new DOMException("Aborted", "AbortError"));
    };
    if (signal) signal.addEventListener("abort", onAbort, { once: true });
  });
}

export async function startClientHlsDownload({
  outputName,
  segments,
  suggestion = {},
  hasInitSegment = false,
  referer = "",
  relayUrl = "",
  relayToken = "",
  signal = null,
  onProgress = () => {},
}) {
  const base = normalizeRelayBase(relayUrl);
  if (!base) throw new Error("Cloudflare Worker Relay URL ayarlı değil.");
  if (!Array.isArray(segments) || segments.length === 0) {
    throw new Error("İndirilecek segment listesi boş.");
  }

  const method = String(suggestion.method || "none").toLowerCase();
  const key = suggestion.key || "";
  const iv = suggestion.iv || "";
  const stripBytes = Number(suggestion.stripBytes) || 0;
  const mediaSequence = Number(suggestion.mediaSequence) || 0;

  let cachedCryptoKey = null;
  if (method === "aes-128") {
    if (!globalThis.crypto || !globalThis.crypto.subtle) {
      throw new Error("AES-128 şifre çözme için HTTPS (güvenli bağlantı) gerekir.");
    }
    const keyBytes = hexToBytes(key);
    if (keyBytes.length !== 16) throw new Error("Geçersiz AES-128 anahtarı.");
    cachedCryptoKey = await globalThis.crypto.subtle.importKey("raw", keyBytes, { name: "AES-CBC" }, false, ["decrypt"]);
  }

  const internalCtrl = new AbortController();
  const onExternalAbort = () => internalCtrl.abort();
  if (signal) {
    if (signal.aborted) {
      internalCtrl.abort();
      throw new DOMException("Aborted", "AbortError");
    }
    signal.addEventListener("abort", onExternalAbort, { once: true });
  }

  const trimmedToken = String(relayToken || "").trim();
  const fetchHeaders = trimmedToken ? { "X-Relay-Token": trimmedToken } : {};

  const total = segments.length;
  const results = new Array(total);
  let nextIdx = 0;
  let completed = 0;
  let totalBytes = 0;

  const workers = [];
  const workerCount = Math.min(6, total);

  try {
    for (let w = 0; w < workerCount; w++) {
      workers.push((async () => {
        try {
          while (true) {
            if (internalCtrl.signal.aborted) {
              throw new DOMException("Aborted", "AbortError");
            }
            const i = nextIdx++;
            if (i >= total) break;

            const targetUrl = segments[i];
            const proxied = buildRelayUrl(base, trimmedToken, targetUrl, referer, "", false);
            let lastErr = null;
            let dec = null;

            for (let attempt = 1; attempt <= 3; attempt++) {
              if (internalCtrl.signal.aborted) {
                throw new DOMException("Aborted", "AbortError");
              }
              try {
                const resp = await fetch(proxied, {
                  method: "GET",
                  headers: fetchHeaders,
                  signal: internalCtrl.signal,
                });
                if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
                const ab = await resp.arrayBuffer();
                if (hasInitSegment && i === 0) {
                  dec = new Uint8Array(ab);
                } else {
                  const mediaIdx = hasInitSegment ? i - 1 : i;
                  dec = await decryptSegment(
                    new Uint8Array(ab),
                    method,
                    key,
                    iv,
                    stripBytes,
                    mediaSequence,
                    mediaIdx,
                    cachedCryptoKey
                  );
                }
                break;
              } catch (err) {
                if (err && err.name === "AbortError") throw err;
                lastErr = err;
                if (attempt < 3) {
                  await sleepAbortable(700 * attempt, internalCtrl.signal);
                }
              }
            }

            if (!dec) {
              throw new Error(`Parça #${i} indirilemedi: ${(lastErr && lastErr.message) || "Hata"}`);
            }

            if (internalCtrl.signal.aborted) {
              throw new DOMException("Aborted", "AbortError");
            }

            results[i] = dec;
            completed++;
            totalBytes += dec.byteLength;
            onProgress({ completed, total, bytes: totalBytes, status: "running", log: "" });
          }
        } catch (err) {
          internalCtrl.abort();
          throw err;
        }
      })());
    }

    await Promise.all(workers);

    if (internalCtrl.signal.aborted) {
      throw new DOMException("Aborted", "AbortError");
    }

    const fmp4 = results.length > 0 && isFmp4Buffer(results[0]);
    const cleanBase = String(outputName || "video").replace(/\.(mp4|ts|mkv)$/i, "") || "video";
    const finalName = `${cleanBase}.${fmp4 ? "mp4" : "ts"}`;
    const mime = fmp4 ? "video/mp4" : "video/mp2t";

    const blob = new Blob(results, { type: mime });
    triggerBrowserDownload(blob, finalName);

    onProgress({
      completed: total,
      total,
      bytes: totalBytes,
      status: "completed",
      finalName,
      log: `Cihaza indirildi (${finalName}) · 0 MB sunucu kotası`,
    });

    return { finalName, bytes: totalBytes, fmp4 };
  } finally {
    if (signal) signal.removeEventListener("abort", onExternalAbort);
  }
}
