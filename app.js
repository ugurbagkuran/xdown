import {
  apiGetHealth,
  apiGetStorageInfo,
  apiResetEgress,
  apiGetDownloadsList,
  apiSearch,
  apiExtractPlayer,
  apiExtractStream,
  apiAnalyze,
  apiDownload,
  apiGetSeriesDetail,
  apiExtractSeriesVideo,
  apiGetTasks,
  apiCancelTask,
  apiQueueEpisodes,
  apiGetVideoSubtitles,
  apiPrepareVideo,
  apiGetSettings,
  apiSaveSettings,
  apiDeleteFile,
  apiDeleteSeries,
  apiUploadTransfer,
  apiGetTransferStatus,
  subtitleDownloadUrl,
  subtitlesZipUrl,
} from "./js/services/api.js?v=6.8";
import {
  CLOUDFLARE_WORKER_SOURCE,
  buildRelayUrl,
  deleteSavedClientJob,
  listSavedClientJobs,
  normalizeRelayBase,
  startClientHlsDownload,
  testRelayConnection,
} from "./js/services/directDownload.js?v=6.8";

const $ = (s, r = document) => r.querySelector(s);
const $$ = (s, r = document) => Array.from(r.querySelectorAll(s));

function lsGet(key, fallback = "") {
  try {
    return localStorage.getItem(key) ?? fallback;
  } catch (_) {
    return fallback;
  }
}

function lsSet(key, val) {
  try {
    localStorage.setItem(key, String(val));
  } catch (_) {}
}

const state = {
  theme: lsGet("xdown_theme") === "light" ? "light" : "dark",
  tab: "library",
  libFilter: "all",
  libQuery: "",
  libView: lsGet("xdown_lib_view") === "list" ? "list" : "grid",
  discoverType: "all",
  discoverQuery: "",
  discoverResults: [],
  discoverSearched: false,
  health: null,
  storage: null,
  settings: null,
  files: [],
  seriesIndex: new Map(),
  tasks: [],
  clientTasks: [],
  clientAborts: new Map(),
  clientPromises: new Map(),
  hiddenFinishedTaskIds: new Set(),
  expandedBatches: new Set(),
  lastCompletedCount: -1,
  queuePollTimer: null,
  queuePollSeq: 0,
  searchDebounce: null,
  searchSeq: 0,
  searchAbort: null,
  modalSessionId: 0,
  openLibraryItemId: null,
  playerSessionId: 0,
  playerBlobUrls: [],
  activeConfirmCancel: null,
  activeTransferJobs: new Map(), // fileName -> intervalId
};

const ACTIVE_STATUSES = new Set(["preparing", "waiting", "running"]);
const FINISHED_STATUSES = new Set(["completed", "error", "cancelled"]);

function esc(s) {
  return String(s ?? "")
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;");
}

function fmtBytes(bytes) {
  if (!Number.isFinite(bytes) || bytes <= 0) return "0 B";
  const units = ["B", "KB", "MB", "GB", "TB"];
  let v = bytes;
  let i = 0;
  while (v >= 1024 && i < units.length - 1) {
    v /= 1024;
    i++;
  }
  return `${v >= 10 || i === 0 ? v.toFixed(0) : v.toFixed(1)} ${units[i]}`;
}

function fmtTime(sec) {
  if (!Number.isFinite(sec) || sec < 0) return "00:00";
  const s = Math.floor(sec);
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  const r = s % 60;
  const pad = (n) => String(n).padStart(2, "0");
  return h > 0 ? `${h}:${pad(m)}:${pad(r)}` : `${pad(m)}:${pad(r)}`;
}

function cleanFileName(fileName) {
  return String(fileName || "")
    .replace(/\.(mp4|ts|mkv)$/i, "")
    .replace(/[._]+/g, " ")
    .replace(/\s+/g, " ")
    .trim();
}

function makeSeriesKey(raw) {
  const trMap = { "ı": "i", "İ": "i", "ş": "s", "Ş": "s", "ğ": "g", "Ğ": "g", "ü": "u", "Ü": "u", "ö": "o", "Ö": "o", "ç": "c", "Ç": "c" };
  const folded = String(raw || "dizi").replace(/[ıİşŞğĞüÜöÖçÇ]/g, (c) => trMap[c] || c);
  const k = folded.toLowerCase().replace(/[^a-z0-9]+/g, "_").replace(/^_+|_+$/g, "");
  return k || "dizi";
}

function parseSeriesMeta(fileName) {
  if (!fileName) return null;
  const sMatch = fileName.match(/^(?:(.+?)[._\s-])?S(\d+)E(\d+)(?:[._\s-]|$)/i);
  if (sMatch) {
    const raw = sMatch[1] ? sMatch[1].replace(/[._]+/g, " ").replace(/\s*-\s*$/, "").replace(/\s+/g, " ").trim() : "Dizi";
    return {
      key: makeSeriesKey(raw || "dizi"),
      seriesName: raw || "Dizi",
      season: parseInt(sMatch[2], 10),
      episode: parseInt(sMatch[3], 10),
    };
  }
  const trMatch = fileName.match(/^(?:(.+?)[._\s-])?(\d+)[._\s]*(?:sezon|sez)[._\s]*(\d+)[._\s]*(?:bolum|bölüm|bol)(?:[._\s-]|$)/i);
  if (trMatch) {
    const raw = trMatch[1] ? trMatch[1].replace(/[._]+/g, " ").replace(/\s*-\s*$/, "").replace(/\s+/g, " ").trim() : "Dizi";
    return {
      key: makeSeriesKey(raw || "dizi"),
      seriesName: raw || "Dizi",
      season: parseInt(trMatch[2], 10),
      episode: parseInt(trMatch[3], 10),
    };
  }
  return null;
}

function getWatchState(fileName) {
  const pos = Number.parseFloat(lsGet(`playback_pos_${fileName}`, "0")) || 0;
  const dur = Number.parseFloat(lsGet(`playback_dur_${fileName}`, "0")) || 0;
  const pct = dur > 0 ? Math.min(100, Math.round((pos / dur) * 100)) : 0;
  const watched = dur > 0 && (pct >= 90 || (dur > 30 && dur - pos < 30));
  return { pos, dur, pct, watched };
}

function safeOutputName(rawTitle) {
  const stripped = String(rawTitle || "video").replace(/\.(mp4|ts)$/i, "");
  const clean = stripped
    .replace(/[^a-z0-9ığüşöçİĞÜŞÖÇ\s\-_.]/gi, "")
    .trim()
    .replace(/\s+/g, "_");
  return `${clean || "video"}.mp4`;
}

function posterImg(src, title, meta = "") {
  if (!src) {
    return `<div class="poster-fallback"><span>${esc(meta)}</span><strong>${esc(title)}</strong></div>`;
  }
  return `<img src="${esc(src)}" alt="${esc(title)}" referrerpolicy="no-referrer" loading="lazy" onerror="this.style.display='none';this.nextElementSibling.style.display='flex'" /><div class="poster-fallback" style="display:none"><span>${esc(meta)}</span><strong>${esc(title)}</strong></div>`;
}

function toast(msg, opts = {}) {
  const { error = false, action = "", onAction = null, ms = 4200 } = opts;
  const el = document.createElement("div");
  el.className = "toast" + (error ? " error" : "");
  el.innerHTML = `<span>${esc(msg)}</span>`;
  if (action && typeof onAction === "function") {
    const b = document.createElement("button");
    b.type = "button";
    b.textContent = action;
    b.onclick = () => {
      el.remove();
      onAction();
    };
    el.appendChild(b);
  }
  $("#toasts").appendChild(el);
  if (ms > 0) setTimeout(() => el.remove(), ms);
}

function applyTheme(theme) {
  state.theme = theme === "light" ? "light" : "dark";
  lsSet("xdown_theme", state.theme);
  document.documentElement.setAttribute("data-theme", state.theme);
  $("#theme-toggle").textContent = state.theme === "dark" ? "Açık" : "Koyu";
  const meta = $('meta[name="theme-color"]');
  if (meta) meta.setAttribute("content", state.theme === "dark" ? "#0c0c0c" : "#f4f4f1");
}

function switchTab(tab) {
  state.tab = tab;
  ["library", "discover", "queue", "settings"].forEach((id) => {
    $(`#view-${id}`).classList.toggle("hidden", id !== tab);
  });
  $$("[data-tab]").forEach((el) => {
    if (el.classList.contains("brand")) return;
    el.classList.toggle("active", el.dataset.tab === tab);
  });
  window.scrollTo({ top: 0, behavior: "instant" });

  if (tab === "library") {
    refreshLibrary();
  } else if (tab === "queue") {
    refreshQueue();
    refreshStorage();
  } else if (tab === "settings") {
    refreshSettings();
    refreshHealth();
    refreshStorage();
  }
  renderChrome();
}

function buildLibraryEntries() {
  state.seriesIndex.clear();
  const entries = [];
  const seenSeries = new Set();

  for (const file of state.files) {
    const meta = parseSeriesMeta(file.name);
    if (meta) {
      if (!state.seriesIndex.has(meta.key)) state.seriesIndex.set(meta.key, []);
      state.seriesIndex.get(meta.key).push({
        ...file,
        subtitles: Array.isArray(file.subtitles) ? file.subtitles : [],
        season: meta.season,
        episode: meta.episode,
        seriesName: meta.seriesName,
        epLabel: `${meta.season}. Sezon ${meta.episode}. Bölüm`,
      });
    }
  }

  for (const file of state.files) {
    const meta = parseSeriesMeta(file.name);
    if (meta) {
      if (seenSeries.has(meta.key)) continue;
      seenSeries.add(meta.key);
      const eps = (state.seriesIndex.get(meta.key) || [])
        .slice()
        .sort((a, b) => a.season - b.season || a.episode - b.episode);
      let target = eps[0];
      try {
        const saved = JSON.parse(lsGet(`series_prog_${meta.key}`, "null"));
        if (saved && saved.fileName) {
          const idx = eps.findIndex((e) => e.name === saved.fileName);
          if (idx !== -1) {
            const ws = getWatchState(eps[idx].name);
            target = ws.watched && idx < eps.length - 1 ? eps[idx + 1] : eps[idx];
          }
        }
      } catch (_) {}
      const totalSize = eps.reduce((s, e) => s + (e.size || 0), 0);
      const hasTransfer = eps.some((e) => e.transfer && e.transfer.url);
      const ws = getWatchState(target.name);
      entries.push({
        id: `series:${meta.key}`,
        type: "series",
        seriesKey: meta.key,
        title: meta.seriesName,
        fileName: target.name,
        targetEpisode: target,
        episodes: eps,
        size: totalSize,
        hasTransfer,
        transferUrl: (target.transfer && target.transfer.url) || "",
        progress: ws.pct,
        watched: eps.every((e) => getWatchState(e.name).watched),
        createdAt: file.createdAt,
        subLine: `${eps.length} bölüm · ${fmtBytes(totalSize)}${hasTransfer ? " · Link" : ""}`,
        resumeLine: `${target.epLabel} · ${fmtBytes(target.size)}`,
      });
    } else {
      const ws = getWatchState(file.name);
      const tUrl = (file.transfer && file.transfer.url) || "";
      entries.push({
        id: `movie:${file.name}`,
        type: "movie",
        title: cleanFileName(file.name),
        fileName: file.name,
        subtitles: Array.isArray(file.subtitles) ? file.subtitles : [],
        size: file.size || 0,
        hasTransfer: !!tUrl,
        transferUrl: tUrl,
        progress: ws.pct,
        watched: ws.watched,
        createdAt: file.createdAt,
        subLine: `${fmtBytes(file.size || 0)}${tUrl ? " · Link" : ""}`,
        resumeLine: `${fmtBytes(file.size || 0)}${ws.dur > 0 ? ` · ${fmtTime(Math.max(0, ws.dur - ws.pos))} kaldı` : ""}`,
      });
    }
  }

  return entries;
}

function updateEgressUi(data) {
  if (!data || typeof data.egressBytes !== "number") return;
  const month = data.egressMonth || "";
  const usedFmt = data.egressFormatted || fmtBytes(data.egressBytes);
  const limitGb = Number(data.egressLimitGb) || 100;
  const pct = Math.max(0, Number(data.egressPercent) || 0);
  const clampedPct = Math.min(100, pct);

  const labelEl = $("#q-egress-label");
  if (labelEl) labelEl.textContent = `Aylık sunucu çıkışı (${month || "bu ay"})`;
  const txtEl = $("#q-egress-text");
  if (txtEl) txtEl.textContent = `${usedFmt} / ${limitGb} GB (%${pct.toFixed(1)})`;
  const fillEl = $("#q-egress-fill");
  if (fillEl) {
    fillEl.style.width = `${clampedPct}%`;
    fillEl.classList.toggle("danger", pct >= 85);
    fillEl.classList.toggle("warn", pct >= 65 && pct < 85);
  }
  const sumEl = $("#set-egress-summary");
  if (sumEl) sumEl.textContent = `Aylık çıkış (${month || "bu ay"}): ${usedFmt} / ${limitGb} GB (%${pct.toFixed(1)})`;
}

function renderChrome() {
  const freeLabel = state.storage && state.storage.freeFormatted ? `${state.storage.freeFormatted} boş` : "—";
  const egressInfo = state.storage && typeof state.storage.egressBytes === "number"
    ? ` · Çıkış ${state.storage.egressFormatted || fmtBytes(state.storage.egressBytes)}/${state.storage.egressLimitGb || 100}G`
    : "";
  $("#top-free").textContent = `${freeLabel}${egressInfo}`;

  const dir = (state.storage && state.storage.downloadsDir) || (state.health && state.health.downloadsDir) || "/opt/xdown/downloads";
  $("#discover-note").textContent = `Hedef: ${dir} · ${freeLabel !== "—" ? `${freeLabel} · ` : ""}Tarayıcıyı kapatsan da sunucu görevleri devam eder`;
  $("#q-dir-label").textContent = `Sunucu diski (${dir})`;

  if (state.health && state.health.runtime) {
    $("#top-runtime").textContent = `${state.health.runtime} v${state.health.version || ""}`.trim();
  }

  const activeServer = state.tasks.filter((t) => ACTIVE_STATUSES.has(t.status) || t.transferStatus === "uploading");
  const activeClient = state.clientTasks.filter((t) => t.status === "running");
  const totalActiveCount = activeServer.length + activeClient.length;
  const label = totalActiveCount > 0 ? `(${totalActiveCount})` : "";
  $("#nav-q-count").textContent = label;
  $("#bnav-q-count").textContent = label;

  const strip = $("#queue-strip");
  const showStrip = totalActiveCount > 0 && state.tab !== "queue";
  strip.classList.toggle("hidden", !showStrip);
  if (showStrip) {
    if (activeClient.length > 0 && activeServer.length === 0) {
      const lead = activeClient[0];
      const pct = lead.total > 0 ? Math.min(100, Math.round((lead.completed / lead.total) * 100)) : 0;
      $("#strip-fill").style.width = `${pct}%`;
      $("#strip-text").textContent = `Cihaza direkt (0 MB): ${lead.outputName} — %${pct} (${fmtBytes(lead.bytes || 0)})`;
      $("#strip-meta").textContent = activeClient.length > 1 ? `+${activeClient.length - 1} daha · Kuyruğu Gör →` : "Kuyruğu Gör →";
    } else {
      const { batches } = buildQueueBatches(state.tasks);
      const activeBatch = batches.find((b) => b.isActive);
      if (activeBatch) {
        const sTag = `S${String(activeBatch.season).padStart(2, "0")}`;
        $("#strip-fill").style.width = `${activeBatch.progressPct}%`;
        const runCnt = activeBatch.runningTasks.length;
        $("#strip-text").textContent = `${activeBatch.title} ${sTag} — ${activeBatch.completedCount}/${activeBatch.totalCount} bitti · %${activeBatch.progressPct}${runCnt > 0 ? ` · ${runCnt} iniyor` : ""}`;
        $("#strip-meta").textContent = "Toplu Takibi Gör →";
      } else {
        const lead = activeServer[0];
        const pct = lead.total > 0 ? Math.min(100, Math.round((lead.completed / lead.total) * 100)) : 0;
        $("#strip-fill").style.width = `${pct}%`;
        const lastLog = Array.isArray(lead.logs) && lead.logs.length > 0 ? lead.logs[lead.logs.length - 1] : "";
        const progTxt = lead.transferStatus === "uploading"
          ? "Buluta yükleniyor"
          : lead.total > 0
            ? `%${pct}`
            : lead.completed > 0
              ? `${lead.completed} ${lead.unit || "MB"}`
              : statusLabel(lead.status);
        $("#strip-text").textContent = `Sunucuya iniyor: ${lead.outputName || "Görev"} — ${progTxt}${lastLog ? ` · ${lastLog}` : ""}`;
        $("#strip-meta").textContent = totalActiveCount > 1 ? `+${totalActiveCount - 1} daha · Kuyruğu Gör →` : "Kuyruğu Gör →";
      }
    }
  }

  if (state.storage && state.storage.totalDiskBytes > 0) {
    const used = Math.max(0, state.storage.totalDiskBytes - state.storage.freeBytes);
    const pct = Math.min(100, Math.round((used / state.storage.totalDiskBytes) * 100));
    $("#q-storage-fill").style.width = `${pct}%`;
    $("#q-storage-text").textContent = `${fmtBytes(used)} / ${state.storage.totalDiskFormatted} (${state.storage.freeFormatted} boş)`;
  }
  updateEgressUi(state.storage || state.health);
}

