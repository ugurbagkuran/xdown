use crate::http_client::{fetch_text_with_meta, origin_from_url};
use crate::scrapers::fullhdfilmizle::{decode_html_entities, SearchItem, SubtitleTrack};
use regex::Regex;
use reqwest::Client;
use serde::Serialize;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock, RwLock};
use tokio::sync::Semaphore;
use url::Url;

static BASE_URL: OnceLock<RwLock<String>> = OnceLock::new();

fn base_url_lock() -> &'static RwLock<String> {
    BASE_URL.get_or_init(|| RwLock::new("https://dizibal.org".to_string()))
}

pub fn get_base_url() -> String {
    base_url_lock().read().unwrap().clone()
}

fn update_base_url(final_url: &str) {
    if let Some(origin) = origin_from_url(final_url) {
        if let Ok(mut w) = base_url_lock().write() {
            *w = origin;
        }
    }
}

fn normalize_lang(lang: &str) -> String {
    let l = lang.trim().to_lowercase();
    if l == "tur" || l == "tr" {
        "tr".to_string()
    } else if l == "eng" || l == "en" || l.starts_with("en-") {
        "en".to_string()
    } else if l == "deu" || l == "ger" || l == "de" {
        "de".to_string()
    } else if l == "fra" || l == "fre" || l == "fr" {
        "fr".to_string()
    } else if l == "spa" || l == "es" {
        "es".to_string()
    } else if !l.is_empty() {
        l
    } else {
        String::new()
    }
}

fn normalize_audio_label(lang: &str, label: &str, fallback: &str) -> String {
    let l = lang.trim().to_lowercase();
    let lb = label.trim();
    let lb_low = lb.to_lowercase();
    let is_tr = l == "tr"
        || l == "tur"
        || lb_low.contains("türkçe")
        || lb_low.contains("turkce");
    if is_tr && !lb_low.contains("altyaz") {
        return "Türkçe Dublaj".to_string();
    }
    if !lb.is_empty() {
        return lb.to_string();
    }
    if l == "en" || l == "eng" {
        return "İngilizce (Orijinal)".to_string();
    }
    fallback.to_string()
}

