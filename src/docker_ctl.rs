use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
};
use tracing::{info, warn};

use crate::config::{AppConfig, StackKind};

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct VramReading {
    pub available: bool,
    pub used_bytes: u64,
    pub total_bytes: u64,
}

impl VramReading {
    pub fn used_gb(&self) -> f64 {
        (self.used_bytes as f64) / (1024.0 * 1024.0 * 1024.0)
    }

    pub fn total_gb(&self) -> f64 {
        (self.total_bytes as f64) / (1024.0 * 1024.0 * 1024.0)
    }

    pub fn percent(&self) -> u32 {
        if self.total_bytes == 0 {
            0
        } else {
            (((self.used_bytes as f64) / (self.total_bytes as f64)) * 100.0)
                .round()
                .clamp(0.0, 100.0) as u32
        }
    }
}

/// Read AMD ROCm / Strix Halo UMA VRAM usage from `/sys/class/drm/card*/device/mem_info_vram_*`.
pub fn read_amd_vram() -> VramReading {
    let drm_dir = Path::new("/sys/class/drm");
    let Ok(entries) = fs::read_dir(drm_dir) else {
        return VramReading::default();
    };

    let mut best = VramReading::default();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if !name_str.starts_with("card") || name_str.contains('-') {
            continue;
        }
        let dev = entry.path().join("device");
        let total_path = dev.join("mem_info_vram_total");
        let used_path = dev.join("mem_info_vram_used");
        let (Ok(total_raw), Ok(used_raw)) = (
            fs::read_to_string(&total_path),
            fs::read_to_string(&used_path),
        ) else {
            continue;
        };
        let (Ok(total), Ok(used)) = (
            total_raw.trim().parse::<u64>(),
            used_raw.trim().parse::<u64>(),
        ) else {
            continue;
        };
        if total > best.total_bytes {
            best = VramReading {
                available: true,
                used_bytes: used,
                total_bytes: total,
            };
        }
    }
    best
}

/// Read AMD GPU compute utilization (`0..=100`) from `/sys/class/drm/card*/device/gpu_busy_percent`.
pub fn read_amd_gpu_busy_percent() -> Option<u32> {
    let entries = fs::read_dir(Path::new("/sys/class/drm")).ok()?;
    let mut best: Option<u32> = None;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if !name_str.starts_with("card") || name_str.contains('-') {
            continue;
        }
        let path = entry.path().join("device").join("gpu_busy_percent");
        if let Ok(raw) = fs::read_to_string(path)
            && let Ok(pct) = raw.trim().parse::<u32>()
        {
            best = Some(best.map_or(pct, |cur| cur.max(pct)));
        }
    }
    best
}

