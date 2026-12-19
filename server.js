import express from "express";
import fs from "fs";
import path from "path";
import crypto from "crypto";
import { fileURLToPath } from "url";

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);

// Import custom modules
import { appSettings, saveSettings } from "./server/utils/settings.js";
import { 
  fetchBuffer, 
  checkUrlReachable, 
  estimateSegmentsSize 
} from "./server/utils/fetcher.js";

let dialog = null;
if (process.versions.electron) {
  import("electron").then((m) => {
    dialog = m.dialog;
  }).catch((err) => {
    console.error("Electron import hatasi:", err);
  });
}

import { 
  detectTsOffset, 
  detectXorKey,
  applyDecryption
} from "./server/utils/decrypter.js";

import { 
  ensurePlayableCacheDir, 
  ensureThumbnailCacheDir 
} from "./server/services/ffmpeg.js";

import { 
  tasks, 
  playableConversionTasks, 
  thumbnailGenerationTasks, 
  taskQueue, 
  processTaskQueue, 
  scheduleTaskCleanup 
} from "./server/services/taskManager.js";

import { 
  searchSeries as searchDiziyouSeries, 
  getSeriesDetail as getDiziyouSeriesDetail, 
  extractSeriesVideo as extractDiziyouSeriesVideo 
} from "./server/scrapers/diziyou.js";

import {
  searchSeries as searchDizibalSeries,
  getSeriesDetail as getDizibalSeriesDetail,
  extractSeriesVideo as extractDizibalSeriesVideo
} from "./server/scrapers/dizibal.js";

import { 
  searchMovies, 
  extractMoviePlayer, 
  fetchPlayerIframeUrl, 
  extractStreamFromIframe,
  computeXSp
} from "./server/scrapers/fullhdfilmizle.js";

const app = express();
const PORT = process.env.PORT || 3000;

app.use(express.json({ limit: "25mb" }));
app.use(express.static(__dirname));

// Disable caching for all API responses
app.use("/api", (req, res, next) => {
  res.setHeader(
    "Cache-Control",
    "no-store, no-cache, must-revalidate, proxy-revalidate",
  );
  res.setHeader("Pragma", "no-cache");
  res.setHeader("Expires", "0");
  next();
});

// Client Logging Endpoint
app.post("/api/log", (req, res) => {
  const { type, message } = req.body;
  console.log(`[CLIENT ${type || 'ERROR'}]`, message);
  res.sendStatus(200);
});

// Electron Klasör Seçme Endpoint'i
app.get("/api/select-folder", async (req, res) => {
  if (!dialog) {
    return res.status(400).json({ success: false, error: "Electron ortamı tespit edilemedi veya dialog API yüklenemedi." });
  }
  
  try {
    const result = await dialog.showOpenDialog({
      properties: ["openDirectory"]
    });
    if (result.canceled || result.filePaths.length === 0) {
      return res.json({ success: false, canceled: true });
    }
    res.json({ success: true, path: result.filePaths[0] });
  } catch (err) {
    res.status(500).json({ success: false, error: err.message });
  }
});

// Ayarları Getir
app.get("/api/settings", (req, res) => {
  res.json({ success: true, settings: appSettings });
});

// Ayarları Kaydet
app.post("/api/settings", (req, res) => {
  const { downloadsDir, maxConcurrency, showNotifications, defaultPlaybackSpeed } = req.body;
  
  if (downloadsDir) {
    try {
      if (!fs.existsSync(downloadsDir)) {
        fs.mkdirSync(downloadsDir, { recursive: true });
      }
      appSettings.downloadsDir = downloadsDir;
    } catch (err) {
      return res.status(400).json({ success: false, error: "Klasör yolu geçersiz veya erişim yetkisi yok." });
    }
  }
  
  if (maxConcurrency !== undefined) {
    const parsed = parseInt(maxConcurrency, 10);
    appSettings.maxConcurrency = Number.isFinite(parsed)
      ? Math.max(1, Math.min(parsed, 32))
      : 16;
  }
  
  if (showNotifications !== undefined) {
    appSettings.showNotifications = !!showNotifications;
  }
  
  if (defaultPlaybackSpeed !== undefined) {
    appSettings.defaultPlaybackSpeed = parseFloat(defaultPlaybackSpeed) || 1;
  }
  
  saveSettings();
  res.json({ success: true, settings: appSettings });
});

// ─── SEARCH & AUTO-EXTRACT ENDPOINTS ─────────────────────────────────────────

// 1) Search: fullhdfilmizle (movie) or dizibal.org (series)
app.get("/api/search", async (req, res) => {
  const { q, type } = req.query;
  if (!q) return res.status(400).json({ error: "Arama terimi gerekli." });

  try {
    if (type === "series") {
      const films = await searchDizibalSeries(q);
      res.json({ success: true, films });
    } else {
      const films = await searchMovies(q);
      res.json({ success: true, films });
    }
  } catch (err) {
    res.status(500).json({ success: false, error: err.message });
  }
});

