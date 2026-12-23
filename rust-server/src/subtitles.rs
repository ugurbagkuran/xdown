use regex::Regex;
use std::sync::OnceLock;

fn parse_ts_ms(ts: &str) -> Option<i64> {
    let clean = ts.trim().replace(',', ".");
    let parts: Vec<&str> = clean.split(':').collect();
    match parts.len() {
        3 => {
            let h: i64 = parts[0].parse().ok()?;
            let m: i64 = parts[1].parse().ok()?;
            let sec_parts: Vec<&str> = parts[2].split('.').collect();
            let s: i64 = sec_parts[0].parse().ok()?;
            let ms_str = sec_parts.get(1).copied().unwrap_or("0");
            let ms = parse_millis(ms_str)?;
            Some(((h * 3600) + (m * 60) + s) * 1000 + ms)
        }
        2 => {
            let m: i64 = parts[0].parse().ok()?;
            let sec_parts: Vec<&str> = parts[1].split('.').collect();
            let s: i64 = sec_parts[0].parse().ok()?;
            let ms_str = sec_parts.get(1).copied().unwrap_or("0");
            let ms = parse_millis(ms_str)?;
            Some((m * 60 + s) * 1000 + ms)
        }
        _ => None,
    }
}

fn parse_millis(raw: &str) -> Option<i64> {
    let digits: String = raw.chars().take(3).collect();
    if digits.is_empty() {
        return Some(0);
    }
    let val: i64 = digits.parse().ok()?;
    match digits.len() {
        1 => Some(val * 100),
        2 => Some(val * 10),
        _ => Some(val),
    }
}

fn fmt_ts(ms: i64, sep: char) -> String {
    let clamped = ms.max(0);
    let h = clamped / 3_600_000;
    let m = (clamped % 3_600_000) / 60_000;
    let s = (clamped % 60_000) / 1000;
    let rem = clamped % 1000;
    format!("{:02}:{:02}:{:02}{}{:03}", h, m, s, sep, rem)
}

fn strip_vtt_tags(text: &str) -> String {
    static RE_VTT_TAG: OnceLock<Regex> = OnceLock::new();
    // Preserve basic <i>, </i>, <b>, </b>, <u>, </u> that VLC supports, strip WebVTT class/voice/timestamp tags
    let re = RE_VTT_TAG.get_or_init(|| {
        Regex::new(r"</?(?:c(?:\.[^>]*)?|v(?:\s+[^>]*)?|lang(?:\s+[^>]*)?|ruby|rt|\d{2}:\d{2}[^>]*)>").unwrap()
    });
    re.replace_all(text, "").to_string()
}

pub fn convert_to_srt(content: &str, offset_secs: f64) -> String {
    let offset_ms = (offset_secs * 1000.0).round() as i64;
    let normalized = content
        .trim_start_matches('\u{FEFF}')
        .replace("\r\n", "\n")
        .replace('\r', "\n");

    let mut out = String::with_capacity(normalized.len() + 256);
    let mut cue_index: usize = 0;

    for block in normalized.split("\n\n") {
        let lines: Vec<&str> = block
            .lines()
            .map(|l| l.trim_end())
            .filter(|l| !l.trim().is_empty())
            .collect();
        if lines.is_empty() {
            continue;
        }
        let first = lines[0].trim();
        if first.starts_with("WEBVTT")
            || first.starts_with("NOTE")
            || first.starts_with("STYLE")
            || first.starts_with("REGION")
        {
            continue;
        }

        let ts_idx = lines.iter().position(|l| l.contains("-->"));
        let Some(ti) = ts_idx else {
            continue;
        };

        let ts_line = lines[ti];
        let mut arrow_parts = ts_line.splitn(2, "-->");
        let Some(start_raw) = arrow_parts.next() else {
            continue;
        };
        let Some(end_rest) = arrow_parts.next() else {
            continue;
        };
        let end_raw = end_rest.split_whitespace().next().unwrap_or("");

        let (Some(start_ms), Some(end_ms)) = (parse_ts_ms(start_raw), parse_ts_ms(end_raw)) else {
            continue;
        };

        let body_lines: Vec<String> = lines[ti + 1..]
            .iter()
            .map(|l| strip_vtt_tags(l).trim().to_string())
            .filter(|l| !l.is_empty())
            .collect();
        if body_lines.is_empty() {
            continue;
        }

        let s_ms = (start_ms + offset_ms).max(0);
        let e_ms = (end_ms + offset_ms).max(s_ms + 100);

        cue_index += 1;
        out.push_str(&format!(
            "{}\r\n{} --> {}\r\n{}\r\n\r\n",
            cue_index,
            fmt_ts(s_ms, ','),
            fmt_ts(e_ms, ','),
            body_lines.join("\r\n")
        ));
    }

    out
}

