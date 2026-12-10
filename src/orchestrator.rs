use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, RwLock},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::{Mutex, Notify, watch};
use tracing::{error, info, warn};
use uuid::Uuid;

use crate::{
    comfy::{ComfyClient, ComfyStageKind, JobCanceledError, is_job_canceled},
    config::{AppConfig, BackendMode, StackKind},
    db::{AssistantCompletion, Db, MediaAsset, NewGenerationTurn},
    director::{
        AiDirector, AspectPreset, DirectorInput, DirectorPlan, PlanRecord, RequestedMode,
        VideoPairMode, plan_extend, plan_hd_upgrade,
    },
    docker_ctl::{DockerController, VramReading, read_amd_vram},
    mock_backend::run_mock_generation,
    workflows::{UploadedRefVideo, WorkflowKind, WorkflowSpec},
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
    Canceled,
    Failed,
}

impl JobPhase {
    pub fn is_terminal(&self) -> bool {
        matches!(self, Self::Completed | Self::Canceled | Self::Failed)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueueItemSummary {
    pub job_id: String,
    pub thread_id: String,
    pub prompt_preview: String,
    pub kind_label: String,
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
    pub preview_data_url: Option<String>,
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
    pub queued_jobs: Vec<QueueItemSummary>,
}

#[derive(Debug, Clone)]
pub struct SubmitGenerationRequest {
    pub thread_id: String,
    pub prompt: String,
    pub mode: RequestedMode,
    pub aspect: AspectPreset,
    pub duration_secs: Option<f64>,
    pub reference_asset_ids: Vec<String>,
    pub reference_video_asset_ids: Vec<String>,
    pub highlight_guide_asset_id: Option<String>,
    pub audio_guide_asset_id: Option<String>,
    pub explicit_seed: Option<u64>,
    pub video_pair_mode: VideoPairMode,
    pub followup: FollowupAction,
}

/// One-click actions on a finished video card that re-use a recorded plan instead of
/// asking the director for a fresh one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum FollowupAction {
    #[default]
    None,
    /// Re-run the source clip's plan as a two-stage 540p → HD latent upscale (same seed).
    UpgradeHd { source_video_asset_id: String },
    /// Continue the source clip (motion + audio) for a few more seconds; the request prompt
    /// describes what happens next and its reference images act as identity references.
    Extend { source_video_asset_id: String },
}

impl FollowupAction {
    pub fn source_video_asset_id(&self) -> Option<&str> {
        match self {
            Self::None => None,
            Self::UpgradeHd {
                source_video_asset_id,
            }
            | Self::Extend {
                source_video_asset_id,
            } => Some(source_video_asset_id),
        }
    }
}

struct ActiveRuntimeState {
    active_stack: Option<StackKind>,
    last_activity: Option<Instant>,
    busy_job_id: Option<String>,
}

struct QueuedJob {
    job_id: String,
    assistant_msg_id: String,
    req: SubmitGenerationRequest,
    latest_thread_image: Option<MediaAsset>,
    estimated_stack: StackKind,
    prompt_preview: String,
    job_tx: watch::Sender<JobSnapshot>,
    cancel_rx: watch::Receiver<bool>,
}

/// Pure stack-affinity queue selector:
/// If `warm_stack` is currently loaded in unified VRAM, prefer the earliest queued job
/// targeting `warm_stack` so back-to-back tasks don't swap 50 GB over NFS unnecessarily;
/// otherwise fall back to strict FIFO (`0`).
pub fn pick_next_queued_index(
    queued_stacks: &[StackKind],
    warm_stack: Option<StackKind>,
) -> Option<usize> {
    if queued_stacks.is_empty() {
        return None;
    }
    if let Some(warm) = warm_stack
        && let Some(idx) = queued_stacks.iter().position(|s| *s == warm)
    {
        return Some(idx);
    }
    Some(0)
}

fn friendly_stack_tag(stack: StackKind) -> &'static str {
    match stack {
        StackKind::MossImage => "Fast Draft",
        StackKind::MinimaxImage => "Image",
        StackKind::MinimaxVideo => "Video",
    }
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
    pending_queue: Mutex<VecDeque<QueuedJob>>,
    queue_notify: Notify,
    gpu_tx: watch::Sender<GpuStatusSnapshot>,
    _gpu_rx: watch::Receiver<GpuStatusSnapshot>,
    jobs: RwLock<HashMap<String, watch::Sender<JobSnapshot>>>,
    cancel_tokens: RwLock<HashMap<String, watch::Sender<bool>>>,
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
                "Ready".to_string()
            } else {
                "GPU Idle".to_string()
            },
            idle_remaining_secs: None,
            vram: initial_vram,
            queued_jobs: Vec::new(),
        };
        let (gpu_tx, _gpu_rx) = watch::channel(initial_gpu);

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
            pending_queue: Mutex::new(VecDeque::new()),
            queue_notify: Notify::new(),
            gpu_tx,
            _gpu_rx,
            jobs: RwLock::new(HashMap::new()),
            cancel_tokens: RwLock::new(HashMap::new()),
        });

        Self::spawn_queue_worker(Arc::clone(&orch));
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

    /// Returns either the live in-memory `JobSnapshot` or reconstructs a terminal/persisted
    /// `JobSnapshot` from SQLite (`messages` + `assets`) so API polling works across restarts.
    pub fn get_job_snapshot_or_db(&self, job_id: &str) -> Result<Option<JobSnapshot>> {
        if let Some(rx) = self.subscribe_job(job_id) {
            return Ok(Some(rx.borrow().clone()));
        }
        let Some(msg) = self.db.get_message_by_job_id(job_id)? else {
            return Ok(None);
        };
        let phase = match msg.status.as_str() {
            "completed" => JobPhase::Completed,
            "canceled" => JobPhase::Canceled,
            "failed" => JobPhase::Failed,
            "running" => JobPhase::Sampling,
            _ => JobPhase::Queued,
        };
        let total_steps = msg.steps.unwrap_or(10);
        let step = if phase == JobPhase::Completed {
            total_steps
        } else {
            0
        };
        let percent = match phase {
            JobPhase::Completed => 100,
            JobPhase::Queued => 3,
            JobPhase::Sampling => 50,
            _ => 0,
        };
        let workflow_label = msg.workflow_used.as_deref().map(|wf| match wf {
            "moss_t2i" => WorkflowKind::MossT2I.label().to_string(),
            "moss_control" => WorkflowKind::MossControl.label().to_string(),
            "minimax_image_t2i" => WorkflowKind::MinimaxImageT2I.label().to_string(),
            "minimax_image_edit" => WorkflowKind::MinimaxImageEdit.label().to_string(),
            "minimax_video_t2va" => WorkflowKind::MinimaxVideoT2VA.label().to_string(),
            "minimax_video_fl2va" => WorkflowKind::MinimaxVideoFL2VA.label().to_string(),
            "minimax_video_ref2va" => WorkflowKind::MinimaxVideoRef2VA.label().to_string(),
            "minimax_image_outpaint" => WorkflowKind::MinimaxImageOutpaint.label().to_string(),
            "minimax_video_extend" => WorkflowKind::MinimaxVideoExtend.label().to_string(),
            "minimax_video_subject_swap" => {
                WorkflowKind::MinimaxVideoSubjectSwap.label().to_string()
            }
            other => other.to_string(),
        });
        let detail = match phase {
            JobPhase::Completed => msg
                .elapsed_ms
                .map(|ms| format!("Completed in {:.1}s", (ms as f64) / 1000.0))
                .unwrap_or_else(|| "Completed".to_string()),
            JobPhase::Canceled => "Canceled".to_string(),
            JobPhase::Failed => "Generation failed".to_string(),
            _ => msg.status.clone(),
        };
        Ok(Some(JobSnapshot {
            job_id: job_id.to_string(),
            thread_id: msg.thread_id,
            assistant_message_id: msg.id,
            phase,
            detail,
            step,
            total_steps,
            percent,
            workflow_label,
            stack_name: msg.stack_used,
            director_notes: msg.director_notes,
            preview_data_url: None,
            error: msg.error_text,
            output_asset: msg.output_asset,
        }))
    }

    pub async fn polish_prompt(
        &self,
        raw_prompt: &str,
        mode: RequestedMode,
        ref_count: usize,
    ) -> String {
        let allow_llm = {
            let st = self.runtime_state.lock().await;
            st.active_stack.is_none() && st.busy_job_id.is_none()
        };
        self.director
            .polish_prompt(&self.cfg, raw_prompt, mode, ref_count, allow_llm)
            .await
    }

    pub async fn enqueue_generation(
        self: &Arc<Self>,
        req: SubmitGenerationRequest,
    ) -> Result<(String, String)> {
        let job_id = Uuid::new_v4().to_string();
        let has_audio_guide = req
            .audio_guide_asset_id
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        let followup_source = req.followup.source_video_asset_id().map(str::to_string);
        let has_video_refs = !req.reference_video_asset_ids.is_empty() || followup_source.is_some();
        let mut turn_ref_ids = req.reference_asset_ids.clone();
        if let Some(ref src) = followup_source {
            turn_ref_ids.push(src.clone());
        }
        for vid_id in req.reference_video_asset_ids.iter().take(3) {
            if !vid_id.trim().is_empty() {
                turn_ref_ids.push(vid_id.trim().to_string());
            }
        }
        if let Some(ref aid) = req.audio_guide_asset_id
            && !aid.trim().is_empty()
        {
            turn_ref_ids.push(aid.trim().to_string());
        }
        let turn = NewGenerationTurn {
            thread_id: req.thread_id.clone(),
            prompt: req.prompt.clone(),
            mode_requested: req.mode.as_str().to_string(),
            aspect_requested: req.aspect.as_str().to_string(),
            duration_secs: req.duration_secs,
            reference_asset_ids: turn_ref_ids,
            job_id: job_id.clone(),
        };

        // Snapshot latest thread image BEFORE creating the new queued turn
        let latest_thread_image = self.db.latest_thread_image_asset(&req.thread_id)?;
        let turns = self.db.create_generation_turn(&turn)?;

        let estimated_stack = AiDirector::estimate_target_stack(
            &req.prompt,
            req.mode,
            !req.reference_asset_ids.is_empty(),
            latest_thread_image.is_some(),
            has_audio_guide,
            has_video_refs,
        );
        let prompt_preview = if let FollowupAction::UpgradeHd { .. } = req.followup {
            "Upgrade to HD".to_string()
        } else if matches!(req.followup, FollowupAction::Extend { .. })
            && req.prompt.trim().is_empty()
        {
            "Extend clip".to_string()
        } else if req.prompt.trim().is_empty() {
            if has_video_refs {
                "Actor / motion reference video".to_string()
            } else if has_audio_guide {
                "Animate with audio guide".to_string()
            } else {
                "Animate reference frame".to_string()
            }
        } else {
            let s: String = req.prompt.trim().chars().take(48).collect();
            if req.prompt.trim().chars().count() > 48 {
                format!("{s}…")
            } else {
                s
            }
        };

        let init_snap = JobSnapshot {
            job_id: job_id.clone(),
            thread_id: req.thread_id.clone(),
            assistant_message_id: turns.assistant_message_id.clone(),
            phase: JobPhase::Queued,
            detail: "Queued…".to_string(),
            step: 0,
            total_steps: 10,
            percent: 3,
            workflow_label: None,
            stack_name: Some(estimated_stack.display_name().to_string()),
            director_notes: None,
            preview_data_url: None,
            error: None,
            output_asset: None,
        };

        let (job_tx, _) = watch::channel(init_snap);
        let (cancel_tx, cancel_rx) = watch::channel(false);

        self.jobs
            .write()
            .expect("jobs lock")
            .insert(job_id.clone(), job_tx.clone());
        self.cancel_tokens
            .write()
            .expect("cancel_tokens lock")
            .insert(job_id.clone(), cancel_tx);

        {
            let mut q = self.pending_queue.lock().await;
            let pos = q.len() + 1;
            let is_gpu_busy = self.runtime_state.lock().await.busy_job_id.is_some();
            if is_gpu_busy || pos > 1 {
                job_tx.send_modify(|s| {
                    s.detail = format!("In queue (#{pos}) — starts automatically…");
                });
            }
            q.push_back(QueuedJob {
                job_id: job_id.clone(),
                assistant_msg_id: turns.assistant_message_id.clone(),
                req,
                latest_thread_image,
                estimated_stack,
                prompt_preview,
                job_tx,
                cancel_rx,
            });
        }

        let cur_text = self.gpu_tx.borrow().status_text.clone();
        self.refresh_gpu_snapshot(&cur_text).await;
        self.queue_notify.notify_one();

        Ok((job_id, turns.assistant_message_id))
    }

    /// Cancel either a waiting queued job (removing it immediately before GPU execution)
    /// or the currently running job (signaling cancellation + calling ComfyUI `/interrupt`).
    pub async fn cancel_job(&self, job_id: &str) -> Result<bool> {
        // 1. Check waiting queue first
        let removed_queued = {
            let mut q = self.pending_queue.lock().await;
            if let Some(pos) = q.iter().position(|item| item.job_id == job_id) {
                let item = q.remove(pos);
                for (idx, waiting) in q.iter().enumerate() {
                    let num = idx + 1;
                    waiting.job_tx.send_modify(|s| {
                        s.detail = format!("In queue (#{num}) — starts automatically…");
                    });
                }
                item
            } else {
                None
            }
        };

        if let Some(item) = removed_queued {
            let _ = self.db.cancel_assistant_message(&item.assistant_msg_id);
            item.job_tx.send_modify(|s| {
                s.phase = JobPhase::Canceled;
                s.detail = "Canceled".to_string();
                s.preview_data_url = None;
                s.error = None;
            });
            self.cancel_tokens
                .write()
                .expect("cancel_tokens lock")
                .remove(job_id);
            let cur_text = self.gpu_tx.borrow().status_text.clone();
            self.refresh_gpu_snapshot(&cur_text).await;
            return Ok(true);
        }

        // 2. Otherwise check active running job token
        let maybe_tx = self
            .cancel_tokens
            .read()
            .expect("cancel_tokens lock")
            .get(job_id)
            .cloned();
        if let Some(tx) = maybe_tx {
            let _ = tx.send(true);
            if self.cfg.backend_mode == BackendMode::ComfyUi {
                let active_stack = self.runtime_state.lock().await.active_stack;
                if let Some(stack) = active_stack {
                    let url = self.cfg.base_url_for(stack);
                    let _ = self.comfy.interrupt(url).await;
                }
            }
            return Ok(true);
        }

        Ok(false)
    }

    fn spawn_queue_worker(orch: Arc<Self>) {
        tokio::spawn(async move {
            loop {
                let next_job = {
                    let warm_stack = orch.runtime_state.lock().await.active_stack;
                    let mut q = orch.pending_queue.lock().await;
                    let stacks: Vec<StackKind> = q.iter().map(|j| j.estimated_stack).collect();
                    if let Some(idx) = pick_next_queued_index(&stacks, warm_stack) {
                        let picked = q.remove(idx);
                        for (rem_idx, waiting) in q.iter().enumerate() {
                            let num = rem_idx + 1;
                            waiting.job_tx.send_modify(|s| {
                                s.detail = format!("In queue (#{num}) — starts automatically…");
                            });
                        }
                        picked
                    } else {
                        None
                    }
                };

                let Some(job) = next_job else {
                    orch.queue_notify.notified().await;
                    continue;
                };

                let cur_text = orch.gpu_tx.borrow().status_text.clone();
                orch.refresh_gpu_snapshot(&cur_text).await;

                let jid = job.job_id.clone();
                let assistant_id = job.assistant_msg_id.clone();
                let job_tx = job.job_tx.clone();

                if let Err(err) = orch
                    .run_job(
                        jid.clone(),
                        assistant_id.clone(),
                        job.req,
                        job.latest_thread_image,
                        job_tx.clone(),
                        job.cancel_rx,
                    )
                    .await
                {
                    if is_job_canceled(&err) {
                        info!("Generation job {jid} canceled by user");
                        let _ = orch.db.cancel_assistant_message(&assistant_id);
                        job_tx.send_modify(|s| {
                            s.phase = JobPhase::Canceled;
                            s.detail = "Canceled".to_string();
                            s.preview_data_url = None;
                            s.error = None;
                        });
                    } else {
                        let msg = format!("{err:#}");
                        error!("Generation job {jid} failed: {msg}");
                        let _ = orch.db.fail_assistant_message(&assistant_id, &msg);
                        job_tx.send_modify(|s| {
                            s.phase = JobPhase::Failed;
                            s.detail = "Generation failed".to_string();
                            s.preview_data_url = None;
                            s.error = Some(msg);
                        });
                    }
                }

                orch.cancel_tokens
                    .write()
                    .expect("cancel_tokens lock")
                    .remove(&jid);
                orch.finish_job_accounting(&jid).await;
            }
        });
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
        cancel_rx: watch::Receiver<bool>,
    ) -> Result<()> {
        if *cancel_rx.borrow() {
            return Err(JobCanceledError.into());
        }
        let started_at = Instant::now();

        // Acquire single-flight GPU lock
        let _gpu_guard = self.gpu_lock.lock().await;
        if *cancel_rx.borrow() {
            return Err(JobCanceledError.into());
        }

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
        let explicit_video_refs: Vec<MediaAsset> = self
            .db
            .get_assets_ordered(&req.reference_video_asset_ids)?
            .into_iter()
            .filter(MediaAsset::is_video)
            .take(3)
            .collect();
        let explicit_video_has_audio: Vec<bool> = explicit_video_refs
            .iter()
            .map(|v| probe_video_file(&self.cfg.media_dir.join(&v.rel_path)).has_audio)
            .collect();
        let highlight_guide_ref = match req.highlight_guide_asset_id.as_deref() {
            Some(gid) if !gid.trim().is_empty() => self.db.get_asset(gid.trim())?,
            _ => None,
        };
        let audio_guide_ref = match req.audio_guide_asset_id.as_deref() {
            Some(aid) if !aid.trim().is_empty() => self
                .db
                .get_asset(aid.trim())?
                .filter(|asset| asset.is_audio()),
            _ => None,
        };
        let plan = if let FollowupAction::UpgradeHd {
            ref source_video_asset_id,
        } = req.followup
        {
            self.plan_hd_upgrade(source_video_asset_id)?
        } else if let FollowupAction::Extend {
            ref source_video_asset_id,
        } = req.followup
        {
            self.plan_extend(source_video_asset_id, &req)?
        } else {
            self.director
                .plan(
                    &self.cfg,
                    &DirectorInput {
                        raw_prompt: req.prompt.clone(),
                        mode: req.mode,
                        aspect: req.aspect,
                        requested_duration_secs: req.duration_secs,
                        explicit_refs,
                        explicit_video_refs,
                        explicit_video_has_audio,
                        highlight_guide_ref,
                        audio_guide_ref,
                        latest_thread_image,
                        explicit_seed: req.explicit_seed,
                        video_pair_mode: req.video_pair_mode,
                    },
                )
                .await
        };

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
            let mock_videos: Vec<UploadedRefVideo> = plan
                .effective_video_refs
                .iter()
                .zip(plan.effective_video_has_audio.iter().copied())
                .map(|(v, has_audio)| UploadedRefVideo {
                    filename: v.original_name.clone(),
                    has_audio,
                })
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
                uploaded_videos: mock_videos,
                uploaded_audio: plan
                    .audio_guide_ref
                    .as_ref()
                    .map(|a| a.original_name.clone()),
                video_frames: plan.video_frames,
                filename_prefix: format!("frank_{}", &job_id[..8]),
                align_to_source: plan.align_to_source,
                hd_upscale_to: plan.hd_upscale_to,
                swap_whole_person: plan.swap_whole_person,
                outpaint_pad: plan.outpaint_pad,
                source_duration_secs: if plan.workflow == WorkflowKind::MinimaxVideoExtend {
                    plan.effective_video_refs
                        .first()
                        .and_then(|v| v.duration_secs)
                } else {
                    None
                },
            };

            run_mock_generation(
                &spec,
                cancel_rx.clone(),
                |step, total, detail, preview_url| {
                    let pct = 15 + ((step * 78) / total.max(1));
                    job_tx.send_modify(|s| {
                        s.phase = JobPhase::Sampling;
                        s.step = step;
                        s.total_steps = total;
                        s.percent = pct.min(95);
                        s.detail = detail.to_string();
                        if let Some(url) = preview_url {
                            s.preview_data_url = Some(url);
                        }
                    });
                },
            )
            .await?
        } else {
            self.ensure_exclusive_rocm_stack(target_stack, &job_tx, cancel_rx.clone())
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
                    s.percent = s.percent.max(23);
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

            let mut uploaded_videos = Vec::with_capacity(plan.effective_video_refs.len());
            if !plan.effective_video_refs.is_empty() {
                job_tx.send_modify(|s| {
                    s.phase = JobPhase::UploadingRefs;
                    s.detail = format!(
                        "Uploading {} reference video clip(s) to {}…",
                        plan.effective_video_refs.len(),
                        target_stack.display_name()
                    );
                    s.percent = s.percent.max(23);
                });
                for (v_idx, vid_asset) in plan.effective_video_refs.iter().enumerate() {
                    let disk_path = self.cfg.media_dir.join(&vid_asset.rel_path);
                    let ext = PathBuf::from(&vid_asset.rel_path)
                        .extension()
                        .and_then(|e| e.to_str())
                        .unwrap_or("mp4")
                        .to_string();
                    let upload_name =
                        format!("frank_vid_{}_{v_idx}.{ext}", &vid_asset.sha256[..12]);
                    let remote_name = self
                        .comfy
                        .upload_image(base_url, &disk_path, &upload_name)
                        .await?;
                    let has_audio = plan
                        .effective_video_has_audio
                        .get(v_idx)
                        .copied()
                        .unwrap_or(false);
                    uploaded_videos.push(UploadedRefVideo {
                        filename: remote_name,
                        has_audio,
                    });
                }
            }

            let uploaded_audio = if let Some(ref aud_asset) = plan.audio_guide_ref {
                job_tx.send_modify(|s| {
                    s.phase = JobPhase::UploadingRefs;
                    s.detail = format!(
                        "Uploading reference audio ({}) to {}…",
                        aud_asset.original_name,
                        target_stack.display_name()
                    );
                    s.percent = s.percent.max(23);
                });
                let disk_path = self.cfg.media_dir.join(&aud_asset.rel_path);
                let ext = PathBuf::from(&aud_asset.rel_path)
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or("mp3")
                    .to_string();
                let upload_name = format!("frank_aud_{}.{ext}", &aud_asset.sha256[..12]);
                let remote_name = self
                    .comfy
                    .upload_image(base_url, &disk_path, &upload_name)
                    .await?;
                Some(remote_name)
            } else {
                None
            };

            let spec = WorkflowSpec {
                kind: plan.workflow,
                prompt: plan.final_prompt.clone(),
                negative_prompt: plan.negative_prompt.clone(),
                width: plan.width,
                height: plan.height,
                seed: plan.seed,
                steps: plan.steps,
                uploaded_images: uploaded_filenames,
                uploaded_videos,
                uploaded_audio,
                video_frames: plan.video_frames,
                filename_prefix: format!("frank_{}", &job_id[..8]),
                align_to_source: plan.align_to_source,
                hd_upscale_to: plan.hd_upscale_to,
                swap_whole_person: plan.swap_whole_person,
                outpaint_pad: plan.outpaint_pad,
                source_duration_secs: if plan.workflow == WorkflowKind::MinimaxVideoExtend {
                    plan.effective_video_refs
                        .first()
                        .and_then(|v| v.duration_secs)
                } else {
                    None
                },
            };

            job_tx.send_modify(|s| {
                s.phase = JobPhase::Sampling;
                s.detail = format!("Submitting workflow to {}…", target_stack.display_name());
                s.percent = s.percent.max(24);
            });

            let exec_started = Instant::now();
            self.comfy
                .execute_workflow(
                    base_url,
                    &spec,
                    Duration::from_secs(self.cfg.generation_timeout_secs),
                    cancel_rx,
                    |tick| {
                        let (pct, next_step, detail) = match tick.stage_kind {
                            ComfyStageKind::LoadingOrEncoding => {
                                let vram = read_amd_vram();
                                let elapsed = exec_started.elapsed().as_secs();
                                let detail = if vram.available {
                                    if elapsed >= 10 {
                                        format!(
                                            "{} ({:.1} GB UMA allocated • {})",
                                            tick.detail,
                                            vram.used_gb(),
                                            format_elapsed_mmss(elapsed)
                                        )
                                    } else {
                                        format!(
                                            "{} ({:.1} GB UMA allocated)",
                                            tick.detail,
                                            vram.used_gb()
                                        )
                                    }
                                } else if elapsed >= 10 {
                                    format!("{} ({})", tick.detail, format_elapsed_mmss(elapsed))
                                } else {
                                    tick.detail
                                };
                                (25, 0, detail)
                            }
                            ComfyStageKind::SamplingSteps => {
                                let pct = if tick.step > 0 {
                                    26 + ((tick.step * 66) / tick.total_steps.max(1))
                                } else {
                                    26
                                };
                                (pct.min(92), tick.step, tick.detail)
                            }
                            ComfyStageKind::PostProcessing => {
                                let pct = if tick.step > 0 && tick.total_steps > 0 {
                                    93 + ((tick.step * 3) / tick.total_steps.max(1))
                                } else {
                                    93
                                };
                                (pct.min(96), 0, tick.detail)
                            }
                        };
                        job_tx.send_modify(|s| {
                            s.phase = JobPhase::Sampling;
                            s.step = next_step;
                            if tick.stage_kind == ComfyStageKind::SamplingSteps
                                && tick.total_steps > 0
                            {
                                s.total_steps = tick.total_steps;
                            }
                            s.percent = s.percent.max(pct).min(96);
                            s.detail = detail;
                            if let Some(preview) = tick.preview_data_url {
                                s.preview_data_url = Some(preview);
                            }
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

        let (output_bytes, output_mime) = match self
            .restore_outside_highlight(&plan, &generated.bytes)
            .await
        {
            Some(png) => (png, "image/png".to_string()),
            None => (generated.bytes, generated.mime_type),
        };
        let saved_asset = self
            .save_generated_asset(
                &output_bytes,
                &output_mime,
                &generated.filename,
                plan.workflow.is_video(),
                plan.hd_upscale_to.unwrap_or((plan.width, plan.height)),
                plan.duration_secs,
            )
            .await?;

        let elapsed_ms = started_at.elapsed().as_millis() as i64;
        let plan_json = serde_json::to_string(&plan.to_record()).ok();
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
            plan_json,
        })?;

        job_tx.send_modify(|s| {
            s.phase = JobPhase::Completed;
            s.step = s.total_steps;
            s.percent = 100;
            s.detail = format!("Completed in {:.1}s", (elapsed_ms as f64) / 1000.0);
            s.preview_data_url = None;
            s.output_asset = Some(saved_asset);
        });

        Ok(())
    }

    /// Rebuild the recorded plan of the job that produced `source_video_asset_id` as a
    /// two-stage HD re-run. Fails (and the job fails with this message) when the clip has
    /// no recorded plan or is already HD.
    fn plan_hd_upgrade(&self, source_video_asset_id: &str) -> Result<DirectorPlan> {
        let Some(raw) = self.db.plan_json_for_output_asset(source_video_asset_id)? else {
            bail!(
                "Upgrade to HD needs the original generation settings, which aren't recorded for this clip."
            );
        };
        let rec: PlanRecord = serde_json::from_str(&raw)?;
        let refs = self.db.get_assets_ordered(&rec.ref_asset_ids)?;
        let video_refs = self.db.get_assets_ordered(&rec.video_ref_asset_ids)?;
        let audio_guide = match rec.audio_guide_asset_id.as_deref() {
            Some(id) => self.db.get_asset(id)?,
            None => None,
        };
        if refs.len() != rec.ref_asset_ids.len()
            || video_refs.len() != rec.video_ref_asset_ids.len()
            || (rec.audio_guide_asset_id.is_some() && audio_guide.is_none())
        {
            bail!("Upgrade to HD: a reference used by the original clip no longer exists.");
        }
        plan_hd_upgrade(&rec, refs, video_refs, audio_guide).map_err(anyhow::Error::msg)
    }

    /// For highlighted-region edits, put `<Picture 1>`'s pixels back outside the brushed area.
    /// Any failure keeps the model's output as is.
    async fn restore_outside_highlight(
        &self,
        plan: &DirectorPlan,
        edited: &[u8],
    ) -> Option<Vec<u8>> {
        if !plan.restore_outside_guide || plan.effective_refs.len() < 2 {
            return None;
        }
        let source = self
            .cfg
            .media_dir
            .join(&plan.effective_refs.first()?.rel_path);
        let guide = self
            .cfg
            .media_dir
            .join(&plan.effective_refs.last()?.rel_path);
        let edited = edited.to_vec();
        let result = tokio::task::spawn_blocking(move || -> Result<_> {
            let source = crate::highlight_restore::open_oriented(&source)?;
            let guide = crate::highlight_restore::open_oriented(&guide)?;
            crate::highlight_restore::restore_outside_highlight(&edited, &source, &guide)
        })
        .await;
        match result {
            Ok(Ok(Ok(png))) => Some(png),
            Ok(Ok(Err(skip))) => {
                info!("highlight restore skipped: {skip:?}");
                None
            }
            Ok(Err(e)) => {
                warn!("highlight restore failed: {e:#}");
                None
            }
            Err(e) => {
                warn!("highlight restore task failed: {e}");
                None
            }
        }
    }

    /// Plan an extension of `source_video_asset_id`. Identity references come from the
    /// request when attached, otherwise from the source clip's recorded plan.
    fn plan_extend(
        &self,
        source_video_asset_id: &str,
        req: &SubmitGenerationRequest,
    ) -> Result<DirectorPlan> {
        let Some(source) = self
            .db
            .get_asset(source_video_asset_id)?
            .filter(MediaAsset::is_video)
        else {
            bail!("Extend: the source clip no longer exists.");
        };
        let rec: Option<PlanRecord> = self
            .db
            .plan_json_for_output_asset(source_video_asset_id)?
            .and_then(|raw| serde_json::from_str(&raw).ok());
        let identity_ids = if req.reference_asset_ids.is_empty() {
            rec.as_ref()
                .map(|r| r.ref_asset_ids.clone())
                .unwrap_or_default()
        } else {
            req.reference_asset_ids.clone()
        };
        let identity_refs = self.db.get_assets_ordered(&identity_ids)?;
        let has_audio = probe_video_file(&self.cfg.media_dir.join(&source.rel_path)).has_audio;
        let seed = req
            .explicit_seed
            .unwrap_or_else(|| rand::random_range(1..9_999_999_999));
        plan_extend(
            source,
            has_audio,
            rec.as_ref(),
            identity_refs,
            &req.prompt,
            req.duration_secs,
            seed,
        )
        .map_err(anyhow::Error::msg)
    }

    async fn ensure_exclusive_rocm_stack(
        &self,
        target: StackKind,
        job_tx: &watch::Sender<JobSnapshot>,
        mut cancel_rx: watch::Receiver<bool>,
    ) -> Result<()> {
        if *cancel_rx.borrow() {
            return Err(JobCanceledError.into());
        }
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
                if *cancel_rx.borrow() {
                    return Err(JobCanceledError.into());
                }
                if Instant::now() >= deadline {
                    bail!(
                        "Timed out waiting for {} at {} after {}s",
                        target.display_name(),
                        base_url,
                        self.cfg.startup_timeout_secs
                    );
                }
                if self.cfg.manage_containers
                    && let Some(prog) = self.docker.latest_startup_progress(target).await
                {
                    let boot_pct = prog
                        .sub_percent
                        .map(|sub| 13 + ((sub.min(100) * 9) / 100))
                        .unwrap_or(14);
                    job_tx.send_modify(|s| {
                        s.phase = JobPhase::StartingGpu;
                        s.percent = s.percent.max(boot_pct).min(22);
                        s.detail = format!("{}: {}", target.display_name(), prog.detail);
                    });
                    if let Some(sub) = prog.sub_percent {
                        self.refresh_gpu_snapshot(&format!(
                            "Booting {} ({sub}%)…",
                            target.display_name()
                        ))
                        .await;
                    }
                }
                tokio::select! {
                    _ = cancel_rx.changed() => {
                        if *cancel_rx.borrow() {
                            return Err(JobCanceledError.into());
                        }
                    }
                    _ = tokio::time::sleep(Duration::from_secs(2)) => {}
                }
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
        (planned_width, planned_height): (u32, u32),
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
                .unwrap_or((planned_width, planned_height))
        } else {
            let probed = probe_video_file(&full_path);
            if probed.width > 0 && probed.height > 0 {
                (probed.width, probed.height)
            } else {
                (planned_width.max(544), planned_height.max(544))
            }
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
            starred: false,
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
            Some(stack) => format!("{} Ready", friendly_stack_tag(stack)),
            None => "GPU Idle".to_string(),
        };
        self.refresh_gpu_snapshot(&label).await;
    }

    async fn refresh_gpu_snapshot(&self, status_override: &str) {
        let vram = read_amd_vram();
        let queued_jobs = {
            let q = self.pending_queue.lock().await;
            q.iter()
                .map(|item| QueueItemSummary {
                    job_id: item.job_id.clone(),
                    thread_id: item.req.thread_id.clone(),
                    prompt_preview: item.prompt_preview.clone(),
                    kind_label: friendly_stack_tag(item.estimated_stack).to_string(),
                })
                .collect()
        };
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
            queued_jobs,
        };
        drop(st);
        self.gpu_tx.send_modify(|cur| *cur = snap);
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

fn format_elapsed_mmss(secs: u64) -> String {
    let mins = secs / 60;
    let rem = secs % 60;
    if mins > 0 {
        format!("{mins}m {rem:02}s")
    } else {
        format!("{rem}s")
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct VideoProbeMeta {
    pub width: u32,
    pub height: u32,
    pub duration_secs: Option<f64>,
    pub has_audio: bool,
}

/// Reads audio file duration in seconds via `ffprobe` when available.
pub fn probe_audio_duration_secs(path: &Path) -> Option<f64> {
    let out = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_entries",
            "format=duration",
            "-of",
            "default=noprint_wrappers=1:nokey=1",
        ])
        .arg(path)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|&d| d.is_finite() && d > 0.0)
}

