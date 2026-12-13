// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

import type {
  ModelSpec,
  Pricing,
  ProductionTask,
  ProviderFailureKind,
  ProviderOverview,
  StudioNeed,
} from "../api/types";

/** Needs in call-sheet order with the words the studio uses for them. */
export const NEEDS: { need: StudioNeed; label: string; does: string }[] = [
  { need: "writing", label: "Writing", does: "Screenplays, director notes, continuity" },
  { need: "images", label: "Images", does: "Character sheets, locations, storyboard frames" },
  { need: "video", label: "Video", does: "Moving takes, with sound when the model makes it" },
  { need: "voices", label: "Voices", does: "Each character's lines in their cast voice" },
  { need: "music", label: "Music", does: "Score under the cut" },
  { need: "sound", label: "Sound", does: "Effects and ambience" },
];

export const NEED_LABEL: Record<StudioNeed, string> = Object.fromEntries(
  NEEDS.map((n) => [n.need, n.label]),
) as Record<StudioNeed, string>;

export const TASK_LABEL: Record<ProductionTask, string> = {
  screenplay: "Screenplays",
  director_notes: "Director notes",
  continuity_review: "Continuity review",
  design_reference: "Reference art",
  storyboard_still: "Storyboard frames",
  shot_take: "Shot takes",
  dialogue: "Dialogue",
  score: "Score",
  sound: "Sound effects",
};

/** What to do about a provider failure, in the interface's voice. */
export function failureDirection(kind: ProviderFailureKind | null | undefined): string | null {
  switch (kind) {
    case "auth":
      return "The key was refused. Create a new key and paste it again.";
    case "billing":
      return "This service needs billing turned on or more credit before it can generate.";
    case "verification":
      return "OpenAI requires organization verification for image generation. Verify in the OpenAI Platform, then retry.";
    case "rate_limit":
      return "The service is rate-limiting this key. Wait a minute and retry.";
    case "model_unavailable":
      return "That model isn't available to this key. Pick another in Production Office.";
    case "safety":
      return "The service declined this request under its content policy. Rephrase and retry.";
    case "network":
      return "The service couldn't be reached. Check the connection and retry.";
    case "upstream":
      return "The service had a problem on its side. Retry in a moment.";
    case "not_connected":
      return "No connected service can do this yet.";
    default:
      return null;
  }
}

/** Parses `[kind] message` produced by the engine. */
export function failureKindOf(message: string): ProviderFailureKind | null {
  const m = /\[([a-z_]+)\]/.exec(message);
  if (!m) return null;
  const k = m[1] as ProviderFailureKind;
  return failureDirection(k) ? k : null;
}

/** Message without the `provider error: [kind]` prefix. */
export function plainMessage(message: string): string {
  return message
    .replace(/^(provider error|invalid input|not found|budget exceeded):\s*/i, "")
    .replace(/^\[[a-z_]+\]\s*/, "")
    .trim();
}

export function formatPrice(p: Pricing): string {
  switch (p.unit) {
    case "free":
      return "Free";
    case "per_million_tokens":
      return `$${trim(p.input_usd)} / $${trim(p.output_usd)} per 1M tokens`;
    case "per_image":
      return `about $${trim(p.usd)} per image`;
    case "per_second":
      return `about $${trim(p.usd)} per second`;
    case "per_million_chars":
      return `$${trim(p.usd)} per 1M characters`;
    case "per_item":
      return `about $${trim(p.usd)} each`;
    case "quote":
      return "Priced before each run";
    default:
      return "Price not published";
  }
}

function trim(n: number | null): string {
  if (n === null || !Number.isFinite(n)) return "?";
  return n >= 1 ? n.toFixed(2) : String(Number(n.toPrecision(2)));
}

export function providerName(ov: ProviderOverview | null, id: string): string {
  return ov?.providers.find((p) => p.info.provider_id === id)?.info.display_name ?? id;
}

export function modelLabel(m: Pick<ModelSpec, "display_name" | "model_id">): string {
  return m.display_name || m.model_id;
}
