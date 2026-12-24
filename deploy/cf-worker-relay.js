// xdown Free Cloudflare Worker Relay (0 MB Azure Egress)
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
    "Access-Control-Max-Age": "86400",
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
    .replace(/^\[|\]$/g, "")
    .replace(/\.+$/, "");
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

  const ipv4 = h.match(/^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/);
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
      const dq = mapped.match(/^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/);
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
  const clean = String(name || "video.mp4").replace(/[\r\n"/\\]+/g, "_").trim() || "video.mp4";
  const ascii = clean.replace(/[^\x20-\x7e]/g, "_");
  const encoded = encodeURIComponent(clean);
  return `attachment; filename="${ascii}"; filename*=UTF-8''${encoded}`;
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
        JSON.stringify({ ok: false, error: `Upstream error: ${err && err.message ? err.message : err}` }),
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
