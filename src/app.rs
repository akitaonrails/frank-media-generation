pub mod api;
pub mod api_v1;

use std::sync::Arc;

use topcoat::{
    Error as TcError, Result,
    asset::{Asset, asset},
    context::{Cx, context},
    font::fontsource::fontsource_font,
    icon::icon,
    router::{page, query_params},
    runtime, tailwind,
    view::{EmitToken, View, class, component, emit, live, view},
};

use crate::{
    config::BackendMode,
    db::{ChatMessage, GalleryFilter, GalleryItem, MediaAsset, ThreadSummary},
    icons,
    orchestrator::{GpuStatusSnapshot, JobSnapshot, MediaOrchestrator},
};

pub(crate) trait AnyhowTopcoatExt<T> {
    fn tc(self) -> Result<T>;
}

impl<T> AnyhowTopcoatExt<T> for anyhow::Result<T> {
    fn tc(self) -> Result<T> {
        self.map_err(TcError::from_anyhow)
    }
}

const STUDIO_JS: Asset = asset!("./studio.js");

pub fn router_builder() -> topcoat::router::RouterBuilder {
    topcoat::router::module_router!()
}

#[query_params(error = bad_request)]
pub struct StudioQuery {
    pub thread: Option<String>,
    pub view: Option<String>,
    pub filter: Option<String>,
    pub q: Option<String>,
}

fn friendly_workflow_badge(wf: Option<&str>) -> &'static str {
    match wf {
        Some("moss_t2i" | "moss_control") => "Fast Draft",
        Some("minimax_image_edit") => "Image Edit",
        Some("minimax_image_t2i") => "HD Image",
        Some("minimax_video_t2va" | "minimax_video_fl2va" | "minimax_video_ref2va") => {
            "Video + Audio"
        }
        Some("minimax_image_outpaint") => "Outpaint",
        Some("minimax_video_extend") => "Extended Clip",
        Some("minimax_video_subject_swap") => "Subject Swap",
        _ => "Generated",
    }
}

#[page]
pub async fn home(cx: &Cx) -> Result<impl View> {
    let orch = context::<Arc<MediaOrchestrator>>(cx).clone();
    let q = query_params::<StudioQuery>(cx)?;

    let active_thread = match q.thread.as_deref() {
        Some(tid) if !tid.trim().is_empty() => match orch.db.get_thread(tid.trim()).tc()? {
            Some(found) => found,
            None => orch.db.ensure_default_thread().tc()?,
        },
        _ => orch.db.ensure_default_thread().tc()?,
    };

    let is_gallery = q.view.as_deref() == Some("gallery");
    let gallery_filter = GalleryFilter::parse(q.filter.as_deref().unwrap_or("all"));
    let search_q = q.q.clone().unwrap_or_default();

    let threads = orch.db.list_threads().tc()?;
    let messages = if is_gallery {
        Vec::new()
    } else {
        orch.db.list_messages(&active_thread.id).tc()?
    };
    let gallery_items = if is_gallery {
        orch.db.list_gallery_items(gallery_filter, &search_q).tc()?
    } else {
        Vec::new()
    };

    Ok(view! {
        <!DOCTYPE html>
        <html lang="en" class="dark h-full">
            <head>
                <meta charset="utf-8">
                <meta name="viewport" content="width=device-width, initial-scale=1">
                <title>
                    (active_thread.title.as_str())
                    " — Frank Media Studio"
                </title>
                topcoat::font::link(font: fontsource_font!(GEIST))
                <link rel="stylesheet" href=(tailwind::stylesheet!())>
                topcoat::runtime::script()
                <script defer=(true) src=(STUDIO_JS)></script>
            </head>
            <body
                id="studio-dropzone"
                class="h-full overflow-hidden bg-[#090a0f] text-zinc-100 selection:bg-amber-400/30 selection:text-amber-100"
            >
                // Fullscreen drag-and-drop overlay
                <div
                    id="drop-overlay"
                    class="hidden fixed inset-0 z-50 flex items-center justify-center bg-zinc-950/80 backdrop-blur-sm"
                >
                    <div
                        class="flex flex-col items-center gap-3 rounded-3xl border-2 border-dashed border-amber-400/70 bg-zinc-900/90 px-12 py-10 text-center shadow-2xl"
                    >
                        <div
                            class="flex h-14 w-14 items-center justify-center rounded-2xl bg-amber-400/15 text-amber-300 text-2xl"
                        >
                            icon(data: icons::IMAGE_PLUS, size: 28)
                        </div>
                        <div class="text-lg font-semibold text-amber-200">
                            "Drop Reference Images (up to 16)"
                        </div>
                        <div class="text-sm text-zinc-400">
                            "They will bind automatically as <Picture 1>, <Picture 2>, …"
                        </div>
                    </div>
                </div>

                // Simple Region Highlight Modal (opened via "Mark area" on reference chip)
                <div
                    id="highlight-modal"
                    class="hidden fixed inset-0 z-50 flex items-center justify-center bg-zinc-950/85 p-4 backdrop-blur-sm"
                >
                    <div
                        class="flex max-h-[90vh] w-full max-w-2xl flex-col rounded-3xl border border-white/12 bg-zinc-900 p-5 shadow-2xl space-y-3"
                    >
                        <div class="flex items-center justify-between">
                            <div>
                                <div class="text-sm font-semibold text-zinc-100">
                                    "Highlight Area to Change"
                                </div>
                                <div class="text-xs text-zinc-400">
                                    "Paint roughly over the spot or object you want edited."
                                </div>
                            </div>
                            <button
                                type="button"
                                data-action="close-highlight"
                                class="rounded-lg p-1.5 text-zinc-400 hover:bg-zinc-800 hover:text-zinc-100 transition"
                            >
                                icon(data: icons::X_CLOSE, size: 16)
                            </button>
                        </div>

                        <div
                            class="relative flex min-h-0 flex-1 items-center justify-center overflow-hidden rounded-2xl border border-white/10 bg-black/70 p-2"
                        >
                            <canvas
                                id="highlight-canvas"
                                class="max-h-[60vh] max-w-full cursor-crosshair touch-none rounded-lg"
                            ></canvas>
                        </div>

                        <div class="flex items-center justify-between gap-2 pt-1">
                            <button
                                type="button"
                                data-action="clear-highlight"
                                class="rounded-xl border border-white/10 bg-zinc-800 px-3 py-1.5 text-xs font-medium text-zinc-300 hover:bg-zinc-700 transition"
                            >
                                "Clear"
                            </button>
                            <div class="flex items-center gap-2">
                                <button
                                    type="button"
                                    data-action="close-highlight"
                                    class="rounded-xl px-3 py-1.5 text-xs font-medium text-zinc-400 hover:text-zinc-200 transition"
                                >
                                    "Cancel"
                                </button>
                                <button
                                    type="button"
                                    data-action="apply-highlight"
                                    class="rounded-xl bg-gradient-to-r from-amber-300 to-orange-400 px-4 py-1.5 text-xs font-semibold text-zinc-950 shadow-sm hover:brightness-105 transition"
                                >
                                    "Done"
                                </button>
                            </div>
                        </div>
                    </div>
                </div>

                <div class="flex h-full w-full">
                    sidebar(
                        threads: threads,
                        active_id: active_thread.id.clone(),
                        is_gallery: is_gallery
                    )

                    <main
                        class="relative flex h-full min-h-0 min-w-0 flex-1 flex-col overflow-hidden bg-gradient-to-b from-[#0d0f17] via-[#090a0f] to-[#090a0f]"
                    >
                        header_bar(
                            active_thread: active_thread.clone(),
                            is_gallery: is_gallery
                        )

                        if is_gallery {
                            gallery_panel(
                                items: gallery_items,
                                active_thread_id: active_thread.id,
                                filter: gallery_filter,
                                search_q: search_q
                            )
                        } else {
                            <div
                                id="chat-scroll"
                                class="min-h-0 flex-1 overflow-y-auto px-4 py-6 sm:px-8"
                            >
                                <div class="mx-auto flex max-w-4xl flex-col gap-6">
                                    if messages.is_empty() {
                                        empty_hero()
                                    } else {
                                        #[key(msg.id.clone())]
                                        for msg in messages {
                                            if msg.role == "user" {
                                                user_turn_bubble(msg: msg)
                                            } else {
                                                assistant_turn_bubble(msg: msg)
                                            }
                                        }
                                    }
                                    <div id="chat-bottom" class="h-2"></div>
                                </div>
                            </div>

                            composer_bar(thread_id: active_thread.id)
                        }
                    </main>
                </div>
            </body>
        </html>
    })
}

