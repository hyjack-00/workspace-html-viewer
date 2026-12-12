import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import vm from "node:vm";

function createMockElement(tagName = "div", id = "") {
  const listeners = new Map();
  const children = [];
  const classSet = new Set();
  const el = {
    tagName: tagName.toUpperCase(),
    id,
    value: "",
    textContent: "",
    title: "",
    href: "",
    hidden: false,
    style: {},
    children,
    classList: {
      add(...cls) { cls.forEach((c) => classSet.add(c)); },
      remove(...cls) { cls.forEach((c) => classSet.delete(c)); },
      contains(c) { return classSet.has(c); },
    },
    get className() {
      return Array.from(classSet).join(" ");
    },
    set className(val) {
      classSet.clear();
      String(val || "").split(/\s+/).filter(Boolean).forEach((c) => classSet.add(c));
    },
    set innerHTML(_v) {
      children.length = 0;
    },
    appendChild(child) {
      if (child && child.__isFragment) {
        for (const c of child.children) {
          c.parentNode = el;
          children.push(c);
        }
        child.children.length = 0;
      } else if (child) {
        child.parentNode = el;
        children.push(child);
      }
      return child;
    },
    remove() {
      if (el.parentNode) {
        const idx = el.parentNode.children.indexOf(el);
        if (idx >= 0) el.parentNode.children.splice(idx, 1);
      }
    },
    addEventListener(type, fn) {
      if (!listeners.has(type)) listeners.set(type, []);
      listeners.get(type).push(fn);
    },
    dispatchEvent(type, ev = {}) {
      const fns = listeners.get(type) || [];
      for (const fn of fns) fn({ stopPropagation() {}, preventDefault() {}, ...ev });
    },
    getBoundingClientRect() {
      return { top: 40, bottom: 72, left: 20, right: 320, width: 300, height: 32 };
    },
    querySelectorAll(selector) {
      const cls = selector.startsWith(".") ? selector.slice(1) : null;
      const out = [];
      function walk(node) {
        if (!node || !node.children) return;
        for (const c of node.children) {
          if (cls && c.classList && c.classList.contains(cls)) out.push(c);
          walk(c);
        }
      }
      walk(el);
      return out;
    },
    querySelector(selector) {
      return el.querySelectorAll(selector)[0] || null;
    },
    scrollIntoView() {},
    focus() {},
    select() {},
  };
  return el;
}

function loadAppInSandbox() {
  const byId = new Map();
  const ids = [
    "metaLine", "scanBadge", "searchInput", "searchStats", "depthSelect",
    "sortSelect", "recentStrip", "treeContainer", "ignoreTextarea",
    "ignoreStatus", "ignoreToast", "rescanBtn", "expandAllBtn",
    "collapseAllBtn", "manualForm", "manualPath", "ignoreForm", "fullRescanBtn",
  ];
  for (const id of ids) {
    byId.set(id, createMockElement("div", id));
  }

  const body = createMockElement("body");
  const document = {
    hidden: false,
    activeElement: null,
    body,
    getElementById(id) { return byId.get(id) || createMockElement("div", id); },
    createElement(tag) { return createMockElement(tag); },
    createTextNode(text) { return { nodeType: 3, textContent: String(text), children: [] }; },
    createDocumentFragment() { return { __isFragment: true, children: [], appendChild(c) { this.children.push(c); return c; } }; },
    addEventListener() {},
  };

  const windowObj = {
    __WHV_DISABLE_AUTOBOOT__: true,
    innerWidth: 1440,
    innerHeight: 900,
    location: { href: "http://127.0.0.1:8001/" },
    addEventListener() {},
  };

  const sandbox = {
    window: windowObj,
    document,
    navigator: {},
    performance: { now: () => 0 },
    requestAnimationFrame: (fn) => fn(),
    setTimeout,
    clearTimeout,
    setInterval: () => 0,
    fetch: async () => ({ ok: true, headers: { get: () => null }, json: async () => ({}) }),
    console,
  };

  const appJsPath = path.resolve(path.dirname(new URL(import.meta.url).pathname), "../assets/app.js");
  const code = fs.readFileSync(appJsPath, "utf8");
  vm.runInNewContext(code, sandbox, { filename: "assets/app.js" });
  return { api: windowObj.__WHV_TEST__, byId, body };
}

