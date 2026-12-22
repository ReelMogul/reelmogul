// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

import { useEffect, useMemo, useState } from "react";
import { api } from "../../api/client";
import type { CastingCandidate, CharacterCasting, ViewRole } from "../../api/types";
import { authorizeGenerationSpend } from "../../lib/confirmSpend";
import { ContactSheet, type SheetFrame } from "./ContactSheet";

interface CastingDeskProps {
  casting: CharacterCasting;
  onChanged: () => Promise<void>;
}

const ROUND_SIZE = 6;
/** The most faces one round photographs. */
const MAX_ROUND_SIZE = 12;

/** "2C": round two, third frame. */
const frameCode = (round: number, slot: number) => `${round}${String.fromCharCode(65 + (slot % 26))}`;

const VIEWS: { view: ViewRole; name: string }[] = [
  { view: "face_front", name: "Front" },
  { view: "face_three_quarter", name: "Three-quarter" },
  { view: "face_profile", name: "Profile" },
  { view: "full_body", name: "Full length" },
];

const quiet = {
  background: "var(--rm-elevated)",
  border: "1px solid var(--rm-hairline-strong)",
  color: "var(--rm-text)",
} as const;
const loud = { background: "var(--rm-accent)", color: "var(--rm-accent-ink)" } as const;
const BTN = "rm-focus rounded-xl px-3.5 py-2 text-xs font-medium disabled:opacity-40";

/**
 * The casting desk: rounds of headshots for the role, judged frame by frame,
 * and the identity set made from whichever face is cast.
 */