#[component]
async fn sidebar(
    cx: &Cx,
    threads: Vec<ThreadSummary>,
    active_id: String,
    is_gallery: bool,
) -> Result<impl View> {
    let studio_href = format!("/?thread={active_id}");
    let gallery_href = format!("/?view=gallery&thread={active_id}");

    Ok(view! {
        <aside
            class="hidden w-72 shrink-0 flex-col border-r border-white/[0.07] bg-[#07080c] md:flex"
        >
            <div
                class="flex items-center justify-between border-b border-white/[0.07] px-5 py-4"
            >
                <div class="flex items-center gap-2.5">
                    <div
                        class="flex h-9 w-9 items-center justify-center rounded-xl bg-gradient-to-br from-amber-300 to-orange-500 text-zinc-950 shadow-lg shadow-amber-500/20"
                    >
                        icon(data: icons::SPARKLES, size: 18)
                    </div>
                    <div>
                        <div class="text-sm font-semibold tracking-tight text-white">
                            "Frank Media"
                        </div>
                        <div class="text-[11px] text-zinc-400">"Creative Studio"</div>
                    </div>
                </div>
                <form method="post" action="/api/threads">
                    <input type="hidden" name="title" value="New Studio Session">
                    <button
                        type="submit"
                        title="New Session"
                        class="flex h-8 w-8 items-center justify-center rounded-lg border border-white/10 bg-zinc-900 text-zinc-300 hover:border-amber-400/40 hover:bg-zinc-800 hover:text-amber-200 transition"
                    >
                        icon(data: icons::PLUS, size: 16)
                    </button>
                </form>
            </div>

            <div class="px-3 pt-3">
                <div
                    class="grid grid-cols-2 gap-1 rounded-xl border border-white/[0.07] bg-zinc-900/70 p-1 text-xs"
                >
                    <a
                        href=(studio_href)
                        class=(class!(
                            "flex items-center justify-center gap-1.5 rounded-lg py-1.5 font-medium transition",
                            "bg-amber-400/15 text-amber-200" if !is_gallery else "text-zinc-400 hover:text-zinc-200",
                        ))
                    >
                        icon(data: icons::SPARKLES, size: 13)
                        "Studio"
                    </a>
                    <a
                        href=(gallery_href)
                        class=(class!(
                            "flex items-center justify-center gap-1.5 rounded-lg py-1.5 font-medium transition",
                            "bg-amber-400/15 text-amber-200" if is_gallery else "text-zinc-400 hover:text-zinc-200",
                        ))
                    >
                        icon(data: icons::GRID, size: 13)
                        "Gallery"
                    </a>
                </div>
            </div>

            <div class="flex-1 overflow-y-auto px-3 py-3">
                <div
                    class="mb-2 px-2 text-[11px] font-medium uppercase tracking-wider text-zinc-500"
                >
                    "Sessions"
                </div>
                <div class="flex flex-col gap-1">
                    #[key(t.id.clone())]
                    for t in threads {
                        let is_active = t.id == active_id;
                        let href = format!("/?thread={}", t.id);
                        <div
                            class=(class!(
                                "group flex items-center justify-between rounded-xl px-3 py-2.5 text-sm transition",
                                "bg-amber-400/12 text-amber-100 border border-amber-400/25" if is_active else "text-zinc-400 hover:bg-white/[0.04] hover:text-zinc-200 border border-transparent",
                            ))
                        >
                            <a href=(href) class="min-w-0 flex-1 truncate pr-2">
                                <div class="truncate font-medium">(t.title.as_str())</div>
                                <div class="text-[11px] text-zinc-500">
                                    (t.message_count / 2)
                                    " generations"
                                </div>
                            </a>
                            <form
                                method="post"
                                action="/api/threads/delete"
                                class="opacity-0 group-hover:opacity-100 transition"
                            >
                                <input
                                    type="hidden"
                                    name="thread_id"
                                    value=(t.id.as_str())
                                >
                                <button
                                    type="submit"
                                    title="Delete session"
                                    class="flex h-6 w-6 items-center justify-center rounded-md text-zinc-500 hover:bg-red-500/15 hover:text-red-300"
                                >
                                    icon(data: icons::TRASH, size: 13)
                                </button>
                            </form>
                        </div>
                    }
                </div>
            </div>

            <div class="border-t border-white/[0.07] p-4">
                <div
                    class="rounded-xl border border-white/[0.06] bg-zinc-900/60 p-3 text-xs text-zinc-400 space-y-1.5"
                >
                    <div class="font-medium text-zinc-200 flex items-center gap-1.5">
                        icon(data: icons::LAYERS, size: 14)
                        "Zero-Node AI Director"
                    </div>
                    <p class="leading-relaxed text-[11px] text-zinc-400">
                        "Prompt naturally, paste or drop 1–16 reference photos, or say "
                        <span class="text-amber-300/90">"\"change the lighting\""</span>
                        " / "
                        <span class="text-amber-300/90">"\"animate this\""</span>
                        " to iterate on your last shot."
                    </p>
                </div>
            </div>
        </aside>
    })
}

