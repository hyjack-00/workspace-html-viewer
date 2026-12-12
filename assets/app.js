(() => {
  "use strict";

  const PAGE_CHUNK = 150;

  // Application state
  const state = {
    entries: [],          // [{ path, pathLower, baseLower, size, mtime }]
    meta: null,
    config: { collapsed_dirs: [], max_tree_depth: 2, sort: "path_asc" },
    persistedCollapsed: new Set(),
    sessionCollapsed: new Set(),   // active collapse state
    sessionTouched: new Set(),     // dirs toggled during current session
    searchTouched: new Set(),      // dirs toggled while searching
    searchCollapsed: new Set(),    // explicit collapse state while searching
    query: "",
    tokens: [],
    etag: null,
    pollTimer: null,
    rafId: null,
    kbIndex: -1,
    dirSummaries: {},
    summaryTimer: null,
  };

  // Hover-delayed directory detail card (shows cached summary only after dwelling on a folder)
  let hoverCardEl = null;
  let hoverTimer = null;

  function hideDirHoverCard() {
    if (hoverTimer) {
      clearTimeout(hoverTimer);
      hoverTimer = null;
    }
    if (hoverCardEl) {
      hoverCardEl.classList.remove("visible");
    }
  }

  function scheduleDirHoverCard(headerEl, node) {
    hideDirHoverCard();
    hoverTimer = setTimeout(() => {
      hoverTimer = null;
      if (!hoverCardEl) {
        hoverCardEl = document.createElement("div");
        hoverCardEl.className = "dir-hover-card";
        document.body.appendChild(hoverCardEl);
      }
      hoverCardEl.textContent = "";

      const pathDiv = document.createElement("div");
      pathDiv.className = "dir-hover-path";
      pathDiv.textContent = node.fullPath + "/";
      hoverCardEl.appendChild(pathDiv);

      const metaDiv = document.createElement("div");
      metaDiv.className = "dir-hover-meta";
      metaDiv.textContent = `${node.totalCount} 个 HTML · 更新于 ${formatTime(node.latestMtime)}`;
      hoverCardEl.appendChild(metaDiv);

      const summary = state.dirSummaries[node.fullPath];
      if (summary) {
        const sumDiv = document.createElement("div");
        sumDiv.className = "dir-hover-summary";
        sumDiv.textContent = summary;
        hoverCardEl.appendChild(sumDiv);
      }

      const rect = headerEl.getBoundingClientRect();
      const top = Math.min(rect.bottom + 6, window.innerHeight - 150);
      const left = Math.min(Math.max(12, rect.left + 20), window.innerWidth - 376);
      hoverCardEl.style.top = `${Math.max(8, top)}px`;
      hoverCardEl.style.left = `${Math.max(8, left)}px`;
      hoverCardEl.classList.add("visible");
    }, 550);
  }

  window.addEventListener("scroll", hideDirHoverCard, { passive: true });

  // DOM refs
  const elMeta = document.getElementById("metaLine");
  const elScanBadge = document.getElementById("scanBadge");
  const elSearch = document.getElementById("searchInput");
  const elSearchStats = document.getElementById("searchStats");
  const elDepth = document.getElementById("depthSelect");
  const elSort = document.getElementById("sortSelect");
  const elRecent = document.getElementById("recentStrip");
  const elTree = document.getElementById("treeContainer");
  const elIgnoreText = document.getElementById("ignoreTextarea");
  const elIgnoreStatus = document.getElementById("ignoreStatus");
  const elIgnoreToast = document.getElementById("ignoreToast");
  const elRescanBtn = document.getElementById("rescanBtn");

  function formatSize(bytes) {
    let val = bytes;
    const units = ["B", "KB", "MB", "GB"];
    let i = 0;
    while (val >= 1024 && i < units.length - 1) {
      val /= 1024;
      i++;
    }
    return i === 0 ? `${val} B` : `${val.toFixed(1)} ${units[i]}`;
  }

  function formatTime(epochSec) {
    if (!epochSec) return "-";
    const d = new Date(epochSec * 1000);
    const pad = (n) => (n < 10 ? "0" + n : "" + n);
    return (
      d.getUTCFullYear() + "-" +
      pad(d.getUTCMonth() + 1) + "-" +
      pad(d.getUTCDate()) + " " +
      pad(d.getUTCHours()) + ":" +
      pad(d.getUTCMinutes()) + ":" +
      pad(d.getUTCSeconds())
    );
  }

  function encodePathForHref(relPath) {
    return "/files/" + relPath.split("/").map(encodeURIComponent).join("/");
  }

  function appendHighlighted(parent, text, tokens) {
    if (!tokens.length) {
      parent.appendChild(document.createTextNode(text));
      return;
    }
    const lower = text.toLowerCase();
    const ranges = [];
    for (let i = 0; i < tokens.length; i++) {
      const tok = tokens[i];
      let idx = lower.indexOf(tok);
      while (idx !== -1) {
        ranges.push([idx, idx + tok.length]);
        idx = lower.indexOf(tok, idx + tok.length);
      }
    }
    if (!ranges.length) {
      parent.appendChild(document.createTextNode(text));
      return;
    }
    ranges.sort((a, b) => a[0] - b[0]);
    const merged = [ranges[0]];
    for (let i = 1; i < ranges.length; i++) {
      const prev = merged[merged.length - 1];
      if (ranges[i][0] <= prev[1]) {
        prev[1] = Math.max(prev[1], ranges[i][1]);
      } else {
        merged.push(ranges[i]);
      }
    }
    let cursor = 0;
    for (let i = 0; i < merged.length; i++) {
      const [s, e] = merged[i];
      if (s > cursor) {
        parent.appendChild(document.createTextNode(text.slice(cursor, s)));
      }
      const m = document.createElement("mark");
      m.textContent = text.slice(s, e);
      parent.appendChild(m);
      cursor = e;
    }
    if (cursor < text.length) {
      parent.appendChild(document.createTextNode(text.slice(cursor)));
    }
  }

  function formatAge(epochSec) {
    if (!epochSec) return "";
    const diff = Math.max(0, Math.floor(Date.now() / 1000) - epochSec);
    if (diff < 60) return `${diff}s ago`;
    if (diff < 3600) return `${Math.floor(diff / 60)}m ago`;
    if (diff < 86400) return `${Math.floor(diff / 3600)}h ago`;
    return `${Math.floor(diff / 86400)}d ago`;
  }

  function isSubsequence(haystack, needle) {
    let hi = 0;
    const hlen = haystack.length;
    const nlen = needle.length;
    for (let ni = 0; ni < nlen; ni++) {
      const ch = needle.charCodeAt(ni);
      while (hi < hlen && haystack.charCodeAt(hi) !== ch) hi++;
      if (hi === hlen) return false;
      hi++;
    }
    return true;
  }

  function filterEntries() {
    const tokens = state.tokens;
    if (!tokens.length) return state.entries;
    const scored = [];
    const all = state.entries;
    const tlen = tokens.length;

    outer: for (let i = 0; i < all.length; i++) {
      const item = all[i];
      const p = item.pathLower;
      const b = item.baseLower;
      let score = 0;
      for (let j = 0; j < tlen; j++) {
        const tok = tokens[j];
        const bi = b.indexOf(tok);
        if (bi === 0) {
          score += 100;
        } else if (bi !== -1) {
          score += 60;
        } else if (p.indexOf(tok) !== -1) {
          score += 30;
        } else if (tok.length >= 2 && isSubsequence(p, tok)) {
          score += 10;
        } else {
          continue outer;
        }
      }
      scored.push({ item, score });
    }

    scored.sort((a, b) => b.score - a.score || b.item.mtime - a.item.mtime);
    return scored.map((s) => s.item);
  }

  function renderRecentStrip() {
    if (!elRecent) return;
    if (state.tokens.length > 0 || state.entries.length === 0) {
      elRecent.hidden = true;
      return;
    }
    const top = state.entries
      .slice()
      .sort((a, b) => b.mtime - a.mtime)
      .slice(0, 5);
    elRecent.textContent = "";
    const label = document.createElement("span");
    label.className = "recent-label";
    label.textContent = "Recent";
    elRecent.appendChild(label);

    for (let i = 0; i < top.length; i++) {
      const e = top[i];
      const a = document.createElement("a");
      a.className = "recent-pill";
      a.href = encodePathForHref(e.path);
      a.title = e.path;

      const name = document.createElement("span");
      name.className = "recent-pill-name";
      const parts = e.path.split("/");
      name.textContent = parts.length > 1
        ? parts[0] + "/…/" + parts[parts.length - 1]
        : e.path;

      const age = document.createElement("span");
      age.className = "recent-pill-age";
      age.textContent = formatAge(e.mtime);

      a.appendChild(name);
      a.appendChild(age);
      elRecent.appendChild(a);
    }
    elRecent.hidden = false;
  }

  function sortFiles(list) {
    const mode = state.config.sort || "path_asc";
    if (mode === "mtime_desc") {
      list.sort((a, b) => b.mtime - a.mtime || (a.pathLower < b.pathLower ? -1 : 1));
    } else if (mode === "size_desc") {
      list.sort((a, b) => b.size - a.size || (a.pathLower < b.pathLower ? -1 : 1));
    } else {
      list.sort((a, b) => (a.pathLower < b.pathLower ? -1 : a.pathLower > b.pathLower ? 1 : 0));
    }
    return list;
  }

  // Build controlled-depth tree up to maxDepth (0 = flat).
  // Files deeper than maxDepth are placed as flat relative entries under their level-maxDepth folder.
  function buildTree(entries, maxDepth) {
    const root = {
      name: "",
      fullPath: "",
      depth: 0,
      folders: new Map(),
      files: [],
      totalCount: 0,
      latestMtime: 0,
    };

    for (let i = 0; i < entries.length; i++) {
      const e = entries[i];
      root.totalCount++;
      if (e.mtime > root.latestMtime) root.latestMtime = e.mtime;

      if (maxDepth === 0) {
        root.files.push({ entry: e, displayPath: e.path });
        continue;
      }

      const parts = e.path.split("/");
      const dirDepth = Math.min(parts.length - 1, maxDepth);
      let node = root;
      let accPath = "";

      for (let d = 0; d < dirDepth; d++) {
        const seg = parts[d];
        accPath = accPath ? accPath + "/" + seg : seg;
        let child = node.folders.get(seg);
        if (!child) {
          child = {
            name: seg,
            fullPath: accPath,
            depth: d + 1,
            folders: new Map(),
            files: [],
            totalCount: 0,
            latestMtime: 0,
          };
          node.folders.set(seg, child);
        }
        child.totalCount++;
        if (e.mtime > child.latestMtime) child.latestMtime = e.mtime;
        node = child;
      }

      const displayPath = dirDepth > 0 ? parts.slice(dirDepth).join("/") : e.path;
      node.files.push({ entry: e, displayPath });
    }

    return root;
  }

  function isDirCollapsed(fullPath) {
    if (state.tokens.length > 0 && state.searchTouched.has(fullPath)) {
      return state.searchCollapsed.has(fullPath);
    }
    if (state.sessionTouched.has(fullPath)) {
      return state.sessionCollapsed.has(fullPath);
    }
    return state.persistedCollapsed.has(fullPath);
  }

  function renderFileRow(item, indentLevel) {
    const row = document.createElement("div");
    row.className = `file-row indent-${Math.min(indentLevel, 3)}`;

    const rawHref = encodePathForHref(item.entry.path);
    const viewHref = "/view/" + item.entry.path.split("/").map(encodeURIComponent).join("/");

    const linkWrap = document.createElement("div");
    linkWrap.className = "file-link-wrap";

    const fileIcon = document.createElement("span");
    fileIcon.className = "file-icon";
    fileIcon.textContent = "📄";

    const a = document.createElement("a");
    a.className = "file-link";
    a.href = viewHref;
    a.title = item.entry.path;
    appendHighlighted(a, item.displayPath, state.tokens);

    linkWrap.appendChild(fileIcon);
    linkWrap.appendChild(a);

    const actions = document.createElement("span");
    actions.className = "file-actions";

    const aiBtn = document.createElement("button");
    aiBtn.type = "button";
    aiBtn.className = "btn-ai-mini";
    aiBtn.textContent = "AI";
    aiBtn.title = "用右侧 AI 速读助手分析此 HTML";
    aiBtn.addEventListener("click", (ev) => {
      ev.stopPropagation();
      if (window.WorkspaceAssistant) {
        window.WorkspaceAssistant.openForHtml(item.entry.path, true);
      }
    });

    const copyBtn = document.createElement("button");
    copyBtn.type = "button";
    copyBtn.className = "row-act";
    copyBtn.textContent = "Copy";
    copyBtn.title = "Copy relative path";
    copyBtn.addEventListener("click", (ev) => {
      ev.stopPropagation();
      if (navigator.clipboard && navigator.clipboard.writeText) {
        navigator.clipboard.writeText(item.entry.path).then(() => {
          copyBtn.textContent = "Copied";
          setTimeout(() => { copyBtn.textContent = "Copy"; }, 900);
        });
      }
    });

    const extLink = document.createElement("a");
    extLink.className = "row-act";
    extLink.href = rawHref;
    extLink.target = "_blank";
    extLink.rel = "noopener";
    extLink.textContent = "↗";
    extLink.title = "Open raw HTML in new tab";

    actions.appendChild(aiBtn);
    actions.appendChild(copyBtn);
    actions.appendChild(extLink);

    const mtime = document.createElement("span");
    mtime.className = "file-mtime";
    mtime.textContent = formatTime(item.entry.mtime);

    const size = document.createElement("span");
    size.className = "file-size";
    size.textContent = formatSize(item.entry.size);

    row.appendChild(linkWrap);
    row.appendChild(actions);
    row.appendChild(mtime);
    row.appendChild(size);
    return row;
  }

  function renderFileListChunked(files, indentLevel) {
    const container = document.createElement("div");
    container.className = "file-list";

    const sorted = files.slice();
    const mode = state.config.sort || "path_asc";
    if (mode === "mtime_desc") {
      sorted.sort((a, b) => b.entry.mtime - a.entry.mtime || (a.displayPath < b.displayPath ? -1 : 1));
    } else if (mode === "size_desc") {
      sorted.sort((a, b) => b.entry.size - a.entry.size || (a.displayPath < b.displayPath ? -1 : 1));
    } else {
      sorted.sort((a, b) => (a.entry.pathLower < b.entry.pathLower ? -1 : 1));
    }

    let rendered = 0;

    function appendChunk(limit) {
      const frag = document.createDocumentFragment();
      const end = Math.min(rendered + limit, sorted.length);
      for (; rendered < end; rendered++) {
        frag.appendChild(renderFileRow(sorted[rendered], indentLevel));
      }
      container.appendChild(frag);
    }

    appendChunk(PAGE_CHUNK);

    if (rendered < sorted.length) {
      const moreRow = document.createElement("div");
      moreRow.className = "load-more-row";

      const btnMore = document.createElement("button");
      btnMore.type = "button";
      btnMore.className = "btn btn-ghost";

      const btnAll = document.createElement("button");
      btnAll.type = "button";
      btnAll.className = "btn btn-ghost";
      btnAll.textContent = `Show all (${sorted.length})`;

      function updateBtnText() {
        const rem = sorted.length - rendered;
        if (rem <= 0) {
          moreRow.remove();
        } else {
          btnMore.textContent = `Show ${Math.min(PAGE_CHUNK, rem)} more (${rem} remaining)`;
        }
      }

      btnMore.addEventListener("click", () => {
        moreRow.remove();
        appendChunk(PAGE_CHUNK);
        if (rendered < sorted.length) {
          updateBtnText();
          container.appendChild(moreRow);
        }
      });

      btnAll.addEventListener("click", () => {
        moreRow.remove();
        appendChunk(sorted.length - rendered);
      });

      updateBtnText();
      moreRow.appendChild(btnMore);
      moreRow.appendChild(btnAll);
      container.appendChild(moreRow);
    }

    return container;
  }

  function renderFolderNode(node) {
    const wrap = document.createElement("div");
    wrap.className = "folder-node";

    const collapsed = isDirCollapsed(node.fullPath);
    const isPinned = state.persistedCollapsed.has(node.fullPath);

    const header = document.createElement("div");
    header.className = `folder-header depth-${Math.min(node.depth, 3)}`;

    const left = document.createElement("div");
    left.className = "folder-left";

    const chevron = document.createElement("span");
    chevron.className = "chevron";
    chevron.textContent = collapsed ? "▸" : "▾";

    const folderIcon = document.createElement("span");
    folderIcon.className = "folder-icon";
    folderIcon.textContent = collapsed ? "📁" : "📂";

    const nameEl = document.createElement("span");
    nameEl.className = "folder-name";
    nameEl.title = node.fullPath;
    appendHighlighted(nameEl, node.name + "/", state.tokens);

    const isSearching = state.tokens.length > 0;
    const countEl = document.createElement("span");
    countEl.className = isSearching ? "count-pill search-hit" : "count-pill";
    countEl.textContent = isSearching ? `${node.totalCount} matched` : String(node.totalCount);

    left.appendChild(chevron);
    left.appendChild(folderIcon);
    left.appendChild(nameEl);
    left.appendChild(countEl);

    let collapsedTag = null;
    if (isSearching && collapsed) {
      collapsedTag = document.createElement("span");
      collapsedTag.className = "collapsed-hit-tag";
      collapsedTag.textContent = "已折叠 · 点击展开";
      left.appendChild(collapsedTag);
    }

    const right = document.createElement("div");
    right.className = "folder-right";

    const mtimeEl = document.createElement("span");
    mtimeEl.className = "folder-mtime";
    mtimeEl.textContent = formatTime(node.latestMtime);

    const pinBtn = document.createElement("button");
    pinBtn.type = "button";
    pinBtn.className = isPinned ? "icon-btn pinned" : "icon-btn";
    pinBtn.textContent = isPinned ? "Default: Collapsed" : "Collapse by default";
    pinBtn.title = "Persist default collapsed state on the backend server";
    pinBtn.addEventListener("click", (ev) => {
      ev.stopPropagation();
      toggleDefaultCollapsed(node.fullPath, !isPinned);
    });

    const ignoreBtn = document.createElement("button");
    ignoreBtn.type = "button";
    ignoreBtn.className = "icon-btn danger";
    ignoreBtn.textContent = "Ignore";
    ignoreBtn.title = `Add "${node.fullPath}/" to .viewerignore`;
    ignoreBtn.addEventListener("click", (ev) => {
      ev.stopPropagation();
      quickIgnoreDir(node.fullPath);
    });

    right.appendChild(mtimeEl);
    right.appendChild(pinBtn);
    right.appendChild(ignoreBtn);

    header.appendChild(left);
    header.appendChild(right);
    wrap.appendChild(header);

    let bodyEl = null;

    function mountBody() {
      bodyEl = document.createElement("div");
      bodyEl.className = "folder-children";

      const subFolders = Array.from(node.folders.values());
      const mode = state.config.sort || "path_asc";
      if (mode === "mtime_desc") {
        subFolders.sort((a, b) => b.latestMtime - a.latestMtime || a.name.localeCompare(b.name));
      } else {
        subFolders.sort((a, b) => a.name.localeCompare(b.name));
      }

      for (let i = 0; i < subFolders.length; i++) {
        bodyEl.appendChild(renderFolderNode(subFolders[i]));
      }
      if (node.files.length > 0) {
        bodyEl.appendChild(renderFileListChunked(node.files, node.depth));
      }
      wrap.appendChild(bodyEl);
    }

    if (!collapsed) {
      mountBody();
    }

    header.addEventListener("mouseenter", () => {
      scheduleDirHoverCard(header, node);
    });
    header.addEventListener("mouseleave", hideDirHoverCard);

    header.addEventListener("click", () => {
      hideDirHoverCard();
      const currentlyCollapsed = bodyEl === null;
      if (state.tokens.length === 0) {
        state.sessionTouched.add(node.fullPath);
        if (currentlyCollapsed) {
          state.sessionCollapsed.delete(node.fullPath);
        } else {
          state.sessionCollapsed.add(node.fullPath);
        }
      } else {
        state.searchTouched.add(node.fullPath);
        if (currentlyCollapsed) {
          state.searchCollapsed.delete(node.fullPath);
        } else {
          state.searchCollapsed.add(node.fullPath);
        }
      }
      if (currentlyCollapsed) {
        chevron.textContent = "▾";
        folderIcon.textContent = "📂";
        if (collapsedTag) {
          collapsedTag.remove();
          collapsedTag = null;
        }
        mountBody();
      } else {
        chevron.textContent = "▸";
        folderIcon.textContent = "📁";
        bodyEl.remove();
        bodyEl = null;
        if (state.tokens.length > 0 && !collapsedTag) {
          collapsedTag = document.createElement("span");
          collapsedTag.className = "collapsed-hit-tag";
          collapsedTag.textContent = "已折叠 · 点击展开";
          left.appendChild(collapsedTag);
        }
      }
    });

    return wrap;
  }

  function renderTree() {
    const t0 = performance.now();
    state.kbIndex = -1;
    renderRecentStrip();
    const filtered = filterEntries();
    const maxDepth = Number(state.config.max_tree_depth ?? 2);

    if (state.tokens.length > 0) {
      elSearchStats.textContent = `${filtered.length} / ${state.entries.length}`;
    } else {
      elSearchStats.textContent = "";
    }

    elTree.textContent = "";

    if (filtered.length === 0) {
      const empty = document.createElement("div");
      empty.className = "empty-state";
      empty.textContent = state.entries.length === 0
        ? (state.meta && state.meta.scanning ? "Scanning workspace..." : "No HTML files found.")
        : "No matching HTML files.";
      elTree.appendChild(empty);
      return;
    }

    const tree = buildTree(filtered, maxDepth);
    const frag = document.createDocumentFragment();

    if (tree.files.length > 0) {
      frag.appendChild(renderFileListChunked(tree.files, 0));
    }

    const topFolders = Array.from(tree.folders.values());
    const mode = state.config.sort || "path_asc";
    if (mode === "mtime_desc") {
      topFolders.sort((a, b) => b.latestMtime - a.latestMtime || a.name.localeCompare(b.name));
    } else {
      topFolders.sort((a, b) => a.name.localeCompare(b.name));
    }

    for (let i = 0; i < topFolders.length; i++) {
      frag.appendChild(renderFolderNode(topFolders[i]));
    }

    elTree.appendChild(frag);
    const dt = (performance.now() - t0).toFixed(1);
    if (state.tokens.length > 0) {
      elSearchStats.textContent = `${filtered.length} / ${state.entries.length} (${dt}ms)`;
    }
  }

  function scheduleRender() {
    if (state.rafId !== null) return;
    state.rafId = requestAnimationFrame(() => {
      state.rafId = null;
      renderTree();
    });
  }

  function updateHeader() {
    const m = state.meta;
    if (!m) return;
    const scannedStr = m.scanned_at_ms ? formatTime(Math.floor(m.scanned_at_ms / 1000)) + " UTC" : "pending";
    elMeta.textContent =
      `root=${m.root} · listen=${m.host}:${m.port} · files=${m.total_files} · scan=${m.scan_duration_ms}ms · updated=${scannedStr}`;

    if (m.scanning) {
      elScanBadge.textContent = "Scanning...";
      elScanBadge.className = "badge scanning";
      schedulePollWhileScanning();
    } else {
      elScanBadge.textContent = `${m.total_files} files (${m.scan_duration_ms}ms)`;
      elScanBadge.className = "badge";
    }
  }

  function schedulePollWhileScanning() {
    if (state.pollTimer) return;
    state.pollTimer = setTimeout(async () => {
      state.pollTimer = null;
      await fetchIndex(true);
    }, 600);
  }

  async function fetchIndex(silent) {
    try {
      const headers = {};
      if (state.etag) headers["If-None-Match"] = state.etag;
      const resp = await fetch("/api/index", { headers });
      if (resp.status === 304) {
        if (state.meta && state.meta.scanning) schedulePollWhileScanning();
        return;
      }
      if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
      state.etag = resp.headers.get("ETag");
      const data = await resp.json();

      state.meta = data;
      state.entries = data.files.map((row) => {
        const path = row[0];
        const pathLower = path.toLowerCase();
        const slash = pathLower.lastIndexOf("/");
        return {
          path,
          pathLower,
          baseLower: slash === -1 ? pathLower : pathLower.slice(slash + 1),
          size: row[1],
          mtime: row[2],
        };
      });
      state.config = data.config || { collapsed_dirs: [], max_tree_depth: 2, sort: "path_asc" };
      state.persistedCollapsed = new Set(state.config.collapsed_dirs || []);

      elDepth.value = String(state.config.max_tree_depth ?? 2);
      elSort.value = state.config.sort || "path_asc";

      // Only overwrite textarea when user is not actively editing it
      if (document.activeElement !== elIgnoreText) {
        elIgnoreText.value = data.ignore_text || "";
      }
      const ruleCount = (data.ignore_text || "")
        .split("\n")
        .filter((l) => l.trim() && !l.trim().startsWith("#")).length;
      elIgnoreStatus.textContent = `${ruleCount} active rules`;

      updateHeader();
      renderTree();
    } catch (err) {
      if (!silent) {
        elTree.innerHTML = "";
        const div = document.createElement("div");
        div.className = "empty-state";
        div.textContent = `Failed to load index: ${err.message}`;
        elTree.appendChild(div);
      }
    }
  }

  async function persistConfig(patch) {
    const resp = await fetch("/api/config", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(patch),
    });
    if (!resp.ok) return;
    const updated = await resp.json();
    state.config = updated;
    state.persistedCollapsed = new Set(updated.collapsed_dirs || []);
    state.etag = null;
  }

  async function toggleDefaultCollapsed(dirPath, shouldCollapse) {
    if (shouldCollapse) {
      state.persistedCollapsed.add(dirPath);
      state.sessionCollapsed.add(dirPath);
    } else {
      state.persistedCollapsed.delete(dirPath);
      state.sessionCollapsed.delete(dirPath);
    }
    state.sessionTouched.delete(dirPath);
    renderTree();
    await persistConfig({ toggle_dir: dirPath, collapsed: shouldCollapse });
  }

  async function quickIgnoreDir(dirPath) {
    const rule = dirPath + "/";
    const resp = await fetch("/api/ignore", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ ignore: "", append_rule: rule }),
    });
    if (resp.ok) {
      const res = await resp.json();
      elIgnoreText.value = res.ignore_text || "";
      elIgnoreToast.textContent = `Ignored ${rule} (${res.remaining_files} files remaining)`;
      state.etag = null;
      await fetchIndex(true);
    }
  }

  // Event bindings
  elSearch.addEventListener("input", () => {
    const raw = elSearch.value.trim().toLowerCase();
    state.query = raw;
    state.tokens = raw ? raw.split(/\s+/).filter(Boolean) : [];
    state.searchTouched.clear();
    state.searchCollapsed.clear();
    scheduleRender();
  });

  function moveKbCursor(delta) {
    const rows = elTree.querySelectorAll(".file-row");
    if (!rows.length) return;
    if (state.kbIndex >= 0 && state.kbIndex < rows.length) {
      rows[state.kbIndex].classList.remove("kb-active");
    }
    state.kbIndex = state.kbIndex < 0
      ? (delta > 0 ? 0 : rows.length - 1)
      : (state.kbIndex + delta + rows.length) % rows.length;
    const active = rows[state.kbIndex];
    active.classList.add("kb-active");
    active.scrollIntoView({ block: "nearest" });
  }

  document.addEventListener("keydown", (ev) => {
    const inTextarea = document.activeElement && document.activeElement.tagName === "TEXTAREA";
    const inOtherInput = document.activeElement &&
      document.activeElement.tagName === "INPUT" &&
      document.activeElement !== elSearch;

    if (ev.key === "/" && document.activeElement !== elSearch && !inOtherInput && !inTextarea) {
      ev.preventDefault();
      elSearch.focus();
      elSearch.select();
    } else if (ev.key === "Escape" && (document.activeElement === elSearch || state.kbIndex >= 0)) {
      if (elSearch.value) {
        elSearch.value = "";
        state.query = "";
        state.tokens = [];
        state.searchTouched.clear();
        state.searchCollapsed.clear();
        scheduleRender();
      }
      state.kbIndex = -1;
      elSearch.blur();
    } else if ((ev.key === "ArrowDown" || ev.key === "ArrowUp") && !inTextarea && !inOtherInput) {
      ev.preventDefault();
      moveKbCursor(ev.key === "ArrowDown" ? 1 : -1);
    } else if (ev.key === "Enter" && state.kbIndex >= 0 && !inTextarea && !inOtherInput) {
      const rows = elTree.querySelectorAll(".file-row");
      const active = rows[state.kbIndex];
      const link = active && active.querySelector(".file-link");
      if (link) {
        ev.preventDefault();
        if (ev.ctrlKey || ev.metaKey) {
          window.open(link.href, "_blank", "noopener");
        } else {
          window.location.href = link.href;
        }
      }
    }
  });

  elDepth.addEventListener("change", async () => {
    const depth = Number(elDepth.value);
    state.config.max_tree_depth = depth;
    renderTree();
    await persistConfig({ max_tree_depth: depth });
  });

  elSort.addEventListener("change", async () => {
    const sort = elSort.value;
    state.config.sort = sort;
    renderTree();
    await persistConfig({ sort });
  });

  document.getElementById("expandAllBtn").addEventListener("click", () => {
    const maxDepth = Number(state.config.max_tree_depth ?? 2);
    const source = state.tokens.length > 0 ? filterEntries() : state.entries;
    const tree = buildTree(source, maxDepth);
    function visit(node) {
      for (const child of node.folders.values()) {
        if (state.tokens.length > 0) {
          state.searchTouched.add(child.fullPath);
          state.searchCollapsed.delete(child.fullPath);
        } else {
          state.sessionTouched.add(child.fullPath);
          state.sessionCollapsed.delete(child.fullPath);
        }
        visit(child);
      }
    }
    visit(tree);
    renderTree();
  });

  document.getElementById("collapseAllBtn").addEventListener("click", () => {
    const maxDepth = Number(state.config.max_tree_depth ?? 2);
    const source = state.tokens.length > 0 ? filterEntries() : state.entries;
    const tree = buildTree(source, maxDepth);
    function visit(node) {
      for (const child of node.folders.values()) {
        if (state.tokens.length > 0) {
          state.searchTouched.add(child.fullPath);
          state.searchCollapsed.add(child.fullPath);
        } else {
          state.sessionTouched.add(child.fullPath);
          state.sessionCollapsed.add(child.fullPath);
        }
        visit(child);
      }
    }
    visit(tree);
    renderTree();
  });

  document.getElementById("manualForm").addEventListener("submit", (ev) => {
    ev.preventDefault();
    const raw = document.getElementById("manualPath").value.trim();
    if (!raw) return;
    const normalized = raw.replace(/^\/+/, "");
    window.location.href = encodePathForHref(normalized);
  });

  document.getElementById("ignoreForm").addEventListener("submit", async (ev) => {
    ev.preventDefault();
    elIgnoreToast.textContent = "Saving...";
    const resp = await fetch("/api/ignore", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ ignore: elIgnoreText.value }),
    });
    if (resp.ok) {
      const res = await resp.json();
      elIgnoreToast.textContent = `Saved! ${res.remaining_files} files visible, rescanning in background...`;
      state.etag = null;
      await fetchIndex(true);
    } else {
      elIgnoreToast.textContent = "Failed to save .viewerignore";
    }
  });

  elRescanBtn.addEventListener("click", async () => {
    await fetch("/api/rescan", { method: "POST" });
    state.etag = null;
    schedulePollWhileScanning();
    await fetchIndex(true);
  });

  document.getElementById("fullRescanBtn").addEventListener("click", async () => {
    await fetch("/api/rescan?full=1", { method: "POST" });
    state.etag = null;
    schedulePollWhileScanning();
    await fetchIndex(true);
  });

  async function fetchSummaries() {
    try {
      const resp = await fetch("/api/summaries", { cache: "no-store" });
      if (!resp.ok) return;
      const data = await resp.json();
      const next = data.summaries || {};
      const prevCount = Object.keys(state.dirSummaries).length;
      const nextCount = Object.keys(next).length;
      state.dirSummaries = next;
      if (nextCount !== prevCount && state.entries.length > 0) {
        renderTree();
      }
      if (data.running && !state.summaryTimer) {
        state.summaryTimer = setTimeout(() => {
          state.summaryTimer = null;
          fetchSummaries();
        }, 5000);
      }
    } catch (_err) {
      // Ignore transient summary errors
    }
  }

  // Expose test hooks for automated frontend verification
  window.__WHV_TEST__ = {
    state,
    filterEntries,
    buildTree,
    isDirCollapsed,
    renderTree,
  };

  // Initial load + gentle zero-bandwidth ETag auto-sync while tab is visible
  if (!window.__WHV_DISABLE_AUTOBOOT__) {
    fetchIndex(false);
    fetchSummaries();
    setInterval(() => {
      if (!document.hidden && !state.pollTimer) {
        fetchIndex(true);
      }
    }, 30000);
  }
})();
