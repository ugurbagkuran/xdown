mod config;
mod decrypter;
mod egress;
mod ffmpeg;
mod hls;
mod http_client;
mod scrapers;
mod subtitles;
mod task_manager;
mod transfer;

use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Path as AxumPath, Query, Request, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use config::{
    load_settings, load_transfers, read_process_rss_mb, save_settings, save_transfers,
    AppSettings, ServerConfig,
};
use egress::EgressTracker;
use ffmpeg::{convert_ts_to_playable_mp4, ensure_cache_dir, generate_video_thumbnail};
use futures_util::StreamExt;
use hls::analyze_url;
use http_client::{build_http_client, origin_from_url};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC};
use reqwest::Client;
use scrapers::animeplease::{
    extract_anime_video, get_anime_detail, is_animeplease_url, search_anime,
};
use scrapers::dizibal::{extract_series_video, get_series_detail, search_series};
use scrapers::fullhdfilmizle::{
    extract_movie_player, extract_stream_from_iframe, fetch_player_iframe_url, search_movies,
    SearchItem,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::net::SocketAddr;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use task_manager::{QueueEpisodeInput, SubtitleInput, TaskManager, TaskOptions};
use tokio::sync::RwLock;
use tower::ServiceExt;
use tower_http::services::{ServeDir, ServeFile};
use transfer::TransferManager;

const PATH_ENCODE_SET: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~');

#[derive(Clone)]
struct AppState {
    config: Arc<ServerConfig>,
    settings: Arc<RwLock<AppSettings>>,
    client: Client,
    task_mgr: TaskManager,
    transfer_mgr: TransferManager,
    egress: EgressTracker,
}

fn format_bytes(bytes: u64) -> String {
    if bytes == 0 {
        return "0 B".to_string();
    }
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut val = bytes as f64;
    let mut idx = 0;
    while val >= 1024.0 && idx < UNITS.len() - 1 {
        val /= 1024.0;
        idx += 1;
    }
    if val >= 10.0 || idx == 0 {
        format!("{:.0} {}", val, UNITS[idx])
    } else {
        format!("{:.1} {}", val, UNITS[idx])
    }
}

fn egress_json_fields(egress: &EgressTracker, limit_gb: u64) -> (String, u64, String, u64, u64, f64) {
    let (month, bytes) = egress.snapshot();
    let limit_bytes = limit_gb.max(1).saturating_mul(1_073_741_824);
    let pct = ((bytes as f64 / limit_bytes as f64) * 1000.0).round() / 10.0;
    (
        month,
        bytes,
        format_bytes(bytes),
        limit_gb.max(1),
        limit_bytes,
        pct.clamp(0.0, 999.9),
    )
}

fn resolve_safe_file(base_dir: &str, file_param: &str) -> Option<(String, PathBuf)> {
    let decoded = percent_encoding::percent_decode_str(file_param)
        .decode_utf8()
        .ok()?
        .to_string();
    let candidate = Path::new(&decoded);
    let file_name = candidate.file_name()?.to_str()?.to_string();
    if file_name.is_empty() || file_name == "." || file_name == ".." {
        return None;
    }
    if file_name.contains('/') || file_name.contains('\\') {
        return None;
    }
    let full = Path::new(base_dir).join(&file_name);
    for comp in Path::new(&file_name).components() {
        if !matches!(comp, Component::Normal(_)) {
            return None;
        }
    }
    Some((file_name, full))
}

fn subtitle_lang_label(lang: &str) -> String {
    let low = lang.trim().to_lowercase();
    let (base, num) = {
        let digits_start = low
            .char_indices()
            .find(|(_, c)| c.is_ascii_digit())
            .map(|(i, _)| i);
        match digits_start {
            Some(i) if i > 0 => (&low[..i], &low[i..]),
            _ => (low.as_str(), ""),
        }
    };
    let name = match base {
        "tr" | "tur" => "Türkçe",
        "en" | "eng" => "English",
        "de" | "deu" => "Deutsch",
        "es" | "spa" => "Español",
        "fr" | "fra" => "Français",
        "ar" | "ara" => "العربية",
        "pt" | "por" => "Português",
        "" => "Bilinmeyen",
        other => return other.to_uppercase(),
    };
    if num.is_empty() {
        name.to_string()
    } else {
        format!("{} {}", name, num)
    }
}

fn find_subtitles_for_stem(all_files: &[String], stem: &str) -> Vec<Value> {
    let prefix = format!("{}.", stem);
    let mut found: Vec<(u8, String, Value)> = Vec::new();
    for name in all_files {
        let Some(after_prefix) = name.strip_prefix(&prefix) else {
            continue;
        };
        let low_after = after_prefix.to_lowercase();
        let (lang_raw, ext) = if low_after.ends_with(".vtt") {
            (&after_prefix[..after_prefix.len() - 4], "vtt")
        } else if low_after.ends_with(".srt") {
            (&after_prefix[..after_prefix.len() - 4], "srt")
        } else {
            continue;
        };
        // Strict lang segment: no extra dots so "One_Piece.2024.tr.vtt" doesn't match "One_Piece.mp4"
        if lang_raw.contains('.') {
            continue;
        }
        let lang = if lang_raw.trim().is_empty() {
            "tr".to_string()
        } else {
            lang_raw.trim().to_lowercase()
        };
        let priority = if lang.starts_with("tr") {
            0
        } else if lang.starts_with("en") {
            1
        } else {
            2
        };
        let encoded = percent_encoding::utf8_percent_encode(name, PATH_ENCODE_SET).to_string();
        found.push((
            priority,
            lang.clone(),
            json!({
                "lang": lang,
                "label": subtitle_lang_label(&lang),
                "file": name,
                "ext": ext,
                "src": format!("/downloads/{}", encoded),
            }),
        ));
    }
    found.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    found.into_iter().map(|(_, _, v)| v).collect()
}

fn video_stem_from_subtitle_name(sub_file: &str) -> String {
    let without_ext = sub_file
        .strip_suffix(".vtt")
        .or_else(|| sub_file.strip_suffix(".VTT"))
        .or_else(|| sub_file.strip_suffix(".srt"))
        .or_else(|| sub_file.strip_suffix(".SRT"))
        .unwrap_or(sub_file);
    // Strip trailing .<lang> (e.g. ".tr", ".en", ".tr2") if short alphanumeric tag
    if let Some((stem, tag)) = without_ext.rsplit_once('.') {
        if !stem.is_empty()
            && !tag.is_empty()
            && tag.len() <= 8
            && tag.chars().all(|c| c.is_ascii_alphanumeric())
        {
            return stem.to_string();
        }
    }
    without_ext.to_string()
}

async fn basic_auth_middleware(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    if let (Some(user), Some(pass)) = (&state.config.auth_user, &state.config.auth_pass) {
        let expected = format!("{}:{}", user, pass);
        let authorized = req
            .headers()
            .get(header::AUTHORIZATION)
            .and_then(|hv| hv.to_str().ok())
            .and_then(|s| s.strip_prefix("Basic "))
            .and_then(|b64| BASE64.decode(b64.trim()).ok())
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .map(|decoded| decoded == expected)
            .unwrap_or(false);

        if !authorized {
            return Response::builder()
                .status(StatusCode::UNAUTHORIZED)
                .header(header::WWW_AUTHENTICATE, "Basic realm=\"xdown\"")
                .body(Body::from("Unauthorized"))
                .unwrap();
        }
    }
    next.run(req).await
}

async fn no_cache_api_middleware(req: Request, next: Next) -> Response {
    let mut resp = next.run(req).await;
    let headers = resp.headers_mut();
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-store, no-cache, must-revalidate, proxy-revalidate"),
    );
    headers.insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
    headers.insert(header::EXPIRES, HeaderValue::from_static("0"));
    resp
}

