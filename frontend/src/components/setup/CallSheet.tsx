// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

import type {
  FilmCallSheet,
  NeedLine,
  OnboardingStatus,
  ProductionTask,
  ProviderOverview,
  StudioNeed,
  TaskRoute,
} from "../../api/types";
import {
  NEEDS,
  NEED_LABEL,
  TASK_LABEL,
  formatPrice,
  gateFailed,
  plainMessage,
  providerName,
} from "../../lib/setup";

interface CallSheetProps {
  overview: ProviderOverview;
  /** `setup`: one line per need. `office`: every task, with model pickers. */
  mode: "setup" | "office";
  onboarding?: OnboardingStatus | null;
  /** Needs that just became covered (row flashes once). */
  freshNeeds?: StudioNeed[];
  onRouteChange?: (task: ProductionTask, providerId: string, modelId: string) => void;
  onAskConnect?: (need: StudioNeed) => void;
  busyTask?: ProductionTask | null;
  /** The film in hand: what it asks of each need and what has been proven. */
  film?: FilmCallSheet | null;
  onTestNeed?: (need: StudioNeed) => void;
  testingNeed?: StudioNeed | null;
}

/** "Music", "Music and Sound", "Video, Music and Sound". */
function listed(words: string[]): string {
  if (words.length <= 1) return words.join("");
  return `${words.slice(0, -1).join(", ")} and ${words[words.length - 1]}`;
}

/** The studio's departments as a typed call sheet: who is on each job. */
export function CallSheet({
  overview,
  mode,
  onboarding,
  freshNeeds = [],
  onRouteChange,
  onAskConnect,
  busyTask,
  film,
  onTestNeed,
  testingNeed,
}: CallSheetProps) {
  const filmInHand = film?.lines.some((l) => l.in_use) ?? false;
  return (
    <section
      data-testid="call-sheet"
      aria-label="Call sheet"
      className="rm-sheet rounded-[3px] py-6 pl-12 pr-7"
    >
      <header className="mb-4">
        <h2 className="whitespace-nowrap text-lg font-bold tracking-tight">Call sheet</h2>
        <p className="mt-0.5 text-xs" style={{ color: "var(--rm-ink-soft)" }}>
          {mode === "setup"
            ? "Writing and images open the studio. The rest can wait."
            : filmInHand
              ? "What this film asks of each department, who is on it, and whether it has been seen to work."
              : "Who does each job. The studio's choice is a starting point; any line is yours to change."}
        </p>
      </header>
      <ol className="text-[13px] leading-snug">
        {NEEDS.map(({ need, label, does }) => {
          const cov = overview.coverage.find((c) => c.need === need);
          const routes = overview.routes.filter((r) => r.need === need);
          const primary = routes[0];
          const offeredBy = overview.providers
            .filter((p) => p.offers.includes(need) && !p.connected && p.info.kind !== "builtin")
            .map((p) => p.info.display_name);
          const gate = onboarding?.gate.find((g) => g.need === need);
          const required = cov?.required_for_setup ?? false;
          const line = film?.lines.find((l) => l.need === need);
          return (
            <li
              key={need}
              data-testid={`sheet-row-${need}`}
              className={`rm-sheet-row grid items-start gap-x-4 py-3 ${
                mode === "office" && line
                  ? "grid-cols-[8.5rem_minmax(0,1fr)]"
                  : "grid-cols-[7.5rem_1fr_auto]"
              } ${freshNeeds.includes(need) ? "rm-check-in" : ""}`}
            >
              <div>
                <div className="font-bold">{label}</div>
                <div
                  data-testid={`sheet-uses-${need}`}
                  className="text-[11px]"
                  style={{ color: "var(--rm-ink-faint)" }}
                >
                  {filmInHand
                    ? line?.in_use
                      ? line.uses
                      : "Not used by this film"
                    : required
                      ? "needed to open"
                      : "can wait"}
                </div>
                {mode === "office" && line && (
                  <div className="mt-1.5 text-[12px]">
                    <Proof
                      line={line}
                      testing={testingNeed === need}
                      disabled={Boolean(testingNeed)}
                      onTest={onTestNeed}
                    />
                  </div>
                )}
              </div>

              <div className="min-w-0">
                {mode === "office" ? (
                  <div className="space-y-1.5">
                    {routes.map((r) => (
                      <TaskLine
                        key={r.task}
                        route={r}
                        overview={overview}
                        disabled={busyTask === r.task}
                        onChange={onRouteChange}
                      />
                    ))}
                  </div>
                ) : primary && primary.provider_id ? (
                  <div>
                    <span className="font-bold">{primary.model_name}</span>
                    <span style={{ color: "var(--rm-ink-soft)" }}>
                      {" "}
                      by {providerName(overview, primary.provider_id)}
                    </span>
                  </div>
                ) : (
                  <div>
                    <span style={{ color: "var(--rm-ink-soft)" }}>No one on this yet.</span>
                    <div className="text-[11px]" style={{ color: "var(--rm-ink-faint)" }}>
                      {offeredBy.length > 0
                        ? `Offered by ${offeredBy.join(", ")}.`
                        : does}
                    </div>
                  </div>
                )}
              </div>

              {!(mode === "office" && line) && (
              <div className="pt-0.5 text-right text-[12px]">
                <NeedStatus
                  need={need}
                  covered={(cov?.covered_by.length ?? 0) > 0}
                  proven={gate?.proven ?? false}
                  failed={gateFailed(gate)}
                  isGate={Boolean(gate)}
                  onAskConnect={onAskConnect}
                />
              </div>
              )}
            </li>
          );
        })}
      </ol>
      {mode === "office" && film?.gap && (
        <p data-testid="sheet-gap" className="mt-4 text-[13px] leading-snug">
          <span className="font-bold">
            {listed(film.gap.needs.map((n) => NEED_LABEL[n]))}{" "}
            {film.gap.needs.length === 1 ? "has" : "have"} no one on{" "}
            {film.gap.needs.length === 1 ? "it" : "them"}.
          </span>{" "}
          {film.gap.connect.length > 0
            ? `Connecting ${listed(film.gap.connect.map((c) => providerName(overview, c.provider_id)))} covers ${
                film.gap.connect.flatMap((c) => c.adds).length >= film.gap.needs.length
                  ? film.gap.needs.length === 1
                    ? "it"
                    : film.gap.needs.length === 2
                      ? "both"
                      : "all of them"
                  : listed(film.gap.connect.flatMap((c) => c.adds).map((n) => NEED_LABEL[n]))
              }.`
            : "No service you can connect offers it yet."}
        </p>
      )}
      {mode === "office" && (
        <p
          data-testid="sheet-default-rule"
          className="mt-4 max-w-prose text-[11px] leading-snug"
          style={{ color: "var(--rm-ink-faint)" }}
        >
          The studio does not rate models. Until you pick, a job goes to the model that
          declares the most of what the job asks for, then to the one its vendor lists as
          its default, then to the cheapest. Your pick always wins.
        </p>
      )}
    </section>
  );
}

