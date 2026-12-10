use std::{sync::Arc, time::Duration};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use topcoat::{
    Result,
    context::{Cx, context},
    router::{
        content::Json,
        error::{bad_request, not_found},
        path_param_segment, query_params, route,
    },
};

use crate::{
    app::{
        AnyhowTopcoatExt,
        api::{PolishPromptPayload, PolishPromptResponse, save_uploaded_media_bytes},
    },
    db::{ChatMessage, GalleryFilter, MediaAsset, ThreadSummary},
    director::{AspectPreset, RequestedMode, VideoPairMode},
    orchestrator::{
        FollowupAction, GpuStatusSnapshot, JobPhase, JobSnapshot, MediaOrchestrator,
        SubmitGenerationRequest,
    },
};

const LLMS_TXT: &str = include_str!("../llms_api_guide.md");

#[route(GET "/llms.txt")]
pub async fn llms_txt(cx: &Cx) -> Result<&'static str> {
    let _ = cx;
    Ok(LLMS_TXT)
}

#[route(GET "/api/v1/docs")]
pub async fn api_v1_docs_markdown(cx: &Cx) -> Result<&'static str> {
    let _ = cx;
    Ok(LLMS_TXT)
}

#[derive(Debug, Serialize)]
pub struct ApiCapabilitiesDto {
    pub modes: Vec<&'static str>,
    pub aspects: Vec<&'static str>,
    pub max_reference_images: usize,
    pub max_reference_videos: usize,
    pub supports_audio_guide_lipsync: bool,
    pub supports_reference_video_actor_transfer: bool,
    pub supports_highlight_region_guide: bool,
    pub supports_sync_wait: bool,
    pub supports_inline_base64_uploads: bool,
}