pub fn parse_hls_attr_line(line: &str) -> HashMap<String, String> {
    static RE_ATTR: OnceLock<Regex> = OnceLock::new();
    let re = RE_ATTR.get_or_init(|| Regex::new(r#"([A-Z0-9-]+)=("([^"]*)"|[^,]*)"#).unwrap());
    let mut map = HashMap::new();
    for caps in re.captures_iter(line) {
        let val = caps
            .get(3)
            .map(|m| m.as_str())
            .unwrap_or_else(|| &caps[2]);
        map.insert(caps[1].to_string(), val.to_string());
    }
    map
}

#[derive(Debug, Clone, Serialize)]
pub struct EpisodeItem {
    pub url: String,
    pub season: u32,
    pub episode: u32,
    pub name: String,
    pub title: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct SeasonGroup {
    pub season: u32,
    pub episodes: Vec<EpisodeItem>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SeriesQuality {
    pub resolution: String,
    pub m3u8_url: String,
    pub audio_url: Option<String>,
    pub referer: String,
    #[serde(default)]
    pub direct_mp4: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SeriesStream {
    pub name: String,
    pub referer: String,
    pub audio_url: Option<String>,
    pub qualities: Vec<SeriesQuality>,
    pub subtitles: Vec<SubtitleTrack>,
    #[serde(default)]
    pub hardsub: bool,
}

fn parse_episodes_from_season_html(
    html: &str,
    expected_season: u32,
    base_url: &str,
) -> Vec<EpisodeItem> {
    let section = html
        .find(r#"id="bolumler""#)
        .map(|idx| &html[idx..])
        .unwrap_or(html);

    static RE_EP: OnceLock<Regex> = OnceLock::new();
    static RE_NAME: OnceLock<Regex> = OnceLock::new();
    static RE_ALT: OnceLock<Regex> = OnceLock::new();
    static RE_TAGS: OnceLock<Regex> = OnceLock::new();

    let re_ep = RE_EP.get_or_init(|| {
        Regex::new(r#"(?is)<a\s+href="(https?://[^"]+/season/(\d+)/episode/(\d+)[^"]*)"[^>]*>(.*?)</a>"#).unwrap()
    });
    let re_name = RE_NAME.get_or_init(|| {
        Regex::new(r#"(?is)<p[^>]*class="[^"]*font-semibold[^"]*"[^>]*>(.*?)</p>"#).unwrap()
    });
    let re_alt = RE_ALT.get_or_init(|| Regex::new(r#"(?i)<img[^>]+alt="([^"]*)""#).unwrap());
    let re_tags = RE_TAGS.get_or_init(|| Regex::new(r"<[^>]+>").unwrap());

    let parsed_base = Url::parse(base_url).ok();
    let mut by_num: HashMap<u32, EpisodeItem> = HashMap::new();

    for caps in re_ep.captures_iter(section) {
        let Ok(season_num) = caps[2].parse::<u32>() else {
            continue;
        };
        let Ok(ep_num) = caps[3].parse::<u32>() else {
            continue;
        };
        if season_num != expected_season || by_num.contains_key(&ep_num) {
            continue;
        }
        let ep_url = parsed_base
            .as_ref()
            .and_then(|b| b.join(&caps[1]).ok())
            .map(|u| u.to_string())
            .unwrap_or_else(|| caps[1].to_string());
        let inner = &caps[4];
        let raw_name = re_name
            .captures(inner)
            .map(|c| decode_html_entities(re_tags.replace_all(&c[1], "").trim()))
            .or_else(|| re_alt.captures(inner).map(|c| decode_html_entities(c[1].trim())))
            .unwrap_or_default();

        let display_suffix = if raw_name.is_empty() {
            String::new()
        } else if raw_name.starts_with('(') && raw_name.ends_with(')') {
            format!(" {}", raw_name)
        } else {
            format!(" ({})", raw_name)
        };

        by_num.insert(
            ep_num,
            EpisodeItem {
                url: ep_url,
                season: season_num,
                episode: ep_num,
                name: if raw_name.is_empty() {
                    format!("{}. Bölüm", ep_num)
                } else {
                    raw_name
                },
                title: format!("{}. Sezon {}. Bölüm{}", season_num, ep_num, display_suffix),
            },
        );
    }

    let mut eps: Vec<EpisodeItem> = by_num.into_values().collect();
    eps.sort_by_key(|e| e.episode);
    eps
}

pub async fn search_series(client: &Client, q: &str) -> Result<Vec<SearchItem>, String> {
    let base = get_base_url();
    let encoded_q = percent_encoding::utf8_percent_encode(q, percent_encoding::NON_ALPHANUMERIC);
    let url = format!("{}/ara/oneri?q={}", base, encoded_q);
    let ref_url = format!("{}/", base);

    let (text, final_url) = fetch_text_with_meta(
        client,
        &url,
        Some(&ref_url),
        None,
        &[("Accept", "application/json")],
        12,
    )
    .await?;
    update_base_url(&final_url);

    let mut results = Vec::new();
    let mut seen = HashSet::new();

    if let Ok(data) = serde_json::from_str::<Value>(&text) {
        for key in ["series"] {
            if let Some(arr) = data.get(key).and_then(|v| v.as_array()) {
                for item in arr {
                    let Some(item_url) = item.get("url").and_then(|v| v.as_str()) else {
                        continue;
                    };
                    if !seen.insert(item_url.to_string()) {
                        continue;
                    }
                    let title = item
                        .get("title")
                        .and_then(|v| v.as_str())
                        .map(decode_html_entities)
                        .unwrap_or_default();
                    let poster = item
                        .get("poster")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string());
                    let year = item.get("year").and_then(|v| {
                        v.as_i64()
                            .map(|n| n.to_string())
                            .or_else(|| v.as_str().map(|s| s.to_string()))
                    });
                    let rating = item.get("rating").and_then(|v| {
                        v.as_str()
                            .map(|s| s.to_string())
                            .or_else(|| v.as_f64().map(|n| format!("{:.1}", n)))
                    });
                    results.push(SearchItem {
                        url: item_url.to_string(),
                        title,
                        poster,
                        year,
                        rating,
                        item_type: "series".to_string(),
                    });
                }
            }
        }
    }

    if !results.is_empty() {
        return Ok(results);
    }

    // HTML fallback
    let fallback_url = format!("{}/ara?q={}&tur=dizi", get_base_url(), encoded_q);
    if let Ok((html, f_url)) =
        fetch_text_with_meta(client, &fallback_url, Some(&ref_url), None, &[], 12).await
    {
        update_base_url(&f_url);
        static RE_CARD: OnceLock<Regex> = OnceLock::new();
        static RE_IMG: OnceLock<Regex> = OnceLock::new();
        static RE_H: OnceLock<Regex> = OnceLock::new();
        static RE_TAGS: OnceLock<Regex> = OnceLock::new();
        let re_card = RE_CARD.get_or_init(|| {
            Regex::new(r#"(?is)<a\s+href="(https?://[^"]+/series/[^"?#]+)"[^>]*>(.*?)</a>"#).unwrap()
        });
        let re_img = RE_IMG.get_or_init(|| Regex::new(r#"(?i)<img[^>]+src="([^"]+)"[^>]*alt="([^"]*)""#).unwrap());
        let re_h = RE_H.get_or_init(|| Regex::new(r#"(?is)<(?:h[23]|p)[^>]*>(.*?)</(?:h[23]|p)>"#).unwrap());
        let re_tags = RE_TAGS.get_or_init(|| Regex::new(r"<[^>]+>").unwrap());

        for caps in re_card.captures_iter(&html) {
            let item_url = caps[1].to_string();
            if seen.contains(&item_url) {
                continue;
            }
            let inner = &caps[2];
            let img_cap = re_img.captures(inner);
            let title = re_h
                .captures(inner)
                .map(|c| decode_html_entities(re_tags.replace_all(&c[1], "").trim()))
                .or_else(|| img_cap.as_ref().map(|c| decode_html_entities(c[2].trim())))
                .unwrap_or_default();
            if title.is_empty() {
                continue;
            }
            seen.insert(item_url.clone());
            results.push(SearchItem {
                url: item_url,
                title,
                poster: img_cap.map(|c| c[1].to_string()),
                year: None,
                rating: None,
                item_type: "series".to_string(),
            });
        }
    }

    Ok(results)
}

pub async fn get_series_detail(client: &Client, url: &str) -> Result<Vec<SeasonGroup>, String> {
    let ref_url = format!("{}/", get_base_url());
    let (initial_html, final_url) =
        fetch_text_with_meta(client, url, Some(&ref_url), None, &[], 15).await?;
    update_base_url(&final_url);

    let mut parsed = Url::parse(&final_url).map_err(|e| format!("Geçersiz URL: {}", e))?;
    let initial_season: u32 = parsed
        .query_pairs()
        .find(|(k, _)| k == "sezon")
        .and_then(|(_, v)| v.parse::<u32>().ok())
        .unwrap_or(1);
    parsed.set_query(None);
    parsed.set_fragment(None);
    let clean_series_url = parsed.to_string();

    static RE_SEASON: OnceLock<Regex> = OnceLock::new();
    let re_season = RE_SEASON.get_or_init(|| Regex::new(r"\?sezon=(\d+)").unwrap());
    let mut season_set = HashSet::new();
    for caps in re_season.captures_iter(&initial_html) {
        if let Ok(n) = caps[1].parse::<u32>() {
            if n > 0 {
                season_set.insert(n);
            }
        }
    }
    let mut season_nums: Vec<u32> = if season_set.is_empty() {
        vec![1]
    } else {
        season_set.into_iter().collect()
    };
    season_nums.sort_unstable();

    let sem = Arc::new(Semaphore::new(5));
    let mut handles = Vec::new();

    for s_num in season_nums {
        if s_num == initial_season {
            let eps = parse_episodes_from_season_html(&initial_html, s_num, &clean_series_url);
            handles.push(tokio::spawn(async move { (s_num, eps) }));
        } else {
            let client_c = client.clone();
            let base_c = clean_series_url.clone();
            let sem_c = sem.clone();
            handles.push(tokio::spawn(async move {
                let _permit = sem_c.acquire().await.ok();
                let s_url = format!("{}?sezon={}", base_c, s_num);
                match fetch_text_with_meta(&client_c, &s_url, Some(&base_c), None, &[], 15).await {
                    Ok((h, _)) => (s_num, parse_episodes_from_season_html(&h, s_num, &base_c)),
                    Err(_) => (s_num, Vec::new()),
                }
            }));
        }
    }

    let mut groups = Vec::new();
    for h in handles {
        if let Ok((season, episodes)) = h.await {
            if !episodes.is_empty() {
                groups.push(SeasonGroup { season, episodes });
            }
        }
    }
    groups.sort_by_key(|g| g.season);
    Ok(groups)
}

pub async fn extract_series_video(client: &Client, url: &str) -> Result<Vec<SeriesStream>, String> {
    let ref_url = format!("{}/", get_base_url());
    let (ep_html, resolved_ep_url) =
        fetch_text_with_meta(client, url, Some(&ref_url), None, &[], 15).await?;
    update_base_url(&resolved_ep_url);

    static RE_TPL: OnceLock<Regex> = OnceLock::new();
    static RE_SLUG: OnceLock<Regex> = OnceLock::new();
    static RE_SCRIPT: OnceLock<Regex> = OnceLock::new();
    static RE_STRIP_JS: OnceLock<Regex> = OnceLock::new();
    static RE_PLAYER_CFG: OnceLock<Regex> = OnceLock::new();
    static RE_AUD_IDX: OnceLock<Regex> = OnceLock::new();

    let re_tpl = RE_TPL.get_or_init(|| {
        Regex::new(r#"(?is)<template[^>]*data-tbx-defer[^>]*>(.*?)</template>"#).unwrap()
    });
    let re_slug = RE_SLUG.get_or_init(|| Regex::new(r#"data-pv="([^"]+)""#).unwrap());
    let re_script = RE_SCRIPT.get_or_init(|| {
        Regex::new(r#"(?i)<script[^>]+src="(https?://[^"]+/(?:assets/js/core|e/c)\.js[^"]*)""#).unwrap()
    });
    let re_strip_js = RE_STRIP_JS.get_or_init(|| Regex::new(r"/(?:e/c|assets/js/core)\.js.*$").unwrap());
    let re_cfg = RE_PLAYER_CFG
        .get_or_init(|| Regex::new(r#"(?s)window\.__PLAYER__\s*=\s*(\{.*?\});"#).unwrap());
    let re_aud_idx = RE_AUD_IDX.get_or_init(|| Regex::new(r"(?i)stream_a(\d+)").unwrap());

    let tpl = re_tpl
        .captures(&ep_html)
        .map(|c| c[1].to_string())
        .unwrap_or_else(|| ep_html.clone());

    let slug = re_slug
        .captures(&tpl)
        .or_else(|| re_slug.captures(&ep_html))
        .map(|c| c[1].to_string())
        .ok_or_else(|| "DiziBal oynatıcı anahtarı (data-pv) bulunamadı.".to_string())?;

    let player_base = re_script
        .captures(&tpl)
        .or_else(|| re_script.captures(&ep_html))
        .map(|c| re_strip_js.replace(&c[1], "").to_string())
        .unwrap_or_else(|| "https://pilavyerplay.top".to_string());

    let encoded_slug =
        percent_encoding::utf8_percent_encode(&slug, percent_encoding::NON_ALPHANUMERIC);
    let iframe_url = format!("{}/assets/js/s.php?s={}", player_base, encoded_slug);
    let site_origin = origin_from_url(&resolved_ep_url).unwrap_or_else(get_base_url);
    let site_ref = format!("{}/", site_origin);

    let (p_html, _) = fetch_text_with_meta(
        client,
        &iframe_url,
        Some(&site_ref),
        Some(&site_origin),
        &[],
        15,
    )
    .await?;

    let cfg_json_str = re_cfg
        .captures(&p_html)
        .map(|c| c[1].to_string())
        .ok_or_else(|| "DiziBal oynatıcı yapılandırması (__PLAYER__) bulunamadı.".to_string())?;

    let cfg: Value = serde_json::from_str(&cfg_json_str)
        .map_err(|e| format!("__PLAYER__ JSON hatası: {}", e))?;

    let stream_url = cfg
        .get("stream")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "DiziBal yayın adresi bulunamadı.".to_string())?
        .to_string();

    let iframe_parsed = Url::parse(&iframe_url).ok();
    let mut subtitles = Vec::new();
    let mut lang_counts: HashMap<String, usize> = HashMap::new();
    if let Some(arr) = cfg.get("subs").and_then(|v| v.as_array()) {
        for sub in arr {
            let Some(src) = sub
                .get("src")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let raw_lang = normalize_lang(sub.get("lang").and_then(|v| v.as_str()).unwrap_or(""));
            let base_lang = if raw_lang.is_empty() { "tr".to_string() } else { raw_lang };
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
                .map(|s| s.to_string())
                .unwrap_or_else(|| base_lang.to_uppercase());
            let resolved_src = iframe_parsed
                .as_ref()
                .and_then(|b| b.join(src).ok())
                .map(|u| u.to_string())
                .unwrap_or_else(|| src.to_string());
            subtitles.push(SubtitleTrack {
                src: resolved_src,
                lang: unique_lang,
                label,
                referer: iframe_url.clone(),
            });
        }
    }

    let (m3u8_content, _) = fetch_text_with_meta(
        client,
        &stream_url,
        Some(&iframe_url),
        Some(&player_base),
        &[],
        15,
    )
    .await?;
    let m3u8_trimmed = m3u8_content.trim();
    let cfg_audios: Vec<Value> = cfg
        .get("audios")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();

    let stream_base = Url::parse(&stream_url).ok();

    if m3u8_trimmed.contains("#EXT-X-STREAM-INF") {
        let lines: Vec<&str> = m3u8_trimmed.lines().collect();
        let mut video_variants: Vec<(u32, u64, String, String)> = Vec::new();
        let mut audio_tracks: Vec<(String, String, String)> = Vec::new();

        static RE_RES: OnceLock<Regex> = OnceLock::new();
        let re_res = RE_RES.get_or_init(|| Regex::new(r"(?i)(\d+)x(\d+)").unwrap());

        for i in 0..lines.len() {
            let line = lines[i].trim();
            if line.starts_with("#EXT-X-MEDIA:") && line.contains("TYPE=AUDIO") {
                let attrs = parse_hls_attr_line(&line["#EXT-X-MEDIA:".len()..]);
                if let Some(uri) = attrs.get("URI") {
                    let resolved = stream_base
                        .as_ref()
                        .and_then(|b| b.join(uri).ok())
                        .map(|u| u.to_string())
                        .unwrap_or_else(|| uri.clone());
                    let lang = attrs
                        .get("LANGUAGE")
                        .cloned()
                        .unwrap_or_default()
                        .to_lowercase();
                    let name = attrs.get("NAME").cloned().unwrap_or_default();
                    audio_tracks.push((resolved, lang, name));
                }
            } else if line.starts_with("#EXT-X-STREAM-INF:") {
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
                let res_name = if height > 0 {
                    format!("{}p", height)
                } else if bw > 0 {
                    format!("{}kbps", (bw as f64 / 1000.0).round() as u64)
                } else {
                    "HD".to_string()
                };

                let mut next_uri = None;
                for line_j in &lines[i + 1..] {
                    let trimmed = line_j.trim();
                    if !trimmed.is_empty() && !trimmed.starts_with('#') {
                        let resolved = stream_base
                            .as_ref()
                            .and_then(|b| b.join(trimmed).ok())
                            .map(|u| u.to_string())
                            .unwrap_or_else(|| trimmed.to_string());
                        next_uri = Some(resolved);
                        break;
                    }
                }
                if let Some(u) = next_uri {
                    video_variants.push((height, bw, res_name, u));
                }
            }
        }

        video_variants.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
        if video_variants.is_empty() {
            video_variants.push((0, 0, "En Yüksek (Oto)".to_string(), stream_url.clone()));
        }

        if !audio_tracks.is_empty() {
            let mut streams = Vec::new();
            for (i, (aud_uri, aud_lang, aud_name)) in audio_tracks.into_iter().enumerate() {
                let idx_meta = re_aud_idx
                    .captures(&aud_uri)
                    .map(|c| format!("a{}", &c[1]))
                    .and_then(|name_key| {
                        cfg_audios.iter().find(|a| {
                            a.get("name").and_then(|v| v.as_str()) == Some(name_key.as_str())
                        })
                    });
                let lang_meta = cfg_audios.iter().find(|a| {
                    let al = a.get("lang").and_then(|v| v.as_str()).unwrap_or("");
                    normalize_lang(al) == normalize_lang(&aud_lang)
                });
                let chosen_meta = idx_meta.or(lang_meta).or_else(|| cfg_audios.get(i));

                let meta_lang = chosen_meta
                    .and_then(|m| m.get("lang").and_then(|v| v.as_str()))
                    .unwrap_or(&aud_lang);
                let meta_label = chosen_meta
                    .and_then(|m| m.get("label").and_then(|v| v.as_str()))
                    .unwrap_or(&aud_name);

                let fallback = if aud_name.is_empty() {
                    format!("Ses {}", i + 1)
                } else {
                    aud_name.clone()
                };
                let label = normalize_audio_label(meta_lang, meta_label, &fallback);
                let qualities = video_variants
                    .iter()
                    .map(|(_, _, res_name, v_uri)| SeriesQuality {
                        resolution: res_name.clone(),
                        m3u8_url: v_uri.clone(),
                        audio_url: Some(aud_uri.clone()),
                        referer: iframe_url.clone(),
                        direct_mp4: false,
                    })
                    .collect();

                streams.push(SeriesStream {
                    name: label,
                    referer: iframe_url.clone(),
                    audio_url: Some(aud_uri),
                    qualities,
                    subtitles: subtitles.clone(),
                    hardsub: false,
                });
            }

            streams.sort_by_key(|s| {
                let low = s.name.to_lowercase();
                if low.contains("türkçe dublaj") || low.contains("turkce dublaj") {
                    0
                } else {
                    1
                }
            });
            return Ok(streams);
        }

        let first_meta = cfg_audios.first();
        let meta_lang = first_meta
            .and_then(|m| m.get("lang").and_then(|v| v.as_str()))
            .unwrap_or("");
        let meta_label = first_meta
            .and_then(|m| m.get("label").and_then(|v| v.as_str()))
            .unwrap_or("");
        let label = normalize_audio_label(meta_lang, meta_label, "Orijinal");
        let qualities = video_variants
            .into_iter()
            .map(|(_, _, res_name, v_uri)| SeriesQuality {
                resolution: res_name,
                m3u8_url: v_uri,
                audio_url: None,
                referer: iframe_url.clone(),
                direct_mp4: false,
            })
            .collect();

        return Ok(vec![SeriesStream {
            name: label,
            referer: iframe_url,
            audio_url: None,
            qualities,
            subtitles,
            hardsub: false,
        }]);
    }

    // Direct media playlist (muxed video+audio)
    let first_meta = cfg_audios.first();
    let meta_lang = first_meta
        .and_then(|m| m.get("lang").and_then(|v| v.as_str()))
        .unwrap_or("");
    let meta_label = first_meta
        .and_then(|m| m.get("label").and_then(|v| v.as_str()))
        .unwrap_or("");
    let label = normalize_audio_label(meta_lang, meta_label, "Orijinal");

    Ok(vec![SeriesStream {
        name: label,
        referer: iframe_url.clone(),
        audio_url: None,
        qualities: vec![SeriesQuality {
            resolution: "HD (Orijinal)".to_string(),
            m3u8_url: stream_url,
            audio_url: None,
            referer: iframe_url,
            direct_mp4: false,
        }],
        subtitles,
        hardsub: false,
    }])
}