#[component]
async fn header_bar(cx: &Cx, active_thread: ThreadSummary, is_gallery: bool) -> Result<impl View> {
    let is_ws = runtime::connected(cx);
    let orch = context::<Arc<MediaOrchestrator>>(cx).clone();
    let tid = active_thread.id.clone();
    let title = if is_gallery {
        "Media Gallery".to_string()
    } else {
        active_thread.title.clone()
    };
    let toggle_href = if is_gallery {
        format!("/?thread={tid}")
    } else {
        format!("/?view=gallery&thread={tid}")
    };

    Ok(view! {
        <header
            class="flex flex-wrap items-center justify-between gap-3 border-b border-white/[0.07] bg-[#0b0d14]/85 px-5 py-3 backdrop-blur-md"
        >
            <div class="flex items-center gap-3 min-w-0">
                <h1 class="truncate text-sm font-semibold text-zinc-100 sm:text-base">
                    (title)
                </h1>
                <a
                    href=(toggle_href)
                    class="md:hidden rounded-lg border border-white/10 bg-zinc-900 px-2.5 py-1 text-xs text-zinc-300"
                >
                    if is_gallery {
                        "Studio"
                    } else {
                        "Gallery"
                    }
                </a>
            </div>

            <div class="flex items-center gap-2.5">
                (live! {
                    let initial = orch.current_gpu_status();
                    emit! { gpu_status_pill(snap: initial, thread_id: tid.clone()) }?;

                    if is_ws {
                        let mut rx = orch.subscribe_gpu();
                        while rx.changed().await.is_ok() {
                            let snap = rx.borrow_and_update().clone();
                            emit! { gpu_status_pill(snap: snap, thread_id: tid.clone()) }?;
                        }
                    }
                    Ok(EmitToken)
                })
            </div>
        </header>
    })
}

#[component]
async fn gpu_status_pill(cx: &Cx, snap: GpuStatusSnapshot, thread_id: String) -> Result<impl View> {
    let is_busy = snap.busy_job_id.is_some();
    let has_warm_stack = snap.active_stack.is_some();
    let queued_count = snap.queued_jobs.len();

    let vram_label = if snap.vram.available {
        format!("{:.0}/{:.0} GB", snap.vram.used_gb(), snap.vram.total_gb())
    } else if snap.backend_mode == BackendMode::Mock {
        "Mock".to_string()
    } else {
        "ROCm".to_string()
    };

    Ok(view! {
        <div class="flex items-center gap-2">
            if queued_count > 0 {
                <details class="relative">
                    <summary
                        class="cursor-pointer list-none rounded-full border border-amber-400/30 bg-amber-400/10 px-2.5 py-1 text-xs font-medium text-amber-200 hover:bg-amber-400/20 transition"
                    >
                        (queued_count)
                        " in queue"
                    </summary>
                    <div
                        class="absolute right-0 top-9 z-40 w-80 rounded-2xl border border-white/12 bg-zinc-900/95 p-3 shadow-2xl backdrop-blur-md space-y-2"
                    >
                        <div class="text-[11px] font-medium text-zinc-400">
                            "Up Next"
                        </div>
                        #[key(item.job_id.clone())]
                        for item in snap.queued_jobs {
                            <div
                                class="flex items-center justify-between gap-2 rounded-xl bg-zinc-950/70 px-2.5 py-2 text-xs"
                            >
                                <div class="min-w-0 flex-1">
                                    <div class="truncate text-zinc-200">
                                        (item.prompt_preview.as_str())
                                    </div>
                                    <div class="text-[10px] text-zinc-500">
                                        (item.kind_label.as_str())
                                    </div>
                                </div>
                                <button
                                    type="button"
                                    data-action="cancel-job"
                                    data-job-id=(item.job_id.as_str())
                                    title="Remove from queue"
                                    class="rounded-lg px-2 py-1 text-[11px] text-zinc-400 hover:bg-red-500/15 hover:text-red-300 transition"
                                >
                                    "Cancel"
                                </button>
                            </div>
                        }
                    </div>
                </details>
            }

            <div
                class="flex items-center gap-2 rounded-full border border-white/10 bg-zinc-900/90 px-3 py-1.5 text-xs shadow-sm"
            >
                <span
                    class=(class!(
                        "h-2 w-2 rounded-full",
                        "bg-emerald-400 animate-pulse" if is_busy else if has_warm_stack {
                            "bg-amber-400"
                        } else {
                            "bg-zinc-500"
                        },
                    ))
                ></span>
                <span class="text-zinc-300 font-medium">
                    (snap.status_text.as_str())
                </span>
                <span class="hidden sm:inline text-zinc-600">"•"</span>
                <span class="hidden sm:inline font-mono text-[11px] text-zinc-400">
                    (vram_label)
                </span>
                if has_warm_stack && !is_busy && queued_count == 0 {
                    <form method="post" action="/api/free-gpu" class="inline">
                        <input
                            type="hidden"
                            name="thread_id"
                            value=(thread_id.as_str())
                        >
                        <button
                            type="submit"
                            class="ml-1 rounded-full border border-amber-400/30 bg-amber-400/10 px-2 py-0.5 text-[11px] font-medium text-amber-200 hover:bg-amber-400/20 transition"
                        >
                            "Free GPU"
                        </button>
                    </form>
                }
            </div>
        </div>
    })
}

#[component]
async fn empty_hero(cx: &Cx) -> Result<impl View> {
    Ok(view! {
        <div class="my-8 flex flex-col items-center text-center">
            <div
                class="mb-4 flex h-14 w-14 items-center justify-center rounded-2xl border border-amber-400/30 bg-gradient-to-br from-amber-300/20 to-orange-500/10 text-amber-300 shadow-xl shadow-amber-500/10"
            >
                icon(data: icons::SPARKLES, size: 28)
            </div>
            <h2 class="text-2xl font-semibold tracking-tight text-white">
                "What would you like to create or edit?"
            </h2>
            <p class="mt-2 max-w-xl text-sm text-zinc-400 leading-relaxed">
                "Write a prompt, paste or drop up to 16 reference photos, or ask for a short video clip with sound. The AI Director picks the right ROCm model, aspect ratio, and conditioning automatically."
            </p>

            <div
                class="mt-8 grid w-full max-w-3xl grid-cols-1 gap-3 sm:grid-cols-2 text-left"
            >
                starter_card(
                    badge: "MiniMax H3 Image • 2K Photoreal",
                    title: "Cinematic Desert Observatory",
                    prompt: "An astronomical observatory dome open to the Milky Way on a high desert ridge at blue hour, warm interior control-room glow, crisp 35mm photography.",
                    mode: "best_image",
                    aspect: "16:9"
                )
                starter_card(
                    badge: "MOSS Image Ultra • 8-Step Turbo",
                    title: "Anime Cyberpunk Ramen Stall",
                    prompt: "Detailed anime illustration of a cozy rain-soaked Tokyo alley ramen stall at midnight, steam rising under glowing paper lanterns, rich color contrast.",
                    mode: "fast_image",
                    aspect: "16:9"
                )
                starter_card(
                    badge: "Multi-Reference Editing (1–16 Refs)",
                    title: "Blend Character, Outfit & Scene",
                    prompt: "Place the person from <Picture 1> wearing the jacket from <Picture 2> inside a sunlit minimalist architectural library, candid medium shot.",
                    mode: "best_image",
                    aspect: "auto"
                )
                starter_card(
                    badge: "MiniMax H3 Video+Audio • 24fps",
                    title: "5-Second Ocean Storm Clip + Audio",
                    prompt: "Dramatic slow-motion Atlantic waves crashing against black basalt cliffs at sunset, sea spray catching golden light with deep surf and wind audio.",
                    mode: "video",
                    aspect: "16:9"
                )
            </div>
        </div>
    })
}