function renderHero(entries) {
  const slot = $("#hero-slot");
  if (!entries.length) {
    slot.innerHTML = "";
    return;
  }
  const item = entries.find((e) => e.progress > 0 && e.progress < 100) || entries[0];
  const thumb = `/api/video-thumbnail?file=${encodeURIComponent(item.fileName)}`;
  slot.innerHTML = `
    <div class="hero">
      <div class="hero-copy">
        <div class="hero-meta-top">${item.progress > 0 && item.progress < 100 ? "Kaldığın Yerden" : "Sunucuda Son Eklenen"} · Sunucuda Hazır${item.hasTransfer ? " · Link Hazır" : ""}</div>
        <h1 class="hero-title">${esc(item.title)}</h1>
        <p class="hero-sub">${esc(item.resumeLine)}</p>
        ${item.progress > 0 ? `
          <div class="hero-progress">
            <span class="line-track"><span class="line-fill" style="width:${item.progress}%"></span></span>
            <span class="mono" style="font-size:11px;color:var(--ink-2)">%${item.progress}</span>
          </div>
        ` : ""}
        <div class="hero-actions">
          <button type="button" class="btn btn-solid" id="hero-play">${item.progress > 0 && item.progress < 100 ? "İzlemeye Devam Et" : "İzle"}</button>
          <a class="btn btn-outline" href="/api/download-file?file=${encodeURIComponent(item.fileName)}" download="${esc(item.fileName)}">Cihaza İndir</a>
          <button type="button" class="btn btn-ghost" id="hero-more">${item.type === "series" ? "Tüm Bölümler" : "Detaylar"}</button>
        </div>
      </div>
      <div class="hero-poster" id="hero-poster-open">${posterImg(thumb, item.title, item.type === "series" ? "Dizi" : "Film")}</div>
    </div>
  `;
  $("#hero-play").onclick = () => openPlayer(item.fileName, item.type === "series" ? item.seriesKey : null);
  $("#hero-more").onclick = () => openLibraryDrawer(item);
  $("#hero-poster-open").onclick = () => openLibraryDrawer(item);
}

function renderLibrary() {
  const allEntries = buildLibraryEntries();
  renderHero(allEntries);

  $("#cnt-all").textContent = allEntries.length;
  $("#cnt-movie").textContent = allEntries.filter((x) => x.type === "movie").length;
  $("#cnt-series").textContent = allEntries.filter((x) => x.type === "series").length;
  $("#cnt-transfer").textContent = allEntries.filter((x) => x.hasTransfer).length;

  const q = state.libQuery.trim().toLowerCase();
  const items = allEntries.filter((e) => {
    if (state.libFilter === "movie" && e.type !== "movie") return false;
    if (state.libFilter === "series" && e.type !== "series") return false;
    if (state.libFilter === "transfer" && !e.hasTransfer) return false;
    if (q && !e.title.toLowerCase().includes(q) && !e.fileName.toLowerCase().includes(q)) return false;
    return true;
  });

  const byId = new Map(allEntries.map((e) => [e.id, e]));
  const wrap = $("#lib-container");

  if (allEntries.length === 0) {
    wrap.innerHTML = `
      <div class="empty">
        <p>Sunucuda henüz indirilmiş film veya dizi yok.</p>
        <p style="font-size:12px;color:var(--ink-3);">Ara &amp; İndir sekmesinden seçtiğin içerik önce sunucu diskine iner; tamamlanınca buradan izleyebilir veya cihazına indirebilirsin.</p>
        <button type="button" class="btn btn-solid btn-sm" id="lib-empty-go">Ara &amp; Sunucuya İndir</button>
      </div>
    `;
    $("#lib-empty-go").onclick = () => switchTab("discover");
    return;
  }

  if (items.length === 0) {
    wrap.innerHTML = `<div class="empty"><p>Bu filtreye uyan dosya bulunamadı.</p></div>`;
    return;
  }

  if (state.libView === "list") {
    wrap.innerHTML = `
      <div class="index-table">
        <div class="index-row index-head">
          <span class="index-col-year">Tür</span>
          <span>Yapım</span>
          <span class="index-col-origin">Konum</span>
          <span class="index-col-size">Boyut</span>
          <span style="text-align:right">İşlem</span>
        </div>
        ${items.map((item) => `
          <div class="index-row">
            <span class="mono index-col-year" style="color:var(--ink-2);font-size:11px;">${item.type === "series" ? "Dizi" : "Film"}</span>
            <div class="index-title" data-open="${esc(item.id)}">${esc(item.title)}<span class="index-sub">${item.type === "series" ? `${item.episodes.length} bölüm` : item.watched ? "İzlendi" : item.progress > 0 ? `%${item.progress}` : ""}</span></div>
            <span class="mono index-col-origin" style="font-size:11px;color:var(--ink-2);">Sunucuda${item.hasTransfer ? " · Link" : ""}</span>
            <span class="mono index-col-size" style="font-size:12px;color:var(--ink-2);">${fmtBytes(item.size)}</span>
            <div class="index-actions">
              <button type="button" class="action-link" data-play="${esc(item.id)}">İzle</button>
              ${item.type === "series"
                ? `<button type="button" class="action-link muted" data-open="${esc(item.id)}">Bölümler</button>`
                : `<a class="action-link muted" href="/api/download-file?file=${encodeURIComponent(item.fileName)}" download="${esc(item.fileName)}">Cihaza İndir</a>`}
              <button type="button" class="action-link muted" data-open="${esc(item.id)}">···</button>
            </div>
          </div>
        `).join("")}
      </div>
    `;
  } else {
    wrap.innerHTML = `
      <div class="poster-grid">
        ${items.map((item) => {
          const thumb = `/api/video-thumbnail?file=${encodeURIComponent(item.fileName)}`;
          return `
            <article class="poster-card">
              <div class="poster-frame" data-open="${esc(item.id)}">
                ${posterImg(thumb, item.title, item.type === "series" ? `${item.episodes.length} bölüm` : fmtBytes(item.size))}
                ${item.progress > 0 && item.progress < 100
                  ? `<div class="poster-line-progress"><span style="width:${item.progress}%"></span></div>`
                  : ""}
              </div>
              <div class="poster-info">
                <div class="poster-title-row">
                  <div class="poster-title" data-open="${esc(item.id)}">${esc(item.title)}</div>
                  <span class="poster-year">${item.type === "series" ? "Dizi" : "Film"}</span>
                </div>
                <div class="poster-sub">Sunucuda · ${esc(item.subLine)}</div>
                <div class="poster-actions">
                  <button type="button" class="action-link" data-play="${esc(item.id)}">İzle</button>
                  ${item.type === "series"
                    ? `<button type="button" class="action-link muted" data-open="${esc(item.id)}">Bölümler</button>`
                    : `<a class="action-link muted" href="/api/download-file?file=${encodeURIComponent(item.fileName)}" download="${esc(item.fileName)}">Cihaza İndir</a>`}
                  <button type="button" class="action-link muted end" data-open="${esc(item.id)}">···</button>
                </div>
              </div>
            </article>
          `;
        }).join("")}
      </div>
    `;
  }

  $$("[data-play]", wrap).forEach((btn) => {
    btn.onclick = () => {
      const item = byId.get(btn.dataset.play);
      if (item) openPlayer(item.fileName, item.type === "series" ? item.seriesKey : null);
    };
  });
  $$("[data-open]", wrap).forEach((btn) => {
    btn.onclick = () => {
      const item = byId.get(btn.dataset.open);
      if (item) openLibraryDrawer(item);
    };
  });
}

function typeLabel(t) {
  if (t === "anime") return "Anime";
  if (t === "series") return "Dizi";
  return "Film";
}

function renderDiscover() {
  const wrap = $("#discover-grid");
  const countEl = $("#discover-count");

  const all = state.discoverResults;
  const movieCnt = all.filter((x) => (x.type || "movie") === "movie").length;
  const seriesCnt = all.filter((x) => x.type === "series").length;
  const animeCnt = all.filter((x) => x.type === "anime").length;

  const setCnt = (id, v) => { const el = $(id); if (el) el.textContent = v; };
  setCnt("#d-cnt-all", all.length);
  setCnt("#d-cnt-movie", movieCnt);
  setCnt("#d-cnt-series", seriesCnt);
  setCnt("#d-cnt-anime", animeCnt);

  if (!state.discoverSearched) {
    countEl.textContent = "Arama bekleniyor";
    wrap.innerHTML = `<div class="empty"><p>Yukarıdan bir film, dizi veya anime adı yazıp ara. Üç kaynak aynı anda taranır; animeler gömülü Türkçe altyazılı direkt MP4 gelir.</p></div>`;
    return;
  }

  let filtered = state.discoverType === "all"
    ? all
    : all.filter((x) => (x.type || "movie") === state.discoverType);

  if (!all.length) {
    countEl.textContent = "0 sonuç";
    wrap.innerHTML = `<div class="empty"><p>Film, dizi veya anime bulunamadı. Farklı bir başlık dene.</p></div>`;
    return;
  }

  if (!filtered.length) {
    countEl.textContent = `0 / ${all.length} sonuç`;
    wrap.innerHTML = `<div class="empty"><p>${esc(typeLabel(state.discoverType))} kategorisinde sonuç yok. Tümü sekmesine bakabilirsin.</p></div>`;
    return;
  }

  countEl.textContent = state.discoverType === "all"
    ? `${all.length} sonuç`
    : `${filtered.length} / ${all.length} sonuç`;

  wrap.innerHTML = `
    <div class="poster-grid">
      ${filtered.map((item, idx) => {
        const itType = item.type || "movie";
        return `
        <article class="poster-card" data-res-idx="${idx}">
          <div class="poster-frame">
            ${posterImg(item.poster, item.title, item.year || typeLabel(itType))}
          </div>
          <div class="poster-info">
            <div class="poster-title-row">
              <div class="poster-title">${esc(item.title)}</div>
              <span class="poster-year">${esc(item.year || "")}</span>
            </div>
            <div class="poster-sub">${esc(typeLabel(itType))}${item.rating ? ` · ★ ${esc(item.rating)}` : ""}${itType === "anime" ? " · Gömülü TR" : ""}</div>
            <div class="poster-actions">
              <button type="button" class="action-link">${itType === "movie" ? "İndir / Seç" : "Bölüm Seç"}</button>
            </div>
          </div>
        </article>
      `;
      }).join("")}
    </div>
  `;

  $$("[data-res-idx]", wrap).forEach((card) => {
    card.onclick = () => {
      const item = filtered[Number(card.dataset.resIdx)];
      if (!item) return;
      const itType = item.type || "movie";
      if (itType === "series" || itType === "anime") {
        openSeriesDrawer(item);
      } else {
        openMovieDrawer(item);
      }
    };
  });
}

function statusLabel(status, transferStatus = "") {
  if (transferStatus === "uploading") return "Buluta yükleniyor";
  if (status === "preparing") return "Kaynak çözülüyor";
  if (status === "waiting") return "Sırada";
  if (status === "running") return "Sunucuya iniyor";
  if (status === "completed") return "Sunucuda hazır";
  if (status === "cancelled") return "İptal edildi";
  if (status === "error") return "Hata";
  return status || "—";
}

function taskPct(t) {
  if (t.status === "completed") return 100;
  if (t.total > 0) return Math.min(100, Math.round((t.completed / t.total) * 100));
  return 0;
}

function buildQueueBatches(visibleTasks) {
  const groups = new Map();
  for (const t of visibleTasks) {
    const meta = parseSeriesMeta(t.outputName || "");
    if (!meta) continue;
    const key = `${meta.key}::S${meta.season}`;
    if (!groups.has(key)) {
      groups.set(key, {
        key,
        title: meta.seriesName,
        season: meta.season,
        items: [],
      });
    }
    groups.get(key).items.push({ task: t, episode: meta.episode });
  }

  const batches = [];
  const batchedIds = new Set();

  for (const g of groups.values()) {
    if (g.items.length < 2) continue;
    g.items.sort((a, b) => a.episode - b.episode);
    const tasks = g.items.map((x) => x.task);
    tasks.forEach((t) => batchedIds.add(t.id));

    const completedCount = tasks.filter((t) => t.status === "completed").length;
    const runningTasks = tasks.filter((t) => t.status === "running");
    const preparingCount = tasks.filter((t) => t.status === "preparing").length;
    const waitingCount = tasks.filter((t) => t.status === "waiting").length;
    const errorCount = tasks.filter((t) => t.status === "error").length;
    const cancelledCount = tasks.filter((t) => t.status === "cancelled").length;
    const activeTasks = tasks.filter((t) => ACTIVE_STATUSES.has(t.status) || t.transferStatus === "uploading");

    const counted = tasks.filter((t) => t.status !== "cancelled");
    const progressPct = counted.length > 0
      ? Math.min(100, Math.round(counted.reduce((sum, t) => sum + taskPct(t), 0) / counted.length))
      : 0;

    const latestCreated = tasks.reduce((mx, t) => Math.max(mx, Number(t.createdAt) || 0), 0);

    batches.push({
      key: g.key,
      title: g.title,
      season: g.season,
      items: g.items,
      tasks,
      totalCount: tasks.length,
      completedCount,
      runningTasks,
      preparingCount,
      waitingCount,
      errorCount,
      cancelledCount,
      activeTasks,
      progressPct,
      isActive: activeTasks.length > 0,
      latestCreated,
    });
  }

  batches.sort((a, b) => {
    if (a.isActive !== b.isActive) return a.isActive ? -1 : 1;
    return b.latestCreated - a.latestCreated;
  });

  return { batches, batchedIds };
}

