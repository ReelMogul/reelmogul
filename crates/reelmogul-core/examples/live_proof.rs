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
use std::time::Instant;

use reelmogul_core::ai::{self, ProductionTask};
use reelmogul_core::{
    CreateElementRequest, CreateVideoRequest, ElementKind, ElementLifecycle, GenerationJobResult,
    JobExtras, JobStatus, SecretStore, StudioStore, SubmitJobRequest,
};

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

#[derive(Default)]
struct Report {
    rows: Vec<String>,
    spent_cents: u32,
    failures: u32,
}

impl Report {
    #[allow(clippy::too_many_arguments)] // one row of the report table
    fn record(
        &mut self,
        provider: &str,
        what: &str,
        model: &str,
        outcome: &str,
        cents: u32,
        secs: f32,
        note: &str,
    ) {
        self.spent_cents += cents;
        if !outcome.starts_with("ok") {
            self.failures += 1;
        }
        let line = format!(
            "| {provider} | {what} | {model} | {outcome} | ${:.2} | {secs:.1}s | {note} |",
            f64::from(cents) / 100.0
        );
        println!("{line}");
        self.rows.push(line);
    }
}

fn job_outcome(r: &GenerationJobResult) -> (String, u32, String) {
    let j = &r.job;
    let cents = j.actual_cost_cents.unwrap_or(0);
    match j.status {
        JobStatus::Completed => {
            let note = if j.cost_unknown {
                "charge not reported"
            } else {
                ""
            };
            ("ok".into(), cents, note.into())
        }
        JobStatus::Running => (
            "still running at provider".into(),
            j.estimated_cost_cents,
            String::new(),
        ),
        _ => (
            "FAILED".into(),
            cents,
            j.error_message
                .clone()
                .unwrap_or_default()
                .replace('|', "/")
                .chars()
                .take(160)
                .collect(),
        ),
    }
}

