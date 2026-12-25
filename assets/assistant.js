(() => {
  "use strict";

  const MODE_STORAGE_KEY = "whv_ai_reading_mode";

  function loadSavedMode() {
    try {
      return window.localStorage.getItem(MODE_STORAGE_KEY) === "deep" ? "deep" : "fast";
    } catch (_e) {
      return "fast";
    }
  }

  const state = {
    open: false,
    mode: loadSavedMode(), // "fast" (速读) | "deep" (精读)
    htmlPath: null,
    conversationId: null,
    busy: false,
    history: [], // [{role, content, pending?}]
    activePolls: new Set(),
    restoreSeq: 0,
    activeAbort: null,
    restorePromise: null,
    resetPromise: null,
  };

  function getResolvedHistorySnapshot() {
    const out = [];
    for (let i = 0; i < state.history.length; i++) {
      const cur = state.history[i];
      if (cur.role === "user") {
        const next = state.history[i + 1];
        if (next && next.role === "assistant" && !next.pending && next.content) {
          out.push({ role: "user", content: cur.content });
          out.push({ role: "assistant", content: next.content });
          i++;
        }
      }
    }
    return out.slice(-6);
  }

  function isNearBottom() {
    if (!messagesEl) return true;
    return messagesEl.scrollHeight - messagesEl.scrollTop - messagesEl.clientHeight < 80;
  }

  function appendFastFooter(bubbleEl, ms, originalQuestion) {
    const metaRow = document.createElement("div");
    metaRow.className = "ai-stage-meta";
    const sec = ((ms || 0) / 1000).toFixed(1);
    const txt = document.createElement("span");
    txt.textContent = `速读 ${sec}s`;
    metaRow.appendChild(txt);

    if (originalQuestion) {
      const deepBtn = document.createElement("button");
      deepBtn.type = "button";
      deepBtn.className = "ai-inline-action";
      deepBtn.textContent = "用精读重答";
      deepBtn.addEventListener("click", () => {
        if (state.busy) return;
        sendQuestion(originalQuestion, "deep");
      });
      metaRow.appendChild(deepBtn);
    }
    bubbleEl.appendChild(metaRow);
  }

  function renderDeepOutcome(job, bubbleEl, historySlot) {
    const shouldScroll = isNearBottom();
    bubbleEl.textContent = "";
    if (job.status === "done") {
      const answer = (job.updated_answer || "").trim() || "精读已完成，但未生成有效回答，请重试。";
      bubbleEl.appendChild(renderSafeMarkdown(answer));
      if (historySlot) {
        historySlot.content = answer;
        historySlot.pending = false;
      }

      const metaRow = document.createElement("div");
      metaRow.className = "ai-stage-meta";
      const sec = ((job.duration_ms || 0) / 1000).toFixed(1);
      const txt = document.createElement("span");
      txt.textContent = `精读 ${sec}s`;
      metaRow.appendChild(txt);
      bubbleEl.appendChild(metaRow);

      const filesEl = buildFilesDetails(job.files_read);
      if (filesEl) bubbleEl.appendChild(filesEl);
      if (shouldScroll) scrollMessagesToBottom();
    } else if (job.status === "superseded") {
      if (historySlot) {
        historySlot.content = "";
        historySlot.pending = false;
      }
      const muted = document.createElement("div");
      muted.className = "ai-stage-meta";
      muted.textContent = job.summary_note || "精读已取消";
      bubbleEl.appendChild(muted);
    } else {
      if (historySlot) {
        historySlot.content = "";
        historySlot.pending = false;
      }
      const errBox = document.createElement("div");
      errBox.className = "ai-error";
      errBox.textContent = job.error ? `精读失败：${job.error}` : "精读未能完成，请重试。";
      bubbleEl.appendChild(errBox);
    }
  }

  function renderDeepLoadingInto(bubbleEl) {
    bubbleEl.textContent = "";
    const row = document.createElement("div");
    row.className = "ai-stage-meta ai-stage-meta-inline";
    row.setAttribute("data-job-running", "1");
    const dot = document.createElement("span");
    dot.className = "ai-pulse";
    const txt = document.createElement("span");
    txt.textContent = "精读中 · 正在查阅仓库源码与相关文档…";
    row.appendChild(dot);
    row.appendChild(txt);
    bubbleEl.appendChild(row);
    return row;
  }

  function abortInFlightStage1() {
    if (state.activeAbort) {
      try {
        state.activeAbort.abort();
      } catch (_e) {}
      state.activeAbort = null;
    }
    state.busy = false;
    if (sendBtnEl) sendBtnEl.disabled = false;
  }

  async function restoreSession() {
    const seq = ++state.restoreSeq;
    abortInFlightStage1();
    state.conversationId = null;
    state.history = [];
    state.activePolls.clear();
    if (!messagesEl) return false;
    messagesEl.textContent = "";

    const p = (async () => {
      try {
        const qs = state.htmlPath
          ? `?html_path=${encodeURIComponent(state.htmlPath)}`
          : "";
        const res = await fetch(`/api/agent/history${qs}`, { cache: "no-store" });
        if (seq !== state.restoreSeq) return false;
        if (res.ok) {
          const data = await res.json();
          if (seq !== state.restoreSeq) return false;
          if (data && Array.isArray(data.messages) && data.messages.length > 0) {
            state.conversationId = data.conversation_id || null;
            let lastUserQ = "";
            for (const turn of data.messages) {
              if (turn.role === "user") {
                lastUserQ = turn.content;
                appendUserBubble(turn.content);
                state.history.push({ role: "user", content: turn.content });
              } else {
                const bubble = document.createElement("div");
                bubble.className = "ai-msg ai-msg-assistant";
                const isDeep = turn.mode === "deep" || (!turn.content && turn.job_id);

                if (isDeep) {
                  const slot = { role: "assistant", content: "", pending: true };
                  state.history.push(slot);
                  if (turn.job && turn.job.status === "running" && turn.job_id) {
                    const row = renderDeepLoadingInto(bubble);
                    messagesEl.appendChild(bubble);
                    pollDeepJob(turn.job_id, row, bubble, slot);
                  } else if (turn.job) {
                    messagesEl.appendChild(bubble);
                    renderDeepOutcome(turn.job, bubble, slot);
                  } else if (turn.content) {
                    bubble.appendChild(renderSafeMarkdown(turn.content));
                    slot.content = turn.content;
                    slot.pending = false;
                    const metaRow = document.createElement("div");
                    metaRow.className = "ai-stage-meta";
                    metaRow.textContent = "精读";
                    bubble.appendChild(metaRow);
                    messagesEl.appendChild(bubble);
                  } else {
                    slot.content = "";
                    slot.pending = false;
                    const metaRow = document.createElement("div");
                    metaRow.className = "ai-stage-meta ai-stage-meta-inline";
                    metaRow.textContent = "精读记录已过期";
                    bubble.appendChild(metaRow);
                    messagesEl.appendChild(bubble);
                  }
                } else {
                  bubble.appendChild(renderSafeMarkdown(turn.content));
                  state.history.push({ role: "assistant", content: turn.content });
                  appendFastFooter(bubble, turn.stage1_ms, lastUserQ);
                  messagesEl.appendChild(bubble);
                }
              }
            }
            scrollMessagesToBottom();
            return true;
          }
        }
      } catch (_e) {}

      if (seq === state.restoreSeq) {
        messagesEl.appendChild(buildWelcomeCard());
      }
      return false;
    })();
    state.restorePromise = p;
    return p;
  }

  let fabEl = null;
  let drawerEl = null;
  let ctxBarEl = null;
  let ctxPathEl = null;
  let messagesEl = null;
  let inputEl = null;
  let sendBtnEl = null;
  let modeFastBtn = null;
  let modeDeepBtn = null;

  function setMode(nextMode) {
    state.mode = nextMode === "deep" ? "deep" : "fast";
    try {
      window.localStorage.setItem(MODE_STORAGE_KEY, state.mode);
    } catch (_e) {}
    if (modeFastBtn) modeFastBtn.classList.toggle("active", state.mode === "fast");
    if (modeDeepBtn) modeDeepBtn.classList.toggle("active", state.mode === "deep");
    if (inputEl) {
      inputEl.placeholder =
        state.mode === "deep"
          ? "精读模式（查阅仓库源码）：Enter 发送…"
          : "速读模式（秒级直出）：Enter 发送…";
    }
    if (
      messagesEl &&
      messagesEl.children.length === 1 &&
      messagesEl.firstElementChild.classList.contains("ai-welcome")
    ) {
      messagesEl.textContent = "";
      messagesEl.appendChild(buildWelcomeCard());
    }
  }

  function encodePathSegments(relPath) {
    return relPath.split("/").map(encodeURIComponent).join("/");
  }

  function isMarkdownPath(relPath) {
    return /\.(md|markdown)$/i.test(String(relPath || ""));
  }

  function hasMarkedAndPurify() {
    return (
      Boolean(window.marked && typeof window.marked.parse === "function") &&
      Boolean(window.DOMPurify && typeof window.DOMPurify.sanitize === "function")
    );
  }

  function slugifyHeading(text) {
    return String(text || "")
      .trim()
      .toLowerCase()
      .replace(/[^\p{L}\p{N}\s-]/gu, "")
      .replace(/\s+/g, "-")
      .replace(/-+/g, "-")
      .replace(/^-|-$/g, "");
  }

  function resolveRelativeWorkspacePath(baseRelPath, relHref) {
    const cleanBase = String(baseRelPath || "").replace(/^\/+/, "");
    const parts = cleanBase.split("/");
    parts.pop(); // remove filename to get directory
    for (const seg of String(relHref || "").split("/")) {
      if (!seg || seg === ".") continue;
      if (seg === "..") {
        if (parts.length === 0) return null;
        parts.pop();
      } else {
        parts.push(seg);
      }
    }
    return parts.join("/");
  }

  const MD_ALLOWED_TAGS = [
    "h1", "h2", "h3", "h4", "h5", "h6",
    "p", "br", "hr", "blockquote", "pre", "code",
    "ul", "ol", "li", "dl", "dt", "dd",
    "table", "thead", "tbody", "tfoot", "tr", "th", "td",
    "a", "img", "strong", "b", "em", "i", "del", "s", "sub", "sup",
    "input", "details", "summary", "span", "div",
  ];
  const MD_ALLOWED_ATTR = [
    "href", "src", "alt", "title", "type", "checked", "disabled",
    "colspan", "rowspan", "align",
  ];

  function splitUrlParts(raw) {
    const hashIdx = raw.indexOf("#");
    const beforeHash = hashIdx >= 0 ? raw.slice(0, hashIdx) : raw;
    const hash = hashIdx >= 0 ? raw.slice(hashIdx) : "";
    const qIdx = beforeHash.indexOf("?");
    const rawPath = qIdx >= 0 ? beforeHash.slice(0, qIdx) : beforeHash;
    const query = qIdx >= 0 ? beforeHash.slice(qIdx) : "";
    return { rawPath, query, hash };
  }

  function renderMarkedInto(container, text, options = {}) {
    const mdSource = String(text || "");
    const rawHtml = window.marked.parse(mdSource, {
      gfm: true,
      breaks: Boolean(options.breaks),
    });
    const cleanHtml = window.DOMPurify.sanitize(rawHtml, {
      ALLOWED_TAGS: MD_ALLOWED_TAGS,
      ALLOWED_ATTR: MD_ALLOWED_ATTR,
      ALLOW_DATA_ATTR: false,
      ALLOW_ARIA_ATTR: false,
    });
    container.innerHTML = cleanHtml;

    // Wrap tables for horizontal scrolling
    const tableWrapClass = options.tableWrapClass || "ai-table-wrap";
    for (const tbl of Array.from(container.querySelectorAll("table"))) {
      if (tbl.parentElement && tbl.parentElement.classList.contains(tableWrapClass)) continue;
      const w = document.createElement("div");
      w.className = tableWrapClass;
      tbl.parentNode.insertBefore(w, tbl);
      w.appendChild(tbl);
    }

    // Sanitize & rewrite links
    const baseRelPath = options.baseRelPath || null;
    for (const a of Array.from(container.querySelectorAll("a[href]"))) {
      const href = (a.getAttribute("href") || "").trim();
      if (!href) continue;
      if (href.startsWith("#")) {
        continue;
      }
      if (/^https?:\/\//i.test(href) || href.startsWith("/")) {
        a.target = "_blank";
        a.rel = "noopener noreferrer";
        continue;
      }
      if (/^[a-z][a-z0-9+.-]*:/i.test(href)) {
        a.removeAttribute("href");
        continue;
      }
      if (baseRelPath) {
        const { rawPath, query, hash } = splitUrlParts(href);
        if (!rawPath || rawPath === "." || rawPath.endsWith("/")) {
          a.removeAttribute("href");
          continue;
        }
        let decodedPath = rawPath;
        try {
          decodedPath = decodeURIComponent(rawPath);
        } catch (_e) {}
        const resolved = resolveRelativeWorkspacePath(baseRelPath, decodedPath);
        if (resolved) {
          if (/\.(md|markdown|html|htm)$/i.test(resolved)) {
            a.setAttribute("href", "/view/" + encodePathSegments(resolved) + query + hash);
          } else {
            a.setAttribute("href", "/files/" + encodePathSegments(resolved) + query + hash);
            a.target = "_blank";
            a.rel = "noopener noreferrer";
          }
        } else {
          a.removeAttribute("href");
        }
      } else {
        a.removeAttribute("href");
      }
    }

    // Sanitize & rewrite image sources (strip ?/# before path resolution; block unknown schemes/traversal)
    for (const img of Array.from(container.querySelectorAll("img[src]"))) {
      const src = (img.getAttribute("src") || "").trim();
      if (!src) {
        img.removeAttribute("src");
        continue;
      }
      if (/^https?:\/\//i.test(src) || src.startsWith("/") || /^data:image\/(png|jpe?g|gif|webp);base64,/i.test(src)) {
        continue;
      }
      if (/^[a-z][a-z0-9+.-]*:/i.test(src)) {
        img.removeAttribute("src");
        continue;
      }
      if (baseRelPath) {
        const { rawPath, query, hash } = splitUrlParts(src);
        if (!rawPath || rawPath.endsWith("/")) {
          img.removeAttribute("src");
          continue;
        }
        let decodedSrc = rawPath;
        try {
          decodedSrc = decodeURIComponent(rawPath);
        } catch (_e) {}
        const resolved = resolveRelativeWorkspacePath(baseRelPath, decodedSrc);
        if (resolved) {
          img.setAttribute("src", "/files/" + encodePathSegments(resolved) + query + hash);
        } else {
          img.removeAttribute("src");
        }
      } else {
        img.removeAttribute("src");
      }
    }

    // Assign unique GitHub-style heading anchor IDs for in-page TOC navigation
    if (baseRelPath) {
      const takenIds = new Set(["reportFrame", "markdownView", "viewerPath", "viewerRawLink", "viewerAnalyzeBtn"]);
      for (const h of Array.from(container.querySelectorAll("h1, h2, h3, h4, h5, h6"))) {
        const baseSlug = slugifyHeading(h.textContent);
        if (!baseSlug) continue;
        let candidate = baseSlug;
        let suffix = 1;
        while (takenIds.has(candidate)) {
          candidate = `${baseSlug}-${suffix++}`;
        }
        takenIds.add(candidate);
        h.id = candidate;
      }
    }

    // Only allow disabled checkboxes for task lists (strip non-checkbox inputs)
    for (const inp of Array.from(container.querySelectorAll("input"))) {
      if ((inp.getAttribute("type") || "").toLowerCase() === "checkbox") {
        inp.disabled = true;
      } else {
        inp.remove();
      }
    }
  }

  function appendInlineMarkdown(parent, text) {
    const tokenRe = /(\*\*[^*]+\*\*|`[^`]+`|\[[^\]]+\]\((?:https?:\/\/|\/)[^)\s]+\))/g;
    let last = 0;
    let m;
    while ((m = tokenRe.exec(text)) !== null) {
      if (m.index > last) {
        parent.appendChild(document.createTextNode(text.slice(last, m.index)));
      }
      const tok = m[0];
      if (tok.startsWith("**") && tok.endsWith("**")) {
        const strong = document.createElement("strong");
        strong.textContent = tok.slice(2, -2);
        parent.appendChild(strong);
      } else if (tok.startsWith("`") && tok.endsWith("`")) {
        const code = document.createElement("code");
        code.textContent = tok.slice(1, -1);
        parent.appendChild(code);
      } else if (tok.startsWith("[")) {
        const mid = tok.indexOf("](");
        if (mid > 0) {
          const label = tok.slice(1, mid);
          const url = tok.slice(mid + 2, -1);
          const a = document.createElement("a");
          a.textContent = label;
          a.href = url;
          a.target = "_blank";
          a.rel = "noopener noreferrer";
          parent.appendChild(a);
        } else {
          parent.appendChild(document.createTextNode(tok));
        }
      }
      last = m.index + tok.length;
    }
    if (last < text.length) {
      parent.appendChild(document.createTextNode(text.slice(last)));
    }
  }

  function splitTableRow(line) {
    return line
      .replace(/^\|/, "")
      .replace(/\|$/, "")
      .split("|")
      .map((c) => c.trim());
  }

  function renderSafeMarkdown(text) {
    const wrap = document.createElement("div");
    wrap.className = "ai-md";
    if (hasMarkedAndPurify()) {
      try {
        renderMarkedInto(wrap, text, { breaks: true, tableWrapClass: "ai-table-wrap" });
        return wrap;
      } catch (_e) {
        wrap.textContent = "";
      }
    }
    const lines = String(text || "").replace(/\r\n/g, "\n").split("\n");
    let listEl = null;
    let listTag = null;
    let inCode = false;
    let codeLines = [];

    const flushList = () => {
      if (listEl) {
        wrap.appendChild(listEl);
        listEl = null;
        listTag = null;
      }
    };

    const flushCode = () => {
      if (codeLines.length > 0) {
        const pre = document.createElement("pre");
        const code = document.createElement("code");
        code.textContent = codeLines.join("\n");
        pre.appendChild(code);
        wrap.appendChild(pre);
        codeLines = [];
      }
    };

    for (let i = 0; i < lines.length; i++) {
      const rawLine = lines[i];
      const line = rawLine.trim();

      if (line.startsWith("```")) {
        flushList();
        if (inCode) {
          flushCode();
          inCode = false;
        } else {
          inCode = true;
          codeLines = [];
        }
        continue;
      }
      if (inCode) {
        codeLines.push(rawLine);
        continue;
      }
      if (!line) {
        flushList();
        continue;
      }
      // Pipe table detection (header + separator line)
      if (
        line.includes("|") &&
        i + 1 < lines.length &&
        /^\|?[\s:-]+\|[\s|:-]*$/.test(lines[i + 1].trim())
      ) {
        flushList();
        const tblWrap = document.createElement("div");
        tblWrap.className = "ai-table-wrap";
        const tbl = document.createElement("table");
        const thead = document.createElement("thead");
        const htr = document.createElement("tr");
        for (const cell of splitTableRow(line)) {
          const th = document.createElement("th");
          appendInlineMarkdown(th, cell);
          htr.appendChild(th);
        }
        thead.appendChild(htr);
        tbl.appendChild(thead);
        const tbody = document.createElement("tbody");
        i += 2;
        while (i < lines.length && lines[i].trim().includes("|")) {
          const btr = document.createElement("tr");
          for (const cell of splitTableRow(lines[i].trim())) {
            const td = document.createElement("td");
            appendInlineMarkdown(td, cell);
            btr.appendChild(td);
          }
          tbody.appendChild(btr);
          i++;
        }
        i -= 1;
        tbl.appendChild(tbody);
        tblWrap.appendChild(tbl);
        wrap.appendChild(tblWrap);
        continue;
      }
      if (/^#{1,6}\s+/.test(line)) {
        flushList();
        const h = document.createElement("h4");
        appendInlineMarkdown(h, line.replace(/^#{1,6}\s+/, ""));
        wrap.appendChild(h);
        continue;
      }
      const isOrdered = /^\d+\.\s+/.test(line);
      const isBullet = /^[-*•]\s+/.test(line);
      if (isOrdered || isBullet) {
        const wantTag = isOrdered ? "ol" : "ul";
        if (!listEl || listTag !== wantTag) {
          flushList();
          listEl = document.createElement(wantTag);
          listTag = wantTag;
        }
        const li = document.createElement("li");
        appendInlineMarkdown(li, line.replace(/^([-*•]|\d+\.)\s+/, ""));
        listEl.appendChild(li);
        continue;
      }
      flushList();
      const p = document.createElement("p");
      appendInlineMarkdown(p, line);
      wrap.appendChild(p);
    }
    flushCode();
    flushList();
    return wrap;
  }

  function scrollMessagesToBottom() {
    if (messagesEl) {
      messagesEl.scrollTop = messagesEl.scrollHeight;
    }
  }

  function setDrawerOpen(nextOpen) {
    state.open = Boolean(nextOpen);
    if (!drawerEl || !fabEl) return;
    drawerEl.classList.toggle("collapsed", !state.open);
    fabEl.classList.toggle("hidden", state.open);
    if (state.open && inputEl) {
      setTimeout(() => inputEl.focus(), 120);
    }
  }

  function updateContextBar() {
    if (!ctxBarEl || !ctxPathEl) return;
    if (state.htmlPath) {
      ctxBarEl.hidden = false;
      ctxPathEl.textContent = state.htmlPath;
      ctxPathEl.title = state.htmlPath;
    } else {
      ctxBarEl.hidden = true;
      ctxPathEl.textContent = "";
    }
  }

  async function clearConversation() {
    state.restoreSeq += 1;
    abortInFlightStage1();
    state.conversationId = null;
    state.history = [];
    state.activePolls.clear();
    if (messagesEl) {
      messagesEl.textContent = "";
      messagesEl.appendChild(buildWelcomeCard());
    }
    const p = fetch("/api/agent/reset", {
      method: "POST",
      headers: { "Content-Type": "application/json", "X-WHV-Request": "1" },
      body: JSON.stringify({ html_path: state.htmlPath }),
    }).catch(() => {});
    state.resetPromise = p;
    await p;
  }

  function buildWelcomeCard() {
    const card = document.createElement("div");
    card.className = "ai-welcome";

    const title = document.createElement("div");
    title.className = "ai-welcome-title";
    title.textContent = state.mode === "deep" ? "精读模式（查阅仓库源码）" : "速读模式（秒级直出）";
    card.appendChild(title);

    const desc = document.createElement("div");
    if (state.mode === "deep") {
      desc.textContent = state.htmlPath
        ? "我会结合当前文档并主动只读查阅仓库相关文件，一次性给出完整、结构化的深度解答。"
        : "我会主动查阅仓库目录与相关文档，一次性给出完整、结构化的解答。可在顶部随时切换「速读 / 精读」。";
    } else {
      desc.textContent = state.htmlPath
        ? "基于当前页面内容秒级给出清晰结论；如需深入查证源码细节，可在顶部切到「精读」。"
        : "点任意 HTML 右侧的「AI」按钮或直接提问；可在顶部手动切换「速读 / 精读」。";
    }
    card.appendChild(desc);

    const chips = document.createElement("div");
    chips.className = "ai-quick-row";

    const prompts = state.htmlPath
      ? [
          "这个网页主要讲了什么？",
          "核心结论和关键数据是什么？",
          "用零背景的话解释这里的专业词",
        ]
      : [
          "这个工作区主要有哪些项目？",
          "这些目录之间有什么区别？",
        ];

    for (const text of prompts) {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "ai-chip";
      btn.textContent = text;
      btn.addEventListener("click", () => sendQuestion(text));
      chips.appendChild(btn);
    }
    card.appendChild(chips);
    return card;
  }

  function appendUserBubble(text) {
    const div = document.createElement("div");
    div.className = "ai-msg ai-msg-user";
    div.textContent = text;
    messagesEl.appendChild(div);
    scrollMessagesToBottom();
  }

  function appendLoadingBubble(mode) {
    const div = document.createElement("div");
    div.className = "ai-msg ai-msg-assistant";
    const row = document.createElement("div");
    row.className = "ai-stage-meta ai-stage-meta-inline";
    const dot = document.createElement("span");
    dot.className = "ai-pulse";
    const label = document.createElement("span");
    label.textContent =
      mode === "deep" ? "精读中 · 正在查阅仓库源码与相关文档…" : "正在快速阅读…";
    row.appendChild(dot);
    row.appendChild(label);
    div.appendChild(row);
    messagesEl.appendChild(div);
    scrollMessagesToBottom();
    return div;
  }

  function buildFilesDetails(files) {
    if (!Array.isArray(files) || files.length === 0) return null;
    const details = document.createElement("details");
    details.className = "ai-files-details";
    const summary = document.createElement("summary");
    summary.textContent = `查阅了 ${files.length} 个仓库文件`;
    details.appendChild(summary);
    const ul = document.createElement("ul");
    ul.className = "ai-files-list";
    for (const f of files) {
      const li = document.createElement("li");
      li.textContent = f;
      ul.appendChild(li);
    }
    details.appendChild(ul);
    return details;
  }

  function pollDeepJob(jobId, statusRow, bubbleEl, historySlot) {
    const pollSeq = state.restoreSeq;
    state.activePolls.add(jobId);
    statusRow.setAttribute("data-job-running", "1");
    let attempts = 0;

    const isStillValid = () =>
      pollSeq === state.restoreSeq &&
      state.activePolls.has(jobId) &&
      bubbleEl.isConnected;

    const finishError = (msg) => {
      if (pollSeq !== state.restoreSeq) return;
      state.activePolls.delete(jobId);
      if (historySlot) {
        historySlot.content = "";
        historySlot.pending = false;
      }
      bubbleEl.textContent = "";
      const errBox = document.createElement("div");
      errBox.className = "ai-error";
      errBox.textContent = msg;
      bubbleEl.appendChild(errBox);
    };

    const tick = async () => {
      if (!isStillValid()) return;
      attempts += 1;
      try {
        const res = await fetch(`/api/agent/job/${encodeURIComponent(jobId)}`, {
          cache: "no-store",
        });
        if (!isStillValid()) return;
        if (!res.ok) {
          finishError("精读任务状态已失效，请重新提问。");
          return;
        }
        const job = await res.json();
        if (!isStillValid()) return;
        if (job.status === "running" && attempts < 120) {
          setTimeout(tick, 1400);
          return;
        }
        state.activePolls.delete(jobId);
        if (job.status === "running") {
          finishError("精读等待超时，请重试或切换到速读模式。");
        } else {
          renderDeepOutcome(job, bubbleEl, historySlot);
        }
      } catch (_err) {
        if (attempts < 120 && isStillValid()) {
          setTimeout(tick, 2000);
        } else if (isStillValid()) {
          finishError("精读连接中断，请刷新页面查看结果或重试。");
        }
      }
    };

    setTimeout(tick, 1200);
  }

  async function sendQuestion(rawQuestion, forcedMode) {
    const q = String(rawQuestion || "").trim();
    if (!q || state.busy) return;
    const mode = forcedMode === "deep" || forcedMode === "fast" ? forcedMode : state.mode;

    state.busy = true;
    if (sendBtnEl) sendBtnEl.disabled = true;

    const reqSeq = state.restoreSeq;
    if (state.resetPromise) {
      await state.resetPromise;
      if (reqSeq !== state.restoreSeq) return;
    }
    if (state.restorePromise) {
      await state.restorePromise;
      if (reqSeq !== state.restoreSeq) return;
    }

    // Remove welcome card on first real message if it's the only child.
    if (
      messagesEl.children.length === 1 &&
      messagesEl.firstElementChild.classList.contains("ai-welcome")
    ) {
      messagesEl.textContent = "";
    }

    appendUserBubble(q);
    const loadingBubble = appendLoadingBubble(mode);

    const historySnapshot = getResolvedHistorySnapshot();
    const controller = new AbortController();
    state.activeAbort = controller;

    try {
      const res = await fetch("/api/agent/analyze", {
        method: "POST",
        headers: { "Content-Type": "application/json", "X-WHV-Request": "1" },
        signal: controller.signal,
        body: JSON.stringify({
          conversation_id: state.conversationId,
          html_path: state.htmlPath,
          question: q,
          history: historySnapshot,
          mode,
        }),
      });
      const data = await res.json().catch(() => ({}));
      if (reqSeq !== state.restoreSeq) return;
      loadingBubble.textContent = "";

      if (!res.ok) {
        const err = document.createElement("div");
        err.className = "ai-error";
        err.textContent = data.error || `请求失败 (${res.status})`;
        loadingBubble.appendChild(err);
      } else {
        if (data.conversation_id) {
          state.conversationId = data.conversation_id;
        }
        state.history.push({ role: "user", content: q });

        if (data.mode === "deep" && data.job_id) {
          const slot = { role: "assistant", content: "", pending: true };
          state.history.push(slot);
          const row = renderDeepLoadingInto(loadingBubble);
          pollDeepJob(data.job_id, row, loadingBubble, slot);
        } else {
          loadingBubble.appendChild(renderSafeMarkdown(data.stage1_answer));
          state.history.push({ role: "assistant", content: data.stage1_answer, pending: false });
          appendFastFooter(loadingBubble, data.stage1_ms, q);
        }
      }
    } catch (err) {
      if (reqSeq !== state.restoreSeq || (err && err.name === "AbortError")) return;
      loadingBubble.textContent = "";
      const errBox = document.createElement("div");
      errBox.className = "ai-error";
      errBox.textContent = `网络错误: ${err && err.message ? err.message : err}`;
      loadingBubble.appendChild(errBox);
    } finally {
      if (state.activeAbort === controller) {
        state.activeAbort = null;
      }
      if (reqSeq === state.restoreSeq) {
        state.busy = false;
        if (sendBtnEl) sendBtnEl.disabled = false;
        scrollMessagesToBottom();
      }
    }
  }

  function mountWidget() {
    fabEl = document.createElement("button");
    fabEl.type = "button";
    fabEl.className = "ai-fab";
    fabEl.setAttribute("aria-label", "打开 AI 速读助手");
    const fabDot = document.createElement("span");
    fabDot.className = "ai-fab-dot";
    const fabTxt = document.createElement("span");
    fabTxt.textContent = "AI 速读";
    fabEl.appendChild(fabDot);
    fabEl.appendChild(fabTxt);
    fabEl.addEventListener("click", () => setDrawerOpen(true));

    drawerEl = document.createElement("aside");
    drawerEl.className = "ai-drawer collapsed";
    drawerEl.setAttribute("aria-label", "AI 速读助手");

    // Header
    const header = document.createElement("div");
    header.className = "ai-header";
    const hTitle = document.createElement("div");
    hTitle.className = "ai-header-title";
    const hText = document.createElement("span");
    hText.textContent = "AI 助手";

    const modeSwitch = document.createElement("div");
    modeSwitch.className = "ai-mode-switch";
    modeSwitch.setAttribute("role", "tablist");
    modeSwitch.setAttribute("aria-label", "阅读模式");

    modeFastBtn = document.createElement("button");
    modeFastBtn.type = "button";
    modeFastBtn.className = "ai-mode-btn";
    modeFastBtn.textContent = "速读";
    modeFastBtn.title = "基于当前页面秒级直出结论";
    modeFastBtn.addEventListener("click", () => setMode("fast"));

    modeDeepBtn = document.createElement("button");
    modeDeepBtn.type = "button";
    modeDeepBtn.className = "ai-mode-btn";
    modeDeepBtn.textContent = "精读";
    modeDeepBtn.title = "只读查阅仓库源码与相关文档，输出完整深度回答";
    modeDeepBtn.addEventListener("click", () => setMode("deep"));

    modeSwitch.appendChild(modeFastBtn);
    modeSwitch.appendChild(modeDeepBtn);
    hTitle.appendChild(hText);
    hTitle.appendChild(modeSwitch);

    const hActions = document.createElement("div");
    hActions.className = "ai-header-actions";
    const clearBtn = document.createElement("button");
    clearBtn.type = "button";
    clearBtn.className = "ai-icon-btn";
    clearBtn.title = "清空对话";
    clearBtn.textContent = "↺";
    clearBtn.addEventListener("click", clearConversation);

    const closeBtn = document.createElement("button");
    closeBtn.type = "button";
    closeBtn.className = "ai-icon-btn";
    closeBtn.title = "收起悬浮窗";
    closeBtn.textContent = "—";
    closeBtn.addEventListener("click", () => setDrawerOpen(false));

    hActions.appendChild(clearBtn);
    hActions.appendChild(closeBtn);
    header.appendChild(hTitle);
    header.appendChild(hActions);

    // Context bar
    ctxBarEl = document.createElement("div");
    ctxBarEl.className = "ai-context-bar";
    ctxBarEl.hidden = true;
    ctxPathEl = document.createElement("span");
    ctxPathEl.className = "ai-context-path";
    const clearCtxBtn = document.createElement("button");
    clearCtxBtn.type = "button";
    clearCtxBtn.className = "ai-context-clear";
    clearCtxBtn.textContent = "切换全部";
    clearCtxBtn.addEventListener("click", () => {
      state.htmlPath = null;
      updateContextBar();
      restoreSession();
    });
    ctxBarEl.appendChild(ctxPathEl);
    ctxBarEl.appendChild(clearCtxBtn);

    // Messages
    messagesEl = document.createElement("div");
    messagesEl.className = "ai-messages";
    messagesEl.appendChild(buildWelcomeCard());

    // Input bar
    const inputArea = document.createElement("form");
    inputArea.className = "ai-input-area";
    inputEl = document.createElement("textarea");
    inputEl.className = "ai-textarea";
    inputEl.rows = 1;
    inputEl.placeholder = "提问，Enter 发送…";
    inputEl.addEventListener("keydown", (e) => {
      if (e.key === "Enter" && !e.shiftKey && !e.isComposing && e.keyCode !== 229) {
        e.preventDefault();
        if (state.busy || !inputEl.value.trim()) return;
        const v = inputEl.value;
        inputEl.value = "";
        sendQuestion(v);
      }
    });

    sendBtnEl = document.createElement("button");
    sendBtnEl.type = "submit";
    sendBtnEl.className = "ai-send-btn";
    sendBtnEl.textContent = "发送";
    inputArea.addEventListener("submit", (e) => {
      e.preventDefault();
      if (state.busy || !inputEl.value.trim()) return;
      const v = inputEl.value;
      inputEl.value = "";
      sendQuestion(v);
    });
    inputArea.appendChild(inputEl);
    inputArea.appendChild(sendBtnEl);

    drawerEl.appendChild(header);
    drawerEl.appendChild(ctxBarEl);
    drawerEl.appendChild(messagesEl);
    drawerEl.appendChild(inputArea);

    document.body.appendChild(fabEl);
    document.body.appendChild(drawerEl);
    setMode(state.mode);
  }

  function initViewerShellIfPresent() {
    const frame = document.getElementById("reportFrame");
    if (!frame) return;
    const prefix = "/view/";
    if (!window.location.pathname.startsWith(prefix)) return;
    const rawRel = window.location.pathname.slice(prefix.length);
    const relPath = rawRel
      .split("/")
      .map((seg) => {
        try {
          return decodeURIComponent(seg);
        } catch {
          return seg;
        }
      })
      .join("/");

    state.htmlPath = relPath;
    updateContextBar();
    restoreSession();

    const fileUrl = "/files/" + encodePathSegments(relPath);
    const isMd = isMarkdownPath(relPath);
    const mdView = document.getElementById("markdownView");
    document.title = `${relPath.split("/").pop() || relPath} — ${isMd ? "Markdown" : "HTML"} Viewer`;

    if (isMd && mdView) {
      frame.hidden = true;
      mdView.hidden = false;
      mdView.textContent = "";
      const loadingEl = document.createElement("div");
      loadingEl.className = "markdown-status";
      loadingEl.textContent = "正在加载 Markdown 文档…";
      mdView.appendChild(loadingEl);

      fetch(fileUrl, { cache: "no-store" })
        .then(async (res) => {
          if (!res.ok) {
            throw new Error(`HTTP ${res.status}`);
          }
          return res.text();
        })
        .then((mdText) => {
          mdView.textContent = "";
          const body = document.createElement("div");
          body.className = "markdown-body";
          if (hasMarkedAndPurify()) {
            try {
              renderMarkedInto(body, mdText, {
                breaks: false,
                baseRelPath: relPath,
                tableWrapClass: "md-table-wrap",
              });
            } catch (_e) {
              body.textContent = "";
              body.appendChild(renderSafeMarkdown(mdText));
            }
          } else {
            body.appendChild(renderSafeMarkdown(mdText));
          }
          mdView.appendChild(body);
          if (window.location.hash && window.location.hash.length > 1) {
            let targetId = window.location.hash.slice(1);
            try {
              targetId = decodeURIComponent(targetId);
            } catch (_e) {}
            const targetEl = body.querySelector(`[id="${CSS.escape(targetId)}"]`);
            if (targetEl) targetEl.scrollIntoView();
          }
        })
        .catch((err) => {
          mdView.textContent = "";
          const errEl = document.createElement("div");
          errEl.className = "markdown-status markdown-error";
          errEl.textContent = `无法加载 Markdown 文件 (${relPath}): ${err && err.message ? err.message : err}`;
          mdView.appendChild(errEl);
        });
    } else {
      if (mdView) mdView.hidden = true;
      frame.hidden = false;
      frame.src = fileUrl;
    }

    const pathEl = document.getElementById("viewerPath");
    if (pathEl) pathEl.textContent = relPath;
    const rawLink = document.getElementById("viewerRawLink");
    if (rawLink) rawLink.href = fileUrl;
    const analyzeBtn = document.getElementById("viewerAnalyzeBtn");
    if (analyzeBtn) {
      analyzeBtn.addEventListener("click", async () => {
        if (state.htmlPath !== relPath) {
          await window.WorkspaceAssistant.openForHtml(relPath, true);
          return;
        }
        setDrawerOpen(true);
        if (state.restorePromise) {
          await state.restorePromise;
        }
        if (state.htmlPath === relPath && state.history.length === 0 && !state.busy) {
          sendQuestion(
            isMd
              ? "请帮我快速看懂这份文档：它是什么、核心结论是什么？"
              : "请帮我快速看懂这个网页报告：它是什么、核心结论是什么？"
          );
        }
      });
    }
  }

  window.WorkspaceAssistant = {
    async openForHtml(relPath, autoAnalyze = true) {
      const changed = state.htmlPath !== relPath;
      if (!changed && state.busy) {
        setDrawerOpen(true);
        return;
      }
      state.htmlPath = relPath;
      updateContextBar();
      setDrawerOpen(true);
      let hadHistory = state.history.length > 0;
      let seq = state.restoreSeq;
      if (changed || !hadHistory) {
        const p = restoreSession();
        seq = state.restoreSeq;
        hadHistory = await p;
      }
      if (
        autoAnalyze &&
        !hadHistory &&
        state.htmlPath === relPath &&
        seq === state.restoreSeq &&
        !state.busy
      ) {
        sendQuestion("请帮我快速看懂这个网页报告：它是什么、核心结论是什么？");
      }
    },
    open() {
      setDrawerOpen(true);
    },
    close() {
      setDrawerOpen(false);
    },
  };

  document.addEventListener("DOMContentLoaded", () => {
    mountWidget();
    initViewerShellIfPresent();
    if (!state.htmlPath) {
      restoreSession();
    }
  });
})();