/// Strictly scoped Docker Engine Unix-socket client.
/// Accepts ONLY the typed `StackKind` enum so no non-ComfyUI container on the host
/// can ever be inspected, started, stopped, or recreated.
#[derive(Clone)]
pub struct DockerController {
    sock_path: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartupProgress {
    pub detail: String,
    pub sub_percent: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContainerState {
    Running,
    Stopped,
    Missing,
}

impl DockerController {
    pub fn new(sock_path: PathBuf) -> Self {
        Self { sock_path }
    }

    pub fn socket_exists(&self) -> bool {
        self.sock_path.exists()
    }

    pub async fn inspect_state(&self, stack: StackKind) -> Result<ContainerState> {
        let path = format!("/containers/{}/json", stack.container_name());
        let (status, body) = self.unix_request("GET", &path, None).await?;
        if status == 404 {
            return Ok(ContainerState::Missing);
        }
        if !(200..300).contains(&status) {
            bail!(
                "Docker inspect {} failed with HTTP {}: {}",
                stack.container_name(),
                status,
                String::from_utf8_lossy(&body)
            );
        }
        let val: Value =
            serde_json::from_slice(&body).context("invalid JSON from Docker container inspect")?;
        let running = val["State"]["Running"].as_bool().unwrap_or(false);
        if running {
            Ok(ContainerState::Running)
        } else {
            Ok(ContainerState::Stopped)
        }
    }

    pub async fn detect_running_stack(&self) -> Option<StackKind> {
        if !self.socket_exists() {
            return None;
        }
        for s in StackKind::ALL {
            if matches!(self.inspect_state(s).await, Ok(ContainerState::Running)) {
                return Some(s);
            }
        }
        None
    }

    pub async fn ensure_started(&self, cfg: &AppConfig, stack: StackKind) -> Result<()> {
        match self.inspect_state(stack).await? {
            ContainerState::Running => {
                return Ok(());
            }
            ContainerState::Missing => {
                info!(
                    "Container {} missing (likely pruned by weekly cleanup); recreating from ROCm compose spec",
                    stack.container_name()
                );
                self.create_rocm_container(cfg, stack).await?;
            }
            ContainerState::Stopped => {}
        }

        info!("Starting ROCm container {}", stack.container_name());
        let path = format!("/containers/{}/start", stack.container_name());
        let (status, body) = self.unix_request("POST", &path, None).await?;
        // 204 = started, 304 = already started
        if status != 204 && status != 304 {
            bail!(
                "Failed starting {}: HTTP {} {}",
                stack.container_name(),
                status,
                String::from_utf8_lossy(&body)
            );
        }
        Ok(())
    }

    pub async fn stop_if_running(&self, stack: StackKind) -> Result<()> {
        if !self.socket_exists() {
            return Ok(());
        }
        match self.inspect_state(stack).await? {
            ContainerState::Running => {
                info!(
                    "Stopping ROCm container {} to release unified VRAM",
                    stack.container_name()
                );
                let path = format!("/containers/{}/stop?t=15", stack.container_name());
                let (status, body) = self.unix_request("POST", &path, None).await?;
                if status != 204 && status != 304 && status != 404 {
                    warn!(
                        "Unexpected Docker stop status for {}: HTTP {} {}",
                        stack.container_name(),
                        status,
                        String::from_utf8_lossy(&body)
                    );
                }
            }
            ContainerState::Stopped | ContainerState::Missing => {}
        }
        Ok(())
    }

    /// Fetch structured startup/download progress from the container's recent logs
    /// (splitting `\r` carriage-return updates from `curl` and filtering out ASCII table headers).
    pub async fn latest_startup_progress(&self, stack: StackKind) -> Option<StartupProgress> {
        if !self.socket_exists() {
            return None;
        }
        let path = format!(
            "/containers/{}/logs?stdout=1&stderr=1&tail=40",
            stack.container_name()
        );
        let (status, raw) = self.unix_request("GET", &path, None).await.ok()?;
        if !(200..300).contains(&status) {
            return None;
        }
        let text = decode_docker_log_frames(&raw);
        parse_startup_log(&text)
    }

    /// Recreate a pruned ComfyUI container matching `/var/opt/docker/ai/comfyui/docker-compose.yml`
    /// (`security_opt: [seccomp:unconfined, label:disable]`, NO `:Z` on bind/NFS mounts,
    /// `mem_limit: 32g`, `/dev/kfd` + `/dev/dri`, `gfx1151` env).
    async fn create_rocm_container(&self, cfg: &AppConfig, stack: StackKind) -> Result<()> {
        let slug = stack.slug();
        let host_port = cfg.host_port_for(stack).to_string();

        let binds = vec![
            format!("{}:/comfyui/models", cfg.comfy_models_host_dir),
            format!("{}/data/{slug}/user:/data/user", cfg.comfy_stack_host_dir),
            format!("{}/{slug}/output:/data/output", cfg.comfy_state_host_dir),
            format!("{}/{slug}/input:/data/input", cfg.comfy_state_host_dir),
            format!("{}/{slug}/temp:/data/temp", cfg.comfy_state_host_dir),
            format!("{}:/data/cache", cfg.comfy_cache_host_dir),
        ];

        let env_list = vec![
            "HSA_OVERRIDE_GFX_VERSION=11.5.1".to_string(),
            "PYTORCH_ROCM_ARCH=gfx1151".to_string(),
            "TORCH_ROCM_AOTRITON_ENABLE_EXPERIMENTAL=1".to_string(),
            "MIOPEN_FIND_MODE=FAST".to_string(),
            format!("DOWNLOAD_MAX_RATE={}", cfg.download_max_rate),
            format!("HF_TOKEN={}", cfg.hf_token),
            "SKIP_MODELS=false".to_string(),
        ];

        let mut labels = HashMap::new();
        labels.insert("com.docker.compose.project", "comfyui");
        labels.insert("com.docker.compose.service", slug);
        labels.insert("com.centurylinklabs.watchtower.enable", "false");

        let payload = json!({
            "Image": stack.image_name(),
            "Cmd": [
                "python",
                "main.py",
                "--listen",
                "0.0.0.0",
                "--port",
                "8188",
                "--enable-cors-header",
                "--preview-method",
                "auto",
                "--disable-mmap"
            ],
            "Env": env_list,
            "Labels": labels,
            "ExposedPorts": {
                "8188/tcp": {}
            },
            "HostConfig": {
                "Binds": binds,
                "RestartPolicy": { "Name": "no" },
                "SecurityOpt": ["seccomp:unconfined", "label:disable"],
                "GroupAdd": [cfg.video_gid, cfg.render_gid],
                "ShmSize": cfg.shm_size_bytes,
                "Memory": cfg.container_mem_limit_bytes,
                "MemorySwap": cfg.container_memswap_limit_bytes,
                "Devices": [
                    {
                        "PathOnHost": "/dev/kfd",
                        "PathInContainer": "/dev/kfd",
                        "CgroupPermissions": "rwm"
                    },
                    {
                        "PathOnHost": "/dev/dri",
                        "PathInContainer": "/dev/dri",
                        "CgroupPermissions": "rwm"
                    }
                ],
                "PortBindings": {
                    "8188/tcp": [
                        {
                            "HostIp": cfg.comfy_host_bind,
                            "HostPort": host_port
                        }
                    ]
                },
                "LogConfig": {
                    "Type": "json-file",
                    "Config": {
                        "max-size": "10m",
                        "max-file": "3"
                    }
                }
            }
        });

        let body_bytes = serde_json::to_vec(&payload)?;
        let path = format!("/containers/create?name={}", stack.container_name());
        let (status, resp) = self.unix_request("POST", &path, Some(&body_bytes)).await?;
        if status != 201 {
            bail!(
                "Failed recreating container {}: HTTP {} {}",
                stack.container_name(),
                status,
                String::from_utf8_lossy(&resp)
            );
        }
        Ok(())
    }

    async fn unix_request(
        &self,
        method: &str,
        path: &str,
        json_body: Option<&[u8]>,
    ) -> Result<(u16, Vec<u8>)> {
        let mut stream = UnixStream::connect(&self.sock_path)
            .await
            .with_context(|| {
                format!(
                    "failed connecting to Docker socket at {}",
                    self.sock_path.display()
                )
            })?;

        let mut req = Vec::with_capacity(512 + json_body.map(|b| b.len()).unwrap_or(0));
        req.extend_from_slice(
            format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n")
                .as_bytes(),
        );
        if let Some(body) = json_body {
            req.extend_from_slice(b"Content-Type: application/json\r\n");
            req.extend_from_slice(format!("Content-Length: {}\r\n\r\n", body.len()).as_bytes());
            req.extend_from_slice(body);
        } else {
            req.extend_from_slice(b"Content-Length: 0\r\n\r\n");
        }

        stream.write_all(&req).await?;
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).await?;

        parse_http1_response(&raw)
    }
}

fn parse_http1_response(raw: &[u8]) -> Result<(u16, Vec<u8>)> {
    let Some(header_end) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        bail!("malformed HTTP response from Docker socket");
    };
    let header_str = String::from_utf8_lossy(&raw[..header_end]);
    let mut lines = header_str.lines();
    let status_line = lines.next().context("missing HTTP status line")?;
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .context("invalid HTTP status code")?;

