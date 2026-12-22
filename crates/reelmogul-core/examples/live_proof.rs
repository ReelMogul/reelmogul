// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

//! Live proof against real AI providers. Spends real money; never runs in CI.
//!
//! Keys come from the same keychain the app uses: connect services once in
//! the app ("Staff your studio" or Production Office), then run:
//!
//! ```text
//! REELMOGUL_LIVE=1 cargo run -p reelmogul-core --example live_proof -- \
//!     [--smoke] [--film] [--cap-usd 75] [--providers google,venice] [--out DIR]
//! ```
//!
//! With neither `--smoke` nor `--film`, both run. Everything happens in a
//! fresh studio under `--out` with a hard budget cap enforced by the engine,
//! and a report (`report.md`) lists every call, model, outcome and charge.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

#[path = "common/film.rs"]
mod film;

use film::{FilmOptions, Report, film, job_outcome, run, save_output};
use reelmogul_core::ai::{self, ProductionTask};
use reelmogul_core::{JobExtras, SecretStore, StudioStore, SubmitJobRequest};

struct Args {
    /// Run the whole harness on the free offline demo (no keys, no spend).
    dry_run: bool,
    smoke: bool,
    film: bool,
    cap_usd: f64,
    providers: Option<Vec<String>>,
    out: PathBuf,
}

fn parse_args() -> Args {
    let mut a = Args {
        dry_run: false,
        smoke: false,
        film: false,
        cap_usd: 75.0,
        providers: None,
        out: PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".into()))
            .join("ReelMogul Live Proof"),
    };
    let mut it = std::env::args().skip(1);
    while let Some(flag) = it.next() {
        match flag.as_str() {
            "--dry-run" => a.dry_run = true,
            "--smoke" => a.smoke = true,
            "--film" => a.film = true,
            "--cap-usd" => a.cap_usd = it.next().and_then(|v| v.parse().ok()).unwrap_or(75.0),
            "--providers" => {
                a.providers = it
                    .next()
                    .map(|v| v.split(',').map(|s| s.trim().to_string()).collect())
            }
            "--out" => a.out = it.next().map(PathBuf::from).unwrap_or(a.out),
            other => eprintln!("ignoring unknown argument {other}"),
        }
    }
    if !a.smoke && !a.film {
        a.smoke = true;
        a.film = true;
    }
    a
}
#[tokio::main]
async fn main() {
    let args = parse_args();
    if !args.dry_run && std::env::var("REELMOGUL_LIVE").as_deref() != Ok("1") {
        eprintln!(
            "live_proof spends real money. Set REELMOGUL_LIVE=1 to run it (or pass --dry-run for the free offline demo)."
        );
        std::process::exit(2);
    }
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let run_dir = args.out.join(format!("run-{stamp}"));
    let outputs = run_dir.join("outputs");
    std::fs::create_dir_all(&outputs).expect("create output folder");

    let store = StudioStore::open_in_dir(run_dir.join("studio")).expect("open studio");
    store.set_demo_providers(args.dry_run);
    let secrets = if args.dry_run {
        SecretStore::isolated_file(run_dir.join("dry-run-secrets.env"))
    } else {
        SecretStore::open_default()
    };
    let cap_cents = (args.cap_usd * 100.0).round().max(0.0) as u32;
    store
        .update_budget_limit(cap_cents)
        .expect("set budget cap");
    println!(
        "Live proof in {}\nHard cap: ${:.2}\n",
        run_dir.display(),
        args.cap_usd
    );

    // Connect every provider that has a key (or a running local server).
    let mut connected = Vec::new();
    if args.dry_run {
        connected.push("demo".to_string());
    }
    for pid in ["anthropic", "openai", "google", "venice", "ollama"] {
        if args.dry_run {
            break;
        }
        if args
            .providers
            .as_ref()
            .is_some_and(|p| !p.iter().any(|x| x == pid))
        {
            continue;
        }
        match store.verify_provider(pid, &secrets).await {
            Ok(st) if st.connected => {
                println!(
                    "connected {pid}: {}",
                    st.check.map(|c| c.message).unwrap_or_default()
                );
                connected.push(pid.to_string());
            }
            Ok(st) => println!(
                "skipping {pid}: {}",
                st.check
                    .map(|c| c.message)
                    .unwrap_or_else(|| "no key".into())
            ),
            Err(e) => println!("skipping {pid}: {e}"),
        }
    }
    if connected.is_empty() {
        eprintln!("No providers connected. Add keys in the app first.");
        std::process::exit(1);
    }

    let mut report = Report::default();
    report
        .rows
        .push("| Provider | What | Model | Outcome | Cost | Time | Note |".into());
    report.rows.push("|---|---|---|---|---|---|---|".into());

    if args.smoke {
        println!("\n== Smoke: every provider x every category it offers ==");
        smoke(&store, &secrets, &connected, &outputs, &mut report).await;
    }
    let mut film_note = String::new();
    if args.film {
        println!("\n== Film: a short made end to end with the routed crew ==");
        film_note = match film(
            &store,
            &secrets,
            &outputs,
            &mut report,
            FilmOptions::default(),
        )
        .await
        {
            Ok((path, _video_id)) => format!("Film: {}", path.display()),
            Err(e) => format!("Film failed: {e}"),
        };
        println!("{film_note}");
    }

    let budget = store.get_budget_summary().expect("budget");
    let mut md = String::new();
    let _ = writeln!(md, "# ReelMogul live proof\n");
    let _ = writeln!(md, "Providers: {}\n", connected.join(", "));
    let _ = writeln!(
        md,
        "Spent (engine ledger): ${:.2} of ${:.2} cap. Failures: {}.\n",
        f64::from(budget.total_spent_cents) / 100.0,
        args.cap_usd,
        report.failures
    );
    if !film_note.is_empty() {
        let _ = writeln!(md, "{film_note}\n");
    }
    for r in &report.rows {
        let _ = writeln!(md, "{r}");
    }
    std::fs::write(run_dir.join("report.md"), md).expect("write report");
    println!(
        "\nReport: {}\nSpent ${:.2}; {} failures.",
        run_dir.join("report.md").display(),
        f64::from(budget.total_spent_cents) / 100.0,
        report.failures
    );
    if report.failures > 0 {
        std::process::exit(1);
    }
}