function renderClientQueue() {
  const area = $("#q-client-area");
  if (!area) return;
  if (!state.clientTasks.length) {
    area.innerHTML = "";
    return;
  }
  const hasDone = state.clientTasks.some((t) => t.status === "completed" || t.status === "cancelled");
  area.innerHTML = `
    <div class="section-label">
      <span>Cihaza Direkt İndirmeler · 0 MB Kota (${state.clientTasks.length})</span>
      ${hasDone ? `<button type="button" class="btn-ghost mono" style="font-size:10px;text-transform:uppercase;letter-spacing:0.06em;" data-client-clear="1">Temizle</button>` : ""}
    </div>
    ${state.clientTasks.map((ct) => {
      const pct = ct.status === "completed" ? 100 : (ct.total > 0 ? Math.min(100, Math.round((ct.completed / ct.total) * 100)) : 0);
      const stLabel = ct.status === "running"
        ? "Cihaza iniyor (0 MB sunucu)"
        : ct.status === "paused"
          ? "Duraklatıldı (kaydedildi)"
          : ct.status === "completed"
            ? "Cihaza indirildi"
            : ct.status === "cancelled"
              ? "İptal edildi"
              : "Hata";
      const canResume = (ct.status === "paused" || ct.status === "error") && ct.jobData;
      const dotCls = ct.status === "running" ? "running" : ct.status === "paused" ? "paused" : ct.status === "error" ? "error" : "completed";
      return `
        <div class="q-row">
          <div class="q-main">
            <div class="q-title">${esc(ct.outputName)}</div>
            <div class="q-meta">
              <span class="${ct.status === "error" ? "err" : ""}"><span class="status-dot ${dotCls}"></span>${esc(stLabel)}</span>
              ${ct.total > 0 ? `<span>·</span><span>${ct.completed} / ${ct.total} parça</span>` : ""}
              ${ct.bytes > 0 ? `<span>·</span><span>${fmtBytes(ct.bytes)}</span>` : ""}
              ${ct.status === "running" && ct.speedBps > 0 ? `<span>·</span><span>${fmtBytes(ct.speedBps)}/sn</span>` : ""}
              ${ct.status === "running" && ct.mode ? `<span>·</span><span>${esc(ct.mode)}</span>` : ""}
              ${ct.log ? `<span>·</span><span>${esc(ct.log)}</span>` : ""}
            </div>
            ${(ct.status === "running" || ct.status === "paused") ? `
              <div class="q-progress">
                <span class="line-track"><span class="line-fill" style="width:${pct}%"></span></span>
                <span class="mono" style="font-size:11px;min-width:34px;text-align:right;">%${pct}</span>
              </div>
            ` : ""}
          </div>
          <div class="q-actions">
            ${ct.status === "running" ? `<button type="button" class="btn btn-outline btn-sm" data-client-pause="${esc(ct.id)}">Duraklat</button><button type="button" class="btn btn-danger btn-sm" data-client-cancel="${esc(ct.id)}">İptal</button>` : ""}
            ${canResume ? `<button type="button" class="btn btn-solid btn-sm" data-client-resume="${esc(ct.id)}">Devam Et</button><button type="button" class="btn btn-danger btn-sm" data-client-cancel="${esc(ct.id)}">Sil</button>` : ""}
          </div>
        </div>
      `;
    }).join("")}
  `;
}

function renderQueue() {
  renderClientQueue();

  const visible = state.tasks.filter((t) => !(FINISHED_STATUSES.has(t.status) && t.transferStatus !== "uploading" && state.hiddenFinishedTaskIds.has(t.id)));
  const allActive = visible.filter((t) => ACTIVE_STATUSES.has(t.status) || t.transferStatus === "uploading");
  const allCancellable = visible.filter((t) => ACTIVE_STATUSES.has(t.status));
  const { batches, batchedIds } = buildQueueBatches(visible);

  const active = allActive.filter((t) => !batchedIds.has(t.id));
  const done = visible.filter((t) => FINISHED_STATUSES.has(t.status) && t.transferStatus !== "uploading" && !batchedIds.has(t.id));

  $("#q-active-count").textContent = allActive.length;
  const cancelAllBtn = $("#btn-cancel-all-queue");
  if (cancelAllBtn) {
    cancelAllBtn.classList.toggle("hidden", allCancellable.length === 0);
    cancelAllBtn.textContent = allCancellable.length > 0 ? `Tümünü İptal Et (${allCancellable.length})` : "Tümünü İptal Et";
  }

  const batchArea = $("#q-batch-area");
  if (batchArea) {
    if (!batches.length) {
      batchArea.innerHTML = "";
    } else {
      batchArea.innerHTML = `
        <div class="section-label">
          <span>Toplu Takip (${batches.length})</span>
          <span class="mono" style="font-size:10px;color:var(--ink-3);">Sezon özeti</span>
        </div>
        ${batches.map((b) => {
          const isOpen = state.expandedBatches.has(b.key);
          const cancellable = b.tasks.filter((t) => ACTIVE_STATUSES.has(t.status));
          const liveItems = b.items
            .filter((x) => x.task.status === "running" || x.task.status === "preparing" || x.task.transferStatus === "uploading")
            .slice(0, 4);
          const queuedWait = b.waitingCount + b.preparingCount;
          const sTitle = b.season === 0 ? `${b.title} · Film / Özel` : `${b.title} · Sezon ${b.season}`;
          return `
            <div class="batch-card" data-batch-key="${esc(b.key)}">
              <div class="batch-head">
                <div class="batch-title-wrap">
                  <div class="batch-title">${esc(sTitle)}</div>
                  <div class="batch-stats">
                    <span>Bitti: ${b.completedCount}/${b.totalCount}</span>
                    <span>·</span>
                    <span>İniyor: ${b.runningTasks.length}</span>
                    <span>·</span>
                    <span>Sırada: ${queuedWait}</span>
                    ${b.errorCount > 0 ? `<span>·</span><span class="err">Hata: ${b.errorCount}</span>` : ""}
                    ${b.cancelledCount > 0 ? `<span>·</span><span>İptal: ${b.cancelledCount}</span>` : ""}
                  </div>
                </div>
                <div class="batch-pct">%${b.progressPct}</div>
              </div>
              <div class="batch-bar"><div class="batch-bar-fill" style="width:${b.progressPct}%"></div></div>
              ${liveItems.length > 0 ? `
                <div class="batch-live">
                  ${liveItems.map(({ task, episode }) => {
                    const epTag = `E${String(episode).padStart(2, "0")}`;
                    const pct = taskPct(task);
                    const detail = task.transferStatus === "uploading"
                      ? "yükleniyor"
                      : task.status === "preparing"
                        ? "çözülüyor"
                        : task.total > 0
                          ? `%${pct}`
                          : `${task.completed} ${task.unit || "parça"}`;
                    return `<span class="batch-live-item">${epTag} ${esc(detail)}</span>`;
                  }).join("")}
                </div>
              ` : ""}
              <div class="batch-actions">
                <button type="button" class="btn btn-outline btn-sm" data-batch-toggle="${esc(b.key)}">${isOpen ? "Bölümleri Gizle" : `Bölümleri Göster (${b.totalCount})`}</button>
                ${cancellable.length > 0 ? `<button type="button" class="btn btn-danger btn-sm" data-batch-cancel="${esc(b.key)}">Grubu İptal Et (${cancellable.length})</button>` : ""}
              </div>
              ${isOpen ? `
                <div class="batch-eps">
                  ${b.items.map(({ task, episode }) => {
                    const pct = taskPct(task);
                    const unit = task.unit || "parça";
                    const canCancel = ACTIVE_STATUSES.has(task.status);
                    const isOk = task.status === "completed";
                    const fName = task.outputName || "";
                    const lastLog = Array.isArray(task.logs) && task.logs.length > 0 ? task.logs[task.logs.length - 1] : "";
                    return `
                      <div class="batch-ep-row">
                        <div style="min-width:0;">
                          <div class="batch-ep-title">${b.season === 0 ? `Özel / Film ${episode}` : `${b.season}. Sezon ${episode}. Bölüm`}</div>
                          <div class="q-meta">
                            <span class="${task.status === "error" ? "err" : ""}">${esc(statusLabel(task.status, task.transferStatus))}</span>
                            ${task.total > 0 ? `<span>·</span><span>${task.completed} / ${task.total} ${esc(unit)}</span>` : task.completed > 0 ? `<span>·</span><span>${task.completed} ${esc(unit)}</span>` : ""}
                            ${lastLog ? `<span>·</span><span>${esc(lastLog)}</span>` : ""}
                          </div>
                          ${ACTIVE_STATUSES.has(task.status) ? `
                            <div class="batch-ep-progress">
                              <span class="line-track"><span class="line-fill" style="width:${pct}%"></span></span>
                              <span class="mono" style="font-size:11px;min-width:34px;text-align:right;">%${pct}</span>
                            </div>
                          ` : ""}
                        </div>
                        <div class="q-actions">
                          ${canCancel ? `<button type="button" class="btn btn-danger btn-sm" data-cancel="${esc(task.id)}">İptal</button>` : ""}
                          ${isOk && fName ? `
                            <button type="button" class="btn btn-solid btn-sm" data-q-play="${esc(fName)}">İzle</button>
                            <a class="btn btn-outline btn-sm" href="/api/download-file?file=${encodeURIComponent(fName)}" download="${esc(fName)}">İndir</a>
                            ${task.transferUrl ? `<a class="btn btn-outline btn-sm" href="${esc(task.transferUrl)}" target="_blank" rel="noopener noreferrer">Link</a>` : ""}
                          ` : ""}
                        </div>
                      </div>
                    `;
                  }).join("")}
                </div>
              ` : ""}
            </div>
          `;
        }).join("")}
      `;
    }
  }

  const aEl = $("#q-active-list");
  if (!active.length) {
    if (allActive.length > 0) {
      aEl.innerHTML = `<div class="mono" style="font-size:11px;color:var(--ink-3);padding:16px 0;border-bottom:1px solid var(--line);">Tüm aktif görevler yukarıdaki Toplu Takip kartlarında gösteriliyor.</div>`;
    } else {
      aEl.innerHTML = `<div class="empty"><p>Şu an sunucuya inen bir dosya yok.</p><button type="button" class="btn btn-solid btn-sm" data-go-discover="1">Ara &amp; İndir</button></div>`;
    }
  } else {
    aEl.innerHTML = active.map((t) => {
      const pct = taskPct(t);
      const unit = t.unit || "parça";
      const lastLog = Array.isArray(t.logs) && t.logs.length > 0 ? t.logs[t.logs.length - 1] : "";
      const canCancel = ACTIVE_STATUSES.has(t.status);
      return `
        <div class="q-row">
          <div class="q-main">
            <div class="q-title">${esc(t.outputName || "Görev")}</div>
            <div class="q-meta">
              <span>${esc(statusLabel(t.status, t.transferStatus))}</span>
              ${t.total > 0 ? `<span>·</span><span>${t.completed} / ${t.total} ${esc(unit)}</span>` : t.completed > 0 ? `<span>·</span><span>${t.completed} ${esc(unit)}</span>` : ""}
              ${lastLog ? `<span>·</span><span>${esc(lastLog)}</span>` : ""}
            </div>
            <div class="q-progress">
              <span class="line-track"><span class="line-fill" style="width:${pct}%"></span></span>
              <span class="mono" style="font-size:11px;min-width:34px;text-align:right;">%${pct}</span>
            </div>
          </div>
          <div class="q-actions">
            ${canCancel ? `<button type="button" class="btn btn-danger btn-sm" data-cancel="${esc(t.id)}">İptal</button>` : ""}
          </div>
        </div>
      `;
    }).join("");
  }

  const dEl = $("#q-done-list");
  if (!done.length) {
    dEl.innerHTML = `<div class="empty"><p>Tamamlanan veya geçmiş tekil görev yok.</p></div>`;
  } else {
    dEl.innerHTML = done.map((t) => {
      const lastLog = Array.isArray(t.logs) && t.logs.length > 0 ? t.logs[t.logs.length - 1] : "";
      const isOk = t.status === "completed";
      const fName = t.outputName || "";
      return `
        <div class="q-row">
          <div class="q-main">
            <div class="q-title">${esc(fName || "Görev")}</div>
            <div class="q-meta">
              <span class="${t.status === "error" ? "err" : ""}">${esc(statusLabel(t.status, t.transferStatus))}</span>
              ${lastLog ? `<span>·</span><span>${esc(lastLog)}</span>` : ""}
            </div>
          </div>
          <div class="q-actions">
            ${isOk && fName ? `
              <button type="button" class="btn btn-solid btn-sm" data-q-play="${esc(fName)}">İzle</button>
              <a class="btn btn-outline btn-sm" href="/api/download-file?file=${encodeURIComponent(fName)}" download="${esc(fName)}">Cihaza İndir</a>
              ${t.transferUrl ? `<a class="btn btn-outline btn-sm" href="${esc(t.transferUrl)}" target="_blank" rel="noopener noreferrer">Link</a>` : ""}
            ` : ""}
          </div>
        </div>
      `;
    }).join("");
  }
}

function revokePlayerBlobs() {
  state.playerBlobUrls.forEach((u) => {
    try { URL.revokeObjectURL(u); } catch (_) {}
  });
  state.playerBlobUrls = [];
}

function closeModal() {
  state.modalSessionId++;
  state.openLibraryItemId = null;
  state.playerSessionId++;
  revokePlayerBlobs();
  const video = $("#xdown-video");
  if (video) {
    video.pause();
    video.removeAttribute("src");
    video.load();
  }
  $("#modal-root").innerHTML = "";
  if (!$("#confirm-root").innerHTML) {
    document.body.style.overflow = "";
  }
}

function openDrawer(label, bodyHtml, footHtml = "") {
  state.modalSessionId++;
  state.openLibraryItemId = null;
  $("#modal-root").innerHTML = `
    <div class="overlay" id="overlay-bg">
      <div class="drawer" role="dialog" aria-modal="true">
        <div class="drawer-head">
          <span>${esc(label)}</span>
          <button type="button" class="btn-ghost mono" id="drawer-close" style="font-size:11px;text-transform:uppercase;">Kapat</button>
        </div>
        <div class="drawer-body">${bodyHtml}</div>
        ${footHtml ? `<div class="drawer-foot">${footHtml}</div>` : ""}
      </div>
    </div>
  `;
  document.body.style.overflow = "hidden";
  $("#overlay-bg").onclick = (e) => {
    if (e.target.id === "overlay-bg") closeModal();
  };
  $("#drawer-close").onclick = closeModal;
  return state.modalSessionId;
}

function confirmDialog(message, confirmLabel = "Sil") {
  return new Promise((resolve) => {
    const root = $("#confirm-root");
    root.innerHTML = `
      <div class="overlay center" id="confirm-bg">
        <div class="confirm-box" role="dialog" aria-modal="true">
          <p>${esc(message)}</p>
          <div class="confirm-actions">
            <button type="button" class="btn btn-outline btn-sm" id="confirm-no">Vazgeç</button>
            <button type="button" class="btn btn-danger btn-sm" id="confirm-yes">${esc(confirmLabel)}</button>
          </div>
        </div>
      </div>
    `;
    document.body.style.overflow = "hidden";
    const done = (val) => {
      state.activeConfirmCancel = null;
      root.innerHTML = "";
      if (!$("#modal-root").innerHTML) document.body.style.overflow = "";
      resolve(val);
    };
    state.activeConfirmCancel = () => done(false);
    $("#confirm-bg").onclick = (e) => { if (e.target.id === "confirm-bg") done(false); };
    $("#confirm-no").onclick = () => done(false);
    $("#confirm-yes").onclick = () => done(true);
  });
}

