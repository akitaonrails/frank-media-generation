use std::{path::Path, sync::Arc};

use chrono::Utc;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::fs;
use topcoat::{
    Result,
    context::{Cx, context},
    router::{
        content::{Form, Json, multipart::Multipart},
        error::{SeeOther, bad_request, see_other},
        route,
    },
    runtime::procedure,
};
use uuid::Uuid;

use crate::{
    app::AnyhowTopcoatExt,
    db::MediaAsset,
    director::{AspectPreset, RequestedMode, VideoPairMode},
    orchestrator::{GpuStatusSnapshot, MediaOrchestrator, SubmitGenerationRequest},
};

#[derive(Debug, Serialize)]
pub struct HealthResponse {
    pub ok: bool,
    pub backend_mode: String,
    pub gpu: GpuStatusSnapshot,
}

#[route(GET "/api/health")]
pub async fn health(cx: &Cx) -> Result<Json<HealthResponse>> {
    let orch = context::<Arc<MediaOrchestrator>>(cx);
    Ok(Json(HealthResponse {
        ok: true,
        backend_mode: orch.cfg.backend_mode.as_str().to_string(),
        gpu: orch.current_gpu_status(),
    }))
}

#[derive(Debug, Serialize)]
pub struct UploadedAssetDto {
    pub id: String,
    pub kind: String,
    pub url: String,
    pub original_name: String,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Serialize)]
pub struct UploadResponse {
    pub assets: Vec<UploadedAssetDto>,
}

#[route(POST "/api/upload")]
pub async fn upload_references(cx: &Cx, mut multipart: Multipart) -> Result<Json<UploadResponse>> {
    let orch = context::<Arc<MediaOrchestrator>>(cx).clone();
    let uploads_dir = orch.cfg.media_dir.join("uploads");
    fs::create_dir_all(&uploads_dir).await?;

    let mut uploaded = Vec::new();

    while let Some(field) = multipart.next_field().await? {
        let orig_name = field.file_name().unwrap_or("reference.png").to_string();
        let content_type = field
            .content_type()
            .unwrap_or("application/octet-stream")
            .to_string();

        let bytes = field.bytes().await?;
        if bytes.is_empty() {
            continue;
        }
        if bytes.len() > 40 * 1024 * 1024 {
            return Err(bad_request("Each uploaded file must be under 40 MiB").into());
        }

        let is_audio = is_audio_upload(&orig_name, &content_type);
        let (asset_kind, width, height) = if is_audio {
            ("upload_audio", 0, 0)
        } else {
            // Decode image header to verify valid image and record real pixel dimensions
            let decoded = image::load_from_memory(&bytes)
                .map_err(|_| bad_request(format!("Unsupported or corrupted image: {orig_name}")))?;
            ("upload", decoded.width(), decoded.height())
        };

        let mut hasher = Sha256::new();
        hasher.update(&bytes);
        let sha256 = format!("{:x}", hasher.finalize());

        // Deduplicate identical uploads by content hash
        if let Some(existing) = orch.db.find_asset_by_sha256(&sha256, asset_kind).tc()? {
            let abs = orch.cfg.media_dir.join(&existing.rel_path);
            if abs.exists() {
                uploaded.push(UploadedAssetDto {
                    id: existing.id.clone(),
                    kind: existing.kind.clone(),
                    url: existing.public_url(),
                    original_name: existing.original_name.clone(),
                    width: existing.width,
                    height: existing.height,
                });
                continue;
            }
        }

        let (ext, mime) = detect_ext_and_mime(&orig_name, &content_type, is_audio);
        let asset_id = Uuid::new_v4().to_string();
        let filename = format!("{asset_id}.{ext}");
        let rel_path = format!("uploads/{filename}");
        let full_path = orch.cfg.media_dir.join(&rel_path);

        fs::write(&full_path, &bytes).await?;

        let asset = MediaAsset {
            id: asset_id.clone(),
            kind: asset_kind.to_string(),
            rel_path,
            mime_type: mime.to_string(),
            original_name: sanitize_filename(&orig_name),
            width,
            height,
            duration_secs: None,
            byte_size: bytes.len() as u64,
            sha256,
            starred: false,
            created_at: Utc::now().to_rfc3339(),
        };
        orch.db.insert_asset(&asset).tc()?;

        uploaded.push(UploadedAssetDto {
            id: asset.id.clone(),
            kind: asset.kind.clone(),
            url: asset.public_url(),
            original_name: asset.original_name.clone(),
            width,
            height,
        });

        if uploaded.len() >= 16 {
            break;
        }
    }

    Ok(Json(UploadResponse { assets: uploaded }))
}