    let is_chunked = lines.any(|l| {
        let lower = l.to_ascii_lowercase();
        lower.starts_with("transfer-encoding:") && lower.contains("chunked")
    });

    let body_slice = &raw[header_end + 4..];
    if is_chunked {
        Ok((status, decode_chunked_body(body_slice)))
    } else {
        Ok((status, body_slice.to_vec()))
    }
}

fn decode_chunked_body(mut input: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(line_end) = input.windows(2).position(|w| w == b"\r\n") {
        let len_str = String::from_utf8_lossy(&input[..line_end]);
        let hex_part = len_str.split(';').next().unwrap_or("").trim();
        let Ok(chunk_len) = usize::from_str_radix(hex_part, 16) else {
            break;
        };
        input = &input[line_end + 2..];
        if chunk_len == 0 || input.len() < chunk_len {
            break;
        }
        out.extend_from_slice(&input[..chunk_len]);
        input = &input[chunk_len..];
        if input.starts_with(b"\r\n") {
            input = &input[2..];
        }
    }
    out
}

fn decode_docker_log_frames(mut raw: &[u8]) -> String {
    // Docker multiplexed stream uses 8-byte header: [stream_type, 0, 0, 0, size_be_u32...]
    if raw.len() >= 8 && (raw[0] == 1 || raw[0] == 2) && raw[1] == 0 && raw[2] == 0 && raw[3] == 0 {
        let mut out = Vec::with_capacity(raw.len());
        while raw.len() >= 8 {
            let size = u32::from_be_bytes([raw[4], raw[5], raw[6], raw[7]]) as usize;
            raw = &raw[8..];
            let take = size.min(raw.len());
            out.extend_from_slice(&raw[..take]);
            raw = &raw[take..];
        }
        String::from_utf8_lossy(&out).into_owned()
    } else {
        String::from_utf8_lossy(raw).into_owned()
    }
}

