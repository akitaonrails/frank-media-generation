# Frank Media Studio

**A conversational, "Nano-Banana-style" AI image & video studio written in Rust ([Topcoat](https://github.com/tokio-rs/topcoat) + Tailwind CSS), built for unified-memory AMD ROCm servers ("Strix Halo" `gfx1151`) and headless ComfyUI stacks.**

![Frank Media Studio — Welcome Screen](docs/screenshots/01-studio-welcome.png)

If you love the quality of modern open-weight image and video models (**MiniMax H3 Image**, **MOSS Image Ultra**, **MiniMax H3 Video+Audio**) but hate wiring fragile 600-node ComfyUI spaghetti graphs, toggling bypass groups, or babysitting VRAM across multiple heavy containers — **Frank Media Studio** puts a clean, conversational studio in front of them while keeping ComfyUI completely invisible as an on-demand headless worker.

---

## Visual Tour

### 1. Live Step-by-Step Preview Thumbnails & One-Click `Cancel`
Every prompt runs in a warm-stack-aware Tokio queue and streams real-time phases (clean `curl` first-boot download telemetry, live UMA VRAM loading heartbeats, and step-by-step `taeh3` / `latent2rgb` preview thumbnails) over a single WebSocket per tab — with instant **Cancel** (`POST /interrupt`) if you want to adjust a composition early:

![Live Step-by-Step Preview and One-Click Cancel](docs/screenshots/05-live-preview-and-cancel.png)

### 2. Fast Draft → `Upgrade to HD` & Composer `Polish` (+ `Undo`)
Explore compositions rapidly in 8-step **Fast Draft** (`MOSS`), expand short ideas right inside the prompt bar with **Polish** (and instant **Undo** if you prefer your original phrasing), then promote winning drafts to 2K **MiniMax H3** in one click with **Upgrade to HD**:

![Fast Draft Upgrade to HD and Composer Prompt Polish](docs/screenshots/06-fast-draft-upgrade-and-polish.png)

### 3. Pinpoint `Mark area` Region Highlighter (Zero Manual Alpha Masks)
Need to change one specific sign, shirt, or object in a busy photo? Click **Mark area** on `<Picture 1>` in the reference tray and brush roughly over the target spot — Frank Media passes both the clean original and your highlighted location guide to `Qwen3-VL-32B` while keeping a single clean chip in your tray. After generation, everything outside your (feathered) brush strokes is restored from the original, so only the marked area changes:

![Mark Area Region Highlighter Modal](docs/screenshots/07-highlight-region-marker.png)

### 4. Multi-Turn Multi-Reference (`1–16` Images) Editing
Drag, drop, or `Ctrl+V` paste up to **16 reference images** directly into the composer. Refer to them naturally (`<Picture 1>`, `<Picture 2>`, or `@1`, `@2`), or simply write a conversational follow-up like *"now add aurora borealis across the sky"*:

![Multi-Reference Iteration and Composer Tray](docs/screenshots/03-reference-iteration.png)

### 5. Short Video + Synchronized Audio, `Extend +5s` & Start → End Keyframes
Click **Animate** on any image (or switch to **Video** mode) to generate 24 fps H.264 MP4 clips with synchronized ambient/foley audio, continue scenes seamlessly with **Extend +5s**, or drop 2 frames in `Video` mode for **Start Frame → End Frame** transitions:

![24fps Video+Audio Player and Details](docs/screenshots/04-video-and-pipeline-details.png)

### 6. Cross-Session Media Gallery & Favorites (`★`)
Star your favorite images and video clips and browse, filter (`All / Favorites / Images / Videos`), or search by prompt across every studio session — jumping back into any conversation with one click:

![Cross-Session Media Gallery and Favorites](docs/screenshots/08-media-gallery-and-favorites.png)

---

## Key Features

- **Zero Node Wiring & Calm Non-Specialist UI**: One prompt box, drag/paste/upload tray for `1–16` reference images, 1-click **Polish** (+ **Undo**) prompt expander, and 4 simple mode pills (`Auto`, `Image`, `Fast Draft`, `Video`).
- **Live Step-by-Step Previews & Smart Queue**:
  - Streams live latent preview thumbnails (`--preview-method auto` / `taeh3`) directly inside the progress card as each step denoises, with 1-click **Cancel** (calling ComfyUI `POST /interrupt` on active runs or removing queued items).
  - **Warm-stack queue affinity** runs queued jobs targeting the already-loaded 50 GB GPU stack first so unified VRAM isn't thrashed over NFS, and uses an **activity-aware timeout** that resets whenever steps progress or AMD GPU utilization is active.
- **Pinpoint `Mark area` Highlighter & Video Storytelling**:
  - Paint a quick highlight over any object on `<Picture 1>` via **Mark area** — passes both the clean original and highlighted region guide to `Qwen3-VL-32B` without manual alpha masks or duplicate chips.
  - **Extend +5s** on any video continues the real clip: its last 39 frames and sound become a protected prefix (`MiniMaxH3StartMaskedContext`), so motion, camera and audio carry on without a cut, and the result is one stitched MP4 (source + ~5.7s of new footage). Type what happens next, or leave the prompt empty to keep the motion going; attaching 2 frames in `Video` mode enables 1-click **Start Frame → End Frame** transitions (`⇄` Swap or `Characters` cast mode), dropping an `.mp3`/`.wav` song or voice clip anchors **native Audio Guide lip-sync** (`MiniMaxH3AddGuide`), and attaching a reference `.mp4`/`.webm` clip alongside a photo runs **generative Actor / Motion Transfer** (`<Picture 1>` + `<Video 1>`).
- **LLM & Agent REST API (`/api/v1` + `/llms.txt` + OpenAPI 3.1)**:
  - Self-discoverable plain-text agent manual (`GET /llms.txt`), OpenAPI 3.1 schema (`GET /api/v1/openapi.json`), inline base64 or multipart uploads, synchronous single-call `"wait": true` image generation, and async job polling (`GET /api/v1/jobs/{job_id}`). See **[docs/API.md](docs/API.md)**.
- **Cross-Session Media Gallery, Favorites (`★`) & Fast Draft → HD Upgrade**:
  - Switch between **Studio** and **Gallery** (`All / Favorites / Images / Videos` + prompt search), star favorite creations, and click **Upgrade to HD** on 8-step `Fast Draft` (`MOSS`) outputs to refine winners in 2K `MiniMax H3`.
  - **Upgrade to HD** on any balanced `540p` video re-runs the same clip (same prompt, references and seed) as a two-stage render: 4 base steps at `540p`, a learned 3D latent upscale (`MinimaxH3LatentUpscaler3D`) to the `1344×768` tier, then a short HD refine pass.
- **Built-In AI Director**:
  - Automatically routes prompts and references across **10 ROCm-validated headless pipelines**, with Strix-Halo-tuned `540p` balanced video defaults (~3.2× faster 3D attention; write `"720p"` or `"hd video"` to step up to `1344×768`).
  - Supports **conversational follow-ups** — editing or animating the previous image in a thread without re-uploading it.
  - Normalizes human shorthands (`@1`, `@img2`, `ref 2`, `image 3`) into the 1-based `<Picture K>` conditioning tokens expected by `Qwen3-VL-32B`, and auto-matches `<Picture 1>`'s aspect ratio on edits unless overridden.
  - **Outpaint** by just asking: "zoom out", "uncrop", "outpaint to 16:9" or "show her full body" on one picture pads the canvas and fills the new areas in the same medium (`AUSBOSS` crop/pad stitcher + `AitrepreneurOutpaintAnchor` so no grey bars, plus a native-resolution detail pass), with the original pixels untouched.
  - **Subject swap**: one photo + one clip with "swap her face with <Picture 1>" or "replace the dancer with @1" tracks the head or the whole person through the clip with **SAM 3.1**, regenerates only that region and blends it back, so background, camera and sound stay the source's own.
  - Re-aligns single-photo in-place edits onto the original with `PixelDriftFix` (SIFT homography) so untouched areas don't drift by a few pixels; skipped for reframing edits ("zoom out", "new angle"), multi-reference compositions and highlighted-region edits.
  - Runs every MiniMax H3 video with the **Spectrum** step forecaster (`SpectrumApplyMiniMaxH3`) for faster sampling.
  - Optional integration with **[llama-swap](https://github.com/mostlygeek/llama-swap)** (or any OpenAI-compatible local LLM) for prompt enrichment when the GPU is idle, automatically calling `/unload` afterwards so LLM weights never collide with 46–52 GB diffusion stacks.
- **`media-swap` GPU Lifecycle Orchestrator (Built for 64+ GB Unified Memory)**:
  - Guarantees **single-stack exclusivity**: unloads (`POST /free`) and stops any previous ComfyUI stack before starting a different one.
  - **Type-locked Docker socket safety**: Scoped at the Rust enum level (`StackKind`) to inspect, start, stop, or recreate **only** `comfyui-moss-image`, `comfyui-minimax-image`, and `comfyui-minimax` — incapable of touching any other container on your server.
  - **Prune-resilient**: Recreates pruned GPU containers automatically with `--preview-method auto` for live step-by-step WebSocket thumbnails while preserving `safetensors` `mmap` memory safety under `32 GiB` container cgroups.
  - **Idle TTL Auto-Unload**: Automatically stops the active GPU container after `IDLE_TTL_SECS` (default 30 minutes) of inactivity so unified VRAM returns to baseline.
- **Tiny, Fast Rust Binary**: Built on `tokio-rs/topcoat` (`0.12.1`) with compile-time Tailwind CSS, bundled `rusqlite` SQLite persistence, and zero Node.js or client WASM runtime (~18 MB release binary + ~108 KB hashed static assets, <30 MB RAM idle).

---

## Supported Generation Pipelines

Frank Media Studio pairs with the three isolated ROCm 7.2 / PyTorch 2.9 containers from **[akitaonrails/aitrepreneur-docker](https://github.com/akitaonrails/aitrepreneur-docker)**:

| Mode / Intent | Headless Container | Workflow | Capabilities |
| :--- | :--- | :--- | :--- |
| **Best Image (`0` refs)** | `comfyui-minimax-image` (`:8189`) | `minimax_image_t2i` | **MiniMax H3 Image** (33B DiT + Qwen3-VL-32B INT8), 10-step LCM, native 2K (`2048×1152`, `1536×1536`, `1152×2048`) |
| **Edit / Multi-Ref (`1–16` refs)** | `comfyui-minimax-image` (`:8189`) | `minimax_image_edit` | Dynamic V3 Autogrow `1..16` reference images (`<Picture 1>..<Picture 16>`), identity/outfit/scene blending & localized edits |
| **Fast Turbo (`0` refs)** | `comfyui-moss-image` (`:8188`) | `moss_t2i` | **MOSS Image Ultra** 5B + 8-step DMD2 Turbo LoRA (`comfy-kitchen` INT8 ROCm attention) |
| **Depth Control (`1` ref)** | `comfyui-moss-image` (`:8188`) | `moss_control` | DepthAnythingV2 + `MOSSImageControl` 8-step structure-preserving generation |
| **Video + Audio (`0` refs)** | `comfyui-minimax` (`:8190`) | `minimax_video_t2va` | **MiniMax H3 Video+Audio** (24 fps H.264 MP4 + synchronized audio, 8-step Turbo V4 LoRA, `17*k + 5` frame grid) |
| **Animate Frame (`1–2` frames)** | `comfyui-minimax` (`:8190`) | `minimax_video_fl2va` | First-frame (+ optional ending-frame transition & optional `.mp3`/`.wav` `MiniMaxH3AddGuide` song/voice lip-sync) Image-to-Video+Audio |
| **Outpaint (`1` ref + "zoom out" / "outpaint")** | `comfyui-minimax-image` (`:8189`) | `minimax_image_outpaint` | Padded canvas (`AUSBOSS_NODES_ImageCropRotatePad`), anchored source (`AitrepreneurOutpaintAnchor`), native-resolution `AitrepreneurOutpaintDetailPass`, seamless `StitchInpaint` |
| **Subject Swap (`1` img + `1` vid + "swap face/actor")** | `comfyui-minimax` (`:8190`) | `minimax_video_subject_swap` | SAM 3.1 video tracking → subject crop → masked FL2VA/Ref2VA regeneration → feathered uncrop into the source frames (source audio kept) |
| **Extend clip (`Extend +5s`)** | `comfyui-minimax` (`:8190`) | `minimax_video_extend` | Last 39 frames + audio as protected context (`MiniMaxH3StartMaskedContext`), stitched source + extension MP4 |
| **Multi-Ref Cast & Actor Swap (`1–9` imgs, `1–3` vids)** | `comfyui-minimax` (`:8190`) | `minimax_video_ref2va` | Multi-reference character/style Video+Audio & `<Picture 1>` + `<Video 1>` actor/motion transfer (`MiniMaxH3ReferenceToVideo` + `VHS_LoadVideo` H3) |

---

## LLM & Agent REST API (`/api/v1`)

AI coding agents (**Antigravity**, **OpenCode**, **Claude Code**, **Codex**, MCP tools) can learn and drive Frank Media Studio directly:

- **Agent Manual**: `curl -s http://localhost:3110/llms.txt` (or read **[docs/API.md](docs/API.md)**)
- **OpenAPI 3.1 Schema**: `curl -s http://localhost:3110/api/v1/openapi.json`
- **One-Call Image Generation (`"wait": true`)**:
  ```bash
  curl -sS -X POST http://localhost:3110/api/v1/generations \
    -H "Content-Type: application/json" \
    -d '{"prompt": "Editorial studio photo of a mechanical watch on dark basalt", "mode": "best_image", "wait": true}'
  ```

---

## How to Install

Choose one of the three installation paths below depending on whether you want to test the UI without a GPU, deploy the full Docker stack on an AMD ROCm server, or run the native binary against existing ComfyUI endpoints.

### Option 1: Quick Local Try (No GPU Required — Mock Mode)

Mock mode simulates realistic multi-step progress and generates procedural PNG artworks and playable H.264+AAC MP4 clips (using `ffmpeg` if installed) so you can explore or hack on the full UI on any laptop.

**Prerequisites:**
- Rust **`1.99` or newer** (`rustup update stable`)
- `ffmpeg` *(optional, for mock `.mp4` clip synthesis)*

```bash
# 1. Install the pinned Topcoat CLI (compiles Tailwind CSS and bundles hashed assets)
cargo install topcoat-cli --version 0.12.1 --locked

# 2. Clone the repository
git clone https://github.com/akitaonrails/frank-media-generation.git
cd frank-media-generation

# 3. Compile the binary and bundle static assets
topcoat asset bundle --release --bin frank-media-generation

# 4. Run in Mock Mode on http://127.0.0.1:3110
BACKEND_MODE=mock HOST=127.0.0.1 PORT=3110 ./target/release/frank-media-generation
```

Open **<http://127.0.0.1:3110>** in your browser.

---

### Option 2: Full Production Deployment with Docker Compose (AMD Strix Halo / ROCm)

This is the recommended setup for an AMD Ryzen AI Max+ 395 ("Strix Halo" / `gfx1151`, 64+ GB unified VRAM) home server running Linux (Ubuntu, Fedora, Arch, or immutable distros like openSUSE MicroOS).

#### Step 1 — Prepare the Companion Headless ROCm ComfyUI Images

Clone and build **[akitaonrails/aitrepreneur-docker](https://github.com/akitaonrails/aitrepreneur-docker)** on your GPU host so the three images (`comfyui-moss-image:local`, `comfyui-minimax-image:local`, `comfyui-minimax:local`) exist locally:

```bash
# Example placement on the GPU host:
git clone https://github.com/akitaonrails/aitrepreneur-docker.git /var/opt/docker/ai/comfyui
cd /var/opt/docker/ai/comfyui
cp .env.example .env

# Check your host's `video` and `render` group GIDs for /dev/kfd and /dev/dri:
getent group video render
# Edit .env to set HOST_BIND (e.g. your server's LAN IP), VIDEO_GID, RENDER_GID,
# and COMFYUI_MODELS_DIR / COMFYUI_STATE_DIR (a NAS or dedicated large disk is recommended: ~114 GB across all 3 stacks).

./comfy build
./comfy gpu-check
```

> **Leave the ComfyUI containers stopped** — Frank Media Studio will start and stop them on demand, and model `.safetensors` files download automatically on each stack's first prompt (with live `[DL]` progress shown directly inside Frank Media's chat bubble).

#### Step 2 — Configure `frank-media-generation`

```bash
git clone https://github.com/akitaonrails/frank-media-generation.git
cd frank-media-generation
cp .env.example .env
chmod 600 .env
```

Edit `.env` to match your host paths and LAN IP:

```dotenv
# Bind the Studio UI to your home LAN IP (or 127.0.0.1 for local-only)
HOST_BIND=192.168.1.50
PORT=3110
BACKEND_MODE=comfyui

# Keep small SQLite metadata local; point MEDIA_HOST_DIR to a NAS or data disk if desired
DB_HOST_DIR=./data/db
MEDIA_HOST_DIR=/srv/media/frank-media

# Point at the host IP & ports where the 3 ComfyUI stacks bind
COMFYUI_HOST_BIND=192.168.1.50
COMFY_MOSS_URL=http://192.168.1.50:8188
COMFY_MINIMAX_IMAGE_URL=http://192.168.1.50:8189
COMFY_MINIMAX_VIDEO_URL=http://192.168.1.50:8190

# Match the exact host directories configured in Step 1 (`aitrepreneur-docker`)
DOCKER_MANAGE_CONTAINERS=true
COMFYUI_STACK_HOST_DIR=/var/opt/docker/ai/comfyui
COMFYUI_MODELS_HOST_DIR=/srv/comfyui/models
COMFYUI_STATE_HOST_DIR=/srv/comfyui/state
COMFYUI_CACHE_HOST_DIR=/srv/comfyui/cache
VIDEO_GID=485
RENDER_GID=488

# Auto-stop active GPU container after 30 minutes idle
IDLE_TTL_SECS=1800
GENERATION_TIMEOUT_SECS=3600
```

> **SELinux Note (openSUSE MicroOS / Fedora):** `docker-compose.yml` already sets `security_opt: [label:disable]` and avoids `:Z` mount suffixes (which break SQLite WAL files and fail on NFS mounts). Do **not** append `:Z` to volume paths.

#### Step 3 — Build and Start

```bash
docker compose up -d --build

# Verify health & live UMA VRAM telemetry:
curl -s http://192.168.1.50:3110/api/health
```

Open **`http://<YOUR_SERVER_LAN_IP>:3110`** from any device on your LAN.

---

### Option 3: Native Binary Against Existing ComfyUI Servers

If you already run ComfyUI elsewhere (including on an NVIDIA machine or without Docker socket management), disable container lifecycle management and run the compiled Rust binary directly:

```bash
topcoat asset bundle --release --bin frank-media-generation

BACKEND_MODE=comfyui \
DOCKER_MANAGE_CONTAINERS=false \
COMFY_MOSS_URL=http://127.0.0.1:8188 \
COMFY_MINIMAX_IMAGE_URL=http://127.0.0.1:8189 \
COMFY_MINIMAX_VIDEO_URL=http://127.0.0.1:8190 \
HOST=0.0.0.0 PORT=3110 \
./target/release/frank-media-generation
```

---

## Usage Guide & Prompting Tips

1. **Just Write What You Want (`✨ Auto`)**
   - Photoreal or high-detail scenes automatically route to **MiniMax H3 Image** at `2048×1152` (or `1152×2048` / `1536×1536` when your prompt mentions portrait/vertical or square/avatar, or when you pick an aspect pill).
   - Pick **`⚡ Fast Turbo (MOSS)`** for rapid 8-step creative drafts, anime illustrations, and stylized layouts (~18.5 GB VRAM).
2. **Multi-Reference Editing (`1–16` Photos)**
   - Attach images via the **`+` image button**, **drag-and-drop** onto the window, **`Ctrl+V` clipboard paste**, or clicking **`Edit / Iterate`** / **`+ Add as Ref`** on previous generations.
   - Click any `<Picture K>` chip in the reference tray to insert its tag at your cursor, or use `@1`, `@2`, `image 1`, `image 2` — e.g.:
     > *"Place the person in `@1` wearing the leather jacket from `@2` inside the neon alley from `@3`, medium 35mm shot."*
3. **Hands-Free Conversational Iteration**
   - After generating an image, you don't even have to click a button to tweak it — typing *"Change the lighting to golden hour"* or *"Now animate this into a 7 second clip with ocean surf audio"* automatically links the latest image in the thread!
4. **Short Video Clips + Audio (`🎬 Video + Audio`)**
   - **0 refs**: Text-to-Video + synchronized audio (`t2va`).
   - **1 ref** (or clicking **Animate Clip**): Animates that exact frame (`fl2va`). Attach **2 refs** and mention *"end frame"* / *"transition to"* to constrain both the starting and ending keyframes!
   - **2–9 character/object refs**: Generates a brand-new multi-reference video (`ref2va`) preserving the subjects across `<Picture 1>..<Picture 9>`.

---

## Configuration Reference

| Variable | Default | Description |
| :--- | :--- | :--- |
| `HOST` / `HOST_BIND` | `127.0.0.1` | Listen address (`0.0.0.0` inside Docker; `HOST_BIND` controls host port binding in Compose) |
| `PORT` | `3110` | HTTP & WebSocket port |
| `BACKEND_MODE` | `comfyui` | `comfyui` (real headless ComfyUI) or `mock` (GPU-free procedural simulator) |
| `DB_PATH` | `./data/db/frank-media.sqlite3` | Local SQLite database path for sessions, messages, and asset metadata |
| `MEDIA_DIR` | `./data/media` | Directory storing `uploads/` and `outputs/` (served at `/media/*`) |
| `COMFY_MOSS_URL` | `http://127.0.0.1:8188` | Base URL for `comfyui-moss-image` |
| `COMFY_MINIMAX_IMAGE_URL` | `http://127.0.0.1:8189` | Base URL for `comfyui-minimax-image` |
| `COMFY_MINIMAX_VIDEO_URL` | `http://127.0.0.1:8190` | Base URL for `comfyui-minimax` |
| `DOCKER_MANAGE_CONTAINERS` | `true` | Automatically start/stop/recreate the 3 allowlisted ComfyUI containers via `DOCKER_SOCK` |
| `DOCKER_SOCK` | `/var/run/docker.sock` | Path to Docker Engine Unix socket |
| `COMFYUI_STACK_HOST_DIR` | `/var/opt/docker/ai/comfyui` | Host path to `aitrepreneur-docker` checkout (used only when recreating pruned containers) |
| `COMFYUI_MODELS_HOST_DIR` | `/srv/comfyui/models` | Host path to shared ComfyUI `models/` tree |
| `COMFYUI_STATE_HOST_DIR` | `/srv/comfyui/state` | Host path to ComfyUI per-app `{output,input,temp}` directories |
| `COMFYUI_CACHE_HOST_DIR` | `/srv/comfyui/cache` | Host path to shared HuggingFace / Torch / XDG caches |
| `VIDEO_GID` / `RENDER_GID` | `485` / `488` | Host GIDs for `/dev/kfd` & `/dev/dri` ROCm passthrough |
| `CONTAINER_MEM_LIMIT_GB` | `32` | Per-ComfyUI-container host RAM ceiling (protects unified-memory hosts from system OOM) |
| `IDLE_TTL_SECS` | `1800` | Seconds of inactivity before unloading models and stopping the active GPU container |
| `STARTUP_TIMEOUT_SECS` | `3600` | Max wait for container readiness (sized for first-boot multi-GB model downloads) |
| `GENERATION_TIMEOUT_SECS` | `3600` | Activity-aware inactivity timeout per generation (resets while sampler steps or GPU compute progress; 3× hard cap) |
| `LLAMA_SWAP_URL` | *(empty)* | Optional `llama-swap` base URL (calls `/unload` before booting heavy GPU stacks) |
| `DIRECTOR_LLM_MODEL` | *(empty)* | Optional model ID on `LLAMA_SWAP_URL` for LLM prompt expansion |

---

## Development & Testing

```bash
# Format Rust code and Topcoat `view!` templates
topcoat fmt --rustfmt

# Lint strictly
cargo clippy --all-targets -- -D warnings

# Bundle assets and run unit + E2E headless ComfyUI HTTP/WebSocket tests
topcoat asset bundle --bin frank-media-generation
cargo test
```

### Project Structure

```text
src/
├── main.rs          # Server bootstrap & tracing
├── lib.rs           # Topcoat router builder, static asset loader, /media/* serving
├── config.rs        # Environment configuration & StackKind definitions
├── db.rs            # Bundled SQLite store (threads, messages, reference bindings, assets)
├── workflows.rs     # 10 ROCm API workflow builders (32px snapping, 17*k+5 frames, dynamic 1..16 refs)
├── highlight_restore.rs # Restores original pixels outside a "Mark area" brush mask after highlighted edits
├── director.rs      # Zero-node AI Director (intent detection, conversational inheritance, <Picture K> normalization)
├── comfy.rs         # Async ComfyUI HTTP + WebSocket client (/upload/image, /prompt, /ws, /history, /view, /free)
├── docker_ctl.rs    # Enum-locked Unix-socket Docker controller + AMD sysfs UMA VRAM reader
├── orchestrator.rs  # Single-flight GPU queue, stack swapper, idle TTL watchdog, live watch channels
├── mock_backend.rs  # Procedural PNG & H.264/AAC MP4 simulator for GPU-free testing
├── icons.rs         # Inline SVG icon set
├── studio.js        # Progressive enhancement for drag/drop, clipboard paste, and 1-click reference actions
└── app.rs           # Topcoat SSR UI, live! streaming bubbles, and API routes (src/app/api.rs)
workflows/           # Embedded ROCm-verified ComfyUI API-format workflow templates & parameter manifest
tests/               # End-to-end integration suite with in-process mock ComfyUI HTTP/WS server
```

---

## Credits & License

- Built with **[Topcoat](https://github.com/tokio-rs/topcoat)** by the Tokio team.
- Companion ROCm container stack & headless workflow extraction in **[akitaonrails/aitrepreneur-docker](https://github.com/akitaonrails/aitrepreneur-docker)**, adapted from [Aitrepreneur](https://www.youtube.com/@Aitrepreneur)'s model curation and workflow research.
- Released under the **[MIT License](LICENSE)**.
