// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

//! Film test loop: render the "Harbor Light" test film, review it by machine
//! (measurements, transcript, vision critic), and compare the scores with the
//! previous iteration, so software changes can be judged by the films they
//! make. Spends real money; never runs in CI.
//!
//! ```text
//! # Iteration 0: review an already-rendered studio (no render cost)
//! REELMOGUL_LIVE=1 cargo run -p reelmogul-core --example film_loop -- \
//!     --review-existing "<run dir>/studio" --label baseline
//! # Next iterations: render through the shared replay cache, then review
//! REELMOGUL_LIVE=1 cargo run -p reelmogul-core --example film_loop -- --label cast-links
//! # One service only, with a spend cap for the run
//! REELMOGUL_LIVE=1 cargo run -p reelmogul-core --example film_loop -- \
//!     --providers venice --cap-usd 15 --label venice-only
//! # The storyboard only: a cheap pass for judging how shots are composed
//! REELMOGUL_LIVE=1 cargo run -p reelmogul-core --example film_loop -- \
//!     --stills-only --label blocking
//! ```
//!
//! A run uses exactly the services in `--providers` (default
//! `openai,venice`): every other service is switched off for that studio,
//! whatever keys are in the keychain. `--review-existing` changes the studio
//! it is pointed at (its database is upgraded and its services switched), so
//! point it at a copy. It replays earlier answers from the shared cache and
//! may spend up to `--cap-usd` on top of what the studio already spent. Add
//! `--recut` to cut the film again from its existing takes first (free), so
//! a studio rendered by an older version is reviewed as this version cuts it.
//!
//! The studio's own default for each kind of work is the cheapest model that
//! qualifies, which is not what a benchmark wants: films are only comparable
//! when the same models made them. `--pick task=provider:model` (repeatable)
//! is the filmmaker's pick for one task, exactly as on the call sheet. The
//! Harbor Light benchmark has been rendered on Venice with:
//!
//! ```text
//! --pick screenplay=venice:gemini-4-carbon --pick director_notes=venice:gemini-4-carbon \
//! --pick continuity_review=venice:gemini-4-carbon --pick breakdown=venice:gemini-4-carbon \
//! --pick decide=venice:grok-4-3 --pick design_reference=venice:nano-banana-3 \
//! --pick storyboard_still=venice:nano-banana-3 --pick shot_take=venice:seedance-2-0 \
//! --pick dialogue=venice:tts-elevenlabs-turbo-v2-5 --pick score=venice:lyria-3-pro \
//! --pick sound=venice:elevenlabs-sound-effects-v2 \
//! --pick transcribe=venice:openai/whisper-large-v3
//! ```
//!
//! `--stills-only` makes each shot's storyboard still and nothing that costs
//! more: no lines are spoken, no video takes are shot, there is no score and
//! no sound. The film is cut from the stills and reviewed as usual, except
//! that nobody listens for the lines, since none were spoken. The review
//! notes every shot as having no video take. What a still shows (who is in
//! it, where they stand, where they look) is what the take starts from, so
//! this is the cheap way to judge a change to how shots are planned or
//! prompted. Its overall score does not compare with a full render's.
//!
//! Layout under `--out` (default `~/ReelMogul Film Loop`): `cache/` (replayed
//! generations shared by all iterations) and `iter-NNN-<label>/` holding the
//! studio, `outputs/` (the film, `film-prompts.md` with each shot's linked
//! cast, set, blocking and the exact still and video prompts, and each
//! shot's still as `film-shot-NN-still` in its own format), `review/` (review.json,
//! review.md, frames, contact sheets) and `compare.md` against the previous
//! iteration.

#[path = "common/film.rs"]
mod film;

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use film::{FilmOptions, Report, film};
use reelmogul_core::{FilmReview, ReviewOptions, SecretStore, StudioStore};