async fn static_cache_and_guard_middleware(req: Request, next: Next) -> Response {
    let raw_decoded = percent_encoding::percent_decode_str(req.uri().path())
        .decode_utf8_lossy()
        .to_lowercase();
    let mut p = String::with_capacity(raw_decoded.len());
    let mut prev_slash = false;
    for ch in raw_decoded.chars() {
        if ch == '/' {
            if !prev_slash {
                p.push('/');
            }
            prev_slash = true;
        } else {
            p.push(ch);
            prev_slash = false;
        }
    }
    let blocked = p == "/settings.json"
        || p.ends_with("/settings.json")
        || p.starts_with("/.git")
        || p.contains("/.git/")
        || p.starts_with("/rust-server")
        || p.ends_with(".env")
        || p.ends_with(".log")
        || p == "/server.js"
        || p == "/main.js"
        || p == "/package.json"
        || p == "/package-lock.json";
    if blocked {
        return (StatusCode::NOT_FOUND, "Not Found").into_response();
    }
    let mut resp = next.run(req).await;
    if p == "/"
        || p.ends_with(".html")
        || p.ends_with(".js")
        || p.ends_with(".css")
        || p.ends_with(".json")
    {
        resp.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-cache, must-revalidate"),
        );
    }
    resp
}

async fn health_handler(State(state): State<AppState>) -> impl IntoResponse {
    let active_tasks = state.task_mgr.active_tasks_count().await;
    let total_tasks = state.task_mgr.tasks.read().await.len();
    let settings = state.settings.read().await.clone();
    let (egress_month, egress_bytes, egress_fmt, egress_limit_gb, egress_limit_bytes, egress_pct) =
        egress_json_fields(&state.egress, settings.egress_limit_gb);
    Json(json!({
        "success": true,
        "runtime": "rust",
        "version": env!("CARGO_PKG_VERSION"),
        "rssMb": read_process_rss_mb(),
        "activeTasks": active_tasks,
        "totalTasks": total_tasks,
        "maxConcurrentTasks": settings.max_concurrent_tasks,
        "maxConcurrency": settings.max_concurrency,
        "downloadsDir": settings.downloads_dir,
        "egressMonth": egress_month,
        "egressBytes": egress_bytes,
        "egressFormatted": egress_fmt,
        "egressLimitGb": egress_limit_gb,
        "egressLimitBytes": egress_limit_bytes,
        "egressPercent": egress_pct,
    }))
}

async fn log_handler(Json(payload): Json<Value>) -> impl IntoResponse {
    let log_type = payload.get("type").and_then(|v| v.as_str()).unwrap_or("ERROR");
    let msg = payload.get("message").and_then(|v| v.as_str()).unwrap_or("");
    eprintln!("[CLIENT {}] {}", log_type, msg);
    StatusCode::OK
}

async fn select_folder_handler() -> impl IntoResponse {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({
            "success": false,
            "error": "Sunucu modunda klasör seçici kullanılamaz; yolu doğrudan yazabilirsiniz."
        })),
    )
}

async fn get_settings_handler(State(state): State<AppState>) -> impl IntoResponse {
    let settings = state.settings.read().await.clone();
    Json(json!({ "success": true, "settings": settings }))
}

async fn save_settings_handler(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    let mut s = state.settings.write().await;

    if let Some(dir) = body.get("downloadsDir").and_then(|v| v.as_str()) {
        let trimmed = dir.trim();
        if !trimmed.is_empty() {
            if let Err(e) = std::fs::create_dir_all(trimmed) {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({
                        "success": false,
                        "error": format!("Klasör yolu geçersiz veya erişim yetkisi yok: {}", e)
                    })),
                );
            }
            s.downloads_dir = trimmed.to_string();
            state.egress.set_downloads_dir(trimmed.to_string());
        }
    }

    if let Some(v) = body.get("maxConcurrency").and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok()))) {
        s.max_concurrency = (v as usize).clamp(1, 32);
    }
    if let Some(v) = body.get("maxConcurrentTasks").and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok()))) {
        s.max_concurrent_tasks = (v as usize).clamp(1, 10);
    }
    if let Some(v) = body.get("maxGlobalConnections").and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok()))) {
        s.max_global_connections = (v as usize).clamp(4, 64);
    }
    if let Some(v) = body.get("showNotifications").and_then(|v| v.as_bool()) {
        s.show_notifications = v;
    }
    if let Some(v) = body.get("defaultPlaybackSpeed").and_then(|v| v.as_f64().or_else(|| v.as_str().and_then(|s| s.parse().ok()))) {
        s.default_playback_speed = v.clamp(0.25, 4.0);
    }
    if let Some(v) = body.get("autoUploadTransfer").and_then(|v| v.as_bool()) {
        s.auto_upload_transfer = v;
    }
    if let Some(v) = body.get("transferProvider").and_then(|v| v.as_str()) {
        if v == "gofile" || v == "buzzheavier" {
            s.transfer_provider = v.to_string();
        }
    }
    if let Some(v) = body.get("relayUrl").and_then(|v| v.as_str()) {
        s.relay_url = v.trim().trim_end_matches('/').to_string();
    }
    if let Some(v) = body.get("relayToken").and_then(|v| v.as_str()) {
        s.relay_token = v.trim().to_string();
    }
    if let Some(v) = body.get("egressLimitGb").and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok()))) {
        s.egress_limit_gb = v.clamp(1, 100_000);
    }

    if let Err(e) = save_settings(&state.config.static_dir, &s) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({
                "success": false,
                "error": format!("Ayarlar diske yazılamadı: {}", e)
            })),
        );
    }
    (StatusCode::OK, Json(json!({ "success": true, "settings": s.clone() })))
}

#[derive(Deserialize)]
struct SearchQuery {
    q: Option<String>,
    #[serde(rename = "type")]
    item_type: Option<String>,
}