async function startTransfer(fileName) {
  if (state.activeTransferJobs.has(fileName)) {
    toast("Bu dosya zaten yükleniyor.");
    return;
  }
  toast("Transfer yüklemesi başlatılıyor...", { ms: 2500 });
  const res = await apiUploadTransfer(fileName);
  if (!res || !res.success || !res.job) {
    toast((res && res.error) || "Transfer başlatılamadı.", { error: true });
    return;
  }
  const jobId = res.job.id;
  let misses = 0;
  const timer = setInterval(async () => {
    try {
      const st = await apiGetTransferStatus(jobId);
      if (!st || !st.success || !st.job) {
        misses++;
        if (misses >= 3) {
          clearInterval(timer);
          state.activeTransferJobs.delete(fileName);
          toast("Transfer durumu alınamadı (sunucu yeniden başlamış olabilir).", { error: true });
        }
        return;
      }
      misses = 0;
      if (st.job.status === "completed") {
        clearInterval(timer);
        state.activeTransferJobs.delete(fileName);
        if (st.job.url) {
          try { await navigator.clipboard.writeText(st.job.url); } catch (_) {}
          toast(`Link hazır ve kopyalandı: ${st.job.url}`, { ms: 6000 });
        }
        await refreshLibrary();
        if (state.openLibraryItemId) {
          const allEntries = buildLibraryEntries();
          const cur = allEntries.find((e) => e.id === state.openLibraryItemId);
          if (cur) openLibraryDrawer(cur);
        }
      } else if (st.job.status === "error") {
        clearInterval(timer);
        state.activeTransferJobs.delete(fileName);
        toast(`Transfer hatası: ${st.job.error || "Bilinmeyen hata"}`, { error: true });
      }
    } catch (_) {
      misses++;
      if (misses >= 3) {
        clearInterval(timer);
        state.activeTransferJobs.delete(fileName);
      }
    }
  }, 2000);
  state.activeTransferJobs.set(fileName, timer);
}

function subLangTag(s) {
  const l = String(s.lang || "").toLowerCase();
  if (l.startsWith("tr") || l === "tur") return "TR" + l.replace(/^(?:tr|tur)/, "");
  if (l.startsWith("en") || l === "eng") return "EN" + l.replace(/^(?:en|eng)/, "");
  return (s.label || s.lang || "SUB").toUpperCase();
}

function openLibraryDrawer(item) {
  const thumb = `/api/video-thumbnail?file=${encodeURIComponent(item.fileName)}`;
  const isSeries = item.type === "series";

  const seriesTrFiles = isSeries
    ? item.episodes
        .map((ep) => {
          const subs = Array.isArray(ep.subtitles) ? ep.subtitles : [];
          const tr = subs.find((s) => String(s.lang || "").toLowerCase().startsWith("tr"));
          return tr ? tr.file : null;
        })
        .filter(Boolean)
    : [];
  const seriesAnySub = isSeries && item.episodes.some((ep) => Array.isArray(ep.subtitles) && ep.subtitles.length > 0);
  const movieSubs = !isSeries && Array.isArray(item.subtitles) ? item.subtitles : [];
  const zipBase = `${safeOutputName(item.title).replace(/\.mp4$/i, "")}_TR_SRT.zip`;

  openDrawer(
    isSeries ? "Dizi / Anime · Sunucuda Kayıtlı" : "Film · Sunucuda Kayıtlı",
    `
      <div class="drawer-hero">
        <div class="drawer-poster">${posterImg(thumb, item.title, isSeries ? `${item.episodes.length} bölüm` : "")}</div>
        <div>
          <h2 class="drawer-title">${esc(item.title)}</h2>
          <div class="drawer-meta">${esc(item.subLine)}</div>
        </div>
      </div>

      <div class="drawer-grid-2">
        <button type="button" class="btn btn-solid" id="ld-play">Tarayıcıda İzle</button>
        <a class="btn btn-outline" href="/api/download-file?file=${encodeURIComponent(item.fileName)}" download="${esc(item.fileName)}">${isSeries ? `Bölüm ${item.targetEpisode ? item.targetEpisode.episode : 1} İndir` : "Cihaza İndir"}</a>
        ${isSeries && seriesTrFiles.length > 0 ? `
          <a class="btn btn-outline" style="grid-column:1 / -1;" id="ld-dl-all-subs" href="${esc(subtitlesZipUrl(seriesTrFiles, zipBase, 0))}" download="${esc(zipBase)}">Tüm TR Altyazıları İndir (.zip · ${seriesTrFiles.length} SRT)</a>
        ` : ""}
        ${!isSeries ? `
          <button type="button" class="btn btn-outline" id="ld-link">${item.transferUrl ? "Linki Kopyala" : "Transfer Linki"}</button>
          <button type="button" class="btn btn-outline" id="ld-watch">${item.watched ? "İzlenmedi Yap" : "İzlendi İşaretle"}</button>
        ` : ""}
      </div>

      ${(seriesAnySub || movieSubs.length > 0) ? `
        <div class="sub-offset-row">
          <span>VLC uyumlu .srt (video adıyla birebir)</span>
          <label class="sub-offset-ctrl">
            <span>Kaydır (sn):</span>
            <input type="number" step="0.5" value="0" id="ld-sub-offset" class="sub-offset-input" />
          </label>
        </div>
      ` : ""}

      ${!isSeries && movieSubs.length > 0 ? `
        <div id="ld-movie-subs">
          <div class="mono" style="font-size:10px;text-transform:uppercase;letter-spacing:0.08em;color:var(--ink-3);margin-bottom:8px;">Altyazı Dosyaları (.srt)</div>
          <div style="display:flex;gap:8px;flex-wrap:wrap;">
            ${movieSubs.map((s) => `
              <a class="btn btn-outline btn-sm" data-sub-file="${esc(s.file)}" href="${esc(subtitleDownloadUrl(s.file, { format: "srt", matchVideo: true, offset: 0 }))}">${esc(subLangTag(s))} (.srt)</a>
            `).join("")}
          </div>
        </div>
      ` : ""}

      ${isSeries ? `
        <div>
          <div class="mono" style="font-size:10px;text-transform:uppercase;letter-spacing:0.08em;color:var(--ink-3);margin-bottom:8px;">Bölümler (${item.episodes.length})</div>
          <div class="ep-list">
            ${item.episodes.map((ep) => {
              const ws = getWatchState(ep.name);
              const tUrl = (ep.transfer && ep.transfer.url) || "";
              const subs = Array.isArray(ep.subtitles) ? ep.subtitles : [];
              return `
                <div class="ep-row">
                  <div class="ep-left">
                    <div style="min-width:0;">
                      <div class="ep-name">${esc(ep.epLabel)}</div>
                      <div class="ep-sub">${fmtBytes(ep.size)}${ws.watched ? " · İzlendi" : ws.pct > 0 ? ` · %${ws.pct}` : ""}${tUrl ? " · Link" : ""}</div>
                      ${subs.length > 0 ? `
                        <div class="ep-sub-links">
                          ${subs.map((s) => `
                            <a class="ep-sub-btn" data-sub-file="${esc(s.file)}" href="${esc(subtitleDownloadUrl(s.file, { format: "srt", matchVideo: true, offset: 0 }))}">Altyazı ${esc(subLangTag(s))} (.srt)</a>
                          `).join("")}
                        </div>
                      ` : ""}
                    </div>
                  </div>
                  <div class="ep-actions">
                    <a class="action-link muted" href="/api/download-file?file=${encodeURIComponent(ep.name)}" download="${esc(ep.name)}">İndir</a>
                    <button type="button" class="action-link muted" data-ep-link="${esc(ep.name)}" data-ep-url="${esc(tUrl)}">${tUrl ? "Link" : "Yükle"}</button>
                    <button type="button" class="action-link" data-ep-play="${esc(ep.name)}">İzle</button>
                    <button type="button" class="action-link muted" style="color:var(--danger);" data-ep-del="${esc(ep.name)}">Sil</button>
                  </div>
                </div>
              `;
            }).join("")}
          </div>
        </div>
      ` : ""}
    `,
    `<button type="button" class="btn btn-danger" id="ld-del">${isSeries ? "Tüm Diziyi Sil" : "Sunucudan Sil"}</button><button type="button" class="btn btn-outline" id="ld-close">Kapat</button>`
  );
  state.openLibraryItemId = item.id;

  $("#ld-close").onclick = closeModal;
  $("#ld-play").onclick = () => openPlayer(item.fileName, isSeries ? item.seriesKey : null);

  const offsetInput = $("#ld-sub-offset");
  if (offsetInput) {
    offsetInput.addEventListener("input", () => {
      const off = Number.parseFloat(offsetInput.value) || 0;
      $$("[data-sub-file]").forEach((a) => {
        a.href = subtitleDownloadUrl(a.dataset.subFile, { format: "srt", matchVideo: true, offset: off });
      });
      const zipBtn = $("#ld-dl-all-subs");
      if (zipBtn && seriesTrFiles.length > 0) {
        zipBtn.href = subtitlesZipUrl(seriesTrFiles, zipBase, off);
      }
    });
  }

  const linkBtn = $("#ld-link");
  if (linkBtn) {
    linkBtn.onclick = async () => {
      if (item.transferUrl) {
        try { await navigator.clipboard.writeText(item.transferUrl); } catch (_) {}
        toast(`Link kopyalandı: ${item.transferUrl}`);
        window.open(item.transferUrl, "_blank", "noopener,noreferrer");
      } else {
        closeModal();
        startTransfer(item.fileName);
      }
    };
  }

  const watchBtn = $("#ld-watch");
  if (watchBtn) {
    watchBtn.onclick = () => {
      const ws = getWatchState(item.fileName);
      if (ws.watched) {
        lsSet(`playback_pos_${item.fileName}`, "0");
      } else {
        lsSet(`playback_dur_${item.fileName}`, String(ws.dur || 100));
        lsSet(`playback_pos_${item.fileName}`, String(ws.dur || 100));
      }
      closeModal();
      renderLibrary();
    };
  }

  $("#ld-del").onclick = async () => {
    const ok = await confirmDialog(
      isSeries
        ? `"${item.title}" dizisine ait ${item.episodes.length} bölüm sunucudan kalıcı olarak silinsin mi?`
        : `"${item.title}" dosyası sunucudan kalıcı olarak silinsin mi?`
    );
    if (!ok) return;
    const res = isSeries
      ? await apiDeleteSeries(item.episodes.map((e) => e.name))
      : await apiDeleteFile(item.fileName);
    if (res && res.success) {
      closeModal();
      toast("Sunucudan silindi.");
      refreshLibrary();
    } else {
      toast((res && res.error) || "Silme başarısız.", { error: true });
    }
  };

  $$("[data-ep-play]").forEach((b) => {
    b.onclick = () => openPlayer(b.dataset.epPlay, item.seriesKey);
  });
  $$("[data-ep-link]").forEach((b) => {
    b.onclick = async () => {
      const url = b.dataset.epUrl;
      if (url) {
        try { await navigator.clipboard.writeText(url); } catch (_) {}
        toast(`Link kopyalandı: ${url}`);
        window.open(url, "_blank", "noopener,noreferrer");
      } else {
        startTransfer(b.dataset.epLink);
      }
    };
  });
  $$("[data-ep-del]").forEach((b) => {
    b.onclick = async () => {
      const name = b.dataset.epDel;
      const ok = await confirmDialog(`"${name}" sunucudan kalıcı olarak silinsin mi?`);
      if (!ok) return;
      const res = await apiDeleteFile(name);
      if (res && res.success) {
        toast("Bölüm silindi.");
        closeModal();
        refreshLibrary();
      } else {
        toast((res && res.error) || "Silme başarısız.", { error: true });
      }
    };
  });
}

async function launchClientHlsTask({ jobId = "", outputName, segments, suggestion, hasInitSegment = false, referer }) {
  const relayUrl = normalizeRelayBase(state.settings && state.settings.relayUrl);
  const relayToken = (state.settings && state.settings.relayToken ? String(state.settings.relayToken) : "").trim();
  if (!relayUrl) {
    toast("Önce Ayarlar → Sıfır Kota & Relay bölümüne Cloudflare Worker URL gir.", {
      error: true,
      action: "Ayarlara Git",
      onAction: () => switchTab("settings"),
      ms: 6000,
    });
    return false;
  }
  const id = jobId || `cli_${Date.now()}_${Math.random().toString(36).slice(2, 7)}`;
  const ctrl = new AbortController();
  const jobData = { id, outputName, segments, suggestion, hasInitSegment: Boolean(hasInitSegment), referer };
  let task = state.clientTasks.find((t) => t.id === id);
  if (task) {
    task.status = "running";
    task.log = "Kaldığı yerden devam ediyor...";
    task.jobData = jobData;
  } else {
    task = {
      id,
      outputName,
      completed: 0,
      total: segments.length,
      bytes: 0,
      status: "running",
      log: "Cloudflare Relay ile cihaza iniyor...",
      jobData,
    };
    state.clientTasks.unshift(task);
  }
  state.clientAborts.set(id, ctrl);
  renderChrome();
  if (state.tab === "queue") renderQueue();
  toast(jobId ? `Kaldığı yerden devam ediyor: ${outputName}` : `Cihaza direkt indirme başladı (0 MB kota): ${outputName}`, {
    action: "Kuyruğu Gör",
    onAction: () => switchTab("queue"),
  });

  let lastUiUpdate = 0;
  const dlPromise = startClientHlsDownload({
    jobId: id,
    outputName,
    segments,
    suggestion,
    hasInitSegment: Boolean(hasInitSegment),
    referer,
    relayUrl,
    relayToken,
    concurrency: Number(state.settings && state.settings.maxConcurrency) || 16,
    signal: ctrl.signal,
    onProgress: (p) => {
      if (task.status !== "running") return;
      task.completed = p.completed;
      task.total = p.total;
      task.bytes = p.bytes;
      if (typeof p.speedBps === "number") task.speedBps = p.speedBps;
      if (p.mode) task.mode = p.mode;
      if (p.status) task.status = p.status;
      if (p.log) task.log = p.log;
      const now = Date.now();
      if (p.status === "completed" || p.completed === p.total || now - lastUiUpdate >= 250) {
        lastUiUpdate = now;
        renderChrome();
        if (state.tab === "queue") renderQueue();
      }
    },
  })
    .then((res) => {
      state.clientAborts.delete(id);
      if (task.status !== "running" && task.status !== "completed") return;
      task.status = "completed";
      task.jobData = null;
      task.log = `Tamamlandı: ${res.finalName} (${fmtBytes(res.bytes)}) · 0 MB kota`;
      renderChrome();
      if (state.tab === "queue") renderQueue();
      toast(`İndirme tamamlandı (0 MB sunucu kotası): ${res.finalName}`, { ms: 5500 });
    })
    .catch((err) => {
      state.clientAborts.delete(id);
      if (err && err.name === "AbortError") {
        if (task.status === "paused") {
          task.log = "Duraklatıldı · İlerleme cihaza kaydedildi.";
        } else if (task.status !== "cancelled") {
          task.status = "paused";
          task.log = "Duraklatıldı · Devam edebilirsin.";
        }
      } else {
        task.status = "error";
        task.log = (err && err.message) || "Direkt indirme hatası.";
        toast(`Direkt indirme hatası: ${task.log}`, { error: true, ms: 6000 });
      }
      renderChrome();
      if (state.tab === "queue") renderQueue();
    })
    .finally(() => {
      if (state.clientPromises.get(id) === dlPromise) {
        state.clientPromises.delete(id);
      }
    });
  state.clientPromises.set(id, dlPromise);
  return true;
}

function triggerDirectUrlDownload(url, downloadName, referer = "") {
  const relayUrl = normalizeRelayBase(state.settings && state.settings.relayUrl);
  const relayToken = (state.settings && state.settings.relayToken ? String(state.settings.relayToken) : "").trim();
  if (relayUrl) {
    const proxied = buildRelayUrl(relayUrl, relayToken, url, referer || "", downloadName);
    const a = document.createElement("a");
    a.href = proxied;
    a.download = downloadName;
    a.rel = "noopener noreferrer";
    document.body.appendChild(a);
    a.click();
    a.remove();
    toast(`0 MB sunucu kotasıyla indirme başlatıldı: ${downloadName}`, { ms: 4500 });
  } else {
    window.open(url, "_blank", "noopener,noreferrer");
    toast("MP4 doğrudan CDN'den açıldı (0 MB sunucu kotası). Dosya adıyla otomatik indirmek için Ayarlar → Relay ekleyebilirsin.", { ms: 6000 });
  }
}

