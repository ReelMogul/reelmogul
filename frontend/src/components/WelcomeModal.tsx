// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

import { Check, Cpu, FolderOpen, KeyRound, Sparkles, Upload } from "lucide-react";
import { useState } from "react";
import type { StudioSettings } from "../api/types";

interface WelcomeModalProps {
  settings: StudioSettings;
  dataDir: string;
  onComplete: (next: StudioSettings) => Promise<void>;
}

const AI_MODES = [
  {
    id: "demo",
    title: "Built-in Demo Studio",
    subtitle: "Zero keys needed — generates real playable video & stills locally via FFmpeg.",
    icon: Sparkles,
  },
  {
    id: "gemini",
    title: "Google Gemini (BYOK)",
    subtitle: "Use your own Google AI Studio key for scripts, character references, and media.",
    icon: KeyRound,
  },
  {
    id: "openai_compat",
    title: "Local / Self-Hosted AI",
    subtitle: "Connect Ollama, LM Studio, vLLM, or any OpenAI-compatible endpoint.",
    icon: Cpu,
  },
  {
    id: "none",
    title: "Manual Media Only",
    subtitle: "No AI providers — organize, storyboard, and assemble your own uploaded assets.",
    icon: Upload,
  },
] as const;

export function WelcomeModal({
  settings,
  dataDir,
  onComplete,
}: WelcomeModalProps) {
  const [aiMode, setAiMode] = useState(settings.ai_mode);
  const [saving, setSaving] = useState(false);

  const handleStart = async () => {
    if (saving) return;
    setSaving(true);
    try {
      await onComplete({
        ...settings,
        ai_mode: aiMode,
        onboarding_completed: true,
      });
    } finally {
      setSaving(false);
    }
  };

  return (
    <div
      role="dialog"
      aria-modal="true"
      aria-labelledby="welcome-title"
      data-testid="welcome-modal"
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/65 p-6 backdrop-blur-md"
    >
      <div
        className="rm-card w-full max-w-xl rounded-2xl p-7"
        style={{ background: "var(--rm-surface)" }}
      >
        <div className="mb-6 space-y-2">
          <div
            className="inline-flex items-center gap-1.5 rounded-full px-2.5 py-1 text-[11px] font-medium"
            style={{
              background: "var(--rm-accent-soft)",
              color: "var(--rm-accent)",
            }}
          >
            <Sparkles className="h-3 w-3" />
            Local-first &middot; No account required
          </div>
          <h2
            id="welcome-title"
            className="text-2xl font-semibold tracking-tight"
          >
            Welcome to ReelMogul Studio
          </h2>
          <p
            className="text-sm leading-relaxed"
            style={{ color: "var(--rm-text-secondary)" }}
          >
            Choose how you want to create today. You can mix providers per task
            or switch anytime in Production Office.
          </p>
        </div>

        <div className="grid gap-2.5 sm:grid-cols-2">
          {AI_MODES.map((mode) => {
            const Icon = mode.icon;
            const selected = aiMode === mode.id;
            return (
              <button
                key={mode.id}
                type="button"
                data-testid={`ai-mode-${mode.id}`}
                onClick={() => setAiMode(mode.id)}
                className="flex flex-col items-start rounded-xl p-3.5 text-left transition-all"
                style={{
                  background: selected
                    ? "var(--rm-accent-soft)"
                    : "var(--rm-elevated)",
                  border: selected
                    ? "1px solid var(--rm-accent)"
                    : "1px solid var(--rm-hairline)",
                }}
              >
                <div className="mb-2 flex w-full items-center justify-between">
                  <Icon
                    className="h-4 w-4"
                    style={{
                      color: selected
                        ? "var(--rm-accent)"
                        : "var(--rm-text-secondary)",
                    }}
                  />
                  {selected && (
                    <Check
                      className="h-4 w-4"
                      style={{ color: "var(--rm-accent)" }}
                    />
                  )}
                </div>
                <div className="text-xs font-semibold">{mode.title}</div>
                <div
                  className="mt-1 text-[11px] leading-snug"
                  style={{ color: "var(--rm-text-secondary)" }}
                >
                  {mode.subtitle}
                </div>
              </button>
            );
          })}
        </div>

        <div
          className="mt-5 flex items-center gap-2.5 rounded-xl px-3.5 py-2.5 text-xs"
          style={{
            background: "var(--rm-elevated)",
            border: "1px solid var(--rm-hairline)",
            color: "var(--rm-text-secondary)",
          }}
        >
          <FolderOpen className="h-4 w-4 shrink-0" />
          <span className="truncate">
            Studio vault: <code className="font-mono">{dataDir}</code>
          </span>
        </div>

        <div className="mt-6 flex items-center justify-end gap-3">
          <button
            type="button"
            data-testid="welcome-start-btn"
            disabled={saving}
            onClick={() => void handleStart()}
            className="rounded-xl px-5 py-2.5 text-sm font-semibold transition-opacity disabled:opacity-50"
            style={{
              background: "var(--rm-accent)",
              color: "var(--rm-accent-ink)",
            }}
          >
            {saving ? "Opening Studio..." : "Open Studio"}
          </button>
        </div>
      </div>
    </div>
  );
}