fn fold_search_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            'ı' | 'İ' | 'I' => out.push('i'),
            'ş' | 'Ş' => out.push('s'),
            'ğ' | 'Ğ' => out.push('g'),
            'ü' | 'Ü' => out.push('u'),
            'ö' | 'Ö' => out.push('o'),
            'ç' | 'Ç' => out.push('c'),
            c => {
                for lc in c.to_lowercase() {
                    out.push(lc);
                }
            }
        }
    }
    out
}

fn interleave_search_results(
    movies: Vec<SearchItem>,
    series: Vec<SearchItem>,
    animes: Vec<SearchItem>,
    query: &str,
) -> Vec<SearchItem> {
    let q_norm = fold_search_text(query.trim());
    let mut exact = Vec::new();
    let mut m_rest = Vec::new();
    let mut s_rest = Vec::new();
    let mut a_rest = Vec::new();

    for (items, dest) in [
        (movies, &mut m_rest),
        (series, &mut s_rest),
        (animes, &mut a_rest),
    ] {
        for item in items {
            if !q_norm.is_empty() && fold_search_text(item.title.trim()) == q_norm {
                exact.push(item);
            } else {
                dest.push(item);
            }
        }
    }

    let max_len = m_rest.len().max(s_rest.len()).max(a_rest.len());
    let mut merged = Vec::with_capacity(exact.len() + m_rest.len() + s_rest.len() + a_rest.len());
    merged.extend(exact);

    let mut mi = m_rest.into_iter();
    let mut si = s_rest.into_iter();
    let mut ai = a_rest.into_iter();
    for _ in 0..max_len {
        if let Some(x) = mi.next() {
            merged.push(x);
        }
        if let Some(x) = si.next() {
            merged.push(x);
        }
        if let Some(x) = ai.next() {
            merged.push(x);
        }
    }
    merged
}

async fn search_handler(
    State(state): State<AppState>,
    Query(q): Query<SearchQuery>,
) -> impl IntoResponse {
    let Some(query) = q.q.filter(|s| !s.trim().is_empty()) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "success": false, "error": "Arama terimi gerekli." })),
        );
    };

    let res = match q.item_type.as_deref().unwrap_or("all") {
        "movie" => search_movies(&state.client, &query).await,
        "series" => search_series(&state.client, &query).await,
        "anime" => search_anime(&state.client, &query).await,
        _ => {
            let (m_res, s_res, a_res) = tokio::join!(
                search_movies(&state.client, &query),
                search_series(&state.client, &query),
                search_anime(&state.client, &query)
            );
            let mut errs = Vec::new();
            let movies = match m_res {
                Ok(v) => v,
                Err(e) => {
                    errs.push(format!("Film: {}", e));
                    Vec::new()
                }
            };
            let series = match s_res {
                Ok(v) => v,
                Err(e) => {
                    errs.push(format!("Dizi: {}", e));
                    Vec::new()
                }
            };
            let animes = match a_res {
                Ok(v) => v,
                Err(e) => {
                    errs.push(format!("Anime: {}", e));
                    Vec::new()
                }
            };
            if errs.len() == 3 {
                Err(errs.join(" | "))
            } else {
                Ok(interleave_search_results(movies, series, animes, &query))
            }
        }
    };

    match res {
        Ok(films) => (StatusCode::OK, Json(json!({ "success": true, "films": films }))),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "success": false, "error": e })),
        ),
    }
}

#[derive(Deserialize)]
struct UrlQuery {
    url: Option<String>,
}

async fn extract_player_handler(
    State(state): State<AppState>,
    Query(q): Query<UrlQuery>,
) -> impl IntoResponse {
    let Some(url) = q.url.filter(|s| !s.trim().is_empty()) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "success": false, "error": "URL gerekli." })),
        );
    };

    match extract_movie_player(&state.client, &url).await {
        Ok(info) => {
            let mut val = serde_json::to_value(info).unwrap_or(json!({}));
            if let Some(obj) = val.as_object_mut() {
                obj.insert("success".to_string(), json!(true));
            }
            (StatusCode::OK, Json(val))
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "success": false, "error": e })),
        ),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExtractStreamQuery {
    post_id: Option<String>,
    nonce: Option<String>,
    player: Option<String>,
    film_url: Option<String>,
    part_key: Option<String>,
    ajax_url: Option<String>,
}

async fn extract_stream_handler(
    State(state): State<AppState>,
    Query(q): Query<ExtractStreamQuery>,
) -> impl IntoResponse {
    let (Some(post_id), Some(nonce)) = (q.post_id.filter(|s| !s.is_empty()), q.nonce.filter(|s| !s.is_empty())) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "success": false, "error": "postId ve nonce gerekli." })),
        );
    };

    let requested = q.player.as_deref().unwrap_or("SetPlay");
    let candidates = [
        requested,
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
    let mut seen = HashSet::new();
    let unique_players: Vec<&str> = candidates
        .into_iter()
        .filter(|p| seen.insert(p.to_string()))
        .collect();

    let film_origin = q
        .film_url
        .as_deref()
        .and_then(origin_from_url)
        .map(|o| format!("{}/", o))
        .unwrap_or_else(|| "https://www.fullhdfilmizle.fit/".to_string());

    let part_key = q.part_key.as_deref().unwrap_or("");

    for player_name in unique_players {
        let Ok(Some(iframe)) = fetch_player_iframe_url(
            &state.client,
            &post_id,
            &nonce,
            player_name,
            q.film_url.as_deref(),
            part_key,
            q.ajax_url.as_deref(),
        )
        .await
        else {
            continue;
        };

        if let Ok(Some(info)) = extract_stream_from_iframe(&state.client, &iframe, &film_origin).await {
            return (
                StatusCode::OK,
                Json(json!({
                    "success": true,
                    "manifestUrl": info.manifest_url,
                    "iframeUrl": info.iframe_url,
                    "streamReferer": info.stream_referer,
                    "usedPlayer": player_name,
                    "sp": info.sp,
                    "spT": info.sp_t,
                    "subtitles": info.subtitles,
                    "candidateUrls": info.candidate_urls,
                })),
            );
        }
    }

    (
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(json!({
            "success": false,
            "error": "Hiçbir oynatıcıdan Manifest URL alınamadı. Site yapısı değişmiş olabilir."
        })),
    )
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AnalyzeQuery {
    url: Option<String>,
    referer: Option<String>,
    quality: Option<String>,
    audio_url: Option<String>,
    audio_lang: Option<String>,
    sp: Option<String>,
    sp_t: Option<String>,
}

async fn analyze_handler(
    State(state): State<AppState>,
    Query(q): Query<AnalyzeQuery>,
) -> impl IntoResponse {
    let Some(url) = q.url.filter(|s| !s.is_empty()) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "success": false, "error": "URL parametresi gerekli." })),
        );
    };
    let sp_t_num = q.sp_t.as_deref().and_then(|s| s.parse::<i64>().ok());

    match analyze_url(
        &state.client,
        &url,
        q.referer.as_deref(),
        q.quality.as_deref(),
        q.audio_url.as_deref(),
        q.audio_lang.as_deref(),
        q.sp.as_deref(),
        sp_t_num,
    )
    .await
    {
        Ok(res) => (StatusCode::OK, Json(serde_json::to_value(res).unwrap_or(json!({})))),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "success": false, "error": e })),
        ),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DownloadBody {
    urls: Vec<String>,
    #[serde(default)]
    method: Option<String>,
    #[serde(default)]
    key: Option<String>,
    #[serde(default)]
    iv: Option<String>,
    #[serde(default)]
    strip_bytes: Option<usize>,
    #[serde(default)]
    media_sequence: Option<u64>,
    #[serde(default)]
    has_init_segment: bool,
    #[serde(default)]
    audio_urls: Option<Vec<String>>,
    #[serde(default)]
    audio_method: Option<String>,
    #[serde(default)]
    audio_key: Option<String>,
    #[serde(default)]
    audio_iv: Option<String>,
    #[serde(default)]
    audio_strip_bytes: Option<usize>,
    #[serde(default)]
    audio_media_sequence: Option<u64>,
    #[serde(default)]
    audio_has_init_segment: bool,
    #[serde(default)]
    concurrency: Option<usize>,
    #[serde(default)]
    output_name: Option<String>,
    #[serde(default)]
    referer: Option<String>,
    #[serde(default)]
    subtitles: Option<Vec<SubtitleInput>>,
    #[serde(default)]
    auto_upload_transfer: Option<bool>,
    #[serde(default)]
    transfer_provider: Option<String>,
}

