use crate::http_client::fetch_text_with_meta;
use crate::scrapers::dizibal::{EpisodeItem, SeasonGroup, SeriesQuality, SeriesStream};
use crate::scrapers::fullhdfilmizle::{decode_html_entities, SearchItem, SubtitleTrack};
use reqwest::Client;
use serde_json::Value;
use std::collections::HashMap;
use url::Url;

pub const SITE_URL: &str = "https://animeplease.com";
pub const API_BASE: &str = "https://api.animeplease.com";

fn api_headers() -> [(&'static str, &'static str); 2] {
    [("Origin", SITE_URL), ("Accept", "application/json")]
}

fn site_referer() -> String {
    format!("{}/", SITE_URL)
}

pub fn is_animeplease_url(url: &str) -> bool {
    Url::parse(url.trim())
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_lowercase()))
        .map(|h| h == "animeplease.com" || h.ends_with(".animeplease.com"))
        .unwrap_or(false)
}

fn first_non_empty<'a>(vals: &[Option<&'a str>]) -> Option<&'a str> {
    vals.iter()
        .copied()
        .flatten()
        .map(str::trim)
        .find(|s| !s.is_empty())
}

fn extract_uuid_from_url(raw: &str) -> Option<String> {
    let parsed = Url::parse(raw.trim()).ok()?;
    let segments: Vec<&str> = parsed
        .path_segments()?
        .filter(|s| !s.is_empty())
        .collect();
    if segments.len() >= 2 && (segments[0] == "anime" || segments[0] == "titles") {
        let candidate = segments[1].trim();
        if !candidate.is_empty() {
            return Some(candidate.to_string());
        }
    }
    None
}

fn quality_rank(label: &str) -> u32 {
    let digits: String = label.chars().take_while(|c| c.is_ascii_digit()).collect();
    if let Ok(n) = digits.parse::<u32>() {
        return n;
    }
    let low = label.to_lowercase();
    if low.contains("4k") || low.contains("2160") {
        2160
    } else if low.contains("1080") {
        1080
    } else if low.contains("720") {
        720
    } else if low.contains("480") {
        480
    } else if low.contains("360") {
        360
    } else {
        0
    }
}

fn clean_fansub_name(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "Fansub".to_string();
    }
    let mut chars = trimmed.chars();
    let count = trimmed.chars().count();
    if count > 34 {
        let prefix: String = chars.by_ref().take(33).collect();
        format!("{}…", prefix.trim_end())
    } else {
        trimmed.to_string()
    }
}

fn normalize_sub_lang(raw: &str) -> String {
    let l = raw.trim().to_lowercase();
    if l.is_empty() || l == "tur" || l == "tr" || l.starts_with("tr-") {
        "tr".to_string()
    } else if l == "eng" || l == "en" || l.starts_with("en-") {
        "en".to_string()
    } else if l == "jpn" || l == "ja" {
        "ja".to_string()
    } else {
        let clean: String = l.chars().filter(|c| c.is_ascii_alphanumeric()).take(8).collect();
        if clean.is_empty() { "tr".to_string() } else { clean }
    }
}

pub async fn search_anime(client: &Client, q: &str) -> Result<Vec<SearchItem>, String> {
    let trimmed = q.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let encoded_q = percent_encoding::utf8_percent_encode(trimmed, percent_encoding::NON_ALPHANUMERIC);
    let url = format!("{}/titles?q={}&limit=24", API_BASE, encoded_q);
    let ref_url = site_referer();
    let hdrs = api_headers();

    let (text, _) = fetch_text_with_meta(
        client,
        &url,
        Some(&ref_url),
        Some(SITE_URL),
        &hdrs,
        12,
    )
    .await?;

    let root: Value = serde_json::from_str(&text)
        .map_err(|e| format!("AnimePlease arama JSON hatası: {}", e))?;

    let items = root
        .get("data")
        .and_then(|d| d.get("items"))
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();

    let mut results = Vec::new();
    for item in items {
        let watchable = item
            .get("watchable")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        if !watchable {
            continue;
        }
        let Some(uuid) = item.get("uuid").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let Some(slug) = item.get("slug").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };

        let title = first_non_empty(&[
            item.get("name").and_then(|v| v.as_str()),
            item.get("titleTurkish").and_then(|v| v.as_str()),
            item.get("titleRomaji").and_then(|v| v.as_str()),
            Some(slug),
        ])
        .unwrap_or(slug);

        let poster = item
            .get("posterPath")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        let year = item.get("year").and_then(|v| {
            v.as_i64()
                .filter(|&n| n > 0)
                .map(|n| n.to_string())
                .or_else(|| v.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string))
        });

        let rating = item
            .get("voteAverage")
            .and_then(|v| v.as_f64().or_else(|| v.as_str().and_then(|s| s.parse::<f64>().ok())))
            .filter(|&r| r > 0.0)
            .map(|r| format!("{:.1}", r));

        results.push(SearchItem {
            url: format!("{}/anime/{}/{}", SITE_URL, uuid, slug),
            title: decode_html_entities(title),
            poster,
            year,
            rating,
            item_type: "anime".to_string(),
        });
    }

    Ok(results)
}

