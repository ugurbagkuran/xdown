use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

pub fn ensure_cache_dir(downloads_dir: &str, name: &str) -> std::path::PathBuf {
    let dir = Path::new(downloads_dir).join(name);
    let _ = std::fs::create_dir_all(&dir);
    dir
}

pub fn is_fmp4_segment_dir(temp_dir: &Path, prefix: &str, count: usize) -> bool {
    for i in 0..count.min(3) {
        let p = temp_dir.join(format!("{}_{}.ts", prefix, i));
        if let Ok(mut f) = std::fs::File::open(&p) {
            use std::io::Read;
            let mut hdr = [0u8; 8];
            if f.read_exact(&mut hdr).is_ok() {
                if matches!(
                    &hdr[4..8],
                    b"ftyp" | b"styp" | b"moof" | b"moov" | b"sidx" | b"mdat"
                ) {
                    return true;
                }
                return false;
            }
        }
    }
    false
}

async fn concat_to_file(
    temp_dir: &Path,
    prefix: &str,
    count: usize,
    out_path: &Path,
    cancelled: &Arc<AtomicBool>,
) -> Result<(), String> {
    let mut out = tokio::fs::File::create(out_path)
        .await
        .map_err(|e| format!("Geçici birleştirme dosyası hatası: {}", e))?;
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
            .map_err(|e| format!("Segment okuma hatası ({}): {}", seg_path.display(), e))?;
        out.write_all(&data)
            .await
            .map_err(|e| format!("Segment yazma hatası: {}", e))?;
    }
    out.flush()
        .await
        .map_err(|e| format!("Flush hatası: {}", e))?;
    Ok(())
}

async fn pipe_segments_to_stdin(
    mut stdin: tokio::process::ChildStdin,
    temp_dir: &Path,
    prefix: &str,
    count: usize,
    cancelled: &Arc<AtomicBool>,
) -> Result<(), String> {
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
            .map_err(|e| format!("Segment okuma hatası ({}): {}", seg_path.display(), e))?;
        if stdin.write_all(&data).await.is_err() {
            break;
        }
    }
    let _ = stdin.flush().await;
    drop(stdin);
    Ok(())
}

async fn drain_stderr(stderr: Option<tokio::process::ChildStderr>) -> Vec<u8> {
    let mut buf = Vec::new();
    if let Some(mut s) = stderr {
        let mut chunk = [0u8; 4096];
        while let Ok(n) = s.read(&mut chunk).await {
            if n == 0 {
                break;
            }
            if buf.len() < 32 * 1024 {
                let take = n.min(32 * 1024 - buf.len());
                buf.extend_from_slice(&chunk[..take]);
            }
        }
    }
    buf
}

pub async fn convert_segments_to_mp4(
    temp_dir: &Path,
    prefix: &str,
    count: usize,
    output_mp4: &Path,
    cancelled: &Arc<AtomicBool>,
) -> Result<(), String> {
    if is_fmp4_segment_dir(temp_dir, prefix, count) {
        let joined_fmp4 = temp_dir.join("joined_video.fmp4");
        concat_to_file(temp_dir, prefix, count, &joined_fmp4, cancelled).await?;
        if cancelled.load(Ordering::Relaxed) {
            let _ = tokio::fs::remove_file(&joined_fmp4).await;
            return Err("İptal edildi".to_string());
        }
        let output = Command::new("ffmpeg")
            .args(["-hide_banner", "-loglevel", "error", "-y", "-i"])
            .arg(&joined_fmp4)
            .args(["-c", "copy", "-movflags", "+faststart"])
            .arg(output_mp4)
            .output()
            .await
            .map_err(|e| format!("FFmpeg çalıştırılamadı: {}", e))?;
        let _ = tokio::fs::remove_file(&joined_fmp4).await;
        if output.status.success() {
            return Ok(());
        }
        let msg = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if msg.is_empty() {
            format!("FFmpeg fMP4 çıkış kodu: {:?}", output.status.code())
        } else {
            msg
        });
    }

    let mut child = Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-fflags",
            "+genpts",
            "-f",
            "mpegts",
            "-i",
            "pipe:0",
            "-c",
            "copy",
            "-movflags",
            "+faststart",
        ])
        .arg(output_mp4)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("FFmpeg çalıştırılamadı: {}", e))?;

    let stdin = child.stdin.take().ok_or("FFmpeg stdin açılamadı")?;
    let stderr = child.stderr.take();

    let (pipe_res, err_buf) = tokio::join!(
        pipe_segments_to_stdin(stdin, temp_dir, prefix, count, cancelled),
        drain_stderr(stderr)
    );

    if cancelled.load(Ordering::Relaxed) {
        let _ = child.kill().await;
    }

    let status = child
        .wait()
        .await
        .map_err(|e| format!("FFmpeg bekleme hatası: {}", e))?;

    if let Err(e) = pipe_res {
        return Err(e);
    }

    if status.success() {
        Ok(())
    } else {
        let msg = String::from_utf8_lossy(&err_buf).trim().to_string();
        Err(if msg.is_empty() {
            format!("FFmpeg çıkış kodu: {:?}", status.code())
        } else {
            msg
        })
    }
}

