# Workspace HTML Viewer

A high-performance, single-binary Rust read-only HTTP service for browsing HTML reports in a workspace, with an embedded two-stage AI assistant and cached directory summaries.

## Key Features
- **Fast Rust Parallel Scanner & Cache**: Linux `openat`/`getdents64` parallel walker with early `.viewerignore` pruning, disk snapshot cache (`<5 ms` startup), and cold-subtree `mtime` caching (`~6–8 ms` incremental rescans, `<15 MB` RAM).
- **Visual Collapsible Tree**: 2-level collapsible tree by default (Flat / 1 / 2 / 3) with vertical/horizontal branch rails, backend-persisted default-collapsed directories, full search (matching files inside collapsed folders while preserving collapse state), and atomic `.viewerignore` editing.
- **Async Cached L1/L2 Directory Summaries**: Background agent summarizes every L1/L2 directory in 1–2 plain sentences (zero-background friendly, distinguishing sibling projects), caches them in `<state_dir>/dir_summaries.json`, injects them into Stage 1 AI context, and shows them on hover dwell (`550 ms`).
- **Two-Stage Embedded AI Assistant (Right-Side Floating Chatbox)**:
  - Explicit unified backend selection via **`--assistant-backend <builtin|dsh>`** (applies to Stage 1 fast read, Stage 2 deep check, and L1/L2 directory summaries):
    - **`--assistant-backend builtin` (default)**: Runs entirely on a lightweight built-in Rust loop (~2s Stage 1 + strictly `--root`-jailed read-only Stage 2 with zero shell/write/network tools). On first run without `DEEPSEEK_API_KEY`, detects `~/.dsh/.credentials.yaml` or `~/.dsh/.env` and prompts for explicit user authorization before importing the key to `<state_dir>/auth.env` (`0600`).
    - **`--assistant-backend dsh`**: Delegates Stage 1, Stage 2, and directory summaries entirely to the host environment's `dsh` CLI — **zero `DEEPSEEK_API_KEY` needed by this binary**. Stage 1 & summaries run with all tools disabled (`dsh-fast-notools.patch.yml`); Stage 2 runs with read-only `tool-fs`/`tool-fs-search` only (`dsh-readonly.patch.yml` + `--permission-mode read-only --approval-policy never` + real-time NDJSON path-boundary guardrails + persistent `dsh --session-id`).
  - **Continuous Multi-Turn Chat**: Right-side floating drawer (`1/5–1/4` viewport width, collapsible) on both `/` and `/view/*path`, backed by per-page server history (`GET /api/agent/history`) so closing and reopening a report restores prior turns and in-flight/completed Stage 2 results.

## Environment Requirements (Portable Deployment)

All web assets are embedded inside the single Rust binary (`workspace-html-viewer`). When deploying to another Linux machine:

1. **Option A — Built-in fast & root-jailed mode (`--assistant-backend builtin`, default)**:
   - Requires `curl` in `$PATH` and a `DEEPSEEK_API_KEY`.
   - First-time interactive run automatically detects `~/.dsh/.credentials.yaml` (`refs.DEEPSEEK_API_KEY`) or `~/.dsh/.env` and asks your permission to import it into `<state_dir>/auth.env` (`0600`).
   - For headless/systemd setup: run `./workspace-html-viewer --init-auth` once, pass `--import-dsh-key`, or set `DEEPSEEK_API_KEY` in the environment.
2. **Option B — Host DSH mode (`--assistant-backend dsh`)**:
   - Uses your host environment's already-configured `dsh` CLI (`$DSH_BIN` / `$PATH`) for **all** AI stages (Stage 1, Stage 2, and directory summaries) with **no API key import required**.
3. **Without AI configured**: The HTML viewer runs at full speed with AI features gracefully disabled.
4. **Optional LLM overrides (`builtin` mode)**: `DEEPSEEK_BASE_URL` (default `https://api.deepseek.com`), `DEEPSEEK_MODEL` (default `deepseek-flash`).

## Build, Run & Package

```bash
cargo build --release
./target/release/workspace-html-viewer --root /workspace --host 127.0.0.1 --port 8001 --scan-interval 60
```

Create a portable release tarball under `dist/`:
```bash
bash scripts/package-release.sh
```

Run tests:
```bash
cargo test
node --test tests/frontend_search.test.mjs
```

Benchmark scanner:
```bash
./target/release/workspace-html-viewer --root /workspace --benchmark-scan
```

## Security
- **Browser-Engine HTML Isolation**: Viewed HTML reports under `/files/*` are served with `Content-Security-Policy: sandbox allow-scripts; connect-src 'none'; form-action 'none'; base-uri 'none'; frame-ancestors 'self'`, and `/view/*` frames them with `<iframe sandbox="allow-scripts">` (opaque `null` origin — blocks parent DOM access, API mutations, form submissions, and network exfiltration).
- **Read-Only File & Agent Containment**: Canonicalized path containment under `--root` blocking `.viewer*`, `.git`, `.env*`, `.ssh`, `.aws`, `.dsh`, `*.pem`, `*.key`, `id_rsa*`, `*secret*`, `*credential*`, and symlink escapes; deterministic secret redaction on all AI outputs.
- **CSRF Protection**: `Origin` / `Sec-Fetch-Site` checks plus required `X-WHV-Request: 1` header on browser `POST /api/*` requests.
