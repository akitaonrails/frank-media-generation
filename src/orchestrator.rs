use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, RwLock},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::{Mutex, watch};
use tracing::{error, info, warn};
use uuid::Uuid;

use crate::{
    comfy::ComfyClient,
    config::{AppConfig, BackendMode, StackKind},
    db::{AssistantCompletion, Db, MediaAsset, NewGenerationTurn},
    director::{AiDirector, AspectPreset, DirectorInput, RequestedMode},
    docker_ctl::{DockerController, VramReading, read_amd_vram},
    mock_backend::run_mock_generation,
    workflows::WorkflowSpec,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobPhase {
    Queued,
    Routing,
    StartingGpu,
    UploadingRefs,
    Sampling,
    Saving,
    Completed,
    Failed,
}

impl JobPhase {
    pub fn is_terminal(&self) -> bool {
        matches!(self, Self::Completed | Self::Failed)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobSnapshot {
    pub job_id: String,
    pub thread_id: String,
    pub assistant_message_id: String,
    pub phase: JobPhase,
    pub detail: String,
    pub step: u32,
    pub total_steps: u32,
    pub percent: u32,
    pub workflow_label: Option<String>,
    pub stack_name: Option<String>,
    pub director_notes: Option<String>,
    pub error: Option<String>,
    pub output_asset: Option<MediaAsset>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GpuStatusSnapshot {
    pub backend_mode: BackendMode,
    pub active_stack: Option<StackKind>,
    pub busy_job_id: Option<String>,
    pub status_text: String,
    pub idle_remaining_secs: Option<u64>,
    pub vram: VramReading,
}

#[derive(Debug, Clone)]
pub struct SubmitGenerationRequest {
    pub thread_id: String,
    pub prompt: String,
    pub mode: RequestedMode,
    pub aspect: AspectPreset,
    pub duration_secs: Option<f64>,
    pub reference_asset_ids: Vec<String>,
    pub explicit_seed: Option<u64>,
}

struct ActiveRuntimeState {
    active_stack: Option<StackKind>,
    last_activity: Option<Instant>,
    busy_job_id: Option<String>,
}

pub struct MediaOrchestrator {
    pub cfg: AppConfig,
    pub db: Db,
    director: AiDirector,
    comfy: ComfyClient,
    docker: DockerController,
    /// Single-flight GPU lock: ensures at most ONE heavy ROCm generation or stack switch runs at a time.
    gpu_lock: Mutex<()>,
    runtime_state: Mutex<ActiveRuntimeState>,
    gpu_tx: watch::Sender<GpuStatusSnapshot>,
    jobs: RwLock<HashMap<String, watch::Sender<JobSnapshot>>>,
}

impl MediaOrchestrator {
    pub fn new(cfg: AppConfig, db: Db) -> Arc<Self> {
        let docker = DockerController::new(cfg.docker_sock.clone());
        let initial_vram = read_amd_vram();
        let initial_gpu = GpuStatusSnapshot {
            backend_mode: cfg.backend_mode,
            active_stack: None,
            busy_job_id: None,
            status_text: if cfg.backend_mode == BackendMode::Mock {
                "Mock Engine Ready".to_string()
            } else {
                "GPU Idle • Baseline VRAM".to_string()
            },
            idle_remaining_secs: None,
            vram: initial_vram,
        };
        let (gpu_tx, _) = watch::channel(initial_gpu);

        let orch = Arc::new(Self {
            cfg,
            db,
            director: AiDirector::new(),
            comfy: ComfyClient::new(),
            docker,
            gpu_lock: Mutex::new(()),
            runtime_state: Mutex::new(ActiveRuntimeState {
                active_stack: None,
                last_activity: None,
                busy_job_id: None,
            }),
            gpu_tx,
            jobs: RwLock::new(HashMap::new()),
        });

        Self::spawn_watchdog(Arc::clone(&orch));
        orch
    }

    pub fn subscribe_gpu(&self) -> watch::Receiver<GpuStatusSnapshot> {
        self.gpu_tx.subscribe()
    }

    pub fn current_gpu_status(&self) -> GpuStatusSnapshot {
        self.gpu_tx.borrow().clone()
    }

    pub fn subscribe_job(&self, job_id: &str) -> Option<watch::Receiver<JobSnapshot>> {
        self.jobs
            .read()
            .expect("jobs lock")
            .get(job_id)
            .map(|tx| tx.subscribe())
    }

    pub async fn enqueue_generation(
        self: &Arc<Self>,
        req: SubmitGenerationRequest,
    ) -> Result<(String, String)> {
        let job_id = Uuid::new_v4().to_string();
        let turn = NewGenerationTurn {
            thread_id: req.thread_id.clone(),
            prompt: req.prompt.clone(),
            mode_requested: req.mode.as_str().to_string(),
            aspect_requested: req.aspect.as_str().to_string(),
            duration_secs: req.duration_secs,
            reference_asset_ids: req.reference_asset_ids.clone(),
            job_id: job_id.clone(),
        };

        // Snapshot latest thread image BEFORE creating the new queued turn
        let latest_thread_image = self.db.latest_thread_image_asset(&req.thread_id)?;
        let turns = self.db.create_generation_turn(&turn)?;

        let init_snap = JobSnapshot {
            job_id: job_id.clone(),
            thread_id: req.thread_id.clone(),
            assistant_message_id: turns.assistant_message_id.clone(),
            phase: JobPhase::Queued,
            detail: "Queued for Strix Halo GPU…".to_string(),
            step: 0,
            total_steps: 10,
            percent: 2,
            workflow_label: None,
            stack_name: None,
            director_notes: None,
            error: None,
            output_asset: None,
        };

        let (job_tx, _) = watch::channel(init_snap);
        self.jobs
            .write()
            .expect("jobs lock")
            .insert(job_id.clone(), job_tx.clone());

        let this = Arc::clone(self);
        let jid = job_id.clone();
        let assistant_id = turns.assistant_message_id.clone();

        tokio::spawn(async move {
            if let Err(err) = this
                .run_job(
                    jid.clone(),
                    assistant_id.clone(),
                    req,
                    latest_thread_image,
                    job_tx.clone(),
                )
                .await
            {
                let msg = format!("{err:#}");
                error!("Generation job {jid} failed: {msg}");
                let _ = this.db.fail_assistant_message(&assistant_id, &msg);
                job_tx.send_modify(|s| {
                    s.phase = JobPhase::Failed;
                    s.detail = "Generation failed".to_string();
                    s.error = Some(msg);
                });
            }
            this.finish_job_accounting(&jid).await;
        });

        Ok((job_id, turns.assistant_message_id))
    }

    pub async fn free_gpu_now(&self) -> Result<String> {
        let _guard = self.gpu_lock.lock().await;

        if self.cfg.backend_mode == BackendMode::Mock {
            let mut st = self.runtime_state.lock().await;
            st.active_stack = None;
            st.last_activity = None;
            drop(st);
            self.refresh_gpu_snapshot("Mock GPU Freed").await;
            return Ok("Mock GPU memory cleared.".to_string());
        }

        for stack in StackKind::ALL {
            let url = self.cfg.base_url_for(stack);
            let _ = self.comfy.free_memory(url).await;
            if self.cfg.manage_containers
                && let Err(e) = self.docker.stop_if_running(stack).await
            {
                warn!("stop_if_running({}) warning: {e}", stack.container_name());
            }
        }

        {
            let mut st = self.runtime_state.lock().await;
            st.active_stack = None;
            st.last_activity = None;
        }
        self.refresh_gpu_snapshot("GPU Idle • Unified VRAM Freed")
            .await;
        Ok("Stopped active ComfyUI containers and released unified VRAM.".to_string())
    }

    async fn run_job(
        &self,
        job_id: String,
        assistant_msg_id: String,
        req: SubmitGenerationRequest,
        latest_thread_image: Option<MediaAsset>,
        job_tx: watch::Sender<JobSnapshot>,
    ) -> Result<()> {
        let started_at = Instant::now();

        // Acquire single-flight GPU lock
        let _gpu_guard = self.gpu_lock.lock().await;

        {
            let mut st = self.runtime_state.lock().await;
            st.busy_job_id = Some(job_id.clone());
        }

        // 1. AI Director planning
        job_tx.send_modify(|s| {
            s.phase = JobPhase::Routing;
            s.detail = "AI Director selecting optimal pipeline & aspect ratio…".to_string();
            s.percent = 6;
        });

        let explicit_refs = self.db.get_assets_ordered(&req.reference_asset_ids)?;
        let plan = self
            .director
            .plan(
                &self.cfg,
                &DirectorInput {
                    raw_prompt: req.prompt.clone(),
                    mode: req.mode,
                    aspect: req.aspect,
                    requested_duration_secs: req.duration_secs,
                    explicit_refs,
                    latest_thread_image,
                    explicit_seed: req.explicit_seed,
                },
            )
            .await;

        let target_stack = plan.workflow.stack();
        self.db.update_assistant_running(
            &assistant_msg_id,
            plan.workflow.as_str(),
            target_stack.slug(),
            &plan.final_prompt,
            &plan.notes,
        )?;

        job_tx.send_modify(|s| {
            s.total_steps = plan.steps;
            s.workflow_label = Some(plan.workflow.label().to_string());
            s.stack_name = Some(target_stack.display_name().to_string());
            s.director_notes = Some(plan.notes.clone());
            s.percent = 10;
        });

        // 2. Execute against either Mock backend or Real ROCm ComfyUI backend
        let generated = if self.cfg.backend_mode == BackendMode::Mock {
            {
                let mut st = self.runtime_state.lock().await;
                st.active_stack = Some(target_stack);
                st.last_activity = Some(Instant::now());
            }
            self.refresh_gpu_snapshot(&format!("Running {} (Mock)", target_stack.display_name()))
                .await;

            let mock_uploads: Vec<String> = plan
                .effective_refs
                .iter()
                .map(|a| a.original_name.clone())
                .collect();
            let spec = WorkflowSpec {
                kind: plan.workflow,
                prompt: plan.final_prompt.clone(),
                negative_prompt: plan.negative_prompt.clone(),
                width: plan.width,
                height: plan.height,
                seed: plan.seed,
                steps: plan.steps,
                uploaded_images: mock_uploads,
                video_frames: plan.video_frames,
                filename_prefix: format!("frank_{}", &job_id[..8]),
            };

            run_mock_generation(&spec, |step, total, detail| {
                let pct = 15 + ((step * 78) / total.max(1));
                job_tx.send_modify(|s| {
                    s.phase = JobPhase::Sampling;
                    s.step = step;
                    s.total_steps = total;
                    s.percent = pct.min(95);
                    s.detail = detail.to_string();
                });
            })
            .await?
        } else {
            self.ensure_exclusive_rocm_stack(target_stack, &job_tx)
                .await?;

            let base_url = self.cfg.base_url_for(target_stack);

            // Upload reference images if any
            let mut uploaded_filenames = Vec::with_capacity(plan.effective_refs.len());
            if !plan.effective_refs.is_empty() {
                job_tx.send_modify(|s| {
                    s.phase = JobPhase::UploadingRefs;
                    s.detail = format!(
                        "Uploading {} reference image(s) to {}…",
                        plan.effective_refs.len(),
                        target_stack.display_name()
                    );
                    s.percent = 20;
                });

                for (idx, asset) in plan.effective_refs.iter().enumerate() {
                    let disk_path = self.cfg.media_dir.join(&asset.rel_path);
                    let ext = PathBuf::from(&asset.rel_path)
                        .extension()
                        .and_then(|e| e.to_str())
                        .unwrap_or("png")
                        .to_string();
                    let upload_name = format!("frank_ref_{}_{idx}.{ext}", &asset.sha256[..12]);
                    let remote_name = self
                        .comfy
                        .upload_image(base_url, &disk_path, &upload_name)
                        .await?;
                    uploaded_filenames.push(remote_name);
                }
            }

            let spec = WorkflowSpec {
                kind: plan.workflow,
                prompt: plan.final_prompt.clone(),
                negative_prompt: plan.negative_prompt.clone(),
                width: plan.width,
                height: plan.height,
                seed: plan.seed,
                steps: plan.steps,
                uploaded_images: uploaded_filenames,
                video_frames: plan.video_frames,
                filename_prefix: format!("frank_{}", &job_id[..8]),
            };

            job_tx.send_modify(|s| {
                s.phase = JobPhase::Sampling;
                s.detail = format!("Submitting workflow to {}…", target_stack.display_name());
                s.percent = 24;
            });

            self.comfy
                .execute_workflow(
                    base_url,
                    &spec,
                    Duration::from_secs(self.cfg.generation_timeout_secs),
                    |tick| {
                        let pct = if tick.step > 0 {
                            25 + ((tick.step * 68) / tick.total_steps.max(1))
                        } else {
                            job_tx.borrow().percent.max(25)
                        };
                        job_tx.send_modify(|s| {
                            s.phase = JobPhase::Sampling;
                            if tick.step > 0 {
                                s.step = tick.step;
                                s.total_steps = tick.total_steps;
                            }
                            s.percent = pct.min(95);
                            s.detail = tick.detail;
                        });
                    },
                )
                .await?
        };

        // 3. Persist generated artifact onto MEDIA_DIR & record in SQLite
        job_tx.send_modify(|s| {
            s.phase = JobPhase::Saving;
            s.detail = "Saving output media…".to_string();
            s.percent = 97;
        });

        let saved_asset = self
            .save_generated_asset(
                &generated.bytes,
                &generated.mime_type,
                &generated.filename,
                plan.workflow.is_video(),
                plan.duration_secs,
            )
            .await?;

        let elapsed_ms = started_at.elapsed().as_millis() as i64;
        self.db.complete_assistant_message(&AssistantCompletion {
            assistant_message_id: assistant_msg_id.clone(),
            enhanced_prompt: plan.final_prompt,
            workflow_used: plan.workflow.as_str().to_string(),
            stack_used: target_stack.slug().to_string(),
            director_notes: plan.notes.clone(),
            output_asset_id: saved_asset.id.clone(),
            seed: plan.seed,
            steps: plan.steps,
            elapsed_ms,
        })?;

        job_tx.send_modify(|s| {
            s.phase = JobPhase::Completed;
            s.step = s.total_steps;
            s.percent = 100;
            s.detail = format!("Completed in {:.1}s", (elapsed_ms as f64) / 1000.0);
            s.output_asset = Some(saved_asset);
        });

        Ok(())
    }

    async fn ensure_exclusive_rocm_stack(
        &self,
        target: StackKind,
        job_tx: &watch::Sender<JobSnapshot>,
    ) -> Result<()> {
        let base_url = self.cfg.base_url_for(target);

        // Stop any OTHER running ComfyUI container first so 64 GB unified memory is never double-booked
        for other in StackKind::ALL {
            if other == target {
                continue;
            }
            let other_url = self.cfg.base_url_for(other);
            if self.comfy.is_ready(other_url).await {
                job_tx.send_modify(|s| {
                    s.phase = JobPhase::StartingGpu;
                    s.detail = format!(
                        "Unloading {} to free unified VRAM for {}…",
                        other.display_name(),
                        target.display_name()
                    );
                    s.percent = 12;
                });
                let _ = self.comfy.free_memory(other_url).await;
            }
            if self.cfg.manage_containers && self.docker.socket_exists() {
                let _ = self.docker.stop_if_running(other).await;
            }
        }

        // Also ask llama-swap (if configured) to unload any idle LLM before booting a ~46-52 GB stack
        if let Some(ref llama_url) = self.cfg.llama_swap_url {
            let unload = format!("{}/unload", llama_url.trim_end_matches('/'));
            let _ = reqwest::Client::new()
                .get(&unload)
                .timeout(Duration::from_secs(5))
                .send()
                .await;
        }

        if !self.comfy.is_ready(base_url).await {
            job_tx.send_modify(|s| {
                s.phase = JobPhase::StartingGpu;
                s.detail = format!("Starting {} ROCm container…", target.display_name());
                s.percent = 14;
            });
            self.refresh_gpu_snapshot(&format!("Booting {}…", target.display_name()))
                .await;

            if self.cfg.manage_containers {
                if !self.docker.socket_exists() {
                    bail!(
                        "{} is not reachable at {} and Docker socket {} is not mounted",
                        target.display_name(),
                        base_url,
                        self.docker_sock_display()
                    );
                }
                self.docker.ensure_started(&self.cfg, target).await?;
            }

            let deadline =
                Instant::now() + Duration::from_secs(self.cfg.startup_timeout_secs.max(30));
            while !self.comfy.is_ready(base_url).await {
                if Instant::now() >= deadline {
                    bail!(
                        "Timed out waiting for {} at {} after {}s",
                        target.display_name(),
                        base_url,
                        self.cfg.startup_timeout_secs
                    );
                }
                if self.cfg.manage_containers
                    && let Some(log_line) = self.docker.latest_status_log(target).await
                {
                    job_tx.send_modify(|s| {
                        s.phase = JobPhase::StartingGpu;
                        s.detail = format!("{}: {log_line}", target.display_name());
                    });
                }
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        }

        {
            let mut st = self.runtime_state.lock().await;
            st.active_stack = Some(target);
            st.last_activity = Some(Instant::now());
        }
        self.refresh_gpu_snapshot(&format!("{} Active", target.display_name()))
            .await;
        Ok(())
    }

    async fn save_generated_asset(
        &self,
        bytes: &[u8],
        mime_type: &str,
        remote_filename: &str,
        is_video: bool,
        duration_secs: Option<f64>,
    ) -> Result<MediaAsset> {
        let outputs_dir = self.cfg.media_dir.join("outputs");
        tokio::fs::create_dir_all(&outputs_dir).await?;

        let ext = if is_video || mime_type == "video/mp4" {
            "mp4"
        } else if mime_type == "image/webp" {
            "webp"
        } else if mime_type == "image/jpeg" {
            "jpg"
        } else {
            "png"
        };

        let asset_id = Uuid::new_v4().to_string();
        let filename = format!("{asset_id}.{ext}");
        let rel_path = format!("outputs/{filename}");
        let full_path = self.cfg.media_dir.join(&rel_path);

        tokio::fs::write(&full_path, bytes)
            .await
            .with_context(|| format!("failed writing generated output {}", full_path.display()))?;

        let mut hasher = Sha256::new();
        hasher.update(bytes);
        let sha256 = format!("{:x}", hasher.finalize());

        let (width, height) = if !is_video {
            image::load_from_memory(bytes)
                .map(|img| (img.width(), img.height()))
                .unwrap_or((0, 0))
        } else {
            (1344, 768)
        };

        let asset = MediaAsset {
            id: asset_id,
            kind: if is_video {
                "generated_video".to_string()
            } else {
                "generated_image".to_string()
            },
            rel_path,
            mime_type: mime_type.to_string(),
            original_name: remote_filename.to_string(),
            width,
            height,
            duration_secs,
            byte_size: bytes.len() as u64,
            sha256,
            created_at: Utc::now().to_rfc3339(),
        };
        self.db.insert_asset(&asset)?;
        Ok(asset)
    }

    async fn finish_job_accounting(&self, job_id: &str) {
        let active_name = {
            let mut st = self.runtime_state.lock().await;
            if st.busy_job_id.as_deref() == Some(job_id) {
                st.busy_job_id = None;
            }
            st.last_activity = Some(Instant::now());
            st.active_stack
        };
        let label = match active_name {
            Some(stack) => format!("{} Warm (Idle TTL)", stack.display_name()),
            None => "GPU Idle".to_string(),
        };
        self.refresh_gpu_snapshot(&label).await;
    }

    async fn refresh_gpu_snapshot(&self, status_override: &str) {
        let vram = read_amd_vram();
        let st = self.runtime_state.lock().await;
        let idle_remaining_secs = match (st.active_stack, st.busy_job_id.as_ref(), st.last_activity)
        {
            (Some(_), None, Some(last)) => {
                let elapsed = last.elapsed().as_secs();
                Some(self.cfg.idle_ttl_secs.saturating_sub(elapsed))
            }
            _ => None,
        };
        let snap = GpuStatusSnapshot {
            backend_mode: self.cfg.backend_mode,
            active_stack: st.active_stack,
            busy_job_id: st.busy_job_id.clone(),
            status_text: status_override.to_string(),
            idle_remaining_secs,
            vram,
        };
        drop(st);
        let _ = self.gpu_tx.send(snap);
    }

    fn docker_sock_display(&self) -> String {
        self.cfg.docker_sock.display().to_string()
    }

    fn spawn_watchdog(orch: Arc<Self>) {
        tokio::spawn(async move {
            // Initial probe if a ComfyUI container was already left running on boot
            if orch.cfg.backend_mode == BackendMode::ComfyUi
                && let Some(running) = orch.docker.detect_running_stack().await
            {
                let mut st = orch.runtime_state.lock().await;
                st.active_stack = Some(running);
                st.last_activity = Some(Instant::now());
                drop(st);
            }

            let mut ticker = tokio::time::interval(Duration::from_secs(5));
            loop {
                ticker.tick().await;

                let should_unload = {
                    let st = orch.runtime_state.lock().await;
                    match (st.active_stack, st.busy_job_id.as_ref(), st.last_activity) {
                        (Some(stack), None, Some(last))
                            if last.elapsed().as_secs() >= orch.cfg.idle_ttl_secs =>
                        {
                            Some(stack)
                        }
                        _ => None,
                    }
                };

                if let Some(stack) = should_unload {
                    info!(
                        "Idle TTL ({}s) expired for {}; automatically freeing unified VRAM",
                        orch.cfg.idle_ttl_secs,
                        stack.display_name()
                    );
                    let _ = orch.free_gpu_now().await;
                    continue;
                }

                // Prune finished job channels older than 100 entries so memory stays bounded
                {
                    let mut jobs = orch.jobs.write().expect("jobs lock");
                    if jobs.len() > 128 {
                        jobs.retain(|_, tx| !tx.borrow().phase.is_terminal());
                    }
                }

                let current_text = orch.gpu_tx.borrow().status_text.clone();
                orch.refresh_gpu_snapshot(&current_text).await;
            }
        });
    }
}