struct Args {
    out: PathBuf,
    label: String,
    review_existing: Option<PathBuf>,
    /// With `review_existing`: cut the film again from its takes first.
    recut: bool,
    cap_usd: f64,
    providers: Vec<String>,
    no_vision: bool,
    no_transcribe: bool,
    /// Fixed screenplay so iterations compare the same story.
    script: Option<PathBuf>,
    /// Storyboard stills only: nothing spoken, shot, scored or heard.
    stills_only: bool,
    /// The filmmaker's picks: `(task, provider, model)`.
    picks: Vec<(String, String, String)>,
}

fn parse_args() -> Args {
    let mut a = Args {
        out: PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".into()))
            .join("ReelMogul Film Loop"),
        label: "run".into(),
        review_existing: None,
        recut: false,
        cap_usd: 25.0,
        providers: vec!["openai".into(), "venice".into()],
        no_vision: false,
        no_transcribe: false,
        script: None,
        stills_only: false,
        picks: Vec::new(),
    };
    let mut it = std::env::args().skip(1);
    while let Some(flag) = it.next() {
        match flag.as_str() {
            "--out" => a.out = it.next().map(PathBuf::from).unwrap_or(a.out),
            "--label" => a.label = it.next().unwrap_or(a.label),
            "--review-existing" => a.review_existing = it.next().map(PathBuf::from),
            "--cap-usd" => a.cap_usd = it.next().and_then(|v| v.parse().ok()).unwrap_or(25.0),
            "--providers" => {
                a.providers = it
                    .next()
                    .map(|v| v.split(',').map(|s| s.trim().to_string()).collect())
                    .unwrap_or(a.providers)
            }
            "--script" => a.script = it.next().map(PathBuf::from),
            "--pick" => {
                let raw = it.next().unwrap_or_default();
                let pick = raw.split_once('=').and_then(|(task, rest)| {
                    let (provider, model) = rest.split_once(':')?;
                    Some((task.trim(), provider.trim(), model.trim()))
                });
                match pick {
                    Some((t, p, m)) if !t.is_empty() && !p.is_empty() && !m.is_empty() => {
                        a.picks.push((t.to_string(), p.to_string(), m.to_string()));
                    }
                    _ => {
                        eprintln!("--pick wants task=provider:model, got \"{raw}\"");
                        std::process::exit(2);
                    }
                }
            }
            "--recut" => a.recut = true,
            "--stills-only" => a.stills_only = true,
            "--no-vision" => a.no_vision = true,
            "--no-transcribe" => a.no_transcribe = true,
            other => eprintln!("ignoring unknown argument {other}"),
        }
    }
    a.label = a
        .label
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect();
    a
}

/// Turns off every service not named in `--providers` for this studio, so a
/// run uses exactly the services asked for. Without this a key left in the
/// keychain counts as connected, and work is routed to (and billed by) a
/// service nobody listed. The keys themselves are not touched.
/// Routes each picked task to its model, then prints every route. A pick
/// that cannot be honoured stops the run before anything is spent: a film
/// made by other models than the ones asked for compares with nothing.
fn pick_models(store: &StudioStore, secrets: &SecretStore, picks: &[(String, String, String)]) {
    for (task, provider, model) in picks {
        let routed = reelmogul_core::ai::ProductionTask::parse(task)
            .and_then(|t| store.update_task_route(secrets, t, provider, model));
        if let Err(e) = routed {
            eprintln!("cannot pick {provider}:{model} for {task}: {e}");
            std::process::exit(2);
        }
    }
    for r in store.list_task_routes(secrets).unwrap_or_default() {
        let picked = picks.iter().any(|(t, _, _)| t == r.task.as_str());
        println!(
            "route {} -> {}:{} ({})",
            r.task.as_str(),
            r.provider_id,
            r.model_id,
            if picked { "picked" } else { "studio default" }
        );
    }
}

fn use_only(store: &StudioStore, providers: &[String]) {
    for id in reelmogul_core::ai::PROVIDER_IDS {
        if id == "demo" {
            continue;
        }
        let Ok(cfg) = store.get_provider_config(id) else {
            continue;
        };
        let wanted = providers.iter().any(|p| p == id);
        if cfg.enabled != wanted
            && let Err(e) = store.update_provider_config(id, &cfg.base_url, wanted)
        {
            eprintln!(
                "could not switch {id} {}: {e}",
                if wanted { "on" } else { "off" }
            );
        }
    }
}