async fn download_handler(
    State(state): State<AppState>,
    Json(body): Json<DownloadBody>,
) -> impl IntoResponse {
    if body.urls.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "success": false, "error": "İndirilecek URL listesi geçersiz." })),
        );
    }
    let output_name = body
        .output_name
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format!("video_{}.mp4", chrono::Utc::now().timestamp()));

    let opts = TaskOptions {
        method: body.method.unwrap_or_else(|| "none".to_string()),
        key: body.key.unwrap_or_default(),
        iv: body.iv.unwrap_or_default(),
        strip_bytes: body.strip_bytes.unwrap_or(0),
        media_sequence: body.media_sequence.unwrap_or(0),
        has_init_segment: body.has_init_segment,
        audio_urls: body.audio_urls.unwrap_or_default(),
        audio_method: body.audio_method.unwrap_or_else(|| "none".to_string()),
        audio_key: body.audio_key.unwrap_or_default(),
        audio_iv: body.audio_iv.unwrap_or_default(),
        audio_strip_bytes: body.audio_strip_bytes.unwrap_or(0),
        audio_media_sequence: body.audio_media_sequence.unwrap_or(0),
        audio_has_init_segment: body.audio_has_init_segment,
        concurrency: body.concurrency,
        referer: body.referer.unwrap_or_default(),
        subtitles: body.subtitles.unwrap_or_default(),
        auto_upload_transfer: body.auto_upload_transfer,
        transfer_provider: body.transfer_provider,
    };

    let task_id = state.task_mgr.enqueue_download(body.urls, output_name, opts).await;
    (StatusCode::OK, Json(json!({ "success": true, "taskId": task_id })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct QueueEpisodesBody {
    series_title: String,
    episodes: Vec<QueueEpisodeInput>,
    #[serde(default)]
    lang: Option<String>,
    #[serde(default)]
    quality: Option<String>,
    #[serde(default)]
    auto_transfer: Option<bool>,
    #[serde(default)]
    transfer_provider: Option<String>,
}

async fn queue_episodes_handler(
    State(state): State<AppState>,
    Json(body): Json<QueueEpisodesBody>,
) -> impl IntoResponse {
    if body.episodes.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "success": false, "error": "İndirilecek bölüm seçilmedi." })),
        );
    }
    let task_ids = state
        .task_mgr
        .queue_episodes(
            body.series_title,
            body.episodes,
            body.lang,
            body.quality,
            body.auto_transfer,
            body.transfer_provider,
        )
        .await;
    (
        StatusCode::OK,
        Json(json!({
            "success": true,
            "count": task_ids.len(),
            "taskIds": task_ids,
        })),
    )
}

async fn list_tasks_handler(State(state): State<AppState>) -> impl IntoResponse {
    let tasks = state.task_mgr.list_tasks().await;
    Json(json!({ "success": true, "tasks": tasks }))
}

async fn task_status_handler(
    State(state): State<AppState>,
    AxumPath(task_id): AxumPath<String>,
) -> impl IntoResponse {
    match state.task_mgr.get_task(&task_id).await {
        Some(t) => (StatusCode::OK, Json(serde_json::to_value(t).unwrap_or(json!({})))),
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "Görev bulunamadı." })),
        ),
    }
}

async fn task_cancel_handler(
    State(state): State<AppState>,
    AxumPath(task_id): AxumPath<String>,
) -> impl IntoResponse {
    if state.task_mgr.cancel_task(&task_id).await {
        (StatusCode::OK, Json(json!({ "success": true })))
    } else {
        (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "Görev bulunamadı." })),
        )
    }
}

async fn series_detail_handler(
    State(state): State<AppState>,
    Query(q): Query<UrlQuery>,
) -> impl IntoResponse {
    let Some(url) = q.url.filter(|s| !s.trim().is_empty()) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "success": false, "error": "Dizi URL'si gerekli." })),
        );
    };
    let res = if is_animeplease_url(&url) {
        get_anime_detail(&state.client, &url).await
    } else {
        get_series_detail(&state.client, &url).await
    };
    match res {
        Ok(seasons) => (StatusCode::OK, Json(json!({ "success": true, "seasons": seasons }))),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "success": false, "error": e })),
        ),
    }
}

async fn extract_series_video_handler(
    State(state): State<AppState>,
    Query(q): Query<UrlQuery>,
) -> impl IntoResponse {
    let Some(url) = q.url.filter(|s| !s.trim().is_empty()) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "success": false, "error": "Bölüm URL'si gerekli." })),
        );
    };
    let res = if is_animeplease_url(&url) {
        extract_anime_video(&state.client, &url).await
    } else {
        extract_series_video(&state.client, &url).await
    };
    match res {
        Ok(streams) => (StatusCode::OK, Json(json!({ "success": true, "streams": streams }))),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "success": false, "error": e })),
        ),
    }
}