pub async fn get_anime_detail(client: &Client, url: &str) -> Result<Vec<SeasonGroup>, String> {
    let uuid = extract_uuid_from_url(url)
        .ok_or_else(|| "Geçersiz AnimePlease bağlantısı (UUID bulunamadı).".to_string())?;
    let api_url = format!("{}/titles/{}/episodes", API_BASE, uuid);
    let ref_url = site_referer();
    let hdrs = api_headers();

    let (text, _) = fetch_text_with_meta(
        client,
        &api_url,
        Some(&ref_url),
        Some(SITE_URL),
        &hdrs,
        15,
    )
    .await?;

    let root: Value = serde_json::from_str(&text)
        .map_err(|e| format!("AnimePlease bölüm JSON hatası: {}", e))?;

    let seasons_arr = root
        .get("data")
        .and_then(|d| d.get("seasons"))
        .and_then(|v| v.as_array())
        .ok_or_else(|| "AnimePlease sezon listesi bulunamadı.".to_string())?;

    let mut groups: Vec<SeasonGroup> = Vec::new();
    for s_val in seasons_arr {
        let season_num = s_val
            .get("season")
            .and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
            .unwrap_or(1) as u32;

        let Some(eps_arr) = s_val.get("episodes").and_then(|v| v.as_array()) else {
            continue;
        };

        let mut episodes: Vec<EpisodeItem> = Vec::new();
        for ep_val in eps_arr {
            let ep_num = ep_val
                .get("episode")
                .and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
                .unwrap_or(0) as u32;
            if ep_num == 0 {
                continue;
            }
            let ep_type = ep_val
                .get("episodeType")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("regular");

            let encoded_type = percent_encoding::utf8_percent_encode(
                ep_type,
                percent_encoding::NON_ALPHANUMERIC,
            );
            let ep_url = format!(
                "{}/playback/{}?season={}&episode={}&episode_type={}",
                API_BASE, uuid, season_num, ep_num, encoded_type
            );

            let raw_name = ep_val
                .get("title")
                .and_then(|v| v.as_str())
                .map(decode_html_entities)
                .map(|s| s.trim().to_string())
                .unwrap_or_default();

            let display_name = if raw_name.is_empty() {
                if season_num == 0 {
                    "Film".to_string()
                } else {
                    format!("{}. Bölüm", ep_num)
                }
            } else {
                raw_name.clone()
            };

            let display_title = if season_num == 0 {
                display_name.clone()
            } else if raw_name.is_empty() {
                format!("{}. Sezon {}. Bölüm", season_num, ep_num)
            } else {
                format!("{}. Sezon {}. Bölüm ({})", season_num, ep_num, raw_name)
            };

            episodes.push(EpisodeItem {
                url: ep_url,
                season: season_num,
                episode: ep_num,
                name: display_name,
                title: display_title,
            });
        }

        episodes.sort_by_key(|e| e.episode);
        if !episodes.is_empty() {
            groups.push(SeasonGroup {
                season: season_num,
                episodes,
            });
        }
    }

    if groups.is_empty() {
        return Err("Anime bölümleri bulunamadı.".to_string());
    }

    // Put regular seasons (1, 2, 3...) first in ascending order, season 0 (Movie/Special) last
    groups.sort_by_key(|g| (if g.season == 0 { 1u8 } else { 0u8 }, g.season));
    Ok(groups)
}

