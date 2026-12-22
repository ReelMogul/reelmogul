// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

import type { TakeProblem } from "../api/types";
import { plainMessage } from "./setup";

/**
 * A failed take in plain words: what happened, what the service said, what
 * the film shows instead, and what may get the shot through.
 */
export function takeProblemWords(p: TakeProblem): { headline: string; detail: string } {
  const who = `${p.provider_name} (${p.model_id})`;
  const said = plainMessage(p.said).replace(/[\s.]+$/, "");
  const quoted = said ? ` It said: "${said}."` : "";
  const shows = p.holds_frame
    ? "The film holds on the storyboard frame for this shot."
    : "The film still uses the earlier take.";
  if (p.refused) {
    return {
      headline: p.tried_still_alone
        ? "The last take was refused twice."
        : "The last take was refused.",
      detail: [
        p.tried_still_alone
          ? `The moderation at ${who} refused it with the cast's reference pictures, then again from the storyboard frame alone.`
          : `The moderation at ${who} refused it.`,
        quoted.trim(),
        shows,
        "Changing what the shot shows, redrawing its frame, or picking another video model on the call sheet may get it through.",
      ]
        .filter(Boolean)
        .join(" "),
    };
  }
  return {
    headline: "The last take did not come out.",
    detail: [`${who} could not make it.`, quoted.trim(), shows].filter(Boolean).join(" "),
  };
}