/// Copies a job's output into the proof folder so it can be inspected.
fn save_output(store: &StudioStore, r: &GenerationJobResult, dir: &Path, stem: &str) -> String {
    if let Some(a) = &r.output_asset
        && let Ok(src) = store.cas().blob_path(&a.blob_sha256)
    {
        let ext = Path::new(&a.filename)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("bin");
        let dst = dir.join(format!("{stem}.{ext}"));
        if std::fs::copy(&src, &dst).is_ok() {
            return dst
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
        }
    }
    if let Some(t) = &r.job.output_text {
        let dst = dir.join(format!("{stem}.txt"));
        let _ = std::fs::write(&dst, t);
        return dst
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
    }
    String::new()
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
        film_note = match film(&store, &secrets, &outputs, &mut report).await {
            Ok(path) => format!("Film: {}", path.display()),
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

async fn run(
    store: &StudioStore,
    secrets: &SecretStore,
    req: SubmitJobRequest,
    extras: JobExtras,
) -> (Result<GenerationJobResult, String>, f32) {
    let t = Instant::now();
    let res = store
        .run_job_with(secrets, req, extras)
        .await
        .map_err(|e| e.to_string());
    (res, t.elapsed().as_secs_f32())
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

async fn film(
    store: &StudioStore,
    secrets: &SecretStore,
    outputs: &Path,
    report: &mut Report,
) -> Result<PathBuf, String> {
    let e = |x: reelmogul_core::CoreError| x.to_string();
    let proj = store
        .create_project_with_description(
            "Harbor Light",
            "A night-shift radar operator and a retired captain realize the lighthouse beam is answering a ship lost decades ago.",
        )
        .map_err(e)?;

    // Cast, location and voices, each with generated reference art, locked.
    let cast = [
        (
            ElementKind::Character,
            "MARA",
            "radar operator in her 40s, yellow raincoat, cropped grey hair, steady eyes",
        ),
        (
            ElementKind::Character,
            "JONAS",
            "retired sea captain in his 70s, navy wool coat, white beard, weathered hands",
        ),
        (
            ElementKind::Location,
            "HARBOR OFFICE",
            "cramped harbor control room at night, green radar screens, rain-streaked windows",
        ),
    ];
    let mut ids = Vec::new();
    for (kind, name, desc) in cast {
        let el = store
            .create_library_element(CreateElementRequest {
                project_id: Some(proj.id.clone()),
                kind,
                name: name.into(),
                description: desc.into(),
                prompt_notes: desc.into(),
                initial_asset_ids: Vec::new(),
            })
            .map_err(e)?;
        let what = if kind == ElementKind::Location {
            "Location reference"
        } else {
            "Character reference sheet"
        };
        let mut req = SubmitJobRequest::new(
            ProductionTask::DesignReference,
            format!("{what}: {name}, {desc}. Cinematic, natural light, no text."),
        );
        req.project_id = Some(proj.id.clone());
        req.confirm_paid = true;
        let (res, secs) = run(store, secrets, req, JobExtras::default()).await;
        let r = res?;
        let (outcome, cents, note) = job_outcome(&r);
        report.record(
            &r.job.provider_id,
            &format!("reference {name}"),
            &r.job.model_id,
            &outcome,
            cents,
            secs,
            &note,
        );
        if let Some(a) = &r.output_asset {
            store
                .add_element_asset(&el.id, &a.id, "front", true)
                .map_err(e)?;
            save_output(
                store,
                &r,
                outputs,
                &format!("film-ref-{}", name.to_lowercase().replace(' ', "-")),
            );
        }
        store
            .set_element_lifecycle(&el.id, ElementLifecycle::Locked)
            .map_err(e)?;
        ids.push((name, el.id));
    }
    for (name, voice_desc, voices) in [
        (
            "MARA",
            "low, warm, slightly hoarse alto; calm under pressure",
            [
                ("google", "Kore"),
                ("venice", "af_bella"),
                ("openai", "marin"),
            ],
        ),
        (
            "JONAS",
            "deep, slow baritone with a gravelly edge",
            [
                ("google", "Charon"),
                ("venice", "am_adam"),
                ("openai", "cedar"),
            ],
        ),
    ] {
        let voice = store
            .create_library_element(CreateElementRequest {
                project_id: Some(proj.id.clone()),
                kind: ElementKind::Voice,
                name: format!("{name} voice"),
                description: voice_desc.into(),
                prompt_notes: voice_desc.into(),
                initial_asset_ids: Vec::new(),
            })
            .map_err(e)?;
        if let Some((_, cid)) = ids.iter().find(|(n, _)| *n == name) {
            store
                .cast_character_voice(cid, Some(&voice.id))
                .map_err(e)?;
        }
        for (p, v) in voices {
            let _ = store.set_voice_casting(&voice.id, p, v);
        }
    }

    // Screenplay drafted around the locked cast.
    let t = Instant::now();
    let draft = store
        .draft_screenplay(
            secrets,
            &proj.id,
            None,
            "Exactly two short scenes in the HARBOR OFFICE at night. MARA notices the beam answering a ghost signal; JONAS recognizes the ship's call sign. At most three action paragraphs and three dialogue lines per scene.",
            0.75,
            true,
        )
        .await
        .map_err(e)?;
    report.record(
        &draft.job.job.provider_id,
        "screenplay",
        &draft.job.job.model_id,
        "ok",
        draft.job.job.actual_cost_cents.unwrap_or(0),
        t.elapsed().as_secs_f32(),
        &format!("{} scenes", draft.scene_count),
    );
    std::fs::write(outputs.join("film-screenplay.fountain"), &draft.text)
        .map_err(|x| x.to_string())?;

    let video = store
        .create_video(CreateVideoRequest {
            project_id: proj.id.clone(),
            title: "Harbor Light".into(),
            synopsis: String::new(),
            script_text: draft.text.clone(),
        })
        .map_err(e)?;
    let detail = store
        .analyze_and_populate_video(&video.id, true)
        .map_err(e)?
        .detail;
    // Shoot every shot (bounded for budget safety); unshot shots would fall
    // back to placeholder slates in the cut.
    const MAX_SHOTS: usize = 16;
    println!(
        "{} shots parsed; shooting the first {}",
        detail.shots.len(),
        detail.shots.len().min(MAX_SHOTS)
    );

    for shot in detail.shots.iter().take(MAX_SHOTS) {
        let label = format!("shot {}", shot.shot_number);
        let t = Instant::now();
        match store.generate_shot_still(secrets, &shot.id, true).await {
            Ok(r) => {
                let (o, c, n) = job_outcome(&r);
                report.record(
                    &r.job.provider_id,
                    &format!("{label} still"),
                    &r.job.model_id,
                    &o,
                    c,
                    t.elapsed().as_secs_f32(),
                    &n,
                );
            }
            Err(x) => report.record(
                "-",
                &format!("{label} still"),
                "-",
                "FAILED",
                0,
                t.elapsed().as_secs_f32(),
                &x.to_string(),
            ),
        }
        let t = Instant::now();
        let take = store
            .generate_shot_take(secrets, &shot.id, "video", true)
            .await;
        let speaks = match take {
            Ok(r) => {
                let (o, c, n) = job_outcome(&r.job_result);
                let role = r
                    .take
                    .as_ref()
                    .map(|t| t.audio_role.clone())
                    .unwrap_or_default();
                report.record(
                    &r.job_result.job.provider_id,
                    &format!("{label} take"),
                    &r.job_result.job.model_id,
                    &o,
                    c,
                    t.elapsed().as_secs_f32(),
                    &format!("audio: {role} {n}"),
                );
                role == "dialogue"
            }
            Err(x) => {
                let msg = x.to_string();
                // No connected video service is a coverage gap (the cut falls
                // back to the still), not a failure, as for score and sound.
                if ai::failure_kind_of(&msg) == Some(ai::ProviderFailureKind::NotConnected) {
                    println!("{label} take: no connected video service; using the still");
                } else {
                    report.record(
                        "-",
                        &format!("{label} take"),
                        "-",
                        "FAILED",
                        0,
                        t.elapsed().as_secs_f32(),
                        &msg,
                    );
                }
                false
            }
        };
        if !shot.dialogue_line.trim().is_empty() && !speaks {
            let t = Instant::now();
            match store
                .generate_shot_take(secrets, &shot.id, "speech", true)
                .await
            {
                Ok(r) => {
                    let (o, c, n) = job_outcome(&r.job_result);
                    report.record(
                        &r.job_result.job.provider_id,
                        &format!("{label} dialogue"),
                        &r.job_result.job.model_id,
                        &o,
                        c,
                        t.elapsed().as_secs_f32(),
                        &n,
                    );
                }
                Err(x) => report.record(
                    "-",
                    &format!("{label} dialogue"),
                    "-",
                    "FAILED",
                    0,
                    t.elapsed().as_secs_f32(),
                    &x.to_string(),
                ),
            }
        }
    }

    for (modality, what) in [("music", "score"), ("sfx", "sound")] {
        let t = Instant::now();
        match store
            .generate_video_audio_track(secrets, &video.id, modality, "", true)
            .await
        {
            Ok((_, r)) => {
                let (o, c, n) = job_outcome(&r);
                report.record(
                    &r.job.provider_id,
                    what,
                    &r.job.model_id,
                    &o,
                    c,
                    t.elapsed().as_secs_f32(),
                    &n,
                );
            }
            Err(x) => {
                let msg = x.to_string();
                // Not having a sound-effects service is a coverage gap, not a failure.
                if ai::failure_kind_of(&msg) == Some(ai::ProviderFailureKind::NotConnected) {
                    println!("{what}: no connected service ({msg})");
                } else {
                    report.record("-", what, "-", "FAILED", 0, t.elapsed().as_secs_f32(), &msg);
                }
            }
        }
    }

    let (master, _) = store.assemble_video_master(&video.id).map_err(e)?;
    let src = store.cas().blob_path(&master.blob_sha256).map_err(e)?;
    let dst = outputs.join("Harbor Light.mp4");
    std::fs::copy(&src, &dst).map_err(|x| x.to_string())?;
    Ok(dst)
}
