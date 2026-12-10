use anyhow::{Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::config::StackKind;

const MOSS_T2I_JSON: &str = include_str!("../workflows/moss_t2i.json");
const MOSS_CONTROL_JSON: &str = include_str!("../workflows/moss_control.json");
const MINIMAX_IMAGE_T2I_JSON: &str = include_str!("../workflows/minimax_image_t2i.json");
const MINIMAX_IMAGE_EDIT_JSON: &str = include_str!("../workflows/minimax_image_edit.json");
const MINIMAX_VIDEO_T2VA_JSON: &str = include_str!("../workflows/minimax_video_t2va.json");
const MINIMAX_VIDEO_FL2VA_JSON: &str = include_str!("../workflows/minimax_video_fl2va.json");
const MINIMAX_VIDEO_REF2VA_JSON: &str = include_str!("../workflows/minimax_video_ref2va.json");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowKind {
    #[default]
    #[serde(rename = "moss_t2i")]
    MossT2I,
    MossControl,
    #[serde(rename = "minimax_image_t2i")]
    MinimaxImageT2I,
    MinimaxImageEdit,
    /// Extend `<Picture 1>` beyond its borders (padded canvas, anchored source, detail pass).
    MinimaxImageOutpaint,
    #[serde(rename = "minimax_video_t2va")]
    MinimaxVideoT2VA,
    #[serde(rename = "minimax_video_fl2va")]
    MinimaxVideoFL2VA,
    #[serde(rename = "minimax_video_ref2va")]
    MinimaxVideoRef2VA,
    /// Continue an existing clip: masked AV context from its last 39 frames, stitched output.
    MinimaxVideoExtend,
    /// Swap the tracked head/person of `<Video 1>` for `<Picture 1>`; everything outside the
    /// SAM 3.1 mask (background, camera, sound) is kept from the source clip.
    MinimaxVideoSubjectSwap,
}

impl WorkflowKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::MossT2I => "moss_t2i",
            Self::MossControl => "moss_control",
            Self::MinimaxImageT2I => "minimax_image_t2i",
            Self::MinimaxImageEdit => "minimax_image_edit",
            Self::MinimaxImageOutpaint => "minimax_image_outpaint",
            Self::MinimaxVideoT2VA => "minimax_video_t2va",
            Self::MinimaxVideoFL2VA => "minimax_video_fl2va",
            Self::MinimaxVideoRef2VA => "minimax_video_ref2va",
            Self::MinimaxVideoExtend => "minimax_video_extend",
            Self::MinimaxVideoSubjectSwap => "minimax_video_subject_swap",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::MossT2I => "MOSS Image • 8-Step Turbo",
            Self::MossControl => "MOSS Image • Depth Structure Control",
            Self::MinimaxImageT2I => "MiniMax H3 Image • High-Res T2I",
            Self::MinimaxImageEdit => "MiniMax H3 Image • Multi-Ref Edit",
            Self::MinimaxImageOutpaint => "MiniMax H3 Image • Outpaint",
            Self::MinimaxVideoT2VA => "MiniMax H3 Video+Audio • Text-to-Video",
            Self::MinimaxVideoFL2VA => "MiniMax H3 Video+Audio • Frame Animation",
            Self::MinimaxVideoRef2VA => "MiniMax H3 Video+Audio • Multi-Ref Cast",
            Self::MinimaxVideoExtend => "MiniMax H3 Video+Audio • Extend Clip",
            Self::MinimaxVideoSubjectSwap => "MiniMax H3 Video • SAM 3.1 Tracked Subject Swap",
        }
    }

    pub fn stack(&self) -> StackKind {
        match self {
            Self::MossT2I | Self::MossControl => StackKind::MossImage,
            Self::MinimaxImageT2I | Self::MinimaxImageEdit | Self::MinimaxImageOutpaint => {
                StackKind::MinimaxImage
            }
            Self::MinimaxVideoT2VA
            | Self::MinimaxVideoFL2VA
            | Self::MinimaxVideoRef2VA
            | Self::MinimaxVideoExtend
            | Self::MinimaxVideoSubjectSwap => StackKind::MinimaxVideo,
        }
    }

    pub fn is_video(&self) -> bool {
        matches!(
            self,
            Self::MinimaxVideoT2VA
                | Self::MinimaxVideoFL2VA
                | Self::MinimaxVideoRef2VA
                | Self::MinimaxVideoExtend
                | Self::MinimaxVideoSubjectSwap
        )
    }

    /// Fresh single-pass generations that "Upgrade to HD" can replay as a two-stage render.
    pub fn supports_hd_upgrade(&self) -> bool {
        matches!(
            self,
            Self::MinimaxVideoT2VA | Self::MinimaxVideoFL2VA | Self::MinimaxVideoRef2VA
        )
    }

    pub fn output_node_id(&self) -> &'static str {
        "90"
    }

    /// VHS_VideoCombine reports MP4 files under `"gifs"` in ComfyUI `/history/{id}`,
    /// whereas SaveImage reports PNG files under `"images"`.
    pub fn history_output_key(&self) -> &'static str {
        if self.is_video() { "gifs" } else { "images" }
    }
}

/// Snap an explicit pixel dimension to a multiple of 32 (minimum 256px).
pub fn snap_dim_32(px: u32) -> u32 {
    let clamped = px.clamp(256, 4096);
    ((clamped + 16) / 32) * 32
}

/// MiniMax H3 Video 24 fps frame-length rule: `length = 17 * k + 5`.
pub fn seconds_to_minimax_frames(seconds: f64) -> u32 {
    let clamped_secs = seconds.clamp(0.5, 15.5);
    let raw = (clamped_secs * 24.0_f64).round().max(5.0) as i32;
    let length = raw + (5 - (raw % 17)).rem_euclid(17);
    length as u32
}

pub fn frames_to_seconds(frames: u32) -> f64 {
    (frames as f64) / 24.0
}

/// Normalize user references (`@1`, `image 1`, `picture 1` -> `<Picture K>`,
/// and `@video1`, `@vid1`, `video 1`, `clip 1` -> `<Video K>`) for MiniMax H3 Qwen3-VL conditioning.
pub fn normalize_picture_tags(prompt: &str, ref_count: usize) -> String {
    normalize_video_and_picture_tags(prompt, ref_count, &[])
}

pub fn normalize_video_and_picture_tags(
    prompt: &str,
    pic_count: usize,
    video_has_audio: &[bool],
) -> String {
    let vid_count = video_has_audio.len();
    if pic_count == 0 && vid_count == 0 {
        return prompt.trim().to_string();
    }

    let mut out = prompt.trim().to_string();

    // Normalize video shorthand tokens first (`@video1`, `@vid1`, `video #1`, `video 1`, `clip 1`)
    for v in (1..=vid_count).rev() {
        let vtag = format!("<Video {v}>");
        let vpatterns = [
            format!("@video{v}"),
            format!("@vid{v}"),
            format!("@clip{v}"),
            format!("video #{v}"),
            format!("video {v}"),
            format!("clip #{v}"),
            format!("clip {v}"),
        ];
        for pat in vpatterns {
            out = replace_case_insensitive_outside_tags(&out, &pat, &vtag);
        }
    }

    // Replace image shorthand tokens `@K`, `ref K`, `img K`, `image K`, `picture K` (case-insensitive)
    // from largest K down to 1 so `@10` isn't partially matched by `@1`.
    for k in (1..=pic_count).rev() {
        let tag = format!("<Picture {k}>");
        let patterns = [
            format!("@img{k}"),
            format!("@ref{k}"),
            format!("@pic{k}"),
            format!("@{k}"),
            format!("image #{k}"),
            format!("image {k}"),
            format!("img {k}"),
            format!("ref {k}"),
            format!("photo {k}"),
            format!("picture {k}"),
        ];
        for pat in patterns {
            out = replace_case_insensitive_outside_tags(&out, &pat, &tag);
        }
    }

    let any_pic_present = (1..=pic_count).any(|k| out.contains(&format!("<Picture {k}>")));
    let any_vid_present = (1..=vid_count).any(|v| out.contains(&format!("<Video {v}>")));

    if vid_count > 0 && pic_count > 0 && (!any_pic_present || !any_vid_present) {
        let pic_list: Vec<String> = (1..=pic_count).map(|k| format!("<Picture {k}>")).collect();
        let vid_desc: Vec<String> = (1..=vid_count)
            .map(|v| {
                if video_has_audio.get(v - 1).copied().unwrap_or(false) {
                    let audio_ord = video_has_audio[..v].iter().filter(|&&b| b).count();
                    format!("<Video {v}> (with <Audio {audio_ord}>)")
                } else {
                    format!("<Video {v}>")
                }
            })
            .collect();
        out = format!(
            "Using {} for subject identity and {} as the motion and scene reference: {out}",
            pic_list.join(", "),
            vid_desc.join(", ")
        );
    } else if vid_count > 0 && !any_vid_present {
        let vid_list: Vec<String> = (1..=vid_count).map(|v| format!("<Video {v}>")).collect();
        out = format!("Using reference video {}: {out}", vid_list.join(", "));
    } else if pic_count > 0 && !any_pic_present {
        if pic_count == 1 {
            out = format!("Using <Picture 1> as the reference image: {out}");
        } else {
            let list: Vec<String> = (1..=pic_count).map(|k| format!("<Picture {k}>")).collect();
            out = format!("Using reference images {}: {out}", list.join(", "));
        }
    }

    out
}

