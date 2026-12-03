// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

import {
  AlertCircle,
  AlertTriangle,
  ArrowRight,
  Check,
  Sparkles,
  Wand2,
  X,
} from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { api } from "../api/client";
import type { DirectorProposal, Project } from "../api/types";

interface DirectorBarModalProps {
  open: boolean;
  activeProject: Project | null;
  videoId: string | null;
  selectedShotId: string | null;
  onClose: () => void;
  onApplied: (summary: string) => Promise<void>;
}

const QUICK_NOTES = [
  "Hold this shot 2s longer and make lighting more suspenseful",
  "Lower music, boost dialogue, and switch to crossfade",
  "Tighter close-up framing with slow dolly in",
  "Add reaction shot",
];

export function DirectorBarModal({
  open,
  activeProject,
  videoId,
  selectedShotId,
  onClose,
  onApplied,
}: DirectorBarModalProps) {
  const [note, setNote] = useState("");
  const [proposal, setProposal] = useState<DirectorProposal | null>(null);
  const [checkedIds, setCheckedIds] = useState<string[]>([]);
  const [proposing, setProposing] = useState(false);
  const [applying, setApplying] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const inputRef = useRef<HTMLInputElement | null>(null);
  const mountedRef = useRef(true);
  const proposeSeqRef = useRef(0);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  useEffect(() => {
    if (open) {
      setError(null);
      const timer = window.setTimeout(() => inputRef.current?.focus(), 40);
      return () => window.clearTimeout(timer);
    }
    proposeSeqRef.current += 1;
    setProposal(null);
    setCheckedIds([]);
    setNote("");
    setError(null);
  }, [open]);

  useEffect(() => {
    if (!open) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape" && !applying) onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [open, applying, onClose]);

  if (!open) return null;

  const handlePropose = async (overrideNote?: string) => {
    if (!activeProject || proposing || applying) return;
    const text = (overrideNote ?? note).trim();
    if (!text) return;
    const seq = ++proposeSeqRef.current;
    setProposing(true);
    setError(null);
    try {
      const next = await api.proposeDirectorChanges(
        activeProject.id,
        videoId,
        selectedShotId,
        text,
      );
      if (!mountedRef.current || seq !== proposeSeqRef.current) return;
      setProposal(next);
      setCheckedIds(next.changes.map((c) => c.id));
    } catch (err) {
      if (!mountedRef.current || seq !== proposeSeqRef.current) return;
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      if (mountedRef.current && seq === proposeSeqRef.current) {
        setProposing(false);
      }
    }
  };

  const toggleChange = (id: string) => {
    if (applying) return;
    setCheckedIds((prev) =>
      prev.includes(id) ? prev.filter((x) => x !== id) : [...prev, id],
    );
  };

  const handleApply = async () => {
    if (!activeProject || !proposal || applying) return;
    const selected = proposal.changes.filter((c) => checkedIds.includes(c.id));
    if (selected.length === 0) return;
    setApplying(true);
    setError(null);
    try {
      const res = await api.applyDirectorProposal(activeProject.id, selected);
      if (!mountedRef.current) return;
      await onApplied(res.summary);
      if (!mountedRef.current) return;
      onClose();
    } catch (err) {
      if (!mountedRef.current) return;
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      if (mountedRef.current) setApplying(false);
    }
  };

  return (
    <div
      role="dialog"
      aria-modal="true"
      aria-labelledby="director-bar-title"
      data-testid="director-bar-modal"
      className="fixed inset-0 z-50 flex items-start justify-center bg-black/60 px-4 pt-20 backdrop-blur-sm"
      onClick={(e) => {
        if (e.target === e.currentTarget && !applying) onClose();
      }}
    >
      <div
        className="rm-card w-full max-w-2xl space-y-4 rounded-2xl p-6 shadow-2xl"
        style={{ background: "var(--rm-surface)" }}
      >
        <div className="flex items-center justify-between gap-2">
          <div className="flex items-center gap-2">
            <Wand2
              className="h-4 w-4"
              style={{ color: "var(--rm-accent)" }}
            />
            <h2 id="director-bar-title" className="text-sm font-semibold">
              Contextual Director Bar (⌘K)
            </h2>
            {activeProject && (
              <span
                className="rounded-full px-2 py-0.5 text-[10px]"
                style={{
                  background: "var(--rm-elevated)",
                  color: "var(--rm-text-muted)",
                }}
              >
                {activeProject.name}
              </span>
            )}
          </div>
          <button
            type="button"
            disabled={applying}
            onClick={onClose}
            aria-label="Close Director Bar"
            className="rounded-lg p-1 disabled:opacity-40"
            style={{ color: "var(--rm-text-muted)" }}
          >
            <X className="h-4 w-4" />
          </button>
        </div>

        {!activeProject ? (
          <p className="text-xs" style={{ color: "var(--rm-text-muted)" }}>
            Create or select a Project first to give directorial notes.
          </p>
        ) : (
          <>
            <form
              onSubmit={(e) => {
                e.preventDefault();
                void handlePropose();
              }}
              className="flex gap-2"
            >
              <input
                ref={inputRef}
                type="text"
                value={note}
                onChange={(e) => setNote(e.target.value)}
                data-testid="director-bar-input"
                placeholder='Give a director note, e.g. "Hold this shot 2s longer and lower the music"...'
                className="flex-1 rounded-xl px-3.5 py-2.5 text-sm outline-none"
                style={{
                  background: "var(--rm-elevated)",
                  border: "1px solid var(--rm-hairline-strong)",
                  color: "var(--rm-text)",
                }}
              />
              <button
                type="submit"
                disabled={proposing || !note.trim()}
                data-testid="director-bar-propose-btn"
                className="flex items-center gap-1.5 rounded-xl px-4 py-2.5 text-xs font-semibold disabled:opacity-40"
                style={{
                  background: "var(--rm-accent)",
                  color: "var(--rm-accent-ink)",
                }}
              >
                <Sparkles className="h-3.5 w-3.5" />
                {proposing ? "Thinking..." : "Propose"}
              </button>
            </form>

            {/* Quick Suggestion Chips */}
            <div className="flex flex-wrap gap-1.5">
              {QUICK_NOTES.map((preset) => (
                <button
                  key={preset}
                  type="button"
                  disabled={proposing || applying}
                  onClick={() => {
                    setNote(preset);
                    void handlePropose(preset);
                  }}
                  className="rounded-full px-2.5 py-1 text-[11px] disabled:opacity-40"
                  style={{
                    background: "var(--rm-elevated)",
                    border: "1px solid var(--rm-hairline)",
                    color: "var(--rm-text-secondary)",
                  }}
                >
                  {preset}
                </button>
              ))}
            </div>

            {error && (
              <div
                role="alert"
                className="flex items-center gap-2 rounded-xl px-3.5 py-2.5 text-xs"
                style={{
                  background: "rgba(239, 68, 68, 0.12)",
                  color: "var(--rm-danger)",
                }}
              >
                <AlertCircle className="h-4 w-4 shrink-0" />
                <span>{error}</span>
              </div>
            )}

            {/* Reviewable Before / After Proposal Cards */}
            {proposal && (
              <div
                data-testid="director-proposal-cards"
                className="space-y-3 pt-1"
              >
                <div className="text-xs font-medium">{proposal.summary}</div>
                <div className="max-h-72 space-y-2 overflow-y-auto pr-1">
                  {proposal.changes.map((chg) => {
                    const checked = checkedIds.includes(chg.id);
                    return (
                      <button
                        key={chg.id}
                        type="button"
                        aria-pressed={checked}
                        disabled={applying}
                        data-testid={`proposal-change-${chg.kind}`}
                        onClick={() => toggleChange(chg.id)}
                        className="flex w-full items-start gap-3 rounded-xl p-3 text-left"
                        style={{
                          background: "var(--rm-elevated)",
                          border: checked
                            ? "1px solid var(--rm-accent)"
                            : "1px solid var(--rm-hairline)",
                        }}
                      >
                        <span
                          className="mt-0.5 flex h-4 w-4 shrink-0 items-center justify-center rounded"
                          style={{
                            background: checked
                              ? "var(--rm-accent)"
                              : "var(--rm-surface)",
                            color: "var(--rm-accent-ink)",
                            border: "1px solid var(--rm-hairline-strong)",
                          }}
                        >
                          {checked && <Check className="h-3 w-3" />}
                        </span>
                        <div className="min-w-0 flex-1 space-y-1">
                          <div className="flex flex-wrap items-center justify-between gap-2">
                            <span className="text-xs font-semibold">
                              {chg.label}
                            </span>
                            {chg.invalidates_takes ? (
                              <span
                                className="inline-flex items-center gap-1 rounded-full px-2 py-0.5 text-[10px]"
                                style={{
                                  background: "rgba(245, 158, 11, 0.16)",
                                  color: "var(--rm-accent)",
                                }}
                              >
                                <AlertTriangle className="h-2.5 w-2.5" />
                                Marks shot takes stale
                              </span>
                            ) : (
                              <span
                                className="rounded-full px-2 py-0.5 text-[10px]"
                                style={{
                                  background: "rgba(34, 197, 94, 0.14)",
                                  color: "var(--rm-success)",
                                }}
                              >
                                Free re-assembly
                              </span>
                            )}
                          </div>
                          <div
                            className="flex flex-wrap items-center gap-1.5 text-[11px]"
                            style={{ color: "var(--rm-text-secondary)" }}
                          >
                            <span className="line-through opacity-75">
                              {chg.before_summary}
                            </span>
                            <ArrowRight className="h-3 w-3 shrink-0" />
                            <span
                              className="font-medium"
                              style={{ color: "var(--rm-text)" }}
                            >
                              {chg.after_summary}
                            </span>
                          </div>
                        </div>
                      </button>
                    );
                  })}
                </div>

                <div className="flex items-center justify-end gap-2 pt-2">
                  <button
                    type="button"
                    disabled={applying}
                    onClick={onClose}
                    className="rounded-xl px-4 py-2 text-xs font-medium disabled:opacity-40"
                    style={{
                      background: "var(--rm-elevated)",
                      color: "var(--rm-text)",
                    }}
                  >
                    Cancel
                  </button>
                  <button
                    type="button"
                    disabled={applying || checkedIds.length === 0}
                    data-testid="director-bar-apply-btn"
                    onClick={() => void handleApply()}
                    className="flex items-center gap-1.5 rounded-xl px-4 py-2 text-xs font-semibold disabled:opacity-40"
                    style={{
                      background: "var(--rm-accent)",
                      color: "var(--rm-accent-ink)",
                    }}
                  >
                    <Check className="h-3.5 w-3.5" />
                    {applying
                      ? "Applying..."
                      : `Apply ${checkedIds.length} Change(s)`}
                  </button>
                </div>
              </div>
            )}
          </>
        )}
      </div>
    </div>
  );
}