// 2) Extract player info from film page
app.get("/api/extract-player", async (req, res) => {
  const { url } = req.query;
  if (!url) return res.status(400).json({ error: "URL gerekli." });
  try {
    const data = await extractMoviePlayer(url);
    res.json({
      success: true,
      ...data
    });
  } catch (err) {
    res.status(500).json({ success: false, error: err.message });
  }
});

// 3) Extract stream URL: admin-ajax → iframe (SetPlay/FastPlay) → manifest
app.get("/api/extract-stream", async (req, res) => {
  const { postId, nonce, player, filmUrl, partKey, ajaxUrl } = req.query;
  if (!postId || !nonce)
    return res.status(400).json({ error: "postId ve nonce gerekli." });

  const requestedPlayer = player || "SetPlay";
  const allPlayers = [
    requestedPlayer,
    "SetPlay",
    "FastPlay",
    "Türkçe",
    "Türkçe Altyazılı",
    "HD",
    "TR",
    "EN",
    "Vidmoly",
    "Vudeo",
    "Doodstream",
  ];
  const uniquePlayers = [...new Set(allPlayers)];

  let filmOrigin = "https://www.fullhdfilmizle.fit/";
  if (filmUrl) {
    try {
      filmOrigin = `${new URL(filmUrl).origin}/`;
    } catch (_) {}
  }

  try {
    let extractedResult = null;
    let usedPlayer = null;

    for (const playerName of uniquePlayers) {
      try {
        const iframe = await fetchPlayerIframeUrl(
          postId,
          nonce,
          playerName,
          filmUrl,
          partKey || "",
          ajaxUrl || "",
        );
        if (!iframe) continue;

        const streamInfo = await extractStreamFromIframe(iframe, filmOrigin);
        if (streamInfo && streamInfo.manifestUrl) {
          extractedResult = streamInfo;
          usedPlayer = playerName;
          break;
        }
      } catch (_) {
        continue;
      }
    }

    if (!extractedResult || !extractedResult.manifestUrl) {
      return res.status(422).json({
        success: false,
        error:
          "Hiçbir oynatıcıdan Manifest URL alınamadı. Site yapısı değişmiş olabilir.",
      });
    }

    res.json({
      success: true,
      manifestUrl: extractedResult.manifestUrl,
      iframeUrl: extractedResult.iframeUrl,
      streamReferer: extractedResult.streamReferer,
      usedPlayer,
      sp: extractedResult.sp || null,
      spT: extractedResult.spT || null,
      subtitles: extractedResult.subtitles || [],
      candidateUrls:
        extractedResult.candidateUrls && extractedResult.candidateUrls.length > 0
          ? extractedResult.candidateUrls
          : [extractedResult.manifestUrl],
    });
  } catch (err) {
    res.status(500).json({ success: false, error: err.message });
  }
});

function parseHlsAttrLine(line) {
  const attrs = {};
  const re = /([A-Z0-9-]+)=("([^"]*)"|[^,]*)/g;
  let m;
  while ((m = re.exec(line)) !== null) {
    attrs[m[1]] = m[3] !== undefined ? m[3] : m[2];
  }
  return attrs;
}

function buildRefererHeaders(referer, sp = null, spT = null) {
  const headers = {};
  if (referer) {
    headers.Referer = referer;
    try {
      headers.Origin = new URL(referer).origin;
    } catch (_) {}
  }
  if (sp && spT) {
    headers["X-Sp"] = computeXSp(sp, spT);
  }
  return headers;
}

