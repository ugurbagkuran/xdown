async function safeJson(res) {
  const text = await res.text();
  try {
    const data = text ? JSON.parse(text) : {};
    if (!res.ok && data && typeof data === "object" && !("success" in data)) {
      return { success: false, status: res.status, error: data.error || `HTTP ${res.status}` };
    }
    return data;
  } catch (_) {
    return {
      success: false,
      status: res.status,
      error: res.ok ? "Sunucudan geçersiz yanıt geldi." : (text || `HTTP ${res.status}`),
    };
  }
}

async function fetchJson(url, opts = {}, timeoutMs = 25000) {
  const ctrl = new AbortController();
  const externalSignal = opts.signal;
  if (externalSignal) {
    if (externalSignal.aborted) {
      return { success: false, aborted: true, error: "İstek iptal edildi." };
    }
    externalSignal.addEventListener("abort", () => ctrl.abort(), { once: true });
  }
  const timer = timeoutMs > 0 ? setTimeout(() => ctrl.abort(), timeoutMs) : null;
  try {
    const res = await fetch(url, { ...opts, signal: ctrl.signal });
    return await safeJson(res);
  } catch (err) {
    if (err && err.name === "AbortError") {
      return {
        success: false,
        aborted: !!(externalSignal && externalSignal.aborted),
        error: externalSignal && externalSignal.aborted ? "İstek iptal edildi." : "Sunucu yanıt vermedi (zaman aşımı).",
      };
    }
    return { success: false, error: (err && err.message) || "Ağ hatası." };
  } finally {
    if (timer) clearTimeout(timer);
  }
}

export function subtitleDownloadUrl(file, { format = "srt", matchVideo = true, offset = 0 } = {}) {
  const params = new URLSearchParams({
    file: String(file ?? ""),
    format,
    matchVideo: matchVideo ? "1" : "0",
  });
  if (Number.isFinite(offset) && Math.abs(offset) >= 0.01) {
    params.set("offset", String(Number(offset.toFixed(2))));
  }
  return `/api/download-subtitle?${params.toString()}`;
}

export function subtitlesZipUrl(files, name = "altyazilar_srt.zip", offset = 0) {
  const params = new URLSearchParams({
    files: files.join(","),
    name,
  });
  if (Number.isFinite(offset) && Math.abs(offset) >= 0.01) {
    params.set("offset", String(Number(offset.toFixed(2))));
  }
  return `/api/download-subtitles-zip?${params.toString()}`;
}

export async function apiGetHealth() {
  return fetchJson("/api/health", {}, 10000);
}

export async function apiSearch(q, type = "all", signal = null) {
  return fetchJson(`/api/search?q=${encodeURIComponent(q)}&type=${encodeURIComponent(type)}`, { signal }, 25000);
}

export async function apiExtractPlayer(url) {
  return fetchJson(`/api/extract-player?url=${encodeURIComponent(url)}`, {}, 25000);
}

export async function apiExtractStream(postId, nonce, player, filmUrl, partKey = "", ajaxUrl = "") {
  const params = new URLSearchParams({
    postId: String(postId ?? ""),
    nonce: String(nonce ?? ""),
    player: String(player ?? ""),
    filmUrl: String(filmUrl ?? ""),
  });
  if (partKey) params.set("partKey", partKey);
  if (ajaxUrl) params.set("ajaxUrl", ajaxUrl);
  return fetchJson(`/api/extract-stream?${params.toString()}`, {}, 30000);
}

export async function apiAnalyze(url, referer, quality = null, extra = {}) {
  const params = new URLSearchParams({
    url: String(url ?? ""),
    referer: String(referer ?? ""),
  });
  if (quality) params.set("quality", quality);
  if (extra && extra.sp) params.set("sp", extra.sp);
  if (extra && extra.spT != null && extra.spT !== "") params.set("spT", String(extra.spT));
  if (extra && extra.audioUrl) params.set("audioUrl", extra.audioUrl);
  if (extra && extra.audioLang) params.set("audioLang", extra.audioLang);
  return fetchJson(`/api/analyze?${params.toString()}`, {}, 30000);
}

export async function apiDownload(body) {
  return fetchJson("/api/download", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(body),
  }, 20000);
}

export async function apiGetSeriesDetail(url) {
  return fetchJson(`/api/series-detail?url=${encodeURIComponent(url)}`, {}, 30000);
}

export async function apiExtractSeriesVideo(url) {
  return fetchJson(`/api/extract-series-video?url=${encodeURIComponent(url)}`, {}, 30000);
}

export async function apiGetTasks() {
  return fetchJson("/api/tasks", {}, 10000);
}

export async function apiGetTaskStatus(taskId) {
  return fetchJson(`/api/task-status/${encodeURIComponent(taskId)}`, {}, 10000);
}

export async function apiCancelTask(taskId) {
  return fetchJson(`/api/task-cancel/${encodeURIComponent(taskId)}`, { method: "POST" }, 12000);
}

export async function apiQueueEpisodes(payload) {
  return fetchJson("/api/queue-episodes", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(payload),
  }, 25000);
}

export async function apiGetDownloadsList() {
  return fetchJson("/api/downloads-list", {}, 15000);
}

export async function apiGetVideoSubtitles(file) {
  return fetchJson(`/api/video-subtitles?file=${encodeURIComponent(file)}`, {}, 15000);
}

export async function apiPrepareVideo(file) {
  return fetchJson(`/api/prepare-video?file=${encodeURIComponent(file)}`, {}, 60000);
}

export async function apiGetSettings() {
  return fetchJson("/api/settings", {}, 10000);
}

export async function apiSaveSettings(settings) {
  return fetchJson("/api/settings", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(settings),
  }, 15000);
}

export async function apiDeleteFile(file) {
  return fetchJson("/api/delete-file", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ file }),
  }, 15000);
}

export async function apiDeleteSeries(files) {
  return fetchJson("/api/delete-series", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ files }),
  }, 25000);
}

export async function apiGetStorageInfo() {
  return fetchJson("/api/storage-info", {}, 10000);
}

export async function apiResetEgress() {
  return fetchJson("/api/egress-reset", { method: "POST" }, 10000);
}

export async function apiUploadTransfer(file, provider = "") {
  return fetchJson("/api/upload-transfer", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ file, provider: provider || undefined }),
  }, 20000);
}

export async function apiGetTransferStatus(jobId) {
  return fetchJson(`/api/transfer-status/${encodeURIComponent(jobId)}`, {}, 10000);
}

export async function apiLogToServer(type, message) {
  try {
    await fetch("/api/log", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ type, message }),
    });
  } catch (_) {}
}
