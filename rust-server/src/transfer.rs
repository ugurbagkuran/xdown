use crate::config::{load_transfers, save_transfers, TransferRecord};
use crate::egress::EgressTracker;
use chrono::Utc;
use futures_util::StreamExt;
use reqwest::multipart::{Form, Part};
use reqwest::{Body, Client};
use serde::Serialize;
use serde_json::Value;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::fs::File;
use tokio::sync::RwLock;
use tokio_util::io::ReaderStream;
use uuid::Uuid;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TransferJob {
    pub id: String,
    pub file: String,
    pub provider: String,
    pub status: String, // "uploading" | "completed" | "error"
    pub url: Option<String>,
    pub error: Option<String>,
    pub size: u64,
    pub created_at: String,
}

#[derive(Clone)]
pub struct TransferManager {
    pub jobs: Arc<RwLock<HashMap<String, TransferJob>>>,
}

impl TransferManager {
    pub fn new() -> Self {
        Self {
            jobs: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    pub async fn start_upload(
        &self,
        client: Client,
        downloads_dir: String,
        file_name: String,
        preferred_provider: String,
        egress: Option<EgressTracker>,
    ) -> Result<TransferJob, String> {
        let file_path = Path::new(&downloads_dir).join(&file_name);
        let meta = tokio::fs::metadata(&file_path)
            .await
            .map_err(|e| format!("Dosya bulunamadı: {}", e))?;
        if !meta.is_file() {
            return Err("Belirtilen yol bir dosya değil.".to_string());
        }
        let size = meta.len();
        let job_id = Uuid::new_v4().to_string();
        let job = TransferJob {
            id: job_id.clone(),
            file: file_name.clone(),
            provider: preferred_provider.clone(),
            status: "uploading".to_string(),
            url: None,
            error: None,
            size,
            created_at: Utc::now().to_rfc3339(),
        };
        self.jobs.write().await.insert(job_id.clone(), job.clone());

        let mgr = self.clone();
        let job_id_c = job_id.clone();
        tokio::spawn(async move {
            let res = upload_file_with_fallback(
                &client,
                &file_path,
                &file_name,
                &preferred_provider,
                egress,
            )
            .await;
            let mut jobs = mgr.jobs.write().await;
            match res {
                Ok((used_provider, link)) => {
                    if let Some(j) = jobs.get_mut(&job_id_c) {
                        j.status = "completed".to_string();
                        j.provider = used_provider.clone();
                        j.url = Some(link.clone());
                    }
                    let mut records = load_transfers(&downloads_dir);
                    records.insert(
                        file_name.clone(),
                        TransferRecord {
                            file: file_name,
                            provider: used_provider,
                            url: link,
                            size,
                            uploaded_at: Utc::now().to_rfc3339(),
                        },
                    );
                    save_transfers(&downloads_dir, &records);
                }
                Err(err) => {
                    if let Some(j) = jobs.get_mut(&job_id_c) {
                        j.status = "error".to_string();
                        j.error = Some(err);
                    }
                }
            }
        });

        Ok(job)
    }

    pub async fn get_job(&self, job_id: &str) -> Option<TransferJob> {
        self.jobs.read().await.get(job_id).cloned()
    }
}

fn counted_file_body(file: File, egress: Option<EgressTracker>) -> Body {
    let stream = ReaderStream::with_capacity(file, 64 * 1024).inspect(move |res| {
        if let (Some(ref tracker), Ok(bytes)) = (&egress, res) {
            tracker.add_bytes(bytes.len() as u64);
        }
    });
    Body::wrap_stream(stream)
}

pub async fn upload_file_to_gofile(
    client: &Client,
    file_path: &Path,
    file_name: &str,
    egress: Option<EgressTracker>,
) -> Result<String, String> {
    let file = File::open(file_path)
        .await
        .map_err(|e| format!("Dosya açılamadı: {}", e))?;
    let size = file
        .metadata()
        .await
        .map_err(|e| format!("Metadata hatası: {}", e))?
        .len();

    let body = counted_file_body(file, egress);
    let part = Part::stream_with_length(body, size).file_name(file_name.to_string());
    let form = Form::new().part("file", part);

    let resp = client
        .post("https://upload.gofile.io/uploadfile")
        .multipart(form)
        .timeout(Duration::from_secs(3600))
        .send()
        .await
        .map_err(|e| format!("Gofile bağlantı hatası: {}", e))?;

    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        let preview: String = text.chars().take(200).collect();
        return Err(format!("Gofile HTTP {}: {}", status.as_u16(), preview));
    }

    let val: Value =
        serde_json::from_str(&text).map_err(|e| format!("Gofile JSON hatası: {}", e))?;
    if val.get("status").and_then(|v| v.as_str()) != Some("ok") {
        let preview: String = text.chars().take(200).collect();
        return Err(format!("Gofile hata yanıtı: {}", preview));
    }
    let download_page = val
        .get("data")
        .and_then(|d| d.get("downloadPage"))
        .and_then(|u| u.as_str())
        .ok_or_else(|| "Gofile downloadPage bulunamadı.".to_string())?;
    Ok(download_page.to_string())
}

pub async fn upload_file_to_buzzheavier(
    client: &Client,
    file_path: &Path,
    file_name: &str,
    egress: Option<EgressTracker>,
) -> Result<String, String> {
    let file = File::open(file_path)
        .await
        .map_err(|e| format!("Dosya açılamadı: {}", e))?;
    let size = file
        .metadata()
        .await
        .map_err(|e| format!("Metadata hatası: {}", e))?
        .len();

    let encoded_name = percent_encoding::utf8_percent_encode(
        file_name,
        percent_encoding::NON_ALPHANUMERIC,
    );
    let url = format!("https://w.buzzheavier.com/{}", encoded_name);

    let body = counted_file_body(file, egress);

    let resp = client
        .put(&url)
        .header(reqwest::header::CONTENT_LENGTH, size)
        .body(body)
        .timeout(Duration::from_secs(3600))
        .send()
        .await
        .map_err(|e| format!("Buzzheavier bağlantı hatası: {}", e))?;

    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        let preview: String = text.chars().take(200).collect();
        return Err(format!(
            "Buzzheavier HTTP {}: {}",
            status.as_u16(),
            preview
        ));
    }

    let val: Value =
        serde_json::from_str(&text).map_err(|e| format!("Buzzheavier JSON hatası: {}", e))?;
    let id = val
        .get("data")
        .and_then(|d| d.get("id"))
        .and_then(|u| u.as_str())
        .ok_or_else(|| "Buzzheavier dosya ID bulunamadı.".to_string())?;
    Ok(format!("https://buzzheavier.com/{}", id))
}

pub async fn upload_file_with_fallback(
    client: &Client,
    file_path: &Path,
    file_name: &str,
    preferred_provider: &str,
    egress: Option<EgressTracker>,
) -> Result<(String, String), String> {
    let order = if preferred_provider.eq_ignore_ascii_case("buzzheavier") {
        ["buzzheavier", "gofile"]
    } else {
        ["gofile", "buzzheavier"]
    };

    let mut last_err = String::new();
    for provider in order {
        let res = match provider {
            "gofile" => upload_file_to_gofile(client, file_path, file_name, egress.clone()).await,
            "buzzheavier" => {
                upload_file_to_buzzheavier(client, file_path, file_name, egress.clone()).await
            }
            _ => continue,
        };
        match res {
            Ok(link) => return Ok((provider.to_string(), link)),
            Err(e) => last_err = format!("{}: {}", provider, e),
        }
    }
    Err(last_err)
}
