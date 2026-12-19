import { spawn } from "child_process";
import path from "path";
import fs from "fs";
import { appSettings } from "../utils/settings.js";

export function ensurePlayableCacheDir() {
  const cacheDir = path.join(appSettings.downloadsDir, ".playable-cache");
  if (!fs.existsSync(cacheDir)) {
    fs.mkdirSync(cacheDir, { recursive: true });
  }
  return cacheDir;
}

export function ensureThumbnailCacheDir() {
  const cacheDir = path.join(appSettings.downloadsDir, ".thumbnail-cache");
  if (!fs.existsSync(cacheDir)) {
    fs.mkdirSync(cacheDir, { recursive: true });
  }
  return cacheDir;
}

export function convertTsToPlayableMp4(inputTsPath, outputMp4Path) {
  return new Promise((resolve, reject) => {
    const ffmpeg = spawn(
      "ffmpeg",
      [
        "-hide_banner",
        "-loglevel", "error",
        "-y",
        "-fflags", "+genpts",
        "-i", inputTsPath,
        "-c", "copy",
        "-movflags", "+faststart",
        outputMp4Path,
      ],
      { stdio: ["ignore", "ignore", "pipe"] },
    );

    let stderr = "";
    ffmpeg.stderr.on("data", (data) => {
      stderr += data.toString();
    });

    ffmpeg.on("close", (code) => {
      if (code === 0) {
        resolve();
        return;
      }
      reject(new Error(stderr.trim() || `FFmpeg çıkış kodu: ${code}`));
    });

    ffmpeg.on("error", (err) => {
      reject(new Error(`FFmpeg çalıştırılamadı: ${err.message}`));
    });
  });
}

export function generateVideoThumbnail(inputVideoPath, outputImagePath) {
  return new Promise((resolve, reject) => {
    const ffmpeg = spawn(
      "ffmpeg",
      [
        "-hide_banner",
        "-loglevel", "error",
        "-y",
        "-ss", "00:00:03",
        "-i", inputVideoPath,
        "-frames:v", "1",
        "-q:v", "4",
        "-vf", "scale=640:-1",
        outputImagePath,
      ],
      { stdio: ["ignore", "ignore", "pipe"] },
    );

    let stderr = "";
    ffmpeg.stderr.on("data", (data) => {
      stderr += data.toString();
    });

    ffmpeg.on("close", (code) => {
      if (code === 0) {
        resolve();
        return;
      }
      reject(new Error(stderr.trim() || `FFmpeg çıkış kodu: ${code}`));
    });

    ffmpeg.on("error", (err) => {
      reject(new Error(`FFmpeg çalıştırılamadı: ${err.message}`));
    });
  });
}

export function convertToMp4(inputTs, outputMp4, state) {
  return new Promise((resolve, reject) => {
    const ffmpeg = spawn(
      "ffmpeg",
      ["-y", "-i", inputTs, "-c", "copy", "-movflags", "+faststart", outputMp4],
      { stdio: ["ignore", "pipe", "pipe"] },
    );

    ffmpeg.stderr.on("data", (data) => {
      const line = data.toString().trim();
      if (line.includes("time=") || line.includes("bitrate=")) {
        state.logs.push(`FFmpeg: ${line.split("\n").pop()}`);
      }
    });
    ffmpeg.on("close", (code) => {
      if (code === 0) resolve();
      else reject(new Error(`FFmpeg çıkış kodu: ${code}`));
    });
    ffmpeg.on("error", (err) =>
      reject(
        new Error(`FFmpeg bulunamadı: ${err.message}. Önce FFmpeg kurun.`),
      ),
    );
  });
}

export function muxVideoAndAudioToMp4(videoTsPath, audioTsPath, outputMp4Path, state) {
  return new Promise((resolve, reject) => {
    const ffmpeg = spawn(
      "ffmpeg",
      [
        "-hide_banner",
        "-loglevel", "error",
        "-y",
        "-fflags", "+genpts",
        "-i", videoTsPath,
        "-i", audioTsPath,
        "-map", "0:v:0",
        "-map", "1:a:0",
        "-c", "copy",
        "-movflags", "+faststart",
        outputMp4Path,
      ],
      { stdio: ["ignore", "pipe", "pipe"] },
    );

    let stderr = "";
    ffmpeg.stderr.on("data", (data) => {
      const text = data.toString();
      stderr += text;
      const line = text.trim();
      if (state && (line.includes("time=") || line.includes("bitrate="))) {
        state.logs.push(`FFmpeg: ${line.split("\n").pop()}`);
      }
    });
    ffmpeg.on("close", (code) => {
      if (code === 0) resolve();
      else reject(new Error(stderr.trim() || `FFmpeg çıkış kodu: ${code}`));
    });
    ffmpeg.on("error", (err) =>
      reject(
        new Error(`FFmpeg bulunamadı: ${err.message}. Önce FFmpeg kurun.`),
      ),
    );
  });
}

