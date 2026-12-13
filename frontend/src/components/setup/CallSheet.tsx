// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

import type {
  OnboardingStatus,
  ProductionTask,
  ProviderOverview,
  StudioNeed,
  TaskRoute,
} from "../../api/types";
import { NEEDS, TASK_LABEL, formatPrice, gateFailed, providerName } from "../../lib/setup";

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
}: CallSheetProps) {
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
            : "Each job goes to the best connected model unless you choose."}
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
          return (
            <li
              key={need}
              data-testid={`sheet-row-${need}`}
              className={`rm-sheet-row grid grid-cols-[7.5rem_1fr_auto] items-start gap-x-4 py-3 ${
                freshNeeds.includes(need) ? "rm-check-in" : ""
              }`}
            >
              <div>
                <div className="font-bold">{label}</div>
                <div className="text-[11px]" style={{ color: "var(--rm-ink-faint)" }}>
                  {required ? "needed to open" : "can wait"}
                </div>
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
            </li>
          );
        })}
      </ol>
    </section>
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
              {a.model_name} ({providerName(overview, a.provider_id)})
            </option>
          ))}
        </select>
      )}
      {current && (
        <div className="col-start-2 mb-1 text-[11px]" style={{ color: "var(--rm-ink-faint)" }}>
          {formatPrice(current.pricing)}
          {route.task === "shot_take" && missingNice.includes("video_lip_sync")
            ? ". Can't speak dialogue in-picture, so lines are voiced separately."
            : ""}
          {route.task === "storyboard_still" && missingNice.includes("image_reference")
            ? ". Ignores cast reference images."
            : ""}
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