async fn downloads_list_handler(State(state): State<AppState>) -> impl IntoResponse {
    let downloads_dir = state.settings.read().await.downloads_dir.clone();
    let dir_path = Path::new(&downloads_dir);
    if !dir_path.exists() {
        return Json(json!({ "success": true, "files": [] }));
    }

    let transfers = load_transfers(&downloads_dir);
    let mut all_names: Vec<String> = Vec::new();
    let mut video_entries: Vec<(String, std::fs::Metadata)> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir_path) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            all_names.push(name.clone());
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .map(|s| s.to_lowercase())
                .unwrap_or_default();
            if ext == "mp4" || ext == "ts" {
                if let Ok(meta) = entry.metadata() {
                    video_entries.push((name, meta));
                }
            }
        }
    }

    let mut files = Vec::with_capacity(video_entries.len());
    for (name, meta) in video_entries {
        let created_dt: chrono::DateTime<chrono::Utc> = meta
            .modified()
            .or_else(|_| meta.created())
            .map(Into::into)
            .unwrap_or_else(|_| chrono::Utc::now());
        let encoded = percent_encoding::utf8_percent_encode(&name, PATH_ENCODE_SET).to_string();
        let transfer_info = transfers.get(&name).map(|t| {
            json!({
                "provider": t.provider,
                "url": t.url,
                "uploadedAt": t.uploaded_at,
            })
        });
        let stem = Path::new(&name)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(&name);
        let subs = find_subtitles_for_stem(&all_names, stem);
        files.push((
            created_dt.timestamp_millis(),
            json!({
                "name": name,
                "size": meta.len(),
                "createdAt": created_dt.to_rfc3339(),
                "path": format!("/downloads/{}", encoded),
                "transfer": transfer_info,
                "subtitles": subs,
            }),
        ));
    }
    files.sort_by(|a, b| b.0.cmp(&a.0));
    let out: Vec<Value> = files.into_iter().map(|(_, v)| v).collect();
    Json(json!({ "success": true, "files": out }))
}

#[derive(Deserialize)]
struct FileQuery {
    file: Option<String>,
}

async fn serve_file_with_range(
    req: Request,
    file_path: PathBuf,
    attachment_name: Option<String>,
    egress: &EgressTracker,
) -> Response {
    let mut resp = match ServeFile::new(file_path).oneshot(req).await {
        Ok(r) => r.into_response(),
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Dosya okuma hatası: {}", e),
            )
                .into_response();
        }
    };
    if let Some(name) = attachment_name {
        let safe_ascii: String = name
            .chars()
            .map(|c| if c.is_ascii() && c != '"' && c != '\\' { c } else { '_' })
            .collect();
        let encoded = percent_encoding::utf8_percent_encode(&name, PATH_ENCODE_SET);
        let disp = format!("attachment; filename=\"{}\"; filename*=UTF-8''{}", safe_ascii, encoded);
        if let Ok(hv) = HeaderValue::from_str(&disp) {
            resp.headers_mut().insert(header::CONTENT_DISPOSITION, hv);
        }
    }
    if resp.status() == StatusCode::OK || resp.status() == StatusCode::PARTIAL_CONTENT {
        let egress_c = egress.clone();
        let (parts, body) = resp.into_parts();
        let counted_stream = body.into_data_stream().inspect(move |res| {
            if let Ok(bytes) = res {
                egress_c.add_bytes(bytes.len() as u64);
            }
        });
        return Response::from_parts(parts, Body::from_stream(counted_stream));
    }
    resp
}

async fn download_file_handler(
    State(state): State<AppState>,
    Query(q): Query<FileQuery>,
    req: Request,
) -> Response {
    let Some(file_param) = q.file else {
        return (StatusCode::BAD_REQUEST, "Dosya parametresi gerekli.").into_response();
    };
    let downloads_dir = state.settings.read().await.downloads_dir.clone();
    let Some((file_name, file_path)) = resolve_safe_file(&downloads_dir, &file_param) else {
        return (StatusCode::BAD_REQUEST, "Geçersiz dosya.").into_response();
    };
    if !file_path.exists() || !file_path.is_file() {
        return (StatusCode::NOT_FOUND, "Dosya bulunamadı.").into_response();
    }
    serve_file_with_range(req, file_path, Some(file_name), &state.egress).await
}

async fn dynamic_downloads_handler(
    State(state): State<AppState>,
    AxumPath(file_param): AxumPath<String>,
    req: Request,
) -> Response {
    let downloads_dir = state.settings.read().await.downloads_dir.clone();
    let Some((_, file_path)) = resolve_safe_file(&downloads_dir, &file_param) else {
        return (StatusCode::BAD_REQUEST, "Geçersiz dosya.").into_response();
    };
    if !file_path.exists() || !file_path.is_file() {
        return (StatusCode::NOT_FOUND, "Dosya bulunamadı.").into_response();
    }
    serve_file_with_range(req, file_path, None, &state.egress).await
}

async fn dynamic_playable_cache_handler(
    State(state): State<AppState>,
    AxumPath(file_param): AxumPath<String>,
    req: Request,
) -> Response {
    let downloads_dir = state.settings.read().await.downloads_dir.clone();
    let cache_dir = Path::new(&downloads_dir).join(".playable-cache");
    let Some((_, file_path)) = resolve_safe_file(&cache_dir.to_string_lossy(), &file_param) else {
        return (StatusCode::BAD_REQUEST, "Geçersiz dosya.").into_response();
    };
    if !file_path.exists() || !file_path.is_file() {
        return (StatusCode::NOT_FOUND, "Dosya bulunamadı.").into_response();
    }
    serve_file_with_range(req, file_path, None, &state.egress).await
}