#[component]
async fn starter_card(
    cx: &Cx,
    badge: &str,
    title: &str,
    prompt: &str,
    mode: &str,
    aspect: &str,
) -> Result<impl View> {
    Ok(view! {
        <button
            type="button"
            data-action="starter"
            data-prompt=(prompt)
            data-mode=(mode)
            data-aspect=(aspect)
            class="group flex flex-col justify-between rounded-2xl border border-white/[0.08] bg-zinc-900/55 p-4 text-left hover:border-amber-400/40 hover:bg-zinc-900 transition"
        >
            <div>
                <div class="text-[11px] font-medium text-amber-300/90">(badge)</div>
                <div
                    class="mt-1 text-sm font-semibold text-zinc-100 group-hover:text-amber-100"
                >
                    (title)
                </div>
                <p class="mt-1.5 line-clamp-2 text-xs text-zinc-400 leading-relaxed">
                    (prompt)
                </p>
            </div>
        </button>
    })
}

#[component]
async fn user_turn_bubble(cx: &Cx, msg: ChatMessage) -> Result<impl View> {
    let visual_refs: Vec<MediaAsset> = msg
        .reference_assets
        .iter()
        .filter(|a| !a.is_audio() && !a.is_video())
        .cloned()
        .collect();
    let video_refs: Vec<MediaAsset> = msg
        .reference_assets
        .iter()
        .filter(|a| a.is_video())
        .cloned()
        .collect();
    let audio_refs: Vec<MediaAsset> = msg
        .reference_assets
        .iter()
        .filter(|a| a.is_audio())
        .cloned()
        .collect();
    let has_any_refs = !visual_refs.is_empty() || !video_refs.is_empty() || !audio_refs.is_empty();

    Ok(view! {
        <div class="flex justify-end">
            <div
                class="max-w-2xl rounded-2xl rounded-tr-sm border border-white/10 bg-zinc-800/80 px-4 py-3 shadow-md"
            >
                if has_any_refs {
                    <div class="mb-2.5 flex flex-wrap items-center gap-2">
                        for (idx, asset) in visual_refs.iter().enumerate() {
                            <a
                                href=(asset.public_url())
                                target="_blank"
                                rel="noopener"
                                class="group relative block overflow-hidden rounded-xl border border-amber-400/30 bg-zinc-950"
                            >
                                <img
                                    src=(asset.public_url())
                                    alt=(asset.original_name.as_str())
                                    class="h-16 w-16 object-cover group-hover:scale-105 transition"
                                />
                                <span
                                    class="absolute bottom-0.5 left-0.5 rounded bg-zinc-950/85 px-1 py-0.2 text-[10px] font-semibold text-amber-300"
                                >
                                    "<Picture "
                                    (idx + 1)
                                    ">"
                                </span>
                            </a>
                        }
                        for (vidx, vid) in video_refs.iter().enumerate() {
                            <a
                                href=(vid.public_url())
                                target="_blank"
                                rel="noopener"
                                class="inline-flex items-center gap-2 rounded-xl border border-sky-400/30 bg-sky-950/40 px-3 py-2 text-xs text-sky-200 hover:border-sky-400/50 hover:bg-sky-950/60 transition"
                            >
                                icon(data: icons::FILM, size: 15)
                                <span class="font-semibold text-sky-300">
                                    "<Video "
                                    (vidx + 1)
                                    ">"
                                </span>
                                <span class="max-w-[140px] truncate text-zinc-300">
                                    (vid.original_name.as_str())
                                </span>
                            </a>
                        }
                        for aud in audio_refs {
                            <a
                                href=(aud.public_url())
                                target="_blank"
                                rel="noopener"
                                class="inline-flex items-center gap-2 rounded-xl border border-emerald-400/30 bg-emerald-950/40 px-3 py-2 text-xs text-emerald-200 hover:border-emerald-400/50 hover:bg-emerald-950/60 transition"
                            >
                                icon(data: icons::MUSIC, size: 15)
                                <span class="max-w-[160px] truncate font-medium">
                                    (aud.original_name.as_str())
                                </span>
                            </a>
                        }
                    </div>
                }
                if !msg.prompt.trim().is_empty() {
                    <p
                        class="whitespace-pre-wrap text-sm text-zinc-100 leading-relaxed"
                    >
                        (msg.prompt.as_str())
                    </p>
                } else {
                    <p class="italic text-xs text-zinc-400">
                        "(Animate reference frame)"
                    </p>
                }
                if msg.mode_requested != "auto" || msg.aspect_requested != "auto" {
                    <div
                        class="mt-2 flex flex-wrap items-center gap-1.5 text-[11px] text-zinc-400"
                    >
                        if msg.mode_requested != "auto" {
                            <span class="rounded-md bg-zinc-900/80 px-1.5 py-0.5">
                                (match msg.mode_requested.as_str() {
                                    "fast_image" => "Fast Draft",
                                    "best_image" => "Image",
                                    "video" => "Video",
                                    "depth_control" => "Depth Guide",
                                    other => other,
                                })
                            </span>
                        }
                        if msg.aspect_requested != "auto" {
                            <span class="rounded-md bg-zinc-900/80 px-1.5 py-0.5">
                                (msg.aspect_requested.as_str())
                            </span>
                        }
                    </div>
                }
            </div>
        </div>
    })
}

#[component]
async fn assistant_turn_bubble(cx: &Cx, msg: ChatMessage) -> Result<impl View> {
    let is_active = msg.status == "queued" || msg.status == "running";

    Ok(view! {
        <div class="flex justify-start">
            <div
                class="w-full max-w-3xl rounded-2xl rounded-tl-sm border border-white/[0.08] bg-zinc-900/70 p-4 shadow-lg"
            >
                if is_active {
                    live_job_bubble(msg: msg)
                } else {
                    static_assistant_body(msg: msg)
                }
            </div>
        </div>
    })
}

