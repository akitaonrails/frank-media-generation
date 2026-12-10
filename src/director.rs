use std::time::Duration;

use rand::Rng;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tracing::warn;

use crate::{
    config::{AppConfig, StackKind},
    db::MediaAsset,
    workflows::{
        WorkflowKind, frames_to_seconds, normalize_picture_tags, normalize_video_and_picture_tags,
        seconds_to_minimax_frames, snap_dim_32,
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
    pub notes: String,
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
        let workflow = if has_video_refs {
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
            WorkflowKind::MinimaxImageT2I | WorkflowKind::MinimaxImageEdit => 10,
            WorkflowKind::MinimaxVideoT2VA
            | WorkflowKind::MinimaxVideoFL2VA
            | WorkflowKind::MinimaxVideoRef2VA => 8,
        };

        let (video_frames, duration_secs) = if workflow.is_video() {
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

        let maybe_llm_enriched = self
            .maybe_enrich_with_llama_swap(cfg, workflow, &base_prompt, final_ref_count)
            .await;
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
                _ => working_prompt,
            }
        };

        // 6. Compose transparent human-readable director rationale
        let mut reasons = Vec::new();
        reasons.push(format!("Selected {}", workflow.label()));
        if guide_pic_index.is_some() {
            reasons.push("targeted highlighted region".to_string());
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
    ];
    starters
        .iter()
        .any(|s| lower.starts_with(s) || lower.contains(s))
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
        assert_eq!(p8_swap.workflow, WorkflowKind::MinimaxVideoRef2VA);
        assert_eq!((p8_swap.width, p8_swap.height), (544, 960));
        assert!(p8_swap.final_prompt.contains("<Picture 1>"));
        assert!(p8_swap.final_prompt.contains("<Video 1>"));
        assert!(p8_swap.final_prompt.contains("<Audio 1>"));
        assert!(p8_swap.notes.contains("bound 1 reference video"));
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
}