function openDirectPlayer({ title, url, downloadUrl, downloadName, referer = "" }) {
  const sessionId = ++state.playerSessionId;
  state.modalSessionId++;
  state.openLibraryItemId = null;
  revokePlayerBlobs();
  const defaultSpeed = (state.settings && Number(state.settings.defaultPlaybackSpeed)) || 1;
  $("#modal-root").innerHTML = `
    <div class="player-overlay" role="dialog" aria-modal="true">
      <div class="player-top">
        <div class="player-title">${esc(title)} <span class="mono" style="font-size:11px;color:#9a9a95;font-weight:400;">· 0 MB Sunucu Kotası</span></div>
        <button type="button" class="player-btn" id="p-close">Kapat</button>
      </div>
      <div class="player-stage">
        <video id="xdown-video" playsinline preload="metadata" controls referrerpolicy="no-referrer"></video>
        <div class="player-loading" id="p-loading">Doğrudan kaynaktan yükleniyor (0 MB sunucu kotası)...</div>
      </div>
      <div class="player-controls">
        <div class="player-bar">
          <div class="player-grp">
            <button type="button" class="player-btn" id="p-back">-10 sn</button>
            <button type="button" class="player-btn" id="p-fwd">+10 sn</button>
            <select id="p-speed" class="player-select" title="Oynatma Hızı">
              ${[0.5, 0.75, 1, 1.25, 1.5, 2].map((s) => `<option value="${s}" ${s === defaultSpeed ? "selected" : ""}>${s}x</option>`).join("")}
            </select>
          </div>
          <div class="player-grp">
            <button type="button" class="player-btn" id="p-direct-dl">Cihaza İndir (0 MB)</button>
          </div>
        </div>
      </div>
    </div>
  `;
  document.body.style.overflow = "hidden";

  const video = $("#xdown-video");
  const loading = $("#p-loading");
  $("#p-close").onclick = () => closeModal();
  $("#p-back").onclick = () => { video.currentTime = Math.max(0, (video.currentTime || 0) - 10); };
  $("#p-fwd").onclick = () => {
    const dur = Number.isFinite(video.duration) && video.duration > 0 ? video.duration : Infinity;
    video.currentTime = Math.min(dur, (video.currentTime || 0) + 10);
  };
  $("#p-speed").onchange = (e) => { video.playbackRate = Number(e.target.value) || 1; };
  $("#p-direct-dl").onclick = () => triggerDirectUrlDownload(downloadUrl || url, downloadName || "video.mp4", referer);

  video.src = url;
  video.playbackRate = defaultSpeed;
  video.addEventListener("loadedmetadata", () => {
    if (sessionId !== state.playerSessionId) return;
    loading.classList.add("hidden");
    video.play().catch(() => {});
  });
  video.addEventListener("error", () => {
    if (sessionId !== state.playerSessionId || !video.getAttribute("src")) return;
    loading.textContent = "Doğrudan oynatılamadı. Cihaza İndir (0 MB) ile açabilirsin.";
    loading.classList.remove("hidden");
  });
}

async function openMovieDrawer(film) {
  const myModal = openDrawer(
    "Film · İndir",
    `
      <div class="drawer-hero">
        <div class="drawer-poster">${posterImg(film.poster, film.title, film.year || "")}</div>
        <div>
          <h2 class="drawer-title">${esc(film.title)}</h2>
          <div class="drawer-meta">${esc(film.year || "")}${film.rating ? ` · ★ ${esc(film.rating)}` : ""}</div>
        </div>
      </div>
      <div id="movie-source-area" class="mono" style="font-size:12px;color:var(--ink-2);">Kaynaklar kontrol ediliyor...</div>
    `,
    `<button type="button" class="btn btn-outline" id="md-direct" disabled>Cihaza (0 MB)</button><button type="button" class="btn btn-solid" id="md-go" disabled>Sunucuya İndir</button>`
  );

  const srcArea = $("#movie-source-area");
  const goBtn = $("#md-go");
  const directBtn = $("#md-direct");

  const playerData = await apiExtractPlayer(film.url);
  if (myModal !== state.modalSessionId) return;
  if (!playerData || !playerData.success) {
    srcArea.innerHTML = `<span style="color:var(--danger);">${esc((playerData && playerData.error) || "Kaynak bulunamadı.")}</span>`;
    return;
  }

  const langs = Array.isArray(playerData.languages) && playerData.languages.length > 0
    ? playerData.languages
    : [{ key: playerData.partKey || "", name: "Varsayılan" }];

  srcArea.innerHTML = `
    <div class="drawer-grid-2" style="gap:12px;font-family:var(--font-ui);">
      <div class="field">
        <label for="md-lang">Dil / Yayın</label>
        <select id="md-lang">
          ${langs.map((l) => `<option value="${esc(l.key)}">${esc(l.name || l.label || "Varsayılan")}</option>`).join("")}
        </select>
      </div>
      <div class="field">
        <label for="md-player">Oynatıcı</label>
        <select id="md-player"></select>
      </div>
    </div>
    <div id="md-status" class="mono" style="font-size:11px;color:var(--ink-2);margin-top:10px;"></div>
  `;

  const langSel = $("#md-lang");
  const playerSel = $("#md-player");
  const statusEl = $("#md-status");

  const fillPlayers = () => {
    const key = langSel.value;
    const list = (playerData.sources && playerData.sources[key]) ||
      (playerData.sources && Object.values(playerData.sources)[0]) ||
      ["SetPlay"];
    playerSel.innerHTML = list.map((p) => `<option value="${esc(p)}">${esc(p)}</option>`).join("");
  };
  langSel.onchange = fillPlayers;
  fillPlayers();
  goBtn.disabled = false;
  directBtn.disabled = false;

  const resolveMovieStream = async () => {
    statusEl.textContent = "Yayın akışı çözülüyor...";
    const sData = await apiExtractStream(
      playerData.postId,
      playerData.nonce,
      playerSel.value,
      film.url,
      langSel.value,
      playerData.ajaxUrl || ""
    );
    if (myModal !== state.modalSessionId) return null;
    if (!sData || !sData.success) throw new Error((sData && sData.error) || "Akış alınamadı.");

    statusEl.textContent = "Parçalar ve boyut analiz ediliyor...";
    const aData = await apiAnalyze(sData.manifestUrl, sData.streamReferer, null, {
      sp: sData.sp || null,
      spT: sData.spT || null,
    });
    if (myModal !== state.modalSessionId) return null;
    if (!aData || !aData.success) throw new Error((aData && aData.error) || "Analiz başarısız.");
    return { sData, aData };
  };

  directBtn.onclick = async () => {
    const relayUrl = normalizeRelayBase(state.settings && state.settings.relayUrl);
    if (!relayUrl) {
      toast("0 MB film indirmek için Ayarlar → Sıfır Kota & Relay alanına Cloudflare Worker URL gir.", {
        error: true,
        action: "Ayarlara Git",
        onAction: () => { closeModal(); switchTab("settings"); },
        ms: 6000,
      });
      return;
    }
    directBtn.disabled = true;
    goBtn.disabled = true;
    directBtn.textContent = "Hazırlanıyor...";
    try {
      const resolved = await resolveMovieStream();
      if (!resolved) return;
      const { sData, aData } = resolved;
      const audioSegs = Array.isArray(aData.audioSegments) ? aData.audioSegments : [];
      if (audioSegs.length > 0) {
        statusEl.innerHTML = `<span style="color:var(--danger);">Bu kaynakta ses ve görüntü ayrı akışlarda (muxing gerekir). Sunucuya İndir seçeneğini kullan.</span>`;
        directBtn.disabled = false;
        goBtn.disabled = false;
        directBtn.textContent = "Cihaza (0 MB)";
        return;
      }
      const outputName = safeOutputName(film.title);
      const ok = await launchClientHlsTask({
        outputName,
        segments: aData.segments,
        suggestion: aData.suggestion || { method: "none" },
        hasInitSegment: Boolean(aData.hasInitSegment),
        referer: sData.streamReferer,
      });
      if (ok) {
        closeModal();
        switchTab("queue");
      }
    } catch (err) {
      if (myModal !== state.modalSessionId) return;
      statusEl.innerHTML = `<span style="color:var(--danger);">${esc(err.message)}</span>`;
      directBtn.disabled = false;
      goBtn.disabled = false;
      directBtn.textContent = "Cihaza (0 MB)";
    }
  };

  goBtn.onclick = async () => {
    goBtn.disabled = true;
    directBtn.disabled = true;
    goBtn.textContent = "Hazırlanıyor...";
    try {
      const resolved = await resolveMovieStream();
      if (!resolved) return;
      const { sData, aData } = resolved;
      const outputName = safeOutputName(film.title);
      const sug = aData.suggestion || { method: "none" };
      const audioSegs = Array.isArray(aData.audioSegments) ? aData.audioSegments : [];
      const audioSug = aData.audioSuggestion || { method: "none" };

      const dlRes = await apiDownload({
        urls: aData.segments,
        method: sug.method || "none",
        key: sug.key || "",
        iv: sug.iv || "",
        stripBytes: sug.stripBytes || 0,
        mediaSequence: sug.mediaSequence || aData.mediaSequence || 0,
        hasInitSegment: Boolean(aData.hasInitSegment),
        audioUrls: audioSegs,
        audioMethod: audioSug.method || "none",
        audioKey: audioSug.key || "",
        audioIv: audioSug.iv || "",
        audioStripBytes: audioSug.stripBytes || 0,
        audioMediaSequence: audioSug.mediaSequence || aData.audioMediaSequence || 0,
        audioHasInitSegment: Boolean(aData.audioHasInitSegment),
        outputName,
        referer: sData.streamReferer,
        subtitles: Array.isArray(sData.subtitles) ? sData.subtitles : [],
      });
      if (myModal !== state.modalSessionId) return;
      if (!dlRes || !dlRes.success) throw new Error((dlRes && dlRes.error) || "İndirme başlatılamadı.");

      closeModal();
      const sizeTxt = aData.estimatedSize && aData.estimatedSize.bytes ? ` (~${fmtBytes(aData.estimatedSize.bytes)})` : "";
      toast(`Sunucuya indirme başlatıldı: ${film.title}${sizeTxt}`, {
        action: "Kuyruğu Gör",
        onAction: () => switchTab("queue"),
      });
      refreshQueue();
    } catch (err) {
      if (myModal !== state.modalSessionId) return;
      statusEl.innerHTML = `<span style="color:var(--danger);">${esc(err.message)}</span>`;
      goBtn.disabled = false;
      directBtn.disabled = false;
      goBtn.textContent = "Sunucuya İndir";
    }
  };
}

