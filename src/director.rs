use std::time::Duration;

use rand::Rng;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tracing::warn;

use crate::{
    config::AppConfig,
    db::MediaAsset,
    workflows::{
        WorkflowKind, frames_to_seconds, normalize_picture_tags, seconds_to_minimax_frames,
        snap_dim_32,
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

#[derive(Debug, Clone)]
pub struct DirectorInput {
    pub raw_prompt: String,
    pub mode: RequestedMode,
    pub aspect: AspectPreset,
    pub requested_duration_secs: Option<f64>,
    pub explicit_refs: Vec<MediaAsset>,
    pub latest_thread_image: Option<MediaAsset>,
    pub explicit_seed: Option<u64>,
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

    pub async fn plan(&self, cfg: &AppConfig, input: &DirectorInput) -> DirectorPlan {
        let trimmed = input.raw_prompt.trim();
        let lower = trimmed.to_ascii_lowercase();

        // 1. Determine whether the user is implicitly editing or animating the latest image in the conversation
        let mut effective_refs = input.explicit_refs.clone();
        let mut inherited_thread_image = false;

        let wants_video = match input.mode {
            RequestedMode::Video => true,
            RequestedMode::BestImage | RequestedMode::FastImage | RequestedMode::DepthControl => {
                false
            }
            RequestedMode::Auto => detect_video_intent(&lower),
        };

        if effective_refs.is_empty()
            && let Some(ref prev_img) = input.latest_thread_image
        {
            let implicit_followup = (wants_video && detect_animate_previous_intent(&lower))
                || (!wants_video && detect_iterative_edit_intent(&lower));
            if implicit_followup {
                effective_refs.push(prev_img.clone());
                inherited_thread_image = true;
            }
        }

        // Clamp reference counts per workflow capabilities
        let ref_count = effective_refs.len();

        // 2. Choose the optimal workflow
        let workflow = match input.mode {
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
            RequestedMode::Video => choose_video_workflow(&lower, &mut effective_refs),
            RequestedMode::Auto => {
                if wants_video {
                    choose_video_workflow(&lower, &mut effective_refs)
                } else if ref_count >= 1 {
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
        };

        let final_ref_count = effective_refs.len();

        // 3. Determine resolution (snapped to 32px, or 0x0 auto-match on single-image edit)
        let (width, height, res_note) =
            choose_dimensions(workflow, input.aspect, &lower, &effective_refs);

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
                .unwrap_or(5.0);
            let frames = seconds_to_minimax_frames(secs);
            (frames, Some(frames_to_seconds(frames)))
        } else {
            (0, None)
        };

        // 5. Build / enrich prompt + normalize `<Picture K>` tags when needed
        let base_prompt = if trimmed.is_empty() {
            if workflow == WorkflowKind::MinimaxVideoFL2VA {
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

        let final_prompt = match workflow {
            WorkflowKind::MinimaxImageEdit | WorkflowKind::MinimaxVideoRef2VA => {
                normalize_picture_tags(&working_prompt, final_ref_count)
            }
            _ => working_prompt,
        };

        // 6. Compose transparent human-readable director rationale
        let mut reasons = Vec::new();
        reasons.push(format!("Selected {}", workflow.label()));
        if inherited_thread_image {
            reasons.push("auto-linked previous chat image as reference".to_string());
        } else if final_ref_count > 0 {
            reasons.push(format!(
                "bound {} reference image{}",
                final_ref_count,
                if final_ref_count == 1 { "" } else { "s" }
            ));
        }
        reasons.push(res_note);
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
}

fn choose_video_workflow(lower: &str, refs: &mut Vec<MediaAsset>) -> WorkflowKind {
    match refs.len() {
        0 => WorkflowKind::MinimaxVideoT2VA,
        1 => {
            // Single image -> FL2VA animates that exact frame unless user explicitly asks for character cast reference in a brand-new scene
            if lower.contains("reference") || lower.contains("<picture 1>") || lower.contains("@1")
            {
                WorkflowKind::MinimaxVideoRef2VA
            } else {
                WorkflowKind::MinimaxVideoFL2VA
            }
        }
        2 if (lower.contains("last frame")
            || lower.contains("end frame")
            || lower.contains("ending frame")
            || lower.contains("morph into")
            || lower.contains("transition to")) =>
        {
            WorkflowKind::MinimaxVideoFL2VA
        }
        _ => {
            refs.truncate(9);
            WorkflowKind::MinimaxVideoRef2VA
        }
    }
}

fn choose_dimensions(
    workflow: WorkflowKind,
    preset: AspectPreset,
    lower: &str,
    refs: &[MediaAsset],
) -> (u32, u32, String) {
    // Auto-match source resolution for single/multi-ref image editing when aspect is Auto
    if workflow == WorkflowKind::MinimaxImageEdit && preset == AspectPreset::Auto {
        return (0, 0, "auto-matched <Picture 1> aspect".to_string());
    }

    let effective_preset = if preset != AspectPreset::Auto {
        preset
    } else if workflow == WorkflowKind::MinimaxVideoFL2VA && !refs.is_empty() {
        let r = &refs[0];
        if r.width > 0 && r.height > 0 {
            if r.height as f64 > r.width as f64 * 1.18 {
                AspectPreset::Portrait9x16
            } else if (r.width as f64 - r.height as f64).abs() / (r.width.max(r.height) as f64)
                < 0.15
            {
                AspectPreset::Square1x1
            } else {
                AspectPreset::Widescreen16x9
            }
        } else {
            infer_aspect_from_text(lower)
        }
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
                    latest_thread_image: None,
                    explicit_seed: Some(42),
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
                    latest_thread_image: Some(prev.clone()),
                    explicit_seed: Some(43),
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
                    latest_thread_image: Some(prev),
                    explicit_seed: Some(44),
                },
            )
            .await;
        assert_eq!(p3.workflow, WorkflowKind::MinimaxVideoFL2VA);
        assert!(p3.inherited_thread_image);
        assert_eq!(p3.video_frames, 175); // 7s -> 17*10 + 5 = 175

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
                    latest_thread_image: None,
                    explicit_seed: Some(45),
                },
            )
            .await;
        assert_eq!(p4.workflow, WorkflowKind::MinimaxVideoRef2VA);
        assert!(p4.final_prompt.contains("<Picture 1>"));
        assert!(p4.final_prompt.contains("<Picture 2>"));
        assert_eq!(p4.video_frames, 124);
    }
}