/** Whether a need has been seen to work, and a way to find out. */
function Proof({
  line,
  testing,
  disabled,
  onTest,
}: {
  line: NeedLine;
  testing: boolean;
  disabled: boolean;
  onTest?: (need: StudioNeed) => void;
}) {
  const test = (label: string) =>
    onTest && (
      <button
        type="button"
        data-testid={`sheet-test-${line.need}`}
        disabled={disabled}
        onClick={() => onTest(line.need)}
        className="underline decoration-dotted underline-offset-2 disabled:opacity-50"
        style={{ color: "var(--rm-ink)" }}
      >
        {testing ? "testing…" : label}
      </button>
    );
  if (line.proof === "nobody") {
    return (
      <span data-testid={`sheet-proof-${line.need}`} data-proof="nobody" style={{ color: "var(--rm-ink-faint)" }}>
        no one yet
      </span>
    );
  }
  if (line.proof === "proven") {
    return (
      <span data-testid={`sheet-proof-${line.need}`} data-proof="proven" style={{ color: "var(--rm-ink-ok)" }}>
        ✓ {line.proof_note.replace(/\.$/, "").toLowerCase()}
      </span>
    );
  }
  if (line.proof === "failed") {
    return (
      <div data-testid={`sheet-proof-${line.need}`} data-proof="failed">
        <div style={{ color: "var(--rm-ink-fail)" }}>last job failed</div>
        <div className="text-[11px]" style={{ color: "var(--rm-ink-faint)" }}>
          {plainMessage(line.proof_note)}
        </div>
        {test("test again")}
      </div>
    );
  }
  return (
    <div data-testid={`sheet-proof-${line.need}`} data-proof="untested">
      <div style={{ color: "var(--rm-ink-warn)" }}>not tested</div>
      {test("test it")}
    </div>
  );
}

