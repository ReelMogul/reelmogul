# ReelMogul Studio

**The open-source, local-first AI film studio.**

ReelMogul is a local-first AI film production studio for writers, directors, and producers. Establish a persistent production universe—recurring characters, voices, costumes, locations, props, creative direction, and narrative continuity—and produce one or more films, music videos, micro-dramas, or episodic series from that foundation.

ReelMogul runs locally without a mandatory account, subscription, or centralized server. Connect local/self-hosted AI models, bring your own provider API keys (BYOK), use optional managed generation, or assemble imported assets with no AI provider at all.

## Repository Layout

```text
reelmogul/
├── Cargo.toml                  # Rust workspace
├── crates/
│   ├── reelmogul-core/         # Portable native studio engine (UI-agnostic)
│   └── reelmogul-desktop/      # Thin Tauri 2 desktop adapter (stub)
├── frontend/                   # TypeScript / React / Vite UI (planned for M0)
├── specs/                      # Open .rmproject / .rmlibrary format specs (MIT OR Apache-2.0)
├── docs/                       # Public architecture docs and ADRs
└── fixtures/                   # Offline deterministic test fixtures
```

## Development

Requires a recent Rust toolchain (`cargo`, `rustc`).

```bash
cargo test --workspace
```

## Licensing

- **ReelMogul Studio** (this repository, except where noted): [GNU General Public License v3.0](LICENSE) (`GPL-3.0-only`).
- **Open Format Specifications** (`specs/`): dual-licensed under [MIT](specs/LICENSE-MIT) or [Apache-2.0](specs/LICENSE-APACHE) (`MIT OR Apache-2.0`) so third-party tools and asset creators can freely implement `.rmproject` and `.rmlibrary` interoperability.
