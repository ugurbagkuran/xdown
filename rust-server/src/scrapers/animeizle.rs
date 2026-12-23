use crate::http_client::fetch_text_with_meta;
use crate::scrapers::dizibal::{parse_hls_attr_line, EpisodeItem, SeasonGroup, SeriesQuality, SeriesStream};
use crate::scrapers::fullhdfilmizle::{decode_html_entities, SearchItem, SubtitleTrack};
use regex::Regex;
use reqwest::Client;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{OnceLock, RwLock};
use std::time::{Duration, Instant};
use url::Url;

pub const BASE_URL: &str = "https://animeizle.org";
const INDEX_TTL: Duration = Duration::from_secs(15 * 60);

#[derive(Debug, Clone)]
struct AnimeIndexEntry {
    slug: String,
    title: String,
    aliases: String,
    search_blob: String,
    norm_title: String,
    poster: Option<String>,
    year: Option<String>,
    ep_count: u32,
}

static INDEX_CACHE: OnceLock<RwLock<Option<(Instant, Vec<AnimeIndexEntry>)>>> = OnceLock::new();

fn index_cache() -> &'static RwLock<Option<(Instant, Vec<AnimeIndexEntry>)>> {
    INDEX_CACHE.get_or_init(|| RwLock::new(None))
}

pub fn is_animeizle_url(url: &str) -> bool {
    url.to_lowercase().contains("animeizle.org")
}

fn fold_tr(s: &str) -> String {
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

fn resolve_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        trimmed.to_string()
    } else if trimmed.starts_with('/') {
        format!("{}{}", BASE_URL, trimmed)
    } else {
        format!("{}/{}", BASE_URL, trimmed)
    }
}

async fn load_index(client: &Client) -> Result<Vec<AnimeIndexEntry>, String> {
    {
        if let Ok(guard) = index_cache().read() {
            if let Some((ts, ref entries)) = *guard {
                if ts.elapsed() < INDEX_TTL && !entries.is_empty() {
                    return Ok(entries.clone());
                }
            }
        }
    }

    let url = format!("{}/api/ara/dizin", BASE_URL);
    let ref_url = format!("{}/", BASE_URL);
    let (text, _) = fetch_text_with_meta(
        client,
        &url,
        Some(&ref_url),
        Some(BASE_URL),
        &[("Accept", "application/json")],
        12,
    )
    .await?;

    let arr: Vec<Value> = serde_json::from_str(&text)
        .map_err(|e| format!("Animeİzle dizin JSON hatası: {}", e))?;

    let mut entries = Vec::with_capacity(arr.len());
    for row in arr {
        let Some(cols) = row.as_array() else {
            continue;
        };
        if cols.len() < 2 {
            continue;
        }
        let Some(slug) = cols[0].as_str().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let Some(title) = cols[1].as_str().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let aliases = cols
            .get(2)
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let poster = cols
            .get(3)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(resolve_url);
        let year = cols.get(4).and_then(|v| {
            v.as_i64()
                .filter(|&n| n > 0)
                .map(|n| n.to_string())
                .or_else(|| v.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string))
        });
        let ep_count = cols
            .get(7)
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as u32;

        let norm_title = fold_tr(title);
        let search_blob = fold_tr(&format!("{} {} {}", title, slug.replace('-', " "), aliases));

        entries.push(AnimeIndexEntry {
            slug: slug.to_string(),
            title: decode_html_entities(title),
            aliases,
            search_blob,
            norm_title,
            poster,
            year,
            ep_count,
        });
    }

    if let Ok(mut guard) = index_cache().write() {
        *guard = Some((Instant::now(), entries.clone()));
    }

    Ok(entries)
}

pub async fn search_anime(client: &Client, q: &str) -> Result<Vec<SearchItem>, String> {
    let norm_q = fold_tr(q.trim());
    let tokens: Vec<&str> = norm_q.split_whitespace().filter(|t| !t.is_empty()).collect();
    if tokens.is_empty() {
        return Ok(Vec::new());
    }

    let entries = load_index(client).await?;
    let mut scored: Vec<(i32, u32, &AnimeIndexEntry)> = Vec::new();

    for entry in &entries {
        if !tokens.iter().all(|tok| entry.search_blob.contains(tok)) {
            continue;
        }
        let norm_aliases = fold_tr(&entry.aliases);
        let score = if entry.norm_title == norm_q {
            400
        } else if entry.norm_title.starts_with(&norm_q) {
            300
        } else if entry.norm_title.contains(&norm_q) {
            200
        } else if tokens.iter().all(|tok| entry.norm_title.contains(tok)) {
            150
        } else if norm_aliases.contains(&norm_q) {
            100
        } else {
            50
        };
        scored.push((score, entry.ep_count, entry));
    }

    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));

    let results = scored
        .into_iter()
        .take(24)
        .map(|(_, _, e)| SearchItem {
            url: format!("{}/anime/{}", BASE_URL, e.slug),
            title: e.title.clone(),
            poster: e.poster.clone(),
            year: e.year.clone(),
            rating: None,
            item_type: "anime".to_string(),
        })
        .collect();

    Ok(results)
}

