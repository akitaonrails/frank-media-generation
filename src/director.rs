use std::time::Duration;

use rand::Rng;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tracing::warn;

use crate::{
    config::{AppConfig, StackKind},
    db::MediaAsset,
    workflows::{
        EXTEND_CONTEXT_FRAMES, WorkflowKind, extend_generation_frames, frames_to_seconds,
        minimax_frames_within, normalize_picture_tags, normalize_video_and_picture_tags,
        seconds_to_minimax_frames, snap_dim_32, subject_swap_canvas,
    },
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestedMode {
    Auto,
    BestImage,
    FastImage,
    DepthControl,
    Video,
}

impl RequestedMode {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "best_image" | "minimax_image" | "image" => Self::BestImage,
            "fast_image" | "moss" | "draft" => Self::FastImage,
            "depth_control" | "control" | "depth" => Self::DepthControl,
            "video" | "clip" | "animate" => Self::Video,
            _ => Self::Auto,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::BestImage => "best_image",
            Self::FastImage => "fast_image",
            Self::DepthControl => "depth_control",
            Self::Video => "video",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AspectPreset {
    Auto,
    Widescreen16x9,
    Square1x1,
    Portrait9x16,
    Photo3x2,
    Portrait2x3,
}

impl AspectPreset {
    pub fn parse(raw: &str) -> Self {
        match raw.trim() {
            "16:9" => Self::Widescreen16x9,
            "1:1" => Self::Square1x1,
            "9:16" => Self::Portrait9x16,
            "3:2" => Self::Photo3x2,
            "2:3" => Self::Portrait2x3,
            _ => Self::Auto,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Widescreen16x9 => "16:9",
            Self::Square1x1 => "1:1",
            Self::Portrait9x16 => "9:16",
            Self::Photo3x2 => "3:2",
            Self::Portrait2x3 => "2:3",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoPairMode {
    #[default]
    Auto,
    StartEnd,
    Characters,
}

impl VideoPairMode {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "start_end" | "keyframes" | "transition" => Self::StartEnd,
            "characters" | "cast" | "refs" => Self::Characters,
            _ => Self::Auto,
        }
    }
}

#[derive(Debug, Clone)]
pub struct DirectorInput {
    pub raw_prompt: String,
    pub mode: RequestedMode,
    pub aspect: AspectPreset,
    pub requested_duration_secs: Option<f64>,
    pub explicit_refs: Vec<MediaAsset>,
    pub explicit_video_refs: Vec<MediaAsset>,
    pub explicit_video_has_audio: Vec<bool>,
    pub highlight_guide_ref: Option<MediaAsset>,
    pub audio_guide_ref: Option<MediaAsset>,
    pub latest_thread_image: Option<MediaAsset>,
    pub explicit_seed: Option<u64>,
    pub video_pair_mode: VideoPairMode,
}

#[derive(Debug, Clone)]
pub struct DirectorPlan {
    pub workflow: WorkflowKind,
    pub final_prompt: String,
    pub negative_prompt: String,
    pub width: u32,
    pub height: u32,
    pub seed: u64,
    pub steps: u32,
    pub video_frames: u32,
    pub duration_secs: Option<f64>,
    pub effective_refs: Vec<MediaAsset>,
    pub effective_video_refs: Vec<MediaAsset>,
    pub effective_video_has_audio: Vec<bool>,
    pub audio_guide_ref: Option<MediaAsset>,
    pub inherited_thread_image: bool,
    /// Re-register a single-reference in-place edit onto `<Picture 1>` (`PixelDriftFix`).
    pub align_to_source: bool,
    /// Two-stage latent-upscale target for "Upgrade to HD" re-runs (never set by `plan`).
    pub hd_upscale_to: Option<(u32, u32)>,
    /// Subject swap: track the whole person (`true`) or only the head.
    pub swap_whole_person: bool,
    /// Outpaint: pixels added on the left, top, right and bottom of `<Picture 1>`.
    pub outpaint_pad: [u32; 4],
    /// Highlighted-region edit: restore `<Picture 1>` outside the guide's brush strokes
    /// (the guide is the last reference).
    pub restore_outside_guide: bool,
    pub notes: String,
}

/// The executed plan, persisted as `messages.plan_json` so follow-up actions can re-run the
/// exact job (same workflow, prompt, seed and references) without going through the director.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanRecord {
    pub workflow: WorkflowKind,
    pub final_prompt: String,
    pub width: u32,
    pub height: u32,
    pub seed: u64,
    pub steps: u32,
    pub video_frames: u32,
    #[serde(default)]
    pub ref_asset_ids: Vec<String>,
    #[serde(default)]
    pub video_ref_asset_ids: Vec<String>,
    #[serde(default)]
    pub video_has_audio: Vec<bool>,
    #[serde(default)]
    pub audio_guide_asset_id: Option<String>,
    /// Set when this plan was itself an "Upgrade to HD" re-run (output size).
    #[serde(default)]
    pub hd_upscale_to: Option<(u32, u32)>,
}

impl DirectorPlan {
    pub fn to_record(&self) -> PlanRecord {
        PlanRecord {
            workflow: self.workflow,
            final_prompt: self.final_prompt.clone(),
            width: self.width,
            height: self.height,
            seed: self.seed,
            steps: self.steps,
            video_frames: self.video_frames,
            ref_asset_ids: self.effective_refs.iter().map(|a| a.id.clone()).collect(),
            video_ref_asset_ids: self
                .effective_video_refs
                .iter()
                .map(|a| a.id.clone())
                .collect(),
            video_has_audio: self.effective_video_has_audio.clone(),
            audio_guide_asset_id: self.audio_guide_ref.as_ref().map(|a| a.id.clone()),
            hd_upscale_to: self.hd_upscale_to,
        }
    }
}

/// Video sources at or below this pixel area (540p tier, with slack for non-16:9 aspects)
/// are offered the two-stage "Upgrade to HD" re-run.
pub const HD_UPGRADE_MAX_SOURCE_AREA: u32 = 640 * 1024;

pub fn is_hd_upgradable(width: u32, height: u32) -> bool {
    width > 0 && height > 0 && width * height <= HD_UPGRADE_MAX_SOURCE_AREA
}

/// Rebuild a plan from a recorded one as a two-stage HD re-run: the same seed and base size
/// for the first 4 sigmas, then a latent upscale to the HD tier at the source aspect.
pub fn plan_hd_upgrade(
    rec: &PlanRecord,
    refs: Vec<MediaAsset>,
    video_refs: Vec<MediaAsset>,
    audio_guide: Option<MediaAsset>,
) -> Result<DirectorPlan, String> {
    if !rec.workflow.supports_hd_upgrade() {
        return Err(
            "Upgrade to HD is available for freshly generated videos (not extended clips)."
                .to_string(),
        );
    }
    if let Some((w, h)) = rec.hd_upscale_to {
        return Err(format!("This clip was already upgraded to {w}×{h}."));
    }
    if !is_hd_upgradable(rec.width, rec.height) {
        return Err(format!(
            "This clip is already {}×{}; nothing to upgrade.",
            rec.width, rec.height
        ));
    }
    let (tw, th) = fit_video_dimensions_to_source(rec.width, rec.height, true);
    let mut video_has_audio = rec.video_has_audio.clone();
    video_has_audio.resize(video_refs.len(), false);
    Ok(DirectorPlan {
        workflow: rec.workflow,
        final_prompt: rec.final_prompt.clone(),
        negative_prompt: String::new(),
        width: rec.width,
        height: rec.height,
        seed: rec.seed,
        steps: rec.steps,
        video_frames: rec.video_frames,
        duration_secs: Some(frames_to_seconds(rec.video_frames)),
        effective_refs: refs,
        effective_video_refs: video_refs,
        effective_video_has_audio: video_has_audio,
        audio_guide_ref: audio_guide,
        inherited_thread_image: false,
        align_to_source: false,
        hd_upscale_to: Some((tw, th)),
        swap_whole_person: false,
        outpaint_pad: [0; 4],
        restore_outside_guide: false,
        notes: format!(
            "Upgrade to HD • {} • same seed • {}×{} → {tw}×{th} latent upscale + refine",
            rec.workflow.label(),
            rec.width,
            rec.height
        ),
    })
}

/// Fixed lead-in for extensions (from the "NEW - AV Extension" reference workflow): the
/// protected prefix, not the reference pictures, decides pose, camera and sound.
const EXTEND_PREAMBLE: &str = "Continue directly from the final moment of the selected start clip with no cut, reset, or re-establishment. The incoming protected audiovisual prefix is authoritative for pose, motion, camera trajectory, lighting, environment, object state, voice, ambience, and timing.";
const EXTEND_IDENTITY_NOTE: &str = "Connected reference images are identity/appearance references only; never pull the subject back toward a reference-image pose, expression, framing, or lighting.";
const EXTEND_DEFAULT_NEXT: &str = "Continue the exact motion and sound already in progress, then develop the next action naturally.";

/// Default new content per "Extend" click, and the accepted range.
pub const EXTEND_DEFAULT_SECS: f64 = 5.0;

/// Plan an extension of `source` (a video asset). `what_next` is the user's description of
/// what happens next (may be empty); `rec` is the source's recorded plan, when it was generated
/// here, which supplies the scene description. `identity_refs` are optional images that keep
/// the subject's identity stable.
pub fn plan_extend(
    source: MediaAsset,
    source_has_audio: bool,
    rec: Option<&PlanRecord>,
    identity_refs: Vec<MediaAsset>,
    what_next: &str,
    new_secs: Option<f64>,
    seed: u64,
) -> Result<DirectorPlan, String> {
    if !source.is_video() {
        return Err("Extend needs a video clip.".to_string());
    }
    let (w, h) = (
        source.width - source.width % 32,
        source.height - source.height % 32,
    );
    if w < 256 || h < 256 {
        return Err(format!(
            "This clip is {}×{}; extensions need at least 256 px per side.",
            source.width, source.height
        ));
    }
    let mut identity_refs = identity_refs;
    identity_refs.retain(|a| !a.is_video() && !a.is_audio());
    identity_refs.truncate(9);

    let next = what_next.trim();
    let next = if next.is_empty() {
        EXTEND_DEFAULT_NEXT.to_string()
    } else if identity_refs.is_empty() {
        next.to_string()
    } else {
        normalize_picture_tags(next, identity_refs.len())
    };
    let mut prompt = EXTEND_PREAMBLE.to_string();
    if !identity_refs.is_empty() {
        prompt.push(' ');
        prompt.push_str(EXTEND_IDENTITY_NOTE);
    }
    if let Some(r) = rec {
        prompt.push_str("\n\nScene so far: ");
        prompt.push_str(r.final_prompt.trim());
    }
    prompt.push_str("\n\nWhat happens next: ");
    prompt.push_str(&next);

    let secs = new_secs.unwrap_or(EXTEND_DEFAULT_SECS).clamp(2.0, 10.0);
    let frames = extend_generation_frames(secs);
    let added_secs = f64::from(frames - EXTEND_CONTEXT_FRAMES) / 24.0;
    let total_secs = source.duration_secs.unwrap_or(0.0) + added_secs;
    let notes = format!(
        "{} • continuing {}×{} clip from its last {EXTEND_CONTEXT_FRAMES} frames{} • +{added_secs:.1}s new motion & audio{}",
        WorkflowKind::MinimaxVideoExtend.label(),
        w,
        h,
        if source_has_audio { " + sound" } else { "" },
        if identity_refs.is_empty() {
            String::new()
        } else {
            format!(" • {} identity reference(s)", identity_refs.len())
        }
    );
    Ok(DirectorPlan {
        workflow: WorkflowKind::MinimaxVideoExtend,
        final_prompt: prompt,
        negative_prompt: String::new(),
        width: w,
        height: h,
        seed,
        steps: 8,
        video_frames: frames,
        duration_secs: Some(total_secs),
        effective_refs: identity_refs,
        effective_video_refs: vec![source],
        effective_video_has_audio: vec![source_has_audio],
        audio_guide_ref: None,
        inherited_thread_image: false,
        align_to_source: false,
        hd_upscale_to: None,
        swap_whole_person: false,
        outpaint_pad: [0; 4],
        restore_outside_guide: false,
        notes,
    })
}

pub struct AiDirector {
    http: reqwest::Client,
}

impl Default for AiDirector {
    fn default() -> Self {
        Self::new()
    }
}

impl AiDirector {
    pub fn new() -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(20))
            .build()
            .expect("reqwest client");
        Self { http }
    }

    /// Fast zero-I/O stack prediction used by the queue scheduler for warm-VRAM stack affinity.
    pub fn estimate_target_stack(
        raw_prompt: &str,
        mode: RequestedMode,
        has_explicit_refs: bool,
        has_prev_thread_image: bool,
        has_audio_guide: bool,
        has_video_refs: bool,
    ) -> StackKind {
        if has_audio_guide || has_video_refs {
            return StackKind::MinimaxVideo;
        }
        let lower = raw_prompt.trim().to_ascii_lowercase();
        let wants_video = match mode {
            RequestedMode::Video => true,
            RequestedMode::BestImage | RequestedMode::FastImage | RequestedMode::DepthControl => {
                false
            }
            RequestedMode::Auto => detect_video_intent(&lower),
        };
        if wants_video {
            return StackKind::MinimaxVideo;
        }
        let has_refs =
            has_explicit_refs || (has_prev_thread_image && detect_iterative_edit_intent(&lower));
        match mode {
            RequestedMode::DepthControl => StackKind::MossImage,
            RequestedMode::FastImage => {
                if has_refs && !detect_depth_structure_intent(&lower) {
                    StackKind::MinimaxImage
                } else {
                    StackKind::MossImage
                }
            }
            RequestedMode::BestImage => StackKind::MinimaxImage,
            RequestedMode::Auto | RequestedMode::Video => {
                if has_refs {
                    if detect_depth_structure_intent(&lower) {
                        StackKind::MossImage
                    } else {
                        StackKind::MinimaxImage
                    }
                } else if detect_fast_stylized_draft_intent(&lower) {
                    StackKind::MossImage
                } else {
                    StackKind::MinimaxImage
                }
            }
        }
    }

    pub async fn plan(&self, cfg: &AppConfig, input: &DirectorInput) -> DirectorPlan {
        let trimmed = input.raw_prompt.trim();
        let lower = trimmed.to_ascii_lowercase();

        // 1. Determine whether the user is implicitly editing or animating the latest image in the conversation
        let mut effective_refs = input.explicit_refs.clone();
        let mut effective_video_refs: Vec<MediaAsset> =
            input.explicit_video_refs.iter().take(3).cloned().collect();
        let mut effective_video_has_audio: Vec<bool> = input
            .explicit_video_has_audio
            .iter()
            .take(effective_video_refs.len())
            .copied()
            .collect();
        while effective_video_has_audio.len() < effective_video_refs.len() {
            effective_video_has_audio.push(false);
        }

        let mut inherited_thread_image = false;
        let has_audio_guide = input.audio_guide_ref.is_some();
        let has_video_refs = !effective_video_refs.is_empty();

        let wants_video = if has_audio_guide || has_video_refs {
            true
        } else {
            match input.mode {
                RequestedMode::Video => true,
                RequestedMode::BestImage
                | RequestedMode::FastImage
                | RequestedMode::DepthControl => false,
                RequestedMode::Auto => detect_video_intent(&lower),
            }
        };

        if effective_refs.is_empty()
            && let Some(ref prev_img) = input.latest_thread_image
        {
            let implicit_followup = (wants_video
                && (has_audio_guide || has_video_refs || detect_animate_previous_intent(&lower)))
                || (!wants_video && detect_iterative_edit_intent(&lower));
            if implicit_followup {
                effective_refs.push(prev_img.clone());
                inherited_thread_image = true;
            }
        }

        // Clamp reference counts per workflow capabilities
        let has_highlight_guide = input.highlight_guide_ref.is_some() && !wants_video;
        if has_highlight_guide && effective_refs.len() >= 15 {
            effective_refs.truncate(15);
        }
        let ref_count = effective_refs.len();

        // 2. Choose the optimal workflow
        let swap_target = (has_video_refs
            && effective_refs.len() == 1
            && effective_video_refs.len() == 1
            && !has_audio_guide)
            .then(|| detect_subject_swap_intent(&lower))
            .flatten();
        let workflow = if swap_target.is_some() {
            effective_video_has_audio.truncate(1);
            WorkflowKind::MinimaxVideoSubjectSwap
        } else if has_video_refs {
            effective_refs.truncate(9);
            effective_video_refs.truncate(3);
            effective_video_has_audio.truncate(effective_video_refs.len());
            WorkflowKind::MinimaxVideoRef2VA
        } else if wants_video {
            choose_video_workflow(
                &lower,
                input.video_pair_mode,
                has_audio_guide,
                &mut effective_refs,
            )
        } else if has_highlight_guide && ref_count >= 1 {
            WorkflowKind::MinimaxImageEdit
        } else if ref_count == 1
            && matches!(input.mode, RequestedMode::Auto | RequestedMode::BestImage)
            && detect_outpaint_intent(&lower)
        {
            WorkflowKind::MinimaxImageOutpaint
        } else {
            match input.mode {
                RequestedMode::FastImage => {
                    if ref_count >= 1 && detect_depth_structure_intent(&lower) {
                        effective_refs.truncate(1);
                        WorkflowKind::MossControl
                    } else if ref_count >= 1 {
                        // MOSS T2I doesn't take multi-ref portraits; upgrade seamlessly to MiniMax H3 Edit!
                        effective_refs.truncate(16);
                        WorkflowKind::MinimaxImageEdit
                    } else {
                        WorkflowKind::MossT2I
                    }
                }
                RequestedMode::DepthControl => {
                    if ref_count >= 1 {
                        effective_refs.truncate(1);
                        WorkflowKind::MossControl
                    } else {
                        WorkflowKind::MossT2I
                    }
                }
                RequestedMode::BestImage => {
                    if ref_count >= 1 {
                        effective_refs.truncate(16);
                        WorkflowKind::MinimaxImageEdit
                    } else {
                        WorkflowKind::MinimaxImageT2I
                    }
                }
                RequestedMode::Video => choose_video_workflow(
                    &lower,
                    input.video_pair_mode,
                    has_audio_guide,
                    &mut effective_refs,
                ),
                RequestedMode::Auto => {
                    if ref_count >= 1 {
                        if ref_count == 1 && detect_depth_structure_intent(&lower) {
                            WorkflowKind::MossControl
                        } else {
                            effective_refs.truncate(16);
                            WorkflowKind::MinimaxImageEdit
                        }
                    } else if detect_fast_stylized_draft_intent(&lower) {
                        WorkflowKind::MossT2I
                    } else {
                        WorkflowKind::MinimaxImageT2I
                    }
                }
            }
        };

        let mut guide_pic_index: Option<usize> = None;
        if has_highlight_guide
            && workflow == WorkflowKind::MinimaxImageEdit
            && let Some(ref guide) = input.highlight_guide_ref
        {
            effective_refs.push(guide.clone());
            guide_pic_index = Some(effective_refs.len());
        }

        let final_ref_count = effective_refs.len();

        // 3. Determine resolution (snapped to 32px, or 0x0 auto-match on single-image edit)
        let (width, height, res_note) = choose_dimensions(
            workflow,
            input.aspect,
            &lower,
            &effective_refs,
            &effective_video_refs,
        );

        // 4. Determine steps, seed, and video duration
        let seed = input
            .explicit_seed
            .unwrap_or_else(|| rand::rng().random_range(1..9_999_999_999));

        let steps = match workflow {
            WorkflowKind::MossT2I | WorkflowKind::MossControl => 8,
            WorkflowKind::MinimaxImageT2I
            | WorkflowKind::MinimaxImageEdit
            | WorkflowKind::MinimaxImageOutpaint => 10,
            WorkflowKind::MinimaxVideoT2VA
            | WorkflowKind::MinimaxVideoFL2VA
            | WorkflowKind::MinimaxVideoRef2VA
            | WorkflowKind::MinimaxVideoExtend
            | WorkflowKind::MinimaxVideoSubjectSwap => 8,
        };

        let (video_frames, duration_secs) = if workflow == WorkflowKind::MinimaxVideoSubjectSwap {
            let source_secs = effective_video_refs
                .first()
                .and_then(|v| v.duration_secs)
                .filter(|&d| d > 0.8)
                .unwrap_or(5.2);
            let frames = minimax_frames_within(source_secs);
            (frames, Some(frames_to_seconds(frames)))
        } else if workflow.is_video() {
            let secs = input
                .requested_duration_secs
                .or_else(|| parse_duration_from_prompt(&lower))
                .or_else(|| {
                    // When an audio clip <= 11s is attached (e.g. a voice line or short TikTok meme)
                    // and duration is Auto, match the audio clip's length so the ending isn't cut off;
                    // for full 30s-3m songs, keep the crisp 5.2s default hook unless user picks 7.3s/10s.
                    input
                        .audio_guide_ref
                        .as_ref()
                        .and_then(|a| a.duration_secs)
                        .filter(|&d| d > 0.8 && d <= 11.0)
                        .map(|d| d.clamp(2.5, 10.5))
                })
                .or_else(|| {
                    effective_video_refs
                        .first()
                        .and_then(|v| v.duration_secs)
                        .filter(|&d| d > 0.8)
                        .map(|d| d.clamp(2.5, 10.2))
                })
                .unwrap_or(5.0);
            let frames = seconds_to_minimax_frames(secs);
            (frames, Some(frames_to_seconds(frames)))
        } else {
            (0, None)
        };

        // 5. Build / enrich prompt + normalize `<Picture K>` / `<Video K>` tags when needed
        let base_prompt = if trimmed.is_empty() {
            if has_video_refs && final_ref_count > 0 {
                "Replace the subject in <Video 1> with the person in <Picture 1>, preserving <Video 1>'s motion, camera framing, expressions, and scene lighting.".to_string()
            } else if has_video_refs {
                "Recreate the motion and framing of <Video 1> with crisp cinematic detail and synchronized audio.".to_string()
            } else if has_audio_guide {
                "The person performs and sings expressively in natural lip synchronization with the audio track, subtle head rhythm, and authentic lighting.".to_string()
            } else if workflow == WorkflowKind::MinimaxVideoFL2VA {
                "Smooth cinematic camera movement bringing the scene to life with natural ambient sound.".to_string()
            } else {
                "High-detail cinematic composition, natural lighting.".to_string()
            }
        } else {
            trimmed.to_string()
        };

        let maybe_llm_enriched = if matches!(
            workflow,
            WorkflowKind::MinimaxVideoSubjectSwap | WorkflowKind::MinimaxImageOutpaint
        ) {
            None
        } else {
            self.maybe_enrich_with_llama_swap(cfg, workflow, &base_prompt, final_ref_count)
                .await
        };
        let enriched = maybe_llm_enriched.is_some();
        let working_prompt = maybe_llm_enriched.unwrap_or(base_prompt);

        let final_prompt = if let Some(guide_idx) = guide_pic_index {
            build_highlighted_region_prompt(&working_prompt, final_ref_count - 1, guide_idx)
        } else {
            match workflow {
                WorkflowKind::MinimaxImageEdit => {
                    normalize_picture_tags(&working_prompt, final_ref_count)
                }
                WorkflowKind::MinimaxVideoRef2VA => normalize_video_and_picture_tags(
                    &working_prompt,
                    final_ref_count,
                    &effective_video_has_audio,
                ),
                WorkflowKind::MinimaxVideoSubjectSwap => {
                    build_subject_swap_prompt(&working_prompt, swap_target == Some(true))
                }
                WorkflowKind::MinimaxImageOutpaint => build_outpaint_prompt(&working_prompt),
                _ => working_prompt,
            }
        };

        // 6. Compose transparent human-readable director rationale
        let mut reasons = Vec::new();
        reasons.push(format!("Selected {}", workflow.label()));
        if guide_pic_index.is_some() {
            reasons
                .push("targeted highlighted region (original pixels kept outside it)".to_string());
        } else if inherited_thread_image {
            reasons.push("auto-linked previous chat image as reference".to_string());
        } else if final_ref_count > 0 {
            reasons.push(format!(
                "bound {} reference image{}",
                final_ref_count,
                if final_ref_count == 1 { "" } else { "s" }
            ));
        }
        if !effective_video_refs.is_empty() {
            reasons.push(format!(
                "bound {} reference video{}",
                effective_video_refs.len(),
                if effective_video_refs.len() == 1 {
                    ""
                } else {
                    "s"
                }
            ));
        }
        reasons.push(res_note);
        if has_audio_guide {
            reasons.push("anchored lip-sync audio guide".to_string());
        }
        if let Some(d) = duration_secs {
            reasons.push(format!("{video_frames} frames ({d:.1}s @ 24fps + audio)"));
        }
        if enriched {
            reasons.push("prompt enriched via llama-swap".to_string());
        }

        // Pixel-lock single-reference in-place edits. A highlight guide adds a second picture,
        // and reframing edits (zoom out, new angle, outpaint) must keep their new framing.
        let align_to_source = workflow == WorkflowKind::MinimaxImageEdit
            && final_ref_count == 1
            && guide_pic_index.is_none()
            && !detect_reframe_intent(&lower);
        if align_to_source {
            reasons.push("pixel-locked to <Picture 1>".to_string());
        }
        if let Some(whole) = swap_target {
            reasons.push(format!(
                "SAM 3.1 tracks the {} in <Video 1>; background, camera and sound kept",
                if whole { "person" } else { "head" }
            ));
        }
        let swap_whole_person = swap_target == Some(true);
        let outpaint_pad = if workflow == WorkflowKind::MinimaxImageOutpaint {
            let (w, h) = effective_refs
                .first()
                .map(|r| (r.width, r.height))
                .filter(|&(w, h)| w > 0 && h > 0)
                .unwrap_or((1024, 1024));
            outpaint_padding(w, h, input.aspect, &lower)
        } else {
            [0; 4]
        };

        DirectorPlan {
            workflow,
            final_prompt,
            negative_prompt: String::new(),
            width,
            height,
            seed,
            steps,
            video_frames,
            duration_secs,
            effective_refs,
            effective_video_refs,
            effective_video_has_audio,
            audio_guide_ref: input.audio_guide_ref.clone(),
            inherited_thread_image,
            align_to_source,
            hd_upscale_to: None,
            swap_whole_person,
            outpaint_pad,
            restore_outside_guide: guide_pic_index.is_some(),
            notes: reasons.join(" • "),
        }
    }

    async fn maybe_enrich_with_llama_swap(
        &self,
        cfg: &AppConfig,
        workflow: WorkflowKind,
        prompt: &str,
        ref_count: usize,
    ) -> Option<String> {
        let base_url = cfg.llama_swap_url.as_ref()?;
        let model = cfg.director_llm_model.as_ref()?;

        let sys = if workflow.is_video() {
            "You are a concise cinema prompt director for MiniMax H3 Video+Audio. Rewrite the user's request into 1-3 vivid sentences describing visual motion, camera movement, lighting, and natural ambient/sfx audio. Keep any <Picture N> or @N markers intact. Output ONLY the rewritten prompt."
        } else if ref_count > 0 {
            "You are a concise visual editor prompt director for MiniMax H3 Image. Clarify the user's editing instruction while preserving references (<Picture 1>, <Picture 2>, etc.) and unmentioned subject identity. Output ONLY the rewritten prompt."
        } else {
            "You are a concise photography & art director. Expand short prompts with clear subject detail, composition, and lighting in 1-3 sentences without changing the user's intent or style. Output ONLY the rewritten prompt."
        };

        let endpoint = format!("{}/v1/chat/completions", base_url.trim_end_matches('/'));
        let body = json!({
            "model": model,
            "temperature": 0.4,
            "max_tokens": 220,
            "messages": [
                {"role": "system", "content": sys},
                {"role": "user", "content": prompt}
            ]
        });

        let resp = match self.http.post(&endpoint).json(&body).send().await {
            Ok(r) if r.status().is_success() => r,
            Ok(r) => {
                warn!("llama-swap prompt enrichment returned HTTP {}", r.status());
                return None;
            }
            Err(e) => {
                warn!("llama-swap prompt enrichment skipped: {e}");
                return None;
            }
        };

        let parsed: serde_json::Value = resp.json().await.ok()?;
        let content = parsed["choices"][0]["message"]["content"]
            .as_str()?
            .trim()
            .trim_matches('"')
            .to_string();

        // Free llama-swap VRAM right away so unified 64 GB memory is clear for ComfyUI
        let unload_url = format!("{}/unload", base_url.trim_end_matches('/'));
        let _ = self.http.get(&unload_url).send().await;

        if content.is_empty() {
            None
        } else {
            Some(content)
        }
    }

    /// On-demand composer prompt polisher (`POST /api/polish-prompt`).
    /// Uses `llama-swap` only when configured AND no ComfyUI GPU stack is currently warm/busy
    /// (so polishing a prompt never evicts 50 GB of warm diffusion weights), otherwise falls back
    /// to zero-VRAM deterministic photography/cinema polishing.
    pub async fn polish_prompt(
        &self,
        cfg: &AppConfig,
        raw_prompt: &str,
        mode: RequestedMode,
        ref_count: usize,
        allow_llm: bool,
    ) -> String {
        let trimmed = raw_prompt.trim();
        if trimmed.is_empty() {
            return String::new();
        }
        let lower = trimmed.to_ascii_lowercase();
        let wants_video = mode == RequestedMode::Video
            || (mode == RequestedMode::Auto && detect_video_intent(&lower));
        let representative_wf = if wants_video {
            if ref_count > 0 {
                WorkflowKind::MinimaxVideoFL2VA
            } else {
                WorkflowKind::MinimaxVideoT2VA
            }
        } else if ref_count > 0 {
            WorkflowKind::MinimaxImageEdit
        } else if mode == RequestedMode::FastImage {
            WorkflowKind::MossT2I
        } else {
            WorkflowKind::MinimaxImageT2I
        };

        if allow_llm
            && let Some(llm_out) = self
                .maybe_enrich_with_llama_swap(cfg, representative_wf, trimmed, ref_count)
                .await
        {
            return llm_out;
        }

        polish_prompt_deterministic(trimmed, wants_video, ref_count)
    }
}

