// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

import { Loader2 } from "lucide-react";
import { useCallback, useEffect, useRef, useState } from "react";
import { api } from "../../api/client";
import type {
  CostEstimate,
  GateItem,
  OnboardingStatus,
  ProductionTask,
  ProviderOverview,
  RouteOption,
  StudioNeed,
} from "../../api/types";
import { useFocusTrap } from "../../lib/focusTrap";
import { blobMediaUrl } from "../../lib/mediaUrl";
import {
  failureDirection,
  failureKindOf,
  gateFailed,
  gateFailureText,
  gateTestName,
  lowerFirst,
  plainMessage,
  providerName,
} from "../../lib/setup";
import { CallSheet } from "./CallSheet";
import { CrewPanel } from "./CrewPanel";

interface SetupScreenProps {
  dataDir: string;
  /** Called with the server's status once onboarding is recorded complete. */
  onDone: (status: OnboardingStatus) => Promise<void> | void;
}

/**
 * First-run setup. The studio opens only after a real logline and a frame
 * painted from it have come back from connected services; the server enforces
 * the same rule.
 */
export function SetupScreen({ dataDir, onDone }: SetupScreenProps) {
  const [overview, setOverview] = useState<ProviderOverview | null>(null);
  const [onboarding, setOnboarding] = useState<OnboardingStatus | null>(null);
  const [fresh, setFresh] = useState<StudioNeed[]>([]);
  const [running, setRunning] = useState<ProductionTask | null>(null);
  const [testError, setTestError] = useState<Partial<Record<ProductionTask, string>>>({});
  const [frameCost, setFrameCost] = useState<CostEstimate | null>(null);
  const [focusNeed, setFocusNeed] = useState<StudioNeed | null>(null);
  const [finishing, setFinishing] = useState(false);
  const [loadError, setLoadError] = useState<string | null>(null);
  const mounted = useRef(true);
  const dialogRef = useRef<HTMLDivElement>(null);
  const titleRef = useRef<HTMLHeadingElement>(null);
  const crewRef = useRef<HTMLElement>(null);
  useFocusTrap(dialogRef, true, titleRef);

  const askConnect = useCallback((need: StudioNeed) => {
    setFocusNeed(need);
    crewRef.current?.scrollIntoView({ behavior: "smooth", block: "start" });
  }, []);

  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);

  const load = useCallback(async (newlyCovered?: StudioNeed[]) => {
    try {
      const ov = await api.getProviderOverview();
      if (!mounted.current) return;
      setOverview(ov);
      setOnboarding(ov.onboarding);
      setLoadError(null);
      if (newlyCovered?.length) setFresh(newlyCovered);
    } catch (err) {
      if (mounted.current) setLoadError(err instanceof Error ? err.message : String(err));
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  const imageGate = onboarding?.gate.find((g) => g.task === "storyboard_still");
  useEffect(() => {
    if (!imageGate?.routed) {
      setFrameCost(null);
      return;
    }
    let active = true;
    void api
      .estimateJobCost("image", 1, 0, null, "storyboard_still")
      .then((e) => active && setFrameCost(e))
      .catch(() => active && setFrameCost(null));
    return () => {
      active = false;
    };
  }, [imageGate?.routed, imageGate?.provider_id, imageGate?.model_id]);

  /** Runs a gate test; with `switchTo`, first moves the task to that model. */
  const runTest = async (task: ProductionTask, switchTo?: RouteOption) => {
    setRunning(task);
    setTestError((e) => ({ ...e, [task]: undefined }));
    try {
      if (switchTo) await api.updateTaskRoute(task, switchTo.provider_id, switchTo.model_id);
      const st = await api.runOnboardingProbe(task, true);
      if (!mounted.current) return;
      setOnboarding(st);
      await load();
    } catch (err) {
      if (!mounted.current) return;
      const msg = err instanceof Error ? err.message : String(err);
      // A switch or test call that fails still leaves the gate worth refreshing.
      void load();
      setTestError((e) => ({
        ...e,
        [task]: failureDirection(failureKindOf(msg)) ?? plainMessage(msg),
      }));
    } finally {
      if (mounted.current) setRunning(null);
    }
  };

  const finish = async () => {
    setFinishing(true);
    try {
      const status = await api.completeOnboarding();
      await onDone(status);
    } catch (err) {
      if (mounted.current) setLoadError(plainMessage(err instanceof Error ? err.message : String(err)));
    } finally {
      if (mounted.current) setFinishing(false);
    }
  };

  const writing = onboarding?.gate.find((g) => g.task === "screenplay");
  const canFinish = onboarding?.can_finish ?? false;
  const failedBlocker = (item: GateItem) =>
    `The ${gateTestName(item)} failed: ${lowerFirst(gateFailureText(item) ?? "")}`;
  const blocker = !writing?.routed
    ? "Connect a service that writes."
    : !imageGate?.routed
      ? "Connect a service that makes images."
      : gateFailed(writing)
        ? failedBlocker(writing)
        : !writing.proven
          ? "Run the writing test."
          : gateFailed(imageGate)
            ? failedBlocker(imageGate)
            : !imageGate.proven
              ? "Run the image test."
              : null;
  const frameCostHint =
    frameCost && frameCost.estimated_cost_cents > 0
      ? ` (about ${frameCost.estimated_cost_cents}¢)`
      : "";
  const writingHint = !writing?.routed ? "Connect a service that writes." : null;
  const imageHint = !imageGate?.routed
    ? "Connect a service that makes images."
    : !writing?.proven
      ? "Write the logline first."
      : null;

  return (
    <div
      ref={dialogRef}
      tabIndex={-1}
      role="dialog"
      aria-modal="true"
      aria-labelledby="setup-title"
      data-testid="setup-screen"
      className="fixed inset-0 z-50 overflow-y-auto"
      style={{ background: "var(--rm-canvas)" }}
    >
      <div className="mx-auto max-w-6xl px-8 py-10">
        <header className="mb-8 flex flex-wrap items-end justify-between gap-4">
          <div className="max-w-2xl">
            <p className="text-sm" style={{ color: "var(--rm-text-muted)" }}>
              ReelMogul Studio
            </p>
            <h1
              ref={titleRef}
              id="setup-title"
              tabIndex={-1}
              className="mt-1 text-3xl font-semibold tracking-tight outline-none"
            >
              Staff your studio
            </h1>
            <p className="mt-2 text-[15px] leading-relaxed" style={{ color: "var(--rm-text-secondary)" }}>
              Each department needs a service that can do its job. Connect at least one that
              writes and one that makes images, then run a quick screen test.
            </p>
          </div>
          <p className="max-w-xs truncate text-xs" style={{ color: "var(--rm-text-muted)" }} title={dataDir}>
            Studio files: <span className="font-mono">{dataDir}</span>
          </p>
        </header>

        {loadError && (
          <p role="alert" className="mb-4 text-sm" style={{ color: "var(--rm-danger)" }}>
            {loadError}
          </p>
        )}

        {!overview ? (
          <p className="text-sm" style={{ color: "var(--rm-text-muted)" }}>
            Loading services…
          </p>
        ) : (
          <div className="grid gap-10 lg:grid-cols-[minmax(0,1.15fr)_minmax(0,1fr)]">
            <div className="space-y-6">
              <CallSheet
                overview={overview}
                mode="setup"
                onboarding={onboarding}
                freshNeeds={fresh}
                onAskConnect={askConnect}
              />

              <section aria-labelledby="screen-test" className="rm-sheet rounded-[3px] py-6 pl-12 pr-7">
                <h2 id="screen-test" className="text-lg font-bold tracking-tight">
                  Screen test
                </h2>
                <p className="mb-4 text-xs" style={{ color: "var(--rm-ink-soft)" }}>
                  Real generations from your connected services, so you know they work.
                </p>
                <ol className="space-y-4 text-[13px]">
                  <TestStep
                    n={1}
                    title="Write a logline"
                    item={writing}
                    overview={overview}
                    running={running === "screenplay"}
                    disabled={running !== null || !writing?.routed}
                    action={gateFailed(writing) || testError.screenplay ? "Write it again" : "Write it"}
                    hint={writingHint}
                    error={testError.screenplay ?? gateFailureText(writing)}
                    onRun={(to) => void runTest("screenplay", to)}
                    onAskConnect={askConnect}
                  />
                  <TestStep
                    n={2}
                    title="Paint its opening frame"
                    item={imageGate}
                    overview={overview}
                    running={running === "storyboard_still"}
                    disabled={running !== null || !imageGate?.routed || !writing?.proven}
                    action={`${gateFailed(imageGate) || testError.storyboard_still ? "Paint it again" : "Paint it"}${frameCostHint}`}
                    hint={imageHint}
                    error={testError.storyboard_still ?? gateFailureText(imageGate)}
                    onRun={(to) => void runTest("storyboard_still", to)}
                    onAskConnect={askConnect}
                  />
                </ol>
              </section>
            </div>

            <aside ref={crewRef} className="scroll-mt-6">
              <h2 className="mb-1 text-lg font-semibold tracking-tight">Hire crew</h2>
              <p className="mb-5 text-sm" style={{ color: "var(--rm-text-secondary)" }}>
                Claude, ChatGPT and Gemini subscriptions don't include API access. Each
                service below says where to create a key.
              </p>
              <CrewPanel
                overview={overview}
                onChanged={load}
                focusNeed={focusNeed}
                onboarding={onboarding}
              />
            </aside>
          </div>
        )}

        <footer
          className="sticky bottom-0 mt-10 flex flex-wrap items-center justify-end gap-4 border-t py-4"
          style={{ background: "var(--rm-canvas)", borderColor: "var(--rm-hairline)" }}
        >
          {blocker && (
            <p data-testid="setup-blocker" className="text-sm" style={{ color: "var(--rm-text-secondary)" }}>
              {blocker}
            </p>
          )}
          <button
            type="button"
            data-testid="setup-open-studio"
            disabled={!canFinish || finishing}
            onClick={() => void finish()}
            className="rm-focus rounded-xl px-6 py-3 text-sm font-semibold transition-opacity disabled:opacity-40"
            style={{ background: "var(--rm-accent)", color: "var(--rm-accent-ink)" }}
          >
            {finishing ? "Opening" : "Open the studio"}
          </button>
        </footer>
      </div>
    </div>
  );
}

function TestStep({
  n,
  title,
  item,
  overview,
  running,
  disabled,
  action,
  hint,
  error,
  onRun,
  onAskConnect,
}: {
  n: number;
  title: string;
  item: GateItem | undefined;
  overview: ProviderOverview;
  running: boolean;
  disabled: boolean;
  action: string;
  /** Why the test can't run yet; shown while it's disabled. */
  hint: string | null;
  error?: string | null;
  onRun: (switchTo?: RouteOption) => void;
  onAskConnect: (need: StudioNeed) => void;
}) {
  const who =
    item?.provider_id && item.model_id
      ? `${item.model_id}, ${providerName(overview, item.provider_id)}`
      : null;
  return (
    <li data-testid={`screen-test-${item?.task ?? n}`} className="grid grid-cols-[1.5rem_1fr] gap-x-2">
      <span className="font-bold">{n}.</span>
      <div className="min-w-0 space-y-2">
        <div className="flex flex-wrap items-baseline justify-between gap-2">
          <span className="font-bold">{title}</span>
          {item?.proven ? (
            <span style={{ color: "var(--rm-ink-ok)" }}>✓ worked</span>
          ) : (
            <button
              type="button"
              disabled={disabled}
              onClick={() => onRun()}
              aria-describedby={hint && !item?.proven ? `screen-test-hint-${item?.task ?? n}` : undefined}
              data-testid={`run-test-${item?.task ?? n}`}
              className="rm-focus inline-flex items-center gap-1.5 rounded-[2px] px-3 py-1 font-bold disabled:opacity-40"
              style={{ background: "var(--rm-ink)", color: "var(--rm-paper)" }}
            >
              {running && <Loader2 className="h-3 w-3 animate-spin" />}
              {running ? "Working" : action}
            </button>
          )}
        </div>
        {hint && !item?.proven && !running && (
          <div
            id={`screen-test-hint-${item?.task ?? n}`}
            data-testid={`screen-test-hint-${item?.task ?? n}`}
            className="text-[11px]"
            style={{ color: "var(--rm-ink-faint)" }}
          >
            {hint}
          </div>
        )}
        {who && (
          <div className="text-[11px]" style={{ color: "var(--rm-ink-faint)" }}>
            {who}
          </div>
        )}
        {item?.proven && item.sample_text && (
          <blockquote data-testid="screen-test-logline" className="border-l-2 pl-3" style={{ borderColor: "var(--rm-ink)" }}>
            {item.sample_text}
          </blockquote>
        )}
        {item?.proven && item.sample_asset_id && (
          <ProbeFrame assetId={item.sample_asset_id} />
        )}
        {error && !running && (
          <p role="alert" data-testid={`screen-test-error-${item?.task ?? n}`} style={{ color: "var(--rm-ink-fail)" }}>
            {error}
          </p>
        )}
        {item && gateFailed(item) && !running && (
          <SwitchModel item={item} overview={overview} disabled={disabled} onRun={onRun} onAskConnect={onAskConnect} />
        )}
      </div>
    </li>
  );
}

/** Account-level failures: every model from that service will fail the same way. */
const SERVICE_WIDE = new Set(["auth", "billing", "verification", "rate_limit", "network"]);

/** After a failed test: switch the task to another connected model, or say who could do it. */
function SwitchModel({
  item,
  overview,
  disabled,
  onRun,
  onAskConnect,
}: {
  item: GateItem;
  overview: ProviderOverview;
  disabled: boolean;
  onRun: (switchTo?: RouteOption) => void;
  onAskConnect: (need: StudioNeed) => void;
}) {
  const kind = failureKindOf(item.message);
  const serviceWide = kind !== null && SERVICE_WIDE.has(kind);
  const route = overview.routes.find((r) => r.task === item.task);
  const options = (route?.alternatives ?? [])
    .filter((a) => !(a.provider_id === item.provider_id && a.model_id === item.model_id))
    .filter((a) => !serviceWide || a.provider_id !== item.provider_id)
    .sort((a, b) => Number(a.provider_id === item.provider_id) - Number(b.provider_id === item.provider_id))
    .slice(0, 3);
  const does = item.need === "images" ? "makes images" : "writes";

  if (options.length > 0) {
    return (
      <div data-testid={`switch-model-${item.task}`} className="space-y-1.5">
        <div className="text-[11px]" style={{ color: "var(--rm-ink-soft)" }}>
          Or run the test on another connected model:
        </div>
        <div className="flex flex-wrap gap-2">
          {options.map((o) => (
            <button
              key={`${o.provider_id}::${o.model_id}`}
              type="button"
              disabled={disabled}
              onClick={() => onRun(o)}
              data-testid={`switch-model-${item.task}-${o.provider_id}`}
              className="rm-focus rounded-[2px] border px-2.5 py-1 text-left font-bold disabled:opacity-40"
              style={{ borderColor: "var(--rm-ink)", color: "var(--rm-ink)" }}
            >
              Use {o.model_name} ({providerName(overview, o.provider_id)}) instead
            </button>
          ))}
        </div>
      </div>
    );
  }

  const others = overview.providers
    .filter(
      (p) =>
        p.offers.includes(item.need) &&
        !p.connected &&
        p.info.kind !== "builtin" &&
        p.info.kind !== "managed",
    )
    .map((p) => p.info.display_name);
  if (others.length === 0) return null;
  const list =
    others.length === 1
      ? others[0]
      : `${others.slice(0, -1).join(", ")} or ${others[others.length - 1]}`;
  return (
    <div data-testid={`switch-model-${item.task}`} className="text-[11px]" style={{ color: "var(--rm-ink-soft)" }}>
      No other connected model {does}. {list} can do it.{" "}
      <button
        type="button"
        onClick={() => onAskConnect(item.need)}
        data-testid={`switch-connect-${item.task}`}
        className="rm-focus font-bold underline decoration-dotted underline-offset-2"
        style={{ color: "var(--rm-ink)" }}
      >
        Connect one
      </button>
    </div>
  );
}

function ProbeFrame({ assetId }: { assetId: string }) {
  const [sha, setSha] = useState<string | null>(null);
  useEffect(() => {
    let active = true;
    void api
      .listMediaAssets(null)
      .then((assets) => {
        const a = assets.find((x) => x.id === assetId);
        if (active && a) setSha(a.blob_sha256);
      })
      .catch(() => {
        /* the frame preview is best-effort; the test result stands */
      });
    return () => {
      active = false;
    };
  }, [assetId]);
  if (!sha) return null;
  return (
    <img
      data-testid="screen-test-frame"
      src={blobMediaUrl(sha)}
      alt="Opening frame painted from the logline"
      className="w-full rounded-[2px]"
      style={{ aspectRatio: "16 / 9", objectFit: "cover", background: "var(--rm-paper-rule)" }}
    />
  );
}