async function openSeriesDrawer(series) {
  const isAnime = series.type === "anime";
  const myModal = openDrawer(
    isAnime ? "Anime · Gömülü Türkçe Altyazı" : "Dizi · İndir",
    `
      <div class="drawer-hero">
        <div class="drawer-poster">${posterImg(series.poster, series.title, series.year || "")}</div>
        <div>
          <h2 class="drawer-title">${esc(series.title)}</h2>
          <div class="drawer-meta">${esc(series.year || "")}${series.rating ? ` · ★ ${esc(series.rating)}` : ""}${isAnime ? " · AnimePlease" : ""}</div>
        </div>
      </div>
      <div id="series-area" class="mono" style="font-size:12px;color:var(--ink-2);">Sezonlar yükleniyor...</div>
    `,
    `<button type="button" class="btn btn-outline" id="sd-direct" disabled>Cihaza (0 MB)</button><button type="button" class="btn btn-solid" id="sd-all" disabled>Sunucuya İndir</button>`
  );

  const area = $("#series-area");
  const btnDirect = $("#sd-direct");
  const btnAll = $("#sd-all");

  const detail = await apiGetSeriesDetail(series.url);
  if (myModal !== state.modalSessionId) return;
  if (!detail || !detail.success || !Array.isArray(detail.seasons) || detail.seasons.length === 0) {
    area.innerHTML = `<span style="color:var(--danger);">${esc((detail && detail.error) || "Sezon bulunamadı.")}</span>`;
    return;
  }

  let activeSeasonIdx = 0;
  let seasonGen = 0;

  const formatEpFileName = (ep) => {
    if (ep.season === 0 && ep.episode === 1 && String(ep.url || "").includes("episode_type=movie")) {
      return safeOutputName(series.title);
    }
    return safeOutputName(`${series.title} - S${String(ep.season).padStart(2, "0")}E${String(ep.episode).padStart(2, "0")}`);
  };

  const renderSeason = async () => {
    const myGen = ++seasonGen;
    let streams = [];
    btnDirect.disabled = true;
    btnAll.disabled = true;
    const seasonObj = detail.seasons[activeSeasonIdx];
    const eps = seasonObj.episodes || [];
    const seasonLabel = (s) => (s.season === 0 ? "Film / Özel" : `Sezon ${s.season}`);

    area.innerHTML = `
      <div style="font-family:var(--font-ui);display:flex;flex-direction:column;gap:14px;">
        <div class="tabs-inline" style="border-bottom:1px solid var(--line);padding-bottom:10px;">
          ${detail.seasons.map((s, i) => `<button type="button" class="tab-text ${i === activeSeasonIdx ? "active" : ""}" data-sidx="${i}">${esc(seasonLabel(s))}</button>`).join("")}
        </div>
        <div id="sd-opts" class="drawer-grid-2" style="gap:12px;">
          <div class="field"><label for="sd-lang">${isAnime ? "Fansub / Yayın" : "Yayın"}</label><select id="sd-lang"><option value="">Yükleniyor...</option></select></div>
          <div class="field"><label for="sd-qual">Kalite</label><select id="sd-qual"><option value="">Yükleniyor...</option></select></div>
        </div>
        <div id="sd-badge"></div>
        <div id="sd-direct-links"></div>
        <div style="display:flex;justify-content:space-between;align-items:center;">
          <span class="mono" style="font-size:11px;color:var(--ink-2);">${eps.length} bölüm</span>
          <button type="button" class="btn-ghost mono" style="font-size:11px;" id="sd-toggle-all">Tümünü Seç / Bırak</button>
        </div>
        <div class="ep-list">
          ${eps.map((ep, idx) => {
            const epTitle = ep.season === 0 ? (ep.name || "Film / Özel") : `${ep.season}. Sezon ${ep.episode}. Bölüm`;
            return `
              <div class="ep-row">
                <label class="ep-left" style="cursor:pointer;">
                  <input type="checkbox" class="sd-cb" data-url="${esc(ep.url)}" checked />
                  <div style="min-width:0;">
                    <div class="ep-name">${esc(epTitle)}</div>
                    ${ep.season !== 0 && ep.name ? `<div class="ep-sub">${esc(ep.name)}</div>` : ""}
                  </div>
                </label>
                <div class="ep-quick-actions">
                  ${isAnime ? `<button type="button" class="ep-sub-btn" data-ep-watch="${idx}">İzle</button>` : ""}
                  <button type="button" class="ep-sub-btn" data-ep-direct="${idx}">0 MB İndir</button>
                  <button type="button" class="ep-sub-btn solid" data-ep-server="${idx}">Sunucuya</button>
                </div>
              </div>
            `;
          }).join("")}
        </div>
      </div>
    `;

    $$("[data-sidx]", area).forEach((b) => {
      b.onclick = () => {
        activeSeasonIdx = Number(b.dataset.sidx);
        renderSeason();
      };
    });

    const updateFooterCounts = () => {
      const checkedCount = $$(".sd-cb:checked", area).length;
      btnDirect.textContent = checkedCount > 0 ? `Cihaza 0 MB (${checkedCount})` : "Cihaza (0 MB)";
      btnAll.textContent = checkedCount > 0 ? `Sunucuya (${checkedCount})` : "Sunucuya İndir";
      btnDirect.disabled = checkedCount === 0;
      btnAll.disabled = checkedCount === 0;
    };

    $$(".sd-cb", area).forEach((cb) => {
      cb.onchange = updateFooterCounts;
    });

    $("#sd-toggle-all").onclick = () => {
      const cbs = $$(".sd-cb", area);
      const allChecked = cbs.every((c) => c.checked);
      cbs.forEach((c) => { c.checked = !allChecked; });
      updateFooterCounts();
    };

    const langSel = $("#sd-lang");
    const qualSel = $("#sd-qual");
    const badgeEl = $("#sd-badge");
    const directLinksEl = $("#sd-direct-links");

    const pickStreamAndQuality = (streamList, preferredLang, preferredQual) => {
      if (!Array.isArray(streamList) || !streamList.length) return null;
      let st = streamList[0];
      if (preferredLang) {
        const wl = preferredLang.toLowerCase();
        const base = wl.split("·")[0].trim();
        st = streamList.find((x) => x.name.toLowerCase() === wl)
          || streamList.find((x) => x.name.toLowerCase().includes(wl))
          || (base ? streamList.find((x) => x.name.toLowerCase().includes(base)) : null)
          || streamList[0];
      }
      const qs = (st && st.qualities) || [];
      let q = qs[0] || null;
      if (preferredQual && qs.length) {
        q = qs.find((x) => x.resolution === preferredQual) || qs[0];
      }
      return q ? { stream: st, quality: q } : null;
    };

    const updateBadge = () => {
      const picked = pickStreamAndQuality(streams, langSel.value, qualSel.value);
      if (!picked) {
        badgeEl.innerHTML = "";
        return;
      }
      const { stream, quality } = picked;
      const isMp4 = Boolean(quality.directMp4) || String(quality.m3u8Url || "").split("?")[0].toLowerCase().endsWith(".mp4");
      if (stream.hardsub && isMp4) {
        badgeEl.innerHTML = `<div class="badge-mono">Gömülü Türkçe Altyazı · Direkt MP4 · 0 MB Sunucu Kotası Destekli</div>`;
      } else if (isMp4) {
        badgeEl.innerHTML = `<div class="badge-mono">Direkt MP4 · 0 MB Sunucu Kotası Destekli</div>`;
      } else if (stream.subtitles && stream.subtitles.length > 0) {
        badgeEl.innerHTML = `<div class="badge-mono">Harici Altyazı (HLS) · Gömülü fansub bulunmayan içerik</div>`;
      } else {
        badgeEl.innerHTML = "";
      }
    };

    const populateQuals = () => {
      const st = streams.find((s) => s.name === langSel.value) || streams[0];
      const qs = (st && st.qualities) || [];
      qualSel.innerHTML = qs.length
        ? qs.map((q) => `<option value="${esc(q.resolution)}">${esc(q.resolution)}${q.directMp4 ? " (MP4)" : ""}</option>`).join("")
        : `<option value="">En iyi</option>`;
      updateBadge();
    };

    const resolveEpisodeChoice = async (ep) => {
      const info = await apiExtractSeriesVideo(ep.url);
      if (!info || !info.success || !Array.isArray(info.streams) || !info.streams.length) {
        throw new Error((info && info.error) || "Bölüm akışı bulunamadı.");
      }
      const picked = pickStreamAndQuality(info.streams, langSel.value, qualSel.value);
      if (!picked) throw new Error("Uygun kalite bulunamadı.");
      const isMp4 = Boolean(picked.quality.directMp4) || String(picked.quality.m3u8Url || "").split("?")[0].toLowerCase().endsWith(".mp4");
      return { ...picked, isMp4 };
    };

    $$("[data-ep-watch]", area).forEach((btn) => {
      btn.onclick = async () => {
        const ep = eps[Number(btn.dataset.epWatch)];
        if (!ep) return;
        const old = btn.textContent;
        btn.disabled = true;
        btn.textContent = "...";
        try {
          const picked = await resolveEpisodeChoice(ep);
          if (myModal !== state.modalSessionId) return;
          if (!picked.isMp4) {
            toast("Bu kaynak HLS akışıdır; doğrudan izlemek yerine 'İndir (0 MB)' veya 'Sunucuya İndir' kullan.", { error: true, ms: 5000 });
            return;
          }
          const dlName = formatEpFileName(ep);
          const epTitle = ep.season === 0 ? series.title : `${series.title} · S${String(ep.season).padStart(2, "0")}E${String(ep.episode).padStart(2, "0")}`;
          openDirectPlayer({
            title: epTitle,
            url: picked.quality.m3u8Url,
            downloadUrl: picked.quality.m3u8Url,
            downloadName: dlName,
            referer: picked.quality.referer || "",
          });
        } catch (err) {
          toast(err.message || "Bölüm açılamadı.", { error: true });
        } finally {
          if (btn.isConnected) {
            btn.disabled = false;
            btn.textContent = old;
          }
        }
      };
    });

    $$("[data-ep-direct]", area).forEach((btn) => {
      btn.onclick = async () => {
        const ep = eps[Number(btn.dataset.epDirect)];
        if (!ep) return;
        const old = btn.textContent;
        btn.disabled = true;
        btn.textContent = "...";
        try {
          const picked = await resolveEpisodeChoice(ep);
          if (myModal !== state.modalSessionId) return;
          const dlName = formatEpFileName(ep);
          if (picked.isMp4) {
            triggerDirectUrlDownload(picked.quality.m3u8Url, dlName, picked.quality.referer || "");
          } else {
            const relayUrl = normalizeRelayBase(state.settings && state.settings.relayUrl);
            if (!relayUrl) {
              toast("HLS bölümü 0 MB indirmek için Ayarlar → Sıfır Kota & Relay ekle.", {
                error: true,
                action: "Ayarlara Git",
                onAction: () => { closeModal(); switchTab("settings"); },
                ms: 6000,
              });
              return;
            }
            const aData = await apiAnalyze(picked.quality.m3u8Url, picked.quality.referer, picked.quality.resolution, {
              audioUrl: picked.quality.audioUrl || picked.stream.audioUrl || null,
            });
            if (myModal !== state.modalSessionId) return;
            if (!aData || !aData.success) throw new Error((aData && aData.error) || "Analiz hatası.");
            if (Array.isArray(aData.audioSegments) && aData.audioSegments.length > 0) {
              toast("Bu bölümde ses/görüntü ayrı akışlarda (muxing gerekir). Sunucuya İndir kullan.", { error: true, ms: 5500 });
              return;
            }
            await launchClientHlsTask({
              outputName: dlName,
              segments: aData.segments,
              suggestion: aData.suggestion || { method: "none" },
              hasInitSegment: Boolean(aData.hasInitSegment),
              referer: picked.quality.referer,
            });
          }
        } catch (err) {
          toast(err.message || "İndirme başlatılamadı.", { error: true });
        } finally {
          if (btn.isConnected) {
            btn.disabled = false;
            btn.textContent = old;
          }
        }
      };
    });

    $$("[data-ep-server]", area).forEach((btn) => {
      btn.onclick = async () => {
        const ep = eps[Number(btn.dataset.epServer)];
        if (!ep) return;
        const old = btn.textContent;
        btn.disabled = true;
        btn.textContent = "...";
        try {
          const res = await apiQueueEpisodes({
            seriesTitle: series.title,
            episodes: [{
              url: ep.url,
              season: ep.season,
              episode: ep.episode,
              name: ep.name || ep.title || "",
            }],
            lang: langSel.value || undefined,
            quality: qualSel.value || undefined,
          });
          if (myModal !== state.modalSessionId) return;
          if (!res || !res.success) throw new Error((res && res.error) || "Kuyruğa eklenemedi.");
          toast(`Sunucuya eklendi: ${formatEpFileName(ep)}`, {
            action: "Kuyruğu Gör",
            onAction: () => { closeModal(); switchTab("queue"); },
          });
          refreshQueue();
        } catch (err) {
          toast(err.message || "Sunucuya eklenemedi.", { error: true });
        } finally {
          if (btn.isConnected) {
            btn.disabled = false;
            btn.textContent = old;
          }
        }
      };
    });

    if (eps.length > 0) {
      try {
        const info = await apiExtractSeriesVideo(eps[0].url);
        if (myModal !== state.modalSessionId || myGen !== seasonGen) return;
        if (info && info.success && Array.isArray(info.streams) && info.streams.length > 0) {
          streams = info.streams;
          langSel.innerHTML = streams.map((s) => `<option value="${esc(s.name)}">${esc(s.name)}</option>`).join("");
          langSel.onchange = populateQuals;
          qualSel.onchange = updateBadge;
          populateQuals();
        } else {
          langSel.innerHTML = `<option value="">Varsayılan</option>`;
          qualSel.innerHTML = `<option value="">En iyi</option>`;
        }
      } catch (_) {
        if (myModal !== state.modalSessionId || myGen !== seasonGen) return;
        langSel.innerHTML = `<option value="">Varsayılan</option>`;
        qualSel.innerHTML = `<option value="">En iyi</option>`;
      }
    } else {
      langSel.innerHTML = `<option value="">Bölüm yok</option>`;
      qualSel.innerHTML = `<option value="">—</option>`;
    }

    updateFooterCounts();

    const getChosenEpisodes = () => {
      const urls = new Set($$(".sd-cb:checked", area).map((c) => c.dataset.url));
      return eps.filter((ep) => urls.has(ep.url));
    };

    btnDirect.onclick = async () => {
      const chosen = getChosenEpisodes();
      if (!chosen.length) {
        toast("Önce en az bir bölüm seç.", { error: true });
        return;
      }
      btnDirect.disabled = true;
      btnAll.disabled = true;
      btnDirect.textContent = "Hazırlanıyor...";
      directLinksEl.innerHTML = `<div class="mono" style="font-size:11px;color:var(--ink-2);">Seçili ${chosen.length} bölüm için 0 MB direkt bağlantılar hazırlanıyor...</div>`;
      try {
        const ready = [];
        for (const ep of chosen) {
          if (myModal !== state.modalSessionId) return;
          const picked = await resolveEpisodeChoice(ep);
          ready.push({ ep, picked, dlName: formatEpFileName(ep) });
        }
        if (myModal !== state.modalSessionId) return;

        const mp4Items = ready.filter((x) => x.picked.isMp4);
        const hlsItems = ready.filter((x) => !x.picked.isMp4);
        const relayUrl = normalizeRelayBase(state.settings && state.settings.relayUrl);
        const relayToken = (state.settings && state.settings.relayToken ? String(state.settings.relayToken) : "").trim();

        let queued = 0;
        let skippedMux = 0;
        let failedHls = 0;
        if (hlsItems.length > 0) {
          if (!relayUrl) {
            toast("HLS bölümler için Ayarlar → Sıfır Kota & Relay bölümüne Cloudflare Worker URL gir.", {
              error: true,
              action: "Ayarlara Git",
              onAction: () => { closeModal(); switchTab("settings"); },
              ms: 6000,
            });
            if (mp4Items.length === 0) {
              directLinksEl.innerHTML = `<div class="mono" style="font-size:11px;color:var(--danger);">HLS bölümler için Ayarlar → Sıfır Kota &amp; Relay bölümüne Cloudflare Worker URL gir.</div>`;
              return;
            }
          } else {
            for (const item of hlsItems) {
              const aData = await apiAnalyze(item.picked.quality.m3u8Url, item.picked.quality.referer, item.picked.quality.resolution, {
                audioUrl: item.picked.quality.audioUrl || item.picked.stream.audioUrl || null,
              });
              if (myModal !== state.modalSessionId) return;
              if (!aData || !aData.success) {
                failedHls++;
                continue;
              }
              if (Array.isArray(aData.audioSegments) && aData.audioSegments.length > 0) {
                skippedMux++;
                continue;
              }
              await launchClientHlsTask({
                outputName: item.dlName,
                segments: aData.segments,
                suggestion: aData.suggestion || { method: "none" },
                hasInitSegment: Boolean(aData.hasInitSegment),
                referer: item.picked.quality.referer,
              });
              queued++;
            }
            if (skippedMux > 0) {
              toast(`${skippedMux} bölümde ses/görüntü ayrı akışta olduğu için Sunucuya İndir önerilir.`, { ms: 5500 });
            }
          }
        }

        if (mp4Items.length === 0) {
          if (queued > 0) {
            closeModal();
            switchTab("queue");
            return;
          }
          const reasons = [];
          if (skippedMux > 0) reasons.push(`${skippedMux} bölümde ses/görüntü ayrı akışta (muxing gerekir)`);
          if (failedHls > 0) reasons.push(`${failedHls} bölüm analiz edilemedi`);
          const msg = reasons.length
            ? `Cihaza direkt indirilemedi: ${reasons.join(", ")}. Sunucuya İndir seçeneğini kullan.`
            : "Direkt indirilebilir bölüm bulunamadı. Sunucuya İndir seçeneğini kullan.";
          directLinksEl.innerHTML = `<div class="mono" style="font-size:11px;color:var(--danger);">${esc(msg)}</div>`;
          return;
        }

        if (mp4Items.length === 1 && hlsItems.length === 0) {
          triggerDirectUrlDownload(mp4Items[0].picked.quality.m3u8Url, mp4Items[0].dlName, mp4Items[0].picked.quality.referer || "");
        }

        directLinksEl.innerHTML = `
          <div class="direct-links-panel">
            <div class="mono" style="font-size:11px;color:var(--ink-2);">Hazır 0 MB Direkt Bağlantılar (${mp4Items.length} MP4${queued > 0 ? ` · ${queued} HLS kuyruğa eklendi` : ""})</div>
            ${mp4Items.map((it, idx) => {
              const href = relayUrl
                ? buildRelayUrl(relayUrl, relayToken, it.picked.quality.m3u8Url, it.picked.quality.referer || "", it.dlName)
                : it.picked.quality.m3u8Url;
              const lbl = it.ep.season === 0 ? "Film / Özel" : `S${String(it.ep.season).padStart(2, "0")}E${String(it.ep.episode).padStart(2, "0")}`;
              return `
                <div class="direct-links-row">
                  <span class="mono" style="min-width:0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;">${esc(lbl)} · ${esc(it.picked.quality.resolution)}</span>
                  <div class="ep-quick-actions">
                    <button type="button" class="ep-sub-btn" data-dl-watch="${idx}">İzle</button>
                    <a class="ep-sub-btn" href="${esc(href)}" ${relayUrl ? `download="${esc(it.dlName)}"` : `target="_blank" rel="noopener noreferrer"`}>İndir</a>
                  </div>
                </div>
              `;
            }).join("")}
          </div>
        `;
        $$("[data-dl-watch]", directLinksEl).forEach((wb) => {
          wb.onclick = () => {
            const it = mp4Items[Number(wb.dataset.dlWatch)];
            if (!it) return;
            openDirectPlayer({
              title: it.ep.season === 0 ? series.title : `${series.title} · S${String(it.ep.season).padStart(2, "0")}E${String(it.ep.episode).padStart(2, "0")}`,
              url: it.picked.quality.m3u8Url,
              downloadUrl: it.picked.quality.m3u8Url,
              downloadName: it.dlName,
              referer: it.picked.quality.referer || "",
            });
          };
        });
      } catch (err) {
        if (myModal !== state.modalSessionId) return;
        directLinksEl.innerHTML = `<span style="color:var(--danger);">${esc(err.message || "Bağlantı hatası.")}</span>`;
      } finally {
        if (btnDirect.isConnected) {
          updateFooterCounts();
        }
      }
    };

    btnAll.onclick = async () => {
      const chosen = getChosenEpisodes();
      if (!chosen.length) {
        toast("Önce en az bir bölüm seç.", { error: true });
        return;
      }
      btnDirect.disabled = true;
      btnAll.disabled = true;
      try {
        const res = await apiQueueEpisodes({
          seriesTitle: series.title,
          episodes: chosen.map((ep) => ({
            url: ep.url,
            season: ep.season,
            episode: ep.episode,
            name: ep.name || "",
          })),
          lang: langSel.value || undefined,
          quality: qualSel.value || undefined,
        });
        if (myModal !== state.modalSessionId) return;
        if (!res || !res.success) throw new Error((res && res.error) || "Kuyruğa eklenemedi.");
        closeModal();
        toast(`${res.count || chosen.length} bölüm sunucu kuyruğuna eklendi.`, {
          action: "Kuyruğu Gör",
          onAction: () => switchTab("queue"),
        });
        switchTab("queue");
      } catch (err) {
        toast(err.message, { error: true });
        if (btnAll.isConnected) updateFooterCounts();
      }
    };
  };

  renderSeason();
}