// Helper: parse media/segment playlist (supports AES-128, fake PNG strip, XOR, raw TS)
async function analyzePlaylistData(contentStr, playlistUrl, makeManifestHeaders, segmentHeaders) {
  const lines = contentStr.split("\n");
  const segments = [];
  const baseUrl = new URL(playlistUrl);
  let mediaSequence = 0;
  let keyInfo = null;

  for (let line of lines) {
    line = line.trim();
    if (!line) continue;
    if (line.startsWith("#EXT-X-MEDIA-SEQUENCE:")) {
      const seqVal = parseInt(line.split(":")[1], 10);
      if (Number.isFinite(seqVal)) mediaSequence = seqVal;
    } else if (line.startsWith("#EXT-X-KEY:") && !keyInfo) {
      const attrs = parseHlsAttrLine(line.slice("#EXT-X-KEY:".length));
      if (attrs.METHOD && attrs.METHOD.toUpperCase() === "AES-128" && attrs.URI) {
        keyInfo = {
          uri: new URL(attrs.URI, baseUrl).toString(),
          iv: attrs.IV ? attrs.IV.replace(/^0x/i, "") : "",
        };
      }
    } else if (!line.startsWith("#")) {
      const resolvedUrl = new URL(line, baseUrl).toString();
      segments.push(resolvedUrl);
    }
  }

  if (segments.length === 0) {
    return {
      success: true,
      isPlaylist: true,
      totalSegments: 0,
      segments: [],
      mediaSequence,
      error: "M3U8 çalma listesinde segment bulunamadı.",
    };
  }

  const firstSegUrl = segments[0];
  const segBuffer = await fetchBuffer(firstSegUrl, segmentHeaders);
  const firstBytesHex = segBuffer
    .slice(0, 16)
    .toString("hex")
    .match(/../g)
    .join(" ");

  let suggestion = {
    method: "none",
    confidence: "low",
    details: "Bilinmeyen format",
    mediaSequence,
  };

  if (keyInfo) {
    try {
      const keyBuf = await fetchBuffer(keyInfo.uri, makeManifestHeaders());
      const keyHex = keyBuf.toString("hex");
      const testDec = applyDecryption(segBuffer, "aes-128", {
        key: keyHex,
        iv: keyInfo.iv,
        mediaSequence,
        segmentIndex: 0,
      });
      const decOffset = detectTsOffset(testDec);
      suggestion = {
        method: "aes-128",
        key: keyHex,
        iv: keyInfo.iv,
        mediaSequence,
        confidence: decOffset >= 0 ? "high" : "medium",
        details:
          decOffset >= 0
            ? "AES-128 HLS şifrelemesi tespit edildi ve anahtar doğrulandı."
            : "AES-128 HLS şifrelemesi tespit edildi.",
      };
    } catch (keyErr) {
      throw new Error(`AES-128 anahtarı alınamadı: ${keyErr.message}`);
    }
  } else {
    const cleanTsOffset = detectTsOffset(segBuffer);
    if (cleanTsOffset === 0) {
      suggestion = {
        method: "none",
        confidence: "high",
        details: "Doğrudan geçerli TS formatı.",
        mediaSequence,
      };
    } else if (cleanTsOffset > 0) {
      suggestion = {
        method: "strip",
        stripBytes: cleanTsOffset,
        confidence: "high",
        details: `İlk ${cleanTsOffset} byte sahte PNG/meta verisi içeriyor, sonrasında TS formatı başlıyor.`,
        mediaSequence,
      };
    } else {
      const xorKey = detectXorKey(segBuffer);
      if (xorKey !== -1) {
        suggestion = {
          method: "xor",
          key: `0x${xorKey.toString(16).padStart(2, "0")}`,
          confidence: "high",
          details: `Tek byte XOR şifreleme tespit edildi. Anahtar: 0x${xorKey.toString(16).toUpperCase()}`,
          mediaSequence,
        };
      }
    }
  }

  const estimatedSize = await estimateSegmentsSize(
    segments,
    segmentHeaders,
    segBuffer.length,
  );

  return {
    success: true,
    isPlaylist: true,
    totalSegments: segments.length,
    segments,
    mediaSequence,
    size: segBuffer.length,
    estimatedSize,
    firstBytesHex,
    rawBytesBase64: segBuffer.slice(0, 512).toString("base64"),
    suggestion,
  };
}

