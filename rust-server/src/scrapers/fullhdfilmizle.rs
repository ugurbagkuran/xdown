use crate::http_client::{check_url_reachable, fetch_text_with_meta, origin_from_url, DEFAULT_UA};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use rand::Rng;
use regex::Regex;
use reqwest::header::{CONTENT_TYPE, ORIGIN, REFERER, USER_AGENT};
use reqwest::Client;
use serde::Serialize;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::{OnceLock, RwLock};
use std::time::Duration;
use url::Url;

static BASE_URL: OnceLock<RwLock<String>> = OnceLock::new();

fn base_url_lock() -> &'static RwLock<String> {
    BASE_URL.get_or_init(|| RwLock::new("https://www.fullhdfilmizle.fit".to_string()))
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

pub fn decode_html_entities(s: &str) -> String {
    static RE_HEX: OnceLock<Regex> = OnceLock::new();
    static RE_DEC: OnceLock<Regex> = OnceLock::new();
    let re_hex = RE_HEX.get_or_init(|| Regex::new(r"(?i)&#x([0-9a-f]+);").unwrap());
    let re_dec = RE_DEC.get_or_init(|| Regex::new(r"&#(\d+);").unwrap());

    let out = re_hex.replace_all(s, |caps: &regex::Captures| {
        u32::from_str_radix(&caps[1], 16)
            .ok()
            .and_then(char::from_u32)
            .map(|c| c.to_string())
            .unwrap_or_else(|| caps[0].to_string())
    });
    let out = re_dec.replace_all(&out, |caps: &regex::Captures| {
        caps[1]
            .parse::<u32>()
            .ok()
            .and_then(char::from_u32)
            .map(|c| c.to_string())
            .unwrap_or_else(|| caps[0].to_string())
    });
    out.replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&nbsp;", " ")
}

pub fn decode_spg_cerceve(cipher_b64: &str, key_b64: &str) -> Vec<String> {
    let Ok(cipher) = BASE64.decode(cipher_b64.trim()) else {
        return Vec::new();
    };
    let Ok(key) = BASE64.decode(key_b64.trim()) else {
        return Vec::new();
    };
    if key.is_empty() {
        return Vec::new();
    }
    let decoded: Vec<u8> = cipher
        .iter()
        .enumerate()
        .map(|(i, b)| b ^ key[i % key.len()])
        .collect();
    String::from_utf8_lossy(&decoded)
        .split('|')
        .map(|p| p.to_string())
        .collect()
}

fn to_base36(mut n: u64) -> String {
    if n == 0 {
        return "0".to_string();
    }
    const CHARS: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut buf = Vec::new();
    while n > 0 {
        buf.push(CHARS[(n % 36) as usize]);
        n /= 36;
    }
    buf.reverse();
    String::from_utf8(buf).unwrap()
}

pub fn compute_x_sp(sp: &str, sp_t: i64) -> String {
    let rand_val: u64 = rand::thread_rng().gen_range(0..2_176_782_336u64);
    let r = to_base36(rand_val);
    let input = format!("{}|{}|{}", sp, sp_t, r);
    let mut h: u32 = 2_166_136_261;
    for b in input.bytes() {
        h ^= b as u32;
        h = h.wrapping_mul(16_777_619);
    }
    format!("{}.{}.{:x}", sp_t, r, h)
}

