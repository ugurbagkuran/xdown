export async function apiSearch(q, type) {
  const res = await fetch(`/api/search?q=${encodeURIComponent(q)}&type=${type}`);
  return await res.json();
}

export async function apiExtractPlayer(url) {
  const res = await fetch(`/api/extract-player?url=${encodeURIComponent(url)}`);
  return await res.json();
}

export async function apiExtractStream(postId, nonce, player, filmUrl, partKey = "", ajaxUrl = "") {
  const partKeyParam = partKey ? `&partKey=${encodeURIComponent(partKey)}` : "";
  const ajaxUrlParam = ajaxUrl ? `&ajaxUrl=${encodeURIComponent(ajaxUrl)}` : "";
  const res = await fetch(
    `/api/extract-stream?postId=${postId}&nonce=${nonce}&player=${encodeURIComponent(player)}&filmUrl=${encodeURIComponent(filmUrl)}${partKeyParam}${ajaxUrlParam}`
  );
  return await res.json();
}

export async function apiAnalyze(url, referer, quality = null, extra = {}) {
  const qualityParam = quality ? `&quality=${encodeURIComponent(quality)}` : "";
  const spParam = extra && extra.sp ? `&sp=${encodeURIComponent(extra.sp)}` : "";
  const spTParam = extra && extra.spT ? `&spT=${encodeURIComponent(extra.spT)}` : "";
  const audioUrlParam = extra && extra.audioUrl ? `&audioUrl=${encodeURIComponent(extra.audioUrl)}` : "";
  const audioLangParam = extra && extra.audioLang ? `&audioLang=${encodeURIComponent(extra.audioLang)}` : "";
  const res = await fetch(
    `/api/analyze?url=${encodeURIComponent(url)}&referer=${encodeURIComponent(referer)}${qualityParam}${spParam}${spTParam}${audioUrlParam}${audioLangParam}`
  );
  return await res.json();
}

export async function apiDownload(body) {
  const res = await fetch("/api/download", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(body),
  });
  return await res.json();
}

export async function apiGetSeriesDetail(url) {
  const res = await fetch(`/api/series-detail?url=${encodeURIComponent(url)}`);
  return await res.json();
}

export async function apiExtractSeriesVideo(url) {
  const res = await fetch(`/api/extract-series-video?url=${encodeURIComponent(url)}`);
  return await res.json();
}

export async function apiGetTaskStatus(taskId) {
  const res = await fetch(`/api/task-status/${taskId}`);
  return await res.json();
}

export async function apiCancelTask(taskId) {
  const res = await fetch(`/api/task-cancel/${taskId}`, { method: "POST" });
  return await res.json();
}

export async function apiGetVideoSubtitles(file) {
  const res = await fetch(`/api/video-subtitles?file=${encodeURIComponent(file)}`);
  return await res.json();
}

export async function apiPrepareVideo(file) {
  const res = await fetch(`/api/prepare-video?file=${encodeURIComponent(file)}`);
  return await res.json();
}

export async function apiGetDownloadsList() {
  const res = await fetch("/api/downloads-list");
  return await res.json();
}

export async function apiLogToServer(type, message) {
  try {
    await fetch("/api/log", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ type, message })
    });
  } catch (_) {}
}

export async function apiGetSettings() {
  const res = await fetch("/api/settings");
  return await res.json();
}

export async function apiSaveSettings(settings) {
  const res = await fetch("/api/settings", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(settings)
  });
  return await res.json();
}

export async function apiSelectFolder() {
  const res = await fetch("/api/select-folder");
  return await res.json();
}

export async function apiDeleteFile(file) {
  const res = await fetch("/api/delete-file", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ file })
  });
  return await res.json();
}

export async function apiDeleteSeries(files) {
  const res = await fetch("/api/delete-series", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ files })
  });
  return await res.json();
}

export async function apiOpenFolder(file = "") {
  const res = await fetch("/api/open-folder", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ file })
  });
  return await res.json();
}

export async function apiGetStorageInfo() {
  const res = await fetch("/api/storage-info");
  return await res.json();
}

export async function apiGetTasks() {
  const res = await fetch("/api/tasks");
  if (!res.ok) throw new Error(`HTTP ${res.status}`);
  return await res.json();
}

export async function apiQueueEpisodes(payload) {
  const res = await fetch("/api/queue-episodes", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(payload),
  });
  if (res.status === 404) {
    return { success: false, unsupported: true };
  }
  return await res.json();
}

export async function apiUploadTransfer(file, provider = "") {
  const res = await fetch("/api/upload-transfer", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ file, provider: provider || undefined }),
  });
  return await res.json();
}

export async function apiGetTransfers() {
  const res = await fetch("/api/transfers");
  return await res.json();
}

export async function apiGetTransferStatus(jobId) {
  const res = await fetch(`/api/transfer-status/${encodeURIComponent(jobId)}`);
  return await res.json();
}

