use std::{env, path::PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackendMode {
    ComfyUi,
    Mock,
}

impl BackendMode {
    pub fn from_env(val: &str) -> Self {
        match val.trim().to_ascii_lowercase().as_str() {
            "mock" | "demo" | "dry_run" => Self::Mock,
            _ => Self::ComfyUi,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::ComfyUi => "comfyui",
            Self::Mock => "mock",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum StackKind {
    MossImage,
    MinimaxImage,
    MinimaxVideo,
}

impl StackKind {
    pub const ALL: [StackKind; 3] = [
        StackKind::MossImage,
        StackKind::MinimaxImage,
        StackKind::MinimaxVideo,
    ];

    pub fn slug(&self) -> &'static str {
        match self {
            Self::MossImage => "moss-image",
            Self::MinimaxImage => "minimax-image",
            Self::MinimaxVideo => "minimax",
        }
    }

    pub fn display_name(&self) -> &'static str {
        match self {
            Self::MossImage => "MOSS Image Ultra",
            Self::MinimaxImage => "MiniMax H3 Image",
            Self::MinimaxVideo => "MiniMax H3 Video+Audio",
        }
    }

    pub fn container_name(&self) -> &'static str {
        match self {
            Self::MossImage => "comfyui-moss-image",
            Self::MinimaxImage => "comfyui-minimax-image",
            Self::MinimaxVideo => "comfyui-minimax",
        }
    }

    pub fn image_name(&self) -> &'static str {
        match self {
            Self::MossImage => "comfyui-moss-image:local",
            Self::MinimaxImage => "comfyui-minimax-image:local",
            Self::MinimaxVideo => "comfyui-minimax:local",
        }
    }

    pub fn default_host_port(&self) -> u16 {
        match self {
            Self::MossImage => 8188,
            Self::MinimaxImage => 8189,
            Self::MinimaxVideo => 8190,
        }
    }

    pub fn estimated_vram_gb(&self) -> f64 {
        match self {
            Self::MossImage => 18.5,
            Self::MinimaxImage => 45.9,
            Self::MinimaxVideo => 52.0,
        }
    }
}

#[derive(Debug, Clone)]
pub struct AppConfig {
    pub host: String,
    pub port: u16,
    pub db_path: PathBuf,
    pub media_dir: PathBuf,
    pub backend_mode: BackendMode,
    pub comfy_moss_url: String,
    pub comfy_minimax_image_url: String,
    pub comfy_minimax_video_url: String,
    pub manage_containers: bool,
    pub docker_sock: PathBuf,
    pub comfy_host_bind: String,
    pub comfy_stack_host_dir: String,
    pub comfy_models_host_dir: String,
    pub comfy_state_host_dir: String,
    pub comfy_cache_host_dir: String,
    pub video_gid: String,
    pub render_gid: String,
    pub container_mem_limit_bytes: i64,
    pub container_memswap_limit_bytes: i64,
    pub shm_size_bytes: i64,
    pub download_max_rate: String,
    pub hf_token: String,
    pub idle_ttl_secs: u64,
    pub startup_timeout_secs: u64,
    pub generation_timeout_secs: u64,
    pub llama_swap_url: Option<String>,
    pub director_llm_model: Option<String>,
}