fn normalize_subtitle_lang(lang: &str) -> String {
    match lang.trim().to_lowercase().as_str() {
        "tur" | "tr" => "tr".to_string(),
        "eng" | "en" => "en".to_string(),
        "deu" | "ger" | "de" => "de".to_string(),
        "fra" | "fre" | "fr" => "fr".to_string(),
        "spa" | "es" => "es".to_string(),
        other if !other.is_empty() => other.to_string(),
        _ => "tr".to_string(),
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct SearchItem {
    pub url: String,
    pub title: String,
    pub poster: Option<String>,
    pub year: Option<String>,
    pub rating: Option<String>,
    #[serde(rename = "type")]
    pub item_type: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct LanguageOption {
    pub key: String,
    pub label: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MoviePlayerInfo {
    pub post_id: String,
    pub nonce: String,
    pub ajax_url: String,
    pub languages: Vec<LanguageOption>,
    pub sources: HashMap<String, Vec<String>>,
}

#[derive(Debug, Clone, Serialize, serde::Deserialize)]
pub struct SubtitleTrack {
    pub src: String,
    pub lang: String,
    pub label: String,
    pub referer: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtractedStream {
    pub manifest_url: String,
    pub iframe_url: String,
    pub stream_referer: String,
    pub sp: Option<String>,
    pub sp_t: Option<i64>,
    pub subtitles: Vec<SubtitleTrack>,
    pub candidate_urls: Vec<String>,
}

pub async fn search_movies(client: &Client, q: &str) -> Result<Vec<SearchItem>, String> {
    let base = get_base_url();
    let encoded_q = percent_encoding::utf8_percent_encode(q, percent_encoding::NON_ALPHANUMERIC);
    let search_url = format!("{}/?s={}", base, encoded_q);
    let ref_url = format!("{}/", base);

    let (html, final_url) =
        fetch_text_with_meta(client, &search_url, Some(&ref_url), None, &[], 12).await?;
    update_base_url(&final_url);

    static RE_HREF: OnceLock<Regex> = OnceLock::new();
    static RE_TITLE: OnceLock<Regex> = OnceLock::new();
    static RE_TAGS: OnceLock<Regex> = OnceLock::new();
    static RE_DATA_SRC: OnceLock<Regex> = OnceLock::new();
    static RE_IMG_SRC: OnceLock<Regex> = OnceLock::new();
    static RE_YEAR: OnceLock<Regex> = OnceLock::new();
    static RE_RATING: OnceLock<Regex> = OnceLock::new();

    let re_href = RE_HREF.get_or_init(|| Regex::new(r#"href="(https?://[^"]+)""#).unwrap());
    let re_title = RE_TITLE
        .get_or_init(|| Regex::new(r#"(?s)<div class="film-ismi">\s*<a[^>]*>(.*?)</a>"#).unwrap());
    let re_tags = RE_TAGS.get_or_init(|| Regex::new(r"<[^>]+>").unwrap());
    let re_data_src = RE_DATA_SRC.get_or_init(|| Regex::new(r#"data-src="([^"]+)""#).unwrap());
    let re_img_src =
        RE_IMG_SRC.get_or_init(|| Regex::new(r#"<img[^>]+src="(https?://[^"]+)""#).unwrap());
    let re_year = RE_YEAR.get_or_init(|| Regex::new(r#"<div class="film-yil">[^0-9]*(\d{4})"#).unwrap());
    let re_rating =
        RE_RATING.get_or_init(|| Regex::new(r#"<div class="bolum-ust">[^0-9]*([0-9.]+)"#).unwrap());

    let mut films = Vec::new();
    for block in html.split(r#"<div class="movie-box">"#).skip(1) {
        let Some(href) = re_href.captures(block).map(|c| c[1].to_string()) else {
            continue;
        };
        let Some(raw_title) = re_title.captures(block).map(|c| c[1].to_string()) else {
            continue;
        };
        let clean_title = decode_html_entities(re_tags.replace_all(&raw_title, "").trim());
        let poster = re_data_src
            .captures(block)
            .or_else(|| re_img_src.captures(block))
            .map(|c| c[1].to_string());
        let year = re_year.captures(block).map(|c| c[1].to_string());
        let rating = re_rating.captures(block).map(|c| c[1].to_string());

        films.push(SearchItem {
            url: href,
            title: clean_title,
            poster,
            year,
            rating,
            item_type: "movie".to_string(),
        });
    }
    Ok(films)
}

pub async fn extract_movie_player(client: &Client, url: &str) -> Result<MoviePlayerInfo, String> {
    let ref_url = format!("{}/", get_base_url());
    let (html, final_url) =
        fetch_text_with_meta(client, url, Some(&ref_url), None, &[], 15).await?;
    update_base_url(&final_url);
    let page_origin = origin_from_url(&final_url).unwrap_or_else(get_base_url);

    static RE_AJAX: OnceLock<Regex> = OnceLock::new();
    static RE_NONCE: OnceLock<Regex> = OnceLock::new();
    static RE_PART: OnceLock<Regex> = OnceLock::new();
    static RE_POST_ID: OnceLock<Regex> = OnceLock::new();
    static RE_CHANGE_ID: OnceLock<Regex> = OnceLock::new();
    static RE_LANG: OnceLock<Regex> = OnceLock::new();
    static RE_PLAYER: OnceLock<Regex> = OnceLock::new();

    let re_ajax = RE_AJAX.get_or_init(|| Regex::new(r#"(?i)ajaxurl:\s*['"]([^'"]+)['"]"#).unwrap());
    let re_nonce = RE_NONCE.get_or_init(|| Regex::new(r#"(?i)nonce:\s*['"]([a-f0-9]+)['"]"#).unwrap());
    let re_part = RE_PART.get_or_init(|| Regex::new(r#"data-part="(\d+)""#).unwrap());
    let re_post_id = RE_POST_ID.get_or_init(|| Regex::new(r#"(?i)data-post-id="(\d+)""#).unwrap());
    let re_change_id = RE_CHANGE_ID.get_or_init(|| Regex::new(r#"Change_Source\('(\d+)'"#).unwrap());
    let re_lang = RE_LANG.get_or_init(|| Regex::new(r#"switchLanguage\('([^']+)'\)"#).unwrap());
    let re_player = RE_PLAYER.get_or_init(|| {
        Regex::new(r#"Change_Source\(\s*['"]\d+['"]\s*,\s*['"]([^'"]+)['"](?:\s*,\s*['"]?([^'")]+?)['"]?)?\s*(?:,|\))"#).unwrap()
    });

    let ajax_url = re_ajax
        .captures(&html)
        .map(|c| c[1].replace("\\/", "/"))
        .unwrap_or_else(|| format!("{}/wp-admin/admin-ajax.php", page_origin));

    let nonce = re_nonce
        .captures(&html)
        .map(|c| c[1].to_string())
        .ok_or_else(|| "Post ID veya nonce bulunamadı.".to_string())?;

    let post_id = re_part
        .captures(&html)
        .or_else(|| re_post_id.captures(&html))
        .or_else(|| re_change_id.captures(&html))
        .map(|c| c[1].to_string())
        .ok_or_else(|| "Post ID veya nonce bulunamadı.".to_string())?;

    let mut languages = Vec::new();
    let mut seen_langs = HashSet::new();
    for caps in re_lang.captures_iter(&html) {
        let lang_key = caps[1].to_string();
        if seen_langs.insert(lang_key.clone()) {
            let label = if lang_key.contains("dublaj") {
                "Türkçe Dublaj"
            } else if lang_key.contains("altyazi") {
                "Türkçe Altyazılı"
            } else if lang_key.contains("orjinal") {
                "Orijinal Dil"
            } else {
                "Türkçe Seçenek"
            };
            languages.push(LanguageOption {
                key: lang_key,
                label: label.to_string(),
            });
        }
    }
    if languages.is_empty() {
        languages.push(LanguageOption {
            key: String::new(),
            label: "Türkçe Dublaj".to_string(),
        });
    }

    let mut sources: HashMap<String, Vec<String>> = HashMap::new();
    for caps in re_player.captures_iter(&html) {
        let player_name = caps[1].trim().to_string();
        let mut part_key = caps
            .get(2)
            .map(|m| m.as_str().trim().to_string())
            .unwrap_or_default();
        if part_key == "this" {
            part_key.clear();
        }
        let list = sources.entry(part_key).or_default();
        if !list.contains(&player_name) {
            list.push(player_name);
        }
    }

    let all_players: Vec<String> = {
        let mut acc = Vec::new();
        for arr in sources.values() {
            for p in arr {
                if !acc.contains(p) {
                    acc.push(p.clone());
                }
            }
        }
        if acc.is_empty() {
            vec!["SetPlay".to_string(), "FastPlay".to_string()]
        } else {
            acc
        }
    };

    for l in &languages {
        let missing = sources.get(&l.key).map(|v| v.is_empty()).unwrap_or(true);
        if missing {
            sources.insert(l.key.clone(), all_players.clone());
        }
    }

    Ok(MoviePlayerInfo {
        post_id,
        nonce,
        ajax_url,
        languages,
        sources,
    })
}

pub async fn fetch_player_iframe_url(
    client: &Client,
    post_id: &str,
    nonce: &str,
    player_name: &str,
    film_url: Option<&str>,
    part_key: &str,
    ajax_url: Option<&str>,
) -> Result<Option<String>, String> {
    let target_ajax = match ajax_url.filter(|s| !s.is_empty()) {
        Some(u) => u.to_string(),
        None => film_url
            .and_then(origin_from_url)
            .map(|o| format!("{}/wp-admin/admin-ajax.php", o))
            .unwrap_or_else(|| format!("{}/wp-admin/admin-ajax.php", get_base_url())),
    };

    let origin = origin_from_url(&target_ajax).unwrap_or_else(get_base_url);
    let referer = film_url
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .unwrap_or_else(|| format!("{}/", origin));

    let body = format!(
        "action=get_video_url&nonce={}&post_id={}&player_name={}&part_key={}",
        percent_encoding::utf8_percent_encode(nonce, percent_encoding::NON_ALPHANUMERIC),
        percent_encoding::utf8_percent_encode(post_id, percent_encoding::NON_ALPHANUMERIC),
        percent_encoding::utf8_percent_encode(player_name, percent_encoding::NON_ALPHANUMERIC),
        percent_encoding::utf8_percent_encode(part_key, percent_encoding::NON_ALPHANUMERIC),
    );

    let resp = client
        .post(&target_ajax)
        .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
        .header(REFERER, referer)
        .header(ORIGIN, origin)
        .header(USER_AGENT, DEFAULT_UA)
        .header("X-Requested-With", "XMLHttpRequest")
        .body(body)
        .timeout(Duration::from_secs(12))
        .send()
        .await
        .map_err(|e| format!("AJAX hatası: {}", e))?;

    let text = resp.text().await.unwrap_or_default();
    let Ok(val) = serde_json::from_str::<Value>(&text) else {
        return Ok(None);
    };
    if val.get("success").and_then(|v| v.as_bool()).unwrap_or(false) {
        if let Some(u) = val
            .get("data")
            .and_then(|d| d.get("url"))
            .and_then(|u| u.as_str())
        {
            if !u.is_empty() {
                return Ok(Some(u.to_string()));
            }
        }
    }
    Ok(None)
}

fn parse_fsp_player_config(html: &str, page_url: &str) -> Option<ExtractedStream> {
    let fsp_idx = html.find("window.FSP")?;
    let fsp_snippet = &html[fsp_idx..];

    static RE_STREAM: OnceLock<Regex> = OnceLock::new();
    static RE_SPG: OnceLock<Regex> = OnceLock::new();
    static RE_TRACKS: OnceLock<Regex> = OnceLock::new();

    let re_stream = RE_STREAM.get_or_init(|| Regex::new(r#"stream\s*:\s*["']([^"']+)["']"#).unwrap());
    let re_spg = RE_SPG.get_or_init(|| Regex::new(r#"window\.SPG_A\s*=\s*(\{[^}]+\})"#).unwrap());
    let re_tracks = RE_TRACKS.get_or_init(|| Regex::new(r#"(?s)tracks\s*:\s*(\[.*?\]),"#).unwrap());

    let raw_stream = re_stream.captures(fsp_snippet)?[1].to_string();
    let base = Url::parse(page_url).ok()?;
    let manifest_url = base.join(&raw_stream).ok()?.to_string();

    let mut sp = None;
    let mut sp_t = None;
    if let Some(caps) = re_spg.captures(html) {
        if let Ok(v) = serde_json::from_str::<Value>(&caps[1]) {
            if let (Some(s), Some(t)) = (
                v.get("sp").and_then(|x| x.as_str()),
                v.get("spT").and_then(|x| x.as_i64()),
            ) {
                if !s.is_empty() {
                    sp = Some(s.to_string());
                    sp_t = Some(t);
                }
            }
        }
    }

    let mut subtitles = Vec::new();
    if let Some(caps) = re_tracks.captures(fsp_snippet) {
        if let Ok(arr) = serde_json::from_str::<Vec<Value>>(&caps[1]) {
            let page_origin = origin_from_url(page_url)
                .map(|o| format!("{}/", o))
                .unwrap_or_else(|| page_url.to_string());
            let mut by_lang: HashMap<String, (bool, SubtitleTrack)> = HashMap::new();
            let mut order = Vec::new();
            for t in arr {
                let Some(file) = t.get("file").and_then(|v| v.as_str()) else {
                    continue;
                };
                let kind = t.get("kind").and_then(|v| v.as_str()).unwrap_or("");
                let is_caption = kind == "captions"
                    || kind == "subtitles"
                    || (file.to_lowercase().contains(".vtt") && kind != "thumbnails");
                if !is_caption {
                    continue;
                }
                let raw_lang = t.get("lang").and_then(|v| v.as_str()).unwrap_or("");
                let norm_lang = normalize_subtitle_lang(raw_lang);
                let label = t
                    .get("label")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| norm_lang.to_uppercase());
                let forced = t.get("forced").and_then(|v| v.as_bool()).unwrap_or(false);
                let resolved_src = base
                    .join(file)
                    .map(|u| u.to_string())
                    .unwrap_or_else(|_| file.to_string());
                let track = SubtitleTrack {
                    src: resolved_src,
                    lang: norm_lang.clone(),
                    label,
                    referer: page_origin.clone(),
                };
                if let Some((existing_forced, _)) = by_lang.get(&norm_lang) {
                    if *existing_forced && !forced {
                        by_lang.insert(norm_lang, (forced, track));
                    }
                } else {
                    order.push(norm_lang.clone());
                    by_lang.insert(norm_lang, (forced, track));
                }
            }
            for k in order {
                if let Some((_, tr)) = by_lang.remove(&k) {
                    subtitles.push(tr);
                }
            }
        }
    }

    Some(ExtractedStream {
        manifest_url: manifest_url.clone(),
        iframe_url: page_url.to_string(),
        stream_referer: page_url.to_string(),
        sp,
        sp_t,
        subtitles,
        candidate_urls: vec![manifest_url],
    })
}

pub fn extract_manifest_from_html(html: &str, page_url: &str) -> Option<(String, Vec<String>)> {
    static PATTERNS: OnceLock<Vec<Regex>> = OnceLock::new();
    let pats = PATTERNS.get_or_init(|| {
        vec![
            Regex::new(r#"(?i)["']?(https?://[^\s'"<>]+/cdn/hls/[^\s'"<>]+master\.txt[^\s'"<>]*)["']?"#).unwrap(),
            Regex::new(r#"(?i)file:\s*["']?(https?://[^\s'"<>]+master\.txt[^\s'"<>]*)["']?"#).unwrap(),
            Regex::new(r#"(?i)file:\s*["']?(https?://[^\s'"<>]+\.m3u8[^\s'"<>]*)["']?"#).unwrap(),
            Regex::new(r#"["'](https?://[^'"]+/manifests/[^'"]+/master\.txt(?:\?[^'"]*)?)["']"#).unwrap(),
            Regex::new(r#"["'](https?://[^'"<\s]+\.m3u8(?:[^'"<\s]*)?)["']"#).unwrap(),
            Regex::new(r#"(?i)source:\s*["']?(https?://[^\s'"<>]+\.m3u8[^\s'"<>]*)["']?"#).unwrap(),
        ]
    });

    for pat in pats {
        if let Some(caps) = pat.captures(html) {
            let u = caps[1].to_string();
            return Some((u.clone(), vec![u]));
        }
    }

    static RE_STREAM_URL: OnceLock<Regex> = OnceLock::new();
    let re_su = RE_STREAM_URL.get_or_init(|| Regex::new(r#"\bstreamUrl\s*=\s*["']([^"']+)["']"#).unwrap());
    if let Some(caps) = re_su.captures(html) {
        let raw = caps[1].replace("\\/", "/");
        if raw.starts_with("http") {
            return Some((raw.clone(), vec![raw]));
        }
        if let Ok(base) = Url::parse(page_url) {
            if let Ok(full) = base.join(&raw) {
                let s = full.to_string();
                return Some((s.clone(), vec![s]));
            }
        }
    }

    static RE_VIDEO_URL: OnceLock<Regex> = OnceLock::new();
    static RE_VIDEO_SERVER: OnceLock<Regex> = OnceLock::new();
    static RE_HOST_LIST: OnceLock<Regex> = OnceLock::new();
    let re_vu = RE_VIDEO_URL.get_or_init(|| Regex::new(r#""videoUrl"\s*:\s*"([^"]+)""#).unwrap());
    let re_vs = RE_VIDEO_SERVER.get_or_init(|| Regex::new(r#""videoServer"\s*:\s*"(\d+)""#).unwrap());
    let re_hl = RE_HOST_LIST.get_or_init(|| Regex::new(r#"(?s)"hostList"\s*:\s*(\{.+?\})\s*,"#).unwrap());

    if let (Some(vu), Some(vs), Some(hl)) = (
        re_vu.captures(html),
        re_vs.captures(html),
        re_hl.captures(html),
    ) {
        let rel = vu[1].replace("\\/", "/");
        let server_id = &vs[1];
        if let Ok(host_map) = serde_json::from_str::<HashMap<String, Vec<String>>>(&hl[1]) {
            let mut candidates = Vec::new();
            let mut seen = HashSet::new();
            if let Some(list) = host_map.get(server_id) {
                for h in list {
                    if seen.insert(h.clone()) {
                        let sep = if rel.starts_with('/') { "" } else { "/" };
                        candidates.push(format!("https://{}{}{}", h, sep, rel));
                    }
                }
            }
            for list in host_map.values() {
                for h in list {
                    if seen.insert(h.clone()) {
                        let sep = if rel.starts_with('/') { "" } else { "/" };
                        candidates.push(format!("https://{}{}{}", h, sep, rel));
                    }
                }
            }
            if !candidates.is_empty() {
                return Some((candidates[0].clone(), candidates));
            }
        }
    }

    None
}

pub async fn extract_stream_from_iframe(
    client: &Client,
    iframe_url: &str,
    referer: &str,
) -> Result<Option<ExtractedStream>, String> {
    let eff_ref = if referer.is_empty() {
        format!("{}/", get_base_url())
    } else {
        referer.to_string()
    };

    let (mut target_html, mut target_url) =
        fetch_text_with_meta(client, iframe_url, Some(&eff_ref), None, &[], 15).await?;

    static RE_CERCEVE: OnceLock<Regex> = OnceLock::new();
    let re_cerceve = RE_CERCEVE.get_or_init(|| {
        Regex::new(r#"SPG\.cerceve\(\s*["'][^"']+["']\s*,\s*["']([^"']+)["']\s*,\s*["']([^"']+)["']\s*\)"#).unwrap()
    });
    if let Some(caps) = re_cerceve.captures(&target_html) {
        let decoded = decode_spg_cerceve(&caps[1], &caps[2]);
        if let Some(next_url) = decoded.first() {
            if next_url.starts_with("http://") || next_url.starts_with("https://") {
                let next_ref = origin_from_url(&target_url)
                    .map(|o| format!("{}/", o))
                    .unwrap_or_else(|| target_url.clone());
                let (h2, u2) =
                    fetch_text_with_meta(client, next_url, Some(&next_ref), None, &[], 15).await?;
                target_html = h2;
                target_url = u2;
            }
        }
    }

    if let Some(fsp) = parse_fsp_player_config(&target_html, &target_url) {
        return Ok(Some(fsp));
    }

    if let Some((first, candidates)) = extract_manifest_from_html(&target_html, &target_url) {
        let mut working = first;
        if candidates.len() > 1 {
            for c in &candidates {
                if check_url_reachable(client, c, &target_url).await {
                    working = c.clone();
                    break;
                }
            }
        }
        let stream_ref = origin_from_url(&target_url)
            .map(|o| format!("{}/", o))
            .unwrap_or_else(|| target_url.clone());
        return Ok(Some(ExtractedStream {
            manifest_url: working,
            iframe_url: target_url,
            stream_referer: stream_ref,
            sp: None,
            sp_t: None,
            subtitles: Vec::new(),
            candidate_urls: candidates,
        }));
    }

    static RE_IFRAME: OnceLock<Regex> = OnceLock::new();
    let re_iframe = RE_IFRAME.get_or_init(|| Regex::new(r#"(?i)<iframe[^>]+src=["']([^"']+)["']"#).unwrap());
    if let Some(caps) = re_iframe.captures(&target_html) {
        let raw_src = &caps[1];
        if !raw_src.starts_with("about:") {
            let nested_url = if raw_src.starts_with("http") {
                raw_src.to_string()
            } else {
                Url::parse(&target_url)
                    .ok()
                    .and_then(|b| b.join(raw_src).ok())
                    .map(|u| u.to_string())
                    .unwrap_or_default()
            };
            if !nested_url.is_empty() {
                let (nested_html, resolved_nested) =
                    fetch_text_with_meta(client, &nested_url, Some(&target_url), None, &[], 15).await?;
                if let Some(fsp) = parse_fsp_player_config(&nested_html, &resolved_nested) {
                    return Ok(Some(fsp));
                }
                if let Some((first, candidates)) =
                    extract_manifest_from_html(&nested_html, &resolved_nested)
                {
                    let stream_ref = origin_from_url(&resolved_nested)
                        .map(|o| format!("{}/", o))
                        .unwrap_or_else(|| resolved_nested.clone());
                    return Ok(Some(ExtractedStream {
                        manifest_url: first,
                        iframe_url: resolved_nested,
                        stream_referer: stream_ref,
                        sp: None,
                        sp_t: None,
                        subtitles: Vec::new(),
                        candidate_urls: candidates,
                    }));
                }
            }
        }
    }

    Ok(None)
}