// Unified Analyze Endpoint: Auto detects master/media playlist, AES-128, separate audio tracks, or direct segment
app.get("/api/analyze", async (req, res) => {
  const { url, referer, quality, audioUrl, audioLang, sp, spT } = req.query;
  if (!url) {
    return res.status(400).json({ error: "URL parametresi gerekli." });
  }

  const spVal = sp ? String(sp) : null;
  const spTVal = spT ? Number(spT) : null;
  const makeManifestHeaders = () => buildRefererHeaders(referer, spVal, spTVal);
  const segmentHeaders = buildRefererHeaders(referer, null, null);

  try {
    const buffer = await fetchBuffer(url, makeManifestHeaders());
    const contentStr = buffer.toString("utf-8").trim();

    if (contentStr.startsWith("#EXTM3U")) {
      const isMasterPlaylist = contentStr.includes("#EXT-X-STREAM-INF");

      if (isMasterPlaylist) {
        const lines = contentStr.split("\n");
        const baseUrl = new URL(url);
        let bestPlaylistUrl = null;
        let maxResolution = 0;
        let matchedQualityUrl = null;
        let selectedAudioGroupId = null;
        let bestAudioGroupId = null;
        const audioTracks = [];

        for (let i = 0; i < lines.length; i++) {
          const line = lines[i].trim();
          if (line.startsWith("#EXT-X-MEDIA:") && line.includes("TYPE=AUDIO")) {
            const attrs = parseHlsAttrLine(line.slice("#EXT-X-MEDIA:".length));
            if (attrs.URI) {
              audioTracks.push({
                groupId: attrs["GROUP-ID"] || "",
                name: attrs.NAME || "",
                language: (attrs.LANGUAGE || "").toLowerCase(),
                isDefault: attrs.DEFAULT === "YES",
                uri: new URL(attrs.URI, baseUrl).toString(),
              });
            }
          } else if (line.startsWith("#EXT-X-STREAM-INF:")) {
            const attrs = parseHlsAttrLine(line.slice("#EXT-X-STREAM-INF:".length));
            const resMatch = (attrs.RESOLUTION || "").match(/(\d+)x(\d+)/i);
            const width = resMatch ? parseInt(resMatch[1], 10) : 0;
            const height = resMatch ? parseInt(resMatch[2], 10) : 0;
            const bw = attrs.BANDWIDTH ? parseInt(attrs.BANDWIDTH, 10) : 0;

            let nextLineUrl = null;
            for (let j = i + 1; j < lines.length; j++) {
              const nextLine = lines[j].trim();
              if (nextLine && !nextLine.startsWith("#")) {
                nextLineUrl = nextLine;
                break;
              }
            }

            if (nextLineUrl) {
              const score = width > 0 ? width : bw;
              const currentUrl = new URL(nextLineUrl, baseUrl).toString();

              if (quality && height > 0 && `${height}p` === quality) {
                matchedQualityUrl = currentUrl;
                selectedAudioGroupId = attrs.AUDIO || null;
              }

              if (score > maxResolution || !bestPlaylistUrl) {
                maxResolution = score;
                bestPlaylistUrl = currentUrl;
                bestAudioGroupId = attrs.AUDIO || null;
              }
            }
          }
        }

        const finalPlaylistUrl = matchedQualityUrl || bestPlaylistUrl;
        const activeGroupId = matchedQualityUrl ? selectedAudioGroupId : bestAudioGroupId;

        let chosenAudioUrl = audioUrl || null;
        if (!chosenAudioUrl && audioTracks.length > 0) {
          const groupTracks = activeGroupId
            ? audioTracks.filter((t) => !t.groupId || t.groupId === activeGroupId)
            : audioTracks;
          const pool = groupTracks.length > 0 ? groupTracks : audioTracks;

          let picked = null;
          if (audioLang) {
            const target = String(audioLang).toLowerCase();
            picked = pool.find(
              (t) => t.language === target || t.language.startsWith(target.slice(0, 2)),
            );
          }
          if (!picked) {
            picked =
              pool.find((t) => t.isDefault) ||
              pool.find((t) => t.language === "tur" || t.language === "tr") ||
              pool[0];
          }
          chosenAudioUrl = picked ? picked.uri : null;
        }

        if (finalPlaylistUrl) {
          console.log(
            `Master playlist algılandı. Video: ${finalPlaylistUrl}${chosenAudioUrl ? ` | Ses: ${chosenAudioUrl}` : ""}`,
          );
          const subBuffer = await fetchBuffer(finalPlaylistUrl, makeManifestHeaders());
          const subContentStr = subBuffer.toString("utf-8").trim();
          const videoData = await analyzePlaylistData(
            subContentStr,
            finalPlaylistUrl,
            makeManifestHeaders,
            segmentHeaders,
          );

          if (chosenAudioUrl && videoData.segments && videoData.segments.length > 0) {
            const audBuffer = await fetchBuffer(chosenAudioUrl, makeManifestHeaders());
            const audContentStr = audBuffer.toString("utf-8").trim();
            const audioData = await analyzePlaylistData(
              audContentStr,
              chosenAudioUrl,
              makeManifestHeaders,
              segmentHeaders,
            );
            videoData.audioSegments = audioData.segments || [];
            videoData.audioSuggestion = audioData.suggestion || null;
            videoData.audioMediaSequence = audioData.mediaSequence || 0;
            videoData.audioTracks = audioTracks.map((t) => ({
              name: t.name,
              language: t.language,
              isDefault: t.isDefault,
              uri: t.uri,
            }));
            if (videoData.estimatedSize && audioData.estimatedSize && audioData.estimatedSize.bytes) {
              videoData.estimatedSize.bytes += audioData.estimatedSize.bytes;
            }
          }

          return res.json(videoData);
        }
      }

      // Direct media playlist (may also have explicit separate audioUrl passed from seriesModal)
      const videoData = await analyzePlaylistData(
        contentStr,
        url,
        makeManifestHeaders,
        segmentHeaders,
      );

      if (audioUrl && videoData.segments && videoData.segments.length > 0) {
        const audBuffer = await fetchBuffer(audioUrl, makeManifestHeaders());
        const audContentStr = audBuffer.toString("utf-8").trim();
        const audioData = await analyzePlaylistData(
          audContentStr,
          audioUrl,
          makeManifestHeaders,
          segmentHeaders,
        );
        videoData.audioSegments = audioData.segments || [];
        videoData.audioSuggestion = audioData.suggestion || null;
        videoData.audioMediaSequence = audioData.mediaSequence || 0;
        if (videoData.estimatedSize && audioData.estimatedSize && audioData.estimatedSize.bytes) {
          videoData.estimatedSize.bytes += audioData.estimatedSize.bytes;
        }
      }

      return res.json(videoData);
    } else {
      // It's a direct segment!
      const firstBytesHex = buffer
        .slice(0, 16)
        .toString("hex")
        .match(/../g)
        .join(" ");

      let suggestion = {
        method: "none",
        confidence: "low",
        details: "Bilinmeyen format",
      };
      const cleanTsOffset = detectTsOffset(buffer);
      if (cleanTsOffset === 0) {
        suggestion = {
          method: "none",
          confidence: "high",
          details: "Doğrudan geçerli TS formatı.",
        };
      } else if (cleanTsOffset > 0) {
        suggestion = {
          method: "strip",
          stripBytes: cleanTsOffset,
          confidence: "high",
          details: `İlk ${cleanTsOffset} byte sahte PNG/meta verisi içeriyor, sonrasında TS formatı başlıyor.`,
        };
      } else {
        const xorKey = detectXorKey(buffer);
        if (xorKey !== -1) {
          suggestion = {
            method: "xor",
            key: `0x${xorKey.toString(16).padStart(2, "0")}`,
            confidence: "high",
            details: `Tek byte XOR şifreleme tespit edildi. Anahtar: 0x${xorKey.toString(16).toUpperCase()}`,
          };
        }
      }

      res.json({
        success: true,
        isPlaylist: false,
        totalSegments: 1,
        segments: [url],
        size: buffer.length,
        estimatedSize: {
          bytes: buffer.length,
          exact: true,
          measuredSegments: 1,
        },
        firstBytesHex,
        rawBytesBase64: buffer.slice(0, 512).toString("base64"),
        suggestion,
      });
    }
  } catch (error) {
    res.status(500).json({ success: false, error: error.message });
  }
});