async fn smoke(
    store: &StudioStore,
    secrets: &SecretStore,
    connected: &[String],
    outputs: &Path,
    report: &mut Report,
) {
    let models = store.connected_models(secrets).unwrap_or_default();
    let tasks = [
        ProductionTask::Screenplay,
        ProductionTask::DirectorNotes,
        ProductionTask::DesignReference,
        ProductionTask::ShotTake,
        ProductionTask::Dialogue,
        ProductionTask::Score,
        ProductionTask::Sound,
    ];
    for pid in connected {
        let mine: Vec<_> = models
            .iter()
            .filter(|m| &m.provider_id == pid)
            .cloned()
            .collect();
        let mut frame_asset: Option<String> = None;
        for task in tasks {
            let Some(spec) = ai::best_model_for(&mine, task) else {
                continue;
            };
            let prompt = match task {
                ProductionTask::Screenplay => {
                    "Write one sentence: a logline for a short film set in a harbor at night."
                }
                ProductionTask::DirectorNotes => "Propose one note to tighten a slow opening shot.",
                ProductionTask::DesignReference => {
                    "Character reference sheet: a harbor radar operator in her 40s, yellow raincoat, front view, neutral background."
                }
                ProductionTask::ShotTake => {
                    "Slow push-in on a harbor radar screen at night, rain on the window, a green sweep line."
                }
                ProductionTask::Dialogue => "We're late. The ship is already answering.",
                ProductionTask::Score => {
                    "Sparse, tense piano and low strings for a night harbor scene. Instrumental."
                }
                _ => "Rain on a tin roof with distant foghorn.",
            };
            let mut req = SubmitJobRequest::new(task, prompt);
            req.provider_override = Some(pid.clone());
            req.model_override = Some(spec.model_id.clone());
            req.confirm_paid = true;
            req.duration_secs = Some(match task {
                ProductionTask::ShotTake => 4.0,
                ProductionTask::Score => 15.0,
                ProductionTask::Sound => 5.0,
                _ => 0.0,
            })
            .filter(|d| *d > 0.0);
            let mut extras = JobExtras::default();
            if task == ProductionTask::DirectorNotes {
                extras.json_schema = Some(serde_json::json!({
                    "type": "object",
                    "properties": {"note": {"type": "string"}, "hold_seconds": {"type": "number"}},
                    "required": ["note", "hold_seconds"],
                    "additionalProperties": false
                }));
            }
            if task == ProductionTask::ShotTake {
                if !spec.has(ai::Capability::VideoText) {
                    match &frame_asset {
                        Some(f) => extras.start_frame_asset_id = Some(f.clone()),
                        None => continue,
                    }
                }
                extras.audio = ai::AudioIntent::Ambient {
                    description: "rain and a distant foghorn".into(),
                };
            }
            let (res, secs) = run(store, secrets, req, extras).await;
            match res {
                Ok(r) => {
                    let (outcome, cents, mut note) = job_outcome(&r);
                    if task == ProductionTask::DirectorNotes && outcome == "ok" {
                        let valid = r
                            .job
                            .output_text
                            .as_deref()
                            .and_then(|t| serde_json::from_str::<serde_json::Value>(t).ok())
                            .is_some_and(|v| v.get("note").is_some());
                        if !valid {
                            note = "structured output did not match schema".into();
                        }
                    }
                    if task == ProductionTask::DesignReference {
                        frame_asset = r.output_asset.as_ref().map(|a| a.id.clone());
                    }
                    let saved = save_output(
                        store,
                        &r,
                        outputs,
                        &format!("smoke-{pid}-{}", task.as_str()),
                    );
                    let note = if note.is_empty() {
                        saved
                    } else {
                        format!("{note}; {saved}")
                    };
                    report.record(
                        pid,
                        task.as_str(),
                        &spec.model_id,
                        &outcome,
                        cents,
                        secs,
                        &note,
                    );
                }
                Err(e) => report.record(
                    pid,
                    task.as_str(),
                    &spec.model_id,
                    "FAILED",
                    0,
                    secs,
                    &e.replace('|', "/"),
                ),
            }
        }
    }
}