function makeEntry(relPath, mtime = 1700000000, size = 1024) {
  const pathLower = relPath.toLowerCase();
  const slash = pathLower.lastIndexOf("/");
  return {
    path: relPath,
    pathLower,
    baseLower: slash === -1 ? pathLower : pathLower.slice(slash + 1),
    size,
    mtime,
  };
}

test("search matches files inside a default-collapsed folder and shows it collapsed until clicked", () => {
  const { api, byId } = loadAppInSandbox();
  const { state, filterEntries, buildTree, isDirCollapsed, renderTree } = api;

  state.entries = [
    makeEntry("precision_testing_open/.runs/run_42/deep_bug_report.html"),
    makeEntry("precision_testing_open/docs/overview.html"),
    makeEntry("DynaSim/docs/sim_report.html"),
  ];
  state.config = { collapsed_dirs: ["precision_testing_open"], max_tree_depth: 2, sort: "path_asc" };
  state.persistedCollapsed = new Set(["precision_testing_open"]);
  state.dirSummaries = {
    precision_testing_open: "测试目录摘要（仅悬浮显示）",
    DynaSim: "仿真项目摘要（仅悬浮显示）",
  };

  // Search for a file nested deep inside the collapsed precision_testing_open folder
  state.query = "deep_bug_report";
  state.tokens = ["deep_bug_report"];

  const filtered = filterEntries();
  assert.equal(filtered.length, 1);
  assert.equal(filtered[0].path, "precision_testing_open/.runs/run_42/deep_bug_report.html");

  const tree = buildTree(filtered, 2);
  assert.equal(tree.folders.has("precision_testing_open"), true);
  assert.equal(tree.folders.has("DynaSim"), false);
  assert.equal(tree.folders.get("precision_testing_open").totalCount, 1);

  // Collapsed state MUST be preserved during search
  assert.equal(isDirCollapsed("precision_testing_open"), true);

  renderTree();
  const treeEl = byId.get("treeContainer");
  const folderHeaders = treeEl.querySelectorAll(".folder-header");
  assert.equal(folderHeaders.length, 1);
  assert.equal(treeEl.querySelectorAll(".collapsed-hit-tag").length, 1);
  // Children are NOT mounted while collapsed
  assert.equal(treeEl.querySelectorAll(".file-row").length, 0);
  // Directory summary MUST NOT be rendered inline
  assert.equal(treeEl.querySelectorAll(".dir-summary-line").length, 0);

  // Clicking the collapsed folder expands it and reveals the matched HTML row
  folderHeaders[0].dispatchEvent("click");
  assert.equal(treeEl.querySelectorAll(".file-row").length, 1);
  assert.equal(treeEl.querySelectorAll(".collapsed-hit-tag").length, 0);
});

test("search matches files inside a session-collapsed folder and preserves collapsed state", () => {
  const { api, byId } = loadAppInSandbox();
  const { state, filterEntries, isDirCollapsed, renderTree } = api;

  state.entries = [
    makeEntry("DynaSim/docs/sim_report.html"),
    makeEntry("OpRaptor/docs/paper.html"),
  ];
  state.config = { collapsed_dirs: [], max_tree_depth: 2, sort: "path_asc" };
  state.sessionTouched.add("DynaSim");
  state.sessionCollapsed.add("DynaSim");

  state.query = "sim_report";
  state.tokens = ["sim_report"];

  const filtered = filterEntries();
  assert.equal(filtered.length, 1);
  assert.equal(isDirCollapsed("DynaSim"), true);

  renderTree();
  const treeEl = byId.get("treeContainer");
  assert.equal(treeEl.querySelectorAll(".folder-header").length, 1);
  assert.equal(treeEl.querySelectorAll(".file-row").length, 0);
  assert.equal(treeEl.querySelectorAll(".collapsed-hit-tag").length, 1);
});
