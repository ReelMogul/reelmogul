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
//! ```
//!
//! Layout under `--out` (default `~/ReelMogul Film Loop`): `cache/` (replayed
//! generations shared by all iterations) and `iter-NNN-<label>/` holding the
//! studio, the film, `review/` (review.json, review.md, frames, contact
//! sheets) and `compare.md` against the previous iteration.

#[path = "common/film.rs"]
mod film;

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use film::{Report, film};
use reelmogul_core::{FilmReview, ReviewOptions, SecretStore, StudioStore};

struct Args {
    out: PathBuf,
    label: String,
    review_existing: Option<PathBuf>,
    cap_usd: f64,
    providers: Vec<String>,
    no_vision: bool,
    no_transcribe: bool,
    /// Fixed screenplay so iterations compare the same story.
    script: Option<PathBuf>,
}

fn parse_args() -> Args {
    let mut a = Args {
        out: PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".into()))
            .join("ReelMogul Film Loop"),
        label: "run".into(),
        review_existing: None,
        cap_usd: 25.0,
        providers: vec!["openai".into(), "venice".into()],
        no_vision: false,
        no_transcribe: false,
        script: None,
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
    ] {
        let change = match (b, n) {
            (Some(b), Some(n)) => delta(n, b),
            _ => String::new(),
        };
        let _ = writeln!(md, "| {name} | {} | {} | {change} |", fmt(b), fmt(n));
    }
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

    let (store, video_id) = match &args.review_existing {
        Some(studio_dir) => {
            let store = StudioStore::open_in_dir(studio_dir).expect("open existing studio");
            // Refresh what each provider offers (e.g. transcription models
            // added since this studio last verified).
            for pid in &args.providers {
                let _ = store.verify_provider(pid, &secrets).await;
            }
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
            for pid in &args.providers {
                match store.verify_provider(pid, &secrets).await {
                    Ok(st) if st.connected => println!("connected {pid}"),
                    Ok(st) => println!(
                        "skipping {pid}: {}",
                        st.check.map(|c| c.message).unwrap_or_default()
                    ),
                    Err(e) => println!("skipping {pid}: {e}"),
                }
            }
            let outputs = iter_dir.join("outputs");
            std::fs::create_dir_all(&outputs).expect("outputs");
            let mut report = Report::default();
            let script = args
                .script
                .as_ref()
                .map(|p| std::fs::read_to_string(p).expect("read --script"));
            let (path, video_id) = film(&store, &secrets, &outputs, &mut report, script.as_deref())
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
                transcribe: !args.no_transcribe,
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