pub async fn mux_video_segments_and_audio_to_mp4(
    temp_dir: &Path,
    video_prefix: &str,
    video_count: usize,
    audio_ts_path: &Path,
    output_mp4: &Path,
    cancelled: &Arc<AtomicBool>,
) -> Result<(), String> {
    if is_fmp4_segment_dir(temp_dir, video_prefix, video_count) {
        let joined_fmp4 = temp_dir.join("joined_video.fmp4");
        concat_to_file(temp_dir, video_prefix, video_count, &joined_fmp4, cancelled).await?;
        if cancelled.load(Ordering::Relaxed) {
            let _ = tokio::fs::remove_file(&joined_fmp4).await;
            return Err("İptal edildi".to_string());
        }
        let output = Command::new("ffmpeg")
            .args(["-hide_banner", "-loglevel", "error", "-y", "-i"])
            .arg(&joined_fmp4)
            .arg("-i")
            .arg(audio_ts_path)
            .args(["-map", "0:v:0", "-map", "1:a:0", "-c", "copy", "-movflags", "+faststart"])
            .arg(output_mp4)
            .output()
            .await
            .map_err(|e| format!("FFmpeg çalıştırılamadı: {}", e))?;
        let _ = tokio::fs::remove_file(&joined_fmp4).await;
        if output.status.success() {
            return Ok(());
        }
        let msg = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if msg.is_empty() {
            format!("FFmpeg fMP4 mux çıkış kodu: {:?}", output.status.code())
        } else {
            msg
        });
    }

    let mut child = Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-fflags",
            "+genpts",
            "-f",
            "mpegts",
            "-i",
            "pipe:0",
            "-i",
        ])
        .arg(audio_ts_path)
        .args(["-map", "0:v:0", "-map", "1:a:0", "-c", "copy", "-movflags", "+faststart"])
        .arg(output_mp4)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("FFmpeg çalıştırılamadı: {}", e))?;

    let stdin = child.stdin.take().ok_or("FFmpeg stdin açılamadı")?;
    let stderr = child.stderr.take();

    let (pipe_res, err_buf) = tokio::join!(
        pipe_segments_to_stdin(stdin, temp_dir, video_prefix, video_count, cancelled),
        drain_stderr(stderr)
    );

    if cancelled.load(Ordering::Relaxed) {
        let _ = child.kill().await;
    }

    let status = child
        .wait()
        .await
        .map_err(|e| format!("FFmpeg bekleme hatası: {}", e))?;

    if let Err(e) = pipe_res {
        return Err(e);
    }

    if status.success() {
        Ok(())
    } else {
        let msg = String::from_utf8_lossy(&err_buf).trim().to_string();
        Err(if msg.is_empty() {
            format!("FFmpeg çıkış kodu: {:?}", status.code())
        } else {
            msg
        })
    }
}

pub async fn generate_video_thumbnail(input_path: &Path, output_jpg: &Path) -> Result<(), String> {
    let output = Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-y", "-ss", "00:00:03", "-i"])
        .arg(input_path)
        .args(["-frames:v", "1", "-q:v", "4", "-vf", "scale=640:-2"])
        .arg(output_jpg)
        .output()
        .await
        .map_err(|e| format!("FFmpeg çalıştırılamadı: {}", e))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).trim().to_string())
    }
}

pub async fn convert_ts_to_playable_mp4(input_ts: &Path, output_mp4: &Path) -> Result<(), String> {
    let output = Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-y", "-fflags", "+genpts", "-i"])
        .arg(input_ts)
        .args(["-c", "copy", "-movflags", "+faststart"])
        .arg(output_mp4)
        .output()
        .await
        .map_err(|e| format!("FFmpeg çalıştırılamadı: {}", e))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).trim().to_string())
    }
}
