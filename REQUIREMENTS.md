# Requirements Summary

## 1. Performance & Navigation
- **Rust Backend**: Fast parallel Linux `openat`/`getdents64` scanner with cold-subtree `mtime` cache (`~6–8 ms` incremental scan, `<15 MB` RAM) and instant startup from disk snapshot cache.
- **Visual Collapsible Tree**: Default 2-level tree (Flat / 1 / 2 / 3) with vertical/horizontal branch rails, backend-persisted default-collapsed directories, full search matching files inside collapsed folders while preserving collapsed state, and atomic `.viewerignore` editing (expanded by default).

## 2. Async Cached L1/L2 Directory Summaries
- Asynchronously summarize every Level-1 and Level-2 directory containing HTML files and cache results on disk (`dir_summaries.json`).
- **Style**: At most **2 sentences** per directory, zero-background understandable, clearly distinguishing sibling projects from each other.
- Injected into Stage 1 AI context and shown in a hover-delayed (`550 ms`) detail card on folder headers.

## 3. Two-Stage Embedded AI Assistant (Fast First Answer + Background Deep Check)
- **Target Persona**: Reader only knows basic computer science fundamentals (no hardware ecosystem, engineering tricks, or domain background). Keep system prompts short and clean.
- **Stage 1 (Instant / Low Effort)**: Direct fast LLM call (`deepseek-flash`, `reasoning_effort: low`) reading the HTML + cached directory summaries for an immediate, short, readable answer.
- **Stage 2 (Background Read-Only Repo Verification)**:
  - Strictly read-only, root-jailed `builtin` backend by default, with optional host DeepSeek Harness (`--stage2-backend dsh`) integration via `--patch` (disabling bash/web/code-exec/subagent plugins) + real-time NDJSON path guardrails + persistent `dsh --session-id` binding.
  - Per-page backend conversation history (`GET /api/agent/history`) restores prior turns and in-flight/completed Stage 2 results on page reopen.

## 4. Security & Portability
- Viewed HTML reports isolated into an opaque `null` origin (`CSP: sandbox allow-scripts; connect-src 'none'; form-action 'none'` + `<iframe sandbox="allow-scripts">`).
- Deterministic output secret redaction (`redact_secrets`) + untrusted-data prompt framing.
- Portable single-binary release package (`scripts/package-release.sh`) with clean Git hygiene.
