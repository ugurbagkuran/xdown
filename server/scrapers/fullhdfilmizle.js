import https from "https";
import http from "http";
import { fetchBuffer, fetchBufferWithMeta, checkUrlReachable, httpsAgent, httpAgent } from "../utils/fetcher.js";

let currentBaseUrl = "https://www.fullhdfilmizle.fit";

function updateBaseUrl(finalUrl) {
  try {
    const parsed = new URL(finalUrl);
    if (parsed.protocol === "https:" || parsed.protocol === "http:") {
      currentBaseUrl = parsed.origin;
    }
  } catch (_) {}
}

export function getBaseUrl() {
  return currentBaseUrl;
}

export function decodeHtmlEntities(str) {
  if (!str) return "";
  return String(str)
    .replace(/&#x([0-9a-f]+);/gi, (_, hex) => String.fromCodePoint(parseInt(hex, 16)))
    .replace(/&#(\d+);/g, (_, dec) => String.fromCodePoint(parseInt(dec, 10)))
    .replace(/&amp;/g, "&")
    .replace(/&quot;/g, '"')
    .replace(/&apos;/g, "'")
    .replace(/&lt;/g, "<")
    .replace(/&gt;/g, ">")
    .replace(/&nbsp;/g, " ");
}

export function decodeSpgCerceve(cipherB64, keyB64) {
  const cipher = Buffer.from(cipherB64, "base64");
  const key = Buffer.from(keyB64, "base64");
  if (key.length === 0) return [];
  const out = Buffer.alloc(cipher.length);
  for (let i = 0; i < cipher.length; i++) {
    out[i] = cipher[i] ^ key[i % key.length];
  }
  return out.toString("utf-8").split("|");
}

export function computeXSp(sp, spT) {
  const n = Number(spT) || 0;
  const r = Math.floor(2176782336 * Math.random()).toString(36);
  const input = `${sp}|${n}|${r}`;
  let h = 2166136261;
  for (let i = 0; i < input.length; i++) {
    h ^= input.charCodeAt(i);
    h = Math.imul(h, 16777619) >>> 0;
  }
  return `${n}.${r}.${h.toString(16)}`;
}

function normalizeSubtitleLang(lang) {
  const l = String(lang || "").toLowerCase().trim();
  if (l === "tur" || l === "tr") return "tr";
  if (l === "eng" || l === "en") return "en";
  if (l === "deu" || l === "ger" || l === "de") return "de";
  if (l === "fra" || l === "fre" || l === "fr") return "fr";
  if (l === "spa" || l === "es") return "es";
  return l || "tr";
}

function postFormAjax(ajaxUrl, postData, referer, redirectCount = 0) {
  return new Promise((resolve, reject) => {
    if (redirectCount > 5) {
      return reject(new Error("Çok fazla yönlendirme (AJAX redirect loop)"));
    }
    const parsedAjax = new URL(ajaxUrl);
    const isHttps = parsedAjax.protocol === "https:";
    const client = isHttps ? https : http;
    const agent = isHttps ? httpsAgent : httpAgent;

    const options = {
      hostname: parsedAjax.hostname,
      port: parsedAjax.port || undefined,
      path: parsedAjax.pathname + parsedAjax.search,
      method: "POST",
      headers: {
        "Content-Type": "application/x-www-form-urlencoded",
        "Content-Length": Buffer.byteLength(postData),
        Referer: referer || `${parsedAjax.origin}/`,
        Origin: parsedAjax.origin,
        "User-Agent":
          "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
        "X-Requested-With": "XMLHttpRequest",
      },
      agent,
      timeout: 12000,
    };

    const req = client.request(options, (resp) => {
      if (
        [301, 302, 303, 307, 308].includes(resp.statusCode) &&
        resp.headers.location
      ) {
        resp.resume();
        const nextUrl = new URL(resp.headers.location, ajaxUrl).toString();
        updateBaseUrl(nextUrl);
        return postFormAjax(nextUrl, postData, referer, redirectCount + 1)
          .then(resolve)
          .catch(reject);
      }

      const chunks = [];
      resp.on("data", (c) => chunks.push(c));
      resp.on("end", () => resolve(Buffer.concat(chunks)));
      resp.on("error", reject);
    });
    req.on("timeout", () => {
      req.destroy();
      reject(new Error("AJAX bağlantı zaman aşımı (12s)"));
    });
    req.on("error", reject);
    req.write(postData);
    req.end();
  });
}

// Helper: admin-ajax POST to get iframe URL for a given player name
export async function fetchPlayerIframeUrl(
  postId,
  nonce,
  playerName,
  filmUrl,
  partKey = "",
  ajaxUrl = "",
) {
  let targetAjaxUrl = ajaxUrl;
  if (!targetAjaxUrl) {
    if (filmUrl) {
      try {
        targetAjaxUrl = new URL("/wp-admin/admin-ajax.php", filmUrl).toString();
      } catch (_) {
        targetAjaxUrl = `${currentBaseUrl}/wp-admin/admin-ajax.php`;
      }
    } else {
      targetAjaxUrl = `${currentBaseUrl}/wp-admin/admin-ajax.php`;
    }
  }

  const postData = `action=get_video_url&nonce=${encodeURIComponent(nonce)}&post_id=${encodeURIComponent(postId)}&player_name=${encodeURIComponent(playerName)}&part_key=${encodeURIComponent(partKey)}`;
  const ajaxBuf = await postFormAjax(
    targetAjaxUrl,
    postData,
    filmUrl || `${currentBaseUrl}/`,
  );

  try {
    const ajaxJson = JSON.parse(ajaxBuf.toString("utf-8"));
    if (!ajaxJson || !ajaxJson.success || !ajaxJson.data || !ajaxJson.data.url) {
      return null;
    }
    return ajaxJson.data.url;
  } catch (_) {
    return null;
  }
}

// Helper: extract manifest URL from player page HTML
export function extractManifestFromHtml(html, pageUrl = "") {
  const directPatterns = [
    /["']?(https?:\/\/[^\s'"<>]+\/cdn\/hls\/[^\s'"<>]+master\.txt[^\s'"<>]*)["']?/i,
    /file:\s*["']?(https?:\/\/[^\s'"<>]+master\.txt[^\s'"<>]*)["']?/i,
    /file:\s*["']?(https?:\/\/[^\s'"<>]+\.m3u8[^\s'"<>]*)["']?/i,
    /["'](https?:\/\/[^'"]+\/manifests\/[^'"]+\/master\.txt(?:\?[^'"]*)?)["']/i,
    /["'](https?:\/\/[^'"<\s]+\.m3u8(?:[^'"<\s]*)?)["']/i,
    /source:\s*["']?(https?:\/\/[^\s'"<>]+\.m3u8[^\s'"<>]*)["']?/i,
  ];
  for (const pat of directPatterns) {
    const found = html.match(pat);
    if (found && found[1])
      return { manifestUrl: found[1], candidateUrls: [found[1]] };
  }

  try {
    const streamUrlM = html.match(/\bstreamUrl\s*=\s*["']([^"']+)["']/);
    if (streamUrlM) {
      const raw = streamUrlM[1].replace(/\\\//g, "/");
      if (raw.startsWith("http"))
        return { manifestUrl: raw, candidateUrls: [raw] };
      if (pageUrl) {
        const full = new URL(raw, pageUrl).toString();
        return { manifestUrl: full, candidateUrls: [full] };
      }
    }
  } catch (_) {}

  try {
    const videoUrlM = html.match(/"videoUrl"\s*:\s*"([^"]+)"/);
    const videoServerM = html.match(/"videoServer"\s*:\s*"(\d+)"/);
    const hostListM = html.match(/"hostList"\s*:\s*(\{[\s\S]+?\})\s*,/);

    if (videoUrlM && videoServerM && hostListM) {
      const relativePath = videoUrlM[1].replace(/\\\//g, "/");
      const serverId = videoServerM[1];
      let hostList;
      try {
        hostList = JSON.parse(hostListM[1]);
      } catch (_) {}
      if (hostList) {
        const hosts = hostList[serverId] || [];
        const allHosts = Object.values(hostList).flat();
        const primaryHosts = [...new Set([...hosts, ...allHosts])];
        if (primaryHosts.length > 0) {
          const candidateUrls = primaryHosts.map(
            (h) =>
              `https://${h}${relativePath.startsWith("/") ? relativePath : "/" + relativePath}`,
          );
          return { manifestUrl: candidateUrls[0], candidateUrls };
        }
      }
    }

    const sourcesM = html.match(/"videoSources"\s*:\s*\[([^\]]+)\]/);
    if (sourcesM) {
      const fileM = sourcesM[1].match(/"file"\s*:\s*"([^"]+)"/);
      if (fileM) {
        const raw = fileM[1].replace(/\\\//g, "/");
        if (raw.startsWith("http"))
          return { manifestUrl: raw, candidateUrls: [raw] };
        if (pageUrl) {
          try {
            const full = new URL(raw, pageUrl).toString();
            return { manifestUrl: full, candidateUrls: [full] };
          } catch (_) {}
        }
      }
    }
  } catch (_) {}

  try {
    const jwM = html.match(/jwplayer\([^)]+\)\.setup\(\s*(\{[\s\S]+?\})\s*\)/);
    if (jwM) {
      const fileM = jwM[1].match(/"file"\s*:\s*"([^"]+)"/);
      if (fileM) {
        const url = fileM[1].replace(/\\\//g, "/");
        return { manifestUrl: url, candidateUrls: [url] };
      }
    }
  } catch (_) {}

  try {
    const relM = html.match(
      /"videoUrl"\s*:\s*"(\/cdn\/hls\/[^"]+master\.txt)"/,
    );
    if (relM && pageUrl) {
      const full = new URL(relM[1].replace(/\\\//g, "/"), pageUrl).toString();
      return { manifestUrl: full, candidateUrls: [full] };
    }
  } catch (_) {}

  return null;
}

function parseFspPlayerConfig(html, pageUrl) {
  const fspIdx = html.indexOf("window.FSP");
  if (fspIdx === -1) return null;

  const fspSnippet = html.slice(fspIdx);
  const streamM = fspSnippet.match(/stream\s*:\s*["']([^"']+)["']/);
  if (!streamM) return null;

  const manifestUrl = new URL(streamM[1], pageUrl).toString();

  let sp = null;
  let spT = null;
  const spgM = html.match(/window\.SPG_A\s*=\s*(\{[^}]+\})/);
  if (spgM) {
    try {
      const spg = JSON.parse(spgM[1]);
      if (spg && spg.sp && spg.spT) {
        sp = String(spg.sp);
        spT = Number(spg.spT);
      }
    } catch (_) {}
  }

  let subtitles = [];
  const tracksM = fspSnippet.match(/tracks\s*:\s*(\[[\s\S]*?\]),/);
  if (tracksM) {
    try {
      const rawTracks = JSON.parse(tracksM[1]);
      const pageOrigin = new URL(pageUrl).origin + "/";
      const byLang = new Map();
      for (const t of rawTracks) {
        if (!t || !t.file) continue;
        const isCaption =
          t.kind === "captions" ||
          t.kind === "subtitles" ||
          (t.file.toLowerCase().includes(".vtt") && t.kind !== "thumbnails");
        if (!isCaption) continue;

        const normLang = normalizeSubtitleLang(t.lang);
        const existing = byLang.get(normLang);
        const entry = {
          src: new URL(t.file, pageUrl).toString(),
          lang: normLang,
          label: t.label || normLang.toUpperCase(),
          forced: !!t.forced,
          referer: pageOrigin,
        };
        if (!existing || (existing.forced && !entry.forced)) {
          byLang.set(normLang, entry);
        }
      }
      subtitles = Array.from(byLang.values()).map(({ forced, ...rest }) => rest);
    } catch (_) {}
  }

  return {
    manifestUrl,
    iframeUrl: pageUrl,
    streamReferer: pageUrl,
    sp,
    spT,
    subtitles,
    candidateUrls: [manifestUrl],
  };
}

// Extracts stream info from a SetPlay / FastPlay / generic player iframe URL
export async function extractStreamFromIframe(iframeUrl, referer = "") {
  const effectiveReferer = referer || `${currentBaseUrl}/`;
  const { buffer: buf1, finalUrl: resolvedIframe1 } = await fetchBufferWithMeta(iframeUrl, {
    Referer: effectiveReferer,
  });
  let targetUrl = resolvedIframe1;
  let targetHtml = buf1.toString("utf-8");

  // 1) Handle SPG.cerceve("id", cipherB64, keyB64) wrapper (e.g. setplay.skin -> fastplay.mom)
  const cerceveM = targetHtml.match(
    /SPG\.cerceve\(\s*["'][^"']+["']\s*,\s*["']([^"']+)["']\s*,\s*["']([^"']+)["']\s*\)/,
  );
  if (cerceveM) {
    const decoded = decodeSpgCerceve(cerceveM[1], cerceveM[2]);
    if (decoded[0] && /^https?:\/\//i.test(decoded[0])) {
      const nextReferer = new URL(targetUrl).origin + "/";
      const { buffer: buf2, finalUrl: resolvedIframe2 } = await fetchBufferWithMeta(
        decoded[0],
        { Referer: nextReferer },
      );
      targetUrl = resolvedIframe2;
      targetHtml = buf2.toString("utf-8");
    }
  }

  // 2) Handle FastPlay window.FSP + window.SPG_A
  const fspResult = parseFspPlayerConfig(targetHtml, targetUrl);
  if (fspResult) {
    return fspResult;
  }

  // 3) Legacy extractManifestFromHtml on target HTML
  const extracted = extractManifestFromHtml(targetHtml, targetUrl);
  if (extracted) {
    let workingUrl = null;
    if (extracted.candidateUrls.length > 1) {
      for (const candidate of extracted.candidateUrls) {
        const ok = await checkUrlReachable(candidate, targetUrl);
        if (ok) {
          workingUrl = candidate;
          break;
        }
      }
    }
    return {
      manifestUrl: workingUrl || extracted.manifestUrl,
      iframeUrl: targetUrl,
      streamReferer: `${new URL(targetUrl).origin}/`,
      sp: null,
      spT: null,
      subtitles: [],
      candidateUrls: extracted.candidateUrls,
    };
  }

  // 4) Fallback: single nested plain <iframe>
  const nestedIframeM = targetHtml.match(/<iframe[^>]+src=["']([^"']+)["']/i);
  if (nestedIframeM && !nestedIframeM[1].startsWith("about:")) {
    const nestedUrl = nestedIframeM[1].startsWith("http")
      ? nestedIframeM[1]
      : new URL(nestedIframeM[1], targetUrl).toString();
    const { buffer: nestedBuf, finalUrl: resolvedNested } = await fetchBufferWithMeta(
      nestedUrl,
      { Referer: targetUrl },
    );
    const nestedHtml = nestedBuf.toString("utf-8");

    const nestedFsp = parseFspPlayerConfig(nestedHtml, resolvedNested);
    if (nestedFsp) {
      return nestedFsp;
    }

    const nestedExtracted = extractManifestFromHtml(nestedHtml, resolvedNested);
    if (nestedExtracted) {
      let workingUrl = null;
      if (nestedExtracted.candidateUrls.length > 1) {
        for (const candidate of nestedExtracted.candidateUrls) {
          const ok = await checkUrlReachable(candidate, resolvedNested);
          if (ok) {
            workingUrl = candidate;
            break;
          }
        }
      }
      return {
        manifestUrl: workingUrl || nestedExtracted.manifestUrl,
        iframeUrl: resolvedNested,
        streamReferer: `${new URL(resolvedNested).origin}/`,
        sp: null,
        spT: null,
        subtitles: [],
        candidateUrls: nestedExtracted.candidateUrls,
      };
    }
  }

  return null;
}

// Searches movies on fullhdfilmizle (follows domain redirects dynamically)
export async function searchMovies(q) {
  const searchUrl = `${currentBaseUrl}/?s=${encodeURIComponent(q)}`;
  const { buffer: buf, finalUrl } = await fetchBufferWithMeta(
    searchUrl,
    { Referer: `${currentBaseUrl}/` },
    0,
    10000,
  );
  updateBaseUrl(finalUrl);
  const html = buf.toString("utf-8");
  const films = [];
  const blocks = html.split('<div class="movie-box">').slice(1);
  for (const block of blocks) {
    const hrefM = block.match(/href="(https?:\/\/[^"]+)"/);
    const titleM = block.match(
      /<div class="film-ismi">\s*<a[^>]*>([\s\S]*?)<\/a>/,
    );
    const posterM =
      block.match(/data-src="([^"]+)"/) ||
      block.match(/<img[^>]+src="(https?:\/\/[^"]+)"/);
    const yearM = block.match(/<div class="film-yil">[^0-9]*(\d{4})/);
    const ratingM = block.match(/<div class="bolum-ust">[^0-9]*([0-9.]+)/);
    if (hrefM && titleM) {
      films.push({
        url: hrefM[1],
        title: decodeHtmlEntities(titleM[1].replace(/<[^>]+>/g, "").trim()),
        poster: posterM ? posterM[1] : null,
        year: yearM ? yearM[1] : null,
        rating: ratingM ? ratingM[1] : null,
        type: "movie",
      });
    }
  }
  return films;
}