pub fn shift_vtt(content: &str, offset_secs: f64) -> String {
    if offset_secs.abs() < 0.001 {
        return content.to_string();
    }
    let offset_ms = (offset_secs * 1000.0).round() as i64;
    let normalized = content
        .trim_start_matches('\u{FEFF}')
        .replace("\r\n", "\n")
        .replace('\r', "\n");

    let mut out_lines = Vec::new();
    for line in normalized.lines() {
        if line.contains("-->") {
            let mut parts = line.splitn(2, "-->");
            if let (Some(s_raw), Some(e_rest)) = (parts.next(), parts.next()) {
                let mut tokens = e_rest.split_whitespace();
                let e_raw = tokens.next().unwrap_or("");
                let rest_settings: Vec<&str> = tokens.collect();
                if let (Some(sm), Some(em)) = (parse_ts_ms(s_raw), parse_ts_ms(e_raw)) {
                    let ns = (sm + offset_ms).max(0);
                    let ne = (em + offset_ms).max(ns + 100);
                    if rest_settings.is_empty() {
                        out_lines.push(format!("{} --> {}", fmt_ts(ns, '.'), fmt_ts(ne, '.')));
                    } else {
                        out_lines.push(format!(
                            "{} --> {} {}",
                            fmt_ts(ns, '.'),
                            fmt_ts(ne, '.'),
                            rest_settings.join(" ")
                        ));
                    }
                    continue;
                }
            }
        }
        out_lines.push(line.to_string());
    }
    out_lines.join("\n")
}

pub fn ensure_vtt(content: &str) -> String {
    let trimmed = content.trim_start_matches('\u{FEFF}').trim_start();
    if trimmed.starts_with("WEBVTT") {
        return trimmed.to_string();
    }
    let normalized = trimmed.replace("\r\n", "\n").replace('\r', "\n");
    let mut out = String::with_capacity(normalized.len() + 16);
    out.push_str("WEBVTT\n\n");
    for line in normalized.lines() {
        if line.contains("-->") {
            let mut parts = line.splitn(2, "-->");
            if let (Some(s_raw), Some(e_rest)) = (parts.next(), parts.next()) {
                let mut tokens = e_rest.split_whitespace();
                let e_raw = tokens.next().unwrap_or("");
                let rest: Vec<&str> = tokens.collect();
                if let (Some(sm), Some(em)) = (parse_ts_ms(s_raw), parse_ts_ms(e_raw)) {
                    if rest.is_empty() {
                        out.push_str(&format!("{} --> {}\n", fmt_ts(sm, '.'), fmt_ts(em, '.')));
                    } else {
                        out.push_str(&format!(
                            "{} --> {} {}\n",
                            fmt_ts(sm, '.'),
                            fmt_ts(em, '.'),
                            rest.join(" ")
                        ));
                    }
                    continue;
                }
            }
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

/// Pure-Rust uncompressed ZIP (STORE, method 0) with UTF-8 filename flag.
pub fn build_store_zip(entries: &[(String, Vec<u8>)]) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut central = Vec::new();

    for (name, data) in entries {
        let name_bytes = name.as_bytes();
        let crc = crc32_ieee(data);
        let size = data.len() as u32;
        let offset = buf.len() as u32;

        // Local file header (30 bytes + name + data)
        buf.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        buf.extend_from_slice(&20u16.to_le_bytes()); // version needed
        buf.extend_from_slice(&0x0800u16.to_le_bytes()); // UTF-8 filename flag
        buf.extend_from_slice(&0u16.to_le_bytes()); // method: STORE
        buf.extend_from_slice(&0u16.to_le_bytes()); // mod time
        buf.extend_from_slice(&0x5421u16.to_le_bytes()); // mod date
        buf.extend_from_slice(&crc.to_le_bytes());
        buf.extend_from_slice(&size.to_le_bytes());
        buf.extend_from_slice(&size.to_le_bytes());
        buf.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes()); // extra len
        buf.extend_from_slice(name_bytes);
        buf.extend_from_slice(data);

        // Central directory header (46 bytes + name)
        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes()); // version made by
        central.extend_from_slice(&20u16.to_le_bytes()); // version needed
        central.extend_from_slice(&0x0800u16.to_le_bytes()); // UTF-8 flag
        central.extend_from_slice(&0u16.to_le_bytes()); // method: STORE
        central.extend_from_slice(&0u16.to_le_bytes()); // mod time
        central.extend_from_slice(&0x5421u16.to_le_bytes()); // mod date
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes()); // extra len
        central.extend_from_slice(&0u16.to_le_bytes()); // comment len
        central.extend_from_slice(&0u16.to_le_bytes()); // disk start
        central.extend_from_slice(&0u16.to_le_bytes()); // internal attr
        central.extend_from_slice(&0u32.to_le_bytes()); // external attr
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name_bytes);
    }

    let cd_offset = buf.len() as u32;
    let cd_size = central.len() as u32;
    let count = entries.len() as u16;
    buf.extend_from_slice(&central);

    // End of central directory (22 bytes)
    buf.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes());
    buf.extend_from_slice(&count.to_le_bytes());
    buf.extend_from_slice(&count.to_le_bytes());
    buf.extend_from_slice(&cd_size.to_le_bytes());
    buf.extend_from_slice(&cd_offset.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes());

    buf
}