#[component]
async fn live_job_bubble(cx: &Cx, msg: ChatMessage) -> Result<impl View> {
    let is_ws = runtime::connected(cx);
    let orch = context::<Arc<MediaOrchestrator>>(cx).clone();
    let msg_id = msg.id.clone();
    let job_id = msg.job_id.clone().unwrap_or_default();
    let prompt_fallback = msg.prompt.clone();

    Ok(view! {
        (live! {
            let maybe_rx = orch.subscribe_job(&job_id);
            if let Some(ref rx) = maybe_rx {
                let snap = rx.borrow().clone();
                if snap.phase.is_terminal()
                    && let Ok(Some(fresh)) = orch.db.get_message(&msg_id) {
                    return emit! { static_assistant_body(msg: fresh) };
                }
                emit! {
                    running_progress_card(
                        snap: snap,
                        prompt_fallback: prompt_fallback.clone()
                    )
                }?;
            } else if let Ok(Some(fresh)) = orch.db.get_message(&msg_id) {
                return emit! { static_assistant_body(msg: fresh) };
            } else {
                emit! {
                    <div class="text-sm text-zinc-400">"Preparing generation…"</div>
                }?;
            }

            if is_ws && let Some(mut rx) = maybe_rx {
                loop {
                    let snap = rx.borrow_and_update().clone();
                    if snap.phase.is_terminal() {
                        if let Ok(Some(fresh)) = orch.db.get_message(&msg_id) {
                            return emit! { static_assistant_body(msg: fresh) };
                        }
                        return emit! {
                            running_progress_card(
                                snap: snap,
                                prompt_fallback: prompt_fallback.clone()
                            )
                        };
                    }
                    emit! {
                        running_progress_card(
                            snap: snap,
                            prompt_fallback: prompt_fallback.clone()
                        )
                    }?;

                    if rx.changed().await.is_err() {
                        if let Ok(Some(fresh)) = orch.db.get_message(&msg_id) {
                            return emit! { static_assistant_body(msg: fresh) };
                        }
                        break;
                    }
                }
            }
            Ok(EmitToken)
        })
    })
}

#[component]
async fn running_progress_card(
    cx: &Cx,
    snap: JobSnapshot,
    prompt_fallback: String,
) -> Result<impl View> {
    let badge = snap
        .workflow_label
        .clone()
        .unwrap_or_else(|| "Preparing…".to_string());
    let pct_style = format!("width: {}%", snap.percent.clamp(3, 100));

    Ok(view! {
        <div class="space-y-3">
            <div class="flex flex-wrap items-center justify-between gap-2">
                <div class="flex items-center gap-2">
                    <span
                        class="inline-block h-2 w-2 rounded-full bg-amber-400 animate-pulse"
                    ></span>
                    <span class="text-xs font-semibold text-amber-200">
                        (badge.as_str())
                    </span>
                </div>
                <div class="flex items-center gap-2.5">
                    <span class="font-mono text-xs text-zinc-400">
                        (snap.percent)
                        "%"
                    </span>
                    <button
                        type="button"
                        data-action="cancel-job"
                        data-job-id=(snap.job_id.as_str())
                        class="rounded-lg border border-white/10 bg-zinc-800/80 px-2 py-0.5 text-[11px] font-medium text-zinc-300 hover:border-red-400/40 hover:bg-red-500/15 hover:text-red-200 transition"
                    >
                        "Cancel"
                    </button>
                </div>
            </div>

            <div class="h-2 w-full overflow-hidden rounded-full bg-zinc-800">
                <div
                    class="h-full rounded-full bg-gradient-to-r from-amber-400 via-orange-400 to-amber-300 transition-all duration-300"
                    style=(pct_style)
                ></div>
            </div>

            if let Some(ref preview_url) = snap.preview_data_url {
                <div
                    class="relative overflow-hidden rounded-xl border border-white/10 bg-black/50"
                >
                    <img
                        src=(preview_url.as_str())
                        alt="Live preview"
                        class="max-h-52 w-full object-contain transition-opacity duration-200"
                    />
                    <span
                        class="absolute bottom-2 left-2 rounded-md bg-zinc-950/80 px-2 py-0.5 text-[10px] font-medium text-zinc-300 backdrop-blur-sm"
                    >
                        "Live preview"
                    </span>
                </div>
            }

            <div
                class="flex flex-wrap items-center justify-between gap-2 text-xs text-zinc-300"
            >
                <span>(snap.detail.as_str())</span>
                if snap.step > 0 {
                    <span class="font-mono text-zinc-400">
                        "Step "
                        (snap.step)
                        "/"
                        (snap.total_steps)
                    </span>
                }
            </div>

            if !prompt_fallback.is_empty() {
                <div class="truncate text-[11px] text-zinc-500">
                    (prompt_fallback.as_str())
                </div>
            }
        </div>
    })
}

