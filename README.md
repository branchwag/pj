# pj

🎵 *Lift up the receiver, I'll make you a believer* 🎵

A local-first Rust coding agent. The web UI and the CLI (fullscreen TUI or plain terminal) drive the same shared agent engine and the same SQLite database, so you can start a task in the browser, approve its tool calls from the terminal, and pick any chat back up in either surface. The web UI shows the active model in a bottom status bar; `GET /health` includes it. Inference runs through Ollama — fully offline with a local model, or via Ollama's cloud tier for bigger coding models. All static assets are bundled locally.

![Demo Screenshot](./pjdemo.png)

## Quick Start

1. **Prerequisites**:
   - [Rust](https://rustup.rs/) (1.85 or newer, required for the 2024 edition)
   - [Ollama](https://ollama.ai/) installed locally

2. **Pull a model** (or use the default via presets):
   ```bash
   ollama pull gpt-oss:120b-cloud
   ```

3. **Configure** (optional):
   `pj.config.json` in the project root holds all settings, so no shell profile
   or environment setup is required:
   ```json
   {
     "thinking_timer": "both",
     "ollama_url": "http://localhost:11434",
     "database_url": "/path/to/pj/data/chat.db",
     "model_preset": "balanced",
     "model_name": "qwen2.5:3b",
     "port": 8080
   }
   ```
   Omit any key to use its default. The checked-in file sets
   `"model_name": "qwen2.5:3b"`; remove it to use the `balanced` preset instead.

4. **Install and run**:
   ```bash
   cargo install --path .
   ```
   This installs `pj` and `pj-web` into Cargo's bin directory (already on
   `PATH` for rustup installations), so both commands work from anywhere
   without adding aliases to `~/.bashrc`. You can also run from the repo with
   `cargo run --release --bin pj-web` and `cargo run --release --bin pj`.

5. **Access the app**:
   Open your browser to [http://localhost:8080](http://localhost:8080)

## Configuration

`pj.config.json` in the project root controls the app (override the path with the
`PJ_CONFIG` environment variable). Every setting is optional. The matching
environment variables `MODEL_NAME`, `MODEL_PRESET`, `OLLAMA_URL`, `DATABASE_URL`,
and `PORT` override the config file when set, which keeps headless/CI overrides
possible without requiring shell configuration; `thinking_timer` is read from
the config file.

- `thinking_timer` — live seconds counter next to “Thinking...”:
  - `"web"` — Web UI only
  - `"terminal"` — terminal app only (TUI, plain mode, and one-shot)
  - `"both"` — Web UI and terminal app (default)
  - `"off"` — hide the timer
- `ollama_url` — Ollama base URL (default `http://localhost:11434`)
- `database_url` — SQLite database path (default `<project>/data/chat.db`)
- `model_name` — exact model to use; takes precedence over `model_preset`
- `model_preset` — `speed`, `balanced` (default), `quality`, or `local-*`
- `port` — web server port (default `8080`)

### Hot reload and `/restart`

pj reloads what it safely can without restarting:

- `thinking_timer`, `ollama_url`, and `model_name`/`model_preset` (when no model has been picked in the UI or CLI) are re-read live from `pj.config.json`.
- `prompts/coding_system_prompt.txt` is read at the start of every turn, so prompt edits apply to the next message. Delete the file to fall back to the built-in prompt.
- Static web assets are served from disk, so a browser refresh picks up UI changes.

Startup-only changes — `port`, `database_url`, `Cargo.toml`/`Cargo.lock`, `src/*.rs`, or a rebuilt binary — cannot be swapped into a running process. Both the web UI and the interactive CLI (TUI and plain mode) detect these changes and show a restart prompt. Type `/restart` in either surface to rebuild with `cargo build --release` and restart pj; the CLI restarts itself and also asks a running `pj-web` server to restart. The web UI shows a banner with the detected reasons and a restarting status.

## Model Presets

pj supports model presets for easy speed/quality tuning. Set `model_preset` in
`pj.config.json` (or the `MODEL_PRESET` environment variable):

| Preset           | Model              | Notes                                              |
|------------------|--------------------|----------------------------------------------------|
| `speed`          | gpt-oss:20b-cloud  | Fast free cloud model with solid tool calling      |
| `balanced`       | gpt-oss:120b-cloud | Strong open coding model, Ollama cloud free tier (default) |
| `quality`        | minimax-m3:cloud   | Agentic cloud model with 1M token context          |
| `local-speed`    | qwen2.5:1.5b       | Local, fully offline, fastest                      |
| `local-balanced` | qwen2.5:3b         | Local, offline, balanced                           |
| `local-quality`  | qwen2.5:7b         | Local, offline, best quality                       |

Cloud models run through your local Ollama (it proxies to ollama.com; run `ollama signin` once). The free tier covers the three cloud presets above.

`model_name` always takes precedence over `model_preset` if both are set. A model picked from the UI or CLI (`/model`) is remembered in the database and is used again on the next startup, taking precedence over both. Environment variables (`MODEL_NAME`, `MODEL_PRESET`, `OLLAMA_URL`, `DATABASE_URL`, `PORT`) override the matching `pj.config.json` value when set.

## CLI Tool

A command-line interface is available for chatting from the terminal. The fullscreen TUI always shows the active model and project directory on a persistent bottom status line. In fullscreen mode, **Shift+~** toggles the chat-history sidebar, **Tab** switches focus between the chat list and the input, **↑/↓** (or PgUp/PgDn, while the input is focused) scroll the conversation, and **/model** opens a model dropdown. Multi-line paste is supported in the input via bracketed paste, with control characters stripped. The web UI also lets you click the bottom model dropdown; typing **/model** opens it.

Each chat has a project directory, defaulting to `/tmp` (you can change it from the web UI). Relative tool paths resolve against it and shell commands run there, but the model can still reach other locations with absolute paths when you point it at them.

In plain mode, **/model** lists the available Ollama models and **/model NAME** switches to one for the rest of the session. In both TUI and plain mode, **/restart** rebuilds and restarts pj (applying startup-only changes such as source edits or config changes to `port`/`database_url`).

Install the CLI and web server with `cargo install --path .` to run `pj` and
`pj-web` from anywhere; no `~/.bashrc` alias or environment variables are
needed. If you prefer running directly from the checkout, use
`./target/release/pj` after `cargo build --release`.

```bash
# One-shot: ask a question and get a response
pj "What is the capital of France?"

# Default interactive mode
pj

# Plain terminal mode
pj --plain

# Force fullscreen TUI mode
pj --tui
```

The CLI shares the same SQLite database as the web app, so conversations are synced between both interfaces. By default both binaries use the project database at `data/chat.db` (overridable in `pj.config.json` or via `DATABASE_URL`), so they stay in sync without any shell setup.

## Unicode and CJK Text

Chat content is stored in SQLite as UTF-8. If Chinese text looks wrong, the failure is usually in the rendering surface:

- Web UI: the bundled `Special Elite` font only covers Latin text, so Chinese glyphs must come from an installed fallback font such as `Noto Sans CJK SC`, `PingFang SC`, or `Microsoft YaHei`.
- Web UI: the app now bundles a local `Noto Sans CJK SC` font for Chinese text, so browser rendering does not depend on host font packages.
- CLI/TUI: your terminal emulator must use a font with CJK glyph coverage and a UTF-8 locale such as `en_US.UTF-8`.
- Use `pj --plain` if the fullscreen TUI is a poor fit for your terminal setup or font rendering.
- If the CLI still shows boxes for Chinese text, install a CJK font for your terminal environment and fully restart the terminal emulator so it reloads font fallback data. On this machine, installing `Noto Sans CJK SC` into `~/.local/share/fonts` and restarting `kitty` was required.

You can verify the stored content directly with:

```bash
sqlite3 data/chat.db "select role, content from messages order by id desc limit 5;"
```

## Contributing

Feel free to open issues or submit pull requests!

## License

MIT

## Credits

- Built with [Actix-web](https://actix.rs/)
- Powered by [Ollama](https://ollama.ai/)
