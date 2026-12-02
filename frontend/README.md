# ReelMogul Frontend

This directory will contain the TypeScript / React / Vite user interface bundled inside the Tauri 2 desktop shell (`crates/reelmogul-desktop`).

The frontend is strictly a presentation and interaction layer over `reelmogul-core` via typed Tauri IPC commands and events; all authoritative project state, storage, job orchestration, and media assembly remain in Rust.