pub fn polish_prompt_deterministic(raw: &str, wants_video: bool, ref_count: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }

    // Normalize shorthand `@1`..`@16` into `<Picture 1>`..`<Picture 16>` when references are attached
    let mut base = trimmed.to_string();
    if ref_count > 0 {
        for idx in (1..=ref_count.min(16)).rev() {
            let at_tag = format!("@{idx}");
            let pic_tag = format!("<Picture {idx}>");
            if base.contains(&at_tag) {
                base = base.replace(&at_tag, &pic_tag);
            }
        }
    }

    // Avoid bloating prompts that are already richly detailed
    if base.chars().count() >= 220 {
        return base;
    }

    let clean_core = base.trim_end_matches(['.', '!', ' ']);
    let lower = clean_core.to_ascii_lowercase();

    if wants_video {
        let audio_cue = if lower.contains("rain") || lower.contains("storm") {
            "natural rainfall and distant atmospheric thunder audio"
        } else if lower.contains("ocean") || lower.contains("wave") || lower.contains("sea") {
            "rolling surf, sea spray, and coastal wind audio"
        } else if lower.contains("city") || lower.contains("street") || lower.contains("market") {
            "layered urban ambience and subtle footsteps audio"
        } else if lower.contains("forest") || lower.contains("wind") || lower.contains("mountain") {
            "gentle wind and natural outdoor ambience audio"
        } else if lower.contains("talk") || lower.contains("speak") || lower.contains("sing") {
            "clear expressive voice and natural room acoustics"
        } else {
            "synchronized natural foley and ambient room sound"
        };

        if lower.contains("audio") || lower.contains("sound") {
            format!(
                "{clean_core}. Smooth cinematic camera movement, coherent physical motion, and consistent lighting across frames."
            )
        } else {
            format!(
                "{clean_core}. Smooth cinematic camera movement and natural physical motion, paired with {audio_cue}."
            )
        }
    } else if ref_count > 0 {
        let mentions_pic = lower.contains("<picture ");
        let prefix = if mentions_pic {
            clean_core.to_string()
        } else if ref_count == 1 {
            format!("Using <Picture 1> as reference, {clean_core}")
        } else {
            let tags: Vec<String> = (1..=ref_count.min(4))
                .map(|i| format!("<Picture {i}>"))
                .collect();
            format!("Combining {}, {clean_core}", tags.join(" and "))
        };
        format!(
            "{prefix}, preserving subject identity, natural lighting continuity, and seamless visual blending."
        )
    } else {
        let is_stylized = [
            "anime",
            "manga",
            "illustration",
            "watercolor",
            "oil painting",
            "pixel art",
            "sketch",
            "3d render",
            "comic",
        ]
        .iter()
        .any(|kw| lower.contains(kw));

        if is_stylized {
            format!(
                "{clean_core}, expressive lighting, balanced composition, clean linework, and rich color harmony."
            )
        } else {
            format!(
                "{clean_core}, natural cinematic lighting, balanced composition, crisp focus, and authentic texture."
            )
        }
    }
}

