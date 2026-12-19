use reqwest::header::{HeaderMap, HeaderName, HeaderValue, ORIGIN, REFERER, USER_AGENT};
use reqwest::{redirect, Client};
use serde::Serialize;
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Semaphore;
use url::Url;

pub const DEFAULT_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

pub fn build_http_client() -> Client {
    Client::builder()
        .danger_accept_invalid_certs(true)
        .pool_max_idle_per_host(64)
        .tcp_keepalive(Some(Duration::from_secs(30)))
        .connect_timeout(Duration::from_secs(10))
        .redirect(redirect::Policy::limited(6))
        .user_agent(DEFAULT_UA)
        .build()
        .expect("Failed to build reqwest client")
}

pub fn origin_from_url(raw: &str) -> Option<String> {
    Url::parse(raw)
        .ok()
        .map(|u| u.origin().ascii_serialization())
        .filter(|o| o != "null")
}

fn build_headers(
    url: &str,
    referer: Option<&str>,
    origin: Option<&str>,
    extra: &[(&str, &str)],
) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(USER_AGENT, HeaderValue::from_static(DEFAULT_UA));

    let ref_val = referer
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .or_else(|| origin_from_url(url).map(|o| format!("{}/", o)));
    if let Some(r) = ref_val {
        if let Ok(hv) = HeaderValue::from_str(&r) {
            headers.insert(REFERER, hv);
        }
    }

    let org_val = origin
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .or_else(|| referer.and_then(origin_from_url))
        .or_else(|| origin_from_url(url));
    if let Some(o) = org_val {
        if let Ok(hv) = HeaderValue::from_str(&o) {
            headers.insert(ORIGIN, hv);
        }
    }

    headers.insert(
        HeaderName::from_static("sec-fetch-dest"),
        HeaderValue::from_static("empty"),
    );
    headers.insert(
        HeaderName::from_static("sec-fetch-mode"),
        HeaderValue::from_static("cors"),
    );
    headers.insert(
        HeaderName::from_static("sec-fetch-site"),
        HeaderValue::from_static("cross-site"),
    );

    for (k, v) in extra {
        if let (Ok(name), Ok(val)) = (
            HeaderName::from_bytes(k.as_bytes()),
            HeaderValue::from_str(v),
        ) {
            headers.insert(name, val);
        }
    }

    headers
}

pub async fn fetch_bytes_with_meta(
    client: &Client,
    url: &str,
    referer: Option<&str>,
    origin: Option<&str>,
    extra: &[(&str, &str)],
    timeout_secs: u64,
) -> Result<(Vec<u8>, String), String> {
    let headers = build_headers(url, referer, origin, extra);
    let resp = client
        .get(url)
        .headers(headers)
        .timeout(Duration::from_secs(timeout_secs))
        .send()
        .await
        .map_err(|e| format!("İstek hatası: {}", e))?;

    let status = resp.status();
    let final_url = resp.url().to_string();
    if !status.is_success() {
        return Err(format!("HTTP Status {}", status.as_u16()));
    }
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| format!("Yanıt okuma hatası: {}", e))?;
    Ok((bytes.to_vec(), final_url))
}

pub async fn fetch_bytes(
    client: &Client,
    url: &str,
    referer: Option<&str>,
    origin: Option<&str>,
    extra: &[(&str, &str)],
    timeout_secs: u64,
) -> Result<Vec<u8>, String> {
    let (bytes, _) = fetch_bytes_with_meta(client, url, referer, origin, extra, timeout_secs).await?;
    Ok(bytes)
}

pub async fn fetch_text_with_meta(
    client: &Client,
    url: &str,
    referer: Option<&str>,
    origin: Option<&str>,
    extra: &[(&str, &str)],
    timeout_secs: u64,
) -> Result<(String, String), String> {
    let (bytes, final_url) =
        fetch_bytes_with_meta(client, url, referer, origin, extra, timeout_secs).await?;
    Ok((String::from_utf8_lossy(&bytes).into_owned(), final_url))
}

pub async fn fetch_content_length(
    client: &Client,
    url: &str,
    referer: Option<&str>,
    origin: Option<&str>,
) -> Option<u64> {
    let headers = build_headers(url, referer, origin, &[]);
    let resp = client
        .head(url)
        .headers(headers)
        .timeout(Duration::from_secs(8))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    resp.headers()
        .get(reqwest::header::CONTENT_LENGTH)?
        .to_str()
        .ok()?
        .parse::<u64>()
        .ok()
}

pub async fn check_url_reachable(client: &Client, url: &str, referer: &str) -> bool {
    let headers = build_headers(url, Some(referer), None, &[]);
    let resp = client
        .head(url)
        .headers(headers)
        .timeout(Duration::from_secs(8))
        .send()
        .await;
    match resp {
        Ok(r) => matches!(r.status().as_u16(), 200 | 206 | 302),
        Err(_) => false,
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EstimatedSize {
    pub bytes: u64,
    pub exact: bool,
    pub measured_segments: usize,
    pub method: String,
}

pub async fn estimate_segments_size(
    client: &Client,
    segments: &[String],
    referer: Option<&str>,
    origin: Option<&str>,
    first_segment_size: usize,
) -> EstimatedSize {
    let total = segments.len();
    if total == 0 {
        return EstimatedSize {
            bytes: 0,
            exact: true,
            measured_segments: 0,
            method: "empty".to_string(),
        };
    }

    let max_measured = total.min(12);
    let mut indices = Vec::new();
    let mut seen = HashSet::new();
    for i in 0..max_measured {
        let idx = if max_measured == 1 {
            0
        } else {
            ((i * (total - 1)) as f64 / (max_measured - 1) as f64).round() as usize
        };
        if seen.insert(idx) {
            indices.push(idx);
        }
    }
    indices.sort_unstable();

    let mut measured: Vec<u64> = Vec::new();
    if seen.contains(&0) && first_segment_size > 0 {
        measured.push(first_segment_size as u64);
    }

    let sem = Arc::new(Semaphore::new(8));
    let mut handles = Vec::new();
    for idx in indices {
        if idx == 0 && first_segment_size > 0 {
            continue;
        }
        let client_c = client.clone();
        let url = segments[idx].clone();
        let ref_c = referer.map(|s| s.to_string());
        let org_c = origin.map(|s| s.to_string());
        let sem_c = sem.clone();
        handles.push(tokio::spawn(async move {
            let _permit = sem_c.acquire().await.ok()?;
            fetch_content_length(&client_c, &url, ref_c.as_deref(), org_c.as_deref()).await
        }));
    }

    for h in handles {
        if let Ok(Some(sz)) = h.await {
            measured.push(sz);
        }
    }

    if measured.len() == total {
        return EstimatedSize {
            bytes: measured.iter().sum(),
            exact: true,
            measured_segments: measured.len(),
            method: "all-segments".to_string(),
        };
    }

    let avg = if !measured.is_empty() {
        measured.iter().sum::<u64>() as f64 / measured.len() as f64
    } else {
        first_segment_size as f64
    };

    EstimatedSize {
        bytes: (avg * total as f64).round() as u64,
        exact: false,
        measured_segments: measured.len(),
        method: "even-sample".to_string(),
    }
}