function shiftVttClient(vttText, offsetSecs) {
  if (!Number.isFinite(offsetSecs) || Math.abs(offsetSecs) < 0.01) return vttText;
  const offMs = Math.round(offsetSecs * 1000);
  const pad2 = (n) => String(n).padStart(2, "0");
  const pad3 = (n) => String(n).padStart(3, "0");
  const fmt = (ms) => {
    const c = Math.max(0, ms);
    const h = Math.floor(c / 3600000);
    const m = Math.floor((c % 3600000) / 60000);
    const s = Math.floor((c % 60000) / 1000);
    return `${pad2(h)}:${pad2(m)}:${pad2(s)}.${pad3(c % 1000)}`;
  };
  return vttText.replace(/(\d{2}:)?(\d{2}):(\d{2})[.,](\d{3})/g, (_, hh, mm, ss, ms) => {
    const h = hh ? parseInt(hh, 10) : 0;
    const total = ((h * 3600 + parseInt(mm, 10) * 60 + parseInt(ss, 10)) * 1000) + parseInt(ms, 10);
    return fmt(total + offMs);
  });
}

async function openPlayer(fileName, seriesKey = null) {
  const sessionId = ++state.playerSessionId;
  revokePlayerBlobs();
  const defaultSpeed = (state.settings && Number(state.settings.defaultPlaybackSpeed)) || 1;
  $("#modal-root").innerHTML = `
    <div class="player-overlay" role="dialog" aria-modal="true">
      <div class="player-top">
        <div class="player-title">${esc(cleanFileName(fileName))}</div>
        <button type="button" class="player-btn" id="p-close">Kapat</button>
      </div>
      <div class="player-stage">
        <video id="xdown-video" playsinline preload="metadata" controls></video>
        <div class="player-loading" id="p-loading">Video hazırlanıyor...</div>
      </div>
      <div class="player-controls">
        <div class="player-bar">
          <div class="player-grp">
            <button type="button" class="player-btn" id="p-back">-10 sn</button>
            <button type="button" class="player-btn" id="p-fwd">+10 sn</button>
            <select id="p-speed" class="player-select" title="Oynatma Hızı">
              ${[0.5, 0.75, 1, 1.25, 1.5, 2].map((s) => `<option value="${s}" ${s === defaultSpeed ? "selected" : ""}>${s}x</option>`).join("")}
            </select>
            <select id="p-sub" class="player-select" title="Altyazı">
              <option value="off">Altyazı: Kapalı</option>
            </select>
            <span id="p-sub-shift-wrap" class="player-grp hidden" style="gap:4px;">
              <button type="button" class="player-btn" id="p-sub-minus" title="Altyazıyı 1 sn geri al">-1s</button>
              <button type="button" class="player-btn" id="p-sub-reset" title="Kaydırmayı sıfırla">0s</button>
              <button type="button" class="player-btn" id="p-sub-plus" title="Altyazıyı 1 sn ileri al">+1s</button>
            </span>
          </div>
          <div class="player-grp">
            ${seriesKey ? `<button type="button" class="player-btn" id="p-next" style="display:none;">Sonraki Bölüm →</button>` : ""}
            <a class="player-btn hidden" id="p-sub-dl" style="display:inline-flex;align-items:center;" href="#">Altyazı (.srt)</a>
            <a class="player-btn" style="display:inline-flex;align-items:center;" href="/api/download-file?file=${encodeURIComponent(fileName)}" download="${esc(fileName)}">Cihaza İndir</a>
          </div>
        </div>
      </div>
    </div>
  `;
  document.body.style.overflow = "hidden";

  const video = $("#xdown-video");
  const loading = $("#p-loading");
  $("#p-close").onclick = () => {
    closeModal();
    if (state.tab === "library") renderLibrary();
  };
  $("#p-back").onclick = () => { video.currentTime = Math.max(0, (video.currentTime || 0) - 10); };
  $("#p-fwd").onclick = () => {
    const dur = Number.isFinite(video.duration) && video.duration > 0 ? video.duration : Infinity;
    video.currentTime = Math.min(dur, (video.currentTime || 0) + 10);
  };
  $("#p-speed").onchange = (e) => { video.playbackRate = Number(e.target.value) || 1; };

  if (seriesKey) {
    const eps = (state.seriesIndex.get(seriesKey) || [])
      .slice()
      .sort((a, b) => a.season - b.season || a.episode - b.episode);
    const idx = eps.findIndex((e) => e.name === fileName);
    if (idx !== -1 && idx < eps.length - 1) {
      const nextBtn = $("#p-next");
      nextBtn.style.display = "inline-flex";
      nextBtn.style.alignItems = "center";
      nextBtn.onclick = () => openPlayer(eps[idx + 1].name, seriesKey);
    }
  }

  try {
    const prep = await apiPrepareVideo(fileName);
    if (sessionId !== state.playerSessionId) return;
    if (!prep || !prep.success || !prep.url) throw new Error((prep && prep.error) || "Video açılamadı.");
    video.src = prep.url;
    video.playbackRate = defaultSpeed;

    video.addEventListener("loadedmetadata", () => {
      if (sessionId !== state.playerSessionId) return;
      loading.classList.add("hidden");
      if (video.duration > 0) {
        lsSet(`playback_dur_${fileName}`, String(video.duration));
      }
      const savedPos = Number.parseFloat(lsGet(`playback_pos_${fileName}`, "0"));
      if (savedPos > 5 && video.duration > 30 && savedPos < video.duration - 20) {
        video.currentTime = savedPos;
      }
      video.play().catch(() => {});
    });

    let lastSavedAt = 0;
    const saveProgressNow = () => {
      if (!Number.isFinite(video.currentTime) || video.currentTime < 1) return;
      lsSet(`playback_pos_${fileName}`, String(video.currentTime));
      if (video.duration > 0) lsSet(`playback_dur_${fileName}`, String(video.duration));
      if (seriesKey) {
        lsSet(`series_prog_${seriesKey}`, JSON.stringify({ fileName, position: video.currentTime, duration: video.duration }));
      }
    };
    video.addEventListener("timeupdate", () => {
      const now = Date.now();
      if (now - lastSavedAt < 5000) return;
      lastSavedAt = now;
      saveProgressNow();
    });
    video.addEventListener("pause", saveProgressNow);

    video.addEventListener("error", () => {
      if (sessionId !== state.playerSessionId || !video.getAttribute("src")) return;
      loading.textContent = "Video oynatılamadı. Cihaza İndir ile deneyebilirsin.";
      loading.classList.remove("hidden");
    });

    const subData = await apiGetVideoSubtitles(fileName);
    if (sessionId !== state.playerSessionId) return;
    if (subData && subData.success && Array.isArray(subData.subtitles) && subData.subtitles.length > 0) {
      const subs = subData.subtitles;
      const subSel = $("#p-sub");
      const subDl = $("#p-sub-dl");
      const shiftWrap = $("#p-sub-shift-wrap");
      const resetBtn = $("#p-sub-reset");

      let defaultIdx = subs.findIndex((s) => {
        const l = String(s.lang || "").toLowerCase();
        const lb = String(s.label || "").toLowerCase();
        return l.startsWith("tr") || l === "tur" || lb.includes("türk") || lb.includes("turk");
      });
      if (defaultIdx === -1) defaultIdx = 0;

      // Pre-fetch VTT texts with credentials so iOS Safari Basic Auth & live offset shift always work
      const rawTexts = await Promise.all(
        subs.map(async (s) => {
          try {
            const r = await fetch(s.src, { credentials: "same-origin" });
            return r.ok ? await r.text() : "";
          } catch (_) {
            return "";
          }
        })
      );
      if (sessionId !== state.playerSessionId) return;

      subs.forEach((s, i) => {
        const opt = document.createElement("option");
        opt.value = String(i);
        opt.textContent = `Altyazı: ${s.label || s.lang || `Altyazı ${i + 1}`}`;
        subSel.appendChild(opt);
      });

      let subOffset = 0;
      const syncSubDownloadLink = () => {
        if (!subDl) return;
        const idx = subSel.value === "off" ? -1 : Number(subSel.value);
        const cur = idx >= 0 ? subs[idx] : null;
        if (cur && cur.file) {
          subDl.href = subtitleDownloadUrl(cur.file, { format: "srt", matchVideo: true, offset: subOffset });
          subDl.classList.remove("hidden");
        } else {
          subDl.classList.add("hidden");
        }
      };

      const rebuildTrack = () => {
        if (sessionId !== state.playerSessionId) return;
        revokePlayerBlobs();
        $$("track", video).forEach((tr) => tr.remove());
        const idx = subSel.value === "off" ? -1 : Number(subSel.value);
        resetBtn.textContent = `${subOffset >= 0 ? "+" : ""}${subOffset}s`;
        syncSubDownloadLink();
        if (idx < 0 || !rawTexts[idx]) return;

        const shifted = shiftVttClient(rawTexts[idx], subOffset);
        const blobUrl = URL.createObjectURL(new Blob([shifted], { type: "text/vtt;charset=utf-8" }));
        state.playerBlobUrls.push(blobUrl);

        const track = document.createElement("track");
        track.kind = "subtitles";
        track.label = subs[idx].label || subs[idx].lang || "Altyazı";
        track.srclang = subs[idx].lang || "tr";
        track.src = blobUrl;
        track.default = true;
        video.appendChild(track);
        const activate = () => {
          for (let i = 0; i < video.textTracks.length; i++) {
            video.textTracks[i].mode = i === video.textTracks.length - 1 ? "showing" : "disabled";
          }
        };
        activate();
        setTimeout(activate, 120);
      };

      shiftWrap.classList.remove("hidden");
      $("#p-sub-minus").onclick = () => { subOffset = Number((subOffset - 1).toFixed(1)); rebuildTrack(); };
      $("#p-sub-plus").onclick = () => { subOffset = Number((subOffset + 1).toFixed(1)); rebuildTrack(); };
      resetBtn.onclick = () => { subOffset = 0; rebuildTrack(); };
      subSel.onchange = rebuildTrack;

      subSel.value = String(defaultIdx);
      rebuildTrack();
    }
  } catch (err) {
    if (sessionId !== state.playerSessionId) return;
    loading.textContent = err.message || "Video yüklenemedi.";
  }
}

async function runSearch() {
  clearTimeout(state.searchDebounce);
  const q = $("#discover-input").value.trim();
  if (!q) {
    if (state.searchAbort) state.searchAbort.abort();
    state.discoverSearched = false;
    state.discoverResults = [];
    renderDiscover();
    return;
  }
  if (state.searchAbort) state.searchAbort.abort();
  state.searchAbort = new AbortController();
  const seq = ++state.searchSeq;
  state.discoverQuery = q;
  state.discoverSearched = true;
  const btn = $("#discover-submit");
  btn.disabled = true;
  btn.textContent = "...";
  $("#discover-grid").innerHTML = `
    <div class="skeleton-grid">
      ${Array.from({ length: 8 }).map(() => `
        <div class="skeleton-card">
          <div class="skeleton-poster"></div>
          <div class="skeleton-line"></div>
          <div class="skeleton-line short"></div>
        </div>
      `).join("")}
    </div>
  `;
  try {
    const res = await apiSearch(q, "all", state.searchAbort.signal);
    if (seq !== state.searchSeq) return;
    if (res && res.aborted) return;
    if (!res || !res.success) throw new Error((res && res.error) || "Arama başarısız.");
    state.discoverResults = Array.isArray(res.films) ? res.films : [];
    if (
      state.discoverType !== "all" &&
      state.discoverResults.length > 0 &&
      !state.discoverResults.some((x) => (x.type || "movie") === state.discoverType)
    ) {
      state.discoverType = "all";
      $$("#discover-types .tab-text").forEach((x) => x.classList.toggle("active", x.dataset.type === "all"));
    }
    renderDiscover();
  } catch (err) {
    if (seq !== state.searchSeq) return;
    state.discoverResults = [];
    $("#discover-grid").innerHTML = `<div class="empty"><p style="color:var(--danger);">${esc(err.message)}</p></div>`;
    $("#discover-count").textContent = "Hata";
  } finally {
    if (seq === state.searchSeq) {
      btn.disabled = false;
      btn.textContent = "Ara";
    }
  }
}

async function refreshHealth() {
  const data = await apiGetHealth();
  if (data && data.success) {
    state.health = data;
    const line = $("#set-health-line");
    if (line) line.textContent = `${data.runtime} v${data.version} · ${data.rssMb} MB RAM · Aktif: ${data.activeTasks} görev`;
    updateEgressUi(data);
    renderChrome();
  }
}

async function refreshStorage() {
  try {
    const data = await apiGetStorageInfo();
    if (data && data.success) {
      state.storage = data;
      renderChrome();
    }
  } catch (_) {}
}

async function refreshLibrary() {
  try {
    const data = await apiGetDownloadsList();
    if (data && data.success) {
      state.files = Array.isArray(data.files) ? data.files : [];
      renderLibrary();
    }
  } catch (_) {}
  refreshStorage();
}

async function refreshQueue() {
  clearTimeout(state.queuePollTimer);
  state.queuePollTimer = null;
  const mySeq = ++state.queuePollSeq;
  try {
    const data = await apiGetTasks();
    if (mySeq !== state.queuePollSeq) return;
    if (!data || !data.success || !Array.isArray(data.tasks)) {
      throw new Error((data && data.error) || "Görev listesi alınamadı.");
    }
    state.tasks = data.tasks;

    const completedCount = state.tasks.filter((t) => t.status === "completed").length;
    if (state.lastCompletedCount >= 0 && completedCount > state.lastCompletedCount) {
      const diff = completedCount - state.lastCompletedCount;
      refreshLibrary();
      if (
        state.settings &&
        state.settings.showNotifications &&
        typeof Notification !== "undefined" &&
        Notification.permission === "granted"
      ) {
        try {
          new Notification("xdown · İndirme Tamamlandı", {
            body: `${diff} yeni indirme tamamlandı.`,
          });
        } catch (_) {}
      }
    }
    state.lastCompletedCount = completedCount;

    const hasActive = state.tasks.some((t) => ACTIVE_STATUSES.has(t.status) || t.transferStatus === "uploading");
    if (hasActive) {
      state.queuePollTimer = setTimeout(refreshQueue, 1500);
    } else if (state.tab === "queue") {
      state.queuePollTimer = setTimeout(refreshQueue, 4000);
    }

    renderChrome();
    if (state.tab === "queue") renderQueue();
  } catch (err) {
    if (mySeq !== state.queuePollSeq) return;
    console.error("[xdown] refreshQueue:", err);
    const hasActive = state.tasks.some((t) => ACTIVE_STATUSES.has(t.status) || t.transferStatus === "uploading");
    if (hasActive || state.tab === "queue") {
      state.queuePollTimer = setTimeout(refreshQueue, 3000);
    }
  }
}

async function refreshSettings() {
  try {
    const data = await apiGetSettings();
    if (data && data.success && data.settings) {
      state.settings = data.settings;
      const s = data.settings;
      $("#set-dir").value = s.downloadsDir || "";
      $("#set-tasks").value = String(s.maxConcurrentTasks || 4);
      $("#set-seg").value = String(s.maxConcurrency || 16);
      $("#set-provider").value = s.transferProvider || "gofile";
      $("#set-speed").value = String(s.defaultPlaybackSpeed || 1);
      $("#set-auto-link").checked = !!s.autoUploadTransfer;
      $("#set-notify").checked = !!s.showNotifications;
      $("#set-egress-limit").value = String(s.egressLimitGb || 100);
      $("#set-relay-url").value = s.relayUrl || "";
      $("#set-relay-token").value = s.relayToken || "";
    }
  } catch (_) {}
}

