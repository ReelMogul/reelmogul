# ReelMogul Studio

**The open-source, local-first AI film studio.**

ReelMogul is a local-first AI film production studio for writers, directors, and producers. Establish a persistent production universe—recurring characters, voices, costumes, locations, props, creative direction, and narrative continuity—and produce one or more films, music videos, micro-dramas, or episodic series from that foundation.

ReelMogul runs locally without a mandatory account, subscription, or centralized server. Connect local/self-hosted AI models, bring your own provider API keys (BYOK), use optional managed generation, or assemble imported assets with no AI provider at all.

## Repository Layout

```text
reelmogul/
├── Cargo.toml                  # Rust workspace
├── crates/
│   ├── reelmogul-core/         # Portable native studio engine (UI-agnostic, SQLite + SHA-256 CAS)
│   ├── reelmogul-server/       # Unified local HTTP API + Range media server (embedded & standalone)
│   └── reelmogul-desktop/      # Thin Tauri 2 desktop shell embedding reelmogul-server in-process
├── frontend/                   # TypeScript / React / Vite / Tailwind UI + Playwright & WDIO E2E
├── scripts/
│   └── test_all.py             # Unified 3-tier headless test runner
├── specs/                      # Open .rmproject / .rmlibrary format specs (MIT OR Apache-2.0)
├── docs/                       # Public architecture docs and ADRs
└── fixtures/                   # Offline deterministic test fixtures
```

## Development & Headless Testing

Requires a recent Rust toolchain (`cargo`, `rustc` 1.92+), Node.js/npm, and Python 3. On headless Linux, `xvfb-run` and WebKitGTK/Tauri system libraries are used for Tier 3.

Run all 3 headless verification tiers in one command:

```bash
python3 scripts/test_all.py
```

- **Tier 1 (`cargo test --workspace`):** `reelmogul-core` SQLite & CAS/FFmpeg tests, `reelmogul-server` auth/Range & `specta` `frontend/src/api/types.ts` drift tests, and `reelmogul-desktop` `tauri::test::mock_builder` bootstrap IPC tests.
- **Tier 2 (`npm run test:e2e:browser`):** Playwright Headless Chromium driving the real React UI against the standalone `reelmogul-server` binary (real `reelmogul-core` + SQLite + CAS media + restart survival).
- **Tier 3 (`npm run test:e2e:tauri`):** WebdriverIO (`@wdio/tauri-service`, embedded provider behind `--features test-webdriver`) driving the real compiled Tauri 2 binary under `xvfb-run` across process restarts.

Automated tiers never reach real AI providers: they use mock provider servers that speak each provider's wire format, and `REELMOGUL_DEMO_PROVIDERS=1` lets the offline demo stand in during first-run setup.

## AI Services

ReelMogul routes each production task (screenplays, storyboard frames, shot takes, dialogue, score, sound…) to a connected model that can actually do it. Supported services: **Anthropic**, **OpenAI**, **Google (Gemini API)**, **Venice**, **Ollama**, and any OpenAI-compatible local server. Connect them in the app: first-run setup opens the studio only after writing and image generation are proven working. See [docs/ai-services.md](docs/ai-services.md) for the capability model, audio/video sync, and durable remote jobs. What comes next is in [docs/roadmap.md](docs/roadmap.md).

### Live proof (spends real money)

After connecting services in the app (keys live in the OS keychain), run the opt-in live suite. It smoke-tests every connected provider and category, then makes a short film end to end, inside a fresh studio with a hard budget cap:

```bash
REELMOGUL_LIVE=1 cargo run -p reelmogul-core --example live_proof -- --cap-usd 75
# --smoke / --film to run one part, --providers google,venice to limit,
# --dry-run to rehearse the whole flow for free on the offline demo.
```

The run folder (default `~/ReelMogul Live Proof/`) holds `report.md` and every output, including the assembled film.

## Licensing

Copyright 2026 Bloq Inc.

- **ReelMogul Studio** (this repository, except where noted): [GNU General Public License v3.0](LICENSE) (`GPL-3.0-only`).
- **Open Format Specifications** (`specs/`): dual-licensed under [MIT](specs/LICENSE-MIT) or [Apache-2.0](specs/LICENSE-APACHE) (`MIT OR Apache-2.0`) so third-party tools and asset creators can freely implement `.rmproject` and `.rmlibrary` interoperability.
