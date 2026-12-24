# pj — Coding Agent Guide

## Project Overview

pj is a local-first Rust coding agent. It provides a web UI (Actix-web) and a CLI with both a Ratatui fullscreen mode and a plain terminal mode, all backed by Ollama (local or Ollama cloud models) for inference and SQLite for chat persistence. Both frontends drive the same shared agent engine and the same database, so a chat can be started in one surface and continued seamlessly in the other.

## Build & Run

```bash
# Build both binaries
cargo build --release

# Web UI (default binary)
cargo run --release --bin pj-web

# CLI default interactive mode
cargo run --release --bin pj

# CLI plain terminal mode
cargo run --release --bin pj -- --plain

# CLI force fullscreen TUI mode
cargo run --release --bin pj -- --tui

# CLI one-shot
cargo run --release --bin pj -- "your question here"

# Lint / typecheck (Rust — cargo check covers this)
cargo check
```

There are no unit tests. `cargo check` is the minimum verification step.

Agent workflow note: after every code change, run `cargo check`, `cargo clippy`, and `cargo build --release` so linting, compilation, and user-testable binaries are all covered before handoff.

## Architecture

```
src/
  main.rs   — pj-web binary: Actix-web server, REST API, serves static UI
  cli.rs    — pj binary: Ratatui TUI, plain terminal mode, one-shot CLI mode
  lib.rs    — Shared: DB (SQLite via r2d2), Ollama API client, prompts, tool enforcement, types
  tools.rs  — Tool definitions, execution, text-based tool call parsing
static/     — Web UI frontend (HTML/JS/CSS)
  fonts/    — Bundled web fonts including local CJK coverage
  vendor/   — Vendored marked.js + KaTeX for offline markdown/LaTeX rendering in chat messages
prompts/    — Hot-reloadable prompt files (coding_system_prompt.txt read per turn; built-in fallback in lib.rs)
data/       — SQLite database (chat.db)
```

### Two binaries, one lib

- **pj-web** (`main.rs`): HTTP server on configurable PORT. Endpoints:
  - `POST /api/chat` — streaming generate (basic, no tools)
  - `POST /api/chat/tools` — chat with tool support
  - `POST /api/chat/tools/confirm` — approve/deny pending tools for a chat (`{chat_id, approved}`)
  - `GET /api/chats/{id}/pending-tools` — fetch a chat's pending tool calls (used to show approval prompts initiated from another surface)
  - `PUT /api/chats/{id}/workdir` — set the chat's project directory (`{workdir: "/abs/path"}` or null); must be an existing absolute path
  - `GET /api/model` — current in-memory model
  - `GET /api/models` — current model plus available Ollama models
  - `PUT /api/model` — change in-memory model (`{model: "..."}`)
  - `GET /api/config` — non-secret runtime config (`thinking_timer` mode and web/terminal flags, current model, restart-required reasons, restarting flag, last restart error)
  - `POST /api/restart` — rebuild with `cargo build --release` in the background and restart the server (systemd user unit when running under systemd, otherwise delayed self-reexec); returns `202`
  - `GET /api/events` — server-sent events for chat change sync
  - `GET /health` — `{"status":"ok","model":...}` for readiness and active-model display
  - `POST /api/write-file` — direct web save helper for code blocks
  - CRUD for chats/messages
- **pj** (`cli.rs`): default interactive mode, plain terminal mode (`--plain`), fullscreen TUI (`--tui`), or one-shot (pass question as args). Shares the same SQLite DB as the web UI. `/restart` rebuilds, asks a running `pj-web` to restart, then re-execs the CLI binary; `/model` switches models.

### Shared agent engine

All tool flows (web and CLI) go through the same engine functions in `lib.rs`:

- `run_chat_turn(pool, url, model, chat_id)` — rebuilds context from the DB, calls the model, persists the assistant reply or tool call, and stores unapproved tool calls in the `pending_tools` table. Returns `TurnOutcome::Reply(text)` or `TurnOutcome::PendingTools(calls)`.
- `resolve_pending_tools(..., approved)` — executes (or declines) a chat's pending tools, persists each result as a `role='tool'` message, deletes the pending row, and immediately runs the next turn when approved. A denial is recorded, posted to the chat as an assistant notice, and ends the turn without calling the model.

Because pending approvals live in the database (not memory), either surface can approve work requested by the other. Chat change events (`ChatChange::Upsert/Activity`) keep both surfaces live. Every turn publishes an `Activity::Idle` event when it finishes with text, so no surface is left showing "thinking".

### Per-chat working directory

Chats have an optional `workdir`. New chats default it to `/tmp`. When set, the engine resolves relative tool paths against it, runs `run_command` inside it, and appends it to the system prompt so the model creates files in the user's project instead of pj's own directory. When unset, behavior falls back to `/tmp`. Absolute paths outside the workdir are still allowed, so the model can look elsewhere when the user points it at another location. Tool execution enforces this in Rust (`execute_tool_with_base`, `normalize_tool_calls_in`); the prompt only tells the model where to put things.

### Config file

`pj.config.json` in the project root (or the path in `PJ_CONFIG`) controls user settings shared by both binaries: `thinking_timer`, `ollama_url`, `database_url`, `model_name`, `model_preset`, and `port`. Matching `MODEL_NAME`, `MODEL_PRESET`, `OLLAMA_URL`, `DATABASE_URL`, and `PORT` environment variables override config values; `thinking_timer` is config-file only. `thinking_timer` takes `off`, `web`, `terminal`, or `both` (default `both`) and enables the live seconds counter beside the “Thinking...” indicator in the web UI and/or terminal surfaces. The web UI reads it through `GET /api/config`.

### Hot reload and restart detection

- Live-reloaded: `thinking_timer`, `ollama_url`, `model_name`/`model_preset` (when no `selected_model` is stored in the DB settings table in the web server/TUI; plain mode refreshes before each turn), and `prompts/coding_system_prompt.txt` (read per turn via `get_coding_system_prompt()`, falling back to the compiled default).
- Startup-only: `port`, `database_url`, `Cargo.toml`/`Cargo.lock`, `src/*.rs`, and the running binary. `ChangeMonitor` in `lib.rs` snapshots sources, binary stamp, and startup config at process start and reports `RestartStatus { required, reasons }` when any differ.
- `pj-web` exposes the status through `GET /api/config`; the frontend polls it every 2s and shows a banner asking for `/restart`. The CLI TUI refreshes `ChangeMonitor` in its loop and renders a banner; plain mode prints a background notice. `/restart` (in either surface) rebuilds with `cargo build --release` and restarts: `pj-web` uses `systemctl --user restart --no-block <unit>` when its cgroup identifies a user service, otherwise a delayed self-reexec; the CLI also POSTs `/api/restart` to a running web server and then `exec`s its own rebuilt binary.
- `rebuild_release()` finds cargo via `CARGO`, `$HOME/.cargo/bin/cargo`, or `PATH` because the systemd user service PATH may not include rustup's bin directory.

### Ollama Integration

- Base URL: `ollama_url` in `pj.config.json` (or `OLLAMA_URL` env var), default `http://localhost:11434`
- Model selection: `resolve_model()` in `lib.rs` checks `MODEL_NAME`, then `MODEL_PRESET`, then `model_name`/`model_preset` in `pj.config.json`, then defaults to the `balanced` preset. Presets: `speed` → `gpt-oss:20b-cloud`, `balanced` → `gpt-oss:120b-cloud`, `quality` → `minimax-m3:cloud`, plus `local-*` presets (`local-speed|local-balanced|local-quality`) for offline qwen2.5 models. A model chosen in any surface is stored in the `settings` table and takes precedence on the next startup.
- Cloud models use the same local Ollama endpoint (Ollama proxies to ollama.com; requires `ollama signin`). The free tier includes gpt-oss:20b/120b-cloud and minimax-m3:cloud; glm/deepseek/qwen3.5/kimi cloud variants require a subscription.
- Web UI basic chat uses `/api/generate` (simple, streaming, no tools)
- Web UI tool chat and CLI use `/api/chat` (non-streaming, with tools)
- `chat_with_ollama()` in `lib.rs` is the shared chat API client; if the model doesn't support tools it auto-retries without them

