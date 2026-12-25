use crate::config::{load_transfers, save_transfers, AppSettings, TransferRecord};
use crate::decrypter::apply_decryption;
use crate::egress::EgressTracker;
use crate::ffmpeg::{convert_segments_to_mp4, is_fmp4_segment_dir, mux_video_segments_and_audio_to_mp4};
use crate::hls::analyze_url;
use crate::http_client::{fetch_bytes, origin_from_url, DEFAULT_UA};
use crate::scrapers::animeplease::{extract_anime_video, is_animeplease_url};
use crate::scrapers::dizibal::extract_series_video;
use crate::subtitles;
use crate::transfer::upload_file_with_fallback;
use chrono::Utc;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::sync::{Notify, RwLock, Semaphore};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubtitleInput {
    pub src: String,
    #[serde(default)]
    pub lang: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub referer: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskState {
    pub id: String,
    pub total: usize,
    pub completed: usize,
    pub failed: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    pub status: String, // "preparing" | "waiting" | "running" | "completed" | "error" | "cancelled"
    pub logs: Vec<String>,
    pub output_path: String,
    pub output_name: String,
    pub subtitles: Vec<SubtitleInput>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub episode_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transfer_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transfer_provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transfer_status: Option<String>,
    pub created_at: i64,
    pub created_at_iso: String,
}

#[derive(Debug, Clone)]
pub struct TaskOptions {
    pub method: String,
    pub key: String,
    pub iv: String,
    pub strip_bytes: usize,
    pub media_sequence: u64,
    pub has_init_segment: bool,
    pub audio_urls: Vec<String>,
    pub audio_method: String,
    pub audio_key: String,
    pub audio_iv: String,
    pub audio_strip_bytes: usize,
    pub audio_media_sequence: u64,
    pub audio_has_init_segment: bool,
    pub concurrency: Option<usize>,
    pub referer: String,
    pub subtitles: Vec<SubtitleInput>,
    pub auto_upload_transfer: Option<bool>,
    pub transfer_provider: Option<String>,
}

struct QueuedDownload {
    task_id: String,
    urls: Vec<String>,
    output_path: PathBuf,
    options: TaskOptions,
}

struct QueuedEpisodeJob {
    task_id: String,
    ep: QueueEpisodeInput,
    output_path: PathBuf,
    lang: Option<String>,
    quality: Option<String>,
    auto_transfer: Option<bool>,
    transfer_provider: Option<String>,
}

enum QueuedJob {
    Direct(QueuedDownload),
    Episode(QueuedEpisodeJob),
}

impl QueuedJob {
    fn task_id(&self) -> &str {
        match self {
            QueuedJob::Direct(d) => &d.task_id,
            QueuedJob::Episode(e) => &e.task_id,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueueEpisodeInput {
    pub url: String,
    pub season: u32,
    pub episode: u32,
    #[serde(default)]
    pub name: String,
}

pub fn sanitize_filename(raw: &str) -> String {
    let mut name = raw.to_string();
    let ext = if name.to_lowercase().ends_with(".ts") {
        name.truncate(name.len() - 3);
        ".ts"
    } else if name.to_lowercase().ends_with(".mp4") {
        name.truncate(name.len() - 4);
        ".mp4"
    } else {
        ".mp4"
    };

    let filtered: String = name
        .chars()
        .filter(|c| {
            c.is_alphanumeric()
                || *c == ' '
                || *c == '-'
                || *c == '_'
                || *c == '.'
                || "ığüşöçİĞÜŞÖÇ".contains(*c)
        })
        .collect();
    let collapsed = filtered
        .split_whitespace()
        .collect::<Vec<_>>()
        .join("_");
    let stem = if collapsed.is_empty() {
        format!("video_{}", Utc::now().timestamp())
    } else {
        collapsed
    };
    format!("{}{}", stem, ext)
}

fn stable_temp_dir(output_path: &Path) -> PathBuf {
    let base: String = output_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("video")
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .take(120)
        .collect();
    let mut hasher = Sha1::new();
    hasher.update(output_path.to_string_lossy().as_bytes());
    let hash_hex = hex::encode(hasher.finalize());
    let short = &hash_hex[..10];
    let parent = output_path.parent().unwrap_or_else(|| Path::new("."));
    parent.join(format!(".temp_{}_{}", base, short))
}

async fn concat_segments(
    temp_dir: &Path,
    prefix: &str,
    count: usize,
    target_path: &Path,
    cancelled: &Arc<AtomicBool>,
) -> Result<(), String> {
    let mut out = tokio::fs::File::create(target_path)
        .await
        .map_err(|e| format!("Dosya oluşturma hatası: {}", e))?;
    for i in 0..count {
        if cancelled.load(Ordering::Relaxed) {
            break;
        }
        let seg_path = temp_dir.join(format!("{}_{}.ts", prefix, i));
        if !seg_path.exists() {
            continue;
        }
        let data = tokio::fs::read(&seg_path)
            .await
            .map_err(|e| format!("Segment okuma hatası: {}", e))?;
        out.write_all(&data)
            .await
            .map_err(|e| format!("Segment yazma hatası: {}", e))?;
    }
    out.flush()
        .await
        .map_err(|e| format!("Dosya flush hatası: {}", e))?;
    Ok(())
}

fn push_log(task: &mut TaskState, msg: impl Into<String>) {
    task.logs.push(msg.into());
    if task.logs.len() > 200 {
        let drain_n = task.logs.len() - 200;
        task.logs.drain(0..drain_n);
    }
}

#[derive(Clone)]
pub struct TaskManager {
    pub tasks: Arc<RwLock<HashMap<String, TaskState>>>,
    cancels: Arc<RwLock<HashMap<String, Arc<AtomicBool>>>>,
    queue: Arc<tokio::sync::Mutex<VecDeque<QueuedJob>>>,
    active_count: Arc<AtomicUsize>,
    notify: Arc<Notify>,
    global_http_sem: Arc<Semaphore>,
    mux_sem: Arc<Semaphore>,
    settings: Arc<RwLock<AppSettings>>,
    client: Client,
    egress: EgressTracker,
}

impl TaskManager {
    pub fn new(
        client: Client,
        settings: Arc<RwLock<AppSettings>>,
        max_global_conns: usize,
        egress: EgressTracker,
    ) -> Self {
        let mgr = Self {
            tasks: Arc::new(RwLock::new(HashMap::new())),
            cancels: Arc::new(RwLock::new(HashMap::new())),
            queue: Arc::new(tokio::sync::Mutex::new(VecDeque::new())),
            active_count: Arc::new(AtomicUsize::new(0)),
            notify: Arc::new(Notify::new()),
            global_http_sem: Arc::new(Semaphore::new(max_global_conns.clamp(4, 64))),
            mux_sem: Arc::new(Semaphore::new(1)),
            settings,
            client,
            egress,
        };
        mgr.spawn_dispatcher();
        mgr
    }

    fn spawn_dispatcher(&self) {
        let mgr = self.clone();
        tokio::spawn(async move {
            loop {
                let max_tasks = {
                    let s = mgr.settings.read().await;
                    s.max_concurrent_tasks.clamp(1, 10)
                };
                let next = {
                    let active = mgr.active_count.load(Ordering::Acquire);
                    if active < max_tasks {
                        mgr.queue.lock().await.pop_front()
                    } else {
                        None
                    }
                };

                if let Some(job) = next {
                    let task_id = job.task_id().to_string();
                    let cancelled = mgr
                        .cancels
                        .read()
                        .await
                        .get(&task_id)
                        .cloned()
                        .unwrap_or_else(|| Arc::new(AtomicBool::new(false)));

                    if cancelled.load(Ordering::Relaxed) {
                        continue;
                    }

                    mgr.active_count.fetch_add(1, Ordering::AcqRel);

                    struct ActiveSlotGuard {
                        active_count: Arc<AtomicUsize>,
                        notify: Arc<Notify>,
                    }
                    impl Drop for ActiveSlotGuard {
                        fn drop(&mut self) {
                            self.active_count.fetch_sub(1, Ordering::AcqRel);
                            self.notify.notify_one();
                        }
                    }

                    let mgr_c = mgr.clone();
                    match job {
                        QueuedJob::Direct(d) => {
                            {
                                let mut tasks = mgr.tasks.write().await;
                                if let Some(t) = tasks.get_mut(&d.task_id) {
                                    if t.status != "cancelled" {
                                        t.status = "running".to_string();
                                    }
                                }
                            }
                            tokio::spawn(async move {
                                let _guard = ActiveSlotGuard {
                                    active_count: mgr_c.active_count.clone(),
                                    notify: mgr_c.notify.clone(),
                                };
                                mgr_c
                                    .run_task(d.task_id, d.urls, d.output_path, d.options, cancelled)
                                    .await;
                            });
                        }
                        QueuedJob::Episode(ep_job) => {
                            tokio::spawn(async move {
                                let _guard = ActiveSlotGuard {
                                    active_count: mgr_c.active_count.clone(),
                                    notify: mgr_c.notify.clone(),
                                };
                                mgr_c.run_episode_task(ep_job, cancelled).await;
                            });
                        }
                    }
                } else {
                    tokio::select! {
                        _ = mgr.notify.notified() => {},
                        _ = tokio::time::sleep(Duration::from_millis(500)) => {},
                    }
                }
            }
        });
    }

    pub async fn enqueue_download(
        &self,
        urls: Vec<String>,
        output_name: String,
        options: TaskOptions,
    ) -> String {
        let task_id = Uuid::new_v4().to_string();
        let downloads_dir = self.settings.read().await.downloads_dir.clone();
        let _ = std::fs::create_dir_all(&downloads_dir);
        let safe_name = sanitize_filename(&output_name);
        let output_path = Path::new(&downloads_dir).join(&safe_name);
        let total = urls.len() + options.audio_urls.len();
        let now = Utc::now();

        let state = TaskState {
            id: task_id.clone(),
            total,
            completed: 0,
            failed: 0,
            unit: None,
            status: "waiting".to_string(),
            logs: vec!["Görev kuyruğa eklendi. Sırasını bekliyor...".to_string()],
            output_path: output_path.to_string_lossy().to_string(),
            output_name: safe_name,
            subtitles: options.subtitles.clone(),
            episode_url: None,
            transfer_url: None,
            transfer_provider: None,
            transfer_status: None,
            created_at: now.timestamp_millis(),
            created_at_iso: now.to_rfc3339(),
        };

        self.tasks.write().await.insert(task_id.clone(), state);
        self.cancels
            .write()
            .await
            .insert(task_id.clone(), Arc::new(AtomicBool::new(false)));
        self.queue.lock().await.push_back(QueuedJob::Direct(QueuedDownload {
            task_id: task_id.clone(),
            urls,
            output_path,
            options,
        }));
        self.notify.notify_one();
        task_id
    }

    pub async fn queue_episodes(
        &self,
        series_title: String,
        episodes: Vec<QueueEpisodeInput>,
        lang: Option<String>,
        quality: Option<String>,
        auto_transfer: Option<bool>,
        transfer_provider: Option<String>,
    ) -> Vec<String> {
        let downloads_dir = self.settings.read().await.downloads_dir.clone();
        let _ = std::fs::create_dir_all(&downloads_dir);

        let mut task_ids = Vec::with_capacity(episodes.len());
        let mut jobs = Vec::with_capacity(episodes.len());
        let now = Utc::now();
        let base_ms = now.timestamp_millis();

        for (idx, ep) in episodes.into_iter().enumerate() {
            let task_id = Uuid::new_v4().to_string();
            let raw_name = if ep.season == 0 && ep.episode == 1 && ep.url.contains("episode_type=movie") {
                format!("{}.mp4", series_title.trim())
            } else {
                format!(
                    "{} - S{:02}E{:02}.mp4",
                    series_title.trim(),
                    ep.season,
                    ep.episode
                )
            };
            let safe_name = sanitize_filename(&raw_name);
            let output_path = Path::new(&downloads_dir).join(&safe_name);
            let ep_label = if ep.season == 0 {
                if ep.name.trim().is_empty() {
                    "Film / Özel".to_string()
                } else {
                    ep.name.trim().to_string()
                }
            } else if ep.name.trim().is_empty() {
                format!("{}. Sezon {}. Bölüm", ep.season, ep.episode)
            } else {
                format!("{}. Sezon {}. Bölüm ({})", ep.season, ep.episode, ep.name.trim())
            };

            let state = TaskState {
                id: task_id.clone(),
                total: 0,
                completed: 0,
                failed: 0,
                unit: None,
                status: "waiting".to_string(),
                logs: vec![format!("Sunucu kuyruğunda bekliyor: {} ({})", series_title, ep_label)],
                output_path: output_path.to_string_lossy().to_string(),
                output_name: safe_name,
                subtitles: Vec::new(),
                episode_url: Some(ep.url.clone()),
                transfer_url: None,
                transfer_provider: None,
                transfer_status: None,
                created_at: base_ms + idx as i64,
                created_at_iso: now.to_rfc3339(),
            };

            self.tasks.write().await.insert(task_id.clone(), state);
            self.cancels
                .write()
                .await
                .insert(task_id.clone(), Arc::new(AtomicBool::new(false)));

            task_ids.push(task_id.clone());
            jobs.push(QueuedJob::Episode(QueuedEpisodeJob {
                task_id,
                ep,
                output_path,
                lang: lang.clone(),
                quality: quality.clone(),
                auto_transfer,
                transfer_provider: transfer_provider.clone(),
            }));
        }

        {
            let mut q = self.queue.lock().await;
            for j in jobs {
                q.push_back(j);
            }
        }
        self.notify.notify_one();
        task_ids
    }

    async fn run_episode_task(&self, job: QueuedEpisodeJob, cancelled: Arc<AtomicBool>) {
        if cancelled.load(Ordering::Relaxed) {
            return;
        }
        {
            let mut tasks = self.tasks.write().await;
            if let Some(t) = tasks.get_mut(&job.task_id) {
                if t.status == "cancelled" {
                    return;
                }
                t.status = "preparing".to_string();
                push_log(t, "Yayın kaynağı çözülüyor...");
            }
        }

        let extract_res = if is_animeplease_url(&job.ep.url) {
            extract_anime_video(&self.client, &job.ep.url).await
        } else {
            extract_series_video(&self.client, &job.ep.url).await
        };

        if cancelled.load(Ordering::Relaxed) {
            return;
        }

        let streams = match extract_res {
            Ok(s) if !s.is_empty() => s,
            Ok(_) => {
                let mut tasks = self.tasks.write().await;
                if let Some(t) = tasks.get_mut(&job.task_id) {
                    if t.status != "cancelled" {
                        t.status = "error".to_string();
                        push_log(t, "Yayın kaynağı bulunamadı.");
                    }
                }
                return;
            }
            Err(e) => {
                let mut tasks = self.tasks.write().await;
                if let Some(t) = tasks.get_mut(&job.task_id) {
                    if t.status != "cancelled" {
                        t.status = "error".to_string();
                        push_log(t, format!("Bölüm çözümlenemedi: {}", e));
                    }
                }
                return;
            }
        };

        let chosen_stream = job
            .lang
            .as_deref()
            .filter(|s| !s.is_empty())
            .and_then(|wanted| {
                streams
                    .iter()
                    .find(|s| s.name.eq_ignore_ascii_case(wanted))
                    .or_else(|| {
                        let wl = wanted.to_lowercase();
                        streams.iter().find(|s| s.name.to_lowercase().contains(&wl))
                    })
                    .or_else(|| {
                        let base = wanted.split('·').next().unwrap_or(wanted).trim().to_lowercase();
                        if base.is_empty() {
                            None
                        } else {
                            streams.iter().find(|s| s.name.to_lowercase().contains(&base))
                        }
                    })
            })
            .unwrap_or(&streams[0]);

        let chosen_quality = job
            .quality
            .as_deref()
            .filter(|s| !s.is_empty())
            .and_then(|wanted| {
                chosen_stream
                    .qualities
                    .iter()
                    .find(|q| q.resolution == wanted)
            })
            .or_else(|| chosen_stream.qualities.first());

        let Some(q_obj) = chosen_quality else {
            let mut tasks = self.tasks.write().await;
            if let Some(t) = tasks.get_mut(&job.task_id) {
                if t.status != "cancelled" {
                    t.status = "error".to_string();
                    push_log(t, "Uygun kalite bulunamadı.");
                }
            }
            return;
        };

        let is_direct_mp4 = q_obj.direct_mp4
            || q_obj
                .m3u8_url
                .split('?')
                .next()
                .unwrap_or(&q_obj.m3u8_url)
                .to_lowercase()
                .ends_with(".mp4");

        let subs: Vec<SubtitleInput> = chosen_stream
            .subtitles
            .iter()
            .map(|s| SubtitleInput {
                src: s.src.clone(),
                lang: s.lang.clone(),
                label: s.label.clone(),
                referer: s.referer.clone(),
            })
            .collect();

        if is_direct_mp4 {
            {
                let mut tasks = self.tasks.write().await;
                if cancelled.load(Ordering::Relaxed) {
                    return;
                }
                if let Some(t) = tasks.get_mut(&job.task_id) {
                    if t.status == "cancelled" {
                        return;
                    }
                    t.total = 0;
                    t.unit = Some("MB".to_string());
                    t.subtitles = subs.clone();
                    t.status = "running".to_string();
                    push_log(
                        t,
                        format!(
                            "Çözüldü ({} - {}): Direkt MP4 indiriliyor...",
                            chosen_stream.name, q_obj.resolution
                        ),
                    );
                }
            }

            let options = TaskOptions {
                method: "direct_mp4".to_string(),
                key: String::new(),
                iv: String::new(),
                strip_bytes: 0,
                media_sequence: 0,
                has_init_segment: false,
                audio_urls: Vec::new(),
                audio_method: "none".to_string(),
                audio_key: String::new(),
                audio_iv: String::new(),
                audio_strip_bytes: 0,
                audio_media_sequence: 0,
                audio_has_init_segment: false,
                concurrency: None,
                referer: q_obj.referer.clone(),
                subtitles: subs,
                auto_upload_transfer: job.auto_transfer,
                transfer_provider: job.transfer_provider,
            };

            self.run_task(
                job.task_id,
                vec![q_obj.m3u8_url.clone()],
                job.output_path,
                options,
                cancelled,
            )
            .await;
            return;
        }

        let analysis = match analyze_url(
            &self.client,
            &q_obj.m3u8_url,
            Some(&q_obj.referer),
            Some(&q_obj.resolution),
            q_obj.audio_url.as_deref().or(chosen_stream.audio_url.as_deref()),
            None,
            None,
            None,
        )
        .await
        {
            Ok(a) if a.success && !a.segments.is_empty() => a,
            Ok(a) => {
                if cancelled.load(Ordering::Relaxed) {
                    return;
                }
                let mut tasks = self.tasks.write().await;
                if let Some(t) = tasks.get_mut(&job.task_id) {
                    if t.status != "cancelled" {
                        t.status = "error".to_string();
                        push_log(
                            t,
                            a.error.unwrap_or_else(|| "Segment bulunamadı.".to_string()),
                        );
                    }
                }
                return;
            }
            Err(e) => {
                if cancelled.load(Ordering::Relaxed) {
                    return;
                }
                let mut tasks = self.tasks.write().await;
                if let Some(t) = tasks.get_mut(&job.task_id) {
                    if t.status != "cancelled" {
                        t.status = "error".to_string();
                        push_log(t, format!("Analiz hatası: {}", e));
                    }
                }
                return;
            }
        };

        if cancelled.load(Ordering::Relaxed) {
            return;
        }

        let audio_urls = analysis.audio_segments.clone().unwrap_or_default();
        let audio_sugg = analysis.audio_suggestion.as_ref();
        let total = analysis.segments.len() + audio_urls.len();

        {
            let mut tasks = self.tasks.write().await;
            if let Some(t) = tasks.get_mut(&job.task_id) {
                if t.status == "cancelled" {
                    return;
                }
                t.total = total;
                t.subtitles = subs.clone();
                t.status = "running".to_string();
                push_log(
                    t,
                    format!(
                        "Çözüldü ({} - {}): {} parça indiriliyor...",
                        chosen_stream.name, q_obj.resolution, total
                    ),
                );
            }
        }

        let options = TaskOptions {
            method: analysis.suggestion.method.clone(),
            key: analysis.suggestion.key.clone().unwrap_or_default(),
            iv: analysis.suggestion.iv.clone().unwrap_or_default(),
            strip_bytes: analysis.suggestion.strip_bytes.unwrap_or(0),
            media_sequence: analysis.suggestion.media_sequence,
            has_init_segment: analysis.has_init_segment,
            audio_urls,
            audio_method: audio_sugg
                .map(|s| s.method.clone())
                .unwrap_or_else(|| "none".to_string()),
            audio_key: audio_sugg.and_then(|s| s.key.clone()).unwrap_or_default(),
            audio_iv: audio_sugg.and_then(|s| s.iv.clone()).unwrap_or_default(),
            audio_strip_bytes: audio_sugg.and_then(|s| s.strip_bytes).unwrap_or(0),
            audio_media_sequence: analysis.audio_media_sequence.unwrap_or(0),
            audio_has_init_segment: analysis.audio_has_init_segment.unwrap_or(false),
            concurrency: None,
            referer: q_obj.referer.clone(),
            subtitles: subs,
            auto_upload_transfer: job.auto_transfer,
            transfer_provider: job.transfer_provider,
        };

        self.run_task(
            job.task_id,
            analysis.segments,
            job.output_path,
            options,
            cancelled,
        )
        .await;
    }

    pub async fn get_task(&self, task_id: &str) -> Option<TaskState> {
        self.tasks.read().await.get(task_id).cloned()
    }

    pub async fn list_tasks(&self) -> Vec<TaskState> {
        let mut list: Vec<TaskState> = self.tasks.read().await.values().cloned().collect();
        list.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        list
    }

    pub async fn cancel_task(&self, task_id: &str) -> bool {
        let (exists, changed) = {
            let mut tasks = self.tasks.write().await;
            if let Some(t) = tasks.get_mut(task_id) {
                if matches!(t.status.as_str(), "preparing" | "waiting" | "running") {
                    t.status = "cancelled".to_string();
                    push_log(t, "İptal istendi.");
                    (true, true)
                } else {
                    (true, false)
                }
            } else {
                (false, false)
            }
        };
        if !exists {
            return false;
        }
        if changed {
            if let Some(flag) = self.cancels.read().await.get(task_id) {
                flag.store(true, Ordering::Relaxed);
            }
            self.queue.lock().await.retain(|j| j.task_id() != task_id);
            self.notify.notify_one();
        }
        true
    }

    pub async fn active_tasks_count(&self) -> usize {
        self.active_count.load(Ordering::Acquire)
    }

    async fn run_task(
        &self,
        task_id: String,
        urls: Vec<String>,
        output_path: PathBuf,
        options: TaskOptions,
        cancelled: Arc<AtomicBool>,
    ) {
        let (default_conc, default_auto_transfer, default_provider) = {
            let s = self.settings.read().await;
            (
                s.max_concurrency,
                s.auto_upload_transfer,
                s.transfer_provider.clone(),
            )
        };
        let task_concurrency = options.concurrency.unwrap_or(default_conc).clamp(1, 32);
        let has_separate_audio = !options.audio_urls.is_empty();
        let total = urls.len() + options.audio_urls.len();

        // Download subtitles (sanitized & deduplicated; cleaned up if video fails/cancels)
        let mut written_sub_paths: Vec<PathBuf> = Vec::new();
        if !options.subtitles.is_empty() {
            let parent = output_path.parent().unwrap_or_else(|| Path::new("."));
            let stem = output_path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("video");
            let mut used_langs: HashMap<String, usize> = HashMap::new();
            for sub in &options.subtitles {
                if sub.src.is_empty() || cancelled.load(Ordering::Relaxed) {
                    continue;
                }
                let sub_ref = if !sub.referer.is_empty() {
                    sub.referer.as_str()
                } else if !options.referer.is_empty() {
                    options.referer.as_str()
                } else {
                    "https://dizibal.org/"
                };
                let sub_org = origin_from_url(sub_ref);
                let clean_lang: String = sub
                    .lang
                    .trim()
                    .to_lowercase()
                    .chars()
                    .filter(|c| c.is_ascii_alphanumeric())
                    .take(10)
                    .collect();
                let base_lang = if clean_lang.is_empty() {
                    "tr".to_string()
                } else {
                    clean_lang
                };
                let cnt = used_langs.entry(base_lang.clone()).or_insert(0);
                *cnt += 1;
                let final_lang = if *cnt == 1 {
                    base_lang
                } else {
                    format!("{}{}", base_lang, cnt)
                };

                match fetch_bytes(
                    &self.client,
                    &sub.src,
                    Some(sub_ref),
                    sub_org.as_deref(),
                    &[],
                    15,
                )
                .await
                {
                    Ok(buf) => {
                        let sub_file_name = format!("{}.{}.vtt", stem, final_lang);
                        let sub_path = parent.join(&sub_file_name);
                        let normalized_vtt = subtitles::ensure_vtt(&String::from_utf8_lossy(&buf));
                        if tokio::fs::write(&sub_path, normalized_vtt.as_bytes()).await.is_ok() {
                            written_sub_paths.push(sub_path);
                            let mut tasks = self.tasks.write().await;
                            if let Some(t) = tasks.get_mut(&task_id) {
                                push_log(t, format!("Altyazı kaydedildi: {}", sub_file_name));
                            }
                        }
                    }
                    Err(e) => {
                        let mut tasks = self.tasks.write().await;
                        if let Some(t) = tasks.get_mut(&task_id) {
                            push_log(t, format!("Altyazı hatası ({}): {}", final_lang, e));
                        }
                    }
                }
            }
        }

        let is_mp4 = output_path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("mp4"))
            .unwrap_or(false);
        let final_mp4_path = if is_mp4 {
            output_path.clone()
        } else {
            output_path.with_extension("mp4")
        };

        if options.method == "direct_mp4" {
            let Some(media_url) = urls.first() else {
                for sp in &written_sub_paths {
                    let _ = tokio::fs::remove_file(sp).await;
                }
                let mut tasks = self.tasks.write().await;
                if let Some(t) = tasks.get_mut(&task_id) {
                    t.status = "error".to_string();
                    push_log(t, "Direkt MP4 adresi boş.");
                }
                return;
            };

            let _permit = match self.global_http_sem.acquire().await {
                Ok(p) => p,
                Err(_) => return,
            };

            let part_path = final_mp4_path.with_extension("mp4.part");
            let mut downloaded: u64 = 0;
            let mut expected_total: u64 = 0;
            let mut attempt: usize = 0;
            let mut last_err = String::new();
            let mut finished_ok = false;

            let sleep_cancelable = |secs: u64, cancelled: &Arc<AtomicBool>| {
                let c = cancelled.clone();
                async move {
                    let ticks = (secs * 1000) / 250;
                    for _ in 0..ticks {
                        if c.load(Ordering::Relaxed) {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(250)).await;
                    }
                }
            };
            let retry_backoffs: [u64; 5] = [2, 4, 6, 10, 15];

            while attempt < 6 && !cancelled.load(Ordering::Relaxed) {
                attempt += 1;
                let mut req = self
                    .client
                    .get(media_url)
                    .header(reqwest::header::USER_AGENT, DEFAULT_UA);
                if !options.referer.is_empty() {
                    req = req.header(reqwest::header::REFERER, &options.referer);
                    if let Some(org) = origin_from_url(&options.referer) {
                        req = req.header(reqwest::header::ORIGIN, org);
                    }
                }
                if downloaded > 0 {
                    req = req.header(reqwest::header::RANGE, format!("bytes={}-", downloaded));
                }

                let resp_res = tokio::time::timeout(Duration::from_secs(30), req.send()).await;
                let mut resp = match resp_res {
                    Ok(Ok(r)) if r.status().is_success() => r,
                    Ok(Ok(r)) => {
                        let code = r.status().as_u16();
                        last_err = format!("MP4 HTTP hatası: {}", code);
                        let is_busy = matches!(code, 429 | 502 | 503 | 504);
                        let wait_secs = if is_busy {
                            r.headers()
                                .get(reqwest::header::RETRY_AFTER)
                                .and_then(|v| v.to_str().ok())
                                .and_then(|s| s.trim().parse::<u64>().ok())
                                .map(|n| n.clamp(2, 20))
                                .unwrap_or_else(|| retry_backoffs[(attempt - 1).min(retry_backoffs.len() - 1)])
                        } else {
                            2
                        };
                        if is_busy {
                            let mut tasks = self.tasks.write().await;
                            if let Some(t) = tasks.get_mut(&task_id) {
                                push_log(
                                    t,
                                    format!(
                                        "Kaynak sunucu yoğun (HTTP {}), {} sn sonra tekrar deneniyor ({}/6)...",
                                        code, wait_secs, attempt
                                    ),
                                );
                            }
                        }
                        if attempt < 6 {
                            sleep_cancelable(wait_secs, &cancelled).await;
                        }
                        continue;
                    }
                    Ok(Err(e)) => {
                        last_err = format!("MP4 bağlantı hatası: {}", e);
                        if attempt < 6 {
                            sleep_cancelable(retry_backoffs[(attempt - 1).min(retry_backoffs.len() - 1)], &cancelled).await;
                        }
                        continue;
                    }
                    Err(_) => {
                        last_err = "MP4 yanıt zaman aşımı (30 sn).".to_string();
                        if attempt < 6 {
                            sleep_cancelable(retry_backoffs[(attempt - 1).min(retry_backoffs.len() - 1)], &cancelled).await;
                        }
                        continue;
                    }
                };

                let is_partial = resp.status() == reqwest::StatusCode::PARTIAL_CONTENT;
                if downloaded > 0 && !is_partial {
                    downloaded = 0;
                }
                if expected_total == 0 {
                    if let Some(cl) = resp.content_length() {
                        expected_total = if is_partial { downloaded + cl } else { cl };
                    }
                }
                let total_mb = if expected_total > 0 {
                    ((expected_total + 1_048_575) / 1_048_576).max(1) as usize
                } else {
                    0
                };

                if total_mb > 0 || attempt == 1 {
                    let mut tasks = self.tasks.write().await;
                    if let Some(t) = tasks.get_mut(&task_id) {
                        if total_mb > 0 {
                            t.total = total_mb;
                        }
                        t.completed = (downloaded / 1_048_576) as usize;
                        t.unit = Some("MB".to_string());
                        if attempt == 1 || (total_mb > 0 && t.logs.last().map(|l| !l.contains("MB)")).unwrap_or(true)) {
                            push_log(
                                t,
                                if total_mb > 0 {
                                    format!("Direkt MP4 indiriliyor ({} MB)...", total_mb)
                                } else {
                                    "Direkt MP4 indiriliyor...".to_string()
                                },
                            );
                        }
                    }
                }

                let file_res = if downloaded > 0 && is_partial {
                    tokio::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(&part_path)
                        .await
                } else {
                    tokio::fs::File::create(&part_path).await
                };
                let mut file = match file_res {
                    Ok(f) => f,
                    Err(e) => {
                        last_err = format!("Dosya oluşturma hatası: {}", e);
                        break;
                    }
                };

                let mut last_reported_bytes: u64 = downloaded;
                let mut stream_broken = false;

                loop {
                    if cancelled.load(Ordering::Relaxed) {
                        break;
                    }
                    match tokio::time::timeout(Duration::from_secs(30), resp.chunk()).await {
                        Ok(Ok(Some(chunk))) => {
                            if let Err(e) = file.write_all(&chunk).await {
                                last_err = format!("Disk yazma hatası: {}", e);
                                stream_broken = true;
                                break;
                            }
                            downloaded += chunk.len() as u64;
                            if downloaded - last_reported_bytes >= 256 * 1024 {
                                last_reported_bytes = downloaded;
                                let mb = (downloaded / 1_048_576) as usize;
                                let mut tasks = self.tasks.write().await;
                                if let Some(t) = tasks.get_mut(&task_id) {
                                    t.completed = if total_mb > 0 { mb.min(total_mb) } else { mb };
                                }
                            }
                        }
                        Ok(Ok(None)) => break,
                        Ok(Err(e)) => {
                            last_err = format!("MP4 akış hatası: {}", e);
                            stream_broken = true;
                            break;
                        }
                        Err(_) => {
                            last_err = "MP4 indirme zaman aşımı (30 sn veri gelmedi).".to_string();
                            stream_broken = true;
                            break;
                        }
                    }
                }

                let _ = file.flush().await;
                drop(file);

                if cancelled.load(Ordering::Relaxed) {
                    break;
                }
                if !stream_broken && downloaded > 0 && (expected_total == 0 || downloaded >= expected_total) {
                    finished_ok = true;
                    break;
                }
                if !stream_broken && expected_total > 0 && downloaded < expected_total {
                    last_err = format!(
                        "MP4 eksik indi ({} / {} MB).",
                        downloaded / 1_048_576,
                        expected_total / 1_048_576
                    );
                }
                if attempt < 3 {
                    let mut tasks = self.tasks.write().await;
                    if let Some(t) = tasks.get_mut(&task_id) {
                        push_log(t, format!("Yeniden deneniyor ({}/3): {}", attempt + 1, last_err));
                    }
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
            }

            drop(_permit);

            if cancelled.load(Ordering::Relaxed) {
                let _ = tokio::fs::remove_file(&part_path).await;
                for sp in &written_sub_paths {
                    let _ = tokio::fs::remove_file(sp).await;
                }
                let mut tasks = self.tasks.write().await;
                if let Some(t) = tasks.get_mut(&task_id) {
                    t.status = "cancelled".to_string();
                    push_log(t, "Görev iptal edildi.");
                }
                return;
            }

            if !finished_ok {
                let _ = tokio::fs::remove_file(&part_path).await;
                for sp in &written_sub_paths {
                    let _ = tokio::fs::remove_file(sp).await;
                }
                let mut tasks = self.tasks.write().await;
                if let Some(t) = tasks.get_mut(&task_id) {
                    t.status = "error".to_string();
                    push_log(
                        t,
                        if last_err.is_empty() {
                            "MP4 indirilemedi.".to_string()
                        } else {
                            last_err
                        },
                    );
                }
                return;
            }

            if let Err(e) = tokio::fs::rename(&part_path, &final_mp4_path).await {
                let _ = tokio::fs::remove_file(&part_path).await;
                let mut tasks = self.tasks.write().await;
                if let Some(t) = tasks.get_mut(&task_id) {
                    t.status = "error".to_string();
                    push_log(t, format!("Dosya taşıma hatası: {}", e));
                }
                return;
            }

            let final_mb = ((downloaded + 1_048_575) / 1_048_576).max(1) as usize;
            let total_mb = if expected_total > 0 {
                ((expected_total + 1_048_575) / 1_048_576).max(1) as usize
            } else {
                final_mb
            };
            let out_name = final_mp4_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("video.mp4")
                .to_string();
            {
                let mut tasks = self.tasks.write().await;
                if let Some(t) = tasks.get_mut(&task_id) {
                    t.total = total_mb;
                    t.completed = t.total;
                    t.status = "completed".to_string();
                    t.output_path = final_mp4_path.to_string_lossy().to_string();
                    t.output_name = out_name.clone();
                    push_log(t, format!("Tamamlandı: {} ({} MB)", out_name, final_mb));
                }
            }

            self.maybe_upload_transfer(
                &task_id,
                &final_mp4_path,
                &options,
                default_auto_transfer,
                default_provider,
            )
            .await;
            return;
        }
        let ts_output_path = if is_mp4 {
            output_path.with_extension("ts")
        } else {
            output_path.clone()
        };
        let audio_ts_path = output_path.with_extension("audio.ts");
        let temp_dir = stable_temp_dir(&output_path);

        if let Err(e) = std::fs::create_dir_all(&temp_dir) {
            let mut tasks = self.tasks.write().await;
            if let Some(t) = tasks.get_mut(&task_id) {
                t.status = "error".to_string();
                push_log(t, format!("Geçici klasör hatası: {}", e));
            }
            return;
        }

        let video_prefix = if has_separate_audio { "video" } else { "segment" };
        let audio_prefix = "audio";

        // Resume count
        let mut resumed = 0usize;
        for i in 0..urls.len() {
            let p = temp_dir.join(format!("{}_{}.ts", video_prefix, i));
            if let Ok(m) = std::fs::metadata(p) {
                if m.is_file() && m.len() > 0 {
                    resumed += 1;
                }
            }
        }
        if has_separate_audio {
            for i in 0..options.audio_urls.len() {
                let p = temp_dir.join(format!("{}_{}.ts", audio_prefix, i));
                if let Ok(m) = std::fs::metadata(p) {
                    if m.is_file() && m.len() > 0 {
                        resumed += 1;
                    }
                }
            }
        }

        {
            let mut tasks = self.tasks.write().await;
            if let Some(t) = tasks.get_mut(&task_id) {
                t.total = total;
                t.completed = resumed;
                if resumed > 0 {
                    push_log(t, format!("Kaldığı yerden devam: {}/{} segment hazır.", resumed, total));
                }
            }
        }

        #[derive(Clone)]
        struct SegWork {
            url: String,
            idx: usize,
            prefix: &'static str,
            method: String,
            key: String,
            iv: String,
            strip_bytes: usize,
            media_sequence: u64,
            has_init_segment: bool,
        }

        let mut work = Vec::with_capacity(total);
        for (idx, u) in urls.iter().enumerate() {
            work.push(SegWork {
                url: u.clone(),
                idx,
                prefix: video_prefix,
                method: options.method.clone(),
                key: options.key.clone(),
                iv: options.iv.clone(),
                strip_bytes: options.strip_bytes,
                media_sequence: options.media_sequence,
                has_init_segment: options.has_init_segment,
            });
        }
        if has_separate_audio {
            for (idx, u) in options.audio_urls.iter().enumerate() {
                work.push(SegWork {
                    url: u.clone(),
                    idx,
                    prefix: audio_prefix,
                    method: options.audio_method.clone(),
                    key: options.audio_key.clone(),
                    iv: options.audio_iv.clone(),
                    strip_bytes: options.audio_strip_bytes,
                    media_sequence: options.audio_media_sequence,
                    has_init_segment: options.audio_has_init_segment,
                });
            }
        }

        let work_queue = Arc::new(tokio::sync::Mutex::new(VecDeque::from(work)));
        let ref_str = if options.referer.is_empty() {
            None
        } else {
            Some(options.referer.clone())
        };
        let org_str = ref_str.as_deref().and_then(origin_from_url);

        let worker_count = task_concurrency.min(total.max(1));
        let mut handles = Vec::with_capacity(worker_count);

        for _ in 0..worker_count {
            let client = self.client.clone();
            let q = work_queue.clone();
            let tasks = self.tasks.clone();
            let global_sem = self.global_http_sem.clone();
            let temp_dir_c = temp_dir.clone();
            let task_id_c = task_id.clone();
            let cancelled_c = cancelled.clone();
            let ref_c = ref_str.clone();
            let org_c = org_str.clone();

            handles.push(tokio::spawn(async move {
                loop {
                    if cancelled_c.load(Ordering::Relaxed) {
                        break;
                    }
                    let Some(item) = q.lock().await.pop_front() else {
                        break;
                    };
                    let seg_path = temp_dir_c.join(format!("{}_{}.ts", item.prefix, item.idx));
                    if let Ok(m) = std::fs::metadata(&seg_path) {
                        if m.is_file() && m.len() > 0 {
                            continue;
                        }
                    }

                    let mut attempt = 0usize;
                    let mut fetched: Option<Vec<u8>> = None;
                    let mut last_err = String::new();

                    while attempt < 5 && !cancelled_c.load(Ordering::Relaxed) {
                        attempt += 1;
                        let permit = match global_sem.acquire().await {
                            Ok(p) => p,
                            Err(_) => break,
                        };
                        let res = fetch_bytes(
                            &client,
                            &item.url,
                            ref_c.as_deref(),
                            org_c.as_deref(),
                            &[],
                            20,
                        )
                        .await;
                        drop(permit); // Release HTTP slot immediately before decrypt + disk write

                        match res {
                            Ok(buf) => {
                                fetched = Some(buf);
                                break;
                            }
                            Err(e) => {
                                let backoff_ms = if e.contains("429") || e.contains("503") {
                                    2000
                                } else {
                                    1000
                                };
                                last_err = e;
                                if attempt < 5 {
                                    tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
                                }
                            }
                        }
                    }

                    if cancelled_c.load(Ordering::Relaxed) {
                        break;
                    }

                    if let Some(raw_buf) = fetched {
                        let dec_res = if item.has_init_segment && item.idx == 0 {
                            Ok(raw_buf.clone())
                        } else {
                            let media_idx = if item.has_init_segment {
                                item.idx - 1
                            } else {
                                item.idx
                            };
                            apply_decryption(
                                &raw_buf,
                                &item.method,
                                &item.key,
                                &item.iv,
                                item.strip_bytes,
                                item.media_sequence,
                                media_idx,
                            )
                        };
                        drop(raw_buf);

                        match dec_res {
                            Ok(dec) => {
                                if let Err(e) = tokio::fs::write(&seg_path, &dec).await {
                                    let mut t_map = tasks.write().await;
                                    if let Some(t) = t_map.get_mut(&task_id_c) {
                                        t.failed += 1;
                                        push_log(t, format!("{} #{} yazma hatası: {}", item.prefix, item.idx, e));
                                    }
                                } else {
                                    let mut t_map = tasks.write().await;
                                    if let Some(t) = t_map.get_mut(&task_id_c) {
                                        t.completed += 1;
                                    }
                                }
                            }
                            Err(e) => {
                                let mut t_map = tasks.write().await;
                                if let Some(t) = t_map.get_mut(&task_id_c) {
                                    t.failed += 1;
                                    push_log(t, format!("{} #{} deşifre hatası: {}", item.prefix, item.idx, e));
                                }
                            }
                        }
                    } else {
                        let mut t_map = tasks.write().await;
                        if let Some(t) = t_map.get_mut(&task_id_c) {
                            t.failed += 1;
                            push_log(t, format!("{} #{} indirilemedi: {}", item.prefix, item.idx, last_err));
                        }
                    }
                }
            }));
        }

        for h in handles {
            let _ = h.await;
        }

        if cancelled.load(Ordering::Relaxed) {
            let _ = std::fs::remove_dir_all(&temp_dir);
            let _ = std::fs::remove_file(&audio_ts_path);
            for sp in &written_sub_paths {
                let _ = tokio::fs::remove_file(sp).await;
            }
            let mut tasks = self.tasks.write().await;
            if let Some(t) = tasks.get_mut(&task_id) {
                t.status = "cancelled".to_string();
                push_log(t, "Görev iptal edildi. Geçici dosyalar temizlendi.");
            }
            return;
        }

        // Verify enough segments actually succeeded before muxing
        let (done_cnt, fail_cnt) = {
            let tasks = self.tasks.read().await;
            tasks
                .get(&task_id)
                .map(|t| (t.completed, t.failed))
                .unwrap_or((0, 0))
        };
        if done_cnt == 0 || (total > 0 && fail_cnt * 100 > total * 15) {
            let _ = std::fs::remove_dir_all(&temp_dir);
            let _ = std::fs::remove_file(&audio_ts_path);
            for sp in &written_sub_paths {
                let _ = tokio::fs::remove_file(sp).await;
            }
            let mut tasks = self.tasks.write().await;
            if let Some(t) = tasks.get_mut(&task_id) {
                t.status = "error".to_string();
                push_log(
                    t,
                    format!(
                        "İndirme başarısız: {}/{} segment indirilemedi.",
                        fail_cnt, total
                    ),
                );
            }
            return;
        }

        // Acquire single FFmpeg mux permit (prevents OOM on 1 GB RAM / 1 vCPU VPS)
        let _mux_permit = match self.mux_sem.acquire().await {
            Ok(p) => p,
            Err(_) => return,
        };
        if cancelled.load(Ordering::Relaxed) {
            let _ = std::fs::remove_dir_all(&temp_dir);
            let _ = std::fs::remove_file(&audio_ts_path);
            for sp in &written_sub_paths {
                let _ = tokio::fs::remove_file(sp).await;
            }
            let mut tasks = self.tasks.write().await;
            if let Some(t) = tasks.get_mut(&task_id) {
                t.status = "cancelled".to_string();
                push_log(t, "Görev birleştirme öncesi iptal edildi.");
            }
            return;
        }

        let final_file_path: PathBuf;

        if has_separate_audio {
            {
                let mut tasks = self.tasks.write().await;
                if let Some(t) = tasks.get_mut(&task_id) {
                    push_log(t, "Ses birleştiriliyor ve video doğrudan FFmpeg'e aktarılıyor...");
                }
            }
            if let Err(e) = concat_segments(
                &temp_dir,
                audio_prefix,
                options.audio_urls.len(),
                &audio_ts_path,
                &cancelled,
            )
            .await
            {
                let _ = std::fs::remove_dir_all(&temp_dir);
                let _ = std::fs::remove_file(&audio_ts_path);
                for sp in &written_sub_paths {
                    let _ = tokio::fs::remove_file(sp).await;
                }
                let mut tasks = self.tasks.write().await;
                if let Some(t) = tasks.get_mut(&task_id) {
                    if cancelled.load(Ordering::Relaxed) || t.status == "cancelled" {
                        t.status = "cancelled".to_string();
                        push_log(t, "Görev birleştirme esnasında iptal edildi.");
                    } else {
                        t.status = "error".to_string();
                        push_log(t, format!("Ses birleştirme hatası: {}", e));
                    }
                }
                return;
            }

            let mux_res = mux_video_segments_and_audio_to_mp4(
                &temp_dir,
                video_prefix,
                urls.len(),
                &audio_ts_path,
                &final_mp4_path,
                &cancelled,
            )
            .await;

            let _ = std::fs::remove_dir_all(&temp_dir);
            let _ = std::fs::remove_file(&audio_ts_path);

            if cancelled.load(Ordering::Relaxed) {
                let _ = std::fs::remove_file(&final_mp4_path);
                for sp in &written_sub_paths {
                    let _ = tokio::fs::remove_file(sp).await;
                }
                let mut tasks = self.tasks.write().await;
                if let Some(t) = tasks.get_mut(&task_id) {
                    t.status = "cancelled".to_string();
                    push_log(t, "Görev birleştirme esnasında iptal edildi.");
                }
                return;
            }

            match mux_res {
                Ok(()) => {
                    final_file_path = final_mp4_path.clone();
                    let out_name = final_mp4_path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("video.mp4")
                        .to_string();
                    let mut tasks = self.tasks.write().await;
                    if let Some(t) = tasks.get_mut(&task_id) {
                        t.status = "completed".to_string();
                        t.output_path = final_mp4_path.to_string_lossy().to_string();
                        t.output_name = out_name.clone();
                        push_log(t, format!("Tamamlandı: {}", out_name));
                    }
                }
                Err(e) => {
                    let _ = std::fs::remove_file(&final_mp4_path);
                    for sp in &written_sub_paths {
                        let _ = tokio::fs::remove_file(sp).await;
                    }
                    let mut tasks = self.tasks.write().await;
                    if let Some(t) = tasks.get_mut(&task_id) {
                        t.status = "error".to_string();
                        push_log(t, format!("FFmpeg mux hatası: {}", e));
                    }
                    return;
                }
            }
        } else if is_mp4 {
            {
                let mut tasks = self.tasks.write().await;
                if let Some(t) = tasks.get_mut(&task_id) {
                    push_log(t, "Segmentler doğrudan FFmpeg pipe ile MP4'e paketleniyor...");
                }
            }
            let is_fmp4 = is_fmp4_segment_dir(&temp_dir, video_prefix, urls.len());
            let mux_res =
                convert_segments_to_mp4(&temp_dir, video_prefix, urls.len(), &output_path, &cancelled)
                    .await;
            match mux_res {
                Ok(()) => {
                    let _ = std::fs::remove_dir_all(&temp_dir);
                    if cancelled.load(Ordering::Relaxed) {
                        let _ = std::fs::remove_file(&output_path);
                        for sp in &written_sub_paths {
                            let _ = tokio::fs::remove_file(sp).await;
                        }
                        let mut tasks = self.tasks.write().await;
                        if let Some(t) = tasks.get_mut(&task_id) {
                            t.status = "cancelled".to_string();
                            push_log(t, "Görev birleştirme esnasında iptal edildi.");
                        }
                        return;
                    }
                    final_file_path = output_path.clone();
                    let out_name = output_path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("video.mp4")
                        .to_string();
                    let mut tasks = self.tasks.write().await;
                    if let Some(t) = tasks.get_mut(&task_id) {
                        t.status = "completed".to_string();
                        t.output_name = out_name.clone();
                        push_log(t, format!("Tamamlandı: {}", out_name));
                    }
                }
                Err(e) => {
                    if cancelled.load(Ordering::Relaxed) {
                        let _ = std::fs::remove_dir_all(&temp_dir);
                        let _ = std::fs::remove_file(&output_path);
                        let _ = std::fs::remove_file(&ts_output_path);
                        for sp in &written_sub_paths {
                            let _ = tokio::fs::remove_file(sp).await;
                        }
                        let mut tasks = self.tasks.write().await;
                        if let Some(t) = tasks.get_mut(&task_id) {
                            t.status = "cancelled".to_string();
                            push_log(t, "Görev birleştirme esnasında iptal edildi.");
                        }
                        return;
                    }
                    if is_fmp4 {
                        let _ = std::fs::remove_dir_all(&temp_dir);
                        let _ = std::fs::remove_file(&output_path);
                        for sp in &written_sub_paths {
                            let _ = tokio::fs::remove_file(sp).await;
                        }
                        let mut tasks = self.tasks.write().await;
                        if let Some(t) = tasks.get_mut(&task_id) {
                            t.status = "error".to_string();
                            push_log(t, format!("fMP4 paketleme hatası: {}", e));
                        }
                        return;
                    }
                    let _ = concat_segments(&temp_dir, video_prefix, urls.len(), &ts_output_path, &cancelled).await;
                    let _ = std::fs::remove_dir_all(&temp_dir);
                    if cancelled.load(Ordering::Relaxed) {
                        let _ = std::fs::remove_file(&ts_output_path);
                        for sp in &written_sub_paths {
                            let _ = tokio::fs::remove_file(sp).await;
                        }
                        let mut tasks = self.tasks.write().await;
                        if let Some(t) = tasks.get_mut(&task_id) {
                            t.status = "cancelled".to_string();
                            push_log(t, "Görev iptal edildi.");
                        }
                        return;
                    }
                    final_file_path = ts_output_path.clone();
                    let ts_name = ts_output_path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("video.ts")
                        .to_string();
                    let mut tasks = self.tasks.write().await;
                    if let Some(t) = tasks.get_mut(&task_id) {
                        t.status = "completed".to_string();
                        t.output_path = ts_output_path.to_string_lossy().to_string();
                        t.output_name = ts_name.clone();
                        push_log(t, format!("MP4 hatası ({}) - TS korundu: {}", e, ts_name));
                    }
                }
            }
        } else {
            let _ = concat_segments(&temp_dir, video_prefix, urls.len(), &ts_output_path, &cancelled).await;
            let _ = std::fs::remove_dir_all(&temp_dir);
            if cancelled.load(Ordering::Relaxed) {
                let _ = std::fs::remove_file(&ts_output_path);
                for sp in &written_sub_paths {
                    let _ = tokio::fs::remove_file(sp).await;
                }
                let mut tasks = self.tasks.write().await;
                if let Some(t) = tasks.get_mut(&task_id) {
                    t.status = "cancelled".to_string();
                    push_log(t, "Görev iptal edildi.");
                }
                return;
            }
            final_file_path = ts_output_path.clone();
            let out_name = ts_output_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("video.ts")
                .to_string();
            let mut tasks = self.tasks.write().await;
            if let Some(t) = tasks.get_mut(&task_id) {
                t.status = "completed".to_string();
                push_log(t, format!("Tamamlandı: {}", out_name));
            }
        }

        // Release FFmpeg slot before optional cloud upload
        drop(_mux_permit);

        self.maybe_upload_transfer(
            &task_id,
            &final_file_path,
            &options,
            default_auto_transfer,
            default_provider,
        )
        .await;
    }

    async fn maybe_upload_transfer(
        &self,
        task_id: &str,
        final_file_path: &Path,
        options: &TaskOptions,
        default_auto_transfer: bool,
        default_provider: String,
    ) {
        let should_upload = options.auto_upload_transfer.unwrap_or(default_auto_transfer);
        if should_upload && final_file_path.exists() {
            let provider = options
                .transfer_provider
                .clone()
                .unwrap_or(default_provider);
            let file_name = final_file_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("video.mp4")
                .to_string();
            let downloads_dir = self.settings.read().await.downloads_dir.clone();
            let size = std::fs::metadata(final_file_path).map(|m| m.len()).unwrap_or(0);

            {
                let mut tasks = self.tasks.write().await;
                if let Some(t) = tasks.get_mut(task_id) {
                    t.transfer_status = Some("uploading".to_string());
                    push_log(t, format!("Bulut transfere yükleniyor ({})...", provider));
                }
            }

            match upload_file_with_fallback(
                &self.client,
                final_file_path,
                &file_name,
                &provider,
                Some(self.egress.clone()),
            )
            .await
            {
                Ok((used_provider, link)) => {
                    let mut records = load_transfers(&downloads_dir);
                    records.insert(
                        file_name.clone(),
                        TransferRecord {
                            file: file_name,
                            provider: used_provider.clone(),
                            url: link.clone(),
                            size,
                            uploaded_at: Utc::now().to_rfc3339(),
                        },
                    );
                    save_transfers(&downloads_dir, &records);

                    let mut tasks = self.tasks.write().await;
                    if let Some(t) = tasks.get_mut(task_id) {
                        t.transfer_status = Some("completed".to_string());
                        t.transfer_provider = Some(used_provider);
                        t.transfer_url = Some(link.clone());
                        push_log(t, format!("Transfer linki hazır: {}", link));
                    }
                }
                Err(e) => {
                    let mut tasks = self.tasks.write().await;
                    if let Some(t) = tasks.get_mut(task_id) {
                        t.transfer_status = Some("error".to_string());
                        push_log(t, format!("Transfer yükleme hatası: {}", e));
                    }
                }
            }
        }
    }
}
