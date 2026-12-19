import fs from "fs";
import path from "path";
import crypto from "crypto";
import { fetchBuffer } from "../utils/fetcher.js";
import { applyDecryption } from "../utils/decrypter.js";
import {
  convertToMp4,
  muxVideoAndAudioToMp4,
  convertSegmentsToMp4,
  muxVideoSegmentsAndAudioToMp4,
} from "./ffmpeg.js";

// Global tasks maps
export const tasks = new Map();
export const playableConversionTasks = new Map();
export const thumbnailGenerationTasks = new Map();

// Global task queue for download tasks (Max 2 concurrent)
export const taskQueue = [];
export let activeRunningTasks = 0;
export const MAX_CONCURRENT_TASKS = 2;

export function processTaskQueue() {
  if (taskQueue.length === 0) return;
  if (activeRunningTasks >= MAX_CONCURRENT_TASKS) return;

  const nextTask = taskQueue.shift();
  const state = tasks.get(nextTask.taskId);
  if (state && state.status === "cancelled") {
    console.log(`[Task Queue] Kuyruktaki görev iptal edilmiş, atlanıyor: ${nextTask.taskId}`);
    processTaskQueue();
    return;
  }

  activeRunningTasks++;

  console.log(`[Task Queue] Görev başlatılıyor: ${nextTask.taskId}. Kalan kuyruk: ${taskQueue.length}`);
  
  if (state) {
    state.status = "running";
  }

  runTask(nextTask.taskId, nextTask.urls, nextTask.outputPath, nextTask.options)
    .catch((err) => {
      console.error(`[Task Queue] Görev hatayla sonuçlandı: ${nextTask.taskId}`, err.message);
    })
    .finally(() => {
      activeRunningTasks--;
      processTaskQueue();
    });
}

export function scheduleTaskCleanup(taskId, delayMs = 10 * 60 * 1000) {
  setTimeout(() => {
    tasks.delete(taskId);
  }, delayMs).unref?.();
}

export function cleanupTaskFiles(tempDir, tsOutputPaths, outputPath, options) {
  try {
    if (tempDir && fs.existsSync(tempDir)) {
      fs.rmSync(tempDir, { recursive: true, force: true });
    }
  } catch (_) {}
  const pathsToRemove = Array.isArray(tsOutputPaths) ? tsOutputPaths : [tsOutputPaths];
  for (const p of pathsToRemove) {
    try {
      if (p && fs.existsSync(p)) {
        fs.unlinkSync(p);
      }
    } catch (_) {}
  }
  if (options && options.subtitles && Array.isArray(options.subtitles)) {
    const baseName = path.basename(outputPath, path.extname(outputPath));
    for (const sub of options.subtitles) {
      try {
        const subFileName = `${baseName}.${sub.lang || "tr"}.vtt`;
        const subPath = path.join(path.dirname(outputPath), subFileName);
        if (fs.existsSync(subPath)) {
          fs.unlinkSync(subPath);
        }
      } catch (_) {}
    }
  }
}

export function stableTempDirForOutput(outputPath) {
  const base = path
    .basename(outputPath)
    .replace(/[^a-zA-Z0-9._-]/g, "_")
    .slice(0, 120);
  const hash = crypto
    .createHash("sha1")
    .update(String(outputPath))
    .digest("hex")
    .slice(0, 10);
  const parentDir = path.dirname(outputPath);
  return path.join(parentDir, `.temp_${base}_${hash}`);
}

function buildHeadersFromReferer(referer) {
  if (!referer) return {};
  try {
    const parsed = new URL(referer);
    return { Referer: referer, Origin: parsed.origin };
  } catch (_) {
    return { Referer: referer };
  }
}

async function concatSegmentsToFile(tempDir, prefix, count, targetPath, state) {
  const writeStream = fs.createWriteStream(targetPath);
  try {
    for (let i = 0; i < count; i++) {
      if (state.status === "cancelled") {
        break;
      }
      const segmentPath = path.join(tempDir, `${prefix}_${i}.ts`);
      if (fs.existsSync(segmentPath)) {
        const readStream = fs.createReadStream(segmentPath);
        await new Promise((resolve, reject) => {
          readStream.pipe(writeStream, { end: false });
          readStream.on("end", resolve);
          readStream.on("error", reject);
        });
      }
    }
    writeStream.end();
    await new Promise((resolve, reject) => {
      writeStream.on("finish", resolve);
      writeStream.on("error", reject);
    });
  } catch (err) {
    writeStream.destroy();
    throw err;
  }
}