### Tool System

Tools are defined in `tools.rs`. Available tools: `read_file`, `write_file`, `edit_file`, `run_command`, `glob`, `grep`, `read_directory`.

Tool behavior (enforced in Rust, not just prompted):
- Relative paths are resolved against the chat's workdir (default `/tmp`), so models can edit project files without absolute paths.
- `edit_file` requires a unique `old_string` match (or `replace_all: true`) and errors with guidance on ambiguity.
- `read_file` returns numbered lines and supports `offset`/`limit`.
- `run_command` has a default 120s timeout (`timeout_secs` up to 600), captures stdout+stderr plus exit code, and truncates oversized output.
- All tool outputs are capped (~30KB) to protect the context window.

Two tool detection paths:
1. **Native**: Ollama returns `tool_calls` in the response JSON (for models that support it)
2. **Text fallback**: `parse_tool_calls_from_text()` extracts `<tool_call>` XML tags from response text

Tool execution requires user confirmation in both CLI (y/N prompt) and web UI (confirm endpoint).

Behavioral guarantees should be enforced in Rust wherever practical, not only described in the system prompt. When changing tool behavior, prefer shared checks in `lib.rs`/`tools.rs` over adding more prompt text.

Similarly, no image/vision limitations should be hardcoded in the system prompt — the user may swap in a vision-capable model at any time. Capability checks (e.g. whether the model supports images) belong in code, not in prompt text that would artificially cap a model's abilities.

### Database

SQLite via r2d2 connection pool. Schema:
- `chats` — id, title, created_at, workdir (optional per-chat project directory)
- `messages` — id, chat_id, role, content, created_at, images, tool_calls (JSON for assistant messages that request tools), name (tool name on `role='tool'` rows)
- `pending_tools` — chat_id (PK), tool_calls JSON; one unapproved batch per chat

DB path: `database_url` in `pj.config.json` (or `DATABASE_URL` env var). If unset, both binaries default to the project database at `<project>/data/chat.db` (currently `/home/whiterabbit/CodingStuff/area51/aiMagic/personalJesus/data/chat.db`).

## Code Conventions

- No comments in code unless explicitly asked
- Error handling: propagate with `map_err` and `format!`, never `unwrap()` in production paths (DB pool init is the exception)
- Async: tokio runtime, `tokio::spawn` for background work
- Serialization: serde + serde_json, `#[serde(skip_serializing_if)]` for optional fields
- Configuration: `pj.config.json` with env-var overrides via `setting_from_env_or_config` pattern throughout
- Frontend: vanilla JS in `static/`, no build step
- Documentation hygiene: when code changes behavior, verify `AGENTS.md` and `README.md` still match the current code and update them in the same change when needed

## Known Quirks

- Models that don't support tools (like gemma2) will error on `/api/chat` with tools — the auto-retry handles this
- `OllamaChatMessage.content` uses a custom deserializer to handle `null` from Ollama (models return null content when issuing tool calls)
- The TUI uses crossterm raw mode + alternate screen; panics in the TUI loop will leave the terminal in a broken state (run `reset` to fix)
- `--plain` is the manual fallback when the fullscreen TUI is a poor fit for terminal font/rendering behavior
- Web UI Chinese rendering depends on the bundled local `Noto Sans CJK SC` font in `static/fonts/`; CLI Chinese rendering still depends on terminal font support and may require a terminal restart after font installation
- The tool-enabled flows still support text tool-call fallback for models without native tool support (`<tool_call>` XML tags or a bare JSON tool-call object), so prompt and parser changes can affect both CLI and web
- Both binaries share `lib.rs` — changes to Ollama types affect both