async fn video_subtitles_handler(
    State(state): State<AppState>,
    Query(q): Query<FileQuery>,
) -> impl IntoResponse {
    let Some(file_param) = q.file else {
        return (StatusCode::BAD_REQUEST, Json(json!({ "success": false, "error": "Gecersiz dosya." })));
    };
    let downloads_dir = state.settings.read().await.downloads_dir.clone();
    let Some((file_name, file_path)) = resolve_safe_file(&downloads_dir, &file_param) else {
        return (StatusCode::BAD_REQUEST, Json(json!({ "success": false, "error": "Gecersiz dosya." })));
    };
    if !file_path.exists() || !file_path.is_file() {
        return (StatusCode::NOT_FOUND, Json(json!({ "success": false, "error": "Video dosyasi bulunamadi." })));
    }

    let base_name = Path::new(&file_name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(&file_name);

    let mut all_names = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&downloads_dir) {
        for entry in entries.flatten() {
            if entry.path().is_file() {
                all_names.push(entry.file_name().to_string_lossy().to_string());
            }
        }
    }
    let subtitles = find_subtitles_for_stem(&all_names, base_name);
    (StatusCode::OK, Json(json!({ "success": true, "subtitles": subtitles })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DownloadSubtitleQuery {
    file: Option<String>,
    format: Option<String>,
    match_video: Option<String>,
    offset: Option<f64>,
}

async fn download_subtitle_handler(
    State(state): State<AppState>,
    Query(q): Query<DownloadSubtitleQuery>,
) -> Response {
    let Some(file_param) = q.file else {
        return (StatusCode::BAD_REQUEST, "Dosya parametresi gerekli.").into_response();
    };
    let downloads_dir = state.settings.read().await.downloads_dir.clone();
    let Some((file_name, file_path)) = resolve_safe_file(&downloads_dir, &file_param) else {
        return (StatusCode::BAD_REQUEST, "Geçersiz dosya.").into_response();
    };
    let low = file_name.to_lowercase();
    if !low.ends_with(".vtt") && !low.ends_with(".srt") {
        return (StatusCode::BAD_REQUEST, "Yalnızca altyazı dosyaları indirilebilir.").into_response();
    }
    let Ok(raw_text) = tokio::fs::read_to_string(&file_path).await else {
        return (StatusCode::NOT_FOUND, "Altyazı dosyası bulunamadı.").into_response();
    };

    let want_srt = !q.format.as_deref().map(|f| f.eq_ignore_ascii_case("vtt")).unwrap_or(false);
    let offset = q.offset.unwrap_or(0.0).clamp(-300.0, 300.0);
    let match_video = q.match_video.as_deref().unwrap_or("1") != "0";

    let (body, ext, content_type) = if want_srt {
        (
            subtitles::convert_to_srt(&raw_text, offset),
            "srt",
            "application/x-subrip; charset=utf-8",
        )
    } else {
        (
            subtitles::shift_vtt(&raw_text, offset),
            "vtt",
            "text/vtt; charset=utf-8",
        )
    };

    let out_name = if match_video {
        format!("{}.{}", video_stem_from_subtitle_name(&file_name), ext)
    } else {
        let base = file_name
            .strip_suffix(".vtt")
            .or_else(|| file_name.strip_suffix(".VTT"))
            .or_else(|| file_name.strip_suffix(".srt"))
            .or_else(|| file_name.strip_suffix(".SRT"))
            .unwrap_or(&file_name);
        format!("{}.{}", base, ext)
    };

    let safe_ascii: String = out_name
        .chars()
        .map(|c| if c.is_ascii() && c != '"' && c != '\\' { c } else { '_' })
        .collect();
    let encoded = percent_encoding::utf8_percent_encode(&out_name, PATH_ENCODE_SET);
    let disp = format!("attachment; filename=\"{}\"; filename*=UTF-8''{}", safe_ascii, encoded);

    let mut resp = Response::new(Body::from(body));
    resp.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    if let Ok(hv) = HeaderValue::from_str(&disp) {
        resp.headers_mut().insert(header::CONTENT_DISPOSITION, hv);
    }
    resp
}

#[derive(Deserialize)]
struct DownloadSubsZipQuery {
    files: Option<String>,
    name: Option<String>,
    offset: Option<f64>,
}

async fn download_subtitles_zip_handler(
    State(state): State<AppState>,
    Query(q): Query<DownloadSubsZipQuery>,
) -> Response {
    let Some(files_raw) = q.files.filter(|s| !s.trim().is_empty()) else {
        return (StatusCode::BAD_REQUEST, "Dosya listesi gerekli.").into_response();
    };
    let downloads_dir = state.settings.read().await.downloads_dir.clone();
    let offset = q.offset.unwrap_or(0.0).clamp(-300.0, 300.0);

    let mut entries: Vec<(String, Vec<u8>)> = Vec::new();
    let mut used_names: HashSet<String> = HashSet::new();

    for raw_item in files_raw.split(',') {
        let item = raw_item.trim();
        if item.is_empty() {
            continue;
        }
        let Some((file_name, file_path)) = resolve_safe_file(&downloads_dir, item) else {
            continue;
        };
        let low = file_name.to_lowercase();
        if !low.ends_with(".vtt") && !low.ends_with(".srt") {
            continue;
        }
        let Ok(raw_text) = tokio::fs::read_to_string(&file_path).await else {
            continue;
        };
        let srt = subtitles::convert_to_srt(&raw_text, offset);
        let mut entry_name = format!("{}.srt", video_stem_from_subtitle_name(&file_name));
        if !used_names.insert(entry_name.clone()) {
            let base = file_name
                .strip_suffix(".vtt")
                .or_else(|| file_name.strip_suffix(".srt"))
                .unwrap_or(&file_name);
            entry_name = format!("{}.srt", base);
            used_names.insert(entry_name.clone());
        }
        entries.push((entry_name, srt.into_bytes()));
    }

    if entries.is_empty() {
        return (StatusCode::NOT_FOUND, "İndirilecek altyazı bulunamadı.").into_response();
    }

    let zip_bytes = subtitles::build_store_zip(&entries);
    let raw_zip_name = q.name.as_deref().unwrap_or("altyazilar_srt.zip");
    let clean_zip: String = raw_zip_name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
        .collect();
    let zip_name = if clean_zip.to_lowercase().ends_with(".zip") {
        clean_zip
    } else if clean_zip.is_empty() {
        "altyazilar_srt.zip".to_string()
    } else {
        format!("{}.zip", clean_zip)
    };

    let mut resp = Response::new(Body::from(zip_bytes));
    resp.headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static("application/zip"));
    if let Ok(hv) = HeaderValue::from_str(&format!("attachment; filename=\"{}\"", zip_name)) {
        resp.headers_mut().insert(header::CONTENT_DISPOSITION, hv);
    }
    resp
}

async fn video_thumbnail_handler(
    State(state): State<AppState>,
    Query(q): Query<FileQuery>,
    req: Request,
) -> Response {
    let Some(file_param) = q.file else {
        return (StatusCode::BAD_REQUEST, "Gecersiz dosya.").into_response();
    };
    let downloads_dir = state.settings.read().await.downloads_dir.clone();
    let Some((file_name, file_path)) = resolve_safe_file(&downloads_dir, &file_param) else {
        return (StatusCode::BAD_REQUEST, "Gecersiz dosya.").into_response();
    };
    if !file_path.exists() || !file_path.is_file() {
        return (StatusCode::NOT_FOUND, "Video dosyasi bulunamadi.").into_response();
    }
    let cache_dir = ensure_cache_dir(&downloads_dir, ".thumbnail-cache");
    let stem = Path::new(&file_name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("thumb");
    let thumb_path = cache_dir.join(format!("{}.jpg", stem));

    let fresh = match (std::fs::metadata(&file_path), std::fs::metadata(&thumb_path)) {
        (Ok(sm), Ok(tm)) => match (sm.modified(), tm.modified()) {
            (Ok(st), Ok(tt)) => tt >= st,
            _ => false,
        },
        _ => false,
    };

    if !fresh {
        if let Err(e) = generate_video_thumbnail(&file_path, &thumb_path).await {
            return (StatusCode::INTERNAL_SERVER_ERROR, e).into_response();
        }
    }

    let mut resp = serve_file_with_range(req, thumb_path, None, &state.egress).await;
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=86400"),
    );
    resp
}

async fn prepare_video_handler(
    State(state): State<AppState>,
    Query(q): Query<FileQuery>,
) -> impl IntoResponse {
    let Some(file_param) = q.file else {
        return (StatusCode::BAD_REQUEST, Json(json!({ "success": false, "error": "Gecersiz dosya." })));
    };
    let downloads_dir = state.settings.read().await.downloads_dir.clone();
    let Some((file_name, file_path)) = resolve_safe_file(&downloads_dir, &file_param) else {
        return (StatusCode::BAD_REQUEST, Json(json!({ "success": false, "error": "Gecersiz dosya." })));
    };
    if !file_path.exists() || !file_path.is_file() {
        return (StatusCode::NOT_FOUND, Json(json!({ "success": false, "error": "Video dosyasi bulunamadi." })));
    }

    let ext = Path::new(&file_name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_lowercase())
        .unwrap_or_default();
    if ext == "mp4" {
        let encoded = percent_encoding::utf8_percent_encode(&file_name, PATH_ENCODE_SET).to_string();
        return (
            StatusCode::OK,
            Json(json!({
                "success": true,
                "url": format!("/downloads/{}", encoded),
                "prepared": false,
                "type": "mp4",
            })),
        );
    }
    if ext != "ts" {
        return (StatusCode::BAD_REQUEST, Json(json!({ "success": false, "error": "Desteklenmeyen uzanti." })));
    }

    let cache_dir = ensure_cache_dir(&downloads_dir, ".playable-cache");
    let stem = Path::new(&file_name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("video");
    let playable_name = format!("{}.playable.mp4", stem);
    let playable_path = cache_dir.join(&playable_name);
    if !playable_path.exists() {
        if let Err(e) = convert_ts_to_playable_mp4(&file_path, &playable_path).await {
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "success": false, "error": e })));
        }
    }
    let encoded = percent_encoding::utf8_percent_encode(&playable_name, PATH_ENCODE_SET).to_string();
    (
        StatusCode::OK,
        Json(json!({
            "success": true,
            "url": format!("/playable-cache/{}", encoded),
            "prepared": true,
            "type": "mp4",
        })),
    )
}

