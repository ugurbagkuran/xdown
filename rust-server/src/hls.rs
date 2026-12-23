use crate::decrypter::{apply_decryption, detect_ts_offset, detect_xor_key};
use crate::http_client::{
    estimate_segments_size, fetch_bytes, fetch_bytes_with_meta, origin_from_url, EstimatedSize,
};
use crate::scrapers::dizibal::parse_hls_attr_line;
use crate::scrapers::fullhdfilmizle::compute_x_sp;
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use regex::Regex;
use reqwest::Client;
use serde::Serialize;
use std::sync::OnceLock;
use url::Url;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DecryptionSuggestion {
    pub method: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub iv: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub strip_bytes: Option<usize>,
    pub media_sequence: u64,
    pub confidence: String,
    pub details: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioTrackMeta {
    pub name: String,
    pub language: String,
    pub is_default: bool,
    pub uri: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AnalyzeResult {
    pub success: bool,
    pub is_playlist: bool,
    pub total_segments: usize,
    pub segments: Vec<String>,
    pub has_init_segment: bool,
    pub media_sequence: u64,
    pub size: usize,
    pub estimated_size: EstimatedSize,
    pub first_bytes_hex: String,
    pub raw_bytes_base64: String,
    pub suggestion: DecryptionSuggestion,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_segments: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_has_init_segment: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_suggestion: Option<DecryptionSuggestion>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_media_sequence: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_tracks: Option<Vec<AudioTrackMeta>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

fn hex_spaced(bytes: &[u8]) -> String {
    bytes
        .iter()
        .take(16)
        .map(|b| format!("{:02x}", b))
        .collect::<Vec<_>>()
        .join(" ")
}

fn is_fmp4_or_mp4(buf: &[u8]) -> bool {
    if buf.len() < 8 {
        return false;
    }
    matches!(
        &buf[4..8],
        b"ftyp" | b"styp" | b"moof" | b"moov" | b"sidx" | b"mdat" | b"free" | b"skip"
    )
}

async fn analyze_media_playlist(
    client: &Client,
    content: &str,
    playlist_url: &str,
    referer: Option<&str>,
    origin: Option<&str>,
    sp: Option<&str>,
    sp_t: Option<i64>,
) -> Result<AnalyzeResult, String> {
    let base_url = Url::parse(playlist_url).map_err(|e| format!("Geçersiz playlist URL: {}", e))?;
    let mut segments = Vec::new();
    let mut init_segment: Option<String> = None;
    let mut media_sequence: u64 = 0;
    let mut key_info: Option<(String, String)> = None;

    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("#EXT-X-MEDIA-SEQUENCE:") {
            if let Ok(v) = rest.trim().parse::<u64>() {
                media_sequence = v;
            }
        } else if line.starts_with("#EXT-X-MAP:") && init_segment.is_none() {
            let attrs = parse_hls_attr_line(&line["#EXT-X-MAP:".len()..]);
            if let Some(uri) = attrs.get("URI") {
                if let Ok(resolved) = base_url.join(uri) {
                    init_segment = Some(resolved.to_string());
                }
            }
        } else if line.starts_with("#EXT-X-KEY:") && key_info.is_none() {
            let attrs = parse_hls_attr_line(&line["#EXT-X-KEY:".len()..]);
            let method = attrs.get("METHOD").map(|s| s.to_uppercase()).unwrap_or_default();
            if method == "AES-128" {
                if let Some(uri) = attrs.get("URI") {
                    let key_url = base_url
                        .join(uri)
                        .map(|u| u.to_string())
                        .unwrap_or_else(|_| uri.clone());
                    let iv = attrs
                        .get("IV")
                        .map(|s| s.trim_start_matches("0x").trim_start_matches("0X").to_string())
                        .unwrap_or_default();
                    key_info = Some((key_url, iv));
                }
            }
        } else if !line.starts_with('#') {
            if let Ok(resolved) = base_url.join(line) {
                segments.push(resolved.to_string());
            }
        }
    }

    let init_segment_present = init_segment.is_some();
    if let Some(init_url) = init_segment {
        segments.insert(0, init_url);
    }

    if segments.is_empty() {
        return Ok(AnalyzeResult {
            success: true,
            is_playlist: true,
            total_segments: 0,
            segments: Vec::new(),
            has_init_segment: false,
            media_sequence,
            size: 0,
            estimated_size: EstimatedSize {
                bytes: 0,
                exact: true,
                measured_segments: 0,
                method: "empty".to_string(),
            },
            first_bytes_hex: String::new(),
            raw_bytes_base64: String::new(),
            suggestion: DecryptionSuggestion {
                method: "none".to_string(),
                key: None,
                iv: None,
                strip_bytes: None,
                media_sequence,
                confidence: "low".to_string(),
                details: "Bilinmeyen format".to_string(),
            },
            audio_segments: None,
            audio_has_init_segment: None,
            audio_suggestion: None,
            audio_media_sequence: None,
            audio_tracks: None,
            error: Some("M3U8 çalma listesinde segment bulunamadı.".to_string()),
        });
    }

    let first_seg_buf = fetch_bytes(client, &segments[0], referer, origin, &[], 15).await?;
    let first_bytes_hex = hex_spaced(&first_seg_buf);
    let raw_bytes_base64 = BASE64.encode(&first_seg_buf[..first_seg_buf.len().min(512)]);

    let suggestion = if let Some((key_url, iv_hex)) = key_info {
        let extra_storage = match (sp, sp_t) {
            (Some(s), Some(t)) => Some(compute_x_sp(s, t)),
            _ => None,
        };
        let extra: Vec<(&str, &str)> = extra_storage
            .as_deref()
            .map(|v| vec![("X-Sp", v)])
            .unwrap_or_default();
        let key_buf = fetch_bytes(client, &key_url, referer, origin, &extra, 12)
            .await
            .map_err(|e| format!("AES-128 anahtarı alınamadı: {}", e))?;
        let key_hex = hex::encode(&key_buf);
        // When EXT-X-MAP init segment is prepended at index 0, verify AES-128 against index 1 (first media segment)
        let (verify_buf, verify_idx) = if init_segment_present && segments.len() > 1 {
            let m_buf = fetch_bytes(client, &segments[1], referer, origin, &[], 15)
                .await
                .unwrap_or_else(|_| first_seg_buf.clone());
            (m_buf, 0usize)
        } else {
            (first_seg_buf.clone(), 0usize)
        };
        let verified = apply_decryption(
            &verify_buf,
            "aes-128",
            &key_hex,
            &iv_hex,
            0,
            media_sequence,
            verify_idx,
        )
        .map(|dec| is_fmp4_or_mp4(&dec) || detect_ts_offset(&dec) >= 0)
        .unwrap_or(false);

        DecryptionSuggestion {
            method: "aes-128".to_string(),
            key: Some(key_hex),
            iv: Some(iv_hex),
            strip_bytes: None,
            media_sequence,
            confidence: if verified { "high" } else { "medium" }.to_string(),
            details: if verified {
                "AES-128 HLS şifrelemesi tespit edildi ve anahtar doğrulandı.".to_string()
            } else {
                "AES-128 HLS şifrelemesi tespit edildi.".to_string()
            },
        }
    } else if is_fmp4_or_mp4(&first_seg_buf) {
        DecryptionSuggestion {
            method: "none".to_string(),
            key: None,
            iv: None,
            strip_bytes: None,
            media_sequence,
            confidence: "high".to_string(),
            details: "Geçerli fMP4/CMAF formatı.".to_string(),
        }
    } else {
        let offset = detect_ts_offset(&first_seg_buf);
        if offset == 0 {
            DecryptionSuggestion {
                method: "none".to_string(),
                key: None,
                iv: None,
                strip_bytes: None,
                media_sequence,
                confidence: "high".to_string(),
                details: "Doğrudan geçerli TS formatı.".to_string(),
            }
        } else if offset > 0 {
            DecryptionSuggestion {
                method: "strip".to_string(),
                key: None,
                iv: None,
                strip_bytes: Some(offset as usize),
                media_sequence,
                confidence: "high".to_string(),
                details: format!(
                    "İlk {} byte sahte PNG/meta verisi içeriyor, sonrasında TS formatı başlıyor.",
                    offset
                ),
            }
        } else {
            let xor = detect_xor_key(&first_seg_buf);
            if xor >= 0 {
                DecryptionSuggestion {
                    method: "xor".to_string(),
                    key: Some(format!("0x{:02x}", xor)),
                    iv: None,
                    strip_bytes: None,
                    media_sequence,
                    confidence: "high".to_string(),
                    details: format!("Tek byte XOR şifreleme tespit edildi. Anahtar: 0x{:X}", xor),
                }
            } else {
                DecryptionSuggestion {
                    method: "none".to_string(),
                    key: None,
                    iv: None,
                    strip_bytes: None,
                    media_sequence,
                    confidence: "low".to_string(),
                    details: "Bilinmeyen format".to_string(),
                }
            }
        }
    };

    let estimated_size =
        estimate_segments_size(client, &segments, referer, origin, first_seg_buf.len()).await;

    Ok(AnalyzeResult {
        success: true,
        is_playlist: true,
        total_segments: segments.len(),
        segments,
        has_init_segment: init_segment_present,
        media_sequence,
        size: first_seg_buf.len(),
        estimated_size,
        first_bytes_hex,
        raw_bytes_base64,
        suggestion,
        audio_segments: None,
        audio_has_init_segment: None,
        audio_suggestion: None,
        audio_media_sequence: None,
        audio_tracks: None,
        error: None,
    })
}

pub async fn analyze_url(
    client: &Client,
    url: &str,
    referer: Option<&str>,
    quality: Option<&str>,
    audio_url: Option<&str>,
    audio_lang: Option<&str>,
    sp: Option<&str>,
    sp_t: Option<i64>,
) -> Result<AnalyzeResult, String> {
    let origin = referer.and_then(origin_from_url);
    let make_xsp = || -> Option<String> {
        match (sp, sp_t) {
            (Some(s), Some(t)) if !s.is_empty() => Some(compute_x_sp(s, t)),
            _ => None,
        }
    };

    let xsp1 = make_xsp();
    let extra1: Vec<(&str, &str)> = xsp1.as_deref().map(|v| vec![("X-Sp", v)]).unwrap_or_default();
    let (buf, final_url) =
        fetch_bytes_with_meta(client, url, referer, origin.as_deref(), &extra1, 15).await?;
    let content = String::from_utf8_lossy(&buf)
        .trim_start_matches('\u{FEFF}')
        .trim()
        .to_string();

    if !content.starts_with("#EXTM3U") {
        let suggestion = if is_fmp4_or_mp4(&buf) {
            DecryptionSuggestion {
                method: "none".to_string(),
                key: None,
                iv: None,
                strip_bytes: None,
                media_sequence: 0,
                confidence: "high".to_string(),
                details: "Doğrudan geçerli MP4/fMP4 formatı.".to_string(),
            }
        } else {
            let offset = detect_ts_offset(&buf);
            if offset == 0 {
                DecryptionSuggestion {
                    method: "none".to_string(),
                    key: None,
                    iv: None,
                    strip_bytes: None,
                    media_sequence: 0,
                    confidence: "high".to_string(),
                    details: "Doğrudan geçerli TS formatı.".to_string(),
                }
            } else if offset > 0 {
                DecryptionSuggestion {
                    method: "strip".to_string(),
                    key: None,
                    iv: None,
                    strip_bytes: Some(offset as usize),
                    media_sequence: 0,
                    confidence: "high".to_string(),
                    details: format!("İlk {} byte sahte PNG/meta verisi içeriyor.", offset),
                }
            } else {
                let xor = detect_xor_key(&buf);
                if xor >= 0 {
                    DecryptionSuggestion {
                        method: "xor".to_string(),
                        key: Some(format!("0x{:02x}", xor)),
                        iv: None,
                        strip_bytes: None,
                        media_sequence: 0,
                        confidence: "high".to_string(),
                        details: format!("Tek byte XOR şifreleme tespit edildi. Anahtar: 0x{:X}", xor),
                    }
                } else {
                    DecryptionSuggestion {
                        method: "none".to_string(),
                        key: None,
                        iv: None,
                        strip_bytes: None,
                        media_sequence: 0,
                        confidence: "low".to_string(),
                        details: "Bilinmeyen format".to_string(),
                    }
                }
            }
        };

        return Ok(AnalyzeResult {
            success: true,
            is_playlist: false,
            total_segments: 1,
            segments: vec![url.to_string()],
            has_init_segment: false,
            media_sequence: 0,
            size: buf.len(),
            estimated_size: EstimatedSize {
                bytes: buf.len() as u64,
                exact: true,
                measured_segments: 1,
                method: "direct".to_string(),
            },
            first_bytes_hex: hex_spaced(&buf),
            raw_bytes_base64: BASE64.encode(&buf[..buf.len().min(512)]),
            suggestion,
            audio_segments: None,
            audio_has_init_segment: None,
            audio_suggestion: None,
            audio_media_sequence: None,
            audio_tracks: None,
            error: None,
        });
    }

    if content.contains("#EXT-X-STREAM-INF") {
        let base_url = Url::parse(&final_url).map_err(|e| format!("Geçersiz master URL: {}", e))?;
        let lines: Vec<&str> = content.lines().collect();
        static RE_RES: OnceLock<Regex> = OnceLock::new();
        let re_res = RE_RES.get_or_init(|| Regex::new(r"(?i)(\d+)x(\d+)").unwrap());

        let mut best_url: Option<String> = None;
        let mut best_rank: (u64, u64, u64) = (0, 0, 0);
        let mut best_aud_group: Option<String> = None;
        let mut matched_url: Option<String> = None;
        let mut matched_aud_group: Option<String> = None;
        let mut audio_tracks: Vec<(String, AudioTrackMeta)> = Vec::new();

        for i in 0..lines.len() {
            let line = lines[i].trim();
            if line.starts_with("#EXT-X-MEDIA:") && line.contains("TYPE=AUDIO") {
                let attrs = parse_hls_attr_line(&line["#EXT-X-MEDIA:".len()..]);
                if let Some(uri) = attrs.get("URI") {
                    let resolved = base_url
                        .join(uri)
                        .map(|u| u.to_string())
                        .unwrap_or_else(|_| uri.clone());
                    let group_id = attrs.get("GROUP-ID").cloned().unwrap_or_default();
                    audio_tracks.push((
                        group_id,
                        AudioTrackMeta {
                            name: attrs.get("NAME").cloned().unwrap_or_default(),
                            language: attrs.get("LANGUAGE").cloned().unwrap_or_default().to_lowercase(),
                            is_default: attrs.get("DEFAULT").map(|v| v == "YES").unwrap_or(false),
                            uri: resolved,
                        },
                    ));
                }
            } else if line.starts_with("#EXT-X-STREAM-INF:") {
                let attrs = parse_hls_attr_line(&line["#EXT-X-STREAM-INF:".len()..]);
                let (w, h) = attrs
                    .get("RESOLUTION")
                    .and_then(|r| re_res.captures(r))
                    .map(|c| {
                        (
                            c[1].parse::<u64>().unwrap_or(0),
                            c[2].parse::<u64>().unwrap_or(0),
                        )
                    })
                    .unwrap_or((0, 0));
                let bw = attrs
                    .get("BANDWIDTH")
                    .and_then(|b| b.parse::<u64>().ok())
                    .unwrap_or(0);
                let aud_grp = attrs.get("AUDIO").cloned();

                let mut next_url = None;
                for lj in &lines[i + 1..] {
                    let t = lj.trim();
                    if !t.is_empty() && !t.starts_with('#') {
                        next_url = base_url.join(t).ok().map(|u| u.to_string());
                        break;
                    }
                }
                if let Some(cur) = next_url {
                    let rank = (h, w, bw);
                    if let Some(q) = quality {
                        let matches_q = (h > 0 && format!("{}p", h) == q)
                            || (w == 1920 && q == "1080p")
                            || (w == 1280 && q == "720p")
                            || (w == 854 && q == "480p")
                            || (w == 640 && q == "360p");
                        if matches_q {
                            matched_url = Some(cur.clone());
                            matched_aud_group = aud_grp.clone();
                        }
                    }
                    if rank > best_rank || best_url.is_none() {
                        best_rank = rank;
                        best_url = Some(cur);
                        best_aud_group = aud_grp;
                    }
                }
            }
        }

        let final_video_url = matched_url.clone().or(best_url);
        let active_group = if matched_url.is_some() {
            matched_aud_group
        } else {
            best_aud_group
        };

        let mut chosen_audio_url = audio_url.filter(|s| !s.is_empty()).map(|s| s.to_string());
        if chosen_audio_url.is_none() && !audio_tracks.is_empty() {
            let group_pool: Vec<&AudioTrackMeta> = audio_tracks
                .iter()
                .filter(|(g, _)| {
                    active_group
                        .as_deref()
                        .map(|ag| g.is_empty() || g == ag)
                        .unwrap_or(true)
                })
                .map(|(_, m)| m)
                .collect();
            let pool: Vec<&AudioTrackMeta> = if group_pool.is_empty() {
                audio_tracks.iter().map(|(_, m)| m).collect()
            } else {
                group_pool
            };

            let picked = audio_lang
                .filter(|s| !s.is_empty())
                .and_then(|target| {
                    let tl = target.to_lowercase();
                    let prefix: String = tl.chars().take(2).collect();
                    pool.iter()
                        .copied()
                        .find(|t| t.language == tl || (!prefix.is_empty() && t.language.starts_with(&prefix)))
                })
                .or_else(|| pool.iter().copied().find(|t| t.is_default))
                .or_else(|| {
                    pool.iter()
                        .copied()
                        .find(|t| t.language == "tur" || t.language == "tr")
                })
                .or_else(|| pool.first().copied());

            chosen_audio_url = picked.map(|p| p.uri.clone());
        }

        if let Some(vid_url) = final_video_url {
            let xsp_v = make_xsp();
            let extra_v: Vec<(&str, &str)> =
                xsp_v.as_deref().map(|v| vec![("X-Sp", v)]).unwrap_or_default();
            let (vid_buf, vid_final_url) =
                fetch_bytes_with_meta(client, &vid_url, referer, origin.as_deref(), &extra_v, 15).await?;
            let vid_str = String::from_utf8_lossy(&vid_buf)
                .trim_start_matches('\u{FEFF}')
                .trim()
                .to_string();
            let mut vid_res = analyze_media_playlist(
                client,
                &vid_str,
                &vid_final_url,
                referer,
                origin.as_deref(),
                sp,
                sp_t,
            )
            .await?;

            if let Some(aud_url) = chosen_audio_url {
                if !vid_res.segments.is_empty() {
                    let xsp_a = make_xsp();
                    let extra_a: Vec<(&str, &str)> =
                        xsp_a.as_deref().map(|v| vec![("X-Sp", v)]).unwrap_or_default();
                    let (aud_buf, aud_final_url) =
                        fetch_bytes_with_meta(client, &aud_url, referer, origin.as_deref(), &extra_a, 15).await?;
                    let aud_str = String::from_utf8_lossy(&aud_buf)
                        .trim_start_matches('\u{FEFF}')
                        .trim()
                        .to_string();
                    let aud_res = analyze_media_playlist(
                        client,
                        &aud_str,
                        &aud_final_url,
                        referer,
                        origin.as_deref(),
                        sp,
                        sp_t,
                    )
                    .await?;
                    vid_res.estimated_size.bytes = vid_res
                        .estimated_size
                        .bytes
                        .saturating_add(aud_res.estimated_size.bytes);
                    vid_res.audio_segments = Some(aud_res.segments);
                    vid_res.audio_has_init_segment = Some(aud_res.has_init_segment);
                    vid_res.audio_suggestion = Some(aud_res.suggestion);
                    vid_res.audio_media_sequence = Some(aud_res.media_sequence);
                    vid_res.audio_tracks = Some(audio_tracks.into_iter().map(|(_, m)| m).collect());
                }
            }
            return Ok(vid_res);
        }
    }

    // Direct media playlist (possibly with explicit separate audio_url)
    let mut vid_res =
        analyze_media_playlist(client, &content, &final_url, referer, origin.as_deref(), sp, sp_t)
            .await?;

    if let Some(aud_url) = audio_url.filter(|s| !s.is_empty()) {
        if !vid_res.segments.is_empty() {
            let xsp_a = make_xsp();
            let extra_a: Vec<(&str, &str)> =
                xsp_a.as_deref().map(|v| vec![("X-Sp", v)]).unwrap_or_default();
            let (aud_buf, aud_final_url) =
                fetch_bytes_with_meta(client, aud_url, referer, origin.as_deref(), &extra_a, 15).await?;
            let aud_str = String::from_utf8_lossy(&aud_buf)
                .trim_start_matches('\u{FEFF}')
                .trim()
                .to_string();
            let aud_res = analyze_media_playlist(
                client,
                &aud_str,
                &aud_final_url,
                referer,
                origin.as_deref(),
                sp,
                sp_t,
            )
            .await?;
            vid_res.estimated_size.bytes = vid_res
                .estimated_size
                .bytes
                .saturating_add(aud_res.estimated_size.bytes);
            vid_res.audio_segments = Some(aud_res.segments);
            vid_res.audio_has_init_segment = Some(aud_res.has_init_segment);
            vid_res.audio_suggestion = Some(aud_res.suggestion);
            vid_res.audio_media_sequence = Some(aud_res.media_sequence);
        }
    }

    Ok(vid_res)
}
