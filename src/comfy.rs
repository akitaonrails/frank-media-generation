use std::{path::Path, time::Duration};

use anyhow::{Context, Result, bail};
use futures_util::StreamExt;
use reqwest::multipart::{Form, Part};
use serde_json::{Value, json};
use tokio::fs;
use tokio_tungstenite::{connect_async, tungstenite::Message};
use tracing::debug;
use uuid::Uuid;

use crate::workflows::{WorkflowKind, WorkflowSpec, build_api_prompt};

#[derive(Debug, Clone)]
pub struct ComfyProgressTick {
    pub step: u32,
    pub total_steps: u32,
    pub node_id: Option<String>,
    pub detail: String,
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

    pub async fn upload_image(
        &self,
        base_url: &str,
        file_path: &Path,
        upload_filename: &str,
    ) -> Result<String> {
        let bytes = fs::read(file_path)
            .await
            .with_context(|| format!("failed reading ref image {}", file_path.display()))?;

        let mime = if upload_filename.ends_with(".webp") {
            "image/webp"
        } else if upload_filename.ends_with(".jpg") || upload_filename.ends_with(".jpeg") {
            "image/jpeg"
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
        timeout: Duration,
        mut on_progress: F,
    ) -> Result<ComfyGeneratedFile>
    where
        F: FnMut(ComfyProgressTick) + Send,
    {
        let base = base_url.trim_end_matches('/');
        let client_id = Uuid::new_v4().to_string();
        let api_graph = build_api_prompt(spec)?;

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

        let deadline = tokio::time::Instant::now() + timeout;
        let mut poll_interval = tokio::time::interval(Duration::from_secs(2));
        poll_interval.tick().await; // consume immediate tick

        loop {
            if tokio::time::Instant::now() >= deadline {
                bail!(
                    "ComfyUI generation timed out after {}s (prompt_id={prompt_id})",
                    timeout.as_secs()
                );
            }

            if let Some(ref mut ws) = ws_stream {
                tokio::select! {
                    maybe_msg = ws.next() => {
                        match maybe_msg {
                            Some(Ok(Message::Text(txt))) => {
                                if let Ok(ev) = serde_json::from_str::<Value>(&txt)
                                    && handle_ws_event(&ev, &prompt_id, spec.steps, &mut on_progress)? {
                                        break;
                                    }
                            }
                            Some(Ok(_)) => {}
                            Some(Err(_)) | None => {
                                ws_stream = None;
                            }
                        }
                    }
                    _ = poll_interval.tick() => {
                        if self.try_fetch_history_entry(base, &prompt_id).await?.is_some() {
                            break;
                        }
                    }
                }
            } else {
                poll_interval.tick().await;
                if self
                    .try_fetch_history_entry(base, &prompt_id)
                    .await?
                    .is_some()
                {
                    break;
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

/// Returns `Ok(true)` when execution finished, `Err` on ComfyUI runtime error.
fn handle_ws_event<F>(
    ev: &Value,
    expected_prompt_id: &str,
    default_steps: u32,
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
            let node = data["node"].as_str().map(str::to_string);
            on_progress(ComfyProgressTick {
                step: val,
                total_steps: max,
                node_id: node,
                detail: format!("Sampling step {val} of {max}"),
            });
            Ok(false)
        }
        "executing" => {
            if data.get("node").map(Value::is_null).unwrap_or(false) {
                // ComfyUI signals prompt completion with `{"type": "executing", "data": {"node": null, "prompt_id": ...}}`
                return Ok(true);
            }
            if let Some(node_id) = data["node"].as_str() {
                let stage = match node_id {
                    "1" | "2" | "3" | "4" | "5" | "6" | "7" => {
                        "Loading ROCm model weights into unified VRAM…"
                    }
                    "10" => "Encoding multimodal prompt & visual references…",
                    "16" => "Extracting depth structure map…",
                    "20" | "24" => "Running diffusion transformer steps…",
                    "21" | "25" => "Decoding high-resolution latents (VAE)…",
                    "26" => "Decoding synchronized audio track…",
                    "90" => "Encoding final output artifact…",
                    _ => "Executing pipeline stage…",
                };
                on_progress(ComfyProgressTick {
                    step: 0,
                    total_steps: default_steps,
                    node_id: Some(node_id.to_string()),
                    detail: stage.to_string(),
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