fn collect_tv_episodes(val: &Value, season_num: u32, out: &mut HashMap<u32, EpisodeItem>) {
    match val {
        Value::Array(arr) => {
            for item in arr {
                collect_tv_episodes(item, season_num, out);
            }
        }
        Value::Object(map) => {
            let is_ep = map
                .get("@type")
                .and_then(|v| v.as_str())
                .map(|t| t.eq_ignore_ascii_case("TVEpisode"))
                .unwrap_or(false);
            if is_ep {
                let ep_num = map.get("episodeNumber").and_then(|v| {
                    v.as_u64()
                        .or_else(|| v.as_str().and_then(|s| s.parse::<u64>().ok()))
                });
                let ep_url = map.get("url").and_then(|v| v.as_str()).map(resolve_url);
                if let (Some(n), Some(u)) = (ep_num, ep_url) {
                    let ep_n = n as u32;
                    if ep_n > 0 && !out.contains_key(&ep_n) {
                        let raw_name = map
                            .get("name")
                            .and_then(|v| v.as_str())
                            .map(decode_html_entities)
                            .unwrap_or_default();
                        let display_name = if raw_name.trim().is_empty() {
                            format!("{}. Bölüm", ep_n)
                        } else {
                            raw_name.trim().to_string()
                        };
                        let title = if raw_name.trim().is_empty() {
                            format!("{}. Sezon {}. Bölüm", season_num, ep_n)
                        } else {
                            format!("{}. Sezon {}. Bölüm ({})", season_num, ep_n, raw_name.trim())
                        };
                        out.insert(
                            ep_n,
                            EpisodeItem {
                                url: u,
                                season: season_num,
                                episode: ep_n,
                                name: display_name,
                                title,
                            },
                        );
                    }
                }
            }
            for v in map.values() {
                if v.is_object() || v.is_array() {
                    collect_tv_episodes(v, season_num, out);
                }
            }
        }
        _ => {}
    }
}