// Extracts player configuration data (postId, nonce, ajaxUrl, languages, sources)
export async function extractMoviePlayer(url) {
  const { buffer: buf, finalUrl } = await fetchBufferWithMeta(url, {
    Referer: `${currentBaseUrl}/`,
  });
  updateBaseUrl(finalUrl);
  const pageOrigin = new URL(finalUrl).origin;
  const html = buf.toString("utf-8");

  const ajaxUrlM = html.match(/ajaxurl:\s*['"]([^'"]+)['"]/i);
  const ajaxUrl = ajaxUrlM ? ajaxUrlM[1].replace(/\\\//g, "/") : `${pageOrigin}/wp-admin/admin-ajax.php`;

  const nonceM = html.match(/nonce:\s*['"]([a-f0-9]+)['"]/i);
  let postId = null;
  const postIdM =
    html.match(/data-part="(\d+)"/) ||
    html.match(/data-post-id="(\d+)"/i) ||
    html.match(/Change_Source\('(\d+)'/);
  if (postIdM) postId = postIdM[1];

  if (!nonceM || !postId) {
    throw new Error("Post ID veya nonce bulunamadı.");
  }

  const languages = [];
  const langRe = /switchLanguage\('([^']+)'\)/g;
  let lm;
  const seenLangs = new Set();
  while ((lm = langRe.exec(html)) !== null) {
    const langKey = lm[1];
    if (!seenLangs.has(langKey)) {
      seenLangs.add(langKey);
      let label = "Türkçe Seçenek";
      if (langKey.includes("dublaj")) label = "Türkçe Dublaj";
      else if (langKey.includes("altyazi")) label = "Türkçe Altyazılı";
      else if (langKey.includes("orjinal")) label = "Orijinal Dil";
      languages.push({ key: langKey, label });
    }
  }

  if (languages.length === 0) {
    languages.push({ key: "", label: "Türkçe Dublaj" });
  }

  const sources = {};
  const playerRe = /Change_Source\(\s*['"]\d+['"]\s*,\s*['"]([^'"]+)['"](?:\s*,\s*['"]?([^'")]+?)['"]?)?\s*(?:,|\))/g;
  let pm;
  while ((pm = playerRe.exec(html)) !== null) {
    const playerName = pm[1].trim();
    let partKey = (pm[2] || "").trim();
    if (partKey === "this") partKey = "";

    if (!sources[partKey]) {
      sources[partKey] = [];
    }
    if (!sources[partKey].includes(playerName)) {
      sources[partKey].push(playerName);
    }
  }

  // Fallback: copy players if no sources parsed for keys
  languages.forEach((l) => {
    if (!sources[l.key] || sources[l.key].length === 0) {
      const allPlayers = [];
      Object.values(sources).forEach((arr) => {
        arr.forEach((p) => {
          if (!allPlayers.includes(p)) allPlayers.push(p);
        });
      });
      sources[l.key] = allPlayers.length > 0 ? allPlayers : ["SetPlay", "FastPlay"];
    }
  });

  return {
    postId,
    nonce: nonceM[1],
    ajaxUrl,
    languages,
    sources,
  };
}
