use std::{path::Path, time::Duration};

use anyhow::{Context, Result, bail};
use futures_util::StreamExt;
use reqwest::multipart::{Form, Part};
use serde_json::{Value, json};
use tokio::fs;
use tokio_tungstenite::{connect_async, tungstenite::Message};
use tracing::debug;
use uuid::Uuid;

use crate::{
    docker_ctl::read_amd_gpu_busy_percent,
    workflows::{WorkflowKind, WorkflowSpec, build_api_prompt},
};

#[derive(Debug)]
pub struct JobCanceledError;

impl std::fmt::Display for JobCanceledError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "generation canceled by user")
    }
}

impl std::error::Error for JobCanceledError {}

pub fn is_job_canceled(err: &anyhow::Error) -> bool {
    err.downcast_ref::<JobCanceledError>().is_some()
}

/// Activity-aware timeout predicate:
/// - Does NOT time out as long as `last_activity` (WS progress/executing event or GPU compute >= 5%)
///   updated within `inactivity_timeout`.
/// - Enforces a hard `3 * inactivity_timeout` safety ceiling from `started`.
pub fn has_timed_out_from_inactivity(
    started: tokio::time::Instant,
    last_activity: tokio::time::Instant,
    now: tokio::time::Instant,
    inactivity_timeout: Duration,
) -> bool {
    let hard_ceiling = inactivity_timeout.saturating_mul(3);
    now.saturating_duration_since(last_activity) >= inactivity_timeout
        || now.saturating_duration_since(started) >= hard_ceiling
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComfyStageKind {
    LoadingOrEncoding,
    SamplingSteps,
    PostProcessing,
}

#[derive(Debug, Clone)]
pub struct ComfyProgressTick {
    pub stage_kind: ComfyStageKind,
    pub step: u32,
    pub total_steps: u32,
    pub node_id: Option<String>,
    pub detail: String,
    pub preview_data_url: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ComfyGeneratedFile {
    pub bytes: Vec<u8>,
    pub filename: String,
    pub mime_type: String,
}

#[derive(Clone)]
pub struct ComfyClient {
    http: reqwest::Client,
}

impl Default for ComfyClient {
    fn default() -> Self {
        Self::new()
    }
}

impl ComfyClient {
    pub fn new() -> Self {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(300))
            .build()
            .expect("reqwest client");
        Self { http }
    }

    pub async fn is_ready(&self, base_url: &str) -> bool {
        let url = format!("{}/system_stats", base_url.trim_end_matches('/'));
        match self
            .http
            .get(&url)
            .timeout(Duration::from_secs(3))
            .send()
            .await
        {
            Ok(resp) => resp.status().is_success(),
            Err(_) => false,
        }
    }

    pub async fn free_memory(&self, base_url: &str) -> Result<()> {
        let url = format!("{}/free", base_url.trim_end_matches('/'));
        let _ = self
            .http
            .post(&url)
            .timeout(Duration::from_secs(15))
            .json(&json!({
                "unload_models": true,
                "free_memory": true
            }))
            .send()
            .await?;
        Ok(())
    }

    pub async fn interrupt(&self, base_url: &str) -> Result<()> {
        let url = format!("{}/interrupt", base_url.trim_end_matches('/'));
        let _ = self
            .http
            .post(&url)
            .timeout(Duration::from_secs(5))
            .send()
            .await?;
        Ok(())
    }

    pub async fn upload_image(
        &self,
        base_url: &str,
        file_path: &Path,
        upload_filename: &str,
    ) -> Result<String> {
        let bytes = fs::read(file_path)
            .await
            .with_context(|| format!("failed reading ref image {}", file_path.display()))?;

        let lower_name = upload_filename.to_ascii_lowercase();
        let mime = if lower_name.ends_with(".webp") {
            "image/webp"
        } else if lower_name.ends_with(".jpg") || lower_name.ends_with(".jpeg") {
            "image/jpeg"
        } else if lower_name.ends_with(".mp3") {
            "audio/mpeg"
        } else if lower_name.ends_with(".wav") {
            "audio/wav"
        } else if lower_name.ends_with(".ogg") {
            "audio/ogg"
        } else if lower_name.ends_with(".m4a") {
            "audio/mp4"
        } else if lower_name.ends_with(".flac") {
            "audio/flac"
        } else if lower_name.ends_with(".mp4") {
            "video/mp4"
        } else if lower_name.ends_with(".webm") {
            "video/webm"
        } else if lower_name.ends_with(".mov") {
            "video/quicktime"
        } else if lower_name.ends_with(".mkv") {
            "video/x-matroska"
        } else {
            "image/png"
        };

        let part = Part::bytes(bytes)
            .file_name(upload_filename.to_string())
            .mime_str(mime)?;

        let form = Form::new()
            .part("image", part)
            .text("type", "input")
            .text("overwrite", "true");

        let url = format!("{}/upload/image", base_url.trim_end_matches('/'));
        let resp = self.http.post(&url).multipart(form).send().await?;
        let status = resp.status();
        let body: Value = resp
            .json()
            .await
            .context("invalid JSON from ComfyUI /upload/image")?;

        if !status.is_success() {
            bail!("ComfyUI /upload/image failed ({status}): {body}");
        }

        let name = body["name"]
            .as_str()
            .context("ComfyUI /upload/image missing 'name'")?;
        let subfolder = body["subfolder"].as_str().unwrap_or("");
        if subfolder.is_empty() {
            Ok(name.to_string())
        } else {
            Ok(format!("{subfolder}/{name}"))
        }
    }

    pub async fn execute_workflow<F>(
        &self,
        base_url: &str,
        spec: &WorkflowSpec,
        inactivity_timeout: Duration,
        mut cancel_rx: tokio::sync::watch::Receiver<bool>,
        mut on_progress: F,
    ) -> Result<ComfyGeneratedFile>
    where
        F: FnMut(ComfyProgressTick) + Send,
    {
        if *cancel_rx.borrow() {
            return Err(JobCanceledError.into());
        }
        let base = base_url.trim_end_matches('/');
        let client_id = Uuid::new_v4().to_string();
        let api_graph = build_api_prompt(spec)?;

        // Best-effort enable ComfyUI live latent previews (`taeh3` / `latent2rgb`) on running servers
        let preview_cfg_url = format!("{base}/manager/preview_method?value=auto");
        let _ = self
            .http
            .get(&preview_cfg_url)
            .timeout(Duration::from_secs(2))
            .send()
            .await;

        // Open WebSocket BEFORE submitting `/prompt` so fast cached runs never miss completion events
        let ws_url = format!("{}/ws?clientId={client_id}", http_to_ws(base));
        let mut ws_stream = match connect_async(&ws_url).await {
            Ok((stream, _)) => Some(stream),
            Err(e) => {
                debug!(
                    "ComfyUI WS connect warning ({ws_url}): {e}; falling back to HTTP history polling"
                );
                None
            }
        };

        let prompt_url = format!("{base}/prompt");
        let submit_resp = self
            .http
            .post(&prompt_url)
            .json(&json!({
                "prompt": api_graph,
                "client_id": client_id
            }))
            .send()
            .await
            .context("failed posting to ComfyUI /prompt")?;

        let submit_status = submit_resp.status();
        let submit_body: Value = submit_resp
            .json()
            .await
            .context("invalid JSON from ComfyUI /prompt")?;

        if !submit_status.is_success() {
            bail!("ComfyUI rejected workflow ({submit_status}): {submit_body}");
        }
        if let Some(errs) = submit_body.get("node_errors").and_then(Value::as_object)
            && !errs.is_empty()
        {
            bail!("ComfyUI node validation errors: {submit_body}");
        }

        let prompt_id = submit_body["prompt_id"]
            .as_str()
            .context("ComfyUI /prompt response missing prompt_id")?
            .to_string();

        let started = tokio::time::Instant::now();
        let mut last_activity = started;
        let mut poll_interval = tokio::time::interval(Duration::from_secs(2));
        poll_interval.tick().await; // consume immediate tick
        let mut ws_state = WsStageTracker::default();

        loop {
            if *cancel_rx.borrow() {
                let _ = self.interrupt(base).await;
                return Err(JobCanceledError.into());
            }

            let now = tokio::time::Instant::now();
            if has_timed_out_from_inactivity(started, last_activity, now, inactivity_timeout) {
                let _ = self.interrupt(base).await;
                bail!(
                    "ComfyUI generation timed out after {}s without progress (prompt_id={prompt_id})",
                    inactivity_timeout.as_secs()
                );
            }

            if let Some(ref mut ws) = ws_stream {
                tokio::select! {
                    _ = cancel_rx.changed() => {
                        if *cancel_rx.borrow() {
                            let _ = self.interrupt(base).await;
                            return Err(JobCanceledError.into());
                        }
                    }
                    maybe_msg = ws.next() => {
                        match maybe_msg {
                            Some(Ok(Message::Text(txt))) => {
                                if let Ok(ev) = serde_json::from_str::<Value>(&txt) {
                                    if matches!(
                                        ev.get("type").and_then(Value::as_str),
                                        Some("progress" | "executing" | "execution_start")
                                    ) {
                                        last_activity = tokio::time::Instant::now();
                                    }
                                    if handle_ws_event(
                                        &ev,
                                        &prompt_id,
                                        &api_graph,
                                        spec.steps,
                                        &mut ws_state,
                                        &mut on_progress,
                                    )? {
                                        break;
                                    }
                                }
                            }
                            Some(Ok(Message::Binary(bin))) => {
                                if let Some(data_url) = parse_comfy_binary_preview(&bin) {
                                    last_activity = tokio::time::Instant::now();
                                    on_progress(ComfyProgressTick {
                                        stage_kind: ws_state.stage_kind,
                                        step: ws_state.last_step,
                                        total_steps: ws_state.last_total_steps.max(spec.steps),
                                        node_id: ws_state.active_node_id.clone(),
                                        detail: ws_state.last_detail.clone(),
                                        preview_data_url: Some(data_url),
                                    });
                                }
                            }
                            Some(Ok(_)) => {}
                            Some(Err(_)) | None => {
                                ws_stream = None;
                            }
                        }
                    }
                    _ = poll_interval.tick() => {
                        if read_amd_gpu_busy_percent().unwrap_or(0) >= 5 {
                            last_activity = tokio::time::Instant::now();
                        }
                        if self.try_fetch_history_entry(base, &prompt_id).await?.is_some() {
                            break;
                        }
                        if ws_state.stage_kind == ComfyStageKind::LoadingOrEncoding {
                            on_progress(ComfyProgressTick {
                                stage_kind: ComfyStageKind::LoadingOrEncoding,
                                step: 0,
                                total_steps: spec.steps,
                                node_id: ws_state.active_node_id.clone(),
                                detail: ws_state.stage_label.clone(),
                                preview_data_url: None,
                            });
                        }
                    }
                }
            } else {
                tokio::select! {
                    _ = cancel_rx.changed() => {
                        if *cancel_rx.borrow() {
                            let _ = self.interrupt(base).await;
                            return Err(JobCanceledError.into());
                        }
                    }
                    _ = poll_interval.tick() => {
                        if read_amd_gpu_busy_percent().unwrap_or(0) >= 5 {
                            last_activity = tokio::time::Instant::now();
                        }
                        if self
                            .try_fetch_history_entry(base, &prompt_id)
                            .await?
                            .is_some()
                        {
                            break;
                        }
                        if ws_state.stage_kind == ComfyStageKind::LoadingOrEncoding {
                            on_progress(ComfyProgressTick {
                                stage_kind: ComfyStageKind::LoadingOrEncoding,
                                step: 0,
                                total_steps: spec.steps,
                                node_id: ws_state.active_node_id.clone(),
                                detail: ws_state.stage_label.clone(),
                                preview_data_url: None,
                            });
                        }
                    }
                }
            }
        }

        // Pull output metadata from `/history/{prompt_id}` (retry briefly in case WS fired 50ms before history flush)
        let mut entry_opt = None;
        for _ in 0..15 {
            if let Some(entry) = self.try_fetch_history_entry(base, &prompt_id).await? {
                entry_opt = Some(entry);
                break;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        let entry = entry_opt.with_context(|| {
            format!("ComfyUI finished prompt {prompt_id} without recording /history/{prompt_id}")
        })?;

        if let Some(status_str) = entry["status"]["status_str"].as_str()
            && status_str == "error"
        {
            bail!("ComfyUI execution error: {}", entry["status"]);
        }

        let file_ref = extract_output_file_ref(&entry, spec.kind)?;
        let view_url = format!(
            "{base}/view?filename={}&subfolder={}&type={}",
            urlencoding::encode(&file_ref.filename),
            urlencoding::encode(&file_ref.subfolder),
            urlencoding::encode(&file_ref.file_type)
        );

        let dl_resp = self.http.get(&view_url).send().await?;
        if !dl_resp.status().is_success() {
            bail!(
                "ComfyUI /view download failed ({}): {}",
                dl_resp.status(),
                file_ref.filename
            );
        }
        let bytes = dl_resp.bytes().await?.to_vec();
        let mime_type = guess_output_mime(&file_ref.filename, spec.kind);

        Ok(ComfyGeneratedFile {
            bytes,
            filename: file_ref.filename,
            mime_type,
        })
    }

    async fn try_fetch_history_entry(&self, base: &str, prompt_id: &str) -> Result<Option<Value>> {
        let url = format!("{base}/history/{prompt_id}");
        let resp = self.http.get(&url).send().await?;
        if !resp.status().is_success() {
            return Ok(None);
        }
        let body: Value = resp.json().await?;
        if let Some(entry) = body.get(prompt_id)
            && entry.is_object()
            && !entry.as_object().unwrap().is_empty()
        {
            return Ok(Some(entry.clone()));
        }
        Ok(None)
    }
}

struct OutputFileRef {
    filename: String,
    subfolder: String,
    file_type: String,
}

fn extract_output_file_ref(history_entry: &Value, kind: WorkflowKind) -> Result<OutputFileRef> {
    let outputs = history_entry
        .get("outputs")
        .context("ComfyUI history entry missing 'outputs'")?;
    let node_out = outputs
        .get(kind.output_node_id())
        .or_else(|| outputs.as_object().and_then(|m| m.values().next()))
        .context("ComfyUI history outputs had no node '90' output")?;

    // Primary key from manifest (`"images"` for SaveImage, `"gifs"` for VHS_VideoCombine MP4),
    // with defensive fallbacks across common output keys.
    let keys = [kind.history_output_key(), "gifs", "videos", "images"];
    for key in keys {
        if let Some(arr) = node_out.get(key).and_then(Value::as_array)
            && let Some(first) = arr.first()
            && let Some(filename) = first.get("filename").and_then(Value::as_str)
        {
            return Ok(OutputFileRef {
                filename: filename.to_string(),
                subfolder: first
                    .get("subfolder")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                file_type: first
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or("output")
                    .to_string(),
            });
        }
    }

    bail!("ComfyUI output node did not contain an output filename: {node_out}")
}

fn guess_output_mime(filename: &str, kind: WorkflowKind) -> String {
    let lower = filename.to_ascii_lowercase();
    if lower.ends_with(".mp4") || kind.is_video() {
        "video/mp4".to_string()
    } else if lower.ends_with(".webp") {
        "image/webp".to_string()
    } else if lower.ends_with(".jpg") || lower.ends_with(".jpeg") {
        "image/jpeg".to_string()
    } else {
        "image/png".to_string()
    }
}

struct WsStageTracker {
    stage_kind: ComfyStageKind,
    stage_label: String,
    last_detail: String,
    last_step: u32,
    last_total_steps: u32,
    active_node_id: Option<String>,
    active_class_type: Option<String>,
}

impl Default for WsStageTracker {
    fn default() -> Self {
        let initial = "Loading ROCm model weights into unified VRAM…".to_string();
        Self {
            stage_kind: ComfyStageKind::LoadingOrEncoding,
            stage_label: initial.clone(),
            last_detail: initial,
            last_step: 0,
            last_total_steps: 10,
            active_node_id: None,
            active_class_type: None,
        }
    }
}

/// The refine sampler of the two-stage HD graph (`workflows::wire_hd_two_stage_upscale`).
const HD_REFINE_SAMPLER_NODE: &str = "36";

fn describe_node_stage(class_type: Option<&str>, node_id: &str) -> (ComfyStageKind, &'static str) {
    match class_type {
        Some("SpectrumApplyMiniMaxH3") => (
            ComfyStageKind::LoadingOrEncoding,
            "Arming Spectrum step forecaster (faster sampling)…",
        ),
        Some("MinimaxH3LatentUpscaler3D") => (
            ComfyStageKind::SamplingSteps,
            "Upscaling the video latent to HD…",
        ),
        Some("SplitSigmas" | "ManualSigmas" | "LTXVSeparateAVLatent" | "LTXVConcatAVLatent") => (
            ComfyStageKind::SamplingSteps,
            "Preparing the HD refine pass…",
        ),
        Some("CheckpointLoaderSimple") => (
            ComfyStageKind::LoadingOrEncoding,
            "Loading the SAM 3.1 subject tracker…",
        ),
        Some("SAM3_VideoTrack" | "SAM3_TrackToMask") => (
            ComfyStageKind::LoadingOrEncoding,
            "Tracking the subject through the clip (SAM 3.1)…",
        ),
        Some("MVEx_SubjectCrop" | "NKDMaskOps" | "NKDMaskOpsLean" | "NKDAVLatent") => (
            ComfyStageKind::LoadingOrEncoding,
            "Cropping and masking the tracked subject…",
        ),
        Some("MVEx_SubjectUncrop") => (
            ComfyStageKind::PostProcessing,
            "Blending the new subject back into the original frames…",
        ),
        Some(
            "MiniMaxH3CropTo32" | "MiniMaxH3AVExtensionController" | "MiniMaxH3StartMaskedContext",
        ) => (
            ComfyStageKind::LoadingOrEncoding,
            "Holding the clip's last moments as context for the extension…",
        ),
        Some("MiniMaxH3StreamLiveExtensionAVToVHS") => (
            ComfyStageKind::PostProcessing,
            "Stitching the extension onto the clip (MP4 + audio)…",
        ),
        Some(
            "AUSBOSS_NODES_ImageCropRotatePad"
            | "AitrepreneurOutpaintPrepare"
            | "AitrepreneurOutpaintSourceImage"
            | "AitrepreneurOutpaintAnchor",
        ) => (
            ComfyStageKind::LoadingOrEncoding,
            "Padding the canvas around the original picture…",
        ),
        Some("AitrepreneurOutpaintDetailPass") => (
            ComfyStageKind::SamplingSteps,
            "Detailing the new areas at full resolution…",
        ),
        Some("AUSBOSS_NODES_StitchInpaint") => (
            ComfyStageKind::PostProcessing,
            "Blending the new areas around the original…",
        ),
        Some("MiniMaxH3PromptWeight") => (
            ComfyStageKind::LoadingOrEncoding,
            "Encoding prompt & visual references on GPU…",
        ),
        Some("PixelDriftFix") => (
            ComfyStageKind::PostProcessing,
            "Re-aligning the edit to the original pixels…",
        ),
        Some("UNETLoader") => (
            ComfyStageKind::LoadingOrEncoding,
            "Loading diffusion transformer weights into unified VRAM…",
        ),
        Some("CLIPLoader") => (
            ComfyStageKind::LoadingOrEncoding,
            "Loading multimodal text/vision encoder into unified VRAM…",
        ),
        Some("VAELoader") => (
            ComfyStageKind::LoadingOrEncoding,
            "Loading VAE decoder into unified VRAM…",
        ),
        Some("LoraLoaderModelOnly") => (
            ComfyStageKind::LoadingOrEncoding,
            "Applying ROCm LoRA adapter weights…",
        ),
        Some("LoadImage" | "ImageScale" | "GetImageSize") => (
            ComfyStageKind::LoadingOrEncoding,
            "Preparing reference image(s)…",
        ),
        Some("LoadAudio" | "MiniMaxH3AddGuide") => (
            ComfyStageKind::LoadingOrEncoding,
            "Anchoring song & lip-sync audio guide on GPU…",
        ),
        Some("VHS_LoadVideo" | "LoadVideo") => (
            ComfyStageKind::LoadingOrEncoding,
            "Decoding reference video clip frames (24fps)…",
        ),
        Some("DepthAnythingV2Preprocessor" | "MOSSImageControl") => (
            ComfyStageKind::LoadingOrEncoding,
            "Extracting depth structure control map…",
        ),
        Some(
            "CLIPTextEncode"
            | "MiniMaxH3ImageConditioning"
            | "MiniMaxH3ImageToVideo"
            | "MiniMaxH3ReferenceToVideo",
        ) => (
            ComfyStageKind::LoadingOrEncoding,
            "Encoding prompt & visual references on GPU…",
        ),
        Some("KSampler" | "SamplerCustomAdvanced") => (
            ComfyStageKind::SamplingSteps,
            "Running diffusion sampling steps on GPU…",
        ),
        Some("VAEDecode") => (
            ComfyStageKind::PostProcessing,
            "Decoding high-resolution latents (VAE)…",
        ),
        Some("VAEDecodeAudio") => (
            ComfyStageKind::PostProcessing,
            "Decoding synchronized audio track…",
        ),
        Some("SaveImage") => (
            ComfyStageKind::PostProcessing,
            "Saving high-resolution output image…",
        ),
        Some("VHS_VideoCombine") => (
            ComfyStageKind::PostProcessing,
            "Muxing 24fps H.264 video + audio MP4…",
        ),
        Some(_) => (
            ComfyStageKind::LoadingOrEncoding,
            "Preparing diffusion pipeline…",
        ),
        None => match node_id {
            "1" | "2" | "3" | "4" | "5" | "6" | "7" => (
                ComfyStageKind::LoadingOrEncoding,
                "Loading ROCm model weights into unified VRAM…",
            ),
            "10" => (
                ComfyStageKind::LoadingOrEncoding,
                "Encoding prompt & visual references on GPU…",
            ),
            "11" | "120" => (
                ComfyStageKind::LoadingOrEncoding,
                "Anchoring song & lip-sync audio guide on GPU…",
            ),
            "130" | "131" | "132" => (
                ComfyStageKind::LoadingOrEncoding,
                "Decoding reference video clip frames (24fps)…",
            ),
            "16" => (
                ComfyStageKind::LoadingOrEncoding,
                "Extracting depth structure control map…",
            ),
            "20" | "24" => (
                ComfyStageKind::SamplingSteps,
                "Running diffusion sampling steps on GPU…",
            ),
            "25" => (
                ComfyStageKind::PostProcessing,
                "Decoding high-resolution latents (VAE)…",
            ),
            "26" => (
                ComfyStageKind::PostProcessing,
                "Decoding synchronized audio track…",
            ),
            "90" => (
                ComfyStageKind::PostProcessing,
                "Encoding final output artifact…",
            ),
            _ => (
                ComfyStageKind::LoadingOrEncoding,
                "Executing pipeline stage…",
            ),
        },
    }
}

/// Returns `Ok(true)` when execution finished, `Err` on ComfyUI runtime error.
fn handle_ws_event<F>(
    ev: &Value,
    expected_prompt_id: &str,
    api_graph: &Value,
    default_steps: u32,
    state: &mut WsStageTracker,
    on_progress: &mut F,
) -> Result<bool>
where
    F: FnMut(ComfyProgressTick),
{
    let Some(ev_type) = ev.get("type").and_then(Value::as_str) else {
        return Ok(false);
    };
    let data = &ev["data"];

    // Ignore events belonging to a different prompt_id if specified
    if let Some(pid) = data.get("prompt_id").and_then(Value::as_str)
        && pid != expected_prompt_id
    {
        return Ok(false);
    }

    match ev_type {
        "progress" => {
            let val = data["value"].as_u64().unwrap_or(0) as u32;
            let max = data["max"].as_u64().unwrap_or(default_steps as u64).max(1) as u32;
            let node = data["node"]
                .as_str()
                .map(str::to_string)
                .or_else(|| state.active_node_id.clone());
            let class_type = node
                .as_deref()
                .and_then(|nid| api_graph.get(nid))
                .and_then(|n| n.get("class_type"))
                .and_then(Value::as_str)
                .or(state.active_class_type.as_deref());

            let (stage_kind, detail) = match class_type {
                Some("VHS_VideoCombine") => (
                    ComfyStageKind::PostProcessing,
                    format!("Muxing 24fps H.264 video + audio (frame {val}/{max})…"),
                ),
                Some("VAEDecode") => (
                    ComfyStageKind::PostProcessing,
                    format!("Decoding high-resolution latents ({val}/{max})…"),
                ),
                Some("VAEDecodeAudio") => (
                    ComfyStageKind::PostProcessing,
                    format!("Decoding synchronized audio track ({val}/{max})…"),
                ),
                _ => (
                    ComfyStageKind::SamplingSteps,
                    format!("Sampling step {val} of {max}"),
                ),
            };
            // Two-stage HD graphs sample twice (base pass `24`, HD refine `36`): report the
            // passes as two halves of one scale so the monotonic job percent keeps moving.
            let (val, max, detail) = match (
                stage_kind,
                node.as_deref(),
                api_graph.get(HD_REFINE_SAMPLER_NODE).is_some(),
            ) {
                (ComfyStageKind::SamplingSteps, Some("24"), true) => {
                    (val, max * 2, format!("Base pass step {val} of {max}"))
                }
                (ComfyStageKind::SamplingSteps, Some(HD_REFINE_SAMPLER_NODE), true) => (
                    max + val,
                    max * 2,
                    format!("Refining in HD — step {val} of {max}"),
                ),
                _ => (val, max, detail),
            };
            state.stage_kind = stage_kind;
            state.last_step = val;
            state.last_total_steps = max;
            state.last_detail = detail.clone();

            on_progress(ComfyProgressTick {
                stage_kind,
                step: val,
                total_steps: max,
                node_id: node,
                detail,
                preview_data_url: None,
            });
            Ok(false)
        }
        "executing" => {
            if data.get("node").map(Value::is_null).unwrap_or(false) {
                // ComfyUI signals prompt completion with `{"type": "executing", "data": {"node": null, "prompt_id": ...}}`
                return Ok(true);
            }
            if let Some(node_id) = data["node"].as_str() {
                let class_type = api_graph
                    .get(node_id)
                    .and_then(|n| n.get("class_type"))
                    .and_then(Value::as_str);
                let (stage_kind, stage_label) = describe_node_stage(class_type, node_id);
                state.stage_kind = stage_kind;
                state.stage_label = stage_label.to_string();
                state.last_detail = stage_label.to_string();
                state.active_node_id = Some(node_id.to_string());
                state.active_class_type = class_type.map(str::to_string);

                on_progress(ComfyProgressTick {
                    stage_kind,
                    step: 0,
                    total_steps: default_steps,
                    node_id: Some(node_id.to_string()),
                    detail: stage_label.to_string(),
                    preview_data_url: None,
                });
            }
            Ok(false)
        }
        "execution_success" => Ok(true),
        "execution_error" => {
            let msg = data["exception_message"]
                .as_str()
                .unwrap_or("unknown ComfyUI execution error");
            let node_type = data["node_type"].as_str().unwrap_or("node");
            bail!("ComfyUI {node_type} failed: {msg}");
        }
        _ => Ok(false),
    }
}

fn http_to_ws(http_url: &str) -> String {
    if let Some(rest) = http_url.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = http_url.strip_prefix("http://") {
        format!("ws://{rest}")
    } else {
        format!("ws://{http_url}")
    }
}

/// Decodes ComfyUI binary WebSocket preview frames (`BinaryEventTypes.PREVIEW_IMAGE = 1`
/// and `BinaryEventTypes.PREVIEW_IMAGE_WITH_METADATA = 4`) into a browser-ready `data:image/...;base64,...` URL.
pub fn parse_comfy_binary_preview(frame: &[u8]) -> Option<String> {
    if frame.len() <= 8 || frame.len() > 2 * 1024 * 1024 {
        return None;
    }
    let event_type = u32::from_be_bytes([frame[0], frame[1], frame[2], frame[3]]);
    match event_type {
        1 => {
            let img_type = u32::from_be_bytes([frame[4], frame[5], frame[6], frame[7]]);
            let img_bytes = &frame[8..];
            if img_bytes.is_empty() {
                return None;
            }
            let mime = match img_type {
                1 => "image/jpeg",
                2 => "image/png",
                _ => sniff_image_mime(img_bytes)?,
            };
            Some(format!("data:{mime};base64,{}", encode_base64(img_bytes)))
        }
        4 => {
            let meta_len = u32::from_be_bytes([frame[4], frame[5], frame[6], frame[7]]) as usize;
            let img_offset = 8usize.checked_add(meta_len)?;
            if img_offset >= frame.len() {
                return None;
            }
            let meta_json: Option<Value> = serde_json::from_slice(&frame[8..img_offset]).ok();
            let img_bytes = &frame[img_offset..];
            let mime = meta_json
                .as_ref()
                .and_then(|v| v.get("image_type"))
                .and_then(Value::as_str)
                .filter(|m| matches!(*m, "image/jpeg" | "image/png" | "image/webp"))
                .or_else(|| sniff_image_mime(img_bytes))?;
            Some(format!("data:{mime};base64,{}", encode_base64(img_bytes)))
        }
        _ => None,
    }
}

fn sniff_image_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = Vec::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;

        out.push(TABLE[((triple >> 18) & 0x3F) as usize]);
        out.push(TABLE[((triple >> 12) & 0x3F) as usize]);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3F) as usize]);
        } else {
            out.push(b'=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3F) as usize]);
        } else {
            out.push(b'=');
        }
    }
    String::from_utf8(out).expect("ascii base64")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflows::{WorkflowKind, WorkflowSpec, build_api_prompt};

    #[test]
    fn hd_two_stage_progress_spans_both_sampling_passes() {
        let graph = build_api_prompt(&WorkflowSpec {
            kind: WorkflowKind::MinimaxVideoT2VA,
            width: 960,
            height: 544,
            steps: 8,
            video_frames: 124,
            hd_upscale_to: Some((1344, 768)),
            ..Default::default()
        })
        .unwrap();
        let mut tracker = WsStageTracker::default();
        let mut ticks = Vec::new();
        let mut send = |ev: Value, ticks: &mut Vec<ComfyProgressTick>| {
            handle_ws_event(&ev, "p", &graph, 8, &mut tracker, &mut |t| ticks.push(t)).unwrap();
        };
        send(
            json!({"type": "progress", "data": {"prompt_id": "p", "node": "24", "value": 4, "max": 4}}),
            &mut ticks,
        );
        let base = ticks.last().unwrap();
        assert_eq!((base.step, base.total_steps), (4, 8));
        assert!(base.detail.starts_with("Base pass"));

        send(
            json!({"type": "executing", "data": {"prompt_id": "p", "node": "32"}}),
            &mut ticks,
        );
        assert!(ticks.last().unwrap().detail.contains("Upscaling"));
        assert_eq!(
            ticks.last().unwrap().stage_kind,
            ComfyStageKind::SamplingSteps
        );

        send(
            json!({"type": "progress", "data": {"prompt_id": "p", "node": "36", "value": 2, "max": 5}}),
            &mut ticks,
        );
        let refine = ticks.last().unwrap();
        assert_eq!((refine.step, refine.total_steps), (7, 10));
        assert!(refine.detail.contains("Refining in HD"));
    }

    #[test]
    fn ws_events_map_class_types_and_keep_vhs_mux_in_post_processing() {
        let spec = WorkflowSpec {
            kind: WorkflowKind::MinimaxVideoFL2VA,
            prompt: "cinematic portrait motion".to_string(),
            negative_prompt: String::new(),
            width: 768,
            height: 1344,
            seed: 42,
            steps: 10,
            uploaded_images: vec!["ref0.png".to_string()],
            uploaded_videos: vec![],
            uploaded_audio: None,
            video_frames: 124,
            filename_prefix: "frank_test".to_string(),
            ..Default::default()
        };
        let graph = build_api_prompt(&spec).expect("build api prompt");
        let mut tracker = WsStageTracker::default();
        let mut ticks = Vec::new();

        // Node 1: UNETLoader
        handle_ws_event(
            &json!({"type": "executing", "data": {"node": "1", "prompt_id": "p1"}}),
            "p1",
            &graph,
            10,
            &mut tracker,
            &mut |t| ticks.push(t),
        )
        .unwrap();
        assert_eq!(
            ticks.last().unwrap().stage_kind,
            ComfyStageKind::LoadingOrEncoding
        );
        assert!(
            ticks
                .last()
                .unwrap()
                .detail
                .contains("diffusion transformer")
        );

        // Node 21 in minimax_video_fl2va is BasicGuider (must NOT be mislabeled as VAE decode)
        handle_ws_event(
            &json!({"type": "executing", "data": {"node": "21", "prompt_id": "p1"}}),
            "p1",
            &graph,
            10,
            &mut tracker,
            &mut |t| ticks.push(t),
        )
        .unwrap();
        assert_eq!(
            ticks.last().unwrap().stage_kind,
            ComfyStageKind::LoadingOrEncoding
        );
        assert!(!ticks.last().unwrap().detail.contains("VAE"));

        // Node 24: SamplerCustomAdvanced + progress tick
        handle_ws_event(
            &json!({"type": "executing", "data": {"node": "24", "prompt_id": "p1"}}),
            "p1",
            &graph,
            10,
            &mut tracker,
            &mut |t| ticks.push(t),
        )
        .unwrap();
        handle_ws_event(
            &json!({"type": "progress", "data": {"value": 6, "max": 10, "node": "24", "prompt_id": "p1"}}),
            "p1",
            &graph,
            10,
            &mut tracker,
            &mut |t| ticks.push(t),
        )
        .unwrap();
        assert_eq!(
            ticks.last().unwrap().stage_kind,
            ComfyStageKind::SamplingSteps
        );
        assert_eq!(ticks.last().unwrap().detail, "Sampling step 6 of 10");

        // Node 90: VHS_VideoCombine frame progress must stay PostProcessing, not reset to SamplingSteps
        handle_ws_event(
            &json!({"type": "executing", "data": {"node": "90", "prompt_id": "p1"}}),
            "p1",
            &graph,
            10,
            &mut tracker,
            &mut |t| ticks.push(t),
        )
        .unwrap();
        handle_ws_event(
            &json!({"type": "progress", "data": {"value": 48, "max": 124, "prompt_id": "p1"}}),
            "p1",
            &graph,
            10,
            &mut tracker,
            &mut |t| ticks.push(t),
        )
        .unwrap();
        assert_eq!(
            ticks.last().unwrap().stage_kind,
            ComfyStageKind::PostProcessing
        );
        assert_eq!(
            ticks.last().unwrap().detail,
            "Muxing 24fps H.264 video + audio (frame 48/124)…"
        );
    }

    #[test]
    fn activity_aware_timeout_extends_while_active_and_caps_at_triple_ceiling() {
        let t0 = tokio::time::Instant::now();
        let timeout = Duration::from_secs(1800);

        // Cold load took 25m, then GPU activity bumped `last_activity` at 29m -> NOT timed out at 35m!
        let last_act = t0 + Duration::from_secs(29 * 60);
        let at_35m = t0 + Duration::from_secs(35 * 60);
        assert!(!has_timed_out_from_inactivity(
            t0, last_act, at_35m, timeout
        ));

        // 31m of total silence since last activity -> timed out
        let at_61m = last_act + Duration::from_secs(1801);
        assert!(has_timed_out_from_inactivity(t0, last_act, at_61m, timeout));

        // Hard 3x ceiling (90m) triggers even if activity kept firing
        let at_91m = t0 + Duration::from_secs(91 * 60);
        let recent_act = t0 + Duration::from_secs(90 * 60);
        assert!(has_timed_out_from_inactivity(
            t0, recent_act, at_91m, timeout
        ));
    }

    #[test]
    fn binary_preview_decodes_event_1_and_event_4_and_rejects_invalid() {
        // Event 1, image_type 1 (JPEG)
        let mut jpeg_frame = Vec::new();
        jpeg_frame.extend_from_slice(&1u32.to_be_bytes());
        jpeg_frame.extend_from_slice(&1u32.to_be_bytes());
        jpeg_frame.extend_from_slice(&[0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10]);
        let url1 = parse_comfy_binary_preview(&jpeg_frame).expect("event 1 jpeg");
        assert!(url1.starts_with("data:image/jpeg;base64,/9j/4AAQ"));

        // Event 1, image_type 2 (PNG)
        let mut png_frame = Vec::new();
        png_frame.extend_from_slice(&1u32.to_be_bytes());
        png_frame.extend_from_slice(&2u32.to_be_bytes());
        png_frame.extend_from_slice(b"\x89PNG\r\n\x1a\n\x00");
        let url2 = parse_comfy_binary_preview(&png_frame).expect("event 1 png");
        assert!(url2.starts_with("data:image/png;base64,iVBORw0KGgoA"));

        // Event 4 (PREVIEW_IMAGE_WITH_METADATA)
        let meta = br#"{"image_type":"image/png","prompt_id":"p1"}"#;
        let mut meta_frame = Vec::new();
        meta_frame.extend_from_slice(&4u32.to_be_bytes());
        meta_frame.extend_from_slice(&(meta.len() as u32).to_be_bytes());
        meta_frame.extend_from_slice(meta);
        meta_frame.extend_from_slice(b"\x89PNG\r\n\x1a\nXYZ");
        let url4 = parse_comfy_binary_preview(&meta_frame).expect("event 4 png");
        assert!(url4.starts_with("data:image/png;base64,"));

        // Rejects empty/short or unknown event types
        assert!(parse_comfy_binary_preview(&[0, 0, 0, 1]).is_none());
        assert!(parse_comfy_binary_preview(&[0, 0, 0, 3, 0, 0, 0, 1, 65]).is_none());
    }
}