function NeedStatus({
  need,
  covered,
  proven,
  failed,
  isGate,
  onAskConnect,
}: {
  need: StudioNeed;
  covered: boolean;
  proven: boolean;
  failed: boolean;
  isGate: boolean;
  onAskConnect?: (need: StudioNeed) => void;
}) {
  if (proven) {
    return (
      <span data-testid={`sheet-status-${need}`} style={{ color: "var(--rm-ink-ok)" }}>
        ✓ tested
      </span>
    );
  }
  if (covered && isGate && failed) {
    return (
      <span data-testid={`sheet-status-${need}`} style={{ color: "var(--rm-ink-fail)" }}>
        test failed
      </span>
    );
  }
  if (covered) {
    return (
      <span data-testid={`sheet-status-${need}`} style={{ color: isGate ? "var(--rm-ink-warn)" : "var(--rm-ink-ok)" }}>
        {isGate ? "needs a test" : "ready"}
      </span>
    );
  }
  return onAskConnect ? (
    <button
      type="button"
      data-testid={`sheet-connect-${need}`}
      onClick={() => onAskConnect(need)}
      className="underline decoration-dotted underline-offset-2"
      style={{ color: "var(--rm-ink)" }}
    >
      connect
    </button>
  ) : (
    <span data-testid={`sheet-status-${need}`} style={{ color: "var(--rm-ink-faint)" }}>
      —
    </span>
  );
}

/** A price as the start of a sentence. */
function sentence(price: string): string {
  return price.charAt(0).toUpperCase() + price.slice(1);
}

/** A price after a model's name, mid-sentence. */
function inline(price: string): string {
  return price.charAt(0).toLowerCase() + price.slice(1);
}

function TaskLine({
  route,
  overview,
  disabled,
  onChange,
}: {
  route: TaskRoute;
  overview: ProviderOverview;
  disabled: boolean;
  onChange?: (task: ProductionTask, providerId: string, modelId: string) => void;
}) {
  const value = route.provider_id ? `${route.provider_id}::${route.model_id}` : "";
  const current = route.alternatives.find(
    (a) => a.provider_id === route.provider_id && a.model_id === route.model_id,
  );
  const warnings = route.fit?.warnings ?? [];
  const missingNice = route.fit?.missing_preferred ?? [];
  const studioDefault = route.alternatives[0];
  // One sentence each: that the model is the filmmaker's pick (the studio's
  // own choices are the unmarked case), what it costs, what it cannot do,
  // and what the studio would use if the choice were its own.
  const about = current
    ? [
        route.picked ? "Your pick." : "",
        `${sentence(formatPrice(current.pricing))}.`,
        route.task === "shot_take" && missingNice.includes("video_lip_sync")
          ? "Can't speak dialogue in-picture, so lines are voiced separately."
          : "",
        route.task === "storyboard_still" && missingNice.includes("image_reference")
          ? "Ignores cast reference images."
          : "",
        studioDefault && studioDefault !== current
          ? `The studio's default is ${studioDefault.model_name}.`
          : "",
      ].filter(Boolean)
    : [];
  return (
    <div
      data-testid={`task-route-${route.task}`}
      className="grid grid-cols-[8.5rem_minmax(0,1fr)] items-baseline gap-x-3"
    >
      <span style={{ color: "var(--rm-ink-soft)" }}>{TASK_LABEL[route.task]}</span>
      {route.alternatives.length === 0 ? (
        <span style={{ color: "var(--rm-ink-faint)" }}>No connected model can do this.</span>
      ) : (
        <select
          data-testid={`task-route-select-${route.task}`}
          aria-label={TASK_LABEL[route.task]}
          value={value}
          disabled={disabled}
          onChange={(e) => {
            const [p, m] = e.target.value.split("::");
            if (p && m) onChange?.(route.task, p, m);
          }}
          className="rm-focus w-full min-w-0 rounded-[2px] border px-1.5 py-0.5 font-bold"
          style={{
            borderColor: "var(--rm-paper-rule)",
            fontFamily: "inherit",
            background: "var(--rm-paper)",
            color: "var(--rm-ink)",
          }}
        >
          {route.alternatives.map((a) => (
            <option key={`${a.provider_id}::${a.model_id}`} value={`${a.provider_id}::${a.model_id}`}>
              {a.model_name} ({providerName(overview, a.provider_id)}), {inline(formatPrice(a.pricing))}
            </option>
          ))}
        </select>
      )}
      {current && (
        <div
          data-testid={`task-route-about-${route.task}`}
          data-picked={route.picked ? "yes" : "no"}
          className="col-start-2 mb-1 text-[11px]"
          style={{ color: "var(--rm-ink-faint)" }}
        >
          {about.join(" ")}
        </div>
      )}
      {warnings.map((w) => (
        <div key={w} className="col-start-2 text-[11px]" style={{ color: "var(--rm-ink-warn)" }}>
          {w}
        </div>
      ))}
    </div>
  );
}