// Download coordinator endpoint
app.post("/api/download", (req, res) => {
  const {
    urls,
    method,
    key,
    iv,
    stripBytes,
    mediaSequence,
    audioUrls,
    audioMethod,
    audioKey,
    audioIv,
    audioStripBytes,
    audioMediaSequence,
    concurrency,
    outputName,
    referer,
    candidateHosts,
    subtitles,
  } = req.body;
  if (!urls || !Array.isArray(urls) || urls.length === 0) {
    return res.status(400).json({ error: "İndirilecek URL listesi geçersiz." });
  }

  const safeAudioUrls = Array.isArray(audioUrls) ? audioUrls : [];
  const taskId = crypto.randomUUID();
  const taskOutputName = outputName || `video_${Date.now()}.mp4`;

  const downloadsDir = appSettings.downloadsDir;
  if (!fs.existsSync(downloadsDir)) {
    fs.mkdirSync(downloadsDir, { recursive: true });
  }

  const finalOutputPath = path.join(downloadsDir, taskOutputName);

  const taskState = {
    id: taskId,
    total: urls.length + safeAudioUrls.length,
    completed: 0,
    failed: 0,
    status: "waiting",
    logs: [`Görev kuyruğa eklendi. Sırasını bekliyor...`],
    outputPath: finalOutputPath,
    outputName: taskOutputName,
    subtitles: subtitles || [],
  };

  tasks.set(taskId, taskState);
  res.json({ success: true, taskId });

  // Queue the task
  taskQueue.push({
    taskId,
    urls,
    outputPath: finalOutputPath,
    options: {
      method,
      key,
      iv,
      stripBytes,
      mediaSequence: mediaSequence || 0,
      audioUrls: safeAudioUrls,
      audioDecryption: {
        method: audioMethod || "none",
        key: audioKey || "",
        iv: audioIv || "",
        stripBytes: audioStripBytes || 0,
        mediaSequence: audioMediaSequence || 0,
      },
      concurrency: concurrency || appSettings.maxConcurrency || 16,
      referer,
      candidateHosts,
      subtitles,
    }
  });

  processTaskQueue();
});

// ─── SERIES DETAILS & VIDEO EXTRACTION ENDPOINTS (DiziBal primary, DiziYou fallback) ──

app.get("/api/series-detail", async (req, res) => {
  const { url } = req.query;
  if (!url) return res.status(400).json({ error: "Dizi URL'si gerekli." });
  try {
    const seasons = String(url).includes("diziyou.")
      ? await getDiziyouSeriesDetail(url)
      : await getDizibalSeriesDetail(url);
    res.json({ success: true, seasons });
  } catch (err) {
    res.status(500).json({ success: false, error: err.message });
  }
});

app.get("/api/extract-series-video", async (req, res) => {
  const { url } = req.query;
  if (!url) return res.status(400).json({ error: "Bölüm URL'si gerekli." });

  try {
    const streams = String(url).includes("diziyou.")
      ? await extractDiziyouSeriesVideo(url)
      : await extractDizibalSeriesVideo(url);
    res.json({ success: true, streams });
  } catch (err) {
    res.status(500).json({ success: false, error: err.message });
  }
});

// Progress endpoint (Polling style)
app.get("/api/task-status/:taskId", (req, res) => {
  const { taskId } = req.params;
  const task = tasks.get(taskId);
  if (!task) {
    return res.status(404).json({ error: "Görev bulunamadı." });
  }
  res.json(task);
});

// Cancel task
app.post("/api/task-cancel/:taskId", (req, res) => {
  const { taskId } = req.params;
  const task = tasks.get(taskId);
  if (!task) {
    return res.status(404).json({ error: "Görev bulunamadı." });
  }
  task.status = "cancelled";
  scheduleTaskCleanup(taskId);
  res.json({ success: true });
});

