(() => {
  const MAX_REFS = 16;
  const MAX_VIDEO_REFS = 3;
  const refs = [];
  const videoRefs = [];
  let audioRef = null; // { id, url, name }
  let videoPairMode = "start_end"; // "start_end" | "characters"
  let prePolishPrompt = null;

  function qs(sel, root = document) {
    return root.querySelector(sel);
  }

  function qsa(sel, root = document) {
    return Array.from(root.querySelectorAll(sel));
  }

  function syncHiddenRefInput() {
    const input = qs("#ref-ids-input");
    if (input) {
      input.value = refs.map((r) => r.id).join(",");
    }
    const vidInput = qs("#video-ids-input");
    if (vidInput) {
      vidInput.value = videoRefs.map((v) => v.id).join(",");
    }
    const guideInput = qs("#highlight-guide-input");
    if (guideInput) {
      guideInput.value = refs[0]?.highlightGuideId || "";
    }
    const audioInput = qs("#audio-id-input");
    if (audioInput) {
      audioInput.value = audioRef?.id || "";
    }
    const countBadge = qs("#ref-count-badge");
    if (countBadge) {
      if (refs.length > 0 || videoRefs.length > 0) {
        const parts = [];
        if (refs.length > 0) parts.push(`${refs.length}/${MAX_REFS} imgs`);
        if (videoRefs.length > 0) parts.push(`${videoRefs.length}/${MAX_VIDEO_REFS} vids`);
        countBadge.textContent = parts.join(" • ");
        countBadge.classList.remove("hidden");
      } else {
        countBadge.classList.add("hidden");
      }
    }
    renderRefTray();
  }

  function renderRefTray() {
    const tray = qs("#ref-tray");
    if (!tray) return;
    if (refs.length === 0 && videoRefs.length === 0 && !audioRef) {
      tray.innerHTML = "";
      tray.classList.add("hidden");
      return;
    }
    const mode = qs("#mode-input")?.value || "auto";
    const isVideoPair = mode === "video" && refs.length === 2 && videoRefs.length === 0;
    const pairInput = qs("#video-pair-input");
    if (pairInput) {
      pairInput.value = isVideoPair ? videoPairMode : "auto";
    }

    tray.classList.remove("hidden");
    const chipsHtml = refs
      .map((r, idx) => {
        const chipTitle =
          isVideoPair && videoPairMode === "start_end"
            ? idx === 0
              ? "Start Frame"
              : "End Frame"
            : `&lt;Picture ${idx + 1}&gt;`;
        const canMark = idx === 0 && mode !== "video";
        const hasMark = Boolean(r.highlightGuideId);
        const thumbUrl = r.markedPreviewUrl || r.url;
        const markBtnHtml = canMark
          ? hasMark
            ? `<button type="button" data-action="clear-ref-mark" class="mt-0.5 text-[10px] font-medium text-rose-300 hover:underline">Area marked ×</button>`
            : `<button type="button" data-action="open-highlight" class="mt-0.5 text-[10px] font-medium text-amber-300/80 hover:text-amber-200 hover:underline">Mark area</button>`
          : "";
        return `
      <div class="group relative flex items-center gap-2 rounded-xl border border-amber-400/30 bg-zinc-900/90 p-1.5 pr-2.5 shadow-sm">
        <img src="${thumbUrl}" alt="Reference ${idx + 1}" class="h-11 w-11 rounded-lg object-cover border border-white/10" />
        <div class="flex flex-col items-start">
          <button type="button" data-insert-tag="<Picture ${idx + 1}>" title="Click to insert <Picture ${idx + 1}> into prompt"
            class="text-left text-xs leading-tight hover:text-amber-300 transition">
            <div class="font-semibold text-amber-300">${chipTitle}</div>
            <div class="max-w-[92px] truncate text-[11px] text-zinc-400">${escapeHtml(r.name || "reference")}</div>
          </button>
          ${markBtnHtml}
        </div>
        <button type="button" data-remove-idx="${idx}" aria-label="Remove reference ${idx + 1}"
          class="ml-1 flex h-5 w-5 items-center justify-center rounded-full bg-zinc-800 text-zinc-400 hover:bg-red-500/20 hover:text-red-300 transition">
          ×
        </button>
      </div>`;
      })
      .join(
        isVideoPair && videoPairMode === "start_end"
          ? `<button type="button" data-action="swap-pair" title="Swap Start & End frames"
               class="self-center rounded-lg border border-white/10 bg-zinc-800/80 px-2 py-1 text-xs text-zinc-300 hover:text-amber-200 transition">⇄</button>`
          : ""
      );

    const pairToggleHtml = isVideoPair
      ? `<div class="self-center ml-1 inline-flex items-center rounded-xl border border-white/10 bg-zinc-900/80 p-0.5 text-[11px]">
           <button type="button" data-video-pair="start_end"
             class="rounded-lg px-2 py-1 transition ${videoPairMode === "start_end" ? "bg-emerald-400/20 text-emerald-200 font-medium" : "text-zinc-400 hover:text-zinc-200"}">
             Start → End
           </button>
           <button type="button" data-video-pair="characters"
             class="rounded-lg px-2 py-1 transition ${videoPairMode === "characters" ? "bg-emerald-400/20 text-emerald-200 font-medium" : "text-zinc-400 hover:text-zinc-200"}">
             Characters
           </button>
         </div>`
      : "";

    const videoChipsHtml = videoRefs
      .map(
        (v, vidx) => `
      <div class="group relative flex items-center gap-2 rounded-xl border border-sky-400/30 bg-sky-950/35 p-1.5 pr-2.5 shadow-sm">
        <div class="flex h-11 w-11 items-center justify-center rounded-lg border border-sky-400/20 bg-sky-500/10 text-sm font-semibold text-sky-300">▶</div>
        <div class="flex flex-col items-start">
          <button type="button" data-insert-tag="<Video ${vidx + 1}>" title="Click to insert <Video ${vidx + 1}> into prompt"
            class="text-left text-xs leading-tight hover:text-sky-200 transition">
            <div class="font-semibold text-sky-300">&lt;Video ${vidx + 1}&gt;</div>
            <div class="max-w-[110px] truncate text-[11px] text-zinc-300">${escapeHtml(v.name || "clip.mp4")}</div>
          </button>
        </div>
        <button type="button" data-remove-video-idx="${vidx}" aria-label="Remove reference video ${vidx + 1}"
          class="ml-1 flex h-5 w-5 items-center justify-center rounded-full bg-zinc-800 text-zinc-400 hover:bg-red-500/20 hover:text-red-300 transition">
          ×
        </button>
      </div>`
      )
      .join("");

    const audioChipHtml = audioRef
      ? `<div class="group relative flex items-center gap-2 rounded-xl border border-emerald-400/30 bg-emerald-950/35 p-1.5 pr-2.5 shadow-sm">
           <div class="flex h-11 w-11 items-center justify-center rounded-lg border border-emerald-400/20 bg-emerald-500/10 text-base text-emerald-300">♫</div>
           <div class="flex flex-col items-start text-xs leading-tight">
             <div class="font-semibold text-emerald-300">Audio Guide</div>
             <div class="max-w-[120px] truncate text-[11px] text-zinc-300">${escapeHtml(audioRef.name || "audio.mp3")}</div>
           </div>
           <button type="button" data-action="clear-audio-ref" aria-label="Remove audio guide"
             class="ml-1 flex h-5 w-5 items-center justify-center rounded-full bg-zinc-800 text-zinc-400 hover:bg-red-500/20 hover:text-red-300 transition">
             ×
           </button>
         </div>`
      : "";

    tray.innerHTML = chipsHtml + pairToggleHtml + videoChipsHtml + audioChipHtml;
  }

  function escapeHtml(s) {
    return String(s)
      .replace(/&/g, "&amp;")
      .replace(/</g, "&lt;")
      .replace(/>/g, "&gt;")
      .replace(/"/g, "&quot;");
  }

  function addRefItem(item, replaceAll = false) {
    if (replaceAll) {
      refs.length = 0;
    }
    if (refs.some((r) => r.id === item.id)) {
      syncHiddenRefInput();
      return;
    }
    if (refs.length >= MAX_REFS) {
      showStatus(`Maximum of ${MAX_REFS} reference images reached.`);
      return;
    }
    refs.push(item);
    syncHiddenRefInput();
  }

  function showStatus(msg, isError = false) {
    const el = qs("#upload-status");
    if (!el) return;
    if (!msg) {
      el.classList.add("hidden");
      el.textContent = "";
      return;
    }
    el.textContent = msg;
    el.className = isError
      ? "text-xs text-red-400 px-1"
      : "text-xs text-amber-300 px-1";
  }

  function isVideoFile(f) {
    return (
      (f.type && f.type.startsWith("video/")) ||
      /\.(mp4|webm|mov|mkv)$/i.test(f.name || "")
    );
  }

  function isAudioFile(f) {
    return (
      !isVideoFile(f) &&
      ((f.type && f.type.startsWith("audio/")) ||
        /\.(mp3|wav|ogg|m4a|flac)$/i.test(f.name || ""))
    );
  }

  async function uploadFiles(fileList) {
    const all = Array.from(fileList || []);
    const imgFiles = all.filter((f) => f.type && f.type.startsWith("image/"));
    const vidFiles = all.filter((f) => !f.type?.startsWith("image/") && isVideoFile(f));
    const audFiles = all.filter((f) => !f.type?.startsWith("image/") && isAudioFile(f));
    if (imgFiles.length === 0 && vidFiles.length === 0 && audFiles.length === 0) return;

    const remainingImgs = Math.max(0, MAX_REFS - refs.length);
    const remainingVids = Math.max(0, MAX_VIDEO_REFS - videoRefs.length);
    if (
      imgFiles.length > 0 &&
      remainingImgs <= 0 &&
      vidFiles.length === 0 &&
      audFiles.length === 0
    ) {
      showStatus(`Already have ${MAX_REFS} reference images attached.`, true);
      return;
    }

    const slice = [
      ...imgFiles.slice(0, remainingImgs),
      ...vidFiles.slice(0, remainingVids),
      ...audFiles.slice(0, 1),
    ];
    if (slice.length === 0) return;

    const fd = new FormData();
    for (const f of slice) {
      fd.append("files", f, f.name || "pasted.png");
    }

    showStatus(`Uploading ${slice.length} attachment(s)…`);
    try {
      const resp = await fetch("/api/upload", {
        method: "POST",
        body: fd,
      });
      if (!resp.ok) {
        const txt = await resp.text();
        throw new Error(txt || `HTTP ${resp.status}`);
      }
      const data = await resp.json();
      let forceVideoMode = false;
      for (const asset of data.assets || []) {
        if (asset.kind === "upload_audio") {
          audioRef = {
            id: asset.id,
            url: asset.url,
            name: asset.original_name,
          };
          forceVideoMode = true;
        } else if (asset.kind === "upload_video") {
          if (
            !videoRefs.some((v) => v.id === asset.id) &&
            videoRefs.length < MAX_VIDEO_REFS
          ) {
            videoRefs.push({
              id: asset.id,
              url: asset.url,
              name: asset.original_name,
            });
          }
          forceVideoMode = true;
        } else {
          addRefItem({
            id: asset.id,
            url: asset.url,
            name: asset.original_name,
          });
        }
      }
      if (forceVideoMode) {
        setMode("video");
        syncHiddenRefInput();
      }
      const pi = qs("#prompt-input");
      if (pi && videoRefs.length > 0 && refs.length > 0 && !pi.value.trim()) {
        pi.placeholder =
          "e.g. Replace the actor in <Video 1> with <Picture 1>, keeping the same motion and scene…";
      }
      showStatus("");
      pi?.focus();
    } catch (err) {
      showStatus(`Upload failed: ${err.message || err}`, true);
    }
  }

  function setMode(mode) {
    const hidden = qs("#mode-input");
    if (hidden) hidden.value = mode;
    for (const btn of qsa("[data-mode-pill]")) {
      const active = btn.getAttribute("data-mode-pill") === mode;
      btn.setAttribute("data-active", active ? "true" : "false");
    }
    const durWrap = qs("#duration-pill-group");
      if (durWrap) {
        if (mode === "video") {
          durWrap.classList.remove("hidden");
        } else {
          durWrap.classList.add("hidden");
        }
      }
      renderRefTray();
    }

  async function extractVideoLastFrameBlob(videoUrl) {
    return new Promise((resolve, reject) => {
      const vid = document.createElement("video");
      vid.crossOrigin = "anonymous";
      vid.muted = true;
      vid.playsInline = true;
      vid.preload = "auto";

      const cleanup = () => {
        vid.removeAttribute("src");
        vid.load();
      };

      vid.addEventListener(
        "error",
        () => {
          cleanup();
          reject(new Error("Could not load video frame"));
        },
        { once: true }
      );

      vid.addEventListener(
        "loadedmetadata",
        () => {
          const targetTime = Math.max(0, (vid.duration || 0) - 0.08);
          vid.currentTime = targetTime;
        },
        { once: true }
      );

      vid.addEventListener(
        "seeked",
        () => {
          try {
            const w = vid.videoWidth || 1280;
            const h = vid.videoHeight || 720;
            const canvas = document.createElement("canvas");
            canvas.width = w;
            canvas.height = h;
            const ctx = canvas.getContext("2d");
            ctx.drawImage(vid, 0, 0, w, h);
            canvas.toBlob(
              (blob) => {
                cleanup();
                if (blob) resolve(blob);
                else reject(new Error("Could not encode video frame"));
              },
              "image/png"
            );
          } catch (err) {
            cleanup();
            reject(err);
          }
        },
        { once: true }
      );

      vid.src = videoUrl;
    });
  }

  function setAspect(aspect) {
    const hidden = qs("#aspect-input");
    if (hidden) hidden.value = aspect;
    for (const btn of qsa("[data-aspect-pill]")) {
      const active = btn.getAttribute("data-aspect-pill") === aspect;
      btn.setAttribute("data-active", active ? "true" : "false");
    }
  }

  function setDuration(dur) {
    const hidden = qs("#duration-input");
    if (hidden) hidden.value = dur;
    for (const btn of qsa("[data-duration-pill]")) {
      const active = btn.getAttribute("data-duration-pill") === dur;
      btn.setAttribute("data-active", active ? "true" : "false");
    }
  }

  function scrollChatToBottom() {
    const scroller = qs("#chat-scroll");
    if (scroller) {
      scroller.scrollTop = scroller.scrollHeight;
    }
  }

  function autoResizeTextarea(ta) {
    if (!ta) return;
    ta.style.height = "auto";
    ta.style.height = `${Math.min(ta.scrollHeight, 180)}px`;
  }

  // Lightweight region highlighter state (`Mark area` on <Picture 1>)
  const highlighter = {
    img: null,
    strokeCanvas: null,
    drawing: false,
    hasStrokes: false,
    lastX: 0,
    lastY: 0,
  };

  function redrawHighlightCanvas() {
    const viewCanvas = qs("#highlight-canvas");
    if (!viewCanvas || !highlighter.img || !highlighter.strokeCanvas) return;
    const ctx = viewCanvas.getContext("2d");
    ctx.clearRect(0, 0, viewCanvas.width, viewCanvas.height);
    ctx.drawImage(highlighter.img, 0, 0, viewCanvas.width, viewCanvas.height);
    ctx.save();
    ctx.globalAlpha = 0.48;
    ctx.drawImage(highlighter.strokeCanvas, 0, 0);
    ctx.restore();
  }

  function openHighlightModal() {
    const ref0 = refs[0];
    const modal = qs("#highlight-modal");
    const viewCanvas = qs("#highlight-canvas");
    if (!ref0 || !modal || !viewCanvas) return;

    const img = new Image();
    img.crossOrigin = "anonymous";
    img.onload = () => {
      const maxDim = 1024;
      const scale = Math.min(1, maxDim / Math.max(img.naturalWidth || 512, img.naturalHeight || 512));
      const w = Math.max(64, Math.round((img.naturalWidth || 512) * scale));
      const h = Math.max(64, Math.round((img.naturalHeight || 512) * scale));
      viewCanvas.width = w;
      viewCanvas.height = h;

      const sc = document.createElement("canvas");
      sc.width = w;
      sc.height = h;
      highlighter.img = img;
      highlighter.strokeCanvas = sc;
      highlighter.hasStrokes = false;
      highlighter.drawing = false;
      redrawHighlightCanvas();
      modal.classList.remove("hidden");
    };
    img.src = ref0.url;
  }

  function closeHighlightModal() {
    qs("#highlight-modal")?.classList.add("hidden");
    highlighter.drawing = false;
  }

  function bindHighlightCanvasEvents() {
    const viewCanvas = qs("#highlight-canvas");
    if (!viewCanvas) return;

    const getCoords = (e) => {
      const rect = viewCanvas.getBoundingClientRect();
      const sx = viewCanvas.width / Math.max(1, rect.width);
      const sy = viewCanvas.height / Math.max(1, rect.height);
      return [(e.clientX - rect.left) * sx, (e.clientY - rect.top) * sy];
    };

    const paintSegment = (x0, y0, x1, y1) => {
      if (!highlighter.strokeCanvas) return;
      const sctx = highlighter.strokeCanvas.getContext("2d");
      const radius = Math.max(16, Math.round(Math.min(viewCanvas.width, viewCanvas.height) * 0.045));
      sctx.strokeStyle = "#ff3b3b";
      sctx.fillStyle = "#ff3b3b";
      sctx.lineWidth = radius * 2;
      sctx.lineCap = "round";
      sctx.lineJoin = "round";
      sctx.beginPath();
      sctx.moveTo(x0, y0);
      sctx.lineTo(x1, y1);
      sctx.stroke();
      highlighter.hasStrokes = true;
      redrawHighlightCanvas();
    };

    viewCanvas.addEventListener("pointerdown", (e) => {
      if (!highlighter.strokeCanvas) return;
      e.preventDefault();
      viewCanvas.setPointerCapture?.(e.pointerId);
      const [x, y] = getCoords(e);
      highlighter.drawing = true;
      highlighter.lastX = x;
      highlighter.lastY = y;
      paintSegment(x, y, x, y);
    });

    viewCanvas.addEventListener("pointermove", (e) => {
      if (!highlighter.drawing) return;
      e.preventDefault();
      const [x, y] = getCoords(e);
      paintSegment(highlighter.lastX, highlighter.lastY, x, y);
      highlighter.lastX = x;
      highlighter.lastY = y;
    });

    const stop = () => {
      highlighter.drawing = false;
    };
    viewCanvas.addEventListener("pointerup", stop);
    viewCanvas.addEventListener("pointercancel", stop);
  }

  document.addEventListener("DOMContentLoaded", () => {
    scrollChatToBottom();
    bindHighlightCanvasEvents();

    const chatScroll = qs("#chat-scroll");
    if (chatScroll && window.MutationObserver) {
      const obs = new MutationObserver((mutations) => {
        const nearBottom =
          chatScroll.scrollHeight - chatScroll.scrollTop - chatScroll.clientHeight < 480;
        if (nearBottom) {
          scrollChatToBottom();
        }
        for (const m of mutations) {
          for (const node of m.addedNodes || []) {
            if (node.querySelectorAll) {
              for (const media of node.querySelectorAll("img, video")) {
                media.addEventListener("load", scrollChatToBottom, { once: true });
                media.addEventListener("loadedmetadata", scrollChatToBottom, { once: true });
              }
            }
          }
        }
      });
      obs.observe(chatScroll, { childList: true, subtree: true });
    }

    const fileInput = qs("#file-picker");
    if (fileInput) {
      fileInput.addEventListener("change", async (e) => {
        await uploadFiles(e.target.files);
        fileInput.value = "";
      });
    }

    const promptInput = qs("#prompt-input");
    if (promptInput) {
      promptInput.addEventListener("input", () => autoResizeTextarea(promptInput));
      promptInput.addEventListener("keydown", (e) => {
        if (e.key === "Enter" && !e.shiftKey) {
          e.preventDefault();
          qs("#composer-form")?.requestSubmit();
        }
      });
    }

    const form = qs("#composer-form");
    if (form) {
      form.addEventListener("submit", (e) => {
        const val = (promptInput?.value || "").trim();
        const mode = qs("#mode-input")?.value || "auto";
        if (
          !val &&
          !(mode === "video" && refs.length > 0) &&
          !audioRef &&
          videoRefs.length === 0
        ) {
          e.preventDefault();
          promptInput?.focus();
          return;
        }
        const btn = qs("#submit-btn");
        if (btn) {
          btn.disabled = true;
          btn.classList.add("opacity-60");
        }
      });
    }

    // Paste images anywhere
    document.addEventListener("paste", async (e) => {
      const items = Array.from(e.clipboardData?.items || []);
      const imgFiles = items
        .filter((it) => it.type.startsWith("image/"))
        .map((it) => it.getAsFile())
        .filter(Boolean);
      if (imgFiles.length > 0) {
        e.preventDefault();
        await uploadFiles(imgFiles);
      }
    });

    // Drag and drop onto composer or chat window
    const dropZone = qs("#studio-dropzone") || document.body;
    const dropOverlay = qs("#drop-overlay");
    let dragDepth = 0;

    dropZone.addEventListener("dragenter", (e) => {
      if (e.dataTransfer?.types?.includes("Files")) {
        e.preventDefault();
        dragDepth += 1;
        dropOverlay?.classList.remove("hidden");
      }
    });
    dropZone.addEventListener("dragover", (e) => {
      if (e.dataTransfer?.types?.includes("Files")) {
        e.preventDefault();
      }
    });
    dropZone.addEventListener("dragleave", () => {
      dragDepth = Math.max(0, dragDepth - 1);
      if (dragDepth === 0) {
        dropOverlay?.classList.add("hidden");
      }
    });
    dropZone.addEventListener("drop", async (e) => {
      dragDepth = 0;
      dropOverlay?.classList.add("hidden");
      if (e.dataTransfer?.files?.length) {
        e.preventDefault();
        await uploadFiles(e.dataTransfer.files);
      }
    });

    // Delegated click handlers for pills, tray chips, and message card actions
    document.addEventListener("click", (e) => {
      const target = e.target.closest("button, [data-action]");
      if (!target) return;

      if (target.hasAttribute("data-picker-trigger")) {
        qs("#file-picker")?.click();
        return;
      }

      if (target.hasAttribute("data-mode-pill")) {
        setMode(target.getAttribute("data-mode-pill"));
        return;
      }

      if (target.hasAttribute("data-aspect-pill")) {
        setAspect(target.getAttribute("data-aspect-pill"));
        return;
      }

      if (target.hasAttribute("data-duration-pill")) {
        setDuration(target.getAttribute("data-duration-pill"));
        return;
      }

      if (target.hasAttribute("data-video-pair")) {
        videoPairMode = target.getAttribute("data-video-pair") || "start_end";
        renderRefTray();
        return;
      }

      if (target.hasAttribute("data-remove-idx")) {
        const idx = Number(target.getAttribute("data-remove-idx"));
        if (!Number.isNaN(idx)) {
          refs.splice(idx, 1);
          syncHiddenRefInput();
        }
        return;
      }

      if (target.hasAttribute("data-remove-video-idx")) {
        const vidx = Number(target.getAttribute("data-remove-video-idx"));
        if (!Number.isNaN(vidx)) {
          videoRefs.splice(vidx, 1);
          syncHiddenRefInput();
        }
        return;
      }

      if (target.hasAttribute("data-insert-tag")) {
        const tag = target.getAttribute("data-insert-tag");
        if (promptInput && tag) {
          const cur = promptInput.value;
          const sep = cur && !cur.endsWith(" ") ? " " : "";
          promptInput.value = `${cur}${sep}${tag} `;
          autoResizeTextarea(promptInput);
          promptInput.focus();
        }
        return;
      }

      const action = target.getAttribute("data-action");
      if (!action) return;

      if (action === "clear-audio-ref") {
        audioRef = null;
        syncHiddenRefInput();
        return;
      }

      if (action === "toggle-star") {
        const assetId = target.getAttribute("data-asset-id");
        if (!assetId) return;
        fetch("/api/assets/star", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ asset_id: assetId }),
        })
          .then((r) => (r.ok ? r.json() : Promise.reject(new Error(`HTTP ${r.status}`))))
          .then((data) => {
            target.setAttribute("data-starred", data.starred ? "true" : "false");
            const poly = target.querySelector("polygon");
            if (poly) {
              poly.setAttribute("fill", data.starred ? "currentColor" : "none");
            }
          })
          .catch(() => {});
        return;
      }

      if (action === "upgrade-hd") {
        addRefItem(
          {
            id: target.getAttribute("data-asset-id"),
            url: target.getAttribute("data-asset-url"),
            name: target.getAttribute("data-asset-name") || "draft.png",
          },
          true
        );
        setMode("best_image");
        const origPrompt = (target.getAttribute("data-prompt") || "").trim();
        if (promptInput) {
          promptInput.value = origPrompt
            ? `Refine <Picture 1> in high-definition realistic detail: ${origPrompt}`
            : "Refine <Picture 1> in crisp high-definition detail, preserving composition and subject.";
          autoResizeTextarea(promptInput);
          promptInput.focus();
        }
        return;
      }

      if (action === "open-highlight") {
        openHighlightModal();
        return;
      }

      if (action === "close-highlight") {
        closeHighlightModal();
        return;
      }

      if (action === "clear-highlight") {
        if (highlighter.strokeCanvas) {
          const sctx = highlighter.strokeCanvas.getContext("2d");
          sctx.clearRect(0, 0, highlighter.strokeCanvas.width, highlighter.strokeCanvas.height);
          highlighter.hasStrokes = false;
          redrawHighlightCanvas();
        }
        return;
      }

      if (action === "clear-ref-mark") {
        if (refs[0]) {
          delete refs[0].highlightGuideId;
          delete refs[0].markedPreviewUrl;
          syncHiddenRefInput();
        }
        return;
      }

      if (action === "apply-highlight") {
        const viewCanvas = qs("#highlight-canvas");
        if (!refs[0] || !viewCanvas || !highlighter.hasStrokes) {
          closeHighlightModal();
          return;
        }
        redrawHighlightCanvas();
        const previewDataUrl = viewCanvas.toDataURL("image/jpeg", 0.85);
        viewCanvas.toBlob(async (blob) => {
          if (!blob || !refs[0]) {
            closeHighlightModal();
            return;
          }
          const fd = new FormData();
          fd.append("files", blob, "highlight-guide.png");
          showStatus("Saving highlighted area…");
          try {
            const resp = await fetch("/api/upload", { method: "POST", body: fd });
            if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
            const data = await resp.json();
            const guideAsset = (data.assets || [])[0];
            if (guideAsset && refs[0]) {
              refs[0].highlightGuideId = guideAsset.id;
              refs[0].markedPreviewUrl = previewDataUrl;
              syncHiddenRefInput();
            }
            showStatus("");
            closeHighlightModal();
            if (promptInput) {
              promptInput.placeholder =
                "Describe what to change inside the highlighted area…";
              promptInput.focus();
            }
          } catch (err) {
            showStatus(`Could not save highlight: ${err.message || err}`, true);
          }
        }, "image/png");
        return;
      }

      if (action === "polish-prompt") {
        const raw = (promptInput?.value || "").trim();
        if (!raw) {
          showStatus("Type a short idea first, then click Polish.");
          promptInput?.focus();
          return;
        }
        const polishBtn = qs("#polish-btn");
        const undoBtn = qs("#undo-polish-btn");
        if (polishBtn) polishBtn.disabled = true;
        fetch("/api/polish-prompt", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({
            prompt: raw,
            mode: qs("#mode-input")?.value || "auto",
            ref_count: refs.length,
          }),
        })
          .then((r) => (r.ok ? r.json() : Promise.reject(new Error(`HTTP ${r.status}`))))
          .then((data) => {
            if (data.polished && promptInput && data.polished !== raw) {
              prePolishPrompt = raw;
              promptInput.value = data.polished;
              autoResizeTextarea(promptInput);
              undoBtn?.classList.remove("hidden");
              undoBtn?.classList.add("flex");
              promptInput.focus();
            }
            showStatus("");
          })
          .catch((err) => {
            showStatus(`Could not polish prompt: ${err.message || err}`, true);
          })
          .finally(() => {
            if (polishBtn) polishBtn.disabled = false;
          });
        return;
      }

      if (action === "undo-polish") {
        if (prePolishPrompt !== null && promptInput) {
          promptInput.value = prePolishPrompt;
          prePolishPrompt = null;
          autoResizeTextarea(promptInput);
          promptInput.focus();
        }
        const undoBtn = qs("#undo-polish-btn");
        undoBtn?.classList.add("hidden");
        undoBtn?.classList.remove("flex");
        return;
      }

      if (action === "swap-pair") {
        if (refs.length === 2) {
          const tmp = refs[0];
          refs[0] = refs[1];
          refs[1] = tmp;
          syncHiddenRefInput();
        }
        return;
      }

      if (action === "extend-video") {
        const videoUrl = target.getAttribute("data-video-url");
        if (!videoUrl) return;
        showStatus("Capturing final frame to continue clip…");
        extractVideoLastFrameBlob(videoUrl)
          .then(async (blob) => {
            refs.length = 0;
            syncHiddenRefInput();
            const file = new File([blob], "last-frame.png", { type: "image/png" });
            await uploadFiles([file]);
            setMode("video");
            setDuration("5");
            if (promptInput) {
              promptInput.placeholder =
                "Describe what happens next in the scene (motion & audio)…";
              promptInput.focus();
            }
          })
          .catch((err) => {
            showStatus(`Could not capture last frame: ${err.message || err}`, true);
          });
        return;
      }

      if (action === "cancel-job") {
        const jobId = target.getAttribute("data-job-id");
        if (!jobId) return;
        target.disabled = true;
        target.textContent = "Canceling…";
        fetch("/api/jobs/cancel", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ job_id: jobId }),
        }).catch(() => {});
        return;
      }

      if (action === "iterate") {
        addRefItem(
          {
            id: target.getAttribute("data-asset-id"),
            url: target.getAttribute("data-asset-url"),
            name: target.getAttribute("data-asset-name") || "generated.png",
          },
          true
        );
        setMode("auto");
        if (promptInput) {
          promptInput.placeholder =
            "Describe how to edit <Picture 1> (e.g., 'change lighting to sunset and add rain reflections')…";
          promptInput.focus();
        }
      } else if (action === "add-ref") {
        addRefItem(
          {
            id: target.getAttribute("data-asset-id"),
            url: target.getAttribute("data-asset-url"),
            name: target.getAttribute("data-asset-name") || "generated.png",
          },
          false
        );
        promptInput?.focus();
      } else if (action === "animate") {
        addRefItem(
          {
            id: target.getAttribute("data-asset-id"),
            url: target.getAttribute("data-asset-url"),
            name: target.getAttribute("data-asset-name") || "frame.png",
          },
          true
        );
        setMode("video");
        if (promptInput) {
          promptInput.placeholder =
            "Describe motion & sound for <Picture 1> (or press Enter right away for smooth cinematic motion + ambient audio)…";
          promptInput.focus();
        }
      } else if (action === "starter") {
        const text = target.getAttribute("data-prompt") || "";
        const mode = target.getAttribute("data-mode") || "auto";
        const aspect = target.getAttribute("data-aspect") || "auto";
        setMode(mode);
        setAspect(aspect);
        if (promptInput) {
          promptInput.value = text;
          autoResizeTextarea(promptInput);
          promptInput.focus();
        }
      } else if (action === "reuse-seed") {
        const seed = target.getAttribute("data-seed") || "";
        const seedInput = qs("#seed-input");
        if (seedInput) {
          seedInput.value = seed;
          seedInput.classList.remove("hidden");
        }
      }
    });
  });
})();
