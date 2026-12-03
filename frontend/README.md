# ReelMogul Frontend

TypeScript / React / Vite / Tailwind CSS user interface bundled inside the Tauri 2 desktop shell (`crates/reelmogul-desktop`).

The frontend is strictly a presentation and interaction layer over `reelmogul-core` via the unified local HTTP API server (`crates/reelmogul-server`, typed via `specta` into `src/api/types.ts`); all authoritative project state, storage, job orchestration, and media assembly remain in Rust.

## Commands

```bash
npm install
npm run build              # TypeScript check + production Vite bundle
npm run test:e2e:browser   # Tier 2: Playwright Headless Chromium E2E
npm run test:e2e:tauri     # Tier 3: WebdriverIO real Tauri binary E2E
```