/// Checks each listed service and says which ones the run can use. With
/// none, there is nothing to render or review with: the run stops and takes
/// its empty iteration folder with it, so the next run does not compare
/// itself against a review no model took part in.
async fn connect(
    store: &StudioStore,
    secrets: &SecretStore,
    providers: &[String],
    iter_dir: &Path,
) {
    let mut connected = 0;
    for pid in providers {
        match store.verify_provider(pid, secrets).await {
            Ok(st) if st.connected => {
                connected += 1;
                println!("connected {pid}");
            }
            Ok(st) => println!(
                "skipping {pid}: {}",
                st.check.map(|c| c.message).unwrap_or_default()
            ),
            Err(e) => println!("skipping {pid}: {e}"),
        }
    }
    if connected == 0 {
        eprintln!(
            "none of the listed services ({}) is connected; add a key in the app's setup, in ~/.config/reelmogul/secrets.env, or in the environment",
            providers.join(", ")
        );
        std::fs::remove_dir_all(iter_dir).ok();
        std::process::exit(2);
    }
}

/// Existing iteration directories, oldest first.
fn iterations(base: &Path) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(base)
        .map(|rd| {
            rd.filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| {
                    p.is_dir()
                        && p.file_name()
                            .and_then(|n| n.to_str())
                            .is_some_and(|n| n.starts_with("iter-"))
                })
                .collect()
        })
        .unwrap_or_default();
    dirs.sort();
    dirs
}

fn load_review(iter_dir: &Path) -> Option<FilmReview> {
    let raw = std::fs::read_to_string(iter_dir.join("review").join("review.json")).ok()?;
    serde_json::from_str(&raw).ok()
}

fn delta(now: f32, before: f32) -> String {
    let d = now - before;
    if d.abs() < 0.05 {
        "=".into()
    } else {
        format!("{d:+.1}")
    }
}

/// Markdown comparison of two reviews, overall and per shot.
fn compare(prev: &FilmReview, cur: &FilmReview, prev_name: &str) -> String {
    let mut md = String::new();
    let _ = writeln!(md, "# Compared with {prev_name}\n");
    let (p, c) = (&prev.scores, &cur.scores);
    let _ = writeln!(md, "| Score | Before | Now | Change |\n|---|---|---|---|");
    let fmt = |v: Option<f32>| v.map_or("n/a".to_string(), |x| format!("{x:.1}"));
    let _ = writeln!(
        md,
        "| Overall | {:.1} | {:.1} | {} |",
        p.overall,
        c.overall,
        delta(c.overall, p.overall)
    );
    for (name, b, n) in [
        ("Identity", p.identity, c.identity),
        ("Wardrobe", p.wardrobe, c.wardrobe),
        ("Location", p.location, c.location),
        ("Adherence", p.adherence, c.adherence),
        ("Composition", p.composition, c.composition),
        ("Artifacts", p.artifacts, c.artifacts),
        ("Dialogue", p.dialogue, c.dialogue),
        ("Holds together", p.continuity, c.continuity),
        (
            "Same face across shots",
            p.cross_shot_identity,
            c.cross_shot_identity,
        ),
        ("One voice per character", p.voice, c.voice),
        ("Pacing", p.pacing, c.pacing),
        ("Only the cast on screen", p.expected_cast, c.expected_cast),
        ("Eyes in the scene", p.eyelines, c.eyelines),
    ] {
        let change = match (b, n) {
            (Some(b), Some(n)) => delta(n, b),
            _ => String::new(),
        };
        let _ = writeln!(md, "| {name} | {} | {} | {change} |", fmt(b), fmt(n));
    }
    let people = |v: Option<u32>| v.map_or("n/a".to_string(), |n| n.to_string());
    let _ = writeln!(
        md,
        "| People nobody called for | {} | {} | |",
        people(p.unexpected_people),
        people(c.unexpected_people)
    );
    let _ = writeln!(
        md,
        "| Looks into the lens | {} | {} | |",
        people(p.lens_stares),
        people(c.lens_stares)
    );
    let judged = |r: &FilmReview| match r.scores.shots_not_judged {
        Some(n) => format!(
            "{} of {}",
            r.shots.len().saturating_sub(n as usize),
            r.shots.len()
        ),
        None => "n/a".to_string(),
    };
    let _ = writeln!(
        md,
        "| Shots whose pictures were judged | {} | {} | |",
        judged(prev),
        judged(cur)
    );
    let _ = writeln!(
        md,
        "\nIssues: {} before, {} now (high severity: {} before, {} now).\n",
        prev.issues.len(),
        cur.issues.len(),
        prev.issues
            .iter()
            .filter(|i| format!("{:?}", i.severity) == "High")
            .count(),
        cur.issues
            .iter()
            .filter(|i| format!("{:?}", i.severity) == "High")
            .count(),
    );
    let _ = writeln!(md, "| Shot | Before | Now | Change |\n|---|---|---|---|");
    for s in &cur.shots {
        let before = prev
            .shots
            .iter()
            .find(|b| b.shot_number == s.shot_number)
            .map(|b| b.score);
        match before {
            Some(b) => {
                let _ = writeln!(
                    md,
                    "| {} | {b:.1} | {:.1} | {} |",
                    s.shot_number,
                    s.score,
                    delta(s.score, b)
                );
            }
            None => {
                let _ = writeln!(md, "| {} | (new) | {:.1} | |", s.shot_number, s.score);
            }
        }
    }
    md
}

