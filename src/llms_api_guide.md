# Frank Media Studio — LLM & Agent API Guide (`/api/v1`)

Frank Media Studio exposes a clean, stateless JSON REST API under `/api/v1` designed for AI coding agents and LLM harnesses (Antigravity, OpenCode, Claude Code, Codex, MCP servers, Python scripts, and `curl`).

- **OpenAPI 3.1 Schema**: `GET /api/v1/openapi.json`
- **Capabilities & Live GPU Status**: `GET /api/v1/status`
- **This Agent Manual**: `GET /llms.txt`

No API key or session cookie is required on trusted local/LAN deployments. Set `FRANK_URL` (for example `http://localhost:3110`) and call the JSON endpoints below.

---

## 1. Quick Mental Model for Agents

1. **Images take ~20–90s** (depending on whether the ROCm model stack is already warm in unified VRAM). For still images, pass `"wait": true` (and `"wait_timeout_secs": 600`) to `POST /api/v1/generations` so you receive the finished image URL in a **single HTTP call**.
2. **Videos take ~7m warm (~25–32m on a cold 50 GB model load)**. For video generations (`mode: "video"`, audio lip-sync, or `<Video 1>` actor transfer), omit `"wait"` (defaults to `false`), read `job_id` + `poll_url`, and poll `GET /api/v1/jobs/{job_id}` every 10–15 seconds until `status` is `"completed"`, `"failed"`, or `"canceled"`.
3. **Single-flight GPU queue**: The server manages a single unified-memory GPU across 3 heavy stacks (`moss-image`, `minimax-image`, `minimax-video`). You can safely enqueue multiple requests; warm-stack affinity schedules matching jobs together without thrashing VRAM.
4. **Downloading results**: Every completed job returns `output.url` (relative path like `/media/outputs/<uuid>.png` or `.mp4`). Download the raw bytes via `GET ${FRANK_URL}${output.url}`.

---

## 2. Modes, Aspect Ratios & Reference Tags

### `mode` values
| `mode` | Underlying Pipeline | Best For |
| :--- | :--- | :--- |
| `"auto"` *(default)* | AI Director auto-selects | Picks image vs edit vs video based on prompt + attached assets |
| `"best_image"` *(alias `"image"`)* | MiniMax H3 Image (2K, 10 steps) | Photorealistic scenes, portraits, typography, 1–16 image edits |
| `"fast_image"` *(alias `"draft"`)* | MOSS Image Ultra (8-step Turbo) | Rapid ~15s concept drafts & stylized illustrations |
| `"depth_control"` | MOSS + DepthAnythingV2 | Re-rendering 1 reference image while preserving 3D scene depth |
| `"video"` | MiniMax H3 Video+Audio (24 fps MP4) | Text-to-video+audio, photo animation, song lip-sync, actor swap |

### `aspect` values
- `"auto"` *(default — matches `<Picture 1>` on edits, `<Video 1>` on actor transfer, or `16:9` on T2I)*
- `"16:9"` (widescreen: `2048×1152` HD image / `1344×768` draft / `960×544` balanced video)
- `"1:1"` (square: `1536×1536` HD image / `1024×1024` draft / `736×736` video)
- `"9:16"` (vertical portrait: `1152×2048` HD image / `768×1344` draft / `544×960` video)
- `"3:2"` / `"2:3"` (classic photography aspect ratios)
- *Tip*: Including `"720p"` or `"hd video"` in a video prompt steps video resolution up to `1344×768` / `768×1344`.