fn choose_video_workflow(
    lower: &str,
    pair_mode: VideoPairMode,
    has_audio_guide: bool,
    refs: &mut Vec<MediaAsset>,
) -> WorkflowKind {
    match refs.len() {
        0 => WorkflowKind::MinimaxVideoT2VA,
        1 => {
            // Single image:
            // - Lip-sync audio guides (`has_audio_guide`) animate the exact portrait (`FL2VA`) unless `<Picture 1>` / `reference` explicitly requests cast mode.
            // - Without an audio guide, if the user places the person into a brand-new environment or action
            //   (e.g. "put her surfing in Hawaii", "walking through a snowy Tokyo street"), automatically
            //   switch to `Ref2VA` so frame 0 opens directly in the new scene instead of morphing out of the photo's room!
            let explicit_ref_tag = lower.contains("reference")
                || lower.contains("<picture 1>")
                || lower.contains("@1");
            if explicit_ref_tag || (!has_audio_guide && detect_new_scene_cast_intent(lower)) {
                WorkflowKind::MinimaxVideoRef2VA
            } else {
                WorkflowKind::MinimaxVideoFL2VA
            }
        }
        2 => {
            let explicit_cast_tags = (lower.contains("<picture 1>")
                && lower.contains("<picture 2>"))
                || (lower.contains("@1") && lower.contains("@2"));
            let explicit_transition_words = lower.contains("last frame")
                || lower.contains("end frame")
                || lower.contains("ending frame")
                || lower.contains("morph into")
                || lower.contains("transition to");
            match pair_mode {
                VideoPairMode::StartEnd if !explicit_cast_tags => WorkflowKind::MinimaxVideoFL2VA,
                VideoPairMode::Characters => WorkflowKind::MinimaxVideoRef2VA,
                VideoPairMode::Auto if explicit_transition_words => WorkflowKind::MinimaxVideoFL2VA,
                VideoPairMode::Auto if !explicit_cast_tags => WorkflowKind::MinimaxVideoFL2VA,
                _ => WorkflowKind::MinimaxVideoRef2VA,
            }
        }
        _ => {
            refs.truncate(9);
            WorkflowKind::MinimaxVideoRef2VA
        }
    }
}

