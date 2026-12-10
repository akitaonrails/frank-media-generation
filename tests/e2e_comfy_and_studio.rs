use std::{
    collections::HashMap,
    io::Cursor,
    sync::{Arc, Mutex},
    time::Duration,
};

use frank_media_generation::{
    build_app,
    config::{AppConfig, BackendMode},
    director::{AspectPreset, RequestedMode, VideoPairMode},
    orchestrator::{FollowupAction, JobPhase, SubmitGenerationRequest},
};
use futures_util::SinkExt;
use image::{ImageFormat, Rgba, RgbaImage};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;

struct MockComfyState {
    uploaded_files: Vec<String>,
    submitted_prompts: HashMap<String, Value>,
    free_calls: usize,
    output_png: Vec<u8>,
}

fn tiny_png() -> Vec<u8> {
    let mut img = RgbaImage::new(64, 64);
    for p in img.pixels_mut() {
        *p = Rgba([240, 170, 60, 255]);
    }
    let mut out = Vec::new();
    img.write_to(&mut Cursor::new(&mut out), ImageFormat::Png)
        .unwrap();
    out
}

/// Minimal real HTTP + WebSocket server speaking the ComfyUI headless protocol
/// (`/system_stats`, `/upload/image`, `/prompt`, `/ws`, `/history/{id}`, `/view`, `/free`).
async fn spawn_fake_comfy_server() -> (String, Arc<Mutex<MockComfyState>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let state = Arc::new(Mutex::new(MockComfyState {
        uploaded_files: Vec::new(),
        submitted_prompts: HashMap::new(),
        free_calls: 0,
        output_png: tiny_png(),
    }));
    let st_clone = Arc::clone(&state);

    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let st = Arc::clone(&st_clone);
            tokio::spawn(async move {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let mut buf = vec![0u8; 65536];
                let Ok(n) = sock.read(&mut buf).await else {
                    return;
                };
                if n == 0 {
                    return;
                }
                let req_text = String::from_utf8_lossy(&buf[..n]);
                let first_line = req_text.lines().next().unwrap_or("");
                let mut parts = first_line.split_whitespace();
                let method = parts.next().unwrap_or("");
                let path = parts.next().unwrap_or("");

                // Check for WebSocket upgrade
                if path.starts_with("/ws")
                    && req_text.to_ascii_lowercase().contains("upgrade: websocket")
                {
                    // Replay bytes using a cursor+chain? Easier: compute Sec-WebSocket-Accept directly!
                    let key_line = req_text
                        .lines()
                        .find(|l| l.to_ascii_lowercase().starts_with("sec-websocket-key:"))
                        .unwrap_or("");
                    let key = key_line.split(':').nth(1).unwrap_or("").trim();
                    let accept = tokio_tungstenite::tungstenite::handshake::derive_accept_key(
                        key.as_bytes(),
                    );
                    let resp = format!(
                        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                    let mut ws = tokio_tungstenite::WebSocketStream::from_raw_socket(
                        sock,
                        tokio_tungstenite::tungstenite::protocol::Role::Server,
                        None,
                    )
                    .await;
                    // Send a step progress frame + binary PNG preview frame, then completion
                    tokio::time::sleep(Duration::from_millis(40)).await;
                    let _ = ws
                        .send(Message::Text(
                            json!({"type": "progress", "data": {"value": 5, "max": 10}})
                                .to_string()
                                .into(),
                        ))
                        .await;
                    let mut preview_bin = Vec::new();
                    preview_bin.extend_from_slice(&1u32.to_be_bytes()); // PREVIEW_IMAGE
                    preview_bin.extend_from_slice(&2u32.to_be_bytes()); // PNG
                    preview_bin.extend_from_slice(&tiny_png());
                    let _ = ws.send(Message::Binary(preview_bin.into())).await;
                    tokio::time::sleep(Duration::from_millis(60)).await;
                    let _ = ws
                        .send(Message::Text(
                            json!({"type": "execution_success", "data": {}})
                                .to_string()
                                .into(),
                        ))
                        .await;
                    return;
                }

                // Read any remaining Content-Length bytes if large JSON/multipart
                let content_len: usize = req_text
                    .lines()
                    .find(|l| l.to_ascii_lowercase().starts_with("content-length:"))
                    .and_then(|l| l.split(':').nth(1))
                    .and_then(|v| v.trim().parse().ok())
                    .unwrap_or(0);
                let header_end = buf[..n]
                    .windows(4)
                    .position(|w| w == b"\r\n\r\n")
                    .map(|p| p + 4)
                    .unwrap_or(n);
                let mut body_bytes = buf[header_end..n].to_vec();
                while body_bytes.len() < content_len {
                    let mut more = vec![0u8; 16384];
                    match sock.read(&mut more).await {
                        Ok(0) | Err(_) => break,
                        Ok(k) => body_bytes.extend_from_slice(&more[..k]),
                    }
                }

                let (status, content_type, resp_body) = match (method, path) {
                    ("GET", "/system_stats") => (
                        "200 OK",
                        "application/json",
                        b"{\"system\":{\"os\":\"linux\"}}".to_vec(),
                    ),
                    ("POST", "/free") => {
                        st.lock().unwrap().free_calls += 1;
                        ("200 OK", "application/json", b"{}".to_vec())
                    }
                    ("POST", "/upload/image") => {
                        let lossy = String::from_utf8_lossy(&body_bytes);
                        let ext = if lossy.contains(".mp3") {
                            "mp3"
                        } else if lossy.contains(".mp4") {
                            "mp4"
                        } else {
                            "png"
                        };
                        let idx = {
                            let mut guard = st.lock().unwrap();
                            let idx = guard.uploaded_files.len() + 1;
                            let name = format!("comfy_uploaded_{idx}.{ext}");
                            guard.uploaded_files.push(name.clone());
                            name
                        };
                        let j = json!({"name": idx, "subfolder": "", "type": "input"}).to_string();
                        ("200 OK", "application/json", j.into_bytes())
                    }
                    ("POST", "/prompt") => {
                        let parsed: Value = serde_json::from_slice(&body_bytes).unwrap();
                        let pid = format!("pid-{}", uuid::Uuid::new_v4());
                        st.lock()
                            .unwrap()
                            .submitted_prompts
                            .insert(pid.clone(), parsed["prompt"].clone());
                        let j =
                            json!({"prompt_id": pid, "number": 1, "node_errors": {}}).to_string();
                        ("200 OK", "application/json", j.into_bytes())
                    }
                    ("GET", p) if p.starts_with("/history/") => {
                        let pid = p.trim_start_matches("/history/");
                        let is_vid = {
                            let guard = st.lock().unwrap();
                            guard
                                .submitted_prompts
                                .get(pid)
                                .map(|g| g["90"]["class_type"] == "VHS_VideoCombine")
                                .unwrap_or(false)
                        };
                        let entry = if is_vid {
                            json!({
                                pid: {
                                    "status": {"status_str": "success", "completed": true},
                                    "outputs": {
                                        "90": {
                                            "gifs": [{"filename": "clip_0001.mp4", "subfolder": "", "type": "output"}]
                                        }
                                    }
                                }
                            })
                        } else {
                            json!({
                                pid: {
                                    "status": {"status_str": "success", "completed": true},
                                    "outputs": {
                                        "90": {
                                            "images": [{"filename": "shot_0001.png", "subfolder": "", "type": "output"}]
                                        }
                                    }
                                }
                            })
                        };
                        ("200 OK", "application/json", entry.to_string().into_bytes())
                    }
                    ("GET", p) if p.starts_with("/view") => {
                        if p.contains(".mp4") {
                            (
                                "200 OK",
                                "video/mp4",
                                b"\x00\x00\x00\x18ftypmp42\x00\x00\x00\x00mp42isom".to_vec(),
                            )
                        } else {
                            let png = st.lock().unwrap().output_png.clone();
                            ("200 OK", "image/png", png)
                        }
                    }
                    _ => ("404 Not Found", "text/plain", b"not found".to_vec()),
                };

                let header = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    resp_body.len()
                );
                let _ = sock.write_all(header.as_bytes()).await;
                let _ = sock.write_all(&resp_body).await;
            });
        }
    });

    (format!("http://{addr}"), state)
}

