# Development

Back to [README](../README.md)

**Developer workflow only.** Users and AI agents installing or running the server do **not** need to compile from source — download prebuilt release assets as described in [Installation](installation.md).

## Building

Requirements: Rust toolchain (edition 2024, `rust-version = 1.88` or newer). Tested on Windows.

```bash
cargo build --release
cargo test
cargo clippy --all-targets -- -D warnings
```

Release binary: `target/release/stainless-reaper-mcp` (Windows: `target\release\stainless-reaper-mcp.exe`).

## Tests

The repository includes Rust unit tests (WAV/DSP, path safety, schemas, normalization) and integration tests that execute the real Lua bridge inside an embedded Lua 5.4 VM with ReaScript mocks:

```bash
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --check
```

## Tool-surface benchmark

**UTF-8 everywhere on stdio and bridge JSON:** MCP stdio and the bridge file JSON protocol use UTF-8 exclusively. On Windows Python, `subprocess.Popen(..., text=True)` defaults to locale encoding (`cp1251` on Russian Windows), which decodes UTF-8 `—` into mojibake `вЂ”` — always pass `encoding="utf-8"` explicitly when spawning the server or reading bridge JSON files from Python.

`scripts/mcp_surface_eval.py` (stdlib Python 3, dev-only) compares `compact`/`typed`, profile and `--read-only` surfaces over real MCP stdio against the 291-tool legacy baseline, and can run an LLM tool-selection eval with simulated bridge calls:

```bash
cargo build
python3 scripts/mcp_surface_eval.py --mode static
```

## CI builds and releases (GitHub Actions)

Two workflows under `.github/workflows/`:

- **`build.yml` (Build)** — runs on pushes to `main`/`master`, pull requests and manually (`workflow_dispatch`), and is reusable (`workflow_call`).
  - Runs unit/integration tests (`cargo test --locked`) on Linux.
  - Builds release binaries for **Windows x86_64** (`.exe` + `.zip`), **Linux x86_64** (Ubuntu 22.04 baseline, `.tar.gz`) and **macOS** (`macos-latest`, `.tar.gz`). Every archive bundles the server binary together with `bridge/stainless_reaper_mcp_bridge.lua`, `bridge/stainless_reaper_mcp_bridge.eel`, README and licenses.
  - On every push to the default branch, updates a **rolling dev pre-release** tagged with the `-dev` version from `Cargo.toml` and attaches `SHA256SUMS.txt`. Stale `-dev` pre-releases are cleaned up.
- **`release.yml` (Release)** — manual release, no tag pushes needed from your machine:
  1. Open **GitHub → Actions → Release → Run workflow** and enter a version like `1.2.0`.
  2. `prepare` validates `X.Y.Z`, bumps `Cargo.toml`/`Cargo.lock` via `scripts/set-version.sh`, creates commit `Release 1.2.0` and tag `v1.2.0`, then commits the next dev version (`1.2.1-dev`) and pushes branch and tag in one push.
  3. `build` reuses `build.yml` against the tag; `publish` creates a permanent **latest** GitHub Release with `--generate-notes` release notes, all platform archives and `SHA256SUMS.txt`.

Releases use only the built-in `GITHUB_TOKEN` (`contents: write` is scoped per job); no extra secrets are required.