#[tokio::main]
async fn main() {
    let args = parse_args();
    if std::env::var("REELMOGUL_LIVE").as_deref() != Ok("1") {
        eprintln!("film_loop spends real money. Set REELMOGUL_LIVE=1 to run it.");
        std::process::exit(2);
    }
    std::fs::create_dir_all(&args.out).expect("create loop folder");
    let previous = iterations(&args.out).last().cloned();
    let n = iterations(&args.out).len();
    let iter_dir = args.out.join(format!("iter-{n:03}-{}", args.label));
    std::fs::create_dir_all(&iter_dir).expect("create iteration folder");
    let secrets = SecretStore::open_default();

    // An existing studio is reviewed as it was rendered.
    let stills_only = args.stills_only && args.review_existing.is_none();
    if args.stills_only && !stills_only {
        eprintln!("--stills-only is for a new render; ignoring it with --review-existing");
    }
    let (store, video_id) = match &args.review_existing {
        Some(studio_dir) => {
            let store = StudioStore::open_in_dir(studio_dir).expect("open existing studio");
            // Replay earlier answers for free, and let this review spend at
            // most the cap on top of what the studio has already spent.
            store
                .set_generation_cache(Some(&args.out.join("cache")))
                .expect("cache");
            let spent = store
                .get_budget_summary()
                .expect("budget")
                .total_spent_cents;
            store
                .update_budget_limit(spent + (args.cap_usd * 100.0).round() as u32)
                .expect("budget");
            use_only(&store, &args.providers);
            // Refresh what each provider offers (e.g. transcription models
            // added since this studio last verified).
            connect(&store, &secrets, &args.providers, &iter_dir).await;
            pick_models(&store, &secrets, &args.picks);
            let project = store
                .list_projects()
                .expect("projects")
                .into_iter()
                .find(|p| p.name == "Harbor Light")
                .expect("Harbor Light project");
            let video = store
                .list_videos(&project.id)
                .expect("videos")
                .into_iter()
                .next()
                .expect("a video");
            std::fs::write(
                iter_dir.join("SOURCE.txt"),
                studio_dir.display().to_string(),
            )
            .ok();
            // What this version would make each shot from, and the stills
            // the studio already holds.
            let outputs = iter_dir.join("outputs");
            std::fs::create_dir_all(&outputs).expect("outputs");
            if let Err(e) = film::write_prompts(&store, &video.id, &outputs) {
                eprintln!("could not write film-prompts.md: {e}");
            }
            film::copy_stills(&store, &video.id, &outputs);
            if args.recut {
                // Same takes, this version's cut: costs nothing, and the
                // review then measures the film this software would make.
                let (master, _) = store
                    .assemble_video_master(&video.id)
                    .unwrap_or_else(|e| panic!("recut failed: {e}"));
                if let Ok(src) = store.cas().blob_path(&master.blob_sha256) {
                    std::fs::copy(src, outputs.join("Harbor Light.mp4")).ok();
                }
                println!("cut the film again from its existing takes");
            }
            (store, video.id)
        }
        None => {
            let store = StudioStore::open_in_dir(iter_dir.join("studio")).expect("open studio");
            store
                .set_generation_cache(Some(&args.out.join("cache")))
                .expect("cache");
            store
                .update_budget_limit((args.cap_usd * 100.0).round() as u32)
                .expect("budget");
            use_only(&store, &args.providers);
            connect(&store, &secrets, &args.providers, &iter_dir).await;
            pick_models(&store, &secrets, &args.picks);
            let outputs = iter_dir.join("outputs");
            std::fs::create_dir_all(&outputs).expect("outputs");
            let mut report = Report::default();
            let script = args
                .script
                .as_ref()
                .map(|p| std::fs::read_to_string(p).expect("read --script"));
            let (path, video_id) = film(
                &store,
                &secrets,
                &outputs,
                &mut report,
                FilmOptions {
                    fixed_script: script.as_deref(),
                    stills_only,
                },
            )
            .await
            .unwrap_or_else(|e| panic!("film failed: {e}"));
            println!(
                "rendered {} (render spend ${:.2}, cache hits cost $0)",
                path.display(),
                f64::from(report.spent_cents) / 100.0
            );
            (store, video_id)
        }
    };

    let review = store
        .review_video(
            &secrets,
            &video_id,
            ReviewOptions {
                vision: !args.no_vision,
                // A film cut from stills has no lines to listen for.
                transcribe: !args.no_transcribe && !stills_only,
                confirm_paid: true,
                out_dir: Some(iter_dir.join("review")),
                ..ReviewOptions::default()
            },
        )
        .await
        .unwrap_or_else(|e| panic!("review failed: {e}"));

    println!(
        "\nReview: overall {:.1}/10, {} issues, review cost ${:.2}",
        review.scores.overall,
        review.issues.len(),
        f64::from(review.cost.cents) / 100.0
    );
    if let Some(n) = review.scores.shots_not_judged.filter(|n| *n > 0) {
        println!(
            "THE PICTURES IN {n} OF {} SHOTS WERE NOT JUDGED: the scores cover only the rest.",
            review.shots.len()
        );
    }
    let score = |v: Option<f32>| v.map_or("n/a".to_string(), |x| format!("{x:.1}"));
    println!(
        "Holds together {}: same face across shots {}, one voice per character {}, pacing {}, only the cast on screen {}, people nobody called for {}, eyes in the scene {}, looks into the lens {}",
        score(review.scores.continuity),
        score(review.scores.cross_shot_identity),
        score(review.scores.voice),
        score(review.scores.pacing),
        score(review.scores.expected_cast),
        review
            .scores
            .unexpected_people
            .map_or("n/a".to_string(), |n| n.to_string()),
        score(review.scores.eyelines),
        review
            .scores
            .lens_stares
            .map_or("n/a".to_string(), |n| n.to_string()),
    );
    for note in &review.notes {
        println!("  note: {note}");
    }
    for issue in review.issues.iter().take(12) {
        println!(
            "  shot {:>2} {:?}/{:?}: {}{}",
            issue.shot_number.map_or("-".into(), |s| s.to_string()),
            issue.severity,
            issue.category,
            issue.detail,
            issue
                .likely_cause
                .as_deref()
                .map_or(String::new(), |c| format!("  [cause: {c}]"))
        );
    }
    if let Some(prev_dir) = previous
        && let Some(prev) = load_review(&prev_dir)
    {
        let name = prev_dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let md = compare(&prev, &review, &name);
        println!("\n{md}");
        std::fs::write(iter_dir.join("compare.md"), md).ok();
    }
    println!("\nIteration folder: {}", iter_dir.display());
}
