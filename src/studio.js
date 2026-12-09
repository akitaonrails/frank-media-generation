(() => {
  const MAX_REFS = 16;
  const refs = [];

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
    const countBadge = qs("#ref-count-badge");
    if (countBadge) {
      if (refs.length > 0) {
        countBadge.textContent = `${refs.length}/${MAX_REFS} refs`;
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
    if (refs.length === 0) {
      tray.innerHTML = "";
      tray.classList.add("hidden");
      return;
    }
    tray.classList.remove("hidden");
    tray.innerHTML = refs
      .map(
        (r, idx) => `
      <div class="group relative flex items-center gap-2 rounded-xl border border-amber-400/30 bg-zinc-900/90 p-1.5 pr-2.5 shadow-sm">
        <img src="${r.url}" alt="Reference ${idx + 1}" class="h-11 w-11 rounded-lg object-cover border border-white/10" />
        <button type="button" data-insert-tag="<Picture ${idx + 1}>" title="Click to insert <Picture ${idx + 1}> into prompt"
          class="text-left text-xs leading-tight hover:text-amber-300 transition">
          <div class="font-semibold text-amber-300">&lt;Picture ${idx + 1}&gt;</div>
          <div class="max-w-[92px] truncate text-[11px] text-zinc-400">${escapeHtml(r.name || "reference")}</div>
        </button>
        <button type="button" data-remove-idx="${idx}" aria-label="Remove reference ${idx + 1}"
          class="ml-1 flex h-5 w-5 items-center justify-center rounded-full bg-zinc-800 text-zinc-400 hover:bg-red-500/20 hover:text-red-300 transition">
          ×
        </button>
      </div>`
      )
      .join("");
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

  async function uploadFiles(fileList) {
    const files = Array.from(fileList || []).filter((f) =>
      f.type.startsWith("image/")
    );
    if (files.length === 0) return;

    const remaining = MAX_REFS - refs.length;
    if (remaining <= 0) {
      showStatus(`Already have ${MAX_REFS} reference images attached.`, true);
      return;
    }

    const slice = files.slice(0, remaining);
    const fd = new FormData();
    for (const f of slice) {
      fd.append("files", f, f.name || "pasted.png");
    }

    showStatus(`Uploading ${slice.length} reference image(s)…`);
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
      for (const asset of data.assets || []) {
        addRefItem({
          id: asset.id,
          url: asset.url,
          name: asset.original_name,
        });
      }
      showStatus("");
      qs("#prompt-input")?.focus();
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

  document.addEventListener("DOMContentLoaded", () => {
    scrollChatToBottom();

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
        if (!val && !(mode === "video" && refs.length > 0)) {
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

      if (target.hasAttribute("data-remove-idx")) {
        const idx = Number(target.getAttribute("data-remove-idx"));
        if (!Number.isNaN(idx)) {
          refs.splice(idx, 1);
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