fn delete_associated_files(downloads_dir: &str, file_name: &str, file_path: &Path) -> bool {
    let mut deleted = false;
    if file_path.exists() && std::fs::remove_file(file_path).is_ok() {
        deleted = true;
    }
    let stem = Path::new(file_name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    if !stem.is_empty() {
        let sibling_mp4 = Path::new(downloads_dir).join(format!("{}.mp4", stem));
        let sibling_ts = Path::new(downloads_dir).join(format!("{}.ts", stem));
        let has_sibling_video = sibling_mp4.exists() || sibling_ts.exists();

        if !has_sibling_video {
            let prefix = format!("{}.", stem);
            if let Ok(entries) = std::fs::read_dir(downloads_dir) {
                for entry in entries.flatten() {
                    let name = entry.file_name().to_string_lossy().to_string();
                    if let Some(after) = name.strip_prefix(&prefix) {
                        let low = after.to_lowercase();
                        let lang_part = if low.ends_with(".vtt") || low.ends_with(".srt") {
                            &after[..after.len() - 4]
                        } else {
                            continue;
                        };
                        if !lang_part.contains('.') {
                            let _ = std::fs::remove_file(entry.path());
                        }
                    }
                }
            }
            let thumb_cache = Path::new(downloads_dir)
                .join(".thumbnail-cache")
                .join(format!("{}.jpg", stem));
            let _ = std::fs::remove_file(thumb_cache);
            let playable_cache = Path::new(downloads_dir)
                .join(".playable-cache")
                .join(format!("{}.playable.mp4", stem));
            let _ = std::fs::remove_file(playable_cache);
        }
    }
    let mut transfers = load_transfers(downloads_dir);
    if transfers.remove(file_name).is_some() {
        save_transfers(downloads_dir, &transfers);
    }
    deleted
}

async fn delete_file_handler(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    let Some(file) = body.get("file").and_then(|v| v.as_str()) else {
        return (StatusCode::BAD_REQUEST, Json(json!({ "success": false, "error": "Dosya adı belirtilmedi." })));
    };
    let downloads_dir = state.settings.read().await.downloads_dir.clone();
    let Some((file_name, file_path)) = resolve_safe_file(&downloads_dir, file) else {
        return (StatusCode::BAD_REQUEST, Json(json!({ "success": false, "error": "Geçersiz dosya adı." })));
    };
    let deleted = delete_associated_files(&downloads_dir, &file_name, &file_path);
    (StatusCode::OK, Json(json!({ "success": true, "deleted": deleted, "message": "Dosya silindi." })))
}

async fn delete_series_handler(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    let Some(files) = body.get("files").and_then(|v| v.as_array()) else {
        return (StatusCode::BAD_REQUEST, Json(json!({ "success": false, "error": "Dosya listesi geçersiz." })));
    };
    let downloads_dir = state.settings.read().await.downloads_dir.clone();
    let mut deleted_count = 0usize;
    for item in files {
        if let Some(f) = item.as_str() {
            if let Some((file_name, file_path)) = resolve_safe_file(&downloads_dir, f) {
                if delete_associated_files(&downloads_dir, &file_name, &file_path) {
                    deleted_count += 1;
                }
            }
        }
    }
    (
        StatusCode::OK,
        Json(json!({
            "success": true,
            "deletedCount": deleted_count,
            "message": format!("{} dosya silindi.", deleted_count),
        })),
    )
}

async fn open_folder_handler() -> impl IntoResponse {
    Json(json!({
        "success": false,
        "error": "Sunucu modunda yerel dosya yöneticisi açılamaz. Dosyaları 'Cihaza İndir' veya 'Transfer Linki' ile alabilirsiniz."
    }))
}

#[cfg(unix)]
fn disk_space_info(dir: &str) -> (u64, u64) {
    use std::ffi::CString;
    let Ok(c_path) = CString::new(dir) else {
        return (0, 0);
    };
    unsafe {
        let mut stat: libc::statvfs = std::mem::zeroed();
        if libc::statvfs(c_path.as_ptr(), &mut stat) == 0 {
            let free = (stat.f_bavail as u64).saturating_mul(stat.f_frsize as u64);
            let total = (stat.f_blocks as u64).saturating_mul(stat.f_frsize as u64);
            return (free, total);
        }
    }
    (0, 0)
}

#[cfg(not(unix))]
fn disk_space_info(_dir: &str) -> (u64, u64) {
    (0, 0)
}

async fn storage_info_handler(State(state): State<AppState>) -> impl IntoResponse {
    let (downloads_dir, limit_gb) = {
        let s = state.settings.read().await;
        (s.downloads_dir.clone(), s.egress_limit_gb)
    };
    let _ = std::fs::create_dir_all(&downloads_dir);

    let mut lib_bytes: u64 = 0;
    if let Ok(entries) = std::fs::read_dir(&downloads_dir) {
        for entry in entries.flatten() {
            if let Ok(m) = entry.metadata() {
                if m.is_file() {
                    lib_bytes = lib_bytes.saturating_add(m.len());
                }
            }
        }
    }
    let (free_bytes, total_bytes) = disk_space_info(&downloads_dir);
    let (egress_month, egress_bytes, egress_fmt, egress_limit_gb, egress_limit_bytes, egress_pct) =
        egress_json_fields(&state.egress, limit_gb);

    Json(json!({
        "success": true,
        "downloadsDir": downloads_dir,
        "libraryBytes": lib_bytes,
        "libraryFormatted": format_bytes(lib_bytes),
        "freeBytes": free_bytes,
        "freeFormatted": format_bytes(free_bytes),
        "totalDiskBytes": total_bytes,
        "totalDiskFormatted": format_bytes(total_bytes),
        "egressMonth": egress_month,
        "egressBytes": egress_bytes,
        "egressFormatted": egress_fmt,
        "egressLimitGb": egress_limit_gb,
        "egressLimitBytes": egress_limit_bytes,
        "egressPercent": egress_pct,
    }))
}

async fn reset_egress_handler(State(state): State<AppState>) -> impl IntoResponse {
    let limit_gb = state.settings.read().await.egress_limit_gb;
    let _ = state.egress.reset();
    let (egress_month, egress_bytes, egress_fmt, egress_limit_gb, egress_limit_bytes, egress_pct) =
        egress_json_fields(&state.egress, limit_gb);
    Json(json!({
        "success": true,
        "egressMonth": egress_month,
        "egressBytes": egress_bytes,
        "egressFormatted": egress_fmt,
        "egressLimitGb": egress_limit_gb,
        "egressLimitBytes": egress_limit_bytes,
        "egressPercent": egress_pct,
    }))
}

#[derive(Deserialize)]
struct UploadTransferBody {
    file: String,
    #[serde(default)]
    provider: Option<String>,
}

async fn upload_transfer_handler(
    State(state): State<AppState>,
    Json(body): Json<UploadTransferBody>,
) -> impl IntoResponse {
    let (downloads_dir, default_provider) = {
        let s = state.settings.read().await;
        (s.downloads_dir.clone(), s.transfer_provider.clone())
    };
    let Some((file_name, _)) = resolve_safe_file(&downloads_dir, &body.file) else {
        return (StatusCode::BAD_REQUEST, Json(json!({ "success": false, "error": "Geçersiz dosya." })));
    };
    let provider = body
        .provider
        .filter(|s| s == "gofile" || s == "buzzheavier")
        .unwrap_or(default_provider);

    match state
        .transfer_mgr
        .start_upload(
            state.client.clone(),
            downloads_dir,
            file_name,
            provider,
            Some(state.egress.clone()),
        )
        .await
    {
        Ok(job) => (StatusCode::OK, Json(json!({ "success": true, "job": job }))),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({ "success": false, "error": e }))),
    }
}

