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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowKind {
    MossT2I,
    MossControl,
    MinimaxImageT2I,
    MinimaxImageEdit,
    MinimaxVideoT2VA,
    MinimaxVideoFL2VA,
    MinimaxVideoRef2VA,
}

impl WorkflowKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::MossT2I => "moss_t2i",
            Self::MossControl => "moss_control",
            Self::MinimaxImageT2I => "minimax_image_t2i",
            Self::MinimaxImageEdit => "minimax_image_edit",
            Self::MinimaxVideoT2VA => "minimax_video_t2va",
            Self::MinimaxVideoFL2VA => "minimax_video_fl2va",
            Self::MinimaxVideoRef2VA => "minimax_video_ref2va",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::MossT2I => "MOSS Image • 8-Step Turbo",
            Self::MossControl => "MOSS Image • Depth Structure Control",
            Self::MinimaxImageT2I => "MiniMax H3 Image • High-Res T2I",
            Self::MinimaxImageEdit => "MiniMax H3 Image • Multi-Ref Edit",
            Self::MinimaxVideoT2VA => "MiniMax H3 Video+Audio • Text-to-Video",
            Self::MinimaxVideoFL2VA => "MiniMax H3 Video+Audio • Frame Animation",
            Self::MinimaxVideoRef2VA => "MiniMax H3 Video+Audio • Multi-Ref Cast",
        }
    }

    pub fn stack(&self) -> StackKind {
        match self {
            Self::MossT2I | Self::MossControl => StackKind::MossImage,
            Self::MinimaxImageT2I | Self::MinimaxImageEdit => StackKind::MinimaxImage,
            Self::MinimaxVideoT2VA | Self::MinimaxVideoFL2VA | Self::MinimaxVideoRef2VA => {
                StackKind::MinimaxVideo
            }
        }
    }

    pub fn is_video(&self) -> bool {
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

#[derive(Debug, Clone)]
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
}

pub fn build_api_prompt(spec: &WorkflowSpec) -> Result<Value> {
    let mut graph: Value = match spec.kind {
        WorkflowKind::MossT2I => serde_json::from_str(MOSS_T2I_JSON)?,
        WorkflowKind::MossControl => serde_json::from_str(MOSS_CONTROL_JSON)?,
        WorkflowKind::MinimaxImageT2I => serde_json::from_str(MINIMAX_IMAGE_T2I_JSON)?,
        WorkflowKind::MinimaxImageEdit => serde_json::from_str(MINIMAX_IMAGE_EDIT_JSON)?,
        WorkflowKind::MinimaxVideoT2VA => serde_json::from_str(MINIMAX_VIDEO_T2VA_JSON)?,
        WorkflowKind::MinimaxVideoFL2VA => serde_json::from_str(MINIMAX_VIDEO_FL2VA_JSON)?,
        WorkflowKind::MinimaxVideoRef2VA => serde_json::from_str(MINIMAX_VIDEO_REF2VA_JSON)?,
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
    }

    if spec.kind.is_video()
        && let Some(ref audio_filename) = spec.uploaded_audio
    {
        wire_minimax_audio_guide(&mut graph, audio_filename)?;
    }

    ensure_no_cuda_only_nodes(&graph)?;
    Ok(graph)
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
}
