#!/usr/bin/env python3
"""Run all 3 headless test tiers for ReelMogul Studio.

Tier 1: Rust core + Tauri mock_builder IPC + TypeScript bindings export
Tier 2: Playwright Headless Chromium against real React UI + real Rust Axum harness
Tier 3: WebdriverIO embedded WebDriver against real compiled Tauri 2 binary under xvfb-run
        (including a full process restart verifying SQLite durability)
"""

from __future__ import annotations

import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
FRONTEND_DIR = REPO_ROOT / "frontend"


def run(cmd: list[str], cwd: Path, env: dict[str, str] | None = None) -> None:
    print(f"\n==> [{cwd.name}] {' '.join(cmd)}", flush=True)
    merged_env = os.environ.copy()
    if env:
        merged_env.update(env)
    subprocess.run(cmd, cwd=cwd, env=merged_env, check=True)


def main() -> int:
    # Tier 1: Rust core tests + Tauri mock IPC + bindings.ts export
    print("\n=== Tier 1: Rust Core & Tauri Mock IPC Tests ===", flush=True)
    run(["cargo", "test", "--workspace"], cwd=REPO_ROOT)

    # Build production frontend bundle first (also used by Tier 2 preview)
    print("\n=== Building Frontend Bundle (Production) ===", flush=True)
    run(["npm", "run", "build"], cwd=FRONTEND_DIR)

    # Build Tier 2 Rust test harness
    print("\n=== Building Tier 2 Test Harness ===", flush=True)
    run(["cargo", "build", "-p", "reelmogul-test-harness"], cwd=REPO_ROOT)

    # Tier 2: Playwright Headless Chromium + real Rust Axum harness
    print("\n=== Tier 2: Playwright Headless Chromium E2E ===", flush=True)
    run(["npm", "run", "test:e2e:browser"], cwd=FRONTEND_DIR)

    # Build frontend with WDIO test plugin enabled, then embed into Tier 3 Tauri binary
    print("\n=== Building Tier 3 Tauri Binary (embedded WebDriver) ===", flush=True)
    run(["npm", "run", "build"], cwd=FRONTEND_DIR, env={"VITE_ENABLE_WDIO": "1"})
    run(
        [
            "cargo",
            "build",
            "-p",
            "reelmogul-desktop",
            "--features",
            "test-webdriver,custom-protocol",
        ],
        cwd=REPO_ROOT,
    )

    # Tier 3: Real compiled Tauri binary under xvfb-run (create + full restart verify)
    print("\n=== Tier 3: Real Compiled Tauri 2 Binary E2E (xvfb-run) ===", flush=True)
    tier3_data_dir = tempfile.mkdtemp(prefix="reelmogul-tier3-")
    try:
        tauri_env = {
            "REELMOGUL_DATA_DIR": tier3_data_dir,
            "WEBKIT_DISABLE_DMABUF_RENDERER": "1",
            "WEBKIT_DMABUF_RENDERER_FORCE_SHM": "1",
            "WEBKIT_GST_DMABUF_SINK_DISABLED": "1",
        }

        wdio_cmd = ["npm", "run", "test:e2e:tauri"]
        if sys.platform.startswith("linux") and not os.environ.get("DISPLAY"):
            xvfb = shutil.which("xvfb-run")
            if not xvfb:
                raise RuntimeError("DISPLAY is unset and xvfb-run was not found in PATH")
            wdio_cmd = [
                xvfb,
                "--auto-servernum",
                "--server-args=-screen 0 1280x800x24",
                *wdio_cmd,
            ]

        run(wdio_cmd, cwd=FRONTEND_DIR, env={**tauri_env, "REELMOGUL_TIER3_MODE": "create"})
        run(
            wdio_cmd,
            cwd=FRONTEND_DIR,
            env={**tauri_env, "REELMOGUL_TIER3_MODE": "verify-persisted"},
        )
    finally:
        shutil.rmtree(tier3_data_dir, ignore_errors=True)

    print("\nALL 3 HEADLESS TEST TIERS PASSED!", flush=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
