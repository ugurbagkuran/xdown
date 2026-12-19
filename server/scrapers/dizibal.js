import { fetchBuffer, fetchBufferWithMeta } from "../utils/fetcher.js";

let currentBaseUrl = "https://dizibal.org";

function updateBaseUrl(finalUrl) {
  try {
    const parsed = new URL(finalUrl);
    if (parsed.protocol === "https:" || parsed.protocol === "http:") {
      currentBaseUrl = parsed.origin;
    }
  } catch (_) {}
}

function decodeHtmlEntities(str) {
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

function normalizeLangCode(lang) {
  const l = String(lang || "").toLowerCase().trim();
  if (l === "tur" || l === "tr") return "tr";
  if (l === "eng" || l === "en" || l.startsWith("en-")) return "en";
  if (l === "deu" || l === "ger" || l === "de") return "de";
  if (l === "fra" || l === "fre" || l === "fr") return "fr";
  if (l === "spa" || l === "es") return "es";
  return l || "tr";
}

function normalizeAudioLabel(audioMeta, fallbackName = "Orijinal") {
  const lang = String((audioMeta && audioMeta.lang) || "").toLowerCase().trim();
  const label = String((audioMeta && audioMeta.label) || "").trim();
  if (
    (lang === "tr" || lang === "tur" || /t[üu]rk[çc]e/i.test(label)) &&
    !/altyaz/i.test(label)
  ) {
    return "Türkçe Dublaj";
  }
  if (label) return label;
  if (lang === "en" || lang === "eng") return "İngilizce (Orijinal)";
  return fallbackName;
}

function parseHlsAttrLine(line) {
  const attrs = {};
  const re = /([A-Z0-9-]+)=("([^"]*)"|[^,]*)/g;
  let m;
  while ((m = re.exec(line)) !== null) {
    attrs[m[1]] = m[3] !== undefined ? m[3] : m[2];
  }
  return attrs;
}

function parseEpisodesFromSeasonHtml(html, expectedSeason, baseUrl) {
  const bIdx = html.indexOf('id="bolumler"');
  const section = bIdx !== -1 ? html.slice(bIdx) : html;
  const epRe =
    /<a\s+href="(https?:\/\/[^"]+\/season\/(\d+)\/episode\/(\d+)[^"]*)"[^>]*>([\s\S]*?)<\/a>/gi;

  const episodesByNum = new Map();
  let m;
  while ((m = epRe.exec(section)) !== null) {
    const epUrl = new URL(m[1], baseUrl).toString();
    const seasonNum = parseInt(m[2], 10);
    const episodeNum = parseInt(m[3], 10);
    if (seasonNum !== expectedSeason) continue;
    if (episodesByNum.has(episodeNum)) continue;

    const inner = m[4];
    const nameM = inner.match(/<p[^>]*class="[^"]*font-semibold[^"]*"[^>]*>([\s\S]*?)<\/p>/i);
    const altM = inner.match(/<img[^>]+alt="([^"]*)"/i);
    const rawName = nameM
      ? decodeHtmlEntities(nameM[1].replace(/<[^>]+>/g, "").trim())
      : altM
        ? decodeHtmlEntities(altM[1].trim())
        : "";

    const displayTitle = rawName
      ? rawName.startsWith("(") && rawName.endsWith(")")
        ? ` ${rawName}`
        : ` (${rawName})`
      : "";

    episodesByNum.set(episodeNum, {
      url: epUrl,
      season: seasonNum,
      episode: episodeNum,
      name: rawName || `${episodeNum}. Bölüm`,
      title: `${seasonNum}. Sezon ${episodeNum}. Bölüm${displayTitle}`,
    });
  }

  return Array.from(episodesByNum.values()).sort((a, b) => a.episode - b.episode);
}