fn aspect_from_dimensions(width: u32, height: u32) -> Option<AspectPreset> {
    if width == 0 || height == 0 {
        return None;
    }
    if height as f64 > width as f64 * 1.18 {
        Some(AspectPreset::Portrait9x16)
    } else if (width as f64 - height as f64).abs() / (width.max(height) as f64) < 0.15 {
        Some(AspectPreset::Square1x1)
    } else {
        Some(AspectPreset::Widescreen16x9)
    }
}

/// Requests to show more of `<Picture 1>` around its current borders.
fn detect_outpaint_intent(lower: &str) -> bool {
    [
        "outpaint",
        "out-paint",
        "uncrop",
        "zoom out",
        "zoomed out",
        "expand the image",
        "expand the picture",
        "expand the photo",
        "expand the canvas",
        "expand the frame",
        "extend the image",
        "extend the picture",
        "extend the photo",
        "extend the canvas",
        "extend the background",
        "extend the scene",
        "widen the",
        "wider view",
        "show more of",
        "show what's around",
        "beyond the edges",
        "beyond the frame",
    ]
    .iter()
    .any(|c| lower.contains(c))
}

/// Pixels to add around a `w`×`h` picture (left, top, right, bottom). An aspect preset or a
/// ratio in the prompt pads just enough to reach that shape; "wider"/"taller"/"full body" pad
/// one axis; anything else zooms out evenly by 1.4×. A canvas that would grow by less than
/// 20% is zoomed out by 1.4× in its requested shape.
pub fn outpaint_padding(w: u32, h: u32, preset: AspectPreset, lower: &str) -> [u32; 4] {
    let (fw, fh) = (f64::from(w), f64::from(h));
    let text_ratio = [
        ("21:9", 21.0 / 9.0),
        ("16:9", 16.0 / 9.0),
        ("3:2", 1.5),
        ("4:3", 4.0 / 3.0),
        ("1:1", 1.0),
        ("square", 1.0),
        ("3:4", 0.75),
        ("2:3", 2.0 / 3.0),
        ("9:16", 9.0 / 16.0),
    ]
    .iter()
    .find(|(k, _)| lower.contains(k))
    .map(|&(_, r)| r);
    let preset_ratio = match preset {
        AspectPreset::Auto => None,
        AspectPreset::Widescreen16x9 => Some(16.0 / 9.0),
        AspectPreset::Square1x1 => Some(1.0),
        AspectPreset::Portrait9x16 => Some(9.0 / 16.0),
        AspectPreset::Photo3x2 => Some(1.5),
        AspectPreset::Portrait2x3 => Some(2.0 / 3.0),
    };
    let full_body = [
        "full body",
        "full-body",
        "head to toe",
        "legs",
        "feet",
        "shoes",
    ]
    .iter()
    .any(|c| lower.contains(c));
    let (mut cw, mut ch) = if let Some(r) = preset_ratio.or(text_ratio) {
        ((fh * r).max(fw), (fw / r).max(fh))
    } else if ["wider", "widen", "panorama", "left and right", "both sides"]
        .iter()
        .any(|c| lower.contains(c))
    {
        (fw * 1.5, fh)
    } else if full_body
        || ["taller", "above and below", "more sky", "the ground"]
            .iter()
            .any(|c| lower.contains(c))
    {
        (fw, fh * 1.5)
    } else {
        (fw * 1.4, fh * 1.4)
    };
    if cw * ch < fw * fh * 1.2 {
        cw *= 1.4;
        ch *= 1.4;
    }
    let pad_w = (cw - fw).round().max(0.0) as u32;
    let pad_h = (ch - fh).round().max(0.0) as u32;
    let (top, bottom) = if full_body {
        let top = pad_h * 15 / 100;
        (top, pad_h - top)
    } else {
        (pad_h / 2, pad_h - pad_h / 2)
    };
    [pad_w / 2, top, pad_w - pad_w / 2, bottom]
}