#[tokio::test]
async fn end_to_end_headless_comfy_pipeline_and_topcoat_routes() {
    let (fake_comfy_url, comfy_state) = spawn_fake_comfy_server().await;
    let tmp_root = std::env::temp_dir().join(format!("frank-e2e-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&tmp_root).unwrap();

    let mut cfg = AppConfig::from_env();
    cfg.backend_mode = BackendMode::ComfyUi;
    cfg.manage_containers = false; // talk directly to our fake ComfyUI HTTP/WS server
    cfg.comfy_moss_url = fake_comfy_url.clone();
    cfg.comfy_minimax_image_url = fake_comfy_url.clone();
    cfg.comfy_minimax_video_url = fake_comfy_url.clone();
    cfg.db_path = tmp_root.join("test.sqlite3");
    cfg.media_dir = tmp_root.join("media");
    cfg.llama_swap_url = None;
    cfg.director_llm_model = None;

    let (router, orch) = build_app(cfg).unwrap();

    // Start real HTTP listener serving the Topcoat Router
    let app_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let app_addr = app_listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = topcoat::serve(app_listener, router).await;
    });

    let client = reqwest::Client::new();
    let base = format!("http://{app_addr}");

    // 1. Verify Topcoat studio home page renders SSR HTML + bundled CSS/JS
    let home_html = client
        .get(&base)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(home_html.contains("Frank Media"));
    assert!(home_html.contains("What would you like to create or edit?"));

    // 2. Upload 2 reference images via Topcoat Multipart `/api/upload`
    let png_bytes = tiny_png();
    let form = reqwest::multipart::Form::new()
        .part(
            "files",
            reqwest::multipart::Part::bytes(png_bytes.clone())
                .file_name("face.png")
                .mime_str("image/png")
                .unwrap(),
        )
        .part(
            "files",
            reqwest::multipart::Part::bytes({
                let mut img = RgbaImage::new(48, 48);
                for p in img.pixels_mut() {
                    *p = Rgba([30, 120, 220, 255]);
                }
                let mut b = Vec::new();
                img.write_to(&mut Cursor::new(&mut b), ImageFormat::Png)
                    .unwrap();
                b
            })
            .file_name("jacket.png")
            .mime_str("image/png")
            .unwrap(),
        );
    let upload_json: Value = client
        .post(format!("{base}/api/upload"))
        .multipart(form)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let uploaded_assets = upload_json["assets"].as_array().unwrap();
    assert_eq!(uploaded_assets.len(), 2);
    let ref1_id = uploaded_assets[0]["id"].as_str().unwrap().to_string();
    let ref2_id = uploaded_assets[1]["id"].as_str().unwrap().to_string();

    // Verify `/api/polish-prompt` expands prompt cleanly while normalizing @1/@2 references
    let polish_json: Value = client
        .post(format!("{base}/api/polish-prompt"))
        .json(&json!({
            "prompt": "put @1 in jacket from @2",
            "mode": "best_image",
            "ref_count": 2
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(polish_json["ok"], true);
    let polished_text = polish_json["polished"].as_str().unwrap();
    assert!(polished_text.contains("<Picture 1>"));
    assert!(polished_text.contains("<Picture 2>"));

    // 3. Enqueue a 2-reference MiniMax H3 Image Edit generation
    let thread = orch.db.ensure_default_thread().unwrap();
    let (job_id, _) = orch
        .enqueue_generation(SubmitGenerationRequest {
            thread_id: thread.id.clone(),
            prompt: "Put @1 in the jacket from @2 inside a library".into(),
            mode: RequestedMode::Auto,
            aspect: AspectPreset::Auto,
            duration_secs: None,
            reference_asset_ids: vec![ref1_id.clone(), ref2_id],
            reference_video_asset_ids: vec![],
            highlight_guide_asset_id: None,
            audio_guide_asset_id: None,
            explicit_seed: Some(12345),
            video_pair_mode: VideoPairMode::Auto,
            followup: FollowupAction::None,
        })
        .await
        .unwrap();

    // Wait for completion via watch channel (verifying binary WS live preview frame arrived mid-flight)
    let mut rx = orch.subscribe_job(&job_id).unwrap();
    let mut saw_preview = false;
    loop {
        let snap = rx.borrow_and_update().clone();
        if snap
            .preview_data_url
            .as_deref()
            .is_some_and(|u| u.starts_with("data:image/png;base64,"))
        {
            saw_preview = true;
        }
        if snap.phase.is_terminal() {
            break;
        }
        rx.changed().await.unwrap();
    }
    assert!(
        saw_preview,
        "expected binary WS preview frame during generation"
    );
    assert_eq!(rx.borrow().phase, JobPhase::Completed);
    assert!(
        rx.borrow().preview_data_url.is_none(),
        "preview bytes must be cleared after completion"
    );

    // 4. Enqueue a conversational follow-up "Animate this" (auto-inherits generated image into FL2VA video!)
    let (vid_job_id, _) = orch
        .enqueue_generation(SubmitGenerationRequest {
            thread_id: thread.id.clone(),
            prompt: "Animate this with slow camera push and ambient room audio".into(),
            mode: RequestedMode::Auto,
            aspect: AspectPreset::Auto,
            duration_secs: Some(5.0),
            reference_asset_ids: vec![],
            reference_video_asset_ids: vec![],
            highlight_guide_asset_id: None,
            audio_guide_asset_id: None,
            explicit_seed: Some(54321),
            video_pair_mode: VideoPairMode::Auto,
            followup: FollowupAction::None,
        })
        .await
        .unwrap();

    let mut vrx = orch.subscribe_job(&vid_job_id).unwrap();
    while !vrx.borrow_and_update().phase.is_terminal() {
        vrx.changed().await.unwrap();
    }
    assert_eq!(vrx.borrow().phase, JobPhase::Completed);
    let vid_asset = vrx.borrow().output_asset.clone().unwrap();
    assert!(vid_asset.is_video());

    // Verify `/media/outputs/...` serves the saved video file over HTTP!
    let served_vid = client
        .get(format!("{base}{}", vid_asset.public_url()))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert!(!served_vid.is_empty());

    // 5. Star the generated video and verify `/?view=gallery&filter=starred` lists it!
    let star_json: Value = client
        .post(format!("{base}/api/assets/star"))
        .json(&json!({ "asset_id": vid_asset.id }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(star_json["starred"], true);

    let gallery_html = client
        .get(format!("{base}/?view=gallery&filter=starred"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(gallery_html.contains("Media Gallery"));
    assert!(gallery_html.contains("Animate this with slow camera push"));

    // 6. Upload an MP3 song clip via `/api/upload` and animate `ref1_id` singing along (lip-sync audio guide)!
    let audio_form = reqwest::multipart::Form::new().part(
        "files",
        reqwest::multipart::Part::bytes(
            b"ID3\x04\x00\x00\x00\x00\x00\x00\xff\xfb\x90\x64".to_vec(),
        )
        .file_name("vocal_hook.mp3")
        .mime_str("audio/mpeg")
        .unwrap(),
    );
    let audio_upload_json: Value = client
        .post(format!("{base}/api/upload"))
        .multipart(audio_form)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let audio_dto = &audio_upload_json["assets"].as_array().unwrap()[0];
    assert_eq!(audio_dto["kind"], "upload_audio");
    let song_id = audio_dto["id"].as_str().unwrap().to_string();

    let (sing_job_id, _) = orch
        .enqueue_generation(SubmitGenerationRequest {
            thread_id: thread.id.clone(),
            prompt: "The person sings expressively along to the song.".into(),
            mode: RequestedMode::Auto,
            aspect: AspectPreset::Portrait9x16,
            duration_secs: Some(5.0),
            reference_asset_ids: vec![ref1_id.clone()],
            reference_video_asset_ids: vec![],
            highlight_guide_asset_id: None,
            audio_guide_asset_id: Some(song_id),
            explicit_seed: Some(98765),
            video_pair_mode: VideoPairMode::Auto,
            followup: FollowupAction::None,
        })
        .await
        .unwrap();

    let mut srx = orch.subscribe_job(&sing_job_id).unwrap();
    while !srx.borrow_and_update().phase.is_terminal() {
        srx.changed().await.unwrap();
    }
    assert_eq!(srx.borrow().phase, JobPhase::Completed);

    // 7. Test LLM / Agent `/llms.txt`, `/api/v1/openapi.json`, `/api/v1/status`,
    //    synchronous `POST /api/v1/generations` (`wait: true` + inline base64), and
    //    reference-video actor transfer (`<Picture 1>` + `<Video 1>`) via `/api/v1/generations`!
    let llms_guide = client
        .get(format!("{base}/llms.txt"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(llms_guide.contains("/api/v1/generations"));
    assert!(llms_guide.contains("<Picture 1>"));
    assert!(llms_guide.contains("<Video 1>"));

    let openapi_json: Value = client
        .get(format!("{base}/api/v1/openapi.json"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(openapi_json["openapi"], "3.1.0");
    assert!(openapi_json["paths"].get("/api/v1/generations").is_some());

    let status_json: Value = client
        .get(format!("{base}/api/v1/status"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status_json["ok"], true);
    assert_eq!(
        status_json["capabilities"]["supports_reference_video_actor_transfer"],
        true
    );

    // Encode tiny PNG as base64 for single-call synchronous `POST /api/v1/generations`
    let png_data_uri = {
        const TABLE: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut b64 = String::new();
        for chunk in png_bytes.chunks(3) {
            let b0 = chunk[0] as u32;
            let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
            let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
            let t = (b0 << 16) | (b1 << 8) | b2;
            b64.push(TABLE[((t >> 18) & 0x3F) as usize] as char);
            b64.push(TABLE[((t >> 12) & 0x3F) as usize] as char);
            b64.push(if chunk.len() > 1 {
                TABLE[((t >> 6) & 0x3F) as usize] as char
            } else {
                '='
            });
            b64.push(if chunk.len() > 2 {
                TABLE[(t & 0x3F) as usize] as char
            } else {
                '='
            });
        }
        format!("data:image/png;base64,{b64}")
    };

    let sync_api_gen: Value = client
        .post(format!("{base}/api/v1/generations"))
        .json(&json!({
            "prompt": "Studio portrait of <Picture 1> in dramatic rim lighting",
            "mode": "best_image",
            "reference_images": [
                { "filename": "inline_face.png", "data_base64": png_data_uri }
            ],
            "wait": true,
            "wait_timeout_secs": 30
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(sync_api_gen["ok"], true);
    assert_eq!(sync_api_gen["status"], "completed");
    assert!(
        sync_api_gen["output"]["url"]
            .as_str()
            .is_some_and(|u| u.starts_with("/media/outputs/"))
    );

    // Upload a synthetic MP4 with an `mp4a` audio atom and submit `<Picture 1>` + `<Video 1>` actor swap via `/api/v1/generations`!
    let mp4_with_audio = b"\x00\x00\x00\x18ftypmp42\x00\x00\x00\x00mp42isommp4a".to_vec();
    let vid_up_form = reqwest::multipart::Form::new().part(
        "files",
        reqwest::multipart::Part::bytes(mp4_with_audio)
            .file_name("actor_scene.mp4")
            .mime_str("video/mp4")
            .unwrap(),
    );
    let vid_up_json: Value = client
        .post(format!("{base}/api/upload"))
        .multipart(vid_up_form)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let vid_dto = &vid_up_json["assets"].as_array().unwrap()[0];
    assert_eq!(vid_dto["kind"], "upload_video");
    let ref_vid_id = vid_dto["id"].as_str().unwrap().to_string();

    let swap_api_gen: Value = client
        .post(format!("{base}/api/v1/generations"))
        .json(&json!({
            "prompt": "Change the actor's face in the clip to my photo",
            "reference_image_ids": [ref1_id],
            "reference_video_ids": [ref_vid_id],
            "wait": true,
            "wait_timeout_secs": 30
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(swap_api_gen["status"], "completed");
    let swap_job_id = swap_api_gen["job_id"].as_str().unwrap();

    // Verify `GET /api/v1/jobs/{job_id}` returns the completed job and asset metadata
    let polled_job: Value = client
        .get(format!("{base}/api/v1/jobs/{swap_job_id}"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(polled_job["status"], "completed");
    assert_eq!(polled_job["percent"], 100);

    // Verify ComfyUI received all 5 prompts including `VHS_LoadVideo` (format: "H3") -> `MiniMaxH3ReferenceToVideo`!
    {
        let st = comfy_state.lock().unwrap();
        assert_eq!(st.submitted_prompts.len(), 5);
        assert!(
            st.free_calls >= 1,
            "expected POST /free when switching stacks"
        );
        let has_2ref_edit = st.submitted_prompts.values().any(|g| {
            g["10"]["class_type"] == "MiniMaxH3ImageConditioning"
                && g["10"]["inputs"].get("images.image_0").is_some()
                && g["10"]["inputs"].get("images.image_1").is_some()
        });
        let has_fl2va = st.submitted_prompts.values().any(|g| {
            g["10"]["class_type"] == "MiniMaxH3ImageToVideo"
                && g["10"]["inputs"].get("first_frame").is_some()
                && g.get("11").is_none()
                && g["90"]["class_type"] == "VHS_VideoCombine"
        });
        let has_lipsync_fl2va = st.submitted_prompts.values().any(|g| {
            g["10"]["class_type"] == "MiniMaxH3ImageToVideo"
                && g["11"]["class_type"] == "MiniMaxH3AddGuide"
                && g["120"]["class_type"] == "LoadAudio"
                && g["120"]["inputs"]["audio"]
                    .as_str()
                    .is_some_and(|n| n.ends_with(".mp3"))
                && g["21"]["inputs"]["conditioning"] == json!(["11", 0])
                && g["90"]["inputs"]["audio"] == json!(["120", 0])
                && g.get("26").is_none()
        });
        let has_actor_swap_ref2va = st.submitted_prompts.values().any(|g| {
            g["10"]["class_type"] == "MiniMaxH3ReferenceToVideo"
                && g["10"]["inputs"]["ref_images.ref_image_0"] == json!(["100", 0])
                && g["10"]["inputs"]["ref_videos.ref_video_0"] == json!(["130", 0])
                && g["10"]["inputs"]["ref_video_audios.ref_video_audio_0"] == json!(["130", 2])
                && g["130"]["class_type"] == "VHS_LoadVideo"
                && g["130"]["inputs"]["format"] == "H3"
                && g["130"]["inputs"]["video"]
                    .as_str()
                    .is_some_and(|n| n.ends_with(".mp4"))
        });
        assert!(has_2ref_edit, "missing 2-ref edit graph");
        assert!(has_fl2va, "missing fl2va video graph");
        assert!(
            has_lipsync_fl2va,
            "missing lip-sync MiniMaxH3AddGuide graph"
        );
        assert!(
            has_actor_swap_ref2va,
            "missing actor-swap VHS_LoadVideo + MiniMaxH3ReferenceToVideo graph"
        );
    }

    let _ = std::fs::remove_dir_all(&tmp_root);
}