### Prompt Reference Tags (Auto-Normalized)
- **Reference Images (`1..16`)**: Refer to them as `<Picture 1>`, `<Picture 2>`, etc. (shorthands like `@1`, `@2`, `image 1` are normalized automatically; if omitted, `<Picture 1>` is bound automatically).
- **Reference Videos (`1..3`)**: Refer to them as `<Video 1>`, `<Video 2>`, `<Video 3>` (and `<Audio 1>` for `<Video 1>`'s soundtrack). Attaching `<Picture 1>` + `<Video 1>` runs generative actor/motion transfer (`MiniMaxH3ReferenceToVideo`).
- **Audio Guide (`audio_guide_id` or inline `audio_guide`)**: Anchors a song or voice `.mp3`/`.wav` at frame 0 via `MiniMaxH3AddGuide` for lip-synced singing/speaking and muxes the original crisp audio onto the output MP4.

### Follow-up actions on a finished video
- **Upgrade to HD (`upscale_video_asset_id`)**: pass the `output.id` of a generated video at the balanced `≤540p` tier. The studio re-runs that clip's recorded plan (same workflow, prompt, references and seed): 4 base steps at 540p, a `MinimaxH3LatentUpscaler3D` latent upscale to the HD tier (`1344×768`-class, same aspect), then a short refine pass. `prompt` and reference fields are ignored. Returns `400` for assets this studio didn't generate.
  ```bash
  curl -sS -X POST "$FRANK_URL/api/v1/generations" -H "Content-Type: application/json" \
    -d '{"upscale_video_asset_id": "<video output.id>", "wait": true, "wait_timeout_secs": 1800}'
  ```

- **Extend (`extend_video_asset_id`)**: continue any video asset. `prompt` = what happens next (optional), `duration_secs` = seconds of new content (default `5`, range `2–10`). The clip's last 39 frames and sound are kept as a protected prefix, so motion and audio continue without a cut; the output is one MP4 containing the source plus the extension. Attached reference images are identity references only.
  ```bash
  curl -sS -X POST "$FRANK_URL/api/v1/generations" -H "Content-Type: application/json" \
    -d '{"extend_video_asset_id": "<video id>", "prompt": "She turns toward the camera and laughs", "wait": true, "wait_timeout_secs": 1800}'
  ```

- **Outpaint**: one reference image plus "zoom out", "outpaint", "uncrop", "expand/extend the image", "wider view"… pads the picture (by 1.4× evenly, to the `aspect` preset or a ratio named in the prompt such as `16:9`, one axis for "wider"/"taller", mostly downward for "full body") and fills the new areas in the same style while `<Picture 1>` stays pixel-identical. Extra words describe what the new areas show.

### Automatic quality steps (no parameters)
- Every MiniMax H3 video runs with the Spectrum step forecaster (`SpectrumApplyMiniMaxH3`), which skips some transformer evaluations for faster sampling.
- Highlighted-region edits (`highlight_guide_id`) keep the original pixels everywhere outside the brushed area (feathered), so the rest of the photo can't drift.
- Single-image in-place edits (one reference, no reframing words like "zoom out" or "new angle", no highlight guide) are re-aligned onto the original photo with `PixelDriftFix`, so untouched areas don't shift by a few pixels.

---

## 3. Core Endpoints & Copy-Paste Examples

### A. Generate an Image in One Call (`POST /api/v1/generations` with `"wait": true`)

```bash
FRANK_URL="http://localhost:3110"

curl -sS -X POST "$FRANK_URL/api/v1/generations" \
  -H "Content-Type: application/json" \
  -d '{
    "prompt": "Editorial studio photograph of a brushed-titanium mechanical watch on dark volcanic slate, dramatic rim lighting",
    "mode": "best_image",
    "aspect": "16:9",
    "wait": true,
    "wait_timeout_secs": 600
  }'
```

**Response (`200 OK`)**:
```json
{
  "ok": true,
  "job_id": "5b9f7e1c-...",
  "thread_id": "a12c...",
  "message_id": "9f01...",
  "status": "completed",
  "phase": "completed",
  "percent": 100,
  "step": 10,
  "total_steps": 10,
  "detail": "Completed in 38.4s",
  "workflow": "MiniMax H3 Image • High-Res T2I",
  "stack": "MiniMax H3 Image (ROCm)",
  "director_notes": "Selected MiniMax H3 Image • High-Res T2I • 2048×1152",
  "timed_out_waiting": false,
  "error": null,
  "output": {
    "id": "d8e4...",
    "kind": "generated_image",
    "mime_type": "image/png",
    "url": "/media/outputs/d8e4....png",
    "original_name": "frank_5b9f7e1c_00001_.png",
    "width": 2048,
    "height": 1152,
    "duration_secs": null,
    "byte_size": 2841920,
    "starred": false
  },
  "poll_url": "/api/v1/jobs/5b9f7e1c-...",
  "cancel_url": "/api/v1/jobs/5b9f7e1c-.../cancel"
}
```

Download the generated file:
```bash
curl -fsSL "$FRANK_URL/media/outputs/d8e4....png" -o watch.png
```

---

### B. Edit / Combine Reference Images (Inline Base64 OR Multipart Upload)

**Option 1 — Single JSON call with inline base64 (`reference_images`)**:
```bash
IMG_B64="$(base64 -w0 portrait.jpg)"

curl -sS -X POST "$FRANK_URL/api/v1/generations" \
  -H "Content-Type: application/json" \
  -d "{
    \"prompt\": \"Keep <Picture 1>'s exact face and identity, dressed in a tailored dark olive linen jacket inside a sunlit Tokyo cafe\",
    \"mode\": \"best_image\",
    \"reference_images\": [
      { \"filename\": \"portrait.jpg\", \"data_base64\": \"$IMG_B64\" }
    ],
    \"wait\": true,
    \"wait_timeout_secs\": 600
  }"
```

**Option 2 — Upload binary files once via `POST /api/upload` (or JSON `POST /api/v1/assets`) and reuse their `id`s**:
```bash
# Multipart upload supports images (.png/.jpg/.webp), audio (.mp3/.wav/.m4a/.ogg/.flac), and video (.mp4/.webm/.mov)
UPLOAD_JSON=$(curl -sS -X POST "$FRANK_URL/api/upload" \
  -F "files=@person.jpg" \
  -F "files=@outfit.png")

# Extract asset IDs (e.g. with jq: .assets[0].id, .assets[1].id)
curl -sS -X POST "$FRANK_URL/api/v1/generations" \
  -H "Content-Type: application/json" \
  -d '{
    "prompt": "Put <Picture 1> in the jacket from <Picture 2> standing on a rainy neon crosswalk at night",
    "mode": "best_image",
    "reference_image_ids": ["<ID_1>", "<ID_2>"],
    "wait": true
  }'
```

---

### C. Multi-Turn Conversational Editing (Same `thread_id`)

Create or reuse a `thread_id` to iterate naturally without re-uploading the previous output image:
```bash
# Turn 1 creates an image in a new named thread:
RESP=$(curl -sS -X POST "$FRANK_URL/api/v1/generations" \
  -H "Content-Type: application/json" \
  -d '{"prompt": "Cozy A-frame cabin in a pine forest at dusk", "thread_title": "Cabin Concept", "wait": true}')

THREAD_ID=$(printf '%s' "$RESP" | jq -r '.thread_id')

# Turn 2 edits Turn 1's output image automatically via thread context:
curl -sS -X POST "$FRANK_URL/api/v1/generations" \
  -H "Content-Type: application/json" \
  -d "{\"thread_id\": \"$THREAD_ID\", \"prompt\": \"Now make it winter with snow on the roof and northern lights in the sky\", \"wait\": true}"
```

---

### D. Animate Photo Singing a Song (Audio Guide Lip-Sync — Async Poll)

```bash
# 1. Upload portrait + vocal MP3
UP=$(curl -sS -X POST "$FRANK_URL/api/upload" \
  -F "files=@portrait.jpg" \
  -F "files=@song_clip.mp3")
PHOTO_ID=$(printf '%s' "$UP" | jq -r '.assets[0].id')
AUDIO_ID=$(printf '%s' "$UP" | jq -r '.assets[1].id')

# 2. Enqueue async video job (wait: false)
JOB=$(curl -sS -X POST "$FRANK_URL/api/v1/generations" \
  -H "Content-Type: application/json" \
  -d "{
    \"prompt\": \"The person sings expressively along to the song towards the camera, natural lip synchronization and warm expressions\",
    \"mode\": \"video\",
    \"duration_secs\": 5.0,
    \"reference_image_ids\": [\"$PHOTO_ID\"],
    \"audio_guide_id\": \"$AUDIO_ID\",
    \"wait\": false
  }")
JOB_ID=$(printf '%s' "$JOB" | jq -r '.job_id')

# 3. Poll every 15s until status is completed/failed/canceled
curl -sS "$FRANK_URL/api/v1/jobs/$JOB_ID"
```

---

### E. Reference Video: Subject Swap or Motion Transfer (`<Picture 1>` + `<Video 1>`)

One photo plus one clip is routed by the wording of the prompt:
- **Subject swap** (`swap` / `replace` / `instead of` + `face`/`head` or `actor`/`person`/`dancer`…, no new background): SAM 3.1 tracks the head (face/head wording) or the whole person through `<Video 1>`, only that region is regenerated with `<Picture 1>`'s identity, and it is blended back into the original frames. Background, camera and sound are the source clip's own; output length is the clip's length (≤10.2 s) at the 540p tier.
- **Motion transfer** (anything else, e.g. "make <Picture 1> dance like <Video 1> on a beach"): a new clip is rendered from scratch with `<Picture 1>`'s person performing `<Video 1>`'s motion.

Upload a reference video clip (`.mp4`/`.webm`/`.mov`, 2–10s) and a photo of the target person:
```bash
UP=$(curl -sS -X POST "$FRANK_URL/api/upload" \
  -F "files=@my_photo.jpg" \
  -F "files=@actor_clip.mp4")
PHOTO_ID=$(printf '%s' "$UP" | jq -r '.assets[0].id')
VIDEO_ID=$(printf '%s' "$UP" | jq -r '.assets[1].id')

curl -sS -X POST "$FRANK_URL/api/v1/generations" \
  -H "Content-Type: application/json" \
  -d "{
    \"prompt\": \"Replace the actor in <Video 1> with the person in <Picture 1>, matching <Video 1>'s camera framing, gestures, and expressions\",
    \"mode\": \"video\",
    \"reference_image_ids\": [\"$PHOTO_ID\"],
    \"reference_video_ids\": [\"$VIDEO_ID\"]
  }"
```

---

## 4. Complete Endpoint Summary

| Method & Path | Purpose |
| :--- | :--- |
| `GET /llms.txt` | Plain-text Markdown manual for LLM agents |
| `GET /api/v1` | JSON index of API endpoints, modes, aspects, and live GPU status |
| `GET /api/v1/openapi.json` | OpenAPI 3.1.0 specification |
| `GET /api/v1/status` | Live GPU status, VRAM usage, active stack, and waiting queue |
| `POST /api/v1/gpu/free` | Stop idle/active ComfyUI containers and release unified VRAM |
| `POST /api/upload` | Multipart binary upload (`files=@...`) for images, audio, and video |
| `POST /api/v1/assets` | JSON base64 / data-URI upload (`{ filename, content_type?, data_base64 }`) |
| `GET /api/v1/assets` | List/filter gallery creations (`?filter=all\|starred\|images\|videos&q=...&limit=50`) |
| `GET /api/v1/assets/{asset_id}` | Inspect metadata and download URL for an asset |
| `POST /api/v1/assets/{asset_id}/star` | Toggle favorite star on an asset |
| `POST /api/v1/prompts/polish` | Expand a short prompt (`{ prompt, mode?, ref_count? }`) |
| `POST /api/v1/generations` | Submit an image or video generation (supports inline base64 & `wait: true`) |
| `GET /api/v1/jobs/{job_id}` | Poll live or persisted job status, progress %, and output asset |
| `POST /api/v1/jobs/{job_id}/cancel` | Cancel a queued or running job |
| `GET /api/v1/threads` | List studio conversation threads |
| `POST /api/v1/threads` | Create a new studio conversation thread (`{ title }`) |
| `GET /api/v1/threads/{thread_id}` | Fetch thread metadata and full turn-by-turn message history |