async function pipeSegmentFilesToStdin(ffmpeg, tempDir, prefix, count, state) {
  let stdinClosed = false;
  ffmpeg.stdin.on("error", () => {
    stdinClosed = true;
  });

  try {
    for (let i = 0; i < count; i++) {
      if (stdinClosed || (state && state.status === "cancelled")) break;
      const segmentPath = path.join(tempDir, `${prefix}_${i}.ts`);
      if (!fs.existsSync(segmentPath)) continue;
      const buf = await fs.promises.readFile(segmentPath);
      if (stdinClosed || (state && state.status === "cancelled")) break;
      if (!ffmpeg.stdin.write(buf)) {
        await new Promise((resolve) => {
          const onDone = () => {
            ffmpeg.stdin.removeListener("drain", onDone);
            ffmpeg.stdin.removeListener("close", onDone);
            ffmpeg.stdin.removeListener("error", onDone);
            resolve();
          };
          ffmpeg.stdin.once("drain", onDone);
          ffmpeg.stdin.once("close", onDone);
          ffmpeg.stdin.once("error", onDone);
        });
      }
    }
  } finally {
    if (!stdinClosed && !ffmpeg.stdin.destroyed && !ffmpeg.stdin.writableEnded) {
      ffmpeg.stdin.end();
    }
  }
}

export function convertSegmentsToMp4(tempDir, prefix, count, outputMp4Path, state) {
  return new Promise((resolve, reject) => {
    const ffmpeg = spawn(
      "ffmpeg",
      [
        "-hide_banner",
        "-loglevel", "error",
        "-y",
        "-fflags", "+genpts",
        "-f", "mpegts",
        "-i", "pipe:0",
        "-c", "copy",
        "-movflags", "+faststart",
        outputMp4Path,
      ],
      { stdio: ["pipe", "pipe", "pipe"] },
    );

    let stderr = "";
    ffmpeg.stderr.on("data", (data) => {
      const text = data.toString();
      stderr += text;
      const line = text.trim();
      if (state && (line.includes("time=") || line.includes("bitrate="))) {
        state.logs.push(`FFmpeg: ${line.split("\n").pop()}`);
      }
    });

    ffmpeg.on("close", (code) => {
      if (code === 0) resolve();
      else reject(new Error(stderr.trim() || `FFmpeg çıkış kodu: ${code}`));
    });
    ffmpeg.on("error", (err) =>
      reject(
        new Error(`FFmpeg bulunamadı: ${err.message}. Önce FFmpeg kurun.`),
      ),
    );

    pipeSegmentFilesToStdin(ffmpeg, tempDir, prefix, count, state).catch((err) => {
      if (!ffmpeg.killed) ffmpeg.kill("SIGKILL");
      reject(err);
    });
  });
}

export function muxVideoSegmentsAndAudioToMp4(
  tempDir,
  videoPrefix,
  videoCount,
  audioTsPath,
  outputMp4Path,
  state,
) {
  return new Promise((resolve, reject) => {
    const ffmpeg = spawn(
      "ffmpeg",
      [
        "-hide_banner",
        "-loglevel", "error",
        "-y",
        "-fflags", "+genpts",
        "-f", "mpegts",
        "-i", "pipe:0",
        "-i", audioTsPath,
        "-map", "0:v:0",
        "-map", "1:a:0",
        "-c", "copy",
        "-movflags", "+faststart",
        outputMp4Path,
      ],
      { stdio: ["pipe", "pipe", "pipe"] },
    );

    let stderr = "";
    ffmpeg.stderr.on("data", (data) => {
      const text = data.toString();
      stderr += text;
      const line = text.trim();
      if (state && (line.includes("time=") || line.includes("bitrate="))) {
        state.logs.push(`FFmpeg: ${line.split("\n").pop()}`);
      }
    });

    ffmpeg.on("close", (code) => {
      if (code === 0) resolve();
      else reject(new Error(stderr.trim() || `FFmpeg çıkış kodu: ${code}`));
    });
    ffmpeg.on("error", (err) =>
      reject(
        new Error(`FFmpeg bulunamadı: ${err.message}. Önce FFmpeg kurun.`),
      ),
    );

    pipeSegmentFilesToStdin(ffmpeg, tempDir, videoPrefix, videoCount, state).catch((err) => {
      if (!ffmpeg.killed) ffmpeg.kill("SIGKILL");
      reject(err);
    });
  });
}