pub async fn extract_anime_video(client: &Client, ep_url: &str) -> Result<Vec<SeriesStream>, String> {
    let ref_url = site_referer();
    let hdrs = api_headers();

    let (text, _) = fetch_text_with_meta(
        client,
        ep_url,
        Some(&ref_url),
        Some(SITE_URL),
        &hdrs,
        15,
    )
    .await?;

    let root: Value = serde_json::from_str(&text)
        .map_err(|e| format!("AnimePlease oynatma JSON hatası: {}", e))?;

    let fansubs = root
        .get("data")
        .and_then(|d| d.get("fansubs"))
        .and_then(|v| v.as_array())
        .ok_or_else(|| "Bu bölüm için yayın kaynağı bulunamadı.".to_string())?;

    struct CandidateStream {
        stream: SeriesStream,
        is_hardsub: bool,
        max_rank: u32,
        source_count: usize,
        raw_base_name: String,
    }

    let mut candidates: Vec<CandidateStream> = Vec::new();
    let mut used_names: HashMap<String, usize> = HashMap::new();

    for fs in fansubs {
        let mut subtitles: Vec<SubtitleTrack> = Vec::new();
        let mut lang_counts: HashMap<String, usize> = HashMap::new();
        if let Some(sub_arr) = fs.get("subtitles").and_then(|v| v.as_array()) {
            for sub in sub_arr {
                let sub_src = first_non_empty(&[
                    sub.get("url").and_then(|v| v.as_str()),
                    sub.get("src").and_then(|v| v.as_str()),
                ]);
                let Some(src) = sub_src else {
                    continue;
                };
                let base_lang = normalize_sub_lang(
                    first_non_empty(&[
                        sub.get("lang").and_then(|v| v.as_str()),
                        sub.get("language").and_then(|v| v.as_str()),
                    ])
                    .unwrap_or("tr"),
                );
                let cnt = lang_counts.entry(base_lang.clone()).or_insert(0);
                *cnt += 1;
                let unique_lang = if *cnt == 1 {
                    base_lang.clone()
                } else {
                    format!("{}{}", base_lang, cnt)
                };
                let label = sub
                    .get("label")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("Türkçe")
                    .to_string();
                subtitles.push(SubtitleTrack {
                    src: src.to_string(),
                    lang: unique_lang,
                    label,
                    referer: ref_url.clone(),
                });
            }
        }

        let Some(src_arr) = fs.get("sources").and_then(|v| v.as_array()) else {
            continue;
        };

        let mut parsed_sources: Vec<(u32, bool, SeriesQuality)> = Vec::new();
        for src in src_arr {
            let Some(media_url) = src
                .get("url")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let mime = src
                .get("mime")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_lowercase();
            let path_no_q = media_url.split('?').next().unwrap_or(media_url).to_lowercase();
            let is_mp4 = mime == "video/mp4" || path_no_q.ends_with(".mp4");
            let quality_label = src
                .get("quality")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("HD")
                .to_string();
            let rank = quality_rank(&quality_label);

            parsed_sources.push((
                rank,
                is_mp4,
                SeriesQuality {
                    resolution: quality_label,
                    m3u8_url: media_url.to_string(),
                    audio_url: None,
                    referer: ref_url.clone(),
                    direct_mp4: is_mp4,
                },
            ));
        }

        if parsed_sources.is_empty() {
            continue;
        }

        // Prefer highest resolution, then MP4 over HLS on tie
        parsed_sources.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
        let max_rank = parsed_sources.first().map(|x| x.0).unwrap_or(0);
        let has_mp4 = parsed_sources.iter().any(|x| x.1);
        let is_hardsub = subtitles.is_empty() && has_mp4;
        let source_count = parsed_sources.len();

        let raw_name = fs
            .get("fansubName")
            .and_then(|v| v.as_str())
            .unwrap_or("Fansub");
        let clean_name = clean_fansub_name(raw_name);
        let is_dub = clean_name.to_lowercase().contains("dublaj");
        let base_label = if is_dub {
            clean_name.clone()
        } else if is_hardsub {
            format!("{} · Gömülü TR", clean_name)
        } else {
            format!("{} · Harici Altyazı", clean_name)
        };

        let qualities: Vec<SeriesQuality> = parsed_sources.into_iter().map(|(_, _, q)| q).collect();

        candidates.push(CandidateStream {
            stream: SeriesStream {
                name: base_label.clone(),
                referer: ref_url.clone(),
                audio_url: None,
                qualities,
                subtitles,
                hardsub: is_hardsub,
            },
            is_hardsub,
            max_rank,
            source_count,
            raw_base_name: base_label,
        });
    }

    if candidates.is_empty() {
        return Err("Bu bölüm için yayın kaynağı bulunamadı.".to_string());
    }

    // Sort: hardsub MP4 streams first, then highest resolution, then more quality options
    candidates.sort_by(|a, b| {
        b.is_hardsub
            .cmp(&a.is_hardsub)
            .then_with(|| b.max_rank.cmp(&a.max_rank))
            .then_with(|| b.source_count.cmp(&a.source_count))
    });

    let mut streams = Vec::with_capacity(candidates.len());
    for mut c in candidates {
        let cnt = used_names.entry(c.raw_base_name.clone()).or_insert(0);
        *cnt += 1;
        if *cnt > 1 {
            c.stream.name = format!("{} ({})", c.raw_base_name, cnt);
        }
        streams.push(c.stream);
    }

    Ok(streams)
}