#[derive(Debug, Deserialize)]
pub struct GenerateForm {
    pub thread_id: String,
    #[serde(default)]
    pub prompt: String,
    #[serde(default)]
    pub mode: String,
    #[serde(default)]
    pub aspect: String,
    #[serde(default)]
    pub duration: String,
    #[serde(default)]
    pub ref_ids: String,
    #[serde(default)]
    pub highlight_guide_id: String,
    #[serde(default)]
    pub audio_id: String,
    #[serde(default)]
    pub seed: String,
    #[serde(default)]
    pub video_pair: String,
}

#[route(POST "/api/generate")]
pub async fn generate_turn(cx: &Cx, Form(form): Form<GenerateForm>) -> Result<SeeOther> {
    let orch = context::<Arc<MediaOrchestrator>>(cx).clone();

    let thread_id = if form.thread_id.trim().is_empty()
        || orch.db.get_thread(form.thread_id.trim()).tc()?.is_none()
    {
        orch.db.ensure_default_thread().tc()?.id
    } else {
        form.thread_id.trim().to_string()
    };

    let mode = RequestedMode::parse(&form.mode);
    let aspect = AspectPreset::parse(&form.aspect);

    let ref_ids: Vec<String> = form
        .ref_ids
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .take(16)
        .map(str::to_string)
        .collect();

    let audio_guide_asset_id = {
        let trimmed = form.audio_id.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    };

    if form.prompt.trim().is_empty()
        && !(mode == RequestedMode::Video && !ref_ids.is_empty())
        && audio_guide_asset_id.is_none()
    {
        return Ok(see_other(format!("/?thread={thread_id}")));
    }

    let duration_secs = form.duration.trim().parse::<f64>().ok();
    let explicit_seed = form.seed.trim().parse::<u64>().ok();
    let video_pair_mode = VideoPairMode::parse(&form.video_pair);
    let highlight_guide_asset_id = {
        let trimmed = form.highlight_guide_id.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    };

    let _ = orch
        .enqueue_generation(SubmitGenerationRequest {
            thread_id: thread_id.clone(),
            prompt: form.prompt,
            mode,
            aspect,
            duration_secs,
            reference_asset_ids: ref_ids,
            highlight_guide_asset_id,
            audio_guide_asset_id,
            explicit_seed,
            video_pair_mode,
        })
        .await
        .tc()?;

    Ok(see_other(format!("/?thread={thread_id}#chat-bottom")))
}

#[derive(Debug, Deserialize)]
pub struct NewThreadForm {
    #[serde(default)]
    pub title: String,
}

#[route(POST "/api/threads")]
pub async fn create_thread(cx: &Cx, Form(form): Form<NewThreadForm>) -> Result<SeeOther> {
    let orch = context::<Arc<MediaOrchestrator>>(cx);
    let created = orch.db.create_thread(&form.title).tc()?;
    Ok(see_other(format!("/?thread={}", created.id)))
}

#[derive(Debug, Deserialize)]
pub struct DeleteThreadForm {
    pub thread_id: String,
}

#[route(POST "/api/threads/delete")]
pub async fn delete_thread(cx: &Cx, Form(form): Form<DeleteThreadForm>) -> Result<SeeOther> {
    let orch = context::<Arc<MediaOrchestrator>>(cx);
    orch.db.delete_thread(form.thread_id.trim()).tc()?;
    let fallback = orch.db.ensure_default_thread().tc()?;
    Ok(see_other(format!("/?thread={}", fallback.id)))
}

#[derive(Debug, Deserialize)]
pub struct FreeGpuForm {
    #[serde(default)]
    pub thread_id: String,
}

#[route(POST "/api/free-gpu")]
pub async fn free_gpu_route(cx: &Cx, Form(form): Form<FreeGpuForm>) -> Result<SeeOther> {
    let orch = context::<Arc<MediaOrchestrator>>(cx).clone();
    let _ = orch.free_gpu_now().await.tc()?;
    let target = if form.thread_id.trim().is_empty() {
        "/".to_string()
    } else {
        format!("/?thread={}", form.thread_id.trim())
    };
    Ok(see_other(target))
}

#[procedure("/api/rpc/free-gpu")]
pub async fn free_gpu_rpc(cx: &Cx) -> Result<String> {
    let orch = context::<Arc<MediaOrchestrator>>(cx).clone();
    orch.free_gpu_now().await.tc()
}

