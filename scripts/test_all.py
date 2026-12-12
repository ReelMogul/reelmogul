#!/usr/bin/env python3
# Copyright 2026 Bloq Inc.
# SPDX-License-Identifier: GPL-3.0-only

"""Run all 3 headless test tiers for ReelMogul Studio.

Tier 1: Rust core + Tauri mock_builder IPC + TypeScript bindings drift check
Tier 2: Playwright Headless Chromium against real React UI + real reelmogul-server binary
Tier 3: WebdriverIO embedded WebDriver against an isolated Tier 3 Tauri 2 binary
        under xvfb-run (including a full process restart verifying SQLite durability)
"""

from __future__ import annotations

import json
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
FRONTEND_DIR = REPO_ROOT / "frontend"
NPM = shutil.which("npm") or ("npm.cmd" if sys.platform == "win32" else "npm")
NPX = shutil.which("npx") or ("npx.cmd" if sys.platform == "win32" else "npx")


def run(cmd: list[str], cwd: Path, env: dict[str, str] | None = None) -> None:
    print(f"\n==> [{cwd.name}] {' '.join(cmd)}", flush=True)
    merged_env = os.environ.copy()
    if env:
        merged_env.update(env)
    subprocess.run(cmd, cwd=cwd, env=merged_env, check=True)


def main() -> int:
    # Tier 1: Rust core tests + server auth/types drift check + Tauri mock IPC
    print("\n=== Tier 1: Rust Core, Server & Tauri Mock IPC Tests ===", flush=True)
    run(["cargo", "test", "--workspace"], cwd=REPO_ROOT)

    # Build clean production frontend bundle (explicitly disabling WDIO instrumentation)
    print("\n=== Building Frontend Bundle (Production) ===", flush=True)
    run([NPM, "run", "build"], cwd=FRONTEND_DIR, env={"VITE_ENABLE_WDIO": ""})

    # Build unified reelmogul-server binary for Tier 2 Playwright E2E
    print("\n=== Building Tier 2 Server (reelmogul-server) ===", flush=True)
    run(["cargo", "build", "-p", "reelmogul-server"], cwd=REPO_ROOT)

    # Tier 2: Playwright Headless Chromium + real reelmogul-server
    print("\n=== Tier 2: Playwright Headless Chromium E2E ===", flush=True)
    # Each Playwright release expects its own Chromium build; fetch it if a
    # dependency refresh moved Playwright forward (no-op when already present).
    run([NPX, "playwright", "install", "chromium"], cwd=FRONTEND_DIR)
    run([NPM, "run", "test:e2e:browser"], cwd=FRONTEND_DIR)

    # Build isolated Tier 3 frontend (dist-wdio/) and Tauri binary (target/tier3/)
    # so production frontend/dist and target/debug binaries stay untouched.
    print("\n=== Building Tier 3 Tauri Binary (isolated embedded WebDriver) ===", flush=True)
    run(
        [NPX, "vite", "build", "--outDir", "dist-wdio"],
        cwd=FRONTEND_DIR,
        env={"VITE_ENABLE_WDIO": "1"},
    )
    tier3_tauri_config = json.dumps(
        {
            "build": {"frontendDist": "../../frontend/dist-wdio"},
            "app": {"withGlobalTauri": True},
        }
    )
    tier3_target_dir = REPO_ROOT / "target" / "tier3"
    run(
        [
            "cargo",
            "build",
            "-p",
            "reelmogul-desktop",
            "--features",
            "test-webdriver,custom-protocol",
            "--target-dir",
            str(tier3_target_dir),
        ],
        cwd=REPO_ROOT,
        env={"TAURI_CONFIG": tier3_tauri_config},
    )

    binary_name = (
        "reelmogul-desktop.exe" if sys.platform == "win32" else "reelmogul-desktop"
    )
    tier3_binary = tier3_target_dir / "debug" / binary_name

    # Tier 3: Real compiled Tauri binary under xvfb-run (create + full restart verify)
    print("\n=== Tier 3: Real Compiled Tauri 2 Binary E2E (xvfb-run) ===", flush=True)
    tier3_data_dir = tempfile.mkdtemp(prefix="reelmogul-tier3-")
    try:
        tauri_env = {
            "REELMOGUL_DATA_DIR": tier3_data_dir,
            "REELMOGUL_SECRETS_FILE": str(Path(tier3_data_dir) / "secrets.env"),
            "REELMOGUL_TAURI_BIN": str(tier3_binary),
            "WEBKIT_DISABLE_DMABUF_RENDERER": "1",
            "WEBKIT_DMABUF_RENDERER_FORCE_SHM": "1",
            "WEBKIT_GST_DMABUF_SINK_DISABLED": "1",
        }

        wdio_cmd = [NPM, "run", "test:e2e:tauri"]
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
