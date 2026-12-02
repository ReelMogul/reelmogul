# ReelMogul Studio Architecture

## High-Level Layers

```text
React / TypeScript / Vite UI (system WebView)
                  |
       Tauri 2 typed IPC & events
                  |
     crates/reelmogul-desktop (thin adapter)
                  |
      crates/reelmogul-core (UI-agnostic)
        /           |              \
   SQLite     SHA-256 CAS      AI Providers / FFmpeg
```

## Core Principles

1. **Library-first, project-centric:** Reusable typed Library elements (characters, voices, costumes, locations, styles) use immutable revisions and explicit dependency pinning across one or more videos/episodes.
2. **Local-first native storage:** SQLite catalogs logical records, revisions, and provenance; the native filesystem stores immutable media blobs addressed by SHA-256.
3. **Replaceable UI & providers:** `reelmogul-core` carries no Tauri dependency and supports local/self-hosted endpoints, direct BYOK providers, optional managed providers, and no-AI offline assembly.
4. **Incremental dependency graph:** Structured creative specifications are source code; provider requests and media takes are immutable artifacts with provenance. Changes mark downstream objects potentially stale without silently re-running paid generation.
5. **Deterministic assembly:** Native FFmpeg/FFprobe sidecars handle probing, trimming, transitions, audio mixing, proxies, and export from structured assembly specs.