export async function runTask(taskId, urls, outputPath, options) {
  const state = tasks.get(taskId);
  if (!state) return;

  const concurrencyLimit = parseInt(options.concurrency || 16, 10);
  const audioUrls = Array.isArray(options.audioUrls) ? options.audioUrls : [];
  const hasSeparateAudio = audioUrls.length > 0;
  state.total = urls.length + audioUrls.length;

  // Download subtitles if provided
  if (options.subtitles && Array.isArray(options.subtitles)) {
    for (const sub of options.subtitles) {
      if (sub.src) {
        try {
          state.logs.push(`Altyazı indiriliyor: ${sub.label || sub.lang}...`);
          const subReferer = sub.referer || options.referer || "https://dizibal.org/";
          const subBuf = await fetchBuffer(sub.src, buildHeadersFromReferer(subReferer));
          const baseName = path.basename(outputPath, path.extname(outputPath));
          const subFileName = `${baseName}.${sub.lang || "tr"}.vtt`;
          const subPath = path.join(path.dirname(outputPath), subFileName);
          fs.writeFileSync(subPath, subBuf);
          state.logs.push(`Altyazı başarıyla kaydedildi: ${subFileName}`);
        } catch (subErr) {
          state.logs.push(
            `Altyazı indirme hatası (${sub.label || sub.lang}): ${subErr.message}`,
          );
        }
      }
    }
  }

  const extraHeaders = buildHeadersFromReferer(options.referer);
  const isMp4 = outputPath.toLowerCase().endsWith(".mp4");
  const finalMp4Path = isMp4
    ? outputPath
    : outputPath.replace(/\.[^.]+$/i, "") + ".mp4";
  const tsOutputPath = isMp4
    ? outputPath.replace(/\.mp4$/i, ".ts")
    : outputPath;
  const videoTsPath = hasSeparateAudio
    ? outputPath.replace(/\.[^.]+$/i, "") + ".video.ts"
    : tsOutputPath;
  const audioTsPath = hasSeparateAudio
    ? outputPath.replace(/\.[^.]+$/i, "") + ".audio.ts"
    : null;
  const tempOutputs = hasSeparateAudio ? [videoTsPath, audioTsPath] : [tsOutputPath];

  // Create temporary directory for segment files
  const tempDir = stableTempDirForOutput(outputPath);
  try {
    if (!fs.existsSync(tempDir)) {
      fs.mkdirSync(tempDir, { recursive: true });
    }
  } catch (err) {
    state.logs.push(`Geçici klasör oluşturma hatası: ${err.message}`);
    state.status = "error";
    return;
  }

  const videoPrefix = hasSeparateAudio ? "video" : "segment";
  const audioPrefix = "audio";

  // Count already downloaded segments
  let resumedCount = 0;
  try {
    for (let i = 0; i < urls.length; i++) {
      const segmentPath = path.join(tempDir, `${videoPrefix}_${i}.ts`);
      if (fs.existsSync(segmentPath)) {
        const st = fs.statSync(segmentPath);
        if (st.isFile() && st.size > 0) resumedCount++;
      }
    }
    if (hasSeparateAudio) {
      for (let i = 0; i < audioUrls.length; i++) {
        const segmentPath = path.join(tempDir, `${audioPrefix}_${i}.ts`);
        if (fs.existsSync(segmentPath)) {
          const st = fs.statSync(segmentPath);
          if (st.isFile() && st.size > 0) resumedCount++;
        }
      }
    }
    if (resumedCount > 0) {
      state.completed = resumedCount;
      state.logs.push(
        `Kaldığı yerden devam: ${resumedCount}/${state.total} segment zaten indirilmiş, atlanıyor.`,
      );
    }
  } catch (_) {}

  // Mirror host validation (only when more than 1 candidate host is provided)
  let activeCandidateHosts = [];
  let effectiveConcurrencyLimit = Math.max(1, Math.min(concurrencyLimit, 32));

  if (
    !hasSeparateAudio &&
    options.candidateHosts &&
    options.candidateHosts.length > 1 &&
    urls.length > 0
  ) {
    state.logs.push("Ayna sunucular test ediliyor...");
    const testHost = options.candidateHosts[0];
    try {
      const parsed = new URL(urls[0]);
      parsed.host = testHost;
      const testUrl = parsed.toString();
      await fetchBuffer(testUrl, extraHeaders);
      state.logs.push(
        "Ayna sunucular aktif, hızlı dağıtık indirme modu devrede.",
      );
      activeCandidateHosts = options.candidateHosts;
    } catch (_) {
      state.logs.push(
        "Ayna sunucular bu video için pasif. Orijinal sunucudan indiriliyor...",
      );
      activeCandidateHosts = [];
    }
  }

  const videoDecryptOpts = {
    method: options.method || "none",
    key: options.key || "",
    iv: options.iv || "",
    stripBytes: options.stripBytes || 0,
    mediaSequence: options.mediaSequence || 0,
  };
  const audioDecryptOpts = hasSeparateAudio
    ? {
        method: (options.audioDecryption && options.audioDecryption.method) || "none",
        key: (options.audioDecryption && options.audioDecryption.key) || "",
        iv: (options.audioDecryption && options.audioDecryption.iv) || "",
        stripBytes: (options.audioDecryption && options.audioDecryption.stripBytes) || 0,
        mediaSequence: (options.audioDecryption && options.audioDecryption.mediaSequence) || 0,
      }
    : null;

  const queue = urls.map((url, idx) => ({
    url,
    idx,
    prefix: videoPrefix,
    label: hasSeparateAudio ? `Video #${idx}` : `Segment #${idx}`,
    decryptOpts: videoDecryptOpts,
    useMirrors: activeCandidateHosts.length > 1,
  }));
  if (hasSeparateAudio) {
    audioUrls.forEach((url, idx) => {
      queue.push({
        url,
        idx,
        prefix: audioPrefix,
        label: `Ses #${idx}`,
        decryptOpts: audioDecryptOpts,
        useMirrors: false,
      });
    });
  }

  let currentIndex = 0;

  const runWorker = async () => {
    while (currentIndex < queue.length) {
      if (state.status === "cancelled") break;
      const item = queue[currentIndex++];

      const segmentPath = path.join(tempDir, `${item.prefix}_${item.idx}.ts`);
      try {
        if (fs.existsSync(segmentPath)) {
          const st = fs.statSync(segmentPath);
          if (st.isFile() && st.size > 0) {
            continue;
          }
        }
      } catch (_) {}

      let segmentUrl = item.url;
      let usingAlternative = false;
      if (item.useMirrors && activeCandidateHosts.length > 1) {
        try {
          const parsed = new URL(item.url);
          const targetHost =
            activeCandidateHosts[item.idx % activeCandidateHosts.length];
          parsed.host = targetHost;
          segmentUrl = parsed.toString();
          usingAlternative = true;
        } catch (_) {}
      }

      let attempt = 0;
      let success = false;
      let buffer = null;
      let lastErrorStatus = null;

      while (attempt < 5 && !success) {
        if (state.status === "cancelled") break;
        try {
          attempt++;
          const currentUrl =
            usingAlternative && (attempt > 2 || lastErrorStatus === 404)
              ? item.url
              : segmentUrl;
          buffer = await fetchBuffer(currentUrl, extraHeaders);
          success = true;
        } catch (err) {
          const errStr = err.message || err.toString();
          state.logs.push(
            `${item.label} indirme hatası (Deneme ${attempt}/5): ${errStr}`,
          );

          if (errStr.includes("HTTP Status 404")) {
            lastErrorStatus = 404;
          }

          if (attempt < 5) {
            await new Promise((resolve) => setTimeout(resolve, 1500));
          }
        }
      }

      if (state.status === "cancelled") break;

      if (success && buffer) {
        try {
          const decrypted = applyDecryption(buffer, item.decryptOpts.method, {
            ...item.decryptOpts,
            segmentIndex: item.idx,
          });
          await fs.promises.writeFile(segmentPath, decrypted);
          state.completed++;
        } catch (err) {
          state.failed++;
          state.logs.push(
            `${item.label} deşifre/yazma hatası: ${err.message || err}`,
          );
        }
      } else {
        state.failed++;
        state.logs.push(
          `${item.label} 5 deneme sonrasında indirilemedi.`,
        );
      }
    }
  };

  const workers = [];
  for (let i = 0; i < Math.min(effectiveConcurrencyLimit, queue.length); i++) {
    workers.push(runWorker());
  }

  await Promise.all(workers);

  if (state.status === "cancelled") {
    cleanupTaskFiles(tempDir, tempOutputs, outputPath, options);
    state.logs.push("Görev iptal edildi. Geçici dosyalar temizlendi.");
    scheduleTaskCleanup(taskId);
    return;
  }

  if (state.failed > 0) {
    state.logs.push(
      `⚠ ${state.failed} segment indirilemedi. Video eksik veya bozuk olabilir.`,
    );
  }

  if (hasSeparateAudio) {
    state.logs.push(
      "Ses parçaları birleştiriliyor ve video doğrudan FFmpeg'e aktarılıyor (kayıpsız mux)...",
    );
    try {
      await concatSegmentsToFile(tempDir, audioPrefix, audioUrls.length, audioTsPath, state);
      if (state.status === "cancelled") {
        cleanupTaskFiles(tempDir, [audioTsPath], outputPath, options);
        state.logs.push("Görev birleştirme esnasında iptal edildi. Geçici çıktı temizlendi.");
        scheduleTaskCleanup(taskId);
        return;
      }
      await muxVideoSegmentsAndAudioToMp4(
        tempDir,
        videoPrefix,
        urls.length,
        audioTsPath,
        finalMp4Path,
        state,
      );
      try { fs.rmSync(tempDir, { recursive: true, force: true }); } catch (_) {}
      try { fs.unlinkSync(audioTsPath); } catch (_) {}
      if (state.status === "cancelled") {
        cleanupTaskFiles(tempDir, [audioTsPath, finalMp4Path], outputPath, options);
        state.logs.push("Görev birleştirme esnasında iptal edildi. Geçici çıktı temizlendi.");
        scheduleTaskCleanup(taskId);
        return;
      }
      state.status = "completed";
      state.outputPath = finalMp4Path;
      state.outputName = path.basename(finalMp4Path);
      state.logs.push(
        `Video ve ses başarıyla birleştirildi. Video kaydedildi: downloads/${state.outputName}`,
      );
      scheduleTaskCleanup(taskId);
    } catch (err) {
      try { fs.rmSync(tempDir, { recursive: true, force: true }); } catch (_) {}
      try { fs.unlinkSync(audioTsPath); } catch (_) {}
      state.status = "error";
      state.logs.push(`FFmpeg ses/video birleştirme hatası: ${err.message}`);
      scheduleTaskCleanup(taskId);
    }
  } else if (isMp4) {
    state.logs.push(
      "Segment indirmeleri tamamlandı. Doğrudan MP4'e paketleniyor (FFmpeg pipe, ara .ts kopyası yok)...",
    );
    try {
      await convertSegmentsToMp4(tempDir, videoPrefix, urls.length, outputPath, state);
      try { fs.rmSync(tempDir, { recursive: true, force: true }); } catch (_) {}
      if (state.status === "cancelled") {
        cleanupTaskFiles(tempDir, [outputPath], outputPath, options);
        state.logs.push("Görev birleştirme esnasında iptal edildi. Geçici çıktı temizlendi.");
        scheduleTaskCleanup(taskId);
        return;
      }
      state.status = "completed";
      state.logs.push(
        `MP4 dönüşümü tamamlandı. Video kaydedildi: downloads/${path.basename(outputPath)}`,
      );
      scheduleTaskCleanup(taskId);
    } catch (err) {
      try {
        await concatSegmentsToFile(tempDir, videoPrefix, urls.length, tsOutputPath, state);
      } catch (_) {}
      try { fs.rmSync(tempDir, { recursive: true, force: true }); } catch (_) {}
      const tsBaseName = path.basename(tsOutputPath);
      state.status = "completed";
      state.outputName = tsBaseName;
      state.logs.push(
        `MP4 dönüşüm hatası: ${err.message} - TS dosyası korundu: downloads/${tsBaseName}`,
      );
      scheduleTaskCleanup(taskId);
    }
  } else {
    state.logs.push(
      "Segment indirmeleri tamamlandı. Dosyalar birleştiriliyor...",
    );
    try {
      await concatSegmentsToFile(tempDir, videoPrefix, urls.length, tsOutputPath, state);
    } catch (err) {
      try { fs.rmSync(tempDir, { recursive: true, force: true }); } catch (_) {}
      state.logs.push(`Birleştirme sırasında hata oluştu: ${err.message}`);
      state.status = "error";
      return;
    }
    try { fs.rmSync(tempDir, { recursive: true, force: true }); } catch (_) {}
    if (state.status === "cancelled") {
      cleanupTaskFiles(tempDir, [tsOutputPath], outputPath, options);
      state.logs.push("Görev birleştirme esnasında iptal edildi. Geçici çıktı temizlendi.");
      scheduleTaskCleanup(taskId);
      return;
    }
    state.status = "completed";
    state.logs.push(
      `İşlem başarıyla tamamlandı. Video kaydedildi: downloads/${path.basename(outputPath)}`,
    );
    scheduleTaskCleanup(taskId);
  }
}