export function CastingDesk({ casting, onChanged }: CastingDeskProps) {
  const elementId = casting.element.id;
  const name = casting.element.name;
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [note, setNote] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [justMarked, setJustMarked] = useState<ReadonlySet<string>>(new Set());
  const [shootingViews, setShootingViews] = useState<ReadonlySet<ViewRole>>(new Set());
  // Set before the cost is checked, so a second click cannot get in.
  const [startingViews, setStartingViews] = useState(false);

  useEffect(() => {
    setSelectedId(null);
    setNote("");
    setError(null);
    setJustMarked(new Set());
    setShootingViews(new Set());
    setStartingViews(false);
  }, [elementId]);

  const rounds = useMemo(() => [...casting.rounds].reverse(), [casting.rounds]);
  const all = useMemo(() => casting.rounds.flatMap((r) => r.candidates), [casting.rounds]);
  const shooting = all.some((c) => c.state === "pending");
  const kept = all.filter((c) => c.state === "kept" || c.state === "cast");
  const selected = all.find((c) => c.id === selectedId) ?? null;
  const codeOf = (c: CastingCandidate) =>
    frameCode(casting.rounds.find((r) => r.id === c.round_id)?.round_number ?? 0, c.slot);

  // The identity set, as the studio files it. The studio also says which
  // views are being shot, so leaving this desk and coming back does not
  // offer to pay for one that is already on its way.
  const frameOf = (v: ViewRole) => casting.identity.find((f) => f.view === v) ?? null;
  const filed = (v: ViewRole) => Boolean(frameOf(v)?.asset_id);
  const hasFace = filed("face_front");
  const viewsOnTheirWay = casting.identity.some((f) => f.in_flight);
  const viewsInFlight = new Set<ViewRole>([
    ...shootingViews,
    ...casting.identity.filter((f) => f.in_flight).map((f) => f.view),
  ]);
  const viewsBusy = startingViews || viewsInFlight.size > 0;
  const missingViews = VIEWS.filter((v) => v.view !== "face_front" && !filed(v.view)).map((v) => v.view);

  // Pictures land one by one while a round or a view is being shot.
  useEffect(() => {
    if (!shooting && !viewsOnTheirWay) return;
    const t = window.setInterval(() => void onChanged(), 1200);
    return () => window.clearInterval(t);
  }, [shooting, viewsOnTheirWay, onChanged]);

  const run = async (work: () => Promise<void>) => {
    setBusy(true);
    setError(null);
    try {
      await work();
      await onChanged();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  };

  const shootRound = (callBack: string[]) =>
    run(async () => {
      // Everyone called back is photographed again at least once.
      const size = Math.max(ROUND_SIZE, callBack.length);
      const spend = await authorizeGenerationSpend("image", size);
      if (!spend.authorized) return;
      await api.openCastingRound(elementId, {
        note,
        count: size,
        callBack,
        confirmPaid: spend.confirmPaid,
      });
      setNote("");
      setSelectedId(null);
    });

  const mark = (c: CastingCandidate, state: "kept" | "rejected" | "ready") =>
    run(async () => {
      await api.markCastingCandidate(c.id, state);
      if (state === "kept") setJustMarked((prev) => new Set(prev).add(c.id));
    });

  const cast = (c: CastingCandidate) =>
    run(async () => {
      await api.castCandidate(c.id);
      setJustMarked((prev) => new Set(prev).add(c.id));
    });

  const retry = (c: CastingCandidate) =>
    run(async () => {
      const spend = await authorizeGenerationSpend("image", 1);
      if (!spend.authorized) return;
      await api.retryCastingCandidate(c.id, spend.confirmPaid);
    });

  const shootViews = async (views: ViewRole[]) => {
    if (viewsBusy) return;
    setStartingViews(true);
    setError(null);
    try {
      const spend = await authorizeGenerationSpend("image", views.length);
      if (!spend.authorized) return;
      setShootingViews(new Set(views));
      // Side by side; each is filed as it lands.
      const results = await Promise.allSettled(
        views.map(async (view) => {
          try {
            await api.generateIdentityView(elementId, view, spend.confirmPaid);
          } finally {
            setShootingViews((prev) => {
              const next = new Set(prev);
              next.delete(view);
              return next;
            });
            await onChanged();
          }
        }),
      );
      const failed = results.find((r) => r.status === "rejected");
      if (failed && failed.status === "rejected") {
        setError(failed.reason instanceof Error ? failed.reason.message : String(failed.reason));
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
      setShootingViews(new Set());
    } finally {
      setStartingViews(false);
    }
  };

  const viewFrames: SheetFrame[] = VIEWS.map(({ view, name: viewName }) => {
    const inFlight = viewsInFlight.has(view);
    const isFace = view === "face_front";
    return {
      id: view,
      code: viewName,
      label: `${viewName} view of ${name}`,
      sha: frameOf(view)?.blob_sha256 ?? null,
      state: inFlight ? "pending" : "ready",
      said: inFlight
        ? "being shot"
        : isFace
          ? "the cast face"
          : filed(view)
            ? "on file, select to shoot it again"
            : "not shot yet",
      // Only a view on file can be shot again from here.
      inert: isFace || !filed(view) || viewsBusy,
      fit: view === "full_body" ? "contain" : "cover",
    };
  });

  return (
    <div className="space-y-6">
      <section aria-label="Casting rounds" className="space-y-4">
        <div className="rm-card rounded-2xl p-4">
          <div className="flex flex-wrap items-end gap-3">
            <label className="min-w-[14rem] flex-1 text-xs">
              <span className="font-medium" style={{ color: "var(--rm-text-secondary)" }}>
                Direction for the next round
              </span>
              <input
                type="text"
                data-testid="round-note"
                value={note}
                maxLength={400}
                placeholder="older, more tired around the eyes"
                onChange={(e) => setNote(e.target.value)}
                className="rm-focus mt-1 w-full rounded-lg px-3 py-2 text-sm outline-none"
                style={quiet}
              />
            </label>
            <button
              type="button"
              data-testid="shoot-round-btn"
              disabled={busy || shooting}
              onClick={() => void shootRound([])}
              className={`${BTN} font-semibold`}
              style={loud}
            >
              {shooting ? "Shooting…" : `Shoot ${ROUND_SIZE} new faces`}
            </button>
            <button
              type="button"
              data-testid="call-back-btn"
              disabled={busy || shooting || kept.length === 0 || kept.length > MAX_ROUND_SIZE}
              title={
                kept.length === 0
                  ? "Keep a headshot first"
                  : kept.length > MAX_ROUND_SIZE
                    ? `Call back at most ${MAX_ROUND_SIZE} at a time: un-keep some first`
                    : undefined
              }
              onClick={() => void shootRound(kept.map((c) => c.id))}
              className={BTN}
              style={quiet}
            >
              Call back the kept
            </button>
          </div>
          <p className="mt-2 text-xs" style={{ color: "var(--rm-text-muted)" }}>
            New faces are six different people who fit the brief. A call-back photographs the
            faces you kept again, changed only as your direction says.
          </p>
        </div>

        {error && (
          <p role="alert" data-testid="casting-error" className="text-sm" style={{ color: "var(--rm-danger)" }}>
            {error}
          </p>
        )}

        {rounds.length === 0 && (
          <div data-testid="casting-empty" className="rm-seamless px-6 py-14 text-center text-sm">
            Nobody has read for {name} yet. Shoot a round to see six faces.
          </div>
        )}

        {rounds.map((round) => (
          <div key={round.id} data-testid="casting-round" data-round={round.round_number}>
            <div className="mb-1.5 flex flex-wrap items-baseline gap-x-2 text-xs">
              <h3 className="text-sm font-semibold">Round {round.round_number}</h3>
              {round.note && <span style={{ color: "var(--rm-text-secondary)" }}>“{round.note}”</span>}
              {round.candidates.some((c) => c.reference_asset_id) && (
                <span style={{ color: "var(--rm-text-muted)" }}>a call-back</span>
              )}
            </div>
            <ContactSheet
              frames={round.candidates.map((c) => ({
                id: c.id,
                code: frameCode(round.round_number, c.slot),
                label: `Headshot ${frameCode(round.round_number, c.slot)}`,
                sha: c.blob_sha256,
                state: c.state,
              }))}
              selectedId={selectedId}
              onSelect={(id) => setSelectedId((cur) => (cur === id ? null : id))}
              justMarked={justMarked}
            />
            {selected && selected.round_id === round.id && (
              <div
                data-testid="frame-actions"
                className="flex flex-wrap items-center gap-2 px-1 pt-3"
              >
                <span className="mr-1 text-sm font-semibold" style={{ fontFamily: "var(--rm-script)" }}>
                  {codeOf(selected)}
                </span>
                {selected.state === "failed" ? (
                  <>
                    <span className="text-xs" style={{ color: "var(--rm-danger)" }}>
                      {selected.error || "It did not come out."}
                    </span>
                    <button type="button" data-testid="retry-frame-btn" disabled={busy} onClick={() => void retry(selected)} className={BTN} style={quiet}>
                      Shoot it again
                    </button>
                  </>
                ) : selected.state === "pending" ? (
                  <span className="text-xs" style={{ color: "var(--rm-text-secondary)" }}>
                    Still being shot.
                  </span>
                ) : selected.state === "cast" ? (
                  <span className="text-xs" style={{ color: "var(--rm-text-secondary)" }}>
                    This is {name}'s face. Cast another headshot to change it.
                  </span>
                ) : (
                  <>
                    <button
                      type="button"
                      data-testid="keep-frame-btn"
                      disabled={busy}
                      aria-pressed={selected.state === "kept"}
                      onClick={() => void mark(selected, selected.state === "kept" ? "ready" : "kept")}
                      className={BTN}
                      style={quiet}
                    >
                      {selected.state === "kept" ? "Un-keep" : "Keep"}
                    </button>
                    <button
                      type="button"
                      data-testid="pass-frame-btn"
                      disabled={busy}
                      aria-pressed={selected.state === "rejected"}
                      onClick={() => void mark(selected, selected.state === "rejected" ? "ready" : "rejected")}
                      className={BTN}
                      style={quiet}
                    >
                      {selected.state === "rejected" ? "Bring back" : "Pass"}
                    </button>
                    <button
                      type="button"
                      data-testid="cast-frame-btn"
                      disabled={busy || viewsBusy}
                      title={viewsBusy ? "Wait for the views being shot to land" : undefined}
                      onClick={() => void cast(selected)}
                      className={`${BTN} font-semibold`}
                      style={loud}
                    >
                      Cast this face
                    </button>
                  </>
                )}
              </div>
            )}
          </div>
        ))}
      </section>

      <section aria-label="Identity set" data-testid="identity-set" className="space-y-2">
        <div className="flex flex-wrap items-end justify-between gap-3">
          <div>
            <h3 className="text-sm font-semibold">Identity set</h3>
            <p className="mt-0.5 max-w-prose text-xs" style={{ color: "var(--rm-text-secondary)" }}>
              {hasFace
                ? "Every shot is made from these. A close-up is sent the face, a wide shot the full length."
                : `Cast a face and the other views of ${name} are made from it.`}
            </p>
          </div>
          {hasFace && missingViews.length > 0 && (
            <button
              type="button"
              data-testid="shoot-views-btn"
              disabled={viewsBusy}
              onClick={() => void shootViews(missingViews)}
              className={`${BTN} font-semibold`}
              style={loud}
            >
              {viewsBusy
                ? "Shooting…"
                : `Shoot the ${missingViews.length === 3 ? "other three" : "missing"} views`}
            </button>
          )}
        </div>
        {hasFace && (
          <div className="max-w-xl">
            <ContactSheet
              testId="identity-sheet"
              across={4}
              frames={viewFrames}
              selectedId={null}
              onSelect={(id) => {
                if (id !== "face_front" && filed(id as ViewRole)) {
                  void shootViews([id as ViewRole]);
                }
              }}
            />
            <p data-testid="identity-status" className="mt-1.5 text-xs" style={{ color: "var(--rm-text-muted)" }}>
              {missingViews.length === 0
                ? "All four views are filed. Select one to shoot it again."
                : "The front view is the cast face."}
            </p>
          </div>
        )}
      </section>
    </div>
  );
}