#[component]
async fn static_assistant_body(cx: &Cx, msg: ChatMessage) -> Result<impl View> {
    let elapsed_str = msg
        .elapsed_ms
        .map(|ms| format!("{:.1}s", (ms as f64) / 1000.0))
        .unwrap_or_default();

    Ok(view! {
        if msg.status == "canceled" {
            <div class="flex items-center gap-2 text-xs text-zinc-400">
                <span class="inline-block h-2 w-2 rounded-full bg-zinc-600"></span>
                <span>"Generation canceled"</span>
            </div>
        } else if msg.status == "failed" {
            <div
                class="rounded-xl border border-red-500/30 bg-red-950/30 p-3.5 text-sm text-red-200"
            >
                <div class="font-semibold text-red-300">"Generation Failed"</div>
                <p class="mt-1 whitespace-pre-wrap text-xs text-red-200/90">
                    (msg.error_text.as_deref().unwrap_or("Unknown error"))
                </p>
            </div>
        } else if let Some(ref asset) = msg.output_asset {
            let badge_label = friendly_workflow_badge(msg.workflow_used.as_deref());
            let is_fast_draft = msg.stack_used.as_deref() == Some("moss-image")
                && !asset.is_video();
            let can_upgrade_hd = asset.is_video()
                && msg.has_plan
                && !matches!(
                    msg.workflow_used.as_deref(),
                    Some("minimax_video_extend" | "minimax_video_subject_swap"),
                )
                && crate::director::is_hd_upgradable(asset.width, asset.height);
            let star_str = if asset.starred { "true" } else { "false" };

            <div class="space-y-3">
                <div class="flex flex-wrap items-center justify-between gap-2 text-xs">
                    <div class="flex items-center gap-2">
                        <span
                            class="rounded-lg border border-amber-400/25 bg-amber-400/10 px-2 py-0.5 font-medium text-amber-200"
                        >
                            (badge_label)
                        </span>
                        if asset.width > 0 && asset.height > 0 {
                            <span class="font-mono text-[11px] text-zinc-400">
                                (asset.width)
                                "×"
                                (asset.height)
                            </span>
                        }
                        if let Some(dur) = asset.duration_secs {
                            <span class="font-mono text-[11px] text-emerald-300">
                                (format!("{dur:.1}s • audio"))
                            </span>
                        }
                    </div>
                    <div class="flex items-center gap-2">
                        if !elapsed_str.is_empty() {
                            <span class="font-mono text-[11px] text-zinc-500">
                                (elapsed_str)
                            </span>
                        }
                        <button
                            type="button"
                            data-action="toggle-star"
                            data-asset-id=(asset.id.as_str())
                            data-starred=(star_str)
                            title="Save to favorites"
                            class="rounded-lg p-1 text-zinc-500 hover:text-amber-300 data-[starred=true]:text-amber-400 transition"
                        >
                            if asset.starred {
                                icon(data: icons::STAR_FILLED, size: 15)
                            } else {
                                icon(data: icons::STAR, size: 15)
                            }
                        </button>
                    </div>
                </div>

                media_display(asset: asset.clone())

                // 1-Click Action Bar (short, workflow-focused labels)
                <div class="flex flex-wrap items-center gap-2 pt-1">
                    if asset.is_video() {
                        if can_upgrade_hd {
                            <form method="post" action="/api/generate" class="inline">
                                <input
                                    type="hidden"
                                    name="thread_id"
                                    value=(msg.thread_id.as_str())
                                >
                                <input
                                    type="hidden"
                                    name="upscale_video_id"
                                    value=(asset.id.as_str())
                                >
                                <button
                                    type="submit"
                                    title="Re-render this clip in HD with the same seed (fast latent upscale)"
                                    class="inline-flex items-center gap-1.5 rounded-xl bg-amber-400/20 border border-amber-400/40 px-3 py-1.5 text-xs font-semibold text-amber-100 hover:bg-amber-400/30 transition"
                                >
                                    icon(data: icons::SPARKLES, size: 14)
                                    "Upgrade to HD"
                                </button>
                            </form>
                        }
                        <button
                            type="button"
                            data-action="extend-video"
                            data-asset-id=(asset.id.as_str())
                            data-video-url=(asset.public_url())
                            data-asset-name=(asset.original_name.as_str())
                            class="inline-flex items-center gap-1.5 rounded-xl border border-emerald-400/30 bg-emerald-400/10 px-3 py-1.5 text-xs font-medium text-emerald-200 hover:bg-emerald-400/20 transition"
                        >
                            icon(data: icons::FILM, size: 14)
                            "Extend +5s"
                        </button>
                    } else {
                        if is_fast_draft {
                            <button
                                type="button"
                                data-action="upgrade-hd"
                                data-asset-id=(asset.id.as_str())
                                data-asset-url=(asset.public_url())
                                data-asset-name=(asset.original_name.as_str())
                                data-prompt=(msg.prompt.as_str())
                                class="inline-flex items-center gap-1.5 rounded-xl bg-amber-400/20 border border-amber-400/40 px-3 py-1.5 text-xs font-semibold text-amber-100 hover:bg-amber-400/30 transition"
                            >
                                icon(data: icons::SPARKLES, size: 14)
                                "Upgrade to HD"
                            </button>
                        }
                        <button
                            type="button"
                            data-action="iterate"
                            data-asset-id=(asset.id.as_str())
                            data-asset-url=(asset.public_url())
                            data-asset-name=(asset.original_name.as_str())
                            class="inline-flex items-center gap-1.5 rounded-xl border border-amber-400/30 bg-amber-400/10 px-3 py-1.5 text-xs font-medium text-amber-200 hover:bg-amber-400/20 transition"
                        >
                            icon(data: icons::WAND, size: 14)
                            "Edit"
                        </button>
                        <button
                            type="button"
                            data-action="add-ref"
                            data-asset-id=(asset.id.as_str())
                            data-asset-url=(asset.public_url())
                            data-asset-name=(asset.original_name.as_str())
                            class="inline-flex items-center gap-1.5 rounded-xl border border-white/10 bg-zinc-800/80 px-3 py-1.5 text-xs font-medium text-zinc-200 hover:bg-zinc-800 transition"
                        >
                            icon(data: icons::IMAGE_PLUS, size: 14)
                            "+ Reference"
                        </button>
                        <button
                            type="button"
                            data-action="animate"
                            data-asset-id=(asset.id.as_str())
                            data-asset-url=(asset.public_url())
                            data-asset-name=(asset.original_name.as_str())
                            class="inline-flex items-center gap-1.5 rounded-xl border border-emerald-400/30 bg-emerald-400/10 px-3 py-1.5 text-xs font-medium text-emerald-200 hover:bg-emerald-400/20 transition"
                        >
                            icon(data: icons::FILM, size: 14)
                            "Animate"
                        </button>
                    }
                    <a
                        href=(asset.public_url())
                        download=(asset.original_name.as_str())
                        class="inline-flex items-center gap-1.5 rounded-xl border border-white/10 bg-zinc-800/70 px-3 py-1.5 text-xs font-medium text-zinc-300 hover:bg-zinc-800 hover:text-white transition"
                    >
                        icon(data: icons::DOWNLOAD, size: 14)
                        "Download"
                    </a>
                </div>

                <details
                    class="group rounded-xl border border-white/[0.05] bg-zinc-950/50 px-3 py-2 text-xs text-zinc-400"
                >
                    <summary
                        class="cursor-pointer select-none font-medium text-zinc-400 hover:text-zinc-200"
                    >
                        "Details"
                    </summary>
                    <div class="mt-2 space-y-1.5 text-[11px] leading-relaxed">
                        if let Some(ref notes) = msg.director_notes {
                            <div>
                                <span class="text-zinc-500">"Director: "</span>
                                (notes.as_str())
                            </div>
                        }
                        if let Some(ref ep) = msg.enhanced_prompt {
                            <div>
                                <span class="text-zinc-500">"Final Prompt: "</span>
                                <span class="text-zinc-300">(ep.as_str())</span>
                            </div>
                        }
                        <div
                            class="flex flex-wrap items-center gap-3 font-mono text-zinc-500"
                        >
                            if let Some(seed) = msg.seed {
                                <span>
                                    "seed: "
                                    (seed)
                                </span>
                                <button
                                    type="button"
                                    data-action="reuse-seed"
                                    data-seed=(seed)
                                    class="text-amber-300 hover:underline"
                                >
                                    "reuse seed"
                                </button>
                            }
                            if let Some(steps) = msg.steps {
                                <span>
                                    "steps: "
                                    (steps)
                                </span>
                            }
                        </div>
                    </div>
                </details>
            </div>
        } else {
            <div class="text-sm text-zinc-400">"No output recorded."</div>
        }
    })
}

#[component]
async fn media_display(cx: &Cx, asset: MediaAsset) -> Result<impl View> {
    let url = asset.public_url();
    Ok(view! {
        if asset.is_video() {
            <div class="overflow-hidden rounded-2xl border border-white/10 bg-black">
                <video
                    src=(url.as_str())
                    controls=(true)
                    playsinline=(true)
                    preload="metadata"
                    class="max-h-[420px] w-full object-contain"
                ></video>
            </div>
        } else {
            <a
                href=(url.as_str())
                target="_blank"
                rel="noopener"
                class="block overflow-hidden rounded-2xl border border-white/10 bg-black/60"
            >
                <img
                    src=(url.as_str())
                    alt=(asset.original_name.as_str())
                    loading="lazy"
                    class="max-h-[420px] w-full object-contain hover:opacity-95 transition"
                />
            </a>
        }
    })
}