fn replace_case_insensitive_outside_tags(
    haystack: &str,
    needle: &str,
    replacement: &str,
) -> String {
    let needle_lower = needle.to_ascii_lowercase();
    let mut result = String::with_capacity(haystack.len() + 16);
    let bytes = haystack.as_bytes();
    let nlen = needle_lower.len();
    let mut i = 0;
    let mut inside_angle_tag = false;

    while i < bytes.len() {
        if bytes[i] == b'<' {
            inside_angle_tag = true;
            result.push('<');
            i += 1;
            continue;
        }
        if bytes[i] == b'>' {
            inside_angle_tag = false;
            result.push('>');
            i += 1;
            continue;
        }

        if !inside_angle_tag
            && i + nlen <= bytes.len()
            && haystack.is_char_boundary(i)
            && haystack.is_char_boundary(i + nlen)
        {
            let slice = &haystack[i..i + nlen];
            if slice.eq_ignore_ascii_case(&needle_lower) {
                let next_is_digit = haystack[i + nlen..]
                    .chars()
                    .next()
                    .map(|c| c.is_ascii_alphanumeric())
                    .unwrap_or(false);
                let prev_is_alnum = if i > 0 {
                    haystack[..i]
                        .chars()
                        .next_back()
                        .map(|c| c.is_ascii_alphanumeric())
                        .unwrap_or(false)
                } else {
                    false
                };

                if !next_is_digit && !prev_is_alnum {
                    result.push_str(replacement);
                    i += nlen;
                    continue;
                }
            }
        }

        let ch = haystack[i..].chars().next().unwrap();
        result.push(ch);
        i += ch.len_utf8();
    }

    result
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UploadedRefVideo {
    pub filename: String,
    pub has_audio: bool,
}

#[derive(Debug, Clone, Default)]
pub struct WorkflowSpec {
    pub kind: WorkflowKind,
    pub prompt: String,
    pub negative_prompt: String,
    /// `0` is allowed ONLY for `MinimaxImageEdit` (auto-matches `<Picture 1>` dimensions).
    pub width: u32,
    pub height: u32,
    pub seed: u64,
    pub steps: u32,
    /// Uploaded filenames returned by ComfyUI `POST /upload/image`.
    pub uploaded_images: Vec<String>,
    /// Optional uploaded reference video clips (`0..=3`) for `MiniMaxH3ReferenceToVideo` actor/motion transfer.
    pub uploaded_videos: Vec<UploadedRefVideo>,
    /// Optional uploaded reference song / voice audio filename for MiniMax H3 lip-sync (`LoadAudio` + `MiniMaxH3AddGuide`).
    pub uploaded_audio: Option<String>,
    /// Video frame count (`17*k + 5`), ignored for still-image workflows.
    pub video_frames: u32,
    pub filename_prefix: String,
    /// `MinimaxImageEdit` with exactly one reference: re-register the edit onto `<Picture 1>`'s
    /// pixel grid with `PixelDriftFix` (SIFT homography) so untouched regions don't drift.
    /// Only for in-place edits — a reframing edit would be warped back to the old framing.
    pub align_to_source: bool,
    /// Video workflows: two-stage "Upgrade to HD". The first 4 sigmas are sampled at
    /// `width × height`, the video latent is upscaled by `MinimaxH3LatentUpscaler3D` to this
    /// target, and a short refine pass runs at the target resolution.
    pub hd_upscale_to: Option<(u32, u32)>,
    /// `MinimaxVideoExtend`: duration of the source clip (`uploaded_videos[0]`), used to give a
    /// silent source a matching silent track (the AV extension needs source audio).
    pub source_duration_secs: Option<f64>,
    /// `MinimaxVideoSubjectSwap`: track and replace the whole person instead of only the head.
    pub swap_whole_person: bool,
    /// `MinimaxImageOutpaint`: pixels to add on the left, top, right and bottom of `<Picture 1>`.
    pub outpaint_pad: [u32; 4],
}

pub fn build_api_prompt(spec: &WorkflowSpec) -> Result<Value> {
    let mut graph: Value = match spec.kind {
        WorkflowKind::MossT2I => serde_json::from_str(MOSS_T2I_JSON)?,
        WorkflowKind::MossControl => serde_json::from_str(MOSS_CONTROL_JSON)?,
        WorkflowKind::MinimaxImageT2I => serde_json::from_str(MINIMAX_IMAGE_T2I_JSON)?,
        WorkflowKind::MinimaxImageEdit | WorkflowKind::MinimaxImageOutpaint => {
            serde_json::from_str(MINIMAX_IMAGE_EDIT_JSON)?
        }
        WorkflowKind::MinimaxVideoT2VA => serde_json::from_str(MINIMAX_VIDEO_T2VA_JSON)?,
        WorkflowKind::MinimaxVideoFL2VA | WorkflowKind::MinimaxVideoSubjectSwap => {
            serde_json::from_str(MINIMAX_VIDEO_FL2VA_JSON)?
        }
        WorkflowKind::MinimaxVideoRef2VA | WorkflowKind::MinimaxVideoExtend => {
            serde_json::from_str(MINIMAX_VIDEO_REF2VA_JSON)?
        }
    };

    match spec.kind {
        WorkflowKind::MossT2I => {
            let w = snap_dim_32(spec.width);
            let h = snap_dim_32(spec.height);
            set_input(&mut graph, "10", "text", json!(spec.prompt))?;
            set_input(&mut graph, "11", "text", json!(spec.negative_prompt))?;
            set_input(&mut graph, "12", "width", json!(w))?;
            set_input(&mut graph, "12", "height", json!(h))?;
            set_input(&mut graph, "20", "seed", json!(spec.seed))?;
            set_input(&mut graph, "20", "steps", json!(spec.steps.clamp(4, 20)))?;
            set_input(&mut graph, "20", "cfg", json!(1.0))?;
            set_input(
                &mut graph,
                "90",
                "filename_prefix",
                json!(spec.filename_prefix),
            )?;
        }
        WorkflowKind::MossControl => {
            ensure!(
                !spec.uploaded_images.is_empty(),
                "moss_control requires 1 uploaded reference image"
            );
            let w = snap_dim_32(spec.width);
            let h = snap_dim_32(spec.height);
            set_input(&mut graph, "10", "text", json!(spec.prompt))?;
            set_input(&mut graph, "11", "text", json!(spec.negative_prompt))?;
            set_input(&mut graph, "100", "image", json!(spec.uploaded_images[0]))?;
            set_input(&mut graph, "14", "width", json!(w))?;
            set_input(&mut graph, "14", "height", json!(h))?;
            set_input(&mut graph, "20", "seed", json!(spec.seed))?;
            set_input(&mut graph, "20", "steps", json!(spec.steps.clamp(4, 20)))?;
            set_input(&mut graph, "20", "cfg", json!(1.0))?;
            set_input(
                &mut graph,
                "90",
                "filename_prefix",
                json!(spec.filename_prefix),
            )?;
        }
        WorkflowKind::MinimaxImageT2I => {
            let w = snap_dim_32(spec.width);
            let h = snap_dim_32(spec.height);
            set_input(&mut graph, "10", "prompt", json!(spec.prompt))?;
            set_input(&mut graph, "10", "width", json!(w))?;
            set_input(&mut graph, "10", "height", json!(h))?;
            set_input(&mut graph, "20", "noise_seed", json!(spec.seed))?;
            set_input(&mut graph, "23", "steps", json!(spec.steps.clamp(6, 12)))?;
            set_input(
                &mut graph,
                "90",
                "filename_prefix",
                json!(spec.filename_prefix),
            )?;
        }
        WorkflowKind::MinimaxImageEdit => {
            let n = spec.uploaded_images.len();
            ensure!(
                (1..=16).contains(&n),
                "minimax_image_edit requires 1..=16 reference images, got {n}"
            );
            let w = if spec.width == 0 {
                0
            } else {
                snap_dim_32(spec.width)
            };
            let h = if spec.height == 0 {
                0
            } else {
                snap_dim_32(spec.height)
            };

            prune_load_image_nodes(&mut graph);
            prune_prefixed_inputs(&mut graph, "10", "images.image_")?;

            set_input(&mut graph, "10", "prompt", json!(spec.prompt))?;
            set_input(&mut graph, "10", "width", json!(w))?;
            set_input(&mut graph, "10", "height", json!(h))?;
            set_input(&mut graph, "20", "noise_seed", json!(spec.seed))?;
            set_input(&mut graph, "23", "steps", json!(spec.steps.clamp(6, 12)))?;
            set_input(
                &mut graph,
                "90",
                "filename_prefix",
                json!(spec.filename_prefix),
            )?;

            for (k, filename) in spec.uploaded_images.iter().enumerate() {
                let load_id = (100 + k).to_string();
                insert_load_image_node(&mut graph, &load_id, filename)?;
                let input_key = format!("images.image_{k}");
                set_input(&mut graph, "10", &input_key, json!([load_id, 0]))?;
            }

            if spec.align_to_source && n == 1 {
                wire_pixel_drift_fix(&mut graph)?;
            }
        }
        WorkflowKind::MinimaxVideoT2VA => {
            let w = snap_dim_32(spec.width);
            let h = snap_dim_32(spec.height);
            validate_minimax_frame_grid(spec.video_frames)?;
            set_input(&mut graph, "10", "prompt", json!(spec.prompt))?;
            set_input(&mut graph, "10", "width", json!(w))?;
            set_input(&mut graph, "10", "height", json!(h))?;
            set_input(&mut graph, "10", "length", json!(spec.video_frames))?;
            set_input(&mut graph, "20", "noise_seed", json!(spec.seed))?;
            set_input(&mut graph, "23", "steps", json!(spec.steps.clamp(6, 14)))?;
            set_input(
                &mut graph,
                "90",
                "filename_prefix",
                json!(spec.filename_prefix),
            )?;
        }
        WorkflowKind::MinimaxVideoFL2VA => {
            let n = spec.uploaded_images.len();
            ensure!(
                (1..=2).contains(&n),
                "minimax_video_fl2va requires 1 (first_frame) or 2 (first + last_frame) images, got {n}"
            );
            let w = snap_dim_32(spec.width);
            let h = snap_dim_32(spec.height);
            validate_minimax_frame_grid(spec.video_frames)?;

            prune_load_image_nodes(&mut graph);
            remove_input(&mut graph, "10", "last_frame")?;

            insert_load_image_node(&mut graph, "100", &spec.uploaded_images[0])?;
            // Center-crop `first_frame` via `ImageScale` (`lanczos` + `crop: "center"`) so
            // `MiniMaxH3ImageToVideo` (`crop="disabled"` internally) never stretches faces or subjects.
            insert_image_scale_center_node(&mut graph, "140", "100", w, h)?;
            set_input(&mut graph, "10", "first_frame", json!(["140", 0]))?;

            if let Some(last_img) = spec.uploaded_images.get(1) {
                insert_load_image_node(&mut graph, "101", last_img)?;
                set_input(&mut graph, "10", "last_frame", json!(["101", 0]))?;
            }

            set_input(&mut graph, "10", "prompt", json!(spec.prompt))?;
            set_input(&mut graph, "10", "width", json!(w))?;
            set_input(&mut graph, "10", "height", json!(h))?;
            set_input(&mut graph, "10", "length", json!(spec.video_frames))?;
            set_input(&mut graph, "20", "noise_seed", json!(spec.seed))?;
            set_input(&mut graph, "23", "steps", json!(spec.steps.clamp(6, 14)))?;
            set_input(
                &mut graph,
                "90",
                "filename_prefix",
                json!(spec.filename_prefix),
            )?;
        }
        WorkflowKind::MinimaxVideoRef2VA => {
            let n_imgs = spec.uploaded_images.len();
            let n_vids = spec.uploaded_videos.len();
            ensure!(
                n_imgs <= 9 && n_vids <= 3 && (n_imgs + n_vids) >= 1,
                "minimax_video_ref2va requires 1..=9 reference images and/or 1..=3 reference videos (got {n_imgs} images, {n_vids} videos)"
            );
            let w = snap_dim_32(spec.width);
            let h = snap_dim_32(spec.height);
            validate_minimax_frame_grid(spec.video_frames)?;

            prune_load_image_nodes(&mut graph);
            prune_prefixed_inputs(&mut graph, "10", "ref_images.ref_image_")?;
            prune_prefixed_inputs(&mut graph, "10", "ref_videos.ref_video_")?;
            prune_prefixed_inputs(&mut graph, "10", "ref_video_audios.ref_video_audio_")?;

            set_input(&mut graph, "10", "prompt", json!(spec.prompt))?;
            set_input(&mut graph, "10", "width", json!(w))?;
            set_input(&mut graph, "10", "height", json!(h))?;
            set_input(&mut graph, "10", "length", json!(spec.video_frames))?;
            set_input(&mut graph, "10", "ref_image_size", json!("match"))?;
            set_input(&mut graph, "20", "noise_seed", json!(spec.seed))?;
            set_input(&mut graph, "23", "steps", json!(spec.steps.clamp(6, 14)))?;
            set_input(
                &mut graph,
                "90",
                "filename_prefix",
                json!(spec.filename_prefix),
            )?;

            for (k, filename) in spec.uploaded_images.iter().enumerate() {
                let load_id = (100 + k).to_string();
                insert_load_image_node(&mut graph, &load_id, filename)?;
                let input_key = format!("ref_images.ref_image_{k}");
                set_input(&mut graph, "10", &input_key, json!([load_id, 0]))?;
            }

            for (v, vid) in spec.uploaded_videos.iter().enumerate() {
                let vid_node_id = (130 + v).to_string();
                insert_vhs_load_video_node(
                    &mut graph,
                    &vid_node_id,
                    &vid.filename,
                    w,
                    h,
                    spec.video_frames,
                )?;
                let vkey = format!("ref_videos.ref_video_{v}");
                set_input(&mut graph, "10", &vkey, json!([vid_node_id, 0]))?;
                if vid.has_audio {
                    let akey = format!("ref_video_audios.ref_video_audio_{v}");
                    set_input(&mut graph, "10", &akey, json!([vid_node_id, 2]))?;
                }
            }
        }
        WorkflowKind::MinimaxVideoExtend => build_extend_graph(&mut graph, spec)?,
        WorkflowKind::MinimaxVideoSubjectSwap => build_subject_swap_graph(&mut graph, spec)?,
        WorkflowKind::MinimaxImageOutpaint => build_outpaint_graph(&mut graph, spec)?,
    }

    if spec.kind.is_video()
        && let Some(ref audio_filename) = spec.uploaded_audio
    {
        wire_minimax_audio_guide(&mut graph, audio_filename)?;
    }

    if spec.kind.supports_hd_upgrade()
        && let Some((tw, th)) = spec.hd_upscale_to
    {
        wire_hd_two_stage_upscale(&mut graph, spec, snap_dim_32(tw), snap_dim_32(th))?;
    }

    ensure_no_cuda_only_nodes(&graph)?;
    Ok(graph)
}

/// Protected AV prefix carried over from the source clip: 39 frames is the shortest length
/// that lands on both the 24 fps video and 40 Hz audio latent grids (1.625 s).
pub const EXTEND_CONTEXT_FRAMES: u32 = 39;

/// Frames to generate for an extension adding `new_secs` of new content: the protected
/// prefix plus the new seconds, snapped up to the `17k + 5` grid.
pub fn extend_generation_frames(new_secs: f64) -> u32 {
    seconds_to_minimax_frames(new_secs + f64::from(EXTEND_CONTEXT_FRAMES) / 24.0)
}

/// Continue `uploaded_videos[0]` ("NEW - AV Extension", existing-video start, 1 extension):
/// the source is cropped to /32, its last 39 frames + audio become a protected prefix of a
/// fresh Ref2VA latent, and `MiniMaxH3StreamLiveExtensionAVToVHS` (output node `90`) writes
/// source + extension as one MP4. Uploaded images act as identity references only.
fn build_extend_graph(graph: &mut Value, spec: &WorkflowSpec) -> Result<()> {
    let Some(source) = spec.uploaded_videos.first() else {
        bail!("minimax_video_extend requires the source clip as uploaded_videos[0]");
    };
    ensure!(
        spec.uploaded_images.len() <= 9,
        "minimax_video_extend takes at most 9 identity reference images"
    );
    validate_minimax_frame_grid(spec.video_frames)?;
    ensure!(
        spec.video_frames > EXTEND_CONTEXT_FRAMES,
        "extension length must exceed the {EXTEND_CONTEXT_FRAMES}-frame context"
    );

    prune_load_image_nodes(graph);
    prune_prefixed_inputs(graph, "10", "ref_images.ref_image_")?;
    prune_prefixed_inputs(graph, "10", "ref_videos.ref_video_")?;
    prune_prefixed_inputs(graph, "10", "ref_video_audios.ref_video_audio_")?;

    for (k, filename) in spec.uploaded_images.iter().enumerate() {
        let load_id = (100 + k).to_string();
        insert_load_image_node(graph, &load_id, filename)?;
        set_input(
            graph,
            "10",
            &format!("ref_images.ref_image_{k}"),
            json!([load_id, 0]),
        )?;
    }

    let source_audio = if source.has_audio {
        json!(["135", 2])
    } else {
        json!(["138", 0])
    };
    {
        let Some(obj) = graph.as_object_mut() else {
            bail!("workflow root is not an object");
        };
        obj.remove("25");
        obj.remove("26");
        obj.insert(
            "135".to_string(),
            json!({
                "class_type": "VHS_LoadVideo",
                "inputs": {
                    "video": source.filename,
                    "force_rate": 24.0,
                    "custom_width": 0,
                    "custom_height": 0,
                    "frame_load_cap": 0,
                    "skip_first_frames": 0,
                    "select_every_nth": 1,
                    "format": "AnimateDiff"
                }
            }),
        );
        obj.insert(
            "136".to_string(),
            json!({ "class_type": "MiniMaxH3CropTo32", "inputs": { "images": ["135", 0] } }),
        );
        obj.insert(
            "137".to_string(),
            json!({
                "class_type": "MiniMaxH3AVExtensionController",
                "inputs": {
                    "start": "Existing Video",
                    "active_extensions": 1,
                    "audio_feather_ticks": 8,
                    "previews": "Off"
                }
            }),
        );
        if !source.has_audio {
            obj.insert(
                "138".to_string(),
                json!({
                    "class_type": "EmptyAudio",
                    "inputs": {
                        "duration": spec.source_duration_secs.unwrap_or(15.0).max(0.1),
                        "sample_rate": 48000,
                        "channels": 2
                    }
                }),
            );
        }
        obj.insert(
            "12".to_string(),
            json!({
                "class_type": "MiniMaxH3StartMaskedContext",
                "inputs": {
                    "latent": ["10", 1],
                    "vae": ["5", 0],
                    "audio_vae": ["6", 0],
                    "start_mode": ["137", 0],
                    "context_length": EXTEND_CONTEXT_FRAMES,
                    "audio_feather_ticks": ["137", 2],
                    "source_fps": 24.0,
                    "crop": "disabled",
                    "source_frames": ["136", 0],
                    "source_audio": source_audio
                }
            }),
        );
        obj.insert(
            "90".to_string(),
            json!({
                "class_type": "MiniMaxH3StreamLiveExtensionAVToVHS",
                "inputs": {
                    "video_vae": ["5", 0],
                    "audio_vae": ["6", 0],
                    "start_mode": ["137", 0],
                    "active_extensions": 1,
                    "context_frames": EXTEND_CONTEXT_FRAMES,
                    "video_overlap_frames": EXTEND_CONTEXT_FRAMES,
                    "source_fps": 24.0,
                    "crop": "disabled",
                    "filename_prefix": spec.filename_prefix,
                    "pix_fmt": "yuv420p",
                    "crf": 19,
                    "save_metadata": false,
                    "trim_to_audio": true,
                    "save_output": true,
                    "source_frames": ["136", 0],
                    "source_audio": source_audio,
                    "extension_1": ["24", 0]
                }
            }),
        );
    }

    set_input(graph, "10", "prompt", json!(spec.prompt))?;
    set_input(graph, "10", "width", json!(["136", 1]))?;
    set_input(graph, "10", "height", json!(["136", 2]))?;
    set_input(graph, "10", "length", json!(spec.video_frames))?;
    set_input(graph, "10", "ref_image_size", json!("match"))?;
    set_input(graph, "20", "noise_seed", json!(spec.seed))?;
    set_input(graph, "23", "steps", json!(spec.steps.clamp(6, 14)))?;
    set_input(graph, "24", "latent_image", json!(["12", 0]))?;
    Ok(())
}

/// Model-pass budget for outpainting (the padded canvas is scaled to this many megapixels,
/// 1 MP = 1024²); the detail pass then works at the canvas' native resolution.
pub const OUTPAINT_SAMPLE_MEGAPIXELS: f64 = 2.0;
/// Largest outpaint canvas kept at native size.
pub const OUTPAINT_MAX_CANVAS_MEGAPIXELS: f64 = 12.0;

/// Outpaint `<Picture 1>` (Aitrepreneur "Outpaint" chain, without its LLM prompt writer):
/// `AUSBOSS_NODES_ImageCropRotatePad` pads the source and builds the noise mask + stitcher,
/// `AitrepreneurOutpaintAnchor` pins the source region during sampling (no grey bars),
/// `AitrepreneurOutpaintDetailPass` re-details the new areas at native resolution and
/// `AUSBOSS_NODES_StitchInpaint` blends them around the untouched source pixels.
fn build_outpaint_graph(graph: &mut Value, spec: &WorkflowSpec) -> Result<()> {
    let Some(source) = spec.uploaded_images.first() else {
        bail!("minimax_image_outpaint requires the source picture");
    };
    let [left, top, right, bottom] = spec.outpaint_pad;
    ensure!(
        left + top + right + bottom > 0,
        "minimax_image_outpaint needs padding on at least one side"
    );
    // Very large canvases are resized (stitcher included) so the native-resolution detail
    // pass stays within one 16 MP tile budget on 64 GB UMA.
    let canvas_mp = f64::from(spec.width) * f64::from(spec.height) / (1024.0 * 1024.0);
    let resize_canvas = canvas_mp > OUTPAINT_MAX_CANVAS_MEGAPIXELS;
    let Some(obj) = graph.as_object_mut() else {
        bail!("workflow root is not an object");
    };
    obj.remove("10");
    obj.remove("100");
    let nodes = [
        (
            "200",
            json!({
                "class_type": "AUSBOSS_NODES_ImageCropRotatePad",
                "inputs": {
                    "image": source,
                    "rotation_degrees": 0.0,
                    "crop_aspect_ratio": "free",
                    "crop_x": 0,
                    "crop_y": 0,
                    "crop_width": 0,
                    "crop_height": 0,
                    "pad_left": left,
                    "pad_top": top,
                    "pad_right": right,
                    "pad_bottom": bottom,
                    "feather": 32,
                    "canvas_multiple": 1,
                    "fill_color": "#808080",
                    "resize_to_megapixels": resize_canvas,
                    "megapixels": if resize_canvas { OUTPAINT_MAX_CANVAS_MEGAPIXELS } else { 16.0 },
                    "resize_method": "lanczos",
                    "resolution_steps": 32,
                    "stitch_blend": 32,
                    "stitch_grow": 0,
                    "painted_area": "fill"
                }
            }),
        ),
        (
            "201",
            json!({ "class_type": "AitrepreneurOutpaintSourceImage", "inputs": { "stitcher": ["200", 2] } }),
        ),
        (
            "202",
            json!({ "class_type": "AitrepreneurOutpaintPrepare", "inputs": { "stitcher": ["200", 2] } }),
        ),
        (
            "203",
            json!({
                "class_type": "ImageScaleToTotalPixels",
                "inputs": {
                    "image": ["202", 0],
                    "upscale_method": "lanczos",
                    "megapixels": OUTPAINT_SAMPLE_MEGAPIXELS,
                    "resolution_steps": 32
                }
            }),
        ),
        (
            "204",
            json!({ "class_type": "GetImageSize", "inputs": { "image": ["203", 0] } }),
        ),
        (
            "205",
            json!({ "class_type": "VAEEncode", "inputs": { "pixels": ["203", 0], "vae": ["4", 0] } }),
        ),
        (
            "206",
            json!({ "class_type": "MaskToImage", "inputs": { "mask": ["200", 1] } }),
        ),
        (
            "207",
            json!({
                "class_type": "ImageScale",
                "inputs": {
                    "image": ["206", 0],
                    "upscale_method": "bilinear",
                    "width": ["204", 0],
                    "height": ["204", 1],
                    "crop": "disabled"
                }
            }),
        ),
        (
            "208",
            json!({ "class_type": "ImageToMask", "inputs": { "image": ["207", 0], "channel": "red" } }),
        ),
        (
            "209",
            json!({
                "class_type": "SetLatentNoiseMask",
                "inputs": { "samples": ["205", 0], "mask": ["208", 0] }
            }),
        ),
        (
            "210",
            json!({
                "class_type": "MiniMaxH3PromptWeight",
                "inputs": {
                    "model": ["2", 0],
                    "clip": ["3", 0],
                    "text": spec.prompt,
                    "strength": 1.0,
                    "width": ["204", 0],
                    "height": ["204", 1],
                    "mode": "edit",
                    "mode.start_percent": 0.1,
                    "mode.end_percent": 1.0,
                    "mode.images.image_0": ["201", 0]
                }
            }),
        ),
        (
            "211",
            json!({
                "class_type": "AitrepreneurOutpaintAnchor",
                "inputs": {
                    "model": ["210", 0],
                    "latent": ["209", 0],
                    "stitcher": ["200", 2],
                    "edge_inset": 0
                }
            }),
        ),
        (
            "212",
            json!({
                "class_type": "ImageScale",
                "inputs": {
                    "image": ["25", 0],
                    "upscale_method": "lanczos",
                    "width": ["200", 4],
                    "height": ["200", 5],
                    "crop": "disabled"
                }
            }),
        ),
        (
            "213",
            json!({
                "class_type": "BasicGuider",
                "inputs": { "model": ["210", 0], "conditioning": ["210", 1] }
            }),
        ),
        (
            "214",
            json!({
                "class_type": "AitrepreneurOutpaintDetailPass",
                "inputs": {
                    "image": ["212", 0],
                    "stitcher": ["200", 2],
                    "mask": ["200", 1],
                    "sampled_latent": ["209", 0],
                    "vae": ["4", 0],
                    "noise": ["20", 0],
                    "guider": ["213", 0],
                    "sampler": ["22", 0],
                    "strength": 0.42,
                    "steps": 6,
                    "tile_megapixels": 16.0,
                    "source_band": 256,
                    "tile_overlap": 256,
                    "min_upscale": 1.15
                }
            }),
        ),
        (
            "215",
            json!({
                "class_type": "AUSBOSS_NODES_StitchInpaint",
                "inputs": {
                    "stitcher": ["200", 2],
                    "inpainted": ["214", 0],
                    "fix_edge_halo": false,
                    "color_match": 0.0,
                    "seam": "blend in",
                    "paste_onto": "crop",
                    "follow_changes": false
                }
            }),
        ),
    ];
    for (id, node) in nodes {
        obj.insert(id.to_string(), node);
    }
    set_input(graph, "21", "model", json!(["211", 0]))?;
    set_input(graph, "21", "conditioning", json!(["210", 1]))?;
    set_input(graph, "23", "model", json!(["211", 0]))?;
    set_input(graph, "23", "steps", json!(spec.steps.clamp(6, 12)))?;
    set_input(graph, "24", "latent_image", json!(["209", 0]))?;
    set_input(graph, "20", "noise_seed", json!(spec.seed))?;
    set_input(graph, "90", "images", json!(["215", 0]))?;
    set_input(graph, "90", "filename_prefix", json!(spec.filename_prefix))?;
    Ok(())
}

/// Paste-back canvas for subject swaps (`ImageScaleToTotalPixels`, 1 MP = 1024²): the
/// 540p tier. Only the tracked crop goes through the model, upscaled to 0.8 MP.
pub const SWAP_CANVAS_MEGAPIXELS: f64 = 0.5;

/// Output size of a subject swap for a `w`×`h` source, mirroring `ImageScaleToTotalPixels`
/// with 32-px resolution steps.
pub fn subject_swap_canvas(w: u32, h: u32) -> (u32, u32) {
    if w == 0 || h == 0 {
        return (960, 544);
    }
    let scale = (SWAP_CANVAS_MEGAPIXELS * 1024.0 * 1024.0 / (f64::from(w) * f64::from(h))).sqrt();
    let snap = |v: u32| (((f64::from(v) * scale) / 32.0).round() as u32).max(1) * 32;
    (snap(w), snap(h))
}

/// Longest `17k + 5` frame count that fits inside a clip of `secs` (capped at 10.2 s), so a
/// swap never asks for more frames than the source has.
pub fn minimax_frames_within(secs: f64) -> u32 {
    let available = (secs.min(10.2) * 24.0).floor() as i64 - 1;
    let k = ((available - 5) / 17).max(1);
    (17 * k + 5) as u32
}

/// SAM 3.1 tracked subject swap (Aitrepreneur H3 Turbo "face swap" chain): track the head (or
/// whole person) through `<Video 1>`, crop around it, regenerate only the masked crop with
/// `<Picture 1>` as identity reference (FL2VA model + Ref2VA conditioning), then feather it
/// back into the original frames. Source audio is kept untouched.
fn build_subject_swap_graph(graph: &mut Value, spec: &WorkflowSpec) -> Result<()> {
    ensure!(
        spec.uploaded_images.len() == 1 && spec.uploaded_videos.len() == 1,
        "minimax_video_subject_swap requires exactly 1 reference picture and 1 source video"
    );
    validate_minimax_frame_grid(spec.video_frames)?;
    let source = &spec.uploaded_videos[0];
    let audio = if source.has_audio {
        json!(["130", 2])
    } else {
        json!(["159", 0])
    };
    let Some(obj) = graph.as_object_mut() else {
        bail!("workflow root is not an object");
    };
    obj.insert(
        "100".to_string(),
        json!({ "class_type": "LoadImage", "inputs": { "image": spec.uploaded_images[0] } }),
    );
    obj.insert(
        "130".to_string(),
        json!({
            "class_type": "VHS_LoadVideo",
            "inputs": {
                "video": source.filename,
                "force_rate": 24.0,
                "custom_width": 0,
                "custom_height": 0,
                "frame_load_cap": spec.video_frames,
                "skip_first_frames": 0,
                "select_every_nth": 1,
                "format": "AnimateDiff"
            }
        }),
    );
    obj.insert(
        "150".to_string(),
        json!({
            "class_type": "ImageScaleToTotalPixels",
            "inputs": {
                "image": ["130", 0],
                "upscale_method": "lanczos",
                "megapixels": SWAP_CANVAS_MEGAPIXELS,
                "resolution_steps": 32
            }
        }),
    );
    obj.insert(
        "151".to_string(),
        json!({
            "class_type": "CheckpointLoaderSimple",
            "inputs": { "ckpt_name": "sam3.1_multiplex_fp16.safetensors" }
        }),
    );
    obj.insert(
        "152".to_string(),
        json!({
            "class_type": "CLIPTextEncode",
            "inputs": {
                "clip": ["151", 1],
                "text": if spec.swap_whole_person { "person" } else { "head" }
            }
        }),
    );
    obj.insert(
        "153".to_string(),
        json!({
            "class_type": "SAM3_VideoTrack",
            "inputs": {
                "images": ["150", 0],
                "model": ["151", 0],
                "conditioning": ["152", 0],
                "detection_threshold": 0.5,
                "max_objects": 0,
                "detect_interval": 1
            }
        }),
    );
    obj.insert(
        "154".to_string(),
        json!({
            "class_type": "SAM3_TrackToMask",
            "inputs": { "track_data": ["153", 0], "object_indices": "" }
        }),
    );
    obj.insert(
        "155".to_string(),
        json!({
            "class_type": "MVEx_SubjectCrop",
            "inputs": {
                "original_images": ["150", 0],
                "masks": ["154", 0],
                "mode": "tracked",
                "mode.crop_scale": 1.75,
                "mode.padding": "firm",
                "mode.prefer": "stillness",
                "mode.aspect_ratio": 0.0,
                "mode.seamless_loop": false,
                "divisible_by": 32,
                "upscale_megapixels": 0.8,
                "resize_method": "auto"
            }
        }),
    );
    obj.insert(
        "156".to_string(),
        json!({
            "class_type": "NKDMaskOps",
            "inputs": {
                "mask": ["155", 1],
                "vae": ["5", 0],
                "model": ["8", 0],
                "invert": false,
                "black_point": 0.0,
                "white_point": 1.0,
                "despeckle": 2,
                "fill_holes": false,
                "close_gaps": 0,
                "temporal_expand": 1,
                "temporal_smooth": 0,
                "expand": 30,
                "blockify": 0,
                "blockify_threshold": 0.05,
                "feather": 0,
                "edge_low": 0.0,
                "edge_high": 1.0
            }
        }),
    );
    obj.insert(
        "157".to_string(),
        json!({
            "class_type": "NKDMaskOpsLean",
            "inputs": { "mask": ["156", 0], "fill_holes": false, "expand": 10, "feather": 20 }
        }),
    );
    obj.insert(
        "158".to_string(),
        json!({ "class_type": "GetImageSize", "inputs": { "image": ["155", 0] } }),
    );
    if !source.has_audio {
        obj.insert(
            "159".to_string(),
            json!({
                "class_type": "EmptyAudio",
                "inputs": {
                    "duration": f64::from(spec.video_frames) / 24.0,
                    "sample_rate": 48000,
                    "channels": 2
                }
            }),
        );
    }
    obj.insert(
        "160".to_string(),
        json!({
            "class_type": "NKDAVLatent",
            "inputs": {
                "images": ["155", 0],
                "audio": audio,
                "video_vae": ["5", 0],
                "audio_vae": ["6", 0],
                "latent_mask": ["156", 2],
                "audio_mode": "keep",
                "fps": 24.0,
                "ramp_ticks": 0,
                "ramp_out_ticks": 0,
                "ramp_shape": "cosine"
            }
        }),
    );
    obj.insert(
        "10".to_string(),
        json!({
            "class_type": "MiniMaxH3ReferenceToVideo",
            "inputs": {
                "clip": ["4", 0],
                "vae": ["5", 0],
                "audio_vae": ["6", 0],
                "prompt": spec.prompt,
                "width": ["158", 0],
                "height": ["158", 1],
                "length": ["158", 2],
                "ref_image_size": "max",
                "ref_images.ref_image_0": ["100", 0]
            }
        }),
    );
    obj.insert(
        "161".to_string(),
        json!({
            "class_type": "MVEx_SubjectUncrop",
            "inputs": {
                "cropped_images": ["25", 0],
                "original_images": ["150", 0],
                "bboxes": ["155", 2],
                "cropped_masks": ["157", 0],
                "feather": 16,
                "resize_method": "auto"
            }
        }),
    );
    obj.remove("26");
    set_input(graph, "23", "scheduler", json!("simple"))?;
    set_input(graph, "23", "steps", json!(spec.steps.clamp(6, 14)))?;
    set_input(graph, "20", "noise_seed", json!(spec.seed))?;
    set_input(graph, "24", "latent_image", json!(["160", 0]))?;
    set_input(graph, "90", "images", json!(["161", 0]))?;
    set_input(graph, "90", "filename_prefix", json!(spec.filename_prefix))?;
    if source.has_audio {
        set_input(graph, "90", "audio", json!(["130", 2]))?;
    } else if let Some(inputs) = graph["90"]["inputs"].as_object_mut() {
        inputs.remove("audio");
    }
    Ok(())
}

/// `PixelDriftFix` warps the decoded edit onto `<Picture 1>`'s pixel grid. The source is first
/// scaled to the edit's own size so a 12 MP phone photo doesn't upscale the 2 MP edit.
fn wire_pixel_drift_fix(graph: &mut Value) -> Result<()> {
    let Some(obj) = graph.as_object_mut() else {
        bail!("workflow root is not an object");
    };
    obj.insert(
        "81".to_string(),
        json!({ "class_type": "GetImageSize", "inputs": { "image": ["25", 0] } }),
    );
    obj.insert(
        "82".to_string(),
        json!({
            "class_type": "ImageScale",
            "inputs": {
                "image": ["100", 0],
                "upscale_method": "lanczos",
                "width": ["81", 0],
                "height": ["81", 1],
                "crop": "disabled"
            }
        }),
    );
    obj.insert(
        "85".to_string(),
        json!({
            "class_type": "PixelDriftFix",
            "inputs": {
                "source_image": ["82", 0],
                "edited_image": ["25", 0],
                "method": "flat_4_points",
                "max_mesh_points": 400,
                "downscale": 4,
                "refine_ecc": true
            }
        }),
    );
    set_input(graph, "90", "images", json!(["85", 0]))
}

/// Refine schedule after the latent upscale (MiniMax H3 Ultra Turbo reference graph):
/// 5 sigmas for T2VA / FL2VA, a shorter 3-sigma pass for Ref2VA.
const HD_REFINE_SIGMAS: &str = "0.9231, 0.8780, 0.8000, 0.6316, 0.3158, 0.0000";
const HD_REFINE_SIGMAS_REF2VA: &str = "0.9035, 0.6316, 0.3158, 0.0000";

/// Two-stage HD: stage 1 samples the first 4 sigmas at the base size, the video half of the
/// AV latent is upscaled in latent space (`MinimaxH3LatentUpscaler3D`), re-joined with the
/// stage-1 audio latent, and refined at the target size. FL2VA needs stage-2 conditioning
/// built at the target size because its first-frame guide is resolution-bound.
fn wire_hd_two_stage_upscale(
    graph: &mut Value,
    spec: &WorkflowSpec,
    target_w: u32,
    target_h: u32,
) -> Result<()> {
    let refine_sigmas = if spec.kind == WorkflowKind::MinimaxVideoRef2VA {
        HD_REFINE_SIGMAS_REF2VA
    } else {
        HD_REFINE_SIGMAS
    };
    let has_audio_guide = graph.get("11").is_some() && graph.get("120").is_some();
    let stage1_conditioning = graph["21"]["inputs"]["conditioning"].clone();

    let Some(obj) = graph.as_object_mut() else {
        bail!("workflow root is not an object");
    };
    obj.insert(
        "30".to_string(),
        json!({ "class_type": "SplitSigmas", "inputs": { "sigmas": ["23", 0], "step": 4 } }),
    );
    obj.insert(
        "31".to_string(),
        json!({ "class_type": "LTXVSeparateAVLatent", "inputs": { "av_latent": ["24", 1] } }),
    );
    obj.insert(
        "32".to_string(),
        json!({
            "class_type": "MinimaxH3LatentUpscaler3D",
            "inputs": {
                "latent": ["31", 0],
                "model_name": "minimax_h3_latent_upscaler_3d_fp16.safetensors",
                "mode": "target dimensions",
                "mode.width": target_w,
                "mode.height": target_h,
                "align": 32,
                "enable_temporal_chunking": true,
                "force_unload": true,
                "device": "rocm",
                "precision": "fp16"
            }
        }),
    );
    obj.insert(
        "33".to_string(),
        json!({
            "class_type": "LTXVConcatAVLatent",
            "inputs": { "video_latent": ["32", 0], "audio_latent": ["31", 1] }
        }),
    );
    obj.insert(
        "34".to_string(),
        json!({ "class_type": "ManualSigmas", "inputs": { "sigmas": refine_sigmas } }),
    );

    let mut stage2_conditioning = stage1_conditioning;
    if spec.kind == WorkflowKind::MinimaxVideoFL2VA {
        // Re-encode the first/last frame guides at the target size.
        let mut hd_cond = obj["10"].clone();
        hd_cond["inputs"]["width"] = json!(target_w);
        hd_cond["inputs"]["height"] = json!(target_h);
        if hd_cond["inputs"].get("first_frame") == Some(&json!(["140", 0])) {
            obj.insert(
                "141".to_string(),
                json!({
                    "class_type": "ImageScale",
                    "inputs": {
                        "image": ["100", 0],
                        "upscale_method": "lanczos",
                        "width": target_w,
                        "height": target_h,
                        "crop": "center"
                    }
                }),
            );
            hd_cond["inputs"]["first_frame"] = json!(["141", 0]);
        }
        obj.insert("12".to_string(), hd_cond);
        stage2_conditioning = json!(["12", 0]);
    }
    if has_audio_guide {
        let base = if spec.kind == WorkflowKind::MinimaxVideoFL2VA {
            json!(["12", 0])
        } else {
            json!(["10", 0])
        };
        obj.insert(
            "13".to_string(),
            json!({
                "class_type": "MiniMaxH3AddGuide",
                "inputs": {
                    "positive": base,
                    "latent": ["33", 0],
                    "audio_vae": ["6", 0],
                    "audio": ["120", 0],
                    "frame_idx": 0
                }
            }),
        );
        stage2_conditioning = json!(["13", 0]);
    }
    obj.insert(
        "35".to_string(),
        json!({
            "class_type": "BasicGuider",
            "inputs": { "model": ["3", 0], "conditioning": stage2_conditioning }
        }),
    );
    obj.insert(
        "36".to_string(),
        json!({
            "class_type": "SamplerCustomAdvanced",
            "inputs": {
                "noise": ["20", 0],
                "guider": ["35", 0],
                "sampler": ["22", 0],
                "sigmas": ["34", 0],
                "latent_image": ["33", 0]
            }
        }),
    );

    set_input(graph, "24", "sigmas", json!(["30", 0]))?;
    set_input(graph, "25", "samples", json!(["36", 0]))?;
    if graph.get("26").is_some() {
        set_input(graph, "26", "samples", json!(["36", 0]))?;
    }
    Ok(())
}

fn wire_minimax_audio_guide(graph: &mut Value, audio_filename: &str) -> Result<()> {
    {
        let Some(obj) = graph.as_object_mut() else {
            bail!("workflow root is not an object");
        };
        obj.insert(
            "120".to_string(),
            json!({
                "class_type": "LoadAudio",
                "inputs": {
                    "audio": audio_filename
                }
            }),
        );
        obj.insert(
            "11".to_string(),
            json!({
                "class_type": "MiniMaxH3AddGuide",
                "inputs": {
                    "positive": ["10", 0],
                    "latent": ["10", 1],
                    "audio_vae": ["6", 0],
                    "audio": ["120", 0],
                    "frame_idx": 0
                }
            }),
        );
        // Mux the original crisp reference audio directly onto the output MP4 instead of decoding AudioVAE latents
        obj.remove("26");
    }
    set_input(graph, "21", "conditioning", json!(["11", 0]))?;
    set_input(graph, "90", "audio", json!(["120", 0]))?;
    Ok(())
}

fn validate_minimax_frame_grid(length: u32) -> Result<()> {
    ensure!(
        length >= 22 && (length - 5).is_multiple_of(17),
        "MiniMax H3 Video length {length} does not satisfy 17*k + 5 grid"
    );
    Ok(())
}

fn ensure_no_cuda_only_nodes(graph: &Value) -> Result<()> {
    if let Some(obj) = graph.as_object() {
        for (id, node) in obj {
            if let Some(ct) = node.get("class_type").and_then(Value::as_str)
                && ct.contains("SageAttention")
            {
                bail!("CUDA-only node {ct} found at node {id}; forbidden on ROCm gfx1151");
            }
        }
    }
    Ok(())
}

fn set_input(graph: &mut Value, node_id: &str, key: &str, val: Value) -> Result<()> {
    let inputs = graph
        .get_mut(node_id)
        .and_then(|n| n.get_mut("inputs"))
        .and_then(Value::as_object_mut);
    let Some(map) = inputs else {
        bail!("workflow missing node {node_id}.inputs");
    };
    map.insert(key.to_string(), val);
    Ok(())
}

fn remove_input(graph: &mut Value, node_id: &str, key: &str) -> Result<()> {
    if let Some(map) = graph
        .get_mut(node_id)
        .and_then(|n| n.get_mut("inputs"))
        .and_then(Value::as_object_mut)
    {
        map.remove(key);
    }
    Ok(())
}

fn prune_prefixed_inputs(graph: &mut Value, node_id: &str, prefix: &str) -> Result<()> {
    let Some(map) = graph
        .get_mut(node_id)
        .and_then(|n| n.get_mut("inputs"))
        .and_then(Value::as_object_mut)
    else {
        bail!("workflow missing node {node_id}.inputs");
    };
    map.retain(|k, _| !k.starts_with(prefix));
    Ok(())
}

fn prune_load_image_nodes(graph: &mut Value) {
    if let Some(obj) = graph.as_object_mut() {
        obj.retain(|id, node| {
            let is_100_plus = id.parse::<u32>().map(|n| n >= 100).unwrap_or(false);
            let is_load = node
                .get("class_type")
                .and_then(Value::as_str)
                .map(|s| s == "LoadImage" || s == "VHS_LoadVideo" || s == "ImageScale")
                .unwrap_or(false);
            !(is_100_plus && is_load)
        });
    }
}

fn insert_image_scale_center_node(
    graph: &mut Value,
    node_id: &str,
    src_image_node_id: &str,
    width: u32,
    height: u32,
) -> Result<()> {
    let Some(obj) = graph.as_object_mut() else {
        bail!("workflow root is not an object");
    };
    obj.insert(
        node_id.to_string(),
        json!({
            "class_type": "ImageScale",
            "inputs": {
                "image": [src_image_node_id, 0],
                "upscale_method": "lanczos",
                "width": width,
                "height": height,
                "crop": "center"
            }
        }),
    );
    Ok(())
}

fn insert_vhs_load_video_node(
    graph: &mut Value,
    node_id: &str,
    filename: &str,
    width: u32,
    height: u32,
    frame_load_cap: u32,
) -> Result<()> {
    let Some(obj) = graph.as_object_mut() else {
        bail!("workflow root is not an object");
    };
    obj.insert(
        node_id.to_string(),
        json!({
            "class_type": "VHS_LoadVideo",
            "inputs": {
                "video": filename,
                "force_rate": 24.0,
                "custom_width": width,
                "custom_height": height,
                "frame_load_cap": frame_load_cap,
                "skip_first_frames": 0,
                "select_every_nth": 1,
                "format": "H3"
            }
        }),
    );
    Ok(())
}

fn insert_load_image_node(graph: &mut Value, node_id: &str, filename: &str) -> Result<()> {
    let Some(obj) = graph.as_object_mut() else {
        bail!("workflow root is not an object");
    };
    obj.insert(
        node_id.to_string(),
        json!({
            "class_type": "LoadImage",
            "inputs": {
                "image": filename
            }
        }),
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_length_grid_matches_17k_plus_5() {
        assert_eq!(seconds_to_minimax_frames(0.9), 22);
        assert_eq!(seconds_to_minimax_frames(1.0), 39);
        assert_eq!(seconds_to_minimax_frames(2.3), 56);
        assert_eq!(seconds_to_minimax_frames(3.75), 90);
        assert_eq!(seconds_to_minimax_frames(5.0), 124);
        assert_eq!(seconds_to_minimax_frames(5.17), 124);
        assert_eq!(seconds_to_minimax_frames(7.2), 175);
        assert_eq!(seconds_to_minimax_frames(10.0), 243);
        for secs in [0.9, 1.0, 2.5, 4.0, 5.0, 6.5, 8.0, 12.0, 15.0] {
            let f = seconds_to_minimax_frames(secs);
            assert_eq!((f - 5) % 17, 0, "failed for {secs}s -> {f}");
        }
    }

    #[test]
    fn dynamic_multi_reference_edit_wires_1_to_16_images() {
        let files: Vec<String> = (1..=5).map(|i| format!("upload_{i}.png")).collect();
        let spec = WorkflowSpec {
            kind: WorkflowKind::MinimaxImageEdit,
            prompt: normalize_picture_tags(
                "Combine @1 face with image 2 outfit and @3 background",
                5,
            ),
            negative_prompt: String::new(),
            width: 0,
            height: 0,
            seed: 777,
            steps: 10,
            uploaded_images: files,
            uploaded_videos: vec![],
            uploaded_audio: None,
            video_frames: 0,
            filename_prefix: "test_edit".to_string(),
            ..Default::default()
        };
        let graph = build_api_prompt(&spec).unwrap();
        assert_eq!(graph["10"]["inputs"]["width"], 0);
        assert_eq!(graph["10"]["inputs"]["height"], 0);
        assert!(
            graph["10"]["inputs"]["prompt"]
                .as_str()
                .unwrap()
                .contains("<Picture 1>")
        );
        assert!(
            graph["10"]["inputs"]["prompt"]
                .as_str()
                .unwrap()
                .contains("<Picture 2>")
        );
        for k in 0..5 {
            let nid = (100 + k).to_string();
            let key = format!("images.image_{k}");
            assert_eq!(graph[&nid]["class_type"], "LoadImage");
            assert_eq!(
                graph[&nid]["inputs"]["image"],
                format!("upload_{}.png", k + 1)
            );
            assert_eq!(graph["10"]["inputs"][&key], json!([nid, 0]));
        }
        assert!(graph.get("105").is_none());
        assert!(graph["10"]["inputs"].get("images.image_5").is_none());
    }

    #[test]
    fn fl2va_supports_single_and_dual_frame_modes() {
        let single = WorkflowSpec {
            kind: WorkflowKind::MinimaxVideoFL2VA,
            prompt: "Gentle camera push".into(),
            negative_prompt: String::new(),
            width: 1344,
            height: 768,
            seed: 99,
            steps: 8,
            uploaded_images: vec!["start.png".into()],
            uploaded_videos: vec![],
            uploaded_audio: None,
            video_frames: 124,
            filename_prefix: "fl1".into(),
            ..Default::default()
        };
        let g1 = build_api_prompt(&single).unwrap();
        assert_eq!(g1["10"]["inputs"]["first_frame"], json!(["140", 0]));
        assert_eq!(g1["140"]["class_type"], "ImageScale");
        assert_eq!(g1["140"]["inputs"]["crop"], "center");
        assert_eq!(g1["140"]["inputs"]["image"], json!(["100", 0]));
        assert!(g1["10"]["inputs"].get("last_frame").is_none());
        assert!(g1.get("101").is_none());

        let dual = WorkflowSpec {
            uploaded_images: vec!["start.png".into(), "end.png".into()],
            ..single
        };
        let g2 = build_api_prompt(&dual).unwrap();
        assert_eq!(g2["10"]["inputs"]["first_frame"], json!(["140", 0]));
        assert_eq!(g2["10"]["inputs"]["last_frame"], json!(["101", 0]));
        assert_eq!(g2["101"]["inputs"]["image"], "end.png");
    }

    #[test]
    fn all_seven_templates_parse_and_build_cleanly() {
        let cases = vec![
            WorkflowSpec {
                kind: WorkflowKind::MossT2I,
                prompt: "studio watch".into(),
                negative_prompt: String::new(),
                width: 1340,
                height: 770,
                seed: 1,
                steps: 8,
                uploaded_images: vec![],
                uploaded_videos: vec![],
                uploaded_audio: None,
                video_frames: 0,
                filename_prefix: "m1".into(),
                ..Default::default()
            },
            WorkflowSpec {
                kind: WorkflowKind::MossControl,
                prompt: "depth bike".into(),
                negative_prompt: String::new(),
                width: 1344,
                height: 768,
                seed: 2,
                steps: 8,
                uploaded_images: vec!["depth.png".into()],
                uploaded_videos: vec![],
                uploaded_audio: None,
                video_frames: 0,
                filename_prefix: "m2".into(),
                ..Default::default()
            },
            WorkflowSpec {
                kind: WorkflowKind::MinimaxImageT2I,
                prompt: "observatory".into(),
                negative_prompt: String::new(),
                width: 2048,
                height: 1152,
                seed: 3,
                steps: 10,
                uploaded_images: vec![],
                uploaded_videos: vec![],
                uploaded_audio: None,
                video_frames: 0,
                filename_prefix: "m3".into(),
                ..Default::default()
            },
            WorkflowSpec {
                kind: WorkflowKind::MinimaxVideoT2VA,
                prompt: "ocean waves".into(),
                negative_prompt: String::new(),
                width: 1344,
                height: 768,
                seed: 4,
                steps: 8,
                uploaded_images: vec![],
                uploaded_videos: vec![],
                uploaded_audio: None,
                video_frames: 124,
                filename_prefix: "m4".into(),
                ..Default::default()
            },
            WorkflowSpec {
                kind: WorkflowKind::MinimaxVideoRef2VA,
                prompt: "Using <Picture 1> and <Picture 2> walking".into(),
                negative_prompt: String::new(),
                width: 1344,
                height: 768,
                seed: 5,
                steps: 8,
                uploaded_images: vec!["a.png".into(), "b.png".into()],
                uploaded_videos: vec![],
                uploaded_audio: None,
                video_frames: 90,
                filename_prefix: "m5".into(),
                ..Default::default()
            },
        ];

        for c in cases {
            let built = build_api_prompt(&c).unwrap();
            assert!(
                built.get("90").is_some(),
                "missing output node 90 for {:?}",
                c.kind
            );
        }
    }

    #[test]
    fn video_audio_guide_wires_load_audio_and_minimax_h3_add_guide() {
        let spec = WorkflowSpec {
            kind: WorkflowKind::MinimaxVideoFL2VA,
            prompt: "The person sings expressively along to the song.".into(),
            negative_prompt: String::new(),
            width: 544,
            height: 960,
            seed: 2026,
            steps: 8,
            uploaded_images: vec!["portrait.jpg".into()],
            uploaded_videos: vec![],
            uploaded_audio: Some("vocal_clip.mp3".into()),
            video_frames: 124,
            filename_prefix: "sing_test".into(),
            ..Default::default()
        };
        let g = build_api_prompt(&spec).unwrap();
        assert_eq!(g["10"]["inputs"]["first_frame"], json!(["140", 0]));
        assert_eq!(g["140"]["class_type"], "ImageScale");
        assert_eq!(g["120"]["class_type"], "LoadAudio");
        assert_eq!(g["120"]["inputs"]["audio"], "vocal_clip.mp3");
        assert_eq!(g["11"]["class_type"], "MiniMaxH3AddGuide");
        assert_eq!(g["11"]["inputs"]["positive"], json!(["10", 0]));
        assert_eq!(g["11"]["inputs"]["latent"], json!(["10", 1]));
        assert_eq!(g["11"]["inputs"]["audio_vae"], json!(["6", 0]));
        assert_eq!(g["11"]["inputs"]["audio"], json!(["120", 0]));
        assert_eq!(g["11"]["inputs"]["frame_idx"], 0);
        assert_eq!(g["21"]["inputs"]["conditioning"], json!(["11", 0]));
        assert_eq!(g["90"]["inputs"]["audio"], json!(["120", 0]));
        assert!(
            g.get("26").is_none(),
            "VAEDecodeAudio must be pruned when muxing reference audio directly"
        );
    }

    #[test]
    fn ref2va_actor_transfer_wires_picture_and_vhs_load_video_h3() {
        let prompt = normalize_video_and_picture_tags(
            "Replace the actor's face in the clip with my photo",
            1,
            &[true, false],
        );
        assert!(prompt.contains("<Picture 1>"));
        assert!(prompt.contains("<Video 1>"));
        assert!(prompt.contains("<Audio 1>"));
        assert!(prompt.contains("<Video 2>"));

        let spec = WorkflowSpec {
            kind: WorkflowKind::MinimaxVideoRef2VA,
            prompt,
            negative_prompt: String::new(),
            width: 544,
            height: 960,
            seed: 404,
            steps: 8,
            uploaded_images: vec!["my_portrait.jpg".into()],
            uploaded_videos: vec![
                UploadedRefVideo {
                    filename: "actor_scene.mp4".into(),
                    has_audio: true,
                },
                UploadedRefVideo {
                    filename: "silent_dance.mp4".into(),
                    has_audio: false,
                },
            ],
            uploaded_audio: None,
            video_frames: 124,
            filename_prefix: "actor_swap".into(),
            ..Default::default()
        };
        let g = build_api_prompt(&spec).unwrap();
        assert_eq!(g["100"]["class_type"], "LoadImage");
        assert_eq!(g["100"]["inputs"]["image"], "my_portrait.jpg");
        assert_eq!(
            g["10"]["inputs"]["ref_images.ref_image_0"],
            json!(["100", 0])
        );

        assert_eq!(g["130"]["class_type"], "VHS_LoadVideo");
        assert_eq!(g["130"]["inputs"]["video"], "actor_scene.mp4");
        assert_eq!(g["130"]["inputs"]["format"], "H3");
        assert_eq!(g["130"]["inputs"]["custom_width"], 544);
        assert_eq!(g["130"]["inputs"]["custom_height"], 960);
        assert_eq!(g["130"]["inputs"]["frame_load_cap"], 124);
        assert_eq!(
            g["10"]["inputs"]["ref_videos.ref_video_0"],
            json!(["130", 0])
        );
        assert_eq!(
            g["10"]["inputs"]["ref_video_audios.ref_video_audio_0"],
            json!(["130", 2])
        );

        // Second silent clip must NOT wire output 2 (`audio`) so VHS lazy_get_audio never errors
        assert_eq!(g["131"]["class_type"], "VHS_LoadVideo");
        assert_eq!(
            g["10"]["inputs"]["ref_videos.ref_video_1"],
            json!(["131", 0])
        );
        assert!(
            g["10"]["inputs"]
                .get("ref_video_audios.ref_video_audio_1")
                .is_none()
        );
    }

    #[test]
    fn serde_names_match_the_stored_workflow_ids() {
        for kind in [
            WorkflowKind::MossT2I,
            WorkflowKind::MossControl,
            WorkflowKind::MinimaxImageT2I,
            WorkflowKind::MinimaxImageEdit,
            WorkflowKind::MinimaxVideoT2VA,
            WorkflowKind::MinimaxVideoFL2VA,
            WorkflowKind::MinimaxVideoRef2VA,
        ] {
            assert_eq!(serde_json::to_value(kind).unwrap(), json!(kind.as_str()));
        }
    }

    #[test]
    fn every_video_graph_routes_the_model_through_spectrum_before_sigma_shift() {
        for (kind, imgs) in [
            (WorkflowKind::MinimaxVideoT2VA, vec![]),
            (WorkflowKind::MinimaxVideoFL2VA, vec!["a.png".to_string()]),
            (WorkflowKind::MinimaxVideoRef2VA, vec!["a.png".to_string()]),
        ] {
            let g = build_api_prompt(&WorkflowSpec {
                kind,
                width: 960,
                height: 544,
                video_frames: 124,
                uploaded_images: imgs,
                ..Default::default()
            })
            .unwrap();
            assert_eq!(g["8"]["class_type"], "SpectrumApplyMiniMaxH3", "{kind:?}");
            assert_eq!(g["8"]["inputs"]["model"], json!(["2", 0]));
            assert_eq!(g["3"]["inputs"]["model"], json!(["8", 0]));
            assert_eq!(g["21"]["inputs"]["model"], json!(["3", 0]));
        }
    }

    #[test]
    fn single_reference_edit_is_pixel_locked_only_when_requested() {
        let spec = WorkflowSpec {
            kind: WorkflowKind::MinimaxImageEdit,
            uploaded_images: vec!["photo.jpg".into()],
            align_to_source: true,
            ..Default::default()
        };
        let g = build_api_prompt(&spec).unwrap();
        assert_eq!(g["85"]["class_type"], "PixelDriftFix");
        assert_eq!(g["85"]["inputs"]["edited_image"], json!(["25", 0]));
        assert_eq!(g["85"]["inputs"]["source_image"], json!(["82", 0]));
        // Source is scaled to the edit's own size, never the other way round.
        assert_eq!(g["82"]["inputs"]["image"], json!(["100", 0]));
        assert_eq!(g["82"]["inputs"]["width"], json!(["81", 0]));
        assert_eq!(g["81"]["inputs"]["image"], json!(["25", 0]));
        assert_eq!(g["90"]["inputs"]["images"], json!(["85", 0]));

        let plain = build_api_prompt(&WorkflowSpec {
            align_to_source: false,
            ..spec.clone()
        })
        .unwrap();
        assert!(plain.get("85").is_none());
        assert_eq!(plain["90"]["inputs"]["images"], json!(["25", 0]));

        let multi = build_api_prompt(&WorkflowSpec {
            uploaded_images: vec!["a.png".into(), "b.png".into()],
            ..spec
        })
        .unwrap();
        assert!(
            multi.get("85").is_none(),
            "multi-ref edits are compositions, not in-place"
        );
    }

    #[test]
    fn hd_upgrade_samples_four_base_sigmas_then_refines_the_upscaled_latent() {
        let spec = WorkflowSpec {
            kind: WorkflowKind::MinimaxVideoT2VA,
            width: 960,
            height: 544,
            video_frames: 124,
            hd_upscale_to: Some((1344, 768)),
            ..Default::default()
        };
        let g = build_api_prompt(&spec).unwrap();
        assert_eq!(g["30"]["class_type"], "SplitSigmas");
        assert_eq!(g["30"]["inputs"]["step"], 4);
        assert_eq!(g["24"]["inputs"]["sigmas"], json!(["30", 0]));
        // Stage 1 hands its denoised AV latent to the separator.
        assert_eq!(g["31"]["inputs"]["av_latent"], json!(["24", 1]));
        assert_eq!(g["32"]["class_type"], "MinimaxH3LatentUpscaler3D");
        assert_eq!(g["32"]["inputs"]["mode"], "target dimensions");
        assert_eq!(g["32"]["inputs"]["mode.width"], 1344);
        assert_eq!(g["32"]["inputs"]["mode.height"], 768);
        assert_eq!(g["32"]["inputs"]["device"], "rocm");
        assert_eq!(g["33"]["inputs"]["video_latent"], json!(["32", 0]));
        assert_eq!(g["33"]["inputs"]["audio_latent"], json!(["31", 1]));
        assert_eq!(g["34"]["inputs"]["sigmas"], HD_REFINE_SIGMAS);
        assert_eq!(g["36"]["inputs"]["latent_image"], json!(["33", 0]));
        assert_eq!(g["36"]["inputs"]["noise"], json!(["20", 0]));
        assert_eq!(g["35"]["inputs"]["conditioning"], json!(["10", 0]));
        assert_eq!(g["25"]["inputs"]["samples"], json!(["36", 0]));
        assert_eq!(g["26"]["inputs"]["samples"], json!(["36", 0]));
        // Base pass still samples at 540p.
        assert_eq!(g["10"]["inputs"]["width"], 960);
    }

    #[test]
    fn hd_upgrade_of_lip_sync_frame_animation_rebuilds_guides_at_target_size() {
        let spec = WorkflowSpec {
            kind: WorkflowKind::MinimaxVideoFL2VA,
            width: 544,
            height: 960,
            video_frames: 124,
            uploaded_images: vec!["portrait.jpg".into()],
            uploaded_audio: Some("song.mp3".into()),
            hd_upscale_to: Some((768, 1344)),
            ..Default::default()
        };
        let g = build_api_prompt(&spec).unwrap();
        assert_eq!(g["12"]["class_type"], "MiniMaxH3ImageToVideo");
        assert_eq!(g["12"]["inputs"]["width"], 768);
        assert_eq!(g["12"]["inputs"]["height"], 1344);
        assert_eq!(g["12"]["inputs"]["first_frame"], json!(["141", 0]));
        assert_eq!(g["141"]["inputs"]["width"], 768);
        assert_eq!(g["141"]["inputs"]["crop"], "center");
        assert_eq!(g["13"]["class_type"], "MiniMaxH3AddGuide");
        assert_eq!(g["13"]["inputs"]["positive"], json!(["12", 0]));
        assert_eq!(g["13"]["inputs"]["latent"], json!(["33", 0]));
        assert_eq!(g["35"]["inputs"]["conditioning"], json!(["13", 0]));
        // Stage 1 keeps its own 540p guide; reference audio is muxed directly.
        assert_eq!(g["21"]["inputs"]["conditioning"], json!(["11", 0]));
        assert!(g.get("26").is_none());
        assert_eq!(g["90"]["inputs"]["audio"], json!(["120", 0]));

        let ref2va = build_api_prompt(&WorkflowSpec {
            kind: WorkflowKind::MinimaxVideoRef2VA,
            uploaded_audio: None,
            ..spec
        })
        .unwrap();
        assert_eq!(ref2va["34"]["inputs"]["sigmas"], HD_REFINE_SIGMAS_REF2VA);
        assert!(ref2va.get("12").is_none());
    }

    #[test]
    fn extend_continues_the_source_clip_through_a_masked_av_prefix() {
        assert_eq!(extend_generation_frames(5.0), 175);
        let spec = WorkflowSpec {
            kind: WorkflowKind::MinimaxVideoExtend,
            prompt: "Continue: she waves".into(),
            seed: 9,
            steps: 8,
            video_frames: extend_generation_frames(5.0),
            uploaded_images: vec!["face.png".into()],
            uploaded_videos: vec![UploadedRefVideo {
                filename: "clip.mp4".into(),
                has_audio: true,
            }],
            filename_prefix: "ext".into(),
            ..Default::default()
        };
        let g = build_api_prompt(&spec).unwrap();
        assert_eq!(
            g["1"]["inputs"]["unet_name"],
            "minimax_h3_ref2va_pruned_int8_convrot.safetensors"
        );
        assert_eq!(g["135"]["class_type"], "VHS_LoadVideo");
        assert_eq!(g["135"]["inputs"]["video"], "clip.mp4");
        assert_eq!(g["136"]["inputs"]["images"], json!(["135", 0]));
        assert_eq!(g["10"]["inputs"]["width"], json!(["136", 1]));
        assert_eq!(g["10"]["inputs"]["height"], json!(["136", 2]));
        assert_eq!(g["10"]["inputs"]["length"], 175);
        assert_eq!(
            g["10"]["inputs"]["ref_images.ref_image_0"],
            json!(["100", 0])
        );
        assert!(g["10"]["inputs"].get("ref_videos.ref_video_0").is_none());
        assert_eq!(g["12"]["class_type"], "MiniMaxH3StartMaskedContext");
        assert_eq!(g["12"]["inputs"]["latent"], json!(["10", 1]));
        assert_eq!(g["12"]["inputs"]["context_length"], EXTEND_CONTEXT_FRAMES);
        assert_eq!(g["12"]["inputs"]["source_audio"], json!(["135", 2]));
        assert_eq!(g["24"]["inputs"]["latent_image"], json!(["12", 0]));
        assert_eq!(g["90"]["class_type"], "MiniMaxH3StreamLiveExtensionAVToVHS");
        assert_eq!(g["90"]["inputs"]["extension_1"], json!(["24", 0]));
        assert_eq!(g["90"]["inputs"]["source_frames"], json!(["136", 0]));
        assert_eq!(g["90"]["inputs"]["filename_prefix"], "ext");
        assert_eq!(g["137"]["inputs"]["start"], "Existing Video");
        assert!(g.get("25").is_none() && g.get("26").is_none());
        assert!(g.get("138").is_none());

        // A silent source gets a silent track of the same length.
        let silent = build_api_prompt(&WorkflowSpec {
            uploaded_images: vec![],
            uploaded_videos: vec![UploadedRefVideo {
                filename: "mute.mp4".into(),
                has_audio: false,
            }],
            source_duration_secs: Some(4.2),
            ..spec.clone()
        })
        .unwrap();
        assert_eq!(silent["138"]["class_type"], "EmptyAudio");
        assert_eq!(silent["138"]["inputs"]["duration"], 4.2);
        assert_eq!(silent["12"]["inputs"]["source_audio"], json!(["138", 0]));
        assert_eq!(silent["90"]["inputs"]["source_audio"], json!(["138", 0]));
        assert!(silent.get("100").is_none());

        // HD two-stage is not applied to extensions.
        let hd = build_api_prompt(&WorkflowSpec {
            hd_upscale_to: Some((1344, 768)),
            ..spec
        })
        .unwrap();
        assert!(hd.get("32").is_none());
    }

    #[test]
    fn subject_swap_tracks_crops_and_pastes_back_into_the_source() {
        let spec = WorkflowSpec {
            kind: WorkflowKind::MinimaxVideoSubjectSwap,
            prompt: "<Subject 1> is the character represented in <Picture 1>.".into(),
            seed: 3,
            steps: 8,
            video_frames: 107,
            uploaded_images: vec!["me.png".into()],
            uploaded_videos: vec![UploadedRefVideo {
                filename: "dance.mp4".into(),
                has_audio: true,
            }],
            filename_prefix: "swap".into(),
            ..Default::default()
        };
        let g = build_api_prompt(&spec).unwrap();
        assert_eq!(
            g["1"]["inputs"]["unet_name"],
            "minimax_h3_fl2va_pruned_int8_convrot.safetensors"
        );
        assert_eq!(g["3"]["inputs"]["model"], json!(["8", 0]));
        assert_eq!(g["130"]["inputs"]["frame_load_cap"], 107);
        assert_eq!(g["152"]["inputs"]["text"], "head");
        assert_eq!(g["153"]["inputs"]["images"], json!(["150", 0]));
        assert_eq!(g["155"]["inputs"]["masks"], json!(["154", 0]));
        assert_eq!(g["156"]["inputs"]["model"], json!(["8", 0]));
        assert_eq!(g["160"]["inputs"]["latent_mask"], json!(["156", 2]));
        assert_eq!(g["160"]["inputs"]["audio"], json!(["130", 2]));
        assert_eq!(g["10"]["class_type"], "MiniMaxH3ReferenceToVideo");
        assert_eq!(g["10"]["inputs"]["length"], json!(["158", 2]));
        assert_eq!(
            g["10"]["inputs"]["ref_images.ref_image_0"],
            json!(["100", 0])
        );
        assert!(g["10"]["inputs"].get("first_frame").is_none());
        assert_eq!(g["24"]["inputs"]["latent_image"], json!(["160", 0]));
        assert_eq!(g["161"]["inputs"]["cropped_images"], json!(["25", 0]));
        assert_eq!(g["161"]["inputs"]["original_images"], json!(["150", 0]));
        assert_eq!(g["90"]["inputs"]["images"], json!(["161", 0]));
        assert_eq!(g["90"]["inputs"]["audio"], json!(["130", 2]));
        assert!(g.get("26").is_none());
        assert_eq!(subject_swap_canvas(1080, 1920), (544, 960));
        assert_eq!(subject_swap_canvas(1920, 1080), (960, 544));

        let silent = build_api_prompt(&WorkflowSpec {
            uploaded_videos: vec![UploadedRefVideo {
                filename: "mute.mp4".into(),
                has_audio: false,
            }],
            swap_whole_person: true,
            ..spec
        })
        .unwrap();
        assert_eq!(silent["152"]["inputs"]["text"], "person");
        assert_eq!(silent["159"]["class_type"], "EmptyAudio");
        assert_eq!(silent["160"]["inputs"]["audio"], json!(["159", 0]));
        assert!(silent["90"]["inputs"].get("audio").is_none());
    }

    #[test]
    fn outpaint_pads_the_source_and_stitches_the_detailed_canvas() {
        let spec = WorkflowSpec {
            kind: WorkflowKind::MinimaxImageOutpaint,
            prompt: "Outpaint <Picture 1>".into(),
            seed: 11,
            steps: 10,
            width: 1434,
            height: 1434,
            uploaded_images: vec!["cat.png".into()],
            outpaint_pad: [205, 205, 205, 205],
            filename_prefix: "out".into(),
            ..Default::default()
        };
        let g = build_api_prompt(&spec).unwrap();
        assert!(g.get("10").is_none() && g.get("100").is_none());
        let pad = &g["200"]["inputs"];
        assert_eq!(pad["image"], "cat.png");
        assert_eq!(
            [
                &pad["pad_left"],
                &pad["pad_top"],
                &pad["pad_right"],
                &pad["pad_bottom"]
            ],
            [&json!(205), &json!(205), &json!(205), &json!(205)]
        );
        assert_eq!(pad["resize_to_megapixels"], false);
        assert_eq!(g["210"]["inputs"]["mode.images.image_0"], json!(["201", 0]));
        assert_eq!(g["211"]["inputs"]["latent"], json!(["209", 0]));
        assert_eq!(g["21"]["inputs"]["model"], json!(["211", 0]));
        assert_eq!(g["21"]["inputs"]["conditioning"], json!(["210", 1]));
        assert_eq!(g["23"]["inputs"]["model"], json!(["211", 0]));
        assert_eq!(g["24"]["inputs"]["latent_image"], json!(["209", 0]));
        assert_eq!(g["214"]["inputs"]["image"], json!(["212", 0]));
        assert_eq!(g["214"]["inputs"]["guider"], json!(["213", 0]));
        assert_eq!(g["215"]["inputs"]["inpainted"], json!(["214", 0]));
        assert_eq!(g["90"]["inputs"]["images"], json!(["215", 0]));
        assert_eq!(g["90"]["inputs"]["filename_prefix"], "out");

        let huge = build_api_prompt(&WorkflowSpec {
            width: 5000,
            height: 4000,
            ..spec.clone()
        })
        .unwrap();
        assert_eq!(huge["200"]["inputs"]["resize_to_megapixels"], true);
        assert_eq!(
            huge["200"]["inputs"]["megapixels"],
            OUTPAINT_MAX_CANVAS_MEGAPIXELS
        );

        assert!(
            build_api_prompt(&WorkflowSpec {
                outpaint_pad: [0; 4],
                ..spec
            })
            .is_err()
        );
    }
}