pub fn parse_startup_log(text: &str) -> Option<StartupProgress> {
    let mut active_dl_file: Option<String> = None;
    let mut latest: Option<StartupProgress> = None;

    for raw_seg in text.split(['\n', '\r']) {
        let seg = raw_seg.trim().trim_start_matches('─').trim();
        if seg.is_empty() || is_curl_header_line(seg) {
            continue;
        }

        if let Some((_, rest)) = seg.split_once("[DL]") {
            let file = model_basename(rest);
            active_dl_file = Some(file.clone());
            latest = Some(StartupProgress {
                detail: format!("Downloading {file}…"),
                sub_percent: Some(0),
            });
            continue;
        }

        if let Some((_, rest)) = seg.split_once("[OK]") {
            let file = model_basename(rest);
            active_dl_file = None;
            latest = Some(StartupProgress {
                detail: format!("Verified model {file}"),
                sub_percent: None,
            });
            continue;
        }

        if let Some((_, rest)) = seg.split_once("[WARN]") {
            let msg = rest.trim();
            active_dl_file = None;
            if !msg.is_empty() {
                latest = Some(StartupProgress {
                    detail: msg.chars().take(120).collect(),
                    sub_percent: None,
                });
            }
            continue;
        }

        if seg.contains("Checking model files") {
            latest = Some(StartupProgress {
                detail: "Checking local model weights…".to_string(),
                sub_percent: Some(0),
            });
            continue;
        }

        if let Some(curl_prog) = parse_curl_progress_row(seg, active_dl_file.as_deref()) {
            latest = Some(curl_prog);
            continue;
        }

        if seg.contains("Starting server") || seg.contains("To see the GUI") {
            active_dl_file = None;
            latest = Some(StartupProgress {
                detail: "ComfyUI ROCm server ready".to_string(),
                sub_percent: Some(100),
            });
        } else if seg.contains("Import times for custom nodes")
            || seg.contains("Prestartup times")
            || seg.contains("Loading custom nodes")
        {
            active_dl_file = None;
            latest = Some(StartupProgress {
                detail: "Loading ComfyUI ROCm custom nodes…".to_string(),
                sub_percent: Some(90),
            });
        } else if seg.contains("Total VRAM")
            || seg.contains("pytorch version")
            || seg.contains("Set vram state")
        {
            active_dl_file = None;
            latest = Some(StartupProgress {
                detail: "Initializing ROCm PyTorch runtime on GPU…".to_string(),
                sub_percent: Some(82),
            });
        }
    }

    latest
}