#[component]
async fn composer_bar(cx: &Cx, thread_id: String) -> Result<impl View> {
    Ok(view! {
        <div
            class="border-t border-white/[0.08] bg-[#0b0d14]/95 px-4 py-3.5 backdrop-blur-md sm:px-8"
        >
            <div class="mx-auto max-w-4xl">
                <form
                    id="composer-form"
                    method="post"
                    action="/api/generate"
                    class="space-y-2.5"
                >
                    <input type="hidden" name="thread_id" value=(thread_id.as_str())>
                    <input type="hidden" id="mode-input" name="mode" value="auto">
                    <input type="hidden" id="aspect-input" name="aspect" value="auto">
                    <input
                        type="hidden"
                        id="duration-input"
                        name="duration"
                        value="auto"
                    >
                    <input type="hidden" id="ref-ids-input" name="ref_ids" value="">
                    <input type="hidden" id="video-ids-input" name="video_ids" value="">
                    <input
                        type="hidden"
                        id="highlight-guide-input"
                        name="highlight_guide_id"
                        value=""
                    >
                    <input type="hidden" id="audio-id-input" name="audio_id" value="">
                    <input
                        type="hidden"
                        id="extend-video-input"
                        name="extend_video_id"
                        value=""
                    >
                    <input
                        type="hidden"
                        id="video-pair-input"
                        name="video_pair"
                        value="start_end"
                    >

                    // Uploaded / Selected Reference Tray (1..16 images, 0..3 videos, optional audio guide)
                    <div id="ref-tray" class="hidden flex flex-wrap gap-2 pb-1"></div>
                    <div id="upload-status" class="hidden"></div>

                    // Main Nano-Banana Input Box
                    <div
                        class="flex items-end gap-2 rounded-2xl border border-white/12 bg-zinc-900/90 p-2 shadow-inner focus-within:border-amber-400/50 transition"
                    >
                        <input
                            id="file-picker"
                            type="file"
                            accept="image/png,image/jpeg,image/webp,audio/mpeg,audio/wav,audio/ogg,audio/mp4,audio/flac,video/mp4,video/webm,video/quicktime,.mp3,.wav,.ogg,.m4a,.flac,.mp4,.webm,.mov"
                            multiple=(true)
                            class="hidden"
                        >
                        <button
                            type="button"
                            data-picker-trigger="true"
                            title="Attach reference images, a song/voice clip, or a reference video (or drag & drop / Ctrl+V paste)"
                            class="flex h-10 w-10 shrink-0 items-center justify-center rounded-xl border border-white/10 bg-zinc-800/80 text-zinc-300 hover:border-amber-400/40 hover:text-amber-200 transition"
                        >
                            icon(data: icons::IMAGE_PLUS, size: 18)
                        </button>

                        <textarea
                            id="prompt-input"
                            name="prompt"
                            rows="1"
                            placeholder="Describe an image or short video clip — or paste/drop reference images to edit & combine…"
                            class="max-h-44 min-h-[40px] flex-1 resize-none bg-transparent px-2 py-2 text-sm text-zinc-100 placeholder-zinc-500 focus:outline-none"
                        ></textarea>

                        <input
                            id="seed-input"
                            type="text"
                            name="seed"
                            placeholder="Seed (opt)"
                            class="hidden w-24 rounded-lg border border-white/10 bg-zinc-950 px-2 py-1.5 font-mono text-xs text-zinc-300 focus:outline-none"
                        >

                        <button
                            id="undo-polish-btn"
                            type="button"
                            data-action="undo-polish"
                            title="Revert to your original prompt"
                            class="hidden h-10 shrink-0 items-center justify-center rounded-xl border border-white/10 bg-zinc-800/80 px-2.5 text-xs font-medium text-zinc-300 hover:text-white transition"
                        >
                            "Undo"
                        </button>

                        <button
                            id="polish-btn"
                            type="button"
                            data-action="polish-prompt"
                            title="Expand short prompt with lighting, motion & sound details"
                            class="flex h-10 shrink-0 items-center justify-center gap-1.5 rounded-xl border border-white/10 bg-zinc-800/80 px-3 text-xs font-medium text-zinc-300 hover:border-amber-400/40 hover:text-amber-200 transition"
                        >
                            icon(data: icons::SPARKLES, size: 14)
                            <span class="hidden sm:inline">"Polish"</span>
                        </button>

                        <button
                            id="submit-btn"
                            type="submit"
                            title="Generate (Enter)"
                            class="flex h-10 px-4 shrink-0 items-center justify-center gap-1.5 rounded-xl bg-gradient-to-r from-amber-300 to-orange-400 text-sm font-semibold text-zinc-950 shadow-md shadow-amber-500/20 hover:brightness-105 transition"
                        >
                            icon(data: icons::SEND, size: 16)
                            <span class="hidden sm:inline">"Generate"</span>
                        </button>
                    </div>

                    // Mode, Aspect, and Video Duration Selector Pills
                    <div
                        class="flex flex-wrap items-center justify-between gap-2 text-xs"
                    >
                        <div class="flex flex-wrap items-center gap-1">
                            mode_pill(val: "auto", label: "Auto", active: true)
                            mode_pill(val: "best_image", label: "Image", active: false)
                            mode_pill(
                                val: "fast_image",
                                label: "Fast Draft",
                                active: false
                            )
                            mode_pill(val: "video", label: "Video", active: false)
                            <span
                                id="ref-count-badge"
                                class="hidden ml-1 rounded-full bg-amber-400/15 px-2 py-0.5 text-[11px] font-semibold text-amber-300"
                            ></span>
                        </div>

                        <div class="flex flex-wrap items-center gap-2">
                            <div
                                id="duration-pill-group"
                                class="hidden flex items-center gap-1 rounded-xl border border-emerald-400/20 bg-emerald-950/30 p-0.5"
                            >
                                duration_pill(val: "auto", label: "Auto", active: true)
                                duration_pill(val: "3.75", label: "3.8s", active: false)
                                duration_pill(val: "5", label: "5.2s", active: false)
                                duration_pill(val: "7.3", label: "7.3s", active: false)
                                duration_pill(val: "10.1", label: "10s", active: false)
                            </div>

                            <div
                                class="flex items-center gap-1 rounded-xl border border-white/[0.07] bg-zinc-900/70 p-0.5"
                            >
                                aspect_pill(val: "auto", label: "Auto", active: true)
                                aspect_pill(val: "16:9", label: "16:9", active: false)
                                aspect_pill(val: "1:1", label: "1:1", active: false)
                                aspect_pill(val: "9:16", label: "9:16", active: false)
                            </div>
                        </div>
                    </div>
                </form>
            </div>
        </div>
    })
}