// Searches series (and anime) on dizibal.org
export async function searchSeries(q) {
  const searchUrl = `${currentBaseUrl}/ara/oneri?q=${encodeURIComponent(q)}`;
  const { buffer: buf, finalUrl } = await fetchBufferWithMeta(
    searchUrl,
    {
      Referer: `${currentBaseUrl}/`,
      Accept: "application/json",
    },
    0,
    12000,
  );
  updateBaseUrl(finalUrl);

  const seen = new Set();
  const results = [];

  try {
    const data = JSON.parse(buf.toString("utf-8"));
    const items = [
      ...(Array.isArray(data.series) ? data.series : []),
      ...(Array.isArray(data.anime) ? data.anime : []),
    ];
    for (const item of items) {
      if (!item || !item.url || seen.has(item.url)) continue;
      seen.add(item.url);
      results.push({
        url: item.url,
        title: decodeHtmlEntities(item.title || ""),
        poster: item.poster || null,
        year: item.year ? String(item.year) : null,
        rating: item.rating ? String(item.rating) : null,
        type: "series",
      });
    }
  } catch (_) {}

  if (results.length > 0) {
    return results;
  }

  // HTML fallback via /ara?q=...&tur=dizi
  try {
    const fallbackUrl = `${currentBaseUrl}/ara?q=${encodeURIComponent(q)}&tur=dizi`;
    const { buffer: fBuf, finalUrl: fFinalUrl } = await fetchBufferWithMeta(
      fallbackUrl,
      { Referer: `${currentBaseUrl}/` },
      0,
      12000,
    );
    updateBaseUrl(fFinalUrl);
    const html = fBuf.toString("utf-8");
    const cardRe =
      /<a\s+href="(https?:\/\/[^"]+\/(?:series|anime)\/[^"?#]+)"[^>]*>([\s\S]*?)<\/a>/gi;
    let m;
    while ((m = cardRe.exec(html)) !== null) {
      const itemUrl = m[1];
      if (seen.has(itemUrl)) continue;
      const inner = m[2];
      const imgM = inner.match(/<img[^>]+src="([^"]+)"[^>]*alt="([^"]*)"/i) ||
        inner.match(/<img[^>]+alt="([^"]*)"[^>]*src="([^"]+)"/i);
      const titleM = inner.match(/<h[23][^>]*>([\s\S]*?)<\/h[23]>/i) ||
        inner.match(/<p[^>]*class="[^"]*font-semibold[^"]*"[^>]*>([\s\S]*?)<\/p>/i);
      const rawTitle = titleM
        ? decodeHtmlEntities(titleM[1].replace(/<[^>]+>/g, "").trim())
        : imgM
          ? decodeHtmlEntities((inner.includes('src="') ? imgM[2] : imgM[1]).trim())
          : "";
      if (!rawTitle) continue;
      seen.add(itemUrl);
      results.push({
        url: itemUrl,
        title: rawTitle,
        poster: imgM ? (imgM[1].startsWith("http") ? imgM[1] : imgM[2]) : null,
        year: null,
        rating: null,
        type: "series",
      });
    }
  } catch (_) {}

  return results;
}

// Scrapes all seasons and episodes from a DiziBal series page
export async function getSeriesDetail(url) {
  const { buffer: buf, finalUrl } = await fetchBufferWithMeta(
    url,
    { Referer: `${currentBaseUrl}/` },
    0,
    12000,
  );
  updateBaseUrl(finalUrl);
  const initialHtml = buf.toString("utf-8");

  const parsed = new URL(finalUrl);
  const initialSeasonParam = parsed.searchParams.get("sezon");
  const initialSeasonNum = initialSeasonParam ? parseInt(initialSeasonParam, 10) : 1;
  parsed.search = "";
  parsed.hash = "";
  const cleanSeriesUrl = parsed.toString();

  const seasonSet = new Set();
  const seasonRe = /\?sezon=(\d+)/g;
  let sm;
  while ((sm = seasonRe.exec(initialHtml)) !== null) {
    const n = parseInt(sm[1], 10);
    if (Number.isFinite(n) && n > 0) seasonSet.add(n);
  }
  const seasonNums =
    seasonSet.size > 0
      ? Array.from(seasonSet).sort((a, b) => a - b)
      : [1];

  const seasonsResult = new Map();
  let cursor = 0;
  const workerCount = Math.min(5, seasonNums.length);

  const worker = async () => {
    while (cursor < seasonNums.length) {
      const sNum = seasonNums[cursor++];
      try {
        const html =
          sNum === initialSeasonNum
            ? initialHtml
            : (
                await fetchBuffer(
                  `${cleanSeriesUrl}?sezon=${sNum}`,
                  { Referer: cleanSeriesUrl },
                  0,
                  12000,
                )
              ).toString("utf-8");
        const eps = parseEpisodesFromSeasonHtml(html, sNum, cleanSeriesUrl);
        if (eps.length > 0) {
          seasonsResult.set(sNum, eps);
        }
      } catch (_) {}
    }
  };

  await Promise.all(Array.from({ length: workerCount }, worker));

  return Array.from(seasonsResult.keys())
    .sort((a, b) => a - b)
    .map((sNum) => ({
      season: sNum,
      episodes: seasonsResult.get(sNum),
    }));
}