pub async fn get_anime_detail(client: &Client, url: &str) -> Result<Vec<SeasonGroup>, String> {
    let ref_url = format!("{}/", BASE_URL);
    let (html, final_url) =
        fetch_text_with_meta(client, url, Some(&ref_url), Some(BASE_URL), &[], 15).await?;

    let slug = Url::parse(&final_url)
        .ok()
        .and_then(|u| {
            u.path()
                .trim_matches('/')
                .split('/')
                .nth(1)
                .map(|s| s.to_string())
        })
        .unwrap_or_default();

    static RE_SEASON: OnceLock<Regex> = OnceLock::new();
    let re_season = RE_SEASON.get_or_init(|| Regex::new(r"-(\d+)-sezon$").unwrap());
    let season_num = re_season
        .captures(&slug)
        .and_then(|c| c[1].parse::<u32>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(1);

    static RE_LD: OnceLock<Regex> = OnceLock::new();
    let re_ld = RE_LD.get_or_init(|| {
        Regex::new(r#"(?is)<script[^>]*type=["']application/ld\+json["'][^>]*>(.*?)</script>"#)
            .unwrap()
    });

    let mut by_num: HashMap<u32, EpisodeItem> = HashMap::new();
    for caps in re_ld.captures_iter(&html) {
        let json_str = caps[1].trim();
        if let Ok(val) = serde_json::from_str::<Value>(json_str) {
            collect_tv_episodes(&val, season_num, &mut by_num);
        }
    }

    if by_num.is_empty() {
        static RE_EP_LINK: OnceLock<Regex> = OnceLock::new();
        let re_ep_link =
            RE_EP_LINK.get_or_init(|| Regex::new(r#"href="(/izle/[^"]+/(\d+))""#).unwrap());
        for caps in re_ep_link.captures_iter(&html) {
            let Ok(ep_n) = caps[2].parse::<u32>() else {
                continue;
            };
            if ep_n == 0 || by_num.contains_key(&ep_n) {
                continue;
            }
            by_num.insert(
                ep_n,
                EpisodeItem {
                    url: resolve_url(&caps[1]),
                    season: season_num,
                    episode: ep_n,
                    name: format!("{}. Bölüm", ep_n),
                    title: format!("{}. Sezon {}. Bölüm", season_num, ep_n),
                },
            );
        }
    }

    let mut episodes: Vec<EpisodeItem> = by_num.into_values().collect();
    episodes.sort_by_key(|e| e.episode);

    if episodes.is_empty() {
        return Err("Anime bölümleri bulunamadı.".to_string());
    }

    Ok(vec![SeasonGroup {
        season: season_num,
        episodes,
    }])
}

fn extract_balanced_json_object(s: &str, start_brace: usize) -> Option<&str> {
    let bytes = s.as_bytes();
    if bytes.get(start_brace) != Some(&b'{') {
        return None;
    }
    let mut depth = 0i32;
    let mut in_string = false;
    let mut escaped = false;
    for (i, &b) in bytes[start_brace..].iter().enumerate() {
        if in_string {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
        } else {
            match b {
                b'"' => in_string = true,
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(&s[start_brace..=start_brace + i]);
                    }
                }
                _ => {}
            }
        }
    }
    None
}

fn unescape_rsc_chunk(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.peek() {
                Some('"') => {
                    chars.next();
                    out.push('"');
                }
                Some('\\') => {
                    chars.next();
                    out.push('\\');
                }
                _ => out.push(c),
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn find_player_props(html: &str) -> Option<Value> {
    // 1. Next.js RSC script payload with backslash-escaped quotes
    let mut search_from = 0;
    while let Some(rel) = html[search_from..].find(r#"{\"epId\":"#) {
        let idx = search_from + rel;
        let mut end = (idx + 32768).min(html.len());
        while end > idx && !html.is_char_boundary(end) {
            end -= 1;
        }
        let slice = &html[idx..end];
        let unescaped = unescape_rsc_chunk(slice);
        if let Some(obj_str) = extract_balanced_json_object(&unescaped, 0) {
            if let Ok(val) = serde_json::from_str::<Value>(obj_str) {
                if val.get("src").and_then(|v| v.as_str()).is_some() {
                    return Some(val);
                }
            }
        }
        search_from = idx + 1;
        while search_from < html.len() && !html.is_char_boundary(search_from) {
            search_from += 1;
        }
    }

    // 2. Fallback for unescaped JSON payload
    let mut search_from = 0;
    while let Some(rel) = html[search_from..].find(r#"{"epId":"#) {
        let idx = search_from + rel;
        if let Some(obj_str) = extract_balanced_json_object(html, idx) {
            if let Ok(val) = serde_json::from_str::<Value>(obj_str) {
                if val.get("src").and_then(|v| v.as_str()).is_some() {
                    return Some(val);
                }
            }
        }
        search_from = idx + 1;
        while search_from < html.len() && !html.is_char_boundary(search_from) {
            search_from += 1;
        }
    }

    None
}

fn normalize_anime_sub_lang(raw: &str) -> String {
    let l = raw.trim().to_lowercase();
    if l == "tur" || l == "tr" || l.starts_with("tr-") {
        "tr".to_string()
    } else if l == "eng" || l == "en" || l.starts_with("en-") {
        "en".to_string()
    } else if l == "deu" || l == "ger" || l == "de" {
        "de".to_string()
    } else if l == "fra" || l == "fre" || l == "fr" {
        "fr".to_string()
    } else if l == "spa" || l == "es" {
        "es".to_string()
    } else if l == "ara" || l == "ar" {
        "ar".to_string()
    } else if l == "por" || l == "pt" {
        "pt".to_string()
    } else {
        let clean: String = l.chars().filter(|c| c.is_ascii_alphanumeric()).take(8).collect();
        if clean.is_empty() { "tr".to_string() } else { clean }
    }
}

async fn build_streams_for_media(
    client: &Client,
    default_name: String,
    media_url: String,
    format: &str,
    ep_url: &str,
    subtitles: Vec<SubtitleTrack>,
) -> Vec<SeriesStream> {
    let path_no_q = media_url.split('?').next().unwrap_or(&media_url).to_lowercase();
    let is_mp4_path = path_no_q.ends_with(".mp4");
    let is_hls = !is_mp4_path && (format.eq_ignore_ascii_case("hls") || path_no_q.ends_with(".m3u8"));

    if is_hls {
        if let Ok((m3u8_text, final_m3u8_url)) = fetch_text_with_meta(
            client,
            &media_url,
            Some(ep_url),
            Some(BASE_URL),
            &[],
            12,
        )
        .await
        {
            if m3u8_text.contains("#EXT-X-STREAM-INF") {
                static RE_RES: OnceLock<Regex> = OnceLock::new();
                let re_res = RE_RES.get_or_init(|| Regex::new(r"(?i)(\d+)x(\d+)").unwrap());
                let base_parsed = Url::parse(&final_m3u8_url).ok();
                let lines: Vec<&str> = m3u8_text.lines().collect();
                let mut variants: Vec<(u32, u64, String, String)> = Vec::new();
                let mut audio_tracks: Vec<(String, String, bool, String)> = Vec::new();

                for i in 0..lines.len() {
                    let line = lines[i].trim();
                    if line.starts_with("#EXT-X-MEDIA:") && line.contains("TYPE=AUDIO") {
                        let attrs = parse_hls_attr_line(&line["#EXT-X-MEDIA:".len()..]);
                        if let Some(uri) = attrs.get("URI") {
                            let resolved = base_parsed
                                .as_ref()
                                .and_then(|b| b.join(uri).ok())
                                .map(|u| u.to_string())
                                .unwrap_or_else(|| resolve_url(uri));
                            let name = attrs
                                .get("NAME")
                                .cloned()
                                .filter(|s| !s.trim().is_empty())
                                .unwrap_or_else(|| {
                                    attrs
                                        .get("LANGUAGE")
                                        .cloned()
                                        .unwrap_or_else(|| "Orijinal".to_string())
                                });
                            let lang = attrs.get("LANGUAGE").cloned().unwrap_or_default().to_lowercase();
                            let is_def = attrs.get("DEFAULT").map(|v| v == "YES").unwrap_or(false);
                            audio_tracks.push((name, lang, is_def, resolved));
                        }
                        continue;
                    }
                    if !line.starts_with("#EXT-X-STREAM-INF:") {
                        continue;
                    }
                    let attrs = parse_hls_attr_line(&line["#EXT-X-STREAM-INF:".len()..]);
                    let height = attrs
                        .get("RESOLUTION")
                        .and_then(|r| re_res.captures(r))
                        .and_then(|c| c[2].parse::<u32>().ok())
                        .unwrap_or(0);
                    let bw = attrs
                        .get("BANDWIDTH")
                        .and_then(|b| b.parse::<u64>().ok())
                        .unwrap_or(0);
                    let res_label = if height > 0 {
                        format!("{}p", height)
                    } else if bw > 0 {
                        format!("{}kbps", (bw as f64 / 1000.0).round() as u64)
                    } else {
                        "HD".to_string()
                    };

                    for next_line in &lines[i + 1..] {
                        let t = next_line.trim();
                        if !t.is_empty() && !t.starts_with('#') {
                            let resolved = base_parsed
                                .as_ref()
                                .and_then(|b| b.join(t).ok())
                                .map(|u| u.to_string())
                                .unwrap_or_else(|| resolve_url(t));
                            variants.push((height, bw, res_label, resolved));
                            break;
                        }
                    }
                }

                variants.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));

                if !audio_tracks.is_empty() && !variants.is_empty() {
                    // Put Turkish dub or default track first
                    audio_tracks.sort_by_key(|(name, lang, is_def, _)| {
                        let nl = name.to_lowercase();
                        if lang == "tr" || lang == "tur" || nl.contains("türk") {
                            0
                        } else if *is_def {
                            1
                        } else if lang == "ja" || lang == "jpn" || nl.contains("japon") {
                            2
                        } else {
                            3
                        }
                    });
                    let mut out = Vec::new();
                    let mut used_names: HashMap<String, usize> = HashMap::new();
                    for (aud_name, _, _, aud_uri) in audio_tracks {
                        let cnt = used_names.entry(aud_name.clone()).or_insert(0);
                        *cnt += 1;
                        let label = if *cnt == 1 {
                            aud_name
                        } else {
                            format!("{} ({})", aud_name, cnt)
                        };
                        let qualities = variants
                            .iter()
                            .map(|(_, _, res_label, v_uri)| SeriesQuality {
                                resolution: res_label.clone(),
                                m3u8_url: v_uri.clone(),
                                audio_url: Some(aud_uri.clone()),
                                referer: ep_url.to_string(),
                            })
                            .collect();
                        out.push(SeriesStream {
                            name: label,
                            referer: ep_url.to_string(),
                            audio_url: Some(aud_uri),
                            qualities,
                            subtitles: subtitles.clone(),
                        });
                    }
                    return out;
                }

                if !variants.is_empty() {
                    let qualities = variants
                        .into_iter()
                        .map(|(_, _, res_label, uri)| SeriesQuality {
                            resolution: res_label,
                            m3u8_url: uri,
                            audio_url: None,
                            referer: ep_url.to_string(),
                        })
                        .collect();
                    return vec![SeriesStream {
                        name: default_name,
                        referer: ep_url.to_string(),
                        audio_url: None,
                        qualities,
                        subtitles,
                    }];
                }
            }
        }

        return vec![SeriesStream {
            name: default_name,
            referer: ep_url.to_string(),
            audio_url: None,
            qualities: vec![SeriesQuality {
                resolution: "HD".to_string(),
                m3u8_url: media_url,
                audio_url: None,
                referer: ep_url.to_string(),
            }],
            subtitles,
        }];
    }

    vec![SeriesStream {
        name: default_name,
        referer: ep_url.to_string(),
        audio_url: None,
        qualities: vec![SeriesQuality {
            resolution: "Orijinal MP4".to_string(),
            m3u8_url: media_url,
            audio_url: None,
            referer: ep_url.to_string(),
        }],
        subtitles,
    }]
}

pub async fn extract_anime_video(client: &Client, ep_url: &str) -> Result<Vec<SeriesStream>, String> {
    let ref_url = format!("{}/", BASE_URL);
    let (html, final_ep_url) =
        fetch_text_with_meta(client, ep_url, Some(&ref_url), Some(BASE_URL), &[], 15).await?;

    let props = find_player_props(&html)
        .ok_or_else(|| "Animeİzle oynatıcı verisi bulunamadı.".to_string())?;

    let src_raw = props
        .get("src")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "Animeİzle yayın bağlantısı bulunamadı.".to_string())?;
    let src_url = resolve_url(src_raw);

    let format = props
        .get("format")
        .and_then(|v| v.as_str())
        .unwrap_or("mp4");

    let alt_url = props
        .get("alternateAudio")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "$undefined" && (s.starts_with('/') || s.starts_with("http")))
        .map(resolve_url);

    let mut subtitles = Vec::new();
    let mut lang_counts: HashMap<String, usize> = HashMap::new();
    if let Some(arr) = props.get("subs").and_then(|v| v.as_array()) {
        for sub in arr {
            let Some(sub_src) = sub
                .get("src")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let base_lang = normalize_anime_sub_lang(
                sub.get("lang").and_then(|v| v.as_str()).unwrap_or("tr"),
            );
            let count = lang_counts.entry(base_lang.clone()).or_insert(0);
            *count += 1;
            let unique_lang = if *count == 1 {
                base_lang.clone()
            } else {
                format!("{}{}", base_lang, count)
            };
            let label = sub
                .get("label")
                .and_then(|v| v.as_str())
                .unwrap_or("Türkçe")
                .trim()
                .to_string();
            subtitles.push(SubtitleTrack {
                src: resolve_url(sub_src),
                lang: unique_lang,
                label,
                referer: final_ep_url.clone(),
            });
        }
    }

    let mut streams = Vec::new();
    if let Some(alt) = alt_url {
        streams.extend(
            build_streams_for_media(
                client,
                "Türkçe Dublaj".to_string(),
                src_url,
                format,
                &final_ep_url,
                subtitles.clone(),
            )
            .await,
        );
        streams.extend(
            build_streams_for_media(
                client,
                "Japonca (Orijinal)".to_string(),
                alt,
                format,
                &final_ep_url,
                subtitles,
            )
            .await,
        );
    } else {
        let label = if !subtitles.is_empty() {
            "Türkçe Altyazılı".to_string()
        } else {
            "Orijinal".to_string()
        };
        streams.extend(
            build_streams_for_media(client, label, src_url, format, &final_ep_url, subtitles).await,
        );
    }

    Ok(streams)
}
