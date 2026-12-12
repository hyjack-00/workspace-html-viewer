# Workspace HTML Viewer

A high-performance, single-binary Rust read-only HTTP service for browsing HTML reports under `/workspace`, with an embedded two-stage AI assistant and cached directory summaries.

## Key Features
- **Fast Rust Parallel Scanner & Cache**: Linux `openat`/`getdents64` parallel walker with early `.viewerignore` pruning, disk snapshot cache (`<5 ms` startup), and cold-subtree `mtime` caching (`~6–8 ms` incremental rescans, `<10 MB` RAM).
- **Controlled-Depth Collapsible Tree**: 2-level collapsible tree by default (Flat / 1 / 2 / 3), backend-persisted default-collapsed directories (e.g. `precision_testing_open/`), instant multi-token search, and atomic `.viewerignore` editing.
- **Async Cached L1/L2 Directory Summaries**: Background agent summarizes every L1/L2 directory in 1–2 plain Chinese sentences (zero-background friendly, distinguishing sibling projects) and caches them in `<state_dir>/dir_summaries.json`.
- **Two-Stage Embedded AI Assistant (Right-Side Floating Chatbox)**:
  - **Stage 1 (Instant ~2s)**: Direct `deepseek-flash` (`reasoning_effort: low`) call reading the HTML + cached directory summaries.
  - **Stage 2 (Background Repo Scan & Correction)**: Anchored to the host environment's DeepSeek Harness (`dsh headless --json --permission-mode read-only --approval-policy never --session-id <id>`) without bundling DSH in this repo; automatically falls back to a built-in read-only Rust tool loop when `dsh` is not installed.
  - **Continuous Multi-Turn Chat**: Right-side customer-support-style floating drawer (`1/5–1/4` viewport width, collapsible) available on both `/` and `/view/*path`, preserving conversation history and `dsh` session IDs across turns.

## Environment Requirements (Portable Deployment)

All web assets are embedded inside the single Rust binary (`workspace-html-viewer`). When deploying to another machine:

1. **Required for AI features**: Set `DEEPSEEK_API_KEY` in the environment (or have `~/.dsh/.env` with `DEEPSEEK_API_KEY=...`). Without it, the HTML viewer still runs at full speed with AI features gracefully disabled.
2. **Optional (Recommended for Stage 2 deep repo scan)**: Install host DeepSeek Harness (`dsh`) in `$PATH` (or pass `--dsh-bin /path/to/dsh` / `DSH_BIN=...`). If `dsh` is absent, Stage 2 automatically uses the built-in read-only Rust repo reader (`--stage2-backend auto|dsh|builtin`).
3. **Optional LLM overrides**: `DEEPSEEK_BASE_URL` (default `https://api.deepseek.com`), `DEEPSEEK_MODEL` (default `deepseek-flash`).

## Build, Run & Package

```bash
cd /workspace/workspace-html-viewer
cargo build --release
./target/release/workspace-html-viewer --root /workspace --host 127.0.0.1 --port 8001 --scan-interval 60
```

Create a portable release tarball under `dist/`:
```bash
bash scripts/package-release.sh
```

Benchmark scanner:
```bash
./target/release/workspace-html-viewer --root /workspace --benchmark-scan
```

## systemd --user

```bash
mkdir -p ~/.config/systemd/user
cp /workspace/workspace-html-viewer/systemd/workspace-html.service ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now workspace-html.service
systemctl --user status workspace-html.service
```

## Security
- Read-only file serving restricted to allowlisted static suffixes, canonicalized path containment under `--root`, and explicit blocking of `.viewer*` dotfiles.
- Stage 2 `dsh` runs strictly with `--permission-mode read-only --approval-policy never`; built-in fallback blocks `.viewer*`, `.env`, `.git`, secrets, and symlink escapes.
- Strict CSP (`default-src 'self'` on UI, `frame-ancestors 'self'` on `/files/*` for `/view/*` embedding) and `Origin`/`Sec-Fetch-Site` CSRF checks on all mutating endpoints.
