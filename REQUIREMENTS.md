# Requirements Summary

## 1. Performance & Navigation (Completed)
- **Rust Backend Rewrite**: Fast parallel Linux `openat`/`getdents64` scanner with cold-subtree `mtime` cache (`~6–8 ms` incremental scan, `<10 MB` RAM) and instant startup from disk snapshot cache.
- **Controlled-Depth Collapsible Tree**: Default 2-level tree (configurable Flat / 1 / 2 / 3), backend-persisted default-collapsed directories (e.g. `precision_testing_open/`), fast `.viewerignore` persistence & instant in-memory application, and instant ranked multi-token frontend search.

## 2. Async Cached L1/L2 Directory Summaries
- Asynchronously summarize every Level-1 and Level-2 directory containing HTML files and cache results on disk (`dir_summaries.json`).
- **Style**: At most **2 sentences** per directory, zero-background understandable, clearly distinguishing sibling projects from each other.
- Displayed subtly in the directory tree and injected into Stage 1 AI context.

## 3. Two-Stage Embedded AI Assistant (Fast First Answer + Background Deep Check)
- **Target Persona**: Reader only knows basic computer science fundamentals (no hardware ecosystem, engineering tricks, or domain background). Keep system prompts short and clean.
- **Stage 1 (Instant / Low Effort)**: Direct fast LLM call (`deepseek-flash`, `reasoning_effort: low`) reading the HTML + cached directory tree summaries to return a short, readable immediate answer (~2s).
- **Stage 2 (Background On-Demand Repo Scan & Correction)**:
  - Anchored to the **host environment's DeepSeek Harness (`dsh`)** without bundling DSH in this repo (`--dsh-bin` / `DSH_BIN` / `$PATH`), with automatic fallback to a built-in read-only Rust tool loop if `dsh` is unavailable.
  - Inspects the HTML's directory first and expands to related repo files on demand to verify/correct/supplement Stage 1.
  - Runs quietly in the background (progress kept unobtrusive while the user reads Stage 1).

## 4. Right-Side Floating Chatbox UI
- Floating launcher button on the right side of the page (available both on `/` index and `/view/*` HTML report viewer).
- Expands into a customer-support-style floating chat drawer occupying **1/4 to 1/5 of viewport width**, retractable back to the button.
- Supports **continuous multi-turn conversations** with persistent session binding (`conversation_id` ↔ `dsh --session-id`).

## 5. Portability & Git Hygiene
- Clean Git history and `.gitignore`.
- Portable single-binary release package (`scripts/package-release.sh`) with documented runtime environment requirements (`DEEPSEEK_API_KEY` or `~/.dsh/.env`, optional host `dsh` CLI).