/// Inspects a video file via `ffprobe` (present in the container and standard Linux installs)
/// to record real pixel dimensions, duration, and whether a mono/stereo audio stream exists,
/// falling back to lightweight container FourCC scanning on synthetic test buffers.
pub fn probe_video_file(path: &Path) -> VideoProbeMeta {
    if let Ok(out) = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-print_format",
            "json",
            "-show_streams",
            "-show_format",
        ])
        .arg(path)
        .output()
        && out.status.success()
        && let Ok(val) = serde_json::from_slice::<serde_json::Value>(&out.stdout)
    {
        let mut meta = VideoProbeMeta::default();
        if let Some(streams) = val.get("streams").and_then(|s| s.as_array()) {
            for st in streams {
                match st.get("codec_type").and_then(|c| c.as_str()) {
                    Some("video") if meta.width == 0 => {
                        meta.width = st.get("width").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
                        meta.height = st.get("height").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
                        if let Some(d) = st
                            .get("duration")
                            .and_then(|v| v.as_str())
                            .and_then(|s| s.parse::<f64>().ok())
                        {
                            meta.duration_secs = Some(d);
                        }
                    }
                    Some("audio") => {
                        let ch = st.get("channels").and_then(|v| v.as_u64()).unwrap_or(2);
                        // VHS get_audio specifically supports mono (1) and stereo (2)
                        if (1..=2).contains(&ch) {
                            meta.has_audio = true;
                        }
                    }
                    _ => {}
                }
            }
        }
        if meta.duration_secs.is_none()
            && let Some(d) = val
                .get("format")
                .and_then(|f| f.get("duration"))
                .and_then(|v| v.as_str())
                .and_then(|s| s.parse::<f64>().ok())
        {
            meta.duration_secs = Some(d);
        }
        if meta.width > 0 || meta.has_audio || meta.duration_secs.is_some() {
            return meta;
        }
    }

    // Fallback FourCC scan for synthetic unit/E2E test buffers
    let mut meta = VideoProbeMeta::default();
    if let Ok(bytes) = std::fs::read(path) {
        let has_audio_atom = bytes
            .windows(4)
            .any(|w| matches!(w, b"mp4a" | b"Opus" | b"vorb"));
        meta.has_audio = has_audio_atom;
    }
    meta
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pick_next_queued_index_prefers_warm_stack_with_fifo_fallback() {
        let queue = vec![
            StackKind::MinimaxVideo,
            StackKind::MinimaxImage,
            StackKind::MinimaxImage,
        ];
        // When MiniMax Image is warm in VRAM, pick index 1 (earliest matching image job) instead of thrashing 50 GB!
        assert_eq!(
            pick_next_queued_index(&queue, Some(StackKind::MinimaxImage)),
            Some(1)
        );
        // When MOSS is warm (no matching job), fall back to FIFO index 0
        assert_eq!(
            pick_next_queued_index(&queue, Some(StackKind::MossImage)),
            Some(0)
        );
        // When GPU is cold (`None`), fall back to FIFO index 0
        assert_eq!(pick_next_queued_index(&queue, None), Some(0));
        assert_eq!(
            pick_next_queued_index(&[], Some(StackKind::MinimaxImage)),
            None
        );
    }

    #[tokio::test]
    async fn cancel_running_and_queued_jobs_cleanly() {
        let tmp = std::env::temp_dir().join(format!("frank-qtest-{}", Uuid::new_v4()));
        let mut cfg = AppConfig::from_env();
        cfg.backend_mode = BackendMode::Mock;
        cfg.db_path = tmp.join("test.sqlite3");
        cfg.media_dir = tmp.join("media");
        cfg.manage_containers = false;

        let db = Db::open(&cfg.db_path).unwrap();
        let thread = db.ensure_default_thread().unwrap();
        let orch = MediaOrchestrator::new(cfg, db.clone());

        let (job1, msg1) = orch
            .enqueue_generation(SubmitGenerationRequest {
                thread_id: thread.id.clone(),
                prompt: "First running prompt".into(),
                mode: RequestedMode::FastImage,
                aspect: AspectPreset::Square1x1,
                duration_secs: None,
                reference_asset_ids: vec![],
                reference_video_asset_ids: vec![],
                highlight_guide_asset_id: None,
                audio_guide_asset_id: None,
                explicit_seed: Some(1),
                video_pair_mode: VideoPairMode::Auto,
                followup: FollowupAction::None,
            })
            .await
            .unwrap();

        let (job2, msg2) = orch
            .enqueue_generation(SubmitGenerationRequest {
                thread_id: thread.id.clone(),
                prompt: "Second queued prompt".into(),
                mode: RequestedMode::BestImage,
                aspect: AspectPreset::Square1x1,
                duration_secs: None,
                reference_asset_ids: vec![],
                reference_video_asset_ids: vec![],
                highlight_guide_asset_id: None,
                audio_guide_asset_id: None,
                explicit_seed: Some(2),
                video_pair_mode: VideoPairMode::Auto,
                followup: FollowupAction::None,
            })
            .await
            .unwrap();

        // Cancel job2 while it is still waiting in the queue
        assert!(orch.cancel_job(&job2).await.unwrap());
        let snap2 = orch.subscribe_job(&job2).unwrap().borrow().clone();
        assert_eq!(snap2.phase, JobPhase::Canceled);
        assert_eq!(db.get_message(&msg2).unwrap().unwrap().status, "canceled");

        // Cancel job1 while it is actively running in mock mode
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert!(orch.cancel_job(&job1).await.unwrap());

        let mut rx1 = orch.subscribe_job(&job1).unwrap();
        for _ in 0..20 {
            if rx1.borrow().phase.is_terminal() {
                break;
            }
            let _ = tokio::time::timeout(Duration::from_millis(100), rx1.changed()).await;
        }
        assert_eq!(rx1.borrow().phase, JobPhase::Canceled);
        assert_eq!(db.get_message(&msg1).unwrap().unwrap().status, "canceled");

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