// Extracts stream URLs, audio tracks, and subtitles from a DiziBal episode page
export async function extractSeriesVideo(url) {
  const { buffer: epBuf, finalUrl: resolvedEpUrl } = await fetchBufferWithMeta(
    url,
    { Referer: `${currentBaseUrl}/` },
    0,
    12000,
  );
  updateBaseUrl(resolvedEpUrl);
  const epHtml = epBuf.toString("utf-8");

  const tplM = epHtml.match(/<template[^>]*data-tbx-defer[^>]*>([\s\S]*?)<\/template>/i);
  const tpl = tplM ? tplM[1] : epHtml;

  const slugM = tpl.match(/data-pv="([^"]+)"/) || epHtml.match(/data-pv="([^"]+)"/);
  if (!slugM || !slugM[1]) {
    throw new Error("DiziBal oynatıcı anahtarı (data-pv) bulunamadı.");
  }

  const scriptSrcM =
    tpl.match(/<script[^>]+src="(https?:\/\/[^"]+\/(?:assets\/js\/core|e\/c)\.js[^"]*)"/i) ||
    epHtml.match(/<script[^>]+src="(https?:\/\/[^"]+\/(?:assets\/js\/core|e\/c)\.js[^"]*)"/i);
  const playerBase = scriptSrcM
    ? scriptSrcM[1].replace(/\/(?:e\/c|assets\/js\/core)\.js.*$/, "")
    : "https://pilavyerplay.top";

  const iframeUrl = `${playerBase}/assets/js/s.php?s=${encodeURIComponent(slugM[1])}`;
  const siteOrigin = new URL(resolvedEpUrl).origin;
  const pBuf = await fetchBuffer(
    iframeUrl,
    { Referer: `${siteOrigin}/`, Origin: siteOrigin },
    0,
    12000,
  );
  const pHtml = pBuf.toString("utf-8");

  const cfgM = pHtml.match(/window\.__PLAYER__\s*=\s*(\{[\s\S]*?\});/);
  if (!cfgM) {
    throw new Error("DiziBal oynatıcı yapılandırması (__PLAYER__) bulunamadı.");
  }

  const cfg = JSON.parse(cfgM[1]);
  if (!cfg.stream) {
    throw new Error("DiziBal yayın adresi bulunamadı.");
  }

  // Normalize subtitles and ensure unique lang suffixes so VTT files don't collide
  const subtitles = [];
  const usedLangCounts = new Map();
  if (Array.isArray(cfg.subs)) {
    for (const sub of cfg.subs) {
      if (!sub || !sub.src) continue;
      const baseLang = normalizeLangCode(sub.lang);
      const count = (usedLangCounts.get(baseLang) || 0) + 1;
      usedLangCounts.set(baseLang, count);
      const uniqueLang = count === 1 ? baseLang : `${baseLang}${count}`;
      subtitles.push({
        src: new URL(sub.src, iframeUrl).toString(),
        lang: uniqueLang,
        label: sub.label || baseLang.toUpperCase(),
        referer: iframeUrl,
      });
    }
  }

  const m3u8Buf = await fetchBuffer(
    cfg.stream,
    { Referer: iframeUrl, Origin: playerBase },
    0,
    12000,
  );
  const m3u8Content = m3u8Buf.toString("utf-8").trim();
  const cfgAudios = Array.isArray(cfg.audios) ? cfg.audios : [];

  if (m3u8Content.includes("#EXT-X-STREAM-INF")) {
    const lines = m3u8Content.split("\n");
    const videoVariants = [];
    const audioTracks = [];

    for (let i = 0; i < lines.length; i++) {
      const line = lines[i].trim();
      if (line.startsWith("#EXT-X-MEDIA:") && line.includes("TYPE=AUDIO")) {
        const attrs = parseHlsAttrLine(line.slice("#EXT-X-MEDIA:".length));
        if (attrs.URI) {
          audioTracks.push({
            uri: new URL(attrs.URI, cfg.stream).toString(),
            language: (attrs.LANGUAGE || "").toLowerCase(),
            name: attrs.NAME || "",
            isDefault: attrs.DEFAULT === "YES",
          });
        }
      } else if (line.startsWith("#EXT-X-STREAM-INF:")) {
        const attrs = parseHlsAttrLine(line.slice("#EXT-X-STREAM-INF:".length));
        const resM = (attrs.RESOLUTION || "").match(/(\d+)x(\d+)/i);
        const height = resM ? parseInt(resM[2], 10) : 0;
        const bw = attrs.BANDWIDTH ? parseInt(attrs.BANDWIDTH, 10) : 0;
        const resName =
          height > 0
            ? `${height}p`
            : bw > 0
              ? `${Math.round(bw / 1000)}kbps`
              : "HD";

        let nextUri = null;
        for (let j = i + 1; j < lines.length; j++) {
          const next = lines[j].trim();
          if (next && !next.startsWith("#")) {
            nextUri = new URL(next, cfg.stream).toString();
            break;
          }
        }
        if (nextUri) {
          videoVariants.push({
            resolution: resName,
            height,
            bw,
            m3u8Url: nextUri,
          });
        }
      }
    }

    videoVariants.sort((a, b) => b.height - a.height || b.bw - a.bw);

    if (videoVariants.length === 0) {
      videoVariants.push({
        resolution: "En Yüksek (Oto)",
        height: 0,
        bw: 0,
        m3u8Url: cfg.stream,
      });
    }

    const streams = [];
    if (audioTracks.length > 0) {
      for (let i = 0; i < audioTracks.length; i++) {
        const track = audioTracks[i];
        const idxMatch = track.uri.match(/stream_a(\d+)/i);
        const meta =
          (idxMatch && cfgAudios.find((a) => a.name === `a${idxMatch[1]}`)) ||
          cfgAudios.find((a) => normalizeLangCode(a.lang) === normalizeLangCode(track.language)) ||
          cfgAudios[i] ||
          { lang: track.language, label: track.name };

        const label = normalizeAudioLabel(meta, track.name || `Ses ${i + 1}`);
        streams.push({
          name: label,
          referer: iframeUrl,
          audioUrl: track.uri,
          qualities: videoVariants.map((v) => ({
            resolution: v.resolution,
            m3u8Url: v.m3u8Url,
            audioUrl: track.uri,
            referer: iframeUrl,
          })),
          subtitles,
        });
      }

      // Sort so Türkçe Dublaj always appears first
      streams.sort((a, b) => {
        const aTr = /t[üu]rk[çc]e\s*dublaj/i.test(a.name) ? 0 : 1;
        const bTr = /t[üu]rk[çc]e\s*dublaj/i.test(b.name) ? 0 : 1;
        return aTr - bTr;
      });
      return streams;
    }

    const label = normalizeAudioLabel(cfgAudios[0], "Orijinal");
    return [
      {
        name: label,
        referer: iframeUrl,
        audioUrl: null,
        qualities: videoVariants.map((v) => ({
          resolution: v.resolution,
          m3u8Url: v.m3u8Url,
          audioUrl: null,
          referer: iframeUrl,
        })),
        subtitles,
      },
    ];
  }

  // Direct media playlist (muxed video+audio, e.g., Blacklist S01E01 & S02E01)
  const label = normalizeAudioLabel(cfgAudios[0], "Orijinal");
  return [
    {
      name: label,
      referer: iframeUrl,
      audioUrl: null,
      qualities: [
        {
          resolution: "HD (Orijinal)",
          m3u8Url: cfg.stream,
          audioUrl: null,
          referer: iframeUrl,
        },
      ],
      subtitles,
    },
  ];
}
