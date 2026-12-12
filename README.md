# Workspace HTML Viewer

A high-performance, single-binary Rust read-only HTTP service for browsing HTML reports in a workspace, with an embedded two-stage AI assistant and cached directory summaries.

## Key Features
- **Fast Rust Parallel Scanner & Cache**: Linux `openat`/`getdents64` parallel walker with early `.viewerignore` pruning, disk snapshot cache (`<5 ms` startup), and cold-subtree `mtime` caching (`~6–8 ms` incremental rescans, `<15 MB` RAM).
- **Visual Collapsible Tree**: 2-level collapsible tree by default (Flat / 1 / 2 / 3) with vertical/horizontal branch rails, backend-persisted default-collapsed directories, full search (matching files inside collapsed folders while preserving collapse state), and atomic `.viewerignore` editing.
- **Async Cached L1/L2 Directory Summaries**: Background agent summarizes every L1/L2 directory in 1–2 plain sentences (zero-background friendly, distinguishing sibling projects), caches them in `<state_dir>/dir_summaries.json`, injects them into Stage 1 AI context, and shows them on hover dwell (`550 ms`).
- **Two-Stage Embedded AI Assistant (Right-Side Floating Chatbox)**:
  - **Stage 1 (Instant ~2–3s)**: Direct `deepseek-flash` (`reasoning_effort: low`) call reading the HTML excerpt + cached directory summaries.
  - **Stage 2 (Background Read-Only Repo Verification)**:
    - Defaults to **`--stage2-backend builtin`** (strictly root-jailed Rust read-only tool loop: zero shell, zero writes, zero network, secret denylist).
    - Optional host DeepSeek Harness mode (**`--stage2-backend dsh`** or `auto`): discovers host `dsh` (`--dsh-bin` / `$DSH_BIN` / `$PATH`) without bundling DSH, runs `dsh --profile headless --patch <readonly.yml> --json --permission-mode read-only --approval-policy never` (disabling bash/web/code-exec/subagent plugins at load time) with real-time NDJSON path-boundary guardrails and persistent `dsh --session-id` binding.
  - **Continuous Multi-Turn Chat**: Right-side floating drawer (`1/5–1/4` viewport width, collapsible) on both `/` and `/view/*path`, backed by per-page server history (`GET /api/agent/history`) so closing and reopening a report restores prior turns and in-flight/completed Stage 2 results.

## Environment Requirements (Portable Deployment)

All web assets are embedded inside the single Rust binary (`workspace-html-viewer`). When deploying to another Linux machine:

1. **Required for AI features**:
   - `curl` available in `$PATH` (used for Stage 1 / summary HTTPS calls).
   - `DEEPSEEK_API_KEY` in the environment, or in `$DSH_HOME/.env` / `~/.dsh/.env`. Without an API key, the HTML viewer runs at full speed with AI features gracefully disabled.
2. **Optional (`--stage2-backend dsh`)**: Host DeepSeek Harness (`dsh`) installed in `$PATH` (or `--dsh-bin /path/to/dsh` / `DSH_BIN=...`).
3. **Optional LLM overrides**: `DEEPSEEK_BASE_URL` (default `https://api.deepseek.com`), `DEEPSEEK_MODEL` (default `deepseek-flash`).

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