/// Outpaint prompt from the reference workflow: keep `<Picture 1>` exactly where it is and
/// continue its medium beyond every edge; the user's words describe what the new areas show.
fn build_outpaint_prompt(user: &str) -> String {
    let base = "Outpaint <Picture 1>: extend it into a wider view of the same scene. <Picture 1> stays exactly as it is, at the same position and size. The new areas continue its surroundings seamlessly beyond every edge in exactly the same medium, rendering and look as <Picture 1>: a photograph stays a real photograph with the same camera, lens, depth of field, lighting and color grading; a drawing or painting keeps the same art style. One continuous image.";
    let user = normalize_picture_tags(user.trim(), 1);
    if user.is_empty() {
        base.to_string()
    } else {
        format!("{base} {user}")
    }
}

/// `Some(whole_person)` when a `<Picture 1>` + `<Video 1>` request asks to swap who is in the
/// clip while keeping its scene: face/head wording → head only; actor/person/body wording
/// (without face/head) → whole person. Moving the subject into a new scene stays on Ref2VA.
fn detect_subject_swap_intent(lower: &str) -> Option<bool> {
    let swap_cues = [
        "swap",
        "replace",
        "switch",
        "substitute",
        "put my face",
        "put her face",
        "put his face",
        "faceswap",
        "deepfake",
        "instead of",
    ];
    if !swap_cues.iter().any(|v| lower.contains(v)) {
        return None;
    }
    let scene_change_cues = [
        "background",
        "new scene",
        "new location",
        "different location",
        "different place",
    ];
    if scene_change_cues.iter().any(|c| lower.contains(c))
        && !lower.contains("keep the background")
        && !lower.contains("keep background")
        && !lower.contains("same background")
    {
        return None;
    }
    let whole_cues = ["whole", "body", "outfit", "clothes", "entire"];
    let head_cues = ["face", "head"];
    let person_cues = [
        "actor",
        "actress",
        "person",
        "character",
        "subject",
        "man",
        "woman",
        "guy",
        "girl",
        "dancer",
        "singer",
        "people",
    ];
    if whole_cues.iter().any(|w| lower.contains(w)) {
        Some(true)
    } else if head_cues.iter().any(|w| lower.contains(w)) {
        Some(false)
    } else if person_cues.iter().any(|w| lower.contains(w)) {
        Some(true)
    } else {
        None
    }
}

/// Swap prompt in the reference workflow's form: bind `<Subject 1>` to `<Picture 1>`, then the
/// user's request with tags normalized.
fn build_subject_swap_prompt(user: &str, whole_person: bool) -> String {
    let lead = if whole_person {
        "<Subject 1> is the character represented in <Picture 1>, with <Picture 1>'s face, hair, body and outfit, following the original motion, pose and lighting."
    } else {
        "<Subject 1> is the character represented in <Picture 1>. The video is a close up face of <Subject 1>, keeping the original expression, head motion and lighting."
    };
    let user = normalize_picture_tags(user.trim(), 1);
    format!("{lead} {user}")
}

fn detect_new_scene_cast_intent(lower: &str) -> bool {
    let keep_exact_frame_cues = [
        "keep the background",
        "keep background",
        "same background",
        "same room",
        "this frame",
        "exact frame",
        "camera slowly",
        "camera pans",
        "camera pushes",
        "zoom in",
        "zoom out",
    ];
    if keep_exact_frame_cues.iter().any(|c| lower.contains(c)) {
        return false;
    }
    let new_scene_cues = [
        "put her ",
        "put him ",
        "put them ",
        "place her ",
        "place him ",
        "surfing",
        "swimming",
        "riding a ",
        "driving a ",
        "walking through ",
        "walking down ",
        "running through ",
        "dancing in ",
        "standing in ",
        "sitting in ",
        "on the beach",
        "in space",
        "on mars",
        "in a forest",
        "in a cafe",
        "on a mountain",
    ];
    new_scene_cues.iter().any(|c| lower.contains(c))
}

/// Computes `32px`-snapped video dimensions preserving `src_w : src_h` aspect ratio
/// at the target pixel area (`540p` = `522,240 px` balanced default, `768p` = `1,032,192 px` HD),
/// preventing vertical or horizontal face stretching on `3:4` / `4:5` phone photos.
pub fn fit_video_dimensions_to_source(src_w: u32, src_h: u32, wants_hd: bool) -> (u32, u32) {
    let target_area: f64 = if wants_hd {
        1344.0 * 768.0
    } else {
        960.0 * 544.0
    };
    let ratio = ((src_w as f64) / (src_h.max(1) as f64)).clamp(9.0 / 16.5, 16.5 / 9.0);
    let raw_w = (target_area * ratio).sqrt().round() as u32;
    let raw_h = (target_area / ratio).sqrt().round() as u32;
    (snap_dim_32(raw_w), snap_dim_32(raw_h))
}

fn choose_dimensions(
    workflow: WorkflowKind,
    preset: AspectPreset,
    lower: &str,
    refs: &[MediaAsset],
    video_refs: &[MediaAsset],
) -> (u32, u32, String) {
    // Outpaint: the output is the padded canvas around <Picture 1>.
    if workflow == WorkflowKind::MinimaxImageOutpaint {
        let (w, h) = refs
            .first()
            .map(|r| (r.width, r.height))
            .filter(|&(w, h)| w > 0 && h > 0)
            .unwrap_or((1024, 1024));
        let [l, t, r, b] = outpaint_padding(w, h, preset, lower);
        let (cw, ch) = (w + l + r, h + t + b);
        return (cw, ch, format!("{w}×{h} → {cw}×{ch} canvas"));
    }

    // Subject swaps paste back into the source frames, so the output keeps <Video 1>'s shape.
    if workflow == WorkflowKind::MinimaxVideoSubjectSwap {
        let (w, h) = video_refs
            .first()
            .map(|v| subject_swap_canvas(v.width, v.height))
            .unwrap_or((960, 544));
        return (w, h, format!("{w}×{h} (<Video 1> framing kept)"));
    }

    // Auto-match source resolution for single/multi-ref image editing when aspect is Auto
    if workflow == WorkflowKind::MinimaxImageEdit && preset == AspectPreset::Auto {
        return (0, 0, "auto-matched <Picture 1> aspect".to_string());
    }

    let wants_hd_video = workflow.is_video()
        && (lower.contains("720p")
            || lower.contains("1080p")
            || lower.contains("hd video")
            || lower.contains("high res"));

    // When `Aspect = Auto` on a reference-driven video (`FL2VA` or `<Video 1>` `Ref2VA`),
    // preserve the exact source aspect ratio on a 32px grid (unless the prompt explicitly asked for 16:9 / 9:16 / 1:1).
    let explicit_text_aspect = lower.contains("16:9")
        || lower.contains("9:16")
        || lower.contains("1:1")
        || lower.contains("vertical")
        || lower.contains("widescreen")
        || lower.contains("square");

    if preset == AspectPreset::Auto && !explicit_text_aspect {
        if workflow == WorkflowKind::MinimaxVideoRef2VA
            && let Some(v0) = video_refs.first()
            && v0.width > 0
            && v0.height > 0
        {
            let (sw, sh) = fit_video_dimensions_to_source(v0.width, v0.height, wants_hd_video);
            return (sw, sh, format!("{sw}×{sh} (matched <Video 1> aspect)"));
        }
        if workflow == WorkflowKind::MinimaxVideoFL2VA
            && let Some(r0) = refs.first()
            && r0.width > 0
            && r0.height > 0
        {
            let (sw, sh) = fit_video_dimensions_to_source(r0.width, r0.height, wants_hd_video);
            return (sw, sh, format!("{sw}×{sh} (matched source aspect)"));
        }
    }

    let effective_preset = if preset != AspectPreset::Auto {
        preset
    } else if workflow == WorkflowKind::MinimaxVideoRef2VA
        && let Some(v0) = video_refs.first()
        && let Some(vp) = aspect_from_dimensions(v0.width, v0.height)
    {
        vp
    } else if workflow == WorkflowKind::MinimaxVideoFL2VA
        && let Some(r0) = refs.first()
        && let Some(rp) = aspect_from_dimensions(r0.width, r0.height)
    {
        rp
    } else {
        infer_aspect_from_text(lower)
    };

    let (w, h) = match (workflow, effective_preset) {
        (
            WorkflowKind::MinimaxImageT2I | WorkflowKind::MinimaxImageEdit,
            AspectPreset::Square1x1,
        ) => (1536, 1536),
        (
            WorkflowKind::MinimaxImageT2I | WorkflowKind::MinimaxImageEdit,
            AspectPreset::Portrait9x16,
        ) => (1152, 2048),
        (
            WorkflowKind::MinimaxImageT2I | WorkflowKind::MinimaxImageEdit,
            AspectPreset::Photo3x2,
        ) => (1792, 1216),
        (
            WorkflowKind::MinimaxImageT2I | WorkflowKind::MinimaxImageEdit,
            AspectPreset::Portrait2x3,
        ) => (1216, 1792),
        (WorkflowKind::MinimaxImageT2I | WorkflowKind::MinimaxImageEdit, _) => (2048, 1152),

        // Strix Halo balanced 540p video tier (~3.2x faster 3D spatiotemporal attention than 1344x768),
        // stepping up to 768p HD automatically when requested ("720p" / "hd video").
        (
            WorkflowKind::MinimaxVideoT2VA
            | WorkflowKind::MinimaxVideoFL2VA
            | WorkflowKind::MinimaxVideoRef2VA,
            AspectPreset::Square1x1,
        ) if !wants_hd_video => (736, 736),
        (
            WorkflowKind::MinimaxVideoT2VA
            | WorkflowKind::MinimaxVideoFL2VA
            | WorkflowKind::MinimaxVideoRef2VA,
            AspectPreset::Portrait9x16 | AspectPreset::Portrait2x3,
        ) if !wants_hd_video => (544, 960),
        (
            WorkflowKind::MinimaxVideoT2VA
            | WorkflowKind::MinimaxVideoFL2VA
            | WorkflowKind::MinimaxVideoRef2VA,
            _,
        ) if !wants_hd_video => (960, 544),

        (_, AspectPreset::Square1x1) => (1024, 1024),
        (_, AspectPreset::Portrait9x16) => (768, 1344),
        (_, AspectPreset::Photo3x2) => (1216, 832),
        (_, AspectPreset::Portrait2x3) => (832, 1216),
        (_, _) => (1344, 768),
    };

    let sw = snap_dim_32(w);
    let sh = snap_dim_32(h);
    (sw, sh, format!("{sw}×{sh}"))
}

