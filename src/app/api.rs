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
    orchestrator::{
        FollowupAction, GpuStatusSnapshot, MediaOrchestrator, SubmitGenerationRequest,
        probe_audio_duration_secs, probe_video_file,
    },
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UploadedAssetDto {
    pub id: String,
    pub kind: String,
    pub url: String,
    pub original_name: String,
    pub width: u32,
    pub height: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_secs: Option<f64>,
}

impl From<&MediaAsset> for UploadedAssetDto {
    fn from(asset: &MediaAsset) -> Self {
        Self {
            id: asset.id.clone(),
            kind: asset.kind.clone(),
            url: asset.public_url(),
            original_name: asset.original_name.clone(),
            width: asset.width,
            height: asset.height,
            duration_secs: asset.duration_secs,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct UploadResponse {
    pub assets: Vec<UploadedAssetDto>,
}

pub(crate) async fn save_uploaded_media_bytes(
    orch: &MediaOrchestrator,
    orig_name: &str,
    content_type: &str,
    bytes: &[u8],
) -> std::result::Result<MediaAsset, String> {
    if bytes.is_empty() {
        return Err("Uploaded file is empty".to_string());
    }
    let is_video = is_video_upload(orig_name, content_type);
    let is_audio = !is_video && is_audio_upload(orig_name, content_type);
    let max_bytes = if is_video {
        100 * 1024 * 1024
    } else {
        40 * 1024 * 1024
    };
    if bytes.len() > max_bytes {
        return Err(format!(
            "Uploaded file '{}' exceeds {} MiB limit",
            orig_name,
            max_bytes / (1024 * 1024)
        ));
    }

    let asset_kind = if is_video {
        "upload_video"
    } else if is_audio {
        "upload_audio"
    } else {
        "upload"
    };

    let (mut width, mut height) = if is_video || is_audio {
        (0, 0)
    } else {
        let decoded = image::load_from_memory(bytes)
            .map_err(|_| format!("Unsupported or corrupted image: {orig_name}"))?;
        if exif_orientation_swaps_axes(bytes) {
            (decoded.height(), decoded.width())
        } else {
            (decoded.width(), decoded.height())
        }
    };

    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let sha256 = format!("{:x}", hasher.finalize());

    if let Some(existing) = orch
        .db
        .find_asset_by_sha256(&sha256, asset_kind)
        .map_err(|e| e.to_string())?
    {
        let abs = orch.cfg.media_dir.join(&existing.rel_path);
        if abs.exists() {
            return Ok(existing);
        }
    }

    let uploads_dir = orch.cfg.media_dir.join("uploads");
    fs::create_dir_all(&uploads_dir)
        .await
        .map_err(|e| e.to_string())?;

    let (ext, mime) = detect_ext_and_mime(orig_name, content_type, is_audio, is_video);
    let asset_id = Uuid::new_v4().to_string();
    let filename = format!("{asset_id}.{ext}");
    let rel_path = format!("uploads/{filename}");
    let full_path = orch.cfg.media_dir.join(&rel_path);

    fs::write(&full_path, bytes)
        .await
        .map_err(|e| e.to_string())?;

    let duration_secs = if is_video {
        let meta = probe_video_file(&full_path);
        if meta.width > 0 && meta.height > 0 {
            width = meta.width;
            height = meta.height;
        }
        meta.duration_secs
    } else if is_audio {
        probe_audio_duration_secs(&full_path)
    } else {
        None
    };

    let asset = MediaAsset {
        id: asset_id,
        kind: asset_kind.to_string(),
        rel_path,
        mime_type: mime.to_string(),
        original_name: sanitize_filename(orig_name),
        width,
        height,
        duration_secs,
        byte_size: bytes.len() as u64,
        sha256,
        starred: false,
        created_at: Utc::now().to_rfc3339(),
    };
    orch.db.insert_asset(&asset).map_err(|e| e.to_string())?;
    Ok(asset)
}

#[route(POST "/api/upload")]
pub async fn upload_references(cx: &Cx, mut multipart: Multipart) -> Result<Json<UploadResponse>> {
    let orch = context::<Arc<MediaOrchestrator>>(cx).clone();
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

        let asset = save_uploaded_media_bytes(&orch, &orig_name, &content_type, &bytes)
            .await
            .map_err(bad_request)?;
        uploaded.push(UploadedAssetDto::from(&asset));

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
    pub video_ids: String,
    #[serde(default)]
    pub highlight_guide_id: String,
    #[serde(default)]
    pub audio_id: String,
    #[serde(default)]
    pub seed: String,
    #[serde(default)]
    pub video_pair: String,
    /// "Upgrade to HD" on a finished 540p video card: the source video asset id.
    #[serde(default)]
    pub upscale_video_id: String,
    /// "Extend +5s": the video asset id being continued (the prompt says what happens next).
    #[serde(default)]
    pub extend_video_id: String,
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

    let video_ids: Vec<String> = form
        .video_ids
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .take(3)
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

    let followup = match (form.upscale_video_id.trim(), form.extend_video_id.trim()) {
        ("", "") => FollowupAction::None,
        ("", id) => FollowupAction::Extend {
            source_video_asset_id: id.to_string(),
        },
        (id, _) => FollowupAction::UpgradeHd {
            source_video_asset_id: id.to_string(),
        },
    };

    if form.prompt.trim().is_empty()
        && followup == FollowupAction::None
        && !(mode == RequestedMode::Video && !ref_ids.is_empty())
        && audio_guide_asset_id.is_none()
        && video_ids.is_empty()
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
            reference_video_asset_ids: video_ids,
            highlight_guide_asset_id,
            audio_guide_asset_id,
            explicit_seed,
            video_pair_mode,
            followup,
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

fn is_video_upload(filename: &str, content_type: &str) -> bool {
    let ct_lower = content_type.to_ascii_lowercase();
    if ct_lower.starts_with("video/") {
        return true;
    }
    let ext_lower = Path::new(filename)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(ext_lower.as_str(), "mp4" | "webm" | "mov" | "mkv")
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
    is_video: bool,
) -> (&'a str, &'a str) {
    let ext_lower = Path::new(filename)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let ct_lower = content_type.to_ascii_lowercase();
    if is_video {
        if ext_lower == "webm" || ct_lower.contains("webm") {
            ("webm", "video/webm")
        } else if ext_lower == "mov" || ct_lower.contains("quicktime") {
            ("mov", "video/quicktime")
        } else if ext_lower == "mkv" || ct_lower.contains("matroska") {
            ("mkv", "video/x-matroska")
        } else {
            ("mp4", "video/mp4")
        }
    } else if is_audio {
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

/// Checks JPEG APP1 EXIF IFD0 `Orientation` (`0x0112`) for 90°/270° rotated phone photos
/// (`Orientation` in `5..=8`), matching ComfyUI `LoadImage`'s `ImageOps.exif_transpose`.
pub fn exif_orientation_swaps_axes(bytes: &[u8]) -> bool {
    // Must start with JPEG SOI `FF D8`
    if bytes.len() < 16 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return false;
    }
    let mut pos = 2usize;
    while pos + 4 <= bytes.len() {
        if bytes[pos] != 0xFF {
            break;
        }
        let marker = bytes[pos + 1];
        // SOS or EOI -> end of metadata headers
        if marker == 0xDA || marker == 0xD9 {
            break;
        }
        // Standalone markers without length
        if marker == 0xFF {
            pos += 1;
            continue;
        }
        if marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            pos += 2;
            continue;
        }
        let seg_len = u16::from_be_bytes([bytes[pos + 2], bytes[pos + 3]]) as usize;
        if seg_len < 2 || pos + 2 + seg_len > bytes.len() {
            break;
        }
        if marker == 0xE1 && seg_len >= 16 {
            let seg = &bytes[pos + 4..pos + 2 + seg_len];
            if seg.starts_with(b"Exif\0\0") {
                let tiff = &seg[6..];
                if let Some(orient) = parse_tiff_orientation(tiff) {
                    return (5..=8).contains(&orient);
                }
            }
        }
        pos += 2 + seg_len;
    }
    false
}

fn parse_tiff_orientation(tiff: &[u8]) -> Option<u16> {
    if tiff.len() < 14 {
        return None;
    }
    let le = match &tiff[0..2] {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let rd16 = |off: usize| -> Option<u16> {
        let s = tiff.get(off..off + 2)?;
        Some(if le {
            u16::from_le_bytes([s[0], s[1]])
        } else {
            u16::from_be_bytes([s[0], s[1]])
        })
    };
    let rd32 = |off: usize| -> Option<u32> {
        let s = tiff.get(off..off + 4)?;
        Some(if le {
            u32::from_le_bytes([s[0], s[1], s[2], s[3]])
        } else {
            u32::from_be_bytes([s[0], s[1], s[2], s[3]])
        })
    };
    if rd16(2)? != 42 {
        return None;
    }
    let ifd0_off = rd32(4)? as usize;
    let count = rd16(ifd0_off)? as usize;
    let entries_base = ifd0_off.checked_add(2)?;
    for i in 0..count.min(64) {
        let e_off = entries_base.checked_add(i * 12)?;
        if rd16(e_off)? == 0x0112 {
            return rd16(e_off + 8);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exif_orientation_detects_rotated_phone_jpegs() {
        // Minimal JPEG header + APP1 Exif Little-Endian (`II`) with Orientation=6 (90° CW)
        let mut jpg_rot90 = vec![
            0xFF, 0xD8, // SOI
            0xFF, 0xE1, 0x00, 0x22, // APP1 len=34
            b'E', b'x', b'i', b'f', 0, 0, // Exif\0\0
            b'I', b'I', 0x2A, 0x00, 0x08, 0x00, 0x00, 0x00, // TIFF LE, IFD0 @ 8
            0x01, 0x00, // 1 IFD entry
            0x12, 0x01, // Tag 0x0112 (Orientation)
            0x03, 0x00, // Type SHORT (3)
            0x01, 0x00, 0x00, 0x00, // Count 1
            0x06, 0x00, 0x00, 0x00, // Value = 6 (90° CW -> swaps axes!)
            0x00, 0x00, 0x00, 0x00, // Next IFD = 0
            0xFF, 0xD9, // EOI
        ];
        assert!(exif_orientation_swaps_axes(&jpg_rot90));

        // Change Orientation value from 6 to 1 (upright -> does NOT swap axes)
        jpg_rot90[30] = 0x01;
        assert!(!exif_orientation_swaps_axes(&jpg_rot90));
    }
}