impl AppConfig {
    pub fn from_env() -> Self {
        let host = env::var("HOST").unwrap_or_else(|_| "127.0.0.1".to_string());
        let port = env::var("PORT")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(3110);

        let db_path = PathBuf::from(
            env::var("DB_PATH").unwrap_or_else(|_| "./data/db/frank-media.sqlite3".to_string()),
        );
        let media_dir =
            PathBuf::from(env::var("MEDIA_DIR").unwrap_or_else(|_| "./data/media".to_string()));

        let backend_mode = env::var("BACKEND_MODE")
            .map(|v| BackendMode::from_env(&v))
            .unwrap_or(BackendMode::ComfyUi);

        let comfy_host_bind =
            env::var("COMFYUI_HOST_BIND").unwrap_or_else(|_| "127.0.0.1".to_string());

        let comfy_moss_url =
            env::var("COMFY_MOSS_URL").unwrap_or_else(|_| format!("http://{comfy_host_bind}:8188"));
        let comfy_minimax_image_url = env::var("COMFY_MINIMAX_IMAGE_URL")
            .unwrap_or_else(|_| format!("http://{comfy_host_bind}:8189"));
        let comfy_minimax_video_url = env::var("COMFY_MINIMAX_VIDEO_URL")
            .unwrap_or_else(|_| format!("http://{comfy_host_bind}:8190"));

        let manage_containers = env::var("DOCKER_MANAGE_CONTAINERS")
            .map(|v| !matches!(v.trim().to_ascii_lowercase().as_str(), "false" | "0" | "no"))
            .unwrap_or(true);

        let docker_sock = PathBuf::from(
            env::var("DOCKER_SOCK").unwrap_or_else(|_| "/var/run/docker.sock".to_string()),
        );

        let comfy_stack_host_dir = env::var("COMFYUI_STACK_HOST_DIR")
            .unwrap_or_else(|_| "/var/opt/docker/ai/comfyui".to_string());
        let comfy_models_host_dir = env::var("COMFYUI_MODELS_HOST_DIR")
            .unwrap_or_else(|_| "/srv/comfyui/models".to_string());
        let comfy_state_host_dir =
            env::var("COMFYUI_STATE_HOST_DIR").unwrap_or_else(|_| "/srv/comfyui/state".to_string());
        let comfy_cache_host_dir =
            env::var("COMFYUI_CACHE_HOST_DIR").unwrap_or_else(|_| "/srv/comfyui/cache".to_string());

        let video_gid = env::var("VIDEO_GID").unwrap_or_else(|_| "485".to_string());
        let render_gid = env::var("RENDER_GID").unwrap_or_else(|_| "488".to_string());

        let container_mem_limit_gb: i64 = env::var("CONTAINER_MEM_LIMIT_GB")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(32);
        let container_memswap_limit_gb: i64 = env::var("CONTAINER_MEMSWAP_LIMIT_GB")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(40);
        let shm_size_gb: i64 = env::var("SHM_SIZE_GB")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(8);

        let download_max_rate = env::var("DOWNLOAD_MAX_RATE").unwrap_or_else(|_| "80M".to_string());
        let hf_token = env::var("HF_TOKEN").unwrap_or_default();

        let idle_ttl_secs = env::var("IDLE_TTL_SECS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(1800); // Keep warm 46-52 GB weights in VRAM for 30m between conversational turns
        let startup_timeout_secs = env::var("STARTUP_TIMEOUT_SECS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(3600); // First boot may download ~45-55 GB at 80 MB/s
        let generation_timeout_secs = env::var("GENERATION_TIMEOUT_SECS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(3600); // First cold NFS model load (~52 GB) + 124-frame video diffusion can exceed 30m

        let llama_swap_url = env::var("LLAMA_SWAP_URL")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let director_llm_model = env::var("DIRECTOR_LLM_MODEL")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        Self {
            host,
            port,
            db_path,
            media_dir,
            backend_mode,
            comfy_moss_url,
            comfy_minimax_image_url,
            comfy_minimax_video_url,
            manage_containers,
            docker_sock,
            comfy_host_bind,
            comfy_stack_host_dir,
            comfy_models_host_dir,
            comfy_state_host_dir,
            comfy_cache_host_dir,
            video_gid,
            render_gid,
            container_mem_limit_bytes: container_mem_limit_gb * 1024 * 1024 * 1024,
            container_memswap_limit_bytes: container_memswap_limit_gb * 1024 * 1024 * 1024,
            shm_size_bytes: shm_size_gb * 1024 * 1024 * 1024,
            download_max_rate,
            hf_token,
            idle_ttl_secs,
            startup_timeout_secs,
            generation_timeout_secs,
            llama_swap_url,
            director_llm_model,
        }
    }

    pub fn base_url_for(&self, stack: StackKind) -> &str {
        match stack {
            StackKind::MossImage => &self.comfy_moss_url,
            StackKind::MinimaxImage => &self.comfy_minimax_image_url,
            StackKind::MinimaxVideo => &self.comfy_minimax_video_url,
        }
    }

    pub fn host_port_for(&self, stack: StackKind) -> u16 {
        let url = self.base_url_for(stack);
        url.rsplit(':')
            .next()
            .and_then(|s| s.trim_end_matches('/').parse().ok())
            .unwrap_or_else(|| stack.default_host_port())
    }
}
