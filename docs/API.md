# Frank Media Studio — LLM & Agent REST API (`/api/v1`)

Frank Media Studio ships a built-in JSON REST API under `/api/v1` alongside its conversational Web UI, designed so AI coding agents (**Antigravity**, **OpenCode**, **Claude Code**, **Codex**, MCP servers) and scripts can discover capabilities and generate/edit images and videos with zero ComfyUI node knowledge.

- **Self-Discovery for LLMs**: Point any agent at `GET http://<host>:3110/llms.txt` for the full plain-text Markdown manual, or `GET http://<host>:3110/api/v1/openapi.json` for the OpenAPI 3.1 schema.
- **Shared Studio & Gallery**: Every API generation is stored in SQLite (`"API Generations"` thread by default, or any `thread_id` / `thread_title` you pass), so you can inspect, star, download, or continue iterating on API-created media right inside the Web UI.

---

## Discovery Endpoints

- `GET /llms.txt` — Complete plain-text Markdown manual with `curl` recipes for agents.
- `GET /api/v1` — JSON capability manifest, supported modes/aspects, and live GPU state.
- `GET /api/v1/openapi.json` — OpenAPI `3.1.0` JSON specification.
- `GET /api/v1/status` — Live unified VRAM reading, active ROCm container, and queue depth.

---

## Core Workflows

### 1. Synchronous One-Call Image Generation (`"wait": true`)
```bash
curl -sS -X POST http://localhost:3110/api/v1/generations \
  -H "Content-Type: application/json" \
  -d '{
    "prompt": "Architectural twilight photo of a cantilevered glass house above a misty fjord",
    "mode": "best_image",
    "aspect": "16:9",
    "wait": true,
    "wait_timeout_secs": 600
  }'
```
When `"wait": true` is set, the server awaits completion up to `wait_timeout_secs` (default `300`, max `3600`) and returns `output.url` (`/media/outputs/<uuid>.png`). If the job is still running when `wait_timeout_secs` elapses, `timed_out_waiting: true` is returned with `status: "running"` and `poll_url: "/api/v1/jobs/<job_id>"` so work is never lost.

### 2. Image Editing with Inline Base64 or Uploaded Asset IDs
Pass `reference_images: [{ "filename": "input.jpg", "data_base64": "..." }]` directly inside `POST /api/v1/generations` (supports both raw base64 and `data:image/...;base64,...` data URLs), or upload binary files via `POST /api/upload` (`multipart/form-data`, `files=@...`) / `POST /api/v1/assets` and pass `reference_image_ids: ["<id1>", "<id2>"]` (`1..16` images, referenced as `<Picture 1>..<Picture 16>` or `@1..@16`).

### 3. Video Generation, Song Lip-Sync & Reference Video Actor Transfer
- **Text or Photo to Video+Audio**: `"mode": "video"`, optional `"reference_image_ids": ["<start_id>"]` (or 2 IDs with `"video_pair_mode": "start_end"` for Start → End transitions), `"duration_secs": 5.0`.
- **Song / Voice Lip-Sync**: Upload `.mp3` / `.wav` / `.m4a` / `.ogg` / `.flac` and pass `"audio_guide_id": "<audio_asset_id>"` (or inline `"audio_guide": { "filename": "clip.mp3", "data_base64": "..." }`). Anchors frame-0 lip-sync via `MiniMaxH3AddGuide` and muxes the original audio track onto the MP4.
- **Extend a clip**: pass `"extend_video_asset_id": "<video id>"` with an optional `prompt` describing what happens next and an optional `duration_secs` (new content, default `5`, range `2–10`). The last 39 frames and audio of the clip become a protected prefix for a fresh generation and the output is one MP4 (source + extension). Reference images, if given, act as identity references (otherwise the source's recorded references are reused). Silent clips are extended with a silent track.
- **Upgrade to HD**: pass `"upscale_video_asset_id": "<generated video id>"` (a `≤540p` clip this studio generated) to re-run its recorded plan with the same seed as a two-stage render: 4 base steps at `540p`, a `MinimaxH3LatentUpscaler3D` latent upscale to the `1344×768` tier, and a short refine pass. Prompt and reference fields are ignored; unknown assets return `400`.
- **Subject Swap (`<Picture 1>` + `<Video 1>`)**: with exactly one photo and one clip, prompts that ask to swap/replace a face, head, actor or person (without asking for a new background) run the SAM 3.1 tracked swap: only the tracked head (face/head wording) or person is regenerated with `<Picture 1>`'s identity and blended back into the source frames, keeping its background, camera and sound. Output covers the clip's length (≤10.2 s) at the 540p tier.
- **Outpaint**: one reference image with "zoom out", "outpaint", "uncrop", "expand/extend the image" or "wider view" pads the picture (evenly by 1.4×, to the `aspect` preset or a ratio in the prompt, or one axis for "wider"/"taller"/"full body") and fills the new areas while `<Picture 1>` stays untouched.
- **Highlighted edits** (`highlight_guide_id`) restore the original pixels outside the brushed area after generation.
- **Actor / Motion Transfer (`<Picture 1>` + `<Video 1>`)**: Upload `.mp4` / `.webm` / `.mov` (`1..3` clips) and pass `"reference_image_ids": ["<person_photo_id>"]` + `"reference_video_ids": ["<reference_clip_id>"]` to synthesize the person from `<Picture 1>` performing `<Video 1>`'s motion and scene via `MiniMaxH3ReferenceToVideo`.

---

## Endpoint Reference

| Method | Path | Description |
| :--- | :--- | :--- |
| `GET` | `/llms.txt` | Plain-text Markdown manual for coding agents |
| `GET` | `/api/v1` | API index, capabilities, modes, aspects, and GPU status |
| `GET` | `/api/v1/openapi.json` | OpenAPI 3.1.0 schema |
| `GET` | `/api/v1/status` | Live GPU & unified VRAM status + queue list |
| `POST` | `/api/v1/gpu/free` | Unload active ComfyUI containers and free unified VRAM |
| `POST` | `/api/upload` | Multipart upload (`files=@...`) for images, audio, and video |
| `POST` | `/api/v1/assets` | JSON base64/data-URI upload (`{ filename, content_type?, data_base64 }`) |
| `GET` | `/api/v1/assets` | List generated gallery assets (`?filter=all\|starred\|images\|videos&q=...&limit=50`) |
| `GET` | `/api/v1/assets/{asset_id}` | Get metadata & `/media/...` URL for an asset |
| `POST` | `/api/v1/assets/{asset_id}/star` | Toggle favorite star on an asset |
| `POST` | `/api/v1/prompts/polish` | Expand a short prompt (`{ prompt, mode?, ref_count? }`) |
| `POST` | `/api/v1/generations` | Create an image or video generation (`wait: false` async or `wait: true` sync) |
| `GET` | `/api/v1/jobs/{job_id}` | Poll job progress (`percent`, `step`, `detail`) and `output` asset |
| `POST` | `/api/v1/jobs/{job_id}/cancel` | Cancel a queued or running job |
| `GET` | `/api/v1/threads` | List conversation threads |
| `POST` | `/api/v1/threads` | Create a conversation thread (`{ title }`) |
| `GET` | `/api/v1/threads/{thread_id}` | Get thread details and full turn history |