function resolveDownloadFilePath(fileParam) {
  const downloadsDir = appSettings.downloadsDir;
  const decoded = decodeURIComponent(String(fileParam || ""));
  const fileName = path.basename(decoded);
  const filePath = path.join(downloadsDir, fileName);
  const relative = path.relative(downloadsDir, filePath);
  const isSafe = relative && !relative.startsWith("..") && !path.isAbsolute(relative);
  if (!isSafe) return null;
  return { downloadsDir, fileName, filePath };
}

function subtitleLangLabel(lang) {
  const normalized = String(lang || "").toLowerCase();
  if (normalized === "tr") return "Turkce";
  if (normalized === "en") return "English";
  if (normalized === "de") return "Deutsch";
  if (normalized === "es") return "Espanol";
  if (normalized === "fr") return "Francais";
  return normalized ? normalized.toUpperCase() : "Bilinmeyen";
}

app.get("/api/video-subtitles", (req, res) => {
  const resolved = resolveDownloadFilePath(req.query.file);
  if (!resolved) {
    return res.status(400).json({ success: false, error: "Gecersiz dosya." });
  }

  const { downloadsDir, fileName, filePath } = resolved;
  if (!fs.existsSync(filePath) || !fs.statSync(filePath).isFile()) {
    return res.status(404).json({ success: false, error: "Video dosyasi bulunamadi." });
  }

  const baseName = path.basename(fileName, path.extname(fileName));
  const prefix = `${baseName}.`;

  let subtitles = [];
  try {
    subtitles = fs
      .readdirSync(downloadsDir)
      .filter((name) => name.startsWith(prefix) && name.toLowerCase().endsWith(".vtt"))
      .map((name, index) => {
        const langPart = name.slice(prefix.length, -4).trim().toLowerCase();
        const safeLang = langPart || `sub${index + 1}`;
        return {
          lang: safeLang,
          label: subtitleLangLabel(safeLang),
          file: name,
          src: `/downloads/${encodeURIComponent(name)}`,
        };
      })
      .sort((a, b) => a.label.localeCompare(b.label, "tr"));
  } catch (err) {
    return res.status(500).json({ success: false, error: err.message });
  }

  res.json({ success: true, subtitles });
});

app.get("/api/video-thumbnail", async (req, res) => {
  const resolved = resolveDownloadFilePath(req.query.file);
  if (!resolved) {
    return res.status(400).json({ success: false, error: "Gecersiz dosya." });
  }

  const { fileName, filePath } = resolved;
  if (!fs.existsSync(filePath) || !fs.statSync(filePath).isFile()) {
    return res.status(404).json({ success: false, error: "Video dosyasi bulunamadi." });
  }

  const ext = path.extname(fileName).toLowerCase();
  if (ext !== ".ts" && ext !== ".mp4") {
    return res.status(400).json({ success: false, error: "Desteklenmeyen video uzantisi." });
  }

  const sourceStat = fs.statSync(filePath);
  const cacheDir = ensureThumbnailCacheDir();
  const thumbFileName = `${path.basename(fileName, ext)}.jpg`;
  const thumbPath = path.join(cacheDir, thumbFileName);

  const existingAndFresh =
    fs.existsSync(thumbPath) &&
    fs.statSync(thumbPath).isFile() &&
    fs.statSync(thumbPath).mtimeMs >= sourceStat.mtimeMs;

  if (!existingAndFresh) {
    const running = thumbnailGenerationTasks.get(filePath);
    if (running) {
      try {
        await running;
      } catch (err) {
        return res.status(500).json({ success: false, error: err.message });
      }
    } else {
      const { generateVideoThumbnail } = await import("./server/services/ffmpeg.js");
      const thumbnailPromise = generateVideoThumbnail(filePath, thumbPath)
        .finally(() => {
          thumbnailGenerationTasks.delete(filePath);
        });
      thumbnailGenerationTasks.set(filePath, thumbnailPromise);
      try {
        await thumbnailPromise;
      } catch (err) {
        return res.status(500).json({ success: false, error: err.message });
      }
    }
  }

  if (!fs.existsSync(thumbPath)) {
    return res.status(500).json({ success: false, error: "Kucuk gorsel olusturulamadi." });
  }

  res.type("image/jpeg");
  res.sendFile(thumbPath);
});