#[component]
async fn mode_pill(cx: &Cx, val: &str, label: &str, active: bool) -> Result<impl View> {
    let active_str = if active { "true" } else { "false" };
    Ok(view! {
        <button
            type="button"
            data-mode-pill=(val)
            data-active=(active_str)
            class="rounded-xl border border-white/[0.07] bg-zinc-900/70 px-2.5 py-1 text-[11px] font-medium text-zinc-400 hover:text-zinc-200 data-[active=true]:border-amber-400/40 data-[active=true]:bg-amber-400/15 data-[active=true]:text-amber-200 transition"
        >
            (label)
        </button>
    })
}

#[component]
async fn aspect_pill(cx: &Cx, val: &str, label: &str, active: bool) -> Result<impl View> {
    let active_str = if active { "true" } else { "false" };
    Ok(view! {
        <button
            type="button"
            data-aspect-pill=(val)
            data-active=(active_str)
            class="rounded-lg px-2 py-0.5 text-[11px] font-mono text-zinc-400 hover:text-zinc-200 data-[active=true]:bg-zinc-800 data-[active=true]:text-amber-200 transition"
        >
            (label)
        </button>
    })
}

#[component]
async fn duration_pill(cx: &Cx, val: &str, label: &str, active: bool) -> Result<impl View> {
    let active_str = if active { "true" } else { "false" };
    Ok(view! {
        <button
            type="button"
            data-duration-pill=(val)
            data-active=(active_str)
            class="rounded-lg px-2 py-0.5 text-[11px] font-mono text-emerald-300/70 hover:text-emerald-200 data-[active=true]:bg-emerald-400/20 data-[active=true]:text-emerald-200 transition"
        >
            (label)
        </button>
    })
}

#[component]
async fn gallery_panel(
    cx: &Cx,
    items: Vec<GalleryItem>,
    active_thread_id: String,
    filter: GalleryFilter,
    search_q: String,
) -> Result<impl View> {
    let filters = [
        (GalleryFilter::All, "All"),
        (GalleryFilter::Starred, "Favorites"),
        (GalleryFilter::Images, "Images"),
        (GalleryFilter::Videos, "Videos"),
    ];

    Ok(view! {
        <div class="min-h-0 flex-1 overflow-y-auto px-4 py-6 sm:px-8">
            <div class="mx-auto max-w-5xl space-y-5">
                <div class="flex flex-wrap items-center justify-between gap-3">
                    <div
                        class="inline-flex items-center gap-1 rounded-xl border border-white/[0.08] bg-zinc-900/70 p-1 text-xs"
                    >
                        for (f, label) in filters {
                            let active = f == filter;
                            let href = format!(
                                "/?view=gallery&thread={}&filter={}",
                                active_thread_id,
                                f.as_str(),
                            );
                            <a
                                href=(href)
                                class=(class!(
                                    "rounded-lg px-3 py-1.5 font-medium transition",
                                    "bg-amber-400/15 text-amber-200" if active else "text-zinc-400 hover:text-zinc-200",
                                ))
                            >
                                (label)
                            </a>
                        }
                    </div>

                    <form method="get" action="/" class="flex items-center gap-2">
                        <input type="hidden" name="view" value="gallery">
                        <input
                            type="hidden"
                            name="thread"
                            value=(active_thread_id.as_str())
                        >
                        <input type="hidden" name="filter" value=(filter.as_str())>
                        <input
                            type="search"
                            name="q"
                            value=(search_q.as_str())
                            placeholder="Filter by prompt…"
                            class="w-48 sm:w-64 rounded-xl border border-white/10 bg-zinc-900/80 px-3 py-1.5 text-xs text-zinc-200 placeholder-zinc-500 focus:border-amber-400/40 focus:outline-none"
                        >
                    </form>
                </div>

                if items.is_empty() {
                    <div
                        class="rounded-2xl border border-white/[0.06] bg-zinc-900/40 py-16 text-center text-sm text-zinc-400"
                    >
                        "No creations match this view yet."
                    </div>
                } else {
                    <div class="grid grid-cols-1 gap-4 sm:grid-cols-2 lg:grid-cols-3">
                        #[key(item.asset.id.clone())]
                        for item in items {
                            let open_href = format!("/?thread={}", item.thread_id);
                            let badge = friendly_workflow_badge(
                                item.workflow_used.as_deref(),
                            );
                            let star_str = if item.asset.starred {
                                "true"
                            } else {
                                "false"
                            };
                            <div
                                class="group flex flex-col overflow-hidden rounded-2xl border border-white/[0.08] bg-zinc-900/65 shadow-md"
                            >
                                <div
                                    class="relative aspect-video w-full overflow-hidden bg-black"
                                >
                                    if item.asset.is_video() {
                                        <video
                                            src=(item.asset.public_url())
                                            controls=(true)
                                            playsinline=(true)
                                            preload="metadata"
                                            class="h-full w-full object-contain"
                                        ></video>
                                    } else {
                                        <a
                                            href=(item.asset.public_url())
                                            target="_blank"
                                            rel="noopener"
                                            class="block h-full w-full"
                                        >
                                            <img
                                                src=(item.asset.public_url())
                                                alt=(item.asset.original_name.as_str())
                                                loading="lazy"
                                                class="h-full w-full object-cover group-hover:scale-[1.02] transition"
                                            />
                                        </a>
                                    }
                                    <span
                                        class="absolute left-2 top-2 rounded-md bg-zinc-950/80 px-2 py-0.5 text-[10px] font-medium text-amber-200 backdrop-blur-sm"
                                    >
                                        (badge)
                                    </span>
                                    <button
                                        type="button"
                                        data-action="toggle-star"
                                        data-asset-id=(item.asset.id.as_str())
                                        data-starred=(star_str)
                                        title="Favorite"
                                        class="absolute right-2 top-2 rounded-lg bg-zinc-950/80 p-1.5 text-zinc-400 hover:text-amber-300 data-[starred=true]:text-amber-400 backdrop-blur-sm transition"
                                    >
                                        if item.asset.starred {
                                            icon(data: icons::STAR_FILLED, size: 14)
                                        } else {
                                            icon(data: icons::STAR, size: 14)
                                        }
                                    </button>
                                </div>

                                <div
                                    class="flex flex-1 flex-col justify-between gap-2.5 p-3"
                                >
                                    <p
                                        class="line-clamp-2 text-xs text-zinc-300 leading-relaxed"
                                    >
                                        if item.prompt.trim().is_empty() {
                                            "Animated frame"
                                        } else {
                                            (item.prompt.as_str())
                                        }
                                    </p>
                                    <div class="flex items-center justify-between text-[11px]">
                                        <a
                                            href=(open_href)
                                            class="font-medium text-amber-300 hover:text-amber-200 hover:underline"
                                        >
                                            "Open session →"
                                        </a>
                                        <a
                                            href=(item.asset.public_url())
                                            download=(item.asset.original_name.as_str())
                                            class="text-zinc-400 hover:text-zinc-200"
                                        >
                                            "Download"
                                        </a>
                                    </div>
                                </div>
                            </div>
                        }
                    </div>
                }
            </div>
        </div>
    })
}
