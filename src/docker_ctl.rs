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

/// Strictly scoped Docker Engine Unix-socket client.
/// Accepts ONLY the typed `StackKind` enum so no non-ComfyUI container on the host
/// can ever be inspected, started, stopped, or recreated.
#[derive(Clone)]
pub struct DockerController {
    sock_path: PathBuf,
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

    /// Fetch the most informative recent log line (e.g., `[DL] diffusion_models/...` during first-boot
    /// model download or ComfyUI startup message).
    pub async fn latest_status_log(&self, stack: StackKind) -> Option<String> {
        if !self.socket_exists() {
            return None;
        }
        let path = format!(
            "/containers/{}/logs?stdout=1&stderr=1&tail=20",
            stack.container_name()
        );
        let (status, raw) = self.unix_request("GET", &path, None).await.ok()?;
        if !(200..300).contains(&status) {
            return None;
        }
        let text = decode_docker_log_frames(&raw);
        text.lines()
            .rev()
            .map(str::trim)
            .find(|line| {
                !line.is_empty()
                    && (line.contains("[DL]")
                        || line.contains("[OK]")
                        || line.contains("[WARN]")
                        || line.contains("Checking model")
                        || line.contains("Starting server")
                        || line.contains("To see the GUI")
                        || line.contains('%'))
            })
            .map(|s| s.chars().take(120).collect())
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