function init() {
  applyTheme(state.theme);

  $$("[data-tab]").forEach((el) => {
    el.addEventListener("click", () => switchTab(el.dataset.tab));
  });
  $("#theme-toggle").addEventListener("click", () => applyTheme(state.theme === "dark" ? "light" : "dark"));
  $("#queue-strip").addEventListener("click", () => switchTab("queue"));
  $("#queue-strip").addEventListener("keydown", (e) => {
    if (e.key === "Enter" || e.key === " ") {
      e.preventDefault();
      switchTab("queue");
    }
  });

  $$("#lib-filters .tab-text").forEach((b) => {
    b.addEventListener("click", () => {
      $$("#lib-filters .tab-text").forEach((x) => x.classList.remove("active"));
      b.classList.add("active");
      state.libFilter = b.dataset.filter;
      renderLibrary();
    });
  });

  $("#lib-search").addEventListener("input", (e) => {
    state.libQuery = e.target.value;
    renderLibrary();
  });

  $$(".view-btn").forEach((b) => {
    b.addEventListener("click", () => {
      state.libView = b.dataset.view;
      lsSet("xdown_lib_view", state.libView);
      $$(".view-btn").forEach((x) => x.classList.toggle("active", x.dataset.view === state.libView));
      renderLibrary();
    });
  });
  $$(".view-btn").forEach((x) => x.classList.toggle("active", x.dataset.view === state.libView));

  $$("#discover-types .tab-text").forEach((b) => {
    b.addEventListener("click", () => {
      $$("#discover-types .tab-text").forEach((x) => x.classList.remove("active"));
      b.classList.add("active");
      state.discoverType = b.dataset.type;
      renderDiscover();
    });
  });

  $("#discover-form").addEventListener("submit", (e) => {
    e.preventDefault();
    runSearch();
  });
  const discoverInput = $("#discover-input");
  const discoverClear = $("#discover-clear");
  const syncClearBtn = () => {
    if (discoverClear) discoverClear.classList.toggle("hidden", !discoverInput.value.trim());
  };
  if (discoverClear) {
    discoverClear.addEventListener("click", () => {
      discoverInput.value = "";
      syncClearBtn();
      clearTimeout(state.searchDebounce);
      if (state.searchAbort) state.searchAbort.abort();
      state.discoverSearched = false;
      state.discoverResults = [];
      renderDiscover();
      discoverInput.focus();
    });
  }
  discoverInput.addEventListener("input", (e) => {
    syncClearBtn();
    clearTimeout(state.searchDebounce);
    if (!e.target.value.trim()) {
      state.discoverSearched = false;
      state.discoverResults = [];
      renderDiscover();
      return;
    }
    state.searchDebounce = setTimeout(runSearch, 600);
  });

  // Queue event delegation (survives periodic 1.5s re-renders without losing clicks)
  const qClientArea = $("#q-client-area");
  if (qClientArea) {
    qClientArea.addEventListener("click", async (e) => {
      const pauseBtn = e.target.closest("[data-client-pause]");
      if (pauseBtn) {
        const id = pauseBtn.dataset.clientPause;
        const task = state.clientTasks.find((t) => t.id === id);
        if (task) {
          task.status = "paused";
          task.log = "Duraklatıldı · İlerleme cihaza kaydedildi.";
        }
        const ctrl = state.clientAborts.get(id);
        if (ctrl) {
          ctrl.abort();
          state.clientAborts.delete(id);
        }
        renderChrome();
        renderQueue();
        return;
      }
      const resumeBtn = e.target.closest("[data-client-resume]");
      if (resumeBtn) {
        const id = resumeBtn.dataset.clientResume;
        if (state.clientAborts.has(id)) return;
        const prev = state.clientPromises.get(id);
        if (prev) await prev.catch(() => {});
        const task = state.clientTasks.find((t) => t.id === id);
        if (task && task.jobData) {
          await launchClientHlsTask({ ...task.jobData, jobId: id });
        }
        return;
      }
      const cancelBtn = e.target.closest("[data-client-cancel]");
      if (cancelBtn) {
        const id = cancelBtn.dataset.clientCancel;
        const task = state.clientTasks.find((t) => t.id === id);
        if (task) {
          task.status = "cancelled";
          task.jobData = null;
          task.log = "İptal edildi ve geçici veriler silindi.";
        }
        const ctrl = state.clientAborts.get(id);
        if (ctrl) {
          ctrl.abort();
          state.clientAborts.delete(id);
        }
        const prev = state.clientPromises.get(id);
        if (prev) await prev.catch(() => {});
        await deleteSavedClientJob(id);
        state.clientTasks = state.clientTasks.filter((t) => t.id !== id);
        renderChrome();
        renderQueue();
        return;
      }
      const clearBtn = e.target.closest("[data-client-clear]");
      if (clearBtn) {
        state.clientTasks = state.clientTasks.filter((t) => t.status === "running" || t.status === "paused");
        renderChrome();
        renderQueue();
      }
    });
  }

  const cancelSingleServerTask = async (btn, taskId) => {
    if (!taskId) return;
    btn.disabled = true;
    try {
      const res = await apiCancelTask(taskId);
      if (res && res.success) {
        toast("Görev iptal edildi.");
      } else {
        toast((res && res.error) || "İptal edilemedi.", { error: true });
      }
    } catch (err) {
      toast(`İptal hatası: ${err.message}`, { error: true });
    } finally {
      if (btn.isConnected) btn.disabled = false;
      await refreshQueue();
      refreshLibrary();
    }
  };

  const qBatchArea = $("#q-batch-area");
  if (qBatchArea) {
    qBatchArea.addEventListener("click", async (e) => {
      const toggleBtn = e.target.closest("[data-batch-toggle]");
      if (toggleBtn) {
        const key = toggleBtn.dataset.batchToggle;
        if (state.expandedBatches.has(key)) state.expandedBatches.delete(key);
        else state.expandedBatches.add(key);
        renderQueue();
        return;
      }
      const batchCancelBtn = e.target.closest("[data-batch-cancel]");
      if (batchCancelBtn) {
        const key = batchCancelBtn.dataset.batchCancel;
        const visible = state.tasks.filter(
          (t) => !(FINISHED_STATUSES.has(t.status) && t.transferStatus !== "uploading" && state.hiddenFinishedTaskIds.has(t.id))
        );
        const { batches } = buildQueueBatches(visible);
        const batch = batches.find((b) => b.key === key);
        const cancellable = batch ? batch.tasks.filter((t) => ACTIVE_STATUSES.has(t.status)) : [];
        if (!cancellable.length) return;
        const ok = await confirmDialog(
          `${batch.title} grubundaki ${cancellable.length} aktif bölüm iptal edilsin mi?`,
          "Grubu İptal Et"
        );
        if (!ok) return;
        batchCancelBtn.disabled = true;
        try {
          await Promise.all(cancellable.map((t) => apiCancelTask(t.id)));
          toast(`${cancellable.length} bölüm iptal edildi.`);
        } catch (err) {
          toast(`İptal hatası: ${err.message}`, { error: true });
        } finally {
          if (batchCancelBtn.isConnected) batchCancelBtn.disabled = false;
          await refreshQueue();
          refreshLibrary();
        }
        return;
      }
      const cancelBtn = e.target.closest("[data-cancel]");
      if (cancelBtn) {
        await cancelSingleServerTask(cancelBtn, cancelBtn.dataset.cancel);
        return;
      }
      const playBtn = e.target.closest("[data-q-play]");
      if (playBtn) {
        openPlayer(playBtn.dataset.qPlay);
      }
    });
  }

  const qActiveList = $("#q-active-list");
  if (qActiveList) {
    qActiveList.addEventListener("click", async (e) => {
      const cancelBtn = e.target.closest("[data-cancel]");
      if (cancelBtn) {
        await cancelSingleServerTask(cancelBtn, cancelBtn.dataset.cancel);
        return;
      }
      const goBtn = e.target.closest("[data-go-discover]");
      if (goBtn) {
        switchTab("discover");
      }
    });
  }

  const qDoneList = $("#q-done-list");
  if (qDoneList) {
    qDoneList.addEventListener("click", (e) => {
      const playBtn = e.target.closest("[data-q-play]");
      if (playBtn) {
        openPlayer(playBtn.dataset.qPlay);
      }
    });
  }

  $("#btn-refresh-queue").addEventListener("click", () => {
    refreshQueue();
    refreshStorage();
  });
  $("#btn-cancel-all-queue").addEventListener("click", async () => {
    const active = state.tasks.filter((t) => ACTIVE_STATUSES.has(t.status));
    if (!active.length) return;
    const ok = await confirmDialog(
      `Sunucudaki ${active.length} aktif indirme görevinin tamamı iptal edilsin mi?`,
      "Tümünü İptal Et"
    );
    if (!ok) return;
    const btn = $("#btn-cancel-all-queue");
    btn.disabled = true;
    btn.textContent = "İptal ediliyor...";
    try {
      await Promise.all(active.map((t) => apiCancelTask(t.id)));
      toast(`${active.length} görev iptal edildi.`);
    } catch (err) {
      toast(`İptal hatası: ${err.message}`, { error: true });
    } finally {
      btn.disabled = false;
      await refreshQueue();
      refreshLibrary();
    }
  });
  $("#btn-clear-done").addEventListener("click", () => {
    state.tasks.forEach((t) => {
      if (FINISHED_STATUSES.has(t.status) && t.transferStatus !== "uploading") {
        state.hiddenFinishedTaskIds.add(t.id);
      }
    });
    renderQueue();
  });

  const btnResetEgress = $("#btn-reset-egress");
  if (btnResetEgress) {
    btnResetEgress.addEventListener("click", async () => {
      const ok = await confirmDialog(
        "Bu ayki sunucu çıkış (egress) sayacı sıfırlansın mı? Bu işlem yalnızca xdown içindeki sayacı sıfırlar.",
        "Sayacı Sıfırla"
      );
      if (!ok) return;
      btnResetEgress.disabled = true;
      try {
        const res = await apiResetEgress();
        if (!res || !res.success) throw new Error((res && res.error) || "Sayaç sıfırlanamadı.");
        const patch = {
          egressMonth: res.egressMonth,
          egressBytes: res.egressBytes,
          egressFormatted: res.egressFormatted,
          egressLimitGb: res.egressLimitGb,
          egressLimitBytes: res.egressLimitBytes,
          egressPercent: res.egressPercent,
        };
        if (state.storage) Object.assign(state.storage, patch);
        if (state.health) Object.assign(state.health, patch);
        updateEgressUi(res);
        renderChrome();
        toast("Aylık çıkış sayacı sıfırlandı.");
      } catch (err) {
        toast(err.message || "Sayaç sıfırlanamadı.", { error: true });
      } finally {
        btnResetEgress.disabled = false;
      }
    });
  }

  const btnTestRelay = $("#btn-test-relay");
  if (btnTestRelay) {
    btnTestRelay.addEventListener("click", async () => {
      const url = $("#set-relay-url").value.trim();
      const token = $("#set-relay-token").value.trim();
      const old = btnTestRelay.textContent;
      btnTestRelay.disabled = true;
      btnTestRelay.textContent = "Test ediliyor...";
      try {
        const res = await testRelayConnection(url, token);
        if (res && res.ok) {
          toast(`Relay çalışıyor!${res.authRequired ? " (RELAY_SECRET doğrulandı)" : ""}`);
        } else {
          toast(`Relay hatası: ${(res && res.error) || "Bilinmeyen hata"}`, { error: true, ms: 6000 });
        }
      } catch (err) {
        toast(`Relay hatası: ${err.message}`, { error: true, ms: 6000 });
      } finally {
        btnTestRelay.disabled = false;
        btnTestRelay.textContent = old;
      }
    });
  }

  const btnCopyWorker = $("#btn-copy-worker");
  if (btnCopyWorker) {
    btnCopyWorker.addEventListener("click", async () => {
      try {
        if (navigator.clipboard && window.isSecureContext) {
          await navigator.clipboard.writeText(CLOUDFLARE_WORKER_SOURCE);
        } else {
          const ta = document.createElement("textarea");
          ta.value = CLOUDFLARE_WORKER_SOURCE;
          ta.setAttribute("readonly", "");
          ta.style.position = "fixed";
          ta.style.left = "-9999px";
          document.body.appendChild(ta);
          ta.select();
          const copied = document.execCommand("copy");
          ta.remove();
          if (!copied) throw new Error("Kopyalama engellendi.");
        }
        toast("Cloudflare Worker kodu panoya kopyalandı.");
      } catch (_) {
        toast("Otomatik kopyalanamadı. deploy/cf-worker-relay.js dosyasını açıp kopyalayabilirsin.", { error: true, ms: 6000 });
      }
    });
  }

  const notifyChk = $("#set-notify");
  if (notifyChk) {
    notifyChk.addEventListener("change", () => {
      if (notifyChk.checked && typeof Notification !== "undefined" && Notification.permission === "default") {
        Notification.requestPermission().catch(() => {});
      }
    });
  }

  $("#btn-save-settings").addEventListener("click", async () => {
    const btn = $("#btn-save-settings");
    btn.disabled = true;
    btn.textContent = "Kaydediliyor...";
    try {
      const res = await apiSaveSettings({
        downloadsDir: $("#set-dir").value.trim(),
        maxConcurrentTasks: Number($("#set-tasks").value),
        maxConcurrency: Number($("#set-seg").value),
        transferProvider: $("#set-provider").value,
        defaultPlaybackSpeed: Number($("#set-speed").value),
        autoUploadTransfer: $("#set-auto-link").checked,
        showNotifications: $("#set-notify").checked,
        egressLimitGb: Number($("#set-egress-limit").value) || 100,
        relayUrl: $("#set-relay-url").value.trim(),
        relayToken: $("#set-relay-token").value.trim(),
      });
      if (res && res.success) {
        state.settings = res.settings;
        toast("Ayarlar kaydedildi.");
        refreshLibrary();
        refreshHealth();
        refreshStorage();
      } else {
        toast((res && res.error) || "Kaydedilemedi.", { error: true });
      }
    } catch (err) {
      toast(err.message, { error: true });
    } finally {
      btn.disabled = false;
      btn.textContent = "Ayarları Kaydet";
    }
  });

  document.addEventListener("keydown", (e) => {
    if (e.key === "Escape") {
      if (typeof state.activeConfirmCancel === "function") {
        state.activeConfirmCancel();
      } else {
        closeModal();
      }
    }
  });

  window.addEventListener("beforeunload", (e) => {
    if (state.clientTasks.some((t) => t.status === "running")) {
      e.preventDefault();
      e.returnValue = "";
    }
  });

  renderDiscover();
  refreshHealth();
  refreshSettings();
  refreshLibrary();
  refreshQueue();

  listSavedClientJobs().then((savedJobs) => {
    if (!savedJobs.length) return;
    let restoredCount = 0;
    for (const j of savedJobs) {
      if (!j || !j.nextFlushIdx || j.nextFlushIdx <= 0) {
        if (j && j.id) deleteSavedClientJob(j.id);
        continue;
      }
      if (state.clientTasks.some((t) => t.id === j.id)) continue;
      state.clientTasks.push({
        id: j.id,
        outputName: j.outputName,
        completed: j.nextFlushIdx,
        total: Array.isArray(j.segments) ? j.segments.length : 0,
        bytes: j.flushedBytes || 0,
        status: "paused",
        log: "Sayfa yenilendi · Kaldığı yerden devam edebilirsin.",
        jobData: j,
      });
      restoredCount++;
    }
    if (restoredCount === 0) return;
    renderChrome();
    if (state.tab === "queue") renderQueue();
    toast(`${restoredCount} yarım kalan indirme kurtarıldı — Kuyruk'tan devam edebilirsin.`, {
      action: "Kuyruğu Gör",
      onAction: () => switchTab("queue"),
      ms: 6500,
    });
  }).catch(() => {});
}

window.addEventListener("DOMContentLoaded", init);