async fn list_transfers_handler(State(state): State<AppState>) -> impl IntoResponse {
    let downloads_dir = state.settings.read().await.downloads_dir.clone();
    let records = load_transfers(&downloads_dir);
    let jobs: Vec<_> = state.transfer_mgr.jobs.read().await.values().cloned().collect();
    Json(json!({ "success": true, "transfers": records, "jobs": jobs }))
}

async fn transfer_status_handler(
    State(state): State<AppState>,
    AxumPath(job_id): AxumPath<String>,
) -> impl IntoResponse {
    match state.transfer_mgr.get_job(&job_id).await {
        Some(job) => (StatusCode::OK, Json(json!({ "success": true, "job": job }))),
        None => (StatusCode::NOT_FOUND, Json(json!({ "success": false, "error": "Transfer işi bulunamadı." }))),
    }
}

#[tokio::main]
async fn main() {
    let config = Arc::new(ServerConfig::from_env());
    let loaded_settings = load_settings(&config.static_dir);
    let max_global_conns = loaded_settings.max_global_connections;
    let egress = EgressTracker::new(loaded_settings.downloads_dir.clone());
    let settings = Arc::new(RwLock::new(loaded_settings));
    let client = build_http_client();
    let task_mgr = TaskManager::new(
        client.clone(),
        settings.clone(),
        max_global_conns,
        egress.clone(),
    );
    let transfer_mgr = TransferManager::new();

    let state = AppState {
        config: config.clone(),
        settings,
        client,
        task_mgr,
        transfer_mgr,
        egress,
    };

    let api_router = Router::new()
        .route("/health", get(health_handler))
        .route("/log", post(log_handler))
        .route("/select-folder", get(select_folder_handler))
        .route("/settings", get(get_settings_handler).post(save_settings_handler))
        .route("/search", get(search_handler))
        .route("/extract-player", get(extract_player_handler))
        .route("/extract-stream", get(extract_stream_handler))
        .route("/analyze", get(analyze_handler))
        .route("/download", post(download_handler))
        .route("/tasks", get(list_tasks_handler))
        .route("/task-status/:taskId", get(task_status_handler))
        .route("/task-cancel/:taskId", post(task_cancel_handler))
        .route("/queue-episodes", post(queue_episodes_handler))
        .route("/series-detail", get(series_detail_handler))
        .route("/extract-series-video", get(extract_series_video_handler))
        .route("/downloads-list", get(downloads_list_handler))
        .route("/download-file", get(download_file_handler))
        .route("/download-subtitle", get(download_subtitle_handler))
        .route("/download-subtitles-zip", get(download_subtitles_zip_handler))
        .route("/video-subtitles", get(video_subtitles_handler))
        .route("/prepare-video", get(prepare_video_handler))
        .route("/delete-file", post(delete_file_handler))
        .route("/delete-series", post(delete_series_handler))
        .route("/open-folder", post(open_folder_handler))
        .route("/storage-info", get(storage_info_handler))
        .route("/egress-reset", post(reset_egress_handler))
        .route("/upload-transfer", post(upload_transfer_handler))
        .route("/transfers", get(list_transfers_handler))
        .route("/transfer-status/:jobId", get(transfer_status_handler))
        .layer(middleware::from_fn(no_cache_api_middleware));

    let static_service = ServeDir::new(&config.static_dir);

    let app = Router::new()
        .route("/api/video-thumbnail", get(video_thumbnail_handler))
        .nest("/api", api_router)
        .route("/downloads/*file", get(dynamic_downloads_handler))
        .route("/playable-cache/*file", get(dynamic_playable_cache_handler))
        .fallback_service(static_service)
        .layer(middleware::from_fn(static_cache_and_guard_middleware))
        .layer(DefaultBodyLimit::max(25 * 1024 * 1024))
        .layer(middleware::from_fn_with_state(state.clone(), basic_auth_middleware))
        .with_state(state);

    let addr_str = format!("{}:{}", config.host, config.port);
    let addr: SocketAddr = addr_str.parse().expect("Invalid bind address");
    let auth_mode = if config.auth_user.is_some() && config.auth_pass.is_some() {
        "Basic Auth ON"
    } else {
        "Auth OFF"
    };
    println!(
        "xdown-server (Rust v{}) running at http://{} | static={} | {}",
        env!("CARGO_PKG_VERSION"),
        addr,
        config.static_dir.display(),
        auth_mode
    );

    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .expect("Failed to bind port");
    axum::serve(listener, app).await.expect("Server error");
}