#[derive(Debug, Deserialize)]
pub struct CancelJobPayload {
    pub job_id: String,
}

#[derive(Debug, Serialize)]
pub struct CancelJobResponse {
    pub ok: bool,
    pub canceled: bool,
}

#[route(POST "/api/jobs/cancel")]
pub async fn cancel_job_route(
    cx: &Cx,
    Json(payload): Json<CancelJobPayload>,
) -> Result<Json<CancelJobResponse>> {
    let orch = context::<Arc<MediaOrchestrator>>(cx).clone();
    let job_id = payload.job_id.trim();
    if job_id.is_empty() {
        return Err(bad_request("Missing job_id").into());
    }
    let canceled = orch.cancel_job(job_id).await.tc()?;
    Ok(Json(CancelJobResponse { ok: true, canceled }))
}

#[derive(Debug, Deserialize)]
pub struct PolishPromptPayload {
    pub prompt: String,
    #[serde(default)]
    pub mode: String,
    #[serde(default)]
    pub ref_count: usize,
}

#[derive(Debug, Serialize)]
pub struct PolishPromptResponse {
    pub ok: bool,
    pub polished: String,
}

#[route(POST "/api/polish-prompt")]
pub async fn polish_prompt_route(
    cx: &Cx,
    Json(payload): Json<PolishPromptPayload>,
) -> Result<Json<PolishPromptResponse>> {
    let orch = context::<Arc<MediaOrchestrator>>(cx).clone();
    if payload.prompt.trim().is_empty() {
        return Err(bad_request("Write a few words first to polish").into());
    }
    let mode = RequestedMode::parse(&payload.mode);
    let polished = orch
        .polish_prompt(&payload.prompt, mode, payload.ref_count.min(16))
        .await;
    Ok(Json(PolishPromptResponse { ok: true, polished }))
}

#[derive(Debug, Deserialize)]
pub struct ToggleStarPayload {
    pub asset_id: String,
}

#[derive(Debug, Serialize)]
pub struct ToggleStarResponse {
    pub ok: bool,
    pub starred: bool,
}

#[route(POST "/api/assets/star")]
pub async fn toggle_star_route(
    cx: &Cx,
    Json(payload): Json<ToggleStarPayload>,
) -> Result<Json<ToggleStarResponse>> {
    let orch = context::<Arc<MediaOrchestrator>>(cx).clone();
    let id = payload.asset_id.trim();
    if id.is_empty() {
        return Err(bad_request("Missing asset_id").into());
    }
    let Some(starred) = orch.db.toggle_asset_star(id).tc()? else {
        return Err(bad_request("Asset not found").into());
    };
    Ok(Json(ToggleStarResponse { ok: true, starred }))
}

fn is_audio_upload(filename: &str, content_type: &str) -> bool {
    let ct_lower = content_type.to_ascii_lowercase();
    if ct_lower.starts_with("audio/") {
        return true;
    }
    let ext_lower = Path::new(filename)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(ext_lower.as_str(), "mp3" | "wav" | "ogg" | "m4a" | "flac")
}

fn detect_ext_and_mime<'a>(
    filename: &str,
    content_type: &str,
    is_audio: bool,
) -> (&'a str, &'a str) {
    let ext_lower = Path::new(filename)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let ct_lower = content_type.to_ascii_lowercase();
    if is_audio {
        if ext_lower == "wav" || ct_lower.contains("wav") {
            ("wav", "audio/wav")
        } else if ext_lower == "ogg" || ct_lower.contains("ogg") {
            ("ogg", "audio/ogg")
        } else if ext_lower == "m4a" || ct_lower.contains("mp4") || ct_lower.contains("m4a") {
            ("m4a", "audio/mp4")
        } else if ext_lower == "flac" || ct_lower.contains("flac") {
            ("flac", "audio/flac")
        } else {
            ("mp3", "audio/mpeg")
        }
    } else if ext_lower == "webp" || ct_lower.contains("webp") {
        ("webp", "image/webp")
    } else if ext_lower == "jpg" || ext_lower == "jpeg" || ct_lower.contains("jpeg") {
        ("jpg", "image/jpeg")
    } else {
        ("png", "image/png")
    }
}

fn sanitize_filename(name: &str) -> String {
    let base = Path::new(name)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("reference.png");
    base.chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ' '))
        .take(64)
        .collect()
}