fn is_curl_header_line(seg: &str) -> bool {
    (seg.contains("% Total") && seg.contains("% Received"))
        || seg.contains("% Xferd")
        || (seg.starts_with("Dload") && seg.contains("Upload") && seg.contains("Speed"))
}

fn model_basename(raw_path: &str) -> String {
    let trimmed = raw_path.trim();
    trimmed
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(trimmed)
        .to_string()
}

/// Parses a complete 12-column `curl` stderr progress row:
/// `42 19.5G   42 8436M    0     0  40.8M      0  0:08:09  0:03:26  0:04:43 42.4M`
fn parse_curl_progress_row(seg: &str, active_file: Option<&str>) -> Option<StartupProgress> {
    let cols: Vec<&str> = seg.split_whitespace().collect();
    if cols.len() != 12 {
        return None;
    }
    let pct = cols[0].parse::<u32>().ok()?;
    let dl_pct = cols[2].parse::<u32>().ok()?;
    if pct > 100 || dl_pct > 100 {
        return None;
    }
    if !(cols[8].contains(':') || cols[8].contains("--"))
        || !(cols[10].contains(':') || cols[10].contains("--"))
    {
        return None;
    }

    let label = active_file.unwrap_or("model weights");
    let total_raw = cols[1];

    // Ignore initial 0-byte handshake or small HTTP 302 redirect responses (e.g. 1142-byte HF redirect)
    if total_raw == "0" || total_raw.parse::<u64>().is_ok_and(|bytes| bytes < 65_536) {
        return Some(StartupProgress {
            detail: format!("Connecting to download {label}…"),
            sub_percent: Some(0),
        });
    }

    let total_human = humanize_curl_size(total_raw);
    if pct >= 100 {
        return Some(StartupProgress {
            detail: format!("Verifying downloaded {label} ({total_human})…"),
            sub_percent: Some(100),
        });
    }

    let recv_human = humanize_curl_size(cols[3]);
    let speed_raw = if cols[11] != "0" { cols[11] } else { cols[6] };
    let speed_human = format!("{}/s", humanize_curl_size(speed_raw));
    let eta_raw = cols[10];

    let detail = if eta_raw != "--:--:--" {
        format!(
            "Downloading {label} — {pct}% ({recv_human} / {total_human} @ {speed_human}, ETA {eta_raw})"
        )
    } else {
        format!("Downloading {label} — {pct}% ({recv_human} / {total_human} @ {speed_human})")
    };

    Some(StartupProgress {
        detail,
        sub_percent: Some(pct),
    })
}