fn infer_aspect_from_text(lower: &str) -> AspectPreset {
    if lower.contains("9:16")
        || lower.contains("vertical")
        || lower.contains("portrait orientation")
        || lower.contains("phone wallpaper")
        || lower.contains("mobile wallpaper")
    {
        AspectPreset::Portrait9x16
    } else if lower.contains("1:1")
        || lower.contains("square")
        || lower.contains("album cover")
        || lower.contains("app icon")
        || lower.contains("avatar")
    {
        AspectPreset::Square1x1
    } else if lower.contains("3:2") {
        AspectPreset::Photo3x2
    } else if lower.contains("2:3") {
        AspectPreset::Portrait2x3
    } else {
        AspectPreset::Widescreen16x9
    }
}

fn detect_video_intent(lower: &str) -> bool {
    let keywords = [
        "animate",
        "video",
        "short clip",
        "5s clip",
        "movie clip",
        "make it move",
        "bring to life",
        "camera pans",
        "camera pushes",
        "camera tracks",
        "tracking shot",
        "with sound",
        "with audio",
        "timelapse",
        "footage of",
    ];
    keywords.iter().any(|kw| lower.contains(kw))
}

fn detect_animate_previous_intent(lower: &str) -> bool {
    let phrases = [
        "animate",
        "make it move",
        "bring it to life",
        "bring this to life",
        "turn this into",
        "turn it into",
        "from this image",
        "camera slowly",
        "camera pans",
        "camera pushes",
    ];
    phrases.iter().any(|p| lower.contains(p))
}

fn detect_iterative_edit_intent(lower: &str) -> bool {
    let starters = [
        "make the ",
        "make it ",
        "make her ",
        "make him ",
        "change the ",
        "change his ",
        "change her ",
        "change it ",
        "replace the ",
        "remove the ",
        "put her ",
        "put him ",
        "put it ",
        "keep the ",
        "now make ",
        "now add ",
        "now change ",
        "now put ",
        "edit this",
        "edit it",
        "same character",
        "same subject",
        "add sunglasses",
        "swap the ",
        "zoom out",
        "outpaint",
        "uncrop",
    ];
    starters
        .iter()
        .any(|s| lower.starts_with(s) || lower.contains(s))
}

/// Edits that intentionally change framing or geometry; `PixelDriftFix` would undo them.
fn detect_reframe_intent(lower: &str) -> bool {
    let cues = [
        "zoom out",
        "zoom in",
        "zoomed out",
        "wider shot",
        "wide shot",
        "full body",
        "full-body",
        "outpaint",
        "expand the",
        "extend the",
        "uncrop",
        "crop ",
        "reframe",
        "camera angle",
        "different angle",
        "from above",
        "from below",
        "side view",
        "back view",
        "rotate",
        "flip",
        "mirror",
        "new pose",
        "change the pose",
        "change her pose",
        "change his pose",
        "aspect ratio",
        "16:9",
        "9:16",
        "1:1",
        "portrait orientation",
        "landscape orientation",
        "new scene",
        "new background",
        "different background",
        "put her ",
        "put him ",
        "put them ",
        "place her ",
        "place him ",
    ];
    cues.iter().any(|c| lower.contains(c))
}

fn detect_depth_structure_intent(lower: &str) -> bool {
    lower.contains("depth control")
        || lower.contains("depth map")
        || lower.contains("depth structure")
        || lower.contains("preserve depth")
        || lower.contains("moss control")
        || lower.contains("same layout")
        || lower.contains("keep the exact layout")
        || lower.contains("turn this sketch")
        || lower.contains("turn this wireframe")
}

fn detect_fast_stylized_draft_intent(lower: &str) -> bool {
    lower.contains("quick draft") || lower.contains("fast draft") || lower.contains("use moss")
}

fn parse_duration_from_prompt(lower: &str) -> Option<f64> {
    for n in [2u32, 3, 4, 5, 6, 7, 8, 10, 12, 15] {
        let p1 = format!("{n}s ");
        let p2 = format!("{n} sec");
        let p3 = format!("{n}-second");
        let p4 = format!("{n} second");
        if lower.contains(&p1) || lower.contains(&p2) || lower.contains(&p3) || lower.contains(&p4)
        {
            return Some(n as f64);
        }
    }
    None
}

