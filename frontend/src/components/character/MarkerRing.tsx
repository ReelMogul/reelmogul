// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

/**
 * A grease-pencil ring around a kept headshot, as an editor marks selects on
 * a contact sheet: one loose loop that overshoots its start. The cast face
 * is circled twice. Drawn stroke by stroke when `draw` is set (the moment it
 * is kept), and simply there otherwise.
 */
export function MarkerRing({ twice = false, draw = false }: { twice?: boolean; draw?: boolean }) {
  const loop = "M 23 31 C 39 5, 85 9, 91 49 C 96 90, 66 114, 39 107 C 11 100, 3 60, 19 34 C 25 23, 37 17, 49 16";
  const again = "M 17 40 C 29 9, 78 2, 92 42 C 101 84, 74 120, 42 112 C 14 104, 6 70, 15 45";
  return (
    <svg
      viewBox="0 0 100 133"
      preserveAspectRatio="none"
      aria-hidden="true"
      className={`pointer-events-none absolute inset-0 h-full w-full ${draw ? "rm-marker-draw" : ""}`}
      fill="none"
      stroke="var(--rm-marker)"
      strokeLinecap="round"
    >
      <path d={loop} pathLength={1} strokeWidth={3.2} vectorEffect="non-scaling-stroke" />
      {twice && (
        <path
          d={again}
          pathLength={1}
          strokeWidth={2.4}
          vectorEffect="non-scaling-stroke"
          className="rm-marker-second"
        />
      )}
    </svg>
  );
}