impl Default for ApiCapabilitiesDto {
    fn default() -> Self {
        Self {
            modes: vec!["auto", "best_image", "fast_image", "depth_control", "video"],
            aspects: vec!["auto", "16:9", "1:1", "9:16", "3:2", "2:3"],
            max_reference_images: 16,
            max_reference_videos: 3,
            supports_audio_guide_lipsync: true,
            supports_reference_video_actor_transfer: true,
            supports_highlight_region_guide: true,
            supports_sync_wait: true,
            supports_inline_base64_uploads: true,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct ApiIndexResponse {
    pub ok: bool,
    pub service: &'static str,
    pub api_version: &'static str,
    pub docs_markdown_url: &'static str,
    pub openapi_url: &'static str,
    pub capabilities: ApiCapabilitiesDto,
    pub gpu: GpuStatusSnapshot,
    pub endpoints: Value,
}

#[route(GET "/api/v1")]
pub async fn api_v1_index(cx: &Cx) -> Result<Json<ApiIndexResponse>> {
    let orch = context::<Arc<MediaOrchestrator>>(cx);
    Ok(Json(ApiIndexResponse {
        ok: true,
        service: "Frank Media Studio",
        api_version: "v1",
        docs_markdown_url: "/llms.txt",
        openapi_url: "/api/v1/openapi.json",
        capabilities: ApiCapabilitiesDto::default(),
        gpu: orch.current_gpu_status(),
        endpoints: json!({
            "status": "GET /api/v1/status",
            "free_gpu": "POST /api/v1/gpu/free",
            "upload_multipart": "POST /api/upload",
            "upload_base64": "POST /api/v1/assets",
            "list_assets": "GET /api/v1/assets",
            "get_asset": "GET /api/v1/assets/{asset_id}",
            "star_asset": "POST /api/v1/assets/{asset_id}/star",
            "polish_prompt": "POST /api/v1/prompts/polish",
            "create_generation": "POST /api/v1/generations",
            "get_job": "GET /api/v1/jobs/{job_id}",
            "cancel_job": "POST /api/v1/jobs/{job_id}/cancel",
            "list_threads": "GET /api/v1/threads",
            "create_thread": "POST /api/v1/threads",
            "get_thread": "GET /api/v1/threads/{thread_id}"
        }),
    }))
}

#[derive(Debug, Serialize)]
pub struct ApiStatusResponse {
    pub ok: bool,
    pub backend_mode: String,
    pub capabilities: ApiCapabilitiesDto,
    pub gpu: GpuStatusSnapshot,
}

#[route(GET "/api/v1/status")]
pub async fn api_v1_status(cx: &Cx) -> Result<Json<ApiStatusResponse>> {
    let orch = context::<Arc<MediaOrchestrator>>(cx);
    Ok(Json(ApiStatusResponse {
        ok: true,
        backend_mode: orch.cfg.backend_mode.as_str().to_string(),
        capabilities: ApiCapabilitiesDto::default(),
        gpu: orch.current_gpu_status(),
    }))
}

#[derive(Debug, Serialize)]
pub struct FreeGpuJsonResponse {
    pub ok: bool,
    pub message: String,
    pub gpu: GpuStatusSnapshot,
}

#[route(POST "/api/v1/gpu/free")]
pub async fn api_v1_free_gpu(cx: &Cx) -> Result<Json<FreeGpuJsonResponse>> {
    let orch = context::<Arc<MediaOrchestrator>>(cx).clone();
    let message = orch.free_gpu_now().await.tc()?;
    Ok(Json(FreeGpuJsonResponse {
        ok: true,
        message,
        gpu: orch.current_gpu_status(),
    }))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiAssetDto {
    pub id: String,
    pub kind: String,
    pub mime_type: String,
    pub url: String,
    pub original_name: String,
    pub width: u32,
    pub height: u32,
    pub duration_secs: Option<f64>,
    pub byte_size: u64,
    pub starred: bool,
    pub created_at: String,
}

impl From<MediaAsset> for ApiAssetDto {
    fn from(a: MediaAsset) -> Self {
        let url = a.public_url();
        Self {
            id: a.id,
            kind: a.kind,
            mime_type: a.mime_type,
            url,
            original_name: a.original_name,
            width: a.width,
            height: a.height,
            duration_secs: a.duration_secs,
            byte_size: a.byte_size,
            starred: a.starred,
            created_at: a.created_at,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct InlineUploadPayload {
    #[serde(default = "default_upload_filename")]
    pub filename: String,
    #[serde(default)]
    pub content_type: Option<String>,
    #[serde(alias = "base64", alias = "data")]
    pub data_base64: String,
}

fn default_upload_filename() -> String {
    "upload.png".to_string()
}

#[derive(Debug, Serialize)]
pub struct SingleAssetResponse {
    pub ok: bool,
    pub asset: ApiAssetDto,
}

#[route(POST "/api/v1/assets")]
pub async fn api_v1_upload_asset_base64(
    cx: &Cx,
    Json(payload): Json<InlineUploadPayload>,
) -> Result<Json<SingleAssetResponse>> {
    let orch = context::<Arc<MediaOrchestrator>>(cx).clone();
    let asset = decode_and_save_inline_upload(&orch, &payload).await?;
    Ok(Json(SingleAssetResponse {
        ok: true,
        asset: ApiAssetDto::from(asset),
    }))
}

#[query_params(error = bad_request)]
pub struct ListAssetsQuery {
    pub filter: Option<String>,
    pub q: Option<String>,
    pub limit: Option<usize>,
}

#[derive(Debug, Serialize)]
pub struct GalleryAssetEntryDto {
    pub asset: ApiAssetDto,
    pub thread_id: String,
    pub prompt: String,
    pub workflow_used: Option<String>,
    pub stack_used: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct ListAssetsResponse {
    pub ok: bool,
    pub count: usize,
    pub items: Vec<GalleryAssetEntryDto>,
}

#[route(GET "/api/v1/assets")]
pub async fn api_v1_list_assets(cx: &Cx) -> Result<Json<ListAssetsResponse>> {
    let orch = context::<Arc<MediaOrchestrator>>(cx);
    let q = query_params::<ListAssetsQuery>(cx)?;
    let filter = GalleryFilter::parse(q.filter.as_deref().unwrap_or("all"));
    let search = q.q.as_deref().unwrap_or("");
    let limit = q.limit.unwrap_or(50).clamp(1, 150);

    let items: Vec<GalleryAssetEntryDto> = orch
        .db
        .list_gallery_items(filter, search)
        .tc()?
        .into_iter()
        .take(limit)
        .map(|it| GalleryAssetEntryDto {
            asset: ApiAssetDto::from(it.asset),
            thread_id: it.thread_id,
            prompt: it.prompt,
            workflow_used: it.workflow_used,
            stack_used: it.stack_used,
        })
        .collect();

    Ok(Json(ListAssetsResponse {
        ok: true,
        count: items.len(),
        items,
    }))
}

#[route(GET "/api/v1/assets/{asset_id}")]
pub async fn api_v1_get_asset(cx: &Cx) -> Result<Json<SingleAssetResponse>> {
    let orch = context::<Arc<MediaOrchestrator>>(cx);
    let asset_id = path_param_segment(cx, "asset_id");
    let Some(asset) = orch.db.get_asset(asset_id).tc()? else {
        return Err(not_found().into());
    };
    Ok(Json(SingleAssetResponse {
        ok: true,
        asset: ApiAssetDto::from(asset),
    }))
}

#[derive(Debug, Serialize)]
pub struct AssetStarResponse {
    pub ok: bool,
    pub asset_id: String,
    pub starred: bool,
}

#[route(POST "/api/v1/assets/{asset_id}/star")]
pub async fn api_v1_star_asset(cx: &Cx) -> Result<Json<AssetStarResponse>> {
    let orch = context::<Arc<MediaOrchestrator>>(cx);
    let asset_id = path_param_segment(cx, "asset_id").to_string();
    let Some(starred) = orch.db.toggle_asset_star(&asset_id).tc()? else {
        return Err(not_found().into());
    };
    Ok(Json(AssetStarResponse {
        ok: true,
        asset_id,
        starred,
    }))
}

#[route(POST "/api/v1/prompts/polish")]
pub async fn api_v1_polish_prompt(
    cx: &Cx,
    Json(payload): Json<PolishPromptPayload>,
) -> Result<Json<PolishPromptResponse>> {
    let orch = context::<Arc<MediaOrchestrator>>(cx).clone();
    if payload.prompt.trim().is_empty() {
        return Err(bad_request("Missing prompt text to polish").into());
    }
    let mode = RequestedMode::parse(&payload.mode);
    let polished = orch
        .polish_prompt(&payload.prompt, mode, payload.ref_count.min(16))
        .await;
    Ok(Json(PolishPromptResponse { ok: true, polished }))
}

#[derive(Debug, Deserialize)]
pub struct CreateGenerationPayload {
    #[serde(default)]
    pub prompt: String,
    #[serde(default)]
    pub mode: String,
    #[serde(default)]
    pub aspect: String,
    #[serde(default, alias = "duration")]
    pub duration_secs: Option<f64>,
    #[serde(default)]
    pub seed: Option<u64>,
    #[serde(default)]
    pub thread_id: Option<String>,
    #[serde(default)]
    pub thread_title: Option<String>,
    #[serde(default, alias = "ref_ids", alias = "image_ids")]
    pub reference_image_ids: Vec<String>,
    #[serde(default, alias = "images")]
    pub reference_images: Vec<InlineUploadPayload>,
    #[serde(default, alias = "video_ids")]
    pub reference_video_ids: Vec<String>,
    #[serde(default, alias = "videos")]
    pub reference_videos: Vec<InlineUploadPayload>,
    #[serde(default, alias = "audio_id")]
    pub audio_guide_id: Option<String>,
    #[serde(default, alias = "audio")]
    pub audio_guide: Option<InlineUploadPayload>,
    #[serde(default)]
    pub highlight_guide_id: Option<String>,
    #[serde(default, alias = "video_pair")]
    pub video_pair_mode: String,
    /// "Upgrade to HD": re-run the recorded plan of this generated 540p video as a two-stage
    /// latent upscale (same seed). `prompt` and references are ignored.
    #[serde(default, alias = "upscale_video_id")]
    pub upscale_video_asset_id: Option<String>,
    /// "Extend": continue this video asset (motion + audio). `prompt` describes what happens
    /// next (optional), `duration_secs` is the new content (default 5, range 2–10) and
    /// reference images, if any, are identity references.
    #[serde(default, alias = "extend_video_id")]
    pub extend_video_asset_id: Option<String>,
    #[serde(default)]
    pub wait: bool,
    #[serde(default)]
    pub wait_timeout_secs: Option<u64>,
}

#[derive(Debug, Serialize)]
pub struct ApiJobResponse {
    pub ok: bool,
    pub job_id: String,
    pub thread_id: String,
    pub message_id: String,
    pub status: &'static str,
    pub phase: JobPhase,
    pub percent: u32,
    pub step: u32,
    pub total_steps: u32,
    pub detail: String,
    pub workflow: Option<String>,
    pub stack: Option<String>,
    pub director_notes: Option<String>,
    pub timed_out_waiting: bool,
    pub error: Option<String>,
    pub output: Option<ApiAssetDto>,
    pub poll_url: String,
    pub cancel_url: String,
}

impl ApiJobResponse {
    fn from_snapshot(snap: JobSnapshot, timed_out_waiting: bool) -> Self {
        let status = match snap.phase {
            JobPhase::Queued => "queued",
            JobPhase::Completed => "completed",
            JobPhase::Canceled => "canceled",
            JobPhase::Failed => "failed",
            _ => "running",
        };
        let poll_url = format!("/api/v1/jobs/{}", snap.job_id);
        let cancel_url = format!("/api/v1/jobs/{}/cancel", snap.job_id);
        Self {
            ok: snap.phase != JobPhase::Failed,
            job_id: snap.job_id,
            thread_id: snap.thread_id,
            message_id: snap.assistant_message_id,
            status,
            phase: snap.phase,
            percent: snap.percent,
            step: snap.step,
            total_steps: snap.total_steps,
            detail: snap.detail,
            workflow: snap.workflow_label,
            stack: snap.stack_name,
            director_notes: snap.director_notes,
            timed_out_waiting,
            error: snap.error,
            output: snap.output_asset.map(ApiAssetDto::from),
            poll_url,
            cancel_url,
        }
    }
}

#[route(POST "/api/v1/generations")]
pub async fn api_v1_create_generation(
    cx: &Cx,
    Json(payload): Json<CreateGenerationPayload>,
) -> Result<Json<ApiJobResponse>> {
    let orch = context::<Arc<MediaOrchestrator>>(cx).clone();

    // 1. Resolve or create target studio thread
    let thread_id = if let Some(ref tid) = payload.thread_id
        && !tid.trim().is_empty()
    {
        if orch.db.get_thread(tid.trim()).tc()?.is_none() {
            return Err(bad_request(format!("Unknown thread_id '{}'", tid.trim())).into());
        }
        tid.trim().to_string()
    } else if let Some(ref title) = payload.thread_title
        && !title.trim().is_empty()
    {
        orch.db.create_thread(title.trim()).tc()?.id
    } else {
        orch.db
            .find_or_create_thread_by_title("API Generations")
            .tc()?
            .id
    };

    // 2. Materialize any inline base64 images / videos / audio
    let mut ref_image_ids: Vec<String> = payload
        .reference_image_ids
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    for inline_img in payload.reference_images.iter().take(16) {
        let saved = decode_and_save_inline_upload(&orch, inline_img).await?;
        ref_image_ids.push(saved.id);
    }
    ref_image_ids.truncate(16);

    let mut ref_video_ids: Vec<String> = payload
        .reference_video_ids
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    for inline_vid in payload.reference_videos.iter().take(3) {
        let saved = decode_and_save_inline_upload(&orch, inline_vid).await?;
        ref_video_ids.push(saved.id);
    }
    ref_video_ids.truncate(3);

    let mut audio_guide_id = payload
        .audio_guide_id
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    if audio_guide_id.is_none()
        && let Some(ref inline_aud) = payload.audio_guide
    {
        let saved = decode_and_save_inline_upload(&orch, inline_aud).await?;
        audio_guide_id = Some(saved.id);
    }

    let highlight_guide_id = payload
        .highlight_guide_id
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let mode = RequestedMode::parse(&payload.mode);
    let aspect = AspectPreset::parse(&payload.aspect);
    let video_pair_mode = VideoPairMode::parse(&payload.video_pair_mode);

    let followup = match payload
        .upscale_video_asset_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(id) => {
            if orch.db.plan_json_for_output_asset(id).tc()?.is_none() {
                return Err(bad_request(
                    "'upscale_video_asset_id' must be a video generated by this studio (its generation settings are needed)",
                )
                .into());
            }
            FollowupAction::UpgradeHd {
                source_video_asset_id: id.to_string(),
            }
        }
        None => match payload
            .extend_video_asset_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(id) => {
                if !orch.db.get_asset(id).tc()?.is_some_and(|a| a.is_video()) {
                    return Err(bad_request(
                        "'extend_video_asset_id' must be the asset ID of a video",
                    )
                    .into());
                }
                FollowupAction::Extend {
                    source_video_asset_id: id.to_string(),
                }
            }
            None => FollowupAction::None,
        },
    };

    if payload.prompt.trim().is_empty()
        && followup == FollowupAction::None
        && !(mode == RequestedMode::Video && !ref_image_ids.is_empty())
        && audio_guide_id.is_none()
        && ref_video_ids.is_empty()
    {
        return Err(bad_request(
            "Provide a non-empty 'prompt' (or attach a reference frame / video / audio guide in video mode)",
        )
        .into());
    }

    // 3. Enqueue job into single-flight warm-stack-aware orchestrator
    let (job_id, _) = orch
        .enqueue_generation(SubmitGenerationRequest {
            thread_id,
            prompt: payload.prompt,
            mode,
            aspect,
            duration_secs: payload.duration_secs,
            reference_asset_ids: ref_image_ids,
            reference_video_asset_ids: ref_video_ids,
            highlight_guide_asset_id: highlight_guide_id,
            audio_guide_asset_id: audio_guide_id,
            explicit_seed: payload.seed,
            video_pair_mode,
            followup,
        })
        .await
        .tc()?;

    // 4. Optional synchronous wait (`"wait": true`) up to `wait_timeout_secs`
    let mut timed_out_waiting = false;
    if payload.wait {
        let timeout_secs = payload.wait_timeout_secs.unwrap_or(300).clamp(1, 3600);
        if let Some(mut rx) = orch.subscribe_job(&job_id) {
            let wait_res = tokio::time::timeout(Duration::from_secs(timeout_secs), async {
                loop {
                    if rx.borrow_and_update().phase.is_terminal() {
                        break;
                    }
                    if rx.changed().await.is_err() {
                        break;
                    }
                }
            })
            .await;
            if wait_res.is_err() {
                timed_out_waiting = true;
            }
        }
    }

    let snap = orch
        .get_job_snapshot_or_db(&job_id)
        .tc()?
        .ok_or_else(not_found)?;

    Ok(Json(ApiJobResponse::from_snapshot(snap, timed_out_waiting)))
}

#[route(GET "/api/v1/jobs/{job_id}")]
pub async fn api_v1_get_job(cx: &Cx) -> Result<Json<ApiJobResponse>> {
    let orch = context::<Arc<MediaOrchestrator>>(cx);
    let job_id = path_param_segment(cx, "job_id");
    let Some(snap) = orch.get_job_snapshot_or_db(job_id).tc()? else {
        return Err(not_found().into());
    };
    Ok(Json(ApiJobResponse::from_snapshot(snap, false)))
}

#[derive(Debug, Serialize)]
pub struct CancelJobByIdResponse {
    pub ok: bool,
    pub job_id: String,
    pub canceled: bool,
}

#[route(POST "/api/v1/jobs/{job_id}/cancel")]
pub async fn api_v1_cancel_job(cx: &Cx) -> Result<Json<CancelJobByIdResponse>> {
    let orch = context::<Arc<MediaOrchestrator>>(cx).clone();
    let job_id = path_param_segment(cx, "job_id").to_string();
    let canceled = orch.cancel_job(&job_id).await.tc()?;
    Ok(Json(CancelJobByIdResponse {
        ok: true,
        job_id,
        canceled,
    }))
}

#[derive(Debug, Serialize)]
pub struct ListThreadsResponse {
    pub ok: bool,
    pub threads: Vec<ThreadSummary>,
}

#[route(GET "/api/v1/threads")]
pub async fn api_v1_list_threads(cx: &Cx) -> Result<Json<ListThreadsResponse>> {
    let orch = context::<Arc<MediaOrchestrator>>(cx);
    let threads = orch.db.list_threads().tc()?;
    Ok(Json(ListThreadsResponse { ok: true, threads }))
}

#[derive(Debug, Deserialize)]
pub struct CreateThreadJsonPayload {
    #[serde(default)]
    pub title: String,
}

#[derive(Debug, Serialize)]
pub struct SingleThreadResponse {
    pub ok: bool,
    pub thread: ThreadSummary,
}

#[route(POST "/api/v1/threads")]
pub async fn api_v1_create_thread(
    cx: &Cx,
    Json(payload): Json<CreateThreadJsonPayload>,
) -> Result<Json<SingleThreadResponse>> {
    let orch = context::<Arc<MediaOrchestrator>>(cx);
    let thread = orch.db.create_thread(&payload.title).tc()?;
    Ok(Json(SingleThreadResponse { ok: true, thread }))
}

#[derive(Debug, Serialize)]
pub struct ThreadDetailResponse {
    pub ok: bool,
    pub thread: ThreadSummary,
    pub messages: Vec<ChatMessage>,
}

#[route(GET "/api/v1/threads/{thread_id}")]
pub async fn api_v1_get_thread(cx: &Cx) -> Result<Json<ThreadDetailResponse>> {
    let orch = context::<Arc<MediaOrchestrator>>(cx);
    let thread_id = path_param_segment(cx, "thread_id");
    let Some(thread) = orch.db.get_thread(thread_id).tc()? else {
        return Err(not_found().into());
    };
    let messages = orch.db.list_messages(thread_id).tc()?;
    Ok(Json(ThreadDetailResponse {
        ok: true,
        thread,
        messages,
    }))
}

#[route(GET "/api/v1/openapi.json")]
pub async fn api_v1_openapi(cx: &Cx) -> Result<Json<Value>> {
    let _ = cx;
    Ok(Json(json!({
        "openapi": "3.1.0",
        "info": {
            "title": "Frank Media Studio API",
            "version": "1.0.0",
            "description": "Conversational & agentic AI image, multi-reference image edit, short video+audio, lip-sync song animation, and reference-video actor transfer API. Read GET /llms.txt for copy-paste agent workflows."
        },
        "paths": {
            "/llms.txt": {
                "get": {
                    "summary": "Plain-text Markdown manual for LLM agents",
                    "responses": { "200": { "description": "Markdown guide" } }
                }
            },
            "/api/v1": {
                "get": {
                    "summary": "API discovery index, capabilities, and live GPU state",
                    "responses": { "200": { "description": "Capabilities & endpoint map" } }
                }
            },
            "/api/v1/status": {
                "get": {
                    "summary": "Live GPU status, unified VRAM usage, active ROCm stack, and queue",
                    "responses": { "200": { "description": "Status object" } }
                }
            },
            "/api/v1/gpu/free": {
                "post": {
                    "summary": "Stop active ComfyUI containers and release unified VRAM",
                    "responses": { "200": { "description": "GPU freed" } }
                }
            },
            "/api/upload": {
                "post": {
                    "summary": "Multipart binary upload (field 'files') for images, audio (.mp3/.wav/.ogg/.m4a/.flac), and reference videos (.mp4/.webm/.mov)",
                    "responses": { "200": { "description": "Uploaded asset list" } }
                }
            },
            "/api/v1/assets": {
                "get": {
                    "summary": "List/search generated gallery assets (?filter=all|starred|images|videos&q=...&limit=50)",
                    "responses": { "200": { "description": "Gallery assets" } }
                },
                "post": {
                    "summary": "Upload an image, audio clip, or reference video via JSON base64 or data URI",
                    "requestBody": {
                        "required": true,
                        "content": {
                            "application/json": {
                                "schema": { "$ref": "#/components/schemas/InlineUploadPayload" }
                            }
                        }
                    },
                    "responses": { "200": { "description": "Saved asset metadata" } }
                }
            },
            "/api/v1/assets/{asset_id}": {
                "get": {
                    "summary": "Inspect asset metadata and /media/... download URL",
                    "responses": { "200": { "description": "Asset metadata" }, "404": { "description": "Not found" } }
                }
            },
            "/api/v1/assets/{asset_id}/star": {
                "post": {
                    "summary": "Toggle favorite star on an asset",
                    "responses": { "200": { "description": "Updated star state" } }
                }
            },
            "/api/v1/prompts/polish": {
                "post": {
                    "summary": "Expand a short prompt with photography or cinema/audio details",
                    "responses": { "200": { "description": "Polished prompt" } }
                }
            },
            "/api/v1/generations": {
                "post": {
                    "summary": "Generate or edit an image or video (supports inline base64 uploads and synchronous 'wait: true')",
                    "requestBody": {
                        "required": true,
                        "content": {
                            "application/json": {
                                "schema": { "$ref": "#/components/schemas/CreateGenerationPayload" }
                            }
                        }
                    },
                    "responses": { "200": { "description": "Job status & output asset (when completed)" } }
                }
            },
            "/api/v1/jobs/{job_id}": {
                "get": {
                    "summary": "Poll live or persisted job status, step progress, and output URL",
                    "responses": { "200": { "description": "Job snapshot" }, "404": { "description": "Not found" } }
                }
            },
            "/api/v1/jobs/{job_id}/cancel": {
                "post": {
                    "summary": "Cancel a queued or actively running job",
                    "responses": { "200": { "description": "Cancellation result" } }
                }
            },
            "/api/v1/threads": {
                "get": {
                    "summary": "List studio conversation threads",
                    "responses": { "200": { "description": "Thread summaries" } }
                },
                "post": {
                    "summary": "Create a new conversation thread for multi-turn editing",
                    "responses": { "200": { "description": "Created thread" } }
                }
            },
            "/api/v1/threads/{thread_id}": {
                "get": {
                    "summary": "Get thread details and full message history",
                    "responses": { "200": { "description": "Thread & messages" } }
                }
            }
        },
        "components": {
            "schemas": {
                "InlineUploadPayload": {
                    "type": "object",
                    "required": ["data_base64"],
                    "properties": {
                        "filename": { "type": "string", "example": "portrait.jpg" },
                        "content_type": { "type": "string", "example": "image/jpeg" },
                        "data_base64": { "type": "string", "description": "Raw base64 string or data:<mime>;base64,... URI" }
                    }
                },
                "CreateGenerationPayload": {
                    "type": "object",
                    "properties": {
                        "prompt": { "type": "string", "description": "Natural language prompt. Reference attached images as <Picture 1>..<Picture 16> and reference videos as <Video 1>..<Video 3>." },
                        "mode": { "type": "string", "enum": ["auto", "best_image", "fast_image", "depth_control", "video"], "default": "auto" },
                        "aspect": { "type": "string", "enum": ["auto", "16:9", "1:1", "9:16", "3:2", "2:3"], "default": "auto" },
                        "duration_secs": { "type": "number", "description": "Target video length in seconds (e.g. 3.75, 5.0, 7.3, 10.0)" },
                        "seed": { "type": "integer" },
                        "thread_id": { "type": "string", "description": "Existing thread ID for conversational follow-up edits" },
                        "thread_title": { "type": "string", "description": "Creates a new thread with this title when thread_id is omitted" },
                        "reference_image_ids": { "type": "array", "items": { "type": "string" } },
                        "reference_images": { "type": "array", "items": { "$ref": "#/components/schemas/InlineUploadPayload" } },
                        "reference_video_ids": { "type": "array", "items": { "type": "string" } },
                        "reference_videos": { "type": "array", "items": { "$ref": "#/components/schemas/InlineUploadPayload" } },
                        "audio_guide_id": { "type": "string", "description": "Uploaded audio asset ID for lip-synced singing/speaking video" },
                        "audio_guide": { "$ref": "#/components/schemas/InlineUploadPayload" },
                        "highlight_guide_id": { "type": "string" },
                        "video_pair_mode": { "type": "string", "enum": ["auto", "start_end", "characters"], "default": "auto" },
                        "extend_video_asset_id": { "type": "string", "description": "Extend: asset ID of a video to continue with new motion and audio; prompt says what happens next (optional), duration_secs is the new content (default 5, 2-10), reference images act as identity references. Output is one MP4: source + extension" },
                        "upscale_video_asset_id": { "type": "string", "description": "Upgrade to HD: asset ID of a generated <=540p video; re-runs its recorded plan as a two-stage latent upscale with the same seed (prompt and references are ignored)" },
                        "wait": { "type": "boolean", "default": false, "description": "Block until generation finishes (up to wait_timeout_secs)" },
                        "wait_timeout_secs": { "type": "integer", "default": 300, "maximum": 3600 }
                    }
                }
            }
        }
    })))
}

async fn decode_and_save_inline_upload(
    orch: &MediaOrchestrator,
    item: &InlineUploadPayload,
) -> Result<MediaAsset> {
    let (inferred_mime, b64_body) = split_data_uri_or_raw(&item.data_base64);
    let bytes = decode_base64_flexible(b64_body)
        .map_err(|e| bad_request(format!("Invalid base64 in '{}': {e}", item.filename)))?;
    let ct = item
        .content_type
        .as_deref()
        .or(inferred_mime)
        .unwrap_or("application/octet-stream");
    save_uploaded_media_bytes(orch, &item.filename, ct, &bytes)
        .await
        .map_err(|e| bad_request(e).into())
}

fn split_data_uri_or_raw(input: &str) -> (Option<&str>, &str) {
    let trimmed = input.trim();
    if let Some(rest) = trimmed.strip_prefix("data:")
        && let Some((meta, payload)) = rest.split_once(',')
    {
        let mime = meta.split(';').next().filter(|s| !s.is_empty());
        return (mime, payload.trim());
    }
    (None, trimmed)
}

pub fn decode_base64_flexible(input: &str) -> std::result::Result<Vec<u8>, &'static str> {
    let mut out = Vec::with_capacity((input.len() * 3) / 4);
    let mut buf: u32 = 0;
    let mut bits: u8 = 0;

    for b in input.bytes() {
        if b.is_ascii_whitespace() {
            continue;
        }
        if b == b'=' {
            break;
        }
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return Err("unexpected character in base64 payload"),
        };
        buf = (buf << 6) | (val as u32);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xFF) as u8);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_decoder_handles_raw_and_data_uris_and_urlsafe() {
        let (mime, body) = split_data_uri_or_raw("data:image/png;base64, aGVsbG8gd29ybGQ= ");
        assert_eq!(mime, Some("image/png"));
        assert_eq!(decode_base64_flexible(body).unwrap(), b"hello world");

        assert_eq!(decode_base64_flexible("Zm9vYmFy").unwrap(), b"foobar");
        assert!(decode_base64_flexible("bad$char").is_err());
    }
}
