// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

//! Shared by the live-proof and film-loop examples: the "Harbor Light" test
//! film recipe and a small run report. Included with `#[path]`.

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::time::Instant;

use reelmogul_core::ai::{self, ProductionTask};
use reelmogul_core::{
    AutoCastOptions, CreateElementRequest, CreateVideoRequest, ElementKind, ElementLifecycle,
    GenerationJobResult, JobExtras, JobStatus, SecretStore, StudioStore, SubmitJobRequest,
};

#[derive(Default)]
pub struct Report {
    pub rows: Vec<String>,
    pub spent_cents: u32,
    pub failures: u32,
}

impl Report {
    #[allow(clippy::too_many_arguments)] // one row of the report table
    pub fn record(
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

pub fn job_outcome(r: &GenerationJobResult) -> (String, u32, String) {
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
pub fn save_output(store: &StudioStore, r: &GenerationJobResult, dir: &Path, stem: &str) -> String {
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

pub async fn run(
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

/// Makes the test film. With `fixed_script`, the screenplay is used as given
/// instead of drafted, so loop iterations compare the same story.
pub async fn film(
    store: &StudioStore,
    secrets: &SecretStore,
    outputs: &Path,
    report: &mut Report,
    fixed_script: Option<&str>,
) -> Result<(PathBuf, String), String> {
    let e = |x: reelmogul_core::CoreError| x.to_string();
    let proj = store
        .create_project_with_description(
            "Harbor Light",
            "A night-shift radar operator and a retired captain realize the lighthouse beam is answering a ship lost decades ago.",
        )
        .map_err(e)?;

    // The characters are only named and described here. Their faces and
    // voices come from the studio's own casting once the script is broken
    // down, as they would for a filmmaker who has cast nobody yet. The
    // location gets reference art and is locked.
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
        if kind == ElementKind::Character {
            continue;
        }
        let mut req = SubmitJobRequest::new(
            ProductionTask::DesignReference,
            format!(
                "Location reference: {name}, {desc}. The place alone, with nobody in it. \
                 Cinematic, natural light, no text."
            ),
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
    }

    // Screenplay: fixed (loop iterations) or drafted around the locked cast.
    let script_text = match fixed_script {
        Some(text) => text.to_string(),
        None => {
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
            draft.text
        }
    };
    std::fs::write(outputs.join("film-screenplay.fountain"), &script_text)
        .map_err(|x| x.to_string())?;

    let video = store
        .create_video(CreateVideoRequest {
            project_id: proj.id.clone(),
            title: "Harbor Light".into(),
            synopsis: String::new(),
            script_text: script_text.clone(),
        })
        .map_err(e)?;
    // The product's own path: parse the script, then plan who is on screen.
    let breakdown = store
        .breakdown_video(secrets, &video.id, true, true)
        .await
        .map_err(e)?;
    if let Some(plan) = &breakdown.scene_plan {
        println!(
            "scene plan: {} scenes planned, {} shots changed, ${:.2}",
            plan.scenes_planned,
            plan.shots_changed,
            f64::from(plan.cents) / 100.0
        );
        for note in &plan.notes {
            println!("  note: {note}");
        }
        report.spent_cents += plan.cents;
    }
    // The product's own casting: a brief, a face, a voice of their own and
    // a full-length view for every character the shots use.
    let t = Instant::now();
    let casting = store
        .auto_cast(
            secrets,
            &proj.id,
            AutoCastOptions {
                approved_cents: 300,
                confirm_paid: true,
                allow_placeholder: false,
            },
        )
        .await
        .map_err(e)?;
    report.record(
        "studio",
        "auto-cast",
        "",
        if casting.notes.is_empty() {
            "ok"
        } else {
            "partial"
        },
        casting.cents,
        t.elapsed().as_secs_f32(),
        &format!(
            "faces: {}; voices: {}; full-length views: {}",
            casting.faces.join(", "),
            casting.voices.join(", "),
            casting.views.join(", ")
        ),
    );
    for note in &casting.notes {
        println!("  casting note: {note}");
    }
    for member in store.cast_list(&proj.id).map_err(e)? {
        let c = store.character_casting(&member.element_id).map_err(e)?;
        println!(
            "cast {}: {:?}, views {:?}, voice {}",
            member.name,
            member.cast_state,
            member.views,
            c.voices
                .iter()
                .map(|v| format!("{}/{}", v.model_id, v.voice_id))
                .collect::<Vec<_>>()
                .join(", ")
        );
        for a in &c.element.assets {
            if let Ok(src) = store.cas().blob_path(&a.asset.blob_sha256) {
                let ext = Path::new(&a.asset.filename)
                    .extension()
                    .and_then(|x| x.to_str())
                    .unwrap_or("png");
                let stem = format!(
                    "film-cast-{}-{}",
                    member.name.to_lowercase().replace(' ', "-"),
                    a.angle_label.to_lowercase().replace([' ', ','], "-")
                );
                let _ = std::fs::copy(&src, outputs.join(format!("{stem}.{ext}")));
            }
        }
    }
    let detail = store.get_video_detail(&video.id).map_err(e)?;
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
        // The line first: the cut gives a shot the line as spoken plus its
        // handles, and the video take is shot to that length. A shot set to
        // joint sync has its line performed by the video model instead.
        let has_line = !shot.dialogue_line.trim().is_empty();
        if has_line && shot.sync_strategy != "joint" {
            let t = Instant::now();
            match store
                .generate_shot_take(secrets, &shot.id, "speech", true)
                .await
            {
                Ok(r) => {
                    let (o, c, n) = job_outcome(&r.job_result);
                    let note = r.job_result.job.note.clone().unwrap_or(n);
                    report.record(
                        &r.job_result.job.provider_id,
                        &format!("{label} dialogue"),
                        &r.job_result.job.model_id,
                        &o,
                        c,
                        t.elapsed().as_secs_f32(),
                        &note,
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
        match take {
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
    Ok((dst, video.id.clone()))
}