app.get("/api/prepare-video", async (req, res) => {
  const resolved = resolveDownloadFilePath(req.query.file);
  if (!resolved) {
    return res.status(400).json({ success: false, error: "Gecersiz dosya." });
  }

  const { fileName, filePath } = resolved;
  if (!fs.existsSync(filePath) || !fs.statSync(filePath).isFile()) {
    return res.status(404).json({ success: false, error: "Video dosyasi bulunamadi." });
  }

  const ext = path.extname(fileName).toLowerCase();
  if (ext === ".mp4") {
    return res.json({
      success: true,
      url: `/downloads/${encodeURIComponent(fileName)}`,
      prepared: false,
      type: "mp4",
    });
  }

  if (ext !== ".ts") {
    return res.status(400).json({ success: false, error: "Desteklenmeyen video uzantisi." });
  }

  const sourceStat = fs.statSync(filePath);
  const cacheDir = ensurePlayableCacheDir();
  const baseName = path.basename(fileName, ".ts");
  const playableFileName = `${baseName}.playable.mp4`;
  const playablePath = path.join(cacheDir, playableFileName);

  const existingAndFresh =
    fs.existsSync(playablePath) &&
    fs.statSync(playablePath).isFile() &&
    fs.statSync(playablePath).mtimeMs >= sourceStat.mtimeMs;

  if (!existingAndFresh) {
    const running = playableConversionTasks.get(filePath);
    if (running) {
      try {
        await running;
      } catch (err) {
        return res.status(500).json({ success: false, error: err.message });
      }
    } else {
      const { convertTsToPlayableMp4 } = await import("./server/services/ffmpeg.js");
      const conversionPromise = convertTsToPlayableMp4(filePath, playablePath)
        .finally(() => {
          playableConversionTasks.delete(filePath);
        });
      playableConversionTasks.set(filePath, conversionPromise);
      try {
        await conversionPromise;
      } catch (err) {
        return res.status(500).json({ success: false, error: err.message });
      }
    }
  }

  if (!fs.existsSync(playablePath)) {
    return res.status(500).json({ success: false, error: "Oynatilabilir video olusturulamadi." });
  }

  res.json({
    success: true,
    url: `/playable-cache/${encodeURIComponent(playableFileName)}`,
    prepared: true,
    type: "mp4",
  });
});

// List downloaded files (.mp4 and .ts)
  app.get("/api/downloads-list", (req, res) => {
    const downloadsDir = appSettings.downloadsDir;
    if (!fs.existsSync(downloadsDir)) {
    return res.json({ success: true, files: [] });
  }

  try {
    const files = fs.readdirSync(downloadsDir);
    const videoFiles = [];

    for (const file of files) {
      const ext = path.extname(file).toLowerCase();
      if (ext === ".mp4" || ext === ".ts") {
        const filePath = path.join(downloadsDir, file);
        const stats = fs.statSync(filePath);
        if (stats.isFile()) {
          videoFiles.push({
            name: file,
            size: stats.size,
            createdAt: stats.birthtime,
            path: `/downloads/${file}`
          });
        }
      }
    }

    videoFiles.sort((a, b) => b.createdAt - a.createdAt);
    res.json({ success: true, files: videoFiles });
  } catch (err) {
    res.status(500).json({ success: false, error: err.message });
  }
});

// Stream TS files on-the-fly converting to MP4 format dynamically using FFmpeg
app.get("/api/stream-ts", async (req, res) => {
  const resolved = resolveDownloadFilePath(req.query.file);
  if (!resolved) {
    return res.status(400).send("Dosya belirtilmedi veya geçersiz yol.");
  }

  const { filePath } = resolved;
  if (!fs.existsSync(filePath)) {
    return res.status(404).send("Dosya bulunamadı.");
  }

  res.writeHead(200, {
    "Content-Type": "video/mp4",
    "Accept-Ranges": "bytes",
    "Transfer-Encoding": "chunked"
  });

  const { spawn } = await import("child_process");
  const ffmpeg = spawn("ffmpeg", [
    "-hide_banner",
    "-loglevel", "error",
    "-fflags", "+genpts",
    "-i", filePath,
    "-c", "copy",
    "-f", "mp4",
    "-movflags", "frag_keyframe+empty_moov+default_base_moof",
    "pipe:1"
  ]);

  ffmpeg.stdout.pipe(res);

  res.on("close", () => {
    if (!ffmpeg.killed) {
      ffmpeg.kill("SIGKILL");
    }
  });

  ffmpeg.on("close", (code) => {
    if (code !== 0 && code !== null) {
      console.error(`[FFmpeg Stream] Process exited with code ${code}`);
    }
    if (!res.writableEnded) {
      res.end();
    }
  });

  ffmpeg.on("error", (err) => {
    console.error("[FFmpeg Stream] Error spawning FFmpeg:", err);
    if (!res.headersSent) {
      res.status(500).send(`FFmpeg stream hatası: ${err.message}. Lütfen FFmpeg yüklü olduğundan emin olun.`);
    }
  });
});

// Format bytes utility
function formatBytes(bytes, decimals = 1) {
  if (!+bytes || bytes <= 0) return "0 B";
  const k = 1024;
  const dm = decimals < 0 ? 0 : decimals;
  const sizes = ["B", "KB", "MB", "GB", "TB"];
  const i = Math.floor(Math.log(bytes) / Math.log(k));
  return `${parseFloat((bytes / Math.pow(k, i)).toFixed(dm))} ${sizes[i]}`;
}