fn humanize_curl_size(token: &str) -> String {
    let t = token.trim();
    if t.len() < 2 {
        return format!("{t} B");
    }
    let (num_part, suffix) = t.split_at(t.len() - 1);
    let Ok(val) = num_part.parse::<f64>() else {
        return t.to_string();
    };
    match suffix {
        "k" | "K" => {
            if val >= 1024.0 {
                format!("{:.1} MB", val / 1024.0)
            } else {
                format!("{val:.0} KB")
            }
        }
        "M" => {
            if val >= 1024.0 {
                format!("{:.1} GB", val / 1024.0)
            } else {
                format!("{val:.1} MB")
            }
        }
        "G" => format!("{val:.1} GB"),
        "T" => format!("{val:.2} TB"),
        _ => {
            if let Ok(bytes) = t.parse::<u64>() {
                if bytes >= 1024 * 1024 {
                    format!("{:.1} MB", (bytes as f64) / (1024.0 * 1024.0))
                } else if bytes >= 1024 {
                    format!("{:.0} KB", (bytes as f64) / 1024.0)
                } else {
                    format!("{bytes} B")
                }
            } else {
                t.to_string()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_log_filters_curl_header_and_parses_cr_progress_and_truncated_tail() {
        // Real Docker socket capture from comfyui-minimax including UTF-8 box-drawing,
        // curl's `% Total` header, 1194-byte HF 302 redirect, `\r` ticks, and a half-flushed trailing chunk.
        let sample = concat!(
            "──── Checking model files\n",
            " [OK]  text_encoders/qwen3vl_32b_minimax_h3_int8_convrot.safetensors\n",
            " [DL]  diffusion_models/minimax_h3_fl2va_pruned_int8_convrot.safetensors\n",
            "  % Total    % Received % Xferd  Average Speed   Time    Time     Time  Current\n",
            "                                 Dload  Upload   Total   Spent    Left  Speed\n",
            "\r  0     0    0     0    0     0      0      0 --:--:-- --:--:-- --:--:--     0",
            "\r100  1194  100  1194    0     0   7916      0 --:--:-- --:--:-- --:--:--  7960\n",
            "\r 41 19.5G   41 8392M    0     0  40.8M      0  0:08:09  0:03:25  0:04:44 42.4M",
            "\r 42 19.5G   42 8436M    0     0  40.8M      0  0:08:09  0:03:26  0:04:43 42.4M",
            "\r 42 19.5G   42 8477M    0     "
        );

        let parsed = parse_startup_log(sample).expect("parsed startup progress");
        assert_eq!(parsed.sub_percent, Some(42));
        assert!(
            !parsed.detail.contains("% Total"),
            "must never leak curl header: {}",
            parsed.detail
        );
        assert_eq!(
            parsed.detail,
            "Downloading minimax_h3_fl2va_pruned_int8_convrot.safetensors — 42% (8.2 GB / 19.5 GB @ 42.4 MB/s, ETA 0:04:43)"
        );
    }

    #[test]
    fn startup_log_right_after_curl_header_before_first_payload_tick_shows_clean_message() {
        let sample = concat!(
            " [DL]  vae/minimax_h3_video_vae_fp16.safetensors\n",
            "  % Total    % Received % Xferd  Average Speed   Time    Time     Time  Current\n",
            "                                 Dload  Upload   Total   Spent    Left  Speed\n"
        );

        let parsed = parse_startup_log(sample).expect("parsed startup progress");
        assert_eq!(
            parsed.detail,
            "Downloading minimax_h3_video_vae_fp16.safetensors…"
        );
        assert_eq!(parsed.sub_percent, Some(0));
    }

    #[test]
    fn startup_log_handles_redirect_and_comfy_python_boot() {
        let redirect_only = concat!(
            " [DL]  vae/minimax_h3_audio_vae_fp32.safetensors\n",
            "  % Total    % Received % Xferd  Average Speed   Time    Time     Time  Current\n",
            "                                 Dload  Upload   Total   Spent    Left  Speed\n",
            "\r100  1144  100  1144    0     0   7694      0 --:--:-- --:--:-- --:--:--  7729\n"
        );
        let p1 = parse_startup_log(redirect_only).expect("redirect state");
        assert_eq!(
            p1.detail,
            "Connecting to download minimax_h3_audio_vae_fp32.safetensors…"
        );

        let booting = concat!(
            " [OK]  vae/minimax_h3_video_vae_fp16.safetensors\n",
            "Total VRAM 65536 MB, total RAM 62415 MB\n",
            "Import times for custom nodes:\n"
        );
        let p2 = parse_startup_log(booting).expect("booting state");
        assert_eq!(p2.detail, "Loading ComfyUI ROCm custom nodes…");
        assert_eq!(p2.sub_percent, Some(90));
    }
}
