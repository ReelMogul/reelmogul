// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

export type RoomId =
  | "studio"
  | "library"
  | "creative-direction"
  | "writers-room"
  | "character-studio"
  | "storyboard"
  | "directors-room"
  | "screening-room"
  | "production-office";

export interface RoomDefinition {
  id: RoomId;
  label: string;
  section: "Studio" | "Preproduction" | "Production" | "Finishing";
  tagline: string;
}

export const ROOMS: readonly RoomDefinition[] = [
  {
    id: "studio",
    label: "Studio",
    section: "Studio",
    tagline: "Your projects, local storage vault, and quick media preview.",
  },
  {
    id: "library",
    label: "Library",
    section: "Preproduction",
    tagline: "Characters, voices, costumes, sets, collections, and locked references.",
  },
  {
    id: "creative-direction",
    label: "Creative Direction",
    section: "Preproduction",
    tagline: "Project look, lighting, lens language, editing rhythm, and mood.",
  },
  {
    id: "writers-room",
    label: "Writer's Room",
    section: "Preproduction",
    tagline: "Story bible, outlines, screenplays, and script import.",
  },
  {
    id: "character-studio",
    label: "Character Studio",
    section: "Preproduction",
    tagline: "Give each character a brief, a face and a voice, then lock them.",
  },
  {
    id: "storyboard",
    label: "Storyboard",
    section: "Production",
    tagline: "Scene-by-scene shot cards, framing specs, stills, and animatic preview.",
  },
  {
    id: "directors-room",
    label: "Director's Room",
    section: "Production",
    tagline: "Generate takes within budget, compare performances, and select winners.",
  },
  {
    id: "screening-room",
    label: "Screening Room",
    section: "Finishing",
    tagline: "Watch cuts, apply plain-language director notes, and export masters.",
  },
  {
    id: "production-office",
    label: "Production Office",
    section: "Finishing",
    tagline: "Providers, live generation jobs, spend tracking, and studio settings.",
  },
] as const;

export const ROOM_SECTIONS: readonly RoomDefinition["section"][] = [
  "Studio",
  "Preproduction",
  "Production",
  "Finishing",
];