// 1. Delete single file and its subtitles/cache
app.post("/api/delete-file", (req, res) => {
  try {
    const { file } = req.body;
    if (!file) {
      return res.status(400).json({ success: false, error: "Dosya adı belirtilmedi." });
    }

    const resolved = resolveDownloadFilePath(file);
    if (!resolved) {
      return res.status(400).json({ success: false, error: "Geçersiz dosya adı veya konumu." });
    }

    const { filePath } = resolved;
    let deleted = false;

    if (fs.existsSync(filePath)) {
      fs.unlinkSync(filePath);
      deleted = true;
    }

    // Altyazı dosyasını da temizle
    const ext = path.extname(filePath);
    const baseWithoutExt = filePath.slice(0, -ext.length);
    const subVtt = `${baseWithoutExt}.vtt`;
    const subSrt = `${baseWithoutExt}.srt`;
    if (fs.existsSync(subVtt)) fs.unlinkSync(subVtt);
    if (fs.existsSync(subSrt)) fs.unlinkSync(subSrt);

    res.json({ success: true, message: "Dosya başarıyla silindi.", deleted });
  } catch (err) {
    res.status(500).json({ success: false, error: err.message });
  }
});

// 2. Delete entire series episodes
app.post("/api/delete-series", (req, res) => {
  try {
    const { files } = req.body;
    if (!Array.isArray(files) || files.length === 0) {
      return res.status(400).json({ success: false, error: "Silinecek dosya listesi belirtilmedi." });
    }

    let deletedCount = 0;
    for (const file of files) {
      const resolved = resolveDownloadFilePath(file);
      if (resolved && fs.existsSync(resolved.filePath)) {
        try {
          fs.unlinkSync(resolved.filePath);
          deletedCount++;
          const ext = path.extname(resolved.filePath);
          const baseWithoutExt = resolved.filePath.slice(0, -ext.length);
          const subVtt = `${baseWithoutExt}.vtt`;
          const subSrt = `${baseWithoutExt}.srt`;
          if (fs.existsSync(subVtt)) fs.unlinkSync(subVtt);
          if (fs.existsSync(subSrt)) fs.unlinkSync(subSrt);
        } catch (_) {}
      }
    }

    res.json({ success: true, deletedCount, message: `${deletedCount} dosya silindi.` });
  } catch (err) {
    res.status(500).json({ success: false, error: err.message });
  }
});

// 3. Open file location in Windows Explorer / OS file manager
app.post("/api/open-folder", async (req, res) => {
  try {
    const { file } = req.body;
    const downloadsDir = path.resolve(appSettings.downloadsDir || "./downloads");
    const { exec } = await import("child_process");

    if (file) {
      const resolved = resolveDownloadFilePath(file);
      if (resolved && fs.existsSync(resolved.filePath)) {
        const fullPath = resolved.filePath.replace(/\//g, "\\");
        exec(`explorer.exe /select,"${fullPath}"`);
        return res.json({ success: true, message: "Dosya konumu açıldı." });
      }
    }

    // Dosya yoksa veya genel açma ise klasörü aç
    const dirPath = downloadsDir.replace(/\//g, "\\");
    exec(`explorer.exe "${dirPath}"`);
    res.json({ success: true, message: "Klasör açıldı." });
  } catch (err) {
    res.status(500).json({ success: false, error: err.message });
  }
});

// 4. Storage & disk info
app.get("/api/storage-info", (req, res) => {
  try {
    const downloadsDir = path.resolve(appSettings.downloadsDir || "./downloads");
    if (!fs.existsSync(downloadsDir)) {
      fs.mkdirSync(downloadsDir, { recursive: true });
    }

    // Calculate library size
    let libraryBytes = 0;
    const files = fs.readdirSync(downloadsDir);
    for (const f of files) {
      try {
        const stat = fs.statSync(path.join(downloadsDir, f));
        if (stat.isFile()) {
          libraryBytes += stat.size;
        }
      } catch (_) {}
    }

    // Calculate disk free space
    let freeBytes = 0;
    let totalDiskBytes = 0;
    if (typeof fs.statfsSync === "function") {
      try {
        const statfs = fs.statfsSync(downloadsDir);
        freeBytes = statfs.bavail * statfs.bsize;
        totalDiskBytes = statfs.blocks * statfs.bsize;
      } catch (_) {}
    }

    res.json({
      success: true,
      downloadsDir,
      libraryBytes,
      libraryFormatted: formatBytes(libraryBytes),
      freeBytes,
      freeFormatted: formatBytes(freeBytes),
      totalDiskBytes,
      totalDiskFormatted: formatBytes(totalDiskBytes)
    });
  } catch (err) {
    res.status(500).json({ success: false, error: err.message });
  }
});

app.use("/downloads", (req, res, next) => {
  express.static(appSettings.downloadsDir)(req, res, next);
});
app.use("/playable-cache", (req, res, next) => {
  express.static(path.join(appSettings.downloadsDir, ".playable-cache"))(req, res, next);
});

export { app };
export function startServer(port = 3000) {
  return new Promise((resolve, reject) => {
    const server = app
      .listen(port, () => {
        console.log(`Server running at http://localhost:${port}`);
        resolve(server);
      })
      .on("error", (err) => {
        reject(err);
      });
  });
}

const isDirectRun =
  process.argv[1] &&
  fileURLToPath(import.meta.url) === path.resolve(process.argv[1]);
if (isDirectRun) {
  startServer(PORT).catch((err) => {
    console.error("Server start error:", err);
  });
}