pub fn build_highlighted_region_prompt(
    user_instruction: &str,
    user_ref_count: usize,
    guide_pic_idx: usize,
) -> String {
    let normalized = normalize_picture_tags(user_instruction, user_ref_count.max(1));
    format!(
        "Use <Picture 1> as the clean source image and <Picture {guide_pic_idx}> solely as a location guide: apply the requested edit specifically inside the coral-red highlighted region shown in <Picture {guide_pic_idx}> ({normalized}). Keep everything outside that highlighted area identical to <Picture 1>, with no red highlight marks in the final image."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dummy_asset(id: &str) -> MediaAsset {
        MediaAsset {
            id: id.into(),
            kind: "upload".into(),
            rel_path: format!("uploads/{id}.png"),
            mime_type: "image/png".into(),
            original_name: format!("{id}.png"),
            width: 1920,
            height: 1080,
            duration_secs: None,
            byte_size: 1024,
            sha256: id.into(),
            starred: false,
            created_at: "2026-12-09T00:00:00Z".into(),
        }
    }

    #[tokio::test]
    async fn routes_fresh_t2i_multi_ref_edit_and_conversational_followup() {
        let cfg = AppConfig::from_env();
        let director = AiDirector::new();

        // 1. Fresh photoreal prompt -> MiniMaxImageT2I 2048x1152
        let p1 = director
            .plan(
                &cfg,
                &DirectorInput {
                    raw_prompt: "A lone lighthouse in a storm at dusk".into(),
                    mode: RequestedMode::Auto,
                    aspect: AspectPreset::Auto,
                    requested_duration_secs: None,
                    explicit_refs: vec![],
                    explicit_video_refs: vec![],
                    explicit_video_has_audio: vec![],
                    highlight_guide_ref: None,
                    audio_guide_ref: None,
                    latest_thread_image: None,
                    explicit_seed: Some(42),
                    video_pair_mode: VideoPairMode::Auto,
                },
            )
            .await;
        assert_eq!(p1.workflow, WorkflowKind::MinimaxImageT2I);
        assert_eq!((p1.width, p1.height), (2048, 1152));

        // 2. Follow-up conversational edit with no explicit upload -> auto-inherits latest_thread_image!
        let prev = dummy_asset("prev1");
        let p2 = director
            .plan(
                &cfg,
                &DirectorInput {
                    raw_prompt: "Now change the sky to northern lights".into(),
                    mode: RequestedMode::Auto,
                    aspect: AspectPreset::Auto,
                    requested_duration_secs: None,
                    explicit_refs: vec![],
                    explicit_video_refs: vec![],
                    explicit_video_has_audio: vec![],
                    highlight_guide_ref: None,
                    audio_guide_ref: None,
                    latest_thread_image: Some(prev.clone()),
                    explicit_seed: Some(43),
                    video_pair_mode: VideoPairMode::Auto,
                },
            )
            .await;
        assert_eq!(p2.workflow, WorkflowKind::MinimaxImageEdit);
        assert!(p2.inherited_thread_image);
        assert_eq!(p2.effective_refs.len(), 1);
        assert_eq!((p2.width, p2.height), (0, 0));
        assert!(p2.final_prompt.contains("<Picture 1>"));

        // 3. Follow-up "animate this as a 7 second video" -> auto-inherits prev image into FL2VA!
        let p3 = director
            .plan(
                &cfg,
                &DirectorInput {
                    raw_prompt: "Animate this into a 7 second video with crashing waves audio"
                        .into(),
                    mode: RequestedMode::Auto,
                    aspect: AspectPreset::Auto,
                    requested_duration_secs: None,
                    explicit_refs: vec![],
                    explicit_video_refs: vec![],
                    explicit_video_has_audio: vec![],
                    highlight_guide_ref: None,
                    audio_guide_ref: None,
                    latest_thread_image: Some(prev),
                    explicit_seed: Some(44),
                    video_pair_mode: VideoPairMode::Auto,
                },
            )
            .await;
        assert_eq!(p3.workflow, WorkflowKind::MinimaxVideoFL2VA);
        assert!(p3.inherited_thread_image);
        assert_eq!(p3.video_frames, 175); // 7s -> 17*10 + 5 = 175
        assert_eq!((p3.width, p3.height), (960, 544)); // Balanced 540p default (~3.2x faster on Strix Halo)

        // 3b. Explicit "720p" video prompt steps up to 1344x768 HD tier
        let p3_hd = director
            .plan(
                &cfg,
                &DirectorInput {
                    raw_prompt: "720p ocean storm video with crashing waves".into(),
                    mode: RequestedMode::Video,
                    aspect: AspectPreset::Widescreen16x9,
                    requested_duration_secs: Some(5.0),
                    explicit_refs: vec![],
                    explicit_video_refs: vec![],
                    explicit_video_has_audio: vec![],
                    highlight_guide_ref: None,
                    audio_guide_ref: None,
                    latest_thread_image: None,
                    explicit_seed: Some(440),
                    video_pair_mode: VideoPairMode::Auto,
                },
            )
            .await;
        assert_eq!((p3_hd.width, p3_hd.height), (1344, 768));

        // 4. Multi-ref character video -> Ref2VA
        let p4 = director
            .plan(
                &cfg,
                &DirectorInput {
                    raw_prompt: "Make @1 and @2 walk through a neon market".into(),
                    mode: RequestedMode::Video,
                    aspect: AspectPreset::Auto,
                    requested_duration_secs: Some(5.0),
                    explicit_refs: vec![dummy_asset("a"), dummy_asset("b")],
                    explicit_video_refs: vec![],
                    explicit_video_has_audio: vec![],
                    highlight_guide_ref: None,
                    audio_guide_ref: None,
                    latest_thread_image: None,
                    explicit_seed: Some(45),
                    video_pair_mode: VideoPairMode::Auto,
                },
            )
            .await;
        assert_eq!(p4.workflow, WorkflowKind::MinimaxVideoRef2VA);
        assert!(p4.final_prompt.contains("<Picture 1>"));
        assert!(p4.final_prompt.contains("<Picture 2>"));
        assert_eq!(p4.video_frames, 124);

        // 5. Two frames in Video mode default cleanly to Start -> End keyframe transition (FL2VA),
        //    and switch to Ref2VA when VideoPairMode::Characters is chosen.
        let p5_transition = director
            .plan(
                &cfg,
                &DirectorInput {
                    raw_prompt: "Smooth camera push from daytime to starry night".into(),
                    mode: RequestedMode::Video,
                    aspect: AspectPreset::Auto,
                    requested_duration_secs: Some(5.0),
                    explicit_refs: vec![dummy_asset("start"), dummy_asset("end")],
                    explicit_video_refs: vec![],
                    explicit_video_has_audio: vec![],
                    highlight_guide_ref: None,
                    audio_guide_ref: None,
                    latest_thread_image: None,
                    explicit_seed: Some(46),
                    video_pair_mode: VideoPairMode::StartEnd,
                },
            )
            .await;
        assert_eq!(p5_transition.workflow, WorkflowKind::MinimaxVideoFL2VA);
        assert_eq!(p5_transition.effective_refs.len(), 2);

        let p5_cast = director
            .plan(
                &cfg,
                &DirectorInput {
                    raw_prompt: "Two friends talking at a cafe table".into(),
                    mode: RequestedMode::Video,
                    aspect: AspectPreset::Auto,
                    requested_duration_secs: Some(5.0),
                    explicit_refs: vec![dummy_asset("char1"), dummy_asset("char2")],
                    explicit_video_refs: vec![],
                    explicit_video_has_audio: vec![],
                    highlight_guide_ref: None,
                    audio_guide_ref: None,
                    latest_thread_image: None,
                    explicit_seed: Some(47),
                    video_pair_mode: VideoPairMode::Characters,
                },
            )
            .await;
        assert_eq!(p5_cast.workflow, WorkflowKind::MinimaxVideoRef2VA);

        // 6. Highlighted region marker binds [clean_photo, red_highlighted_guide] into MiniMaxImageEdit
        let p6_highlight = director
            .plan(
                &cfg,
                &DirectorInput {
                    raw_prompt: "replace this sign with a wooden bakery signboard".into(),
                    mode: RequestedMode::Auto,
                    aspect: AspectPreset::Auto,
                    requested_duration_secs: None,
                    explicit_refs: vec![dummy_asset("clean_photo")],
                    explicit_video_refs: vec![],
                    explicit_video_has_audio: vec![],
                    highlight_guide_ref: Some(dummy_asset("highlighted_guide")),
                    audio_guide_ref: None,
                    latest_thread_image: None,
                    explicit_seed: Some(48),
                    video_pair_mode: VideoPairMode::Auto,
                },
            )
            .await;
        assert_eq!(p6_highlight.workflow, WorkflowKind::MinimaxImageEdit);
        assert_eq!(p6_highlight.effective_refs.len(), 2);
        assert!(p6_highlight.final_prompt.contains("<Picture 1>"));
        assert!(p6_highlight.final_prompt.contains("<Picture 2>"));
        assert!(
            p6_highlight
                .final_prompt
                .contains("coral-red highlighted region")
        );

        // 7. Attached audio song guide in Auto mode routes straight to MinimaxVideoFL2VA lip-sync,
        //    preserving true 3:4 portrait aspect (`640x832`) instead of stretching to 9:16 (`544x960`)
        //    and auto-matching short audio clip duration (`8.8s` -> `226` frames) when duration is Auto!
        let mut song_asset = dummy_asset("tiktok_song");
        song_asset.kind = "upload_audio".into();
        song_asset.mime_type = "audio/mpeg".into();
        song_asset.original_name = "song.mp3".into();
        song_asset.duration_secs = Some(8.78);
        let mut portrait_asset = dummy_asset("portrait");
        portrait_asset.width = 1036;
        portrait_asset.height = 1318;

        let p7_sing = director
            .plan(
                &cfg,
                &DirectorInput {
                    raw_prompt: "Sing this song expressively towards the camera".into(),
                    mode: RequestedMode::Auto,
                    aspect: AspectPreset::Auto,
                    requested_duration_secs: None,
                    explicit_refs: vec![portrait_asset.clone()],
                    explicit_video_refs: vec![],
                    explicit_video_has_audio: vec![],
                    highlight_guide_ref: None,
                    audio_guide_ref: Some(song_asset),
                    latest_thread_image: None,
                    explicit_seed: Some(49),
                    video_pair_mode: VideoPairMode::Auto,
                },
            )
            .await;
        assert_eq!(p7_sing.workflow, WorkflowKind::MinimaxVideoFL2VA);
        assert_eq!((p7_sing.width, p7_sing.height), (640, 800));
        assert_eq!(p7_sing.video_frames, 226);
        assert!(p7_sing.audio_guide_ref.is_some());
        assert!(p7_sing.notes.contains("anchored lip-sync audio guide"));

        // 7b. Placing a single portrait into a brand-new environment ("surfing in Hawaii") without an audio guide
        //     automatically routes to `Ref2VA` so frame 0 opens directly in the new scene!
        let p7_new_scene = director
            .plan(
                &cfg,
                &DirectorInput {
                    raw_prompt: "Put her surfing a giant wave in Hawaii at golden hour".into(),
                    mode: RequestedMode::Video,
                    aspect: AspectPreset::Auto,
                    requested_duration_secs: None,
                    explicit_refs: vec![portrait_asset],
                    explicit_video_refs: vec![],
                    explicit_video_has_audio: vec![],
                    highlight_guide_ref: None,
                    audio_guide_ref: None,
                    latest_thread_image: None,
                    explicit_seed: Some(490),
                    video_pair_mode: VideoPairMode::Auto,
                },
            )
            .await;
        assert_eq!(p7_new_scene.workflow, WorkflowKind::MinimaxVideoRef2VA);
        assert!(p7_new_scene.final_prompt.contains("<Picture 1>"));

        // 8. Reference video + portrait photo routes to MinimaxVideoRef2VA, matching <Video 1>'s vertical aspect!
        let mut square_headshot = dummy_asset("my_headshot");
        square_headshot.width = 1024;
        square_headshot.height = 1024;
        let mut actor_clip = dummy_asset("actor_clip");
        actor_clip.kind = "upload_video".into();
        actor_clip.mime_type = "video/mp4".into();
        actor_clip.width = 1080;
        actor_clip.height = 1920;
        actor_clip.duration_secs = Some(5.2);

        let p8_swap = director
            .plan(
                &cfg,
                &DirectorInput {
                    raw_prompt: "Replace the actor's face in the video with my photo".into(),
                    mode: RequestedMode::Auto,
                    aspect: AspectPreset::Auto,
                    requested_duration_secs: None,
                    explicit_refs: vec![square_headshot],
                    explicit_video_refs: vec![actor_clip],
                    explicit_video_has_audio: vec![true],
                    highlight_guide_ref: None,
                    audio_guide_ref: None,
                    latest_thread_image: None,
                    explicit_seed: Some(50),
                    video_pair_mode: VideoPairMode::Auto,
                },
            )
            .await;
        // A face swap that keeps the clip's scene goes to the SAM 3.1 tracked swap, which
        // pastes back into <Video 1>'s own frames (portrait, 540p tier, source length).
        assert_eq!(p8_swap.workflow, WorkflowKind::MinimaxVideoSubjectSwap);
        assert_eq!((p8_swap.width, p8_swap.height), (544, 960));
        assert_eq!(p8_swap.video_frames, 107);
        assert!(!p8_swap.swap_whole_person);
        assert!(
            p8_swap
                .final_prompt
                .starts_with("<Subject 1> is the character represented in <Picture 1>.")
        );
        assert!(p8_swap.notes.contains("SAM 3.1 tracks the head"));
        assert_eq!(p8_swap.effective_video_has_audio, vec![true]);
    }

    #[test]
    fn subject_swap_intent_needs_swap_wording_and_a_kept_scene() {
        assert_eq!(
            detect_subject_swap_intent("swap her face with <picture 1>"),
            Some(false)
        );
        assert_eq!(
            detect_subject_swap_intent("replace the head of the singer"),
            Some(false)
        );
        assert_eq!(
            detect_subject_swap_intent("replace the dancer with @1"),
            Some(true)
        );
        assert_eq!(
            detect_subject_swap_intent("swap the actor's whole body and outfit for picture 1"),
            Some(true)
        );
        assert_eq!(
            detect_subject_swap_intent("swap the actor, keep the background"),
            Some(true)
        );
        assert_eq!(
            detect_subject_swap_intent("put the woman on a beach at sunset"),
            None
        );
        assert_eq!(
            detect_subject_swap_intent("replace the actor and give it a new background"),
            None
        );
        assert_eq!(
            detect_subject_swap_intent("make picture 1 dance like video 1"),
            None
        );
        assert_eq!(minimax_frames_within(5.2), 107);
        assert_eq!(minimax_frames_within(30.0), 243);
        assert_eq!(minimax_frames_within(0.5), 22);
    }

    #[test]
    fn deterministic_prompt_polisher_adapts_to_photo_stylized_edit_and_video() {
        // 1. Short photoreal prompt
        let photo = polish_prompt_deterministic("mountain cabin at dusk", false, 0);
        assert!(photo.contains("mountain cabin at dusk"));
        assert!(photo.contains("natural cinematic lighting"));

        // 2. Stylized anime prompt avoids forcing camera/photo cliches
        let anime = polish_prompt_deterministic("anime girl reading by window", false, 0);
        assert!(anime.contains("clean linework"));

        // 3. Multi-reference edit normalizes @1/@2 and preserves identity
        let edit = polish_prompt_deterministic("put @1 in the coat from @2", false, 2);
        assert!(edit.contains("<Picture 1>"));
        assert!(edit.contains("<Picture 2>"));
        assert!(edit.contains("preserving subject identity"));

        // 4. Video+Audio adds motion & context-aware audio cues
        let video = polish_prompt_deterministic("waves hitting dark cliffs", true, 0);
        assert!(video.contains("Smooth cinematic camera movement"));
        assert!(video.contains("surf"));
    }

    fn edit_input(prompt: &str, refs: Vec<MediaAsset>) -> DirectorInput {
        DirectorInput {
            raw_prompt: prompt.into(),
            mode: RequestedMode::Auto,
            aspect: AspectPreset::Auto,
            requested_duration_secs: None,
            explicit_refs: refs,
            explicit_video_refs: vec![],
            explicit_video_has_audio: vec![],
            highlight_guide_ref: None,
            audio_guide_ref: None,
            latest_thread_image: None,
            explicit_seed: Some(1),
            video_pair_mode: VideoPairMode::Auto,
        }
    }

    #[tokio::test]
    async fn pixel_lock_only_for_single_reference_in_place_edits() {
        let mut cfg = AppConfig::from_env();
        cfg.llama_swap_url = None;
        let director = AiDirector::new();

        let in_place = director
            .plan(
                &cfg,
                &edit_input("make the jacket red", vec![dummy_asset("p")]),
            )
            .await;
        assert_eq!(in_place.workflow, WorkflowKind::MinimaxImageEdit);
        assert!(in_place.align_to_source);

        let reframe = director
            .plan(
                &cfg,
                &edit_input("zoom out to show her full body", vec![dummy_asset("p")]),
            )
            .await;
        assert!(!reframe.align_to_source);

        let composite = director
            .plan(
                &cfg,
                &edit_input(
                    "put the hat from @2 on @1",
                    vec![dummy_asset("a"), dummy_asset("b")],
                ),
            )
            .await;
        assert!(!composite.align_to_source);

        let highlighted = director
            .plan(
                &cfg,
                &DirectorInput {
                    highlight_guide_ref: Some(dummy_asset("guide")),
                    ..edit_input("make this sign wooden", vec![dummy_asset("p")])
                },
            )
            .await;
        assert!(!highlighted.align_to_source);
    }

    #[test]
    fn hd_upgrade_replays_the_recorded_plan_once() {
        let rec = PlanRecord {
            workflow: WorkflowKind::MinimaxVideoFL2VA,
            final_prompt: "She turns and smiles".into(),
            width: 544,
            height: 960,
            seed: 4242,
            steps: 8,
            video_frames: 124,
            ref_asset_ids: vec!["p".into()],
            video_ref_asset_ids: vec![],
            video_has_audio: vec![],
            audio_guide_asset_id: None,
            hd_upscale_to: None,
        };
        let json = serde_json::to_string(&rec).unwrap();
        assert_eq!(serde_json::from_str::<PlanRecord>(&json).unwrap(), rec);

        let plan = plan_hd_upgrade(&rec, vec![dummy_asset("p")], vec![], None).unwrap();
        assert_eq!(plan.workflow, WorkflowKind::MinimaxVideoFL2VA);
        assert_eq!(plan.seed, 4242);
        assert_eq!((plan.width, plan.height), (544, 960));
        assert_eq!(plan.hd_upscale_to, Some((768, 1344)));
        assert_eq!(plan.final_prompt, rec.final_prompt);
        assert_eq!(plan.to_record().hd_upscale_to, Some((768, 1344)));

        let again = plan_hd_upgrade(&plan.to_record(), vec![dummy_asset("p")], vec![], None);
        assert!(again.is_err(), "an upgraded clip is not upgraded twice");

        let already_hd = PlanRecord {
            width: 1344,
            height: 768,
            ..rec.clone()
        };
        assert!(plan_hd_upgrade(&already_hd, vec![], vec![], None).is_err());
        let image = PlanRecord {
            workflow: WorkflowKind::MinimaxImageT2I,
            ..rec
        };
        assert!(plan_hd_upgrade(&image, vec![], vec![], None).is_err());

        // Older rows without the field still deserialize.
        let legacy = r#"{"workflow":"minimax_video_t2va","final_prompt":"x","width":960,"height":544,"seed":1,"steps":8,"video_frames":124}"#;
        assert!(serde_json::from_str::<PlanRecord>(legacy).is_ok());
    }

    #[test]
    fn extend_plan_keeps_the_scene_and_crops_to_the_32px_grid() {
        let clip = MediaAsset {
            kind: "generated_video".into(),
            mime_type: "video/mp4".into(),
            rel_path: "outputs/clip.mp4".into(),
            width: 970,
            height: 544,
            duration_secs: Some(5.2),
            ..dummy_asset("clip")
        };
        let rec = PlanRecord {
            workflow: WorkflowKind::MinimaxVideoRef2VA,
            final_prompt: "A fox trots through snow".into(),
            width: 960,
            height: 544,
            seed: 1,
            steps: 8,
            video_frames: 124,
            ref_asset_ids: vec![],
            video_ref_asset_ids: vec![],
            video_has_audio: vec![],
            audio_guide_asset_id: None,
            hd_upscale_to: None,
        };
        let plan = plan_extend(
            clip.clone(),
            true,
            Some(&rec),
            vec![dummy_asset("face")],
            "it jumps over @1's log",
            None,
            77,
        )
        .unwrap();
        assert_eq!(plan.workflow, WorkflowKind::MinimaxVideoExtend);
        assert_eq!((plan.width, plan.height), (960, 544));
        assert_eq!(plan.video_frames, 175);
        assert_eq!(plan.seed, 77);
        assert!(
            plan.final_prompt
                .starts_with("Continue directly from the final moment")
        );
        assert!(
            plan.final_prompt
                .contains("Scene so far: A fox trots through snow")
        );
        assert!(plan.final_prompt.contains("<Picture 1>"));
        assert!(
            plan.final_prompt
                .contains("identity/appearance references only")
        );
        assert_eq!(plan.effective_video_refs[0].id, "clip");
        assert_eq!(plan.effective_video_has_audio, vec![true]);
        let total = plan.duration_secs.unwrap();
        assert!((total - (5.2 + 136.0 / 24.0)).abs() < 1e-9);

        let bare = plan_extend(clip.clone(), false, None, vec![], "  ", Some(3.0), 5).unwrap();
        assert!(
            bare.final_prompt
                .contains("Continue the exact motion and sound")
        );
        assert!(!bare.final_prompt.contains("identity/appearance"));
        assert_eq!(bare.video_frames, extend_generation_frames(3.0));

        let still = dummy_asset("photo");
        assert!(plan_extend(still, false, None, vec![], "", None, 1).is_err());
        let ext_rec = PlanRecord {
            workflow: WorkflowKind::MinimaxVideoExtend,
            ..rec
        };
        assert!(plan_hd_upgrade(&ext_rec, vec![], vec![], None).is_err());
    }

    #[tokio::test]
    async fn outpaint_routes_single_picture_zoom_outs_and_sizes_the_canvas() {
        assert!(detect_outpaint_intent("zoom out and show the whole street"));
        assert!(detect_outpaint_intent("outpaint this to 16:9"));
        assert!(!detect_outpaint_intent("make the sky purple"));

        // Even zoom-out: 1.4x per side, centered.
        assert_eq!(
            outpaint_padding(1000, 1000, AspectPreset::Auto, "zoom out"),
            [200, 200, 200, 200]
        );
        // Portrait to 16:9 pads only the width.
        let [l, t, r, b] = outpaint_padding(900, 1600, AspectPreset::Auto, "outpaint to 16:9");
        assert_eq!((t, b), (0, 0));
        assert_eq!(900 + l + r, 2844);
        // The preset wins over the prompt; same-shape requests still zoom out.
        let [l, t, r, b] = outpaint_padding(1000, 1000, AspectPreset::Square1x1, "outpaint 16:9");
        assert_eq!((l + r, t + b), (400, 400));
        // Full body pads mostly below.
        let [l, t, r, b] =
            outpaint_padding(1000, 1000, AspectPreset::Auto, "zoom out to full body");
        assert_eq!((l, r), (0, 0));
        assert!(b > t * 5);

        let mut photo = dummy_asset("photo");
        photo.width = 1024;
        photo.height = 768;
        let input = edit_input("zoom out to show the whole room", vec![photo]);
        let mut cfg = AppConfig::from_env();
        cfg.llama_swap_url = None;
        let plan = AiDirector::new().plan(&cfg, &input).await;
        assert_eq!(plan.workflow, WorkflowKind::MinimaxImageOutpaint);
        assert_eq!(plan.outpaint_pad, [205, 153, 205, 154]);
        assert_eq!((plan.width, plan.height), (1434, 1075));
        assert!(plan.final_prompt.starts_with("Outpaint <Picture 1>"));
        assert!(
            plan.final_prompt
                .ends_with("zoom out to show the whole room")
        );
        assert!(!plan.align_to_source);
    }
}
