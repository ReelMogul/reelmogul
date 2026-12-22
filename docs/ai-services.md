# AI services: categories, capabilities, routing and sync

Status: accepted (2026-12). Supersedes the single `execute_generation` match in
`providers.rs` and the per-modality `modality_routes` table.

## Why

Real-world AI providers sell **services in categories**, and no single provider
covers a film. As of 2026-12:

| Category | Anthropic | OpenAI | Google (Gemini API) | Venice |
|---|---|---|---|---|
| Text (write, structured JSON, vision) | yes | yes | yes | yes |
| Image (generate, reference-conditioned) | — | yes | yes | yes |
| Video (t2v, i2v, first/last, refs) | — | — (Sora API shut down 2026-09-24) | yes (Omni, Interactions API) | yes (many models) |
| Joint audio+video (sound generated in sync with picture) | — | — | yes (always on) | yes (per model, optional) |
| Speech (TTS) | — | sunsetting 2027-01-06 | yes (multi-speaker) | yes |
| Music | — | — | yes (Lyria) | yes |
| SFX | — | — | — | yes |

Providers also churn quickly (Veo `predictLongRunning`, Imagen, Sora and OpenAI
TTS were all retired within months). So the studio routes **production tasks**
to **models by capability**, never "pick a vendor", and every model carries a
lifecycle so retiring models are flagged before they fail.

## Vocabulary

- **Provider**: a credential + transport (`demo`, `openai_compat` = local /
  self-hosted, `anthropic`, `openai`, `google`, `venice`).
- **Capability**: one atomic thing a model can do (`text_structured`,
  `image_reference`, `video_image` (start frame), `video_native_audio`, `sfx`…).
- **ModelSpec**: one model's capabilities, constraints (durations, aspect
  ratios, max references, voices), price and lifecycle. Seeded from a researched
  catalog per provider, refreshed by live discovery.
- **ProductionTask**: what the studio is trying to do (`screenplay`,
  `director_notes`, `continuity_review`, `design_reference`, `storyboard_still`,
  `shot_take`, `dialogue`, `score`, `sound`, `decide`, `breakdown`,
  `transcribe`). Each task declares *required* capabilities (all-of groups of
  any-of) and *preferred* capabilities.
- **Verb**: what a task asks a service to do, as a contract of what goes in
  and what comes out (`ai/verbs.rs`, [verbs.md](verbs.md)). Tasks map to
  verbs, verbs to models.
- **Transcribe**: the film's audio into words with their times, for the
  review's dialogue check. Its input is audio, not a prompt, so it does not
  go through `run_job_with`; it opens and closes a job row itself
  (`begin_ledgered_job`, `finish_ledgered_job`), which is where its cost is
  checked against the budget and recorded. The film is heard shot by shot:
  each shot with a line is sent on its own (`review::line_stretches`), all
  under one job. A line is then where its audio is, whatever the model says
  about when: asked for one transcript of a whole film, a speech model's word
  times slide across the music between lines. Shots without a line are not
  sent as a matter of course, because given music and no speech a speech
  model makes words up; the ones either side of a line are sent only when
  that line is not heard in its own shot, to tell out of place from missing.
  If the service stops part way, what was heard is kept and paid for, and
  the shots not listened to are named in the review's notes, not judged.
- **Decide**: a judgement call with a closed set of answers (yes/no, A-D,
  shot numbers) and a one-sentence reason, optionally over images
  (`StudioStore::decide`). Decisions never define the film's look, so they may
  fall back to another connected service. An answer outside the listed choices
  is an error, never a guess.
- **Route**: task → (provider, model). Only qualifying models can be routed.
  The filmmaker's pick on the call sheet always wins and is stored as theirs
  (`task_routes.picked`). The studio has no opinion of its own about which
  model is better: no model and no vendor is ranked by name anywhere in the
  code. Until the filmmaker picks, the default (`ai::ranked_for`) is, in turn:
  a real service before the offline demo; the model that declares more of the
  task's preferred capabilities; one its vendor is not retiring; one its
  vendor's own model list marks as its default for this kind of work
  (`ModelSpec::vendor_marks`, read from Venice's `traits`); the cheaper for
  one typical job (`ProductionTask::typical_units` puts per-token,
  per-character, per-second and per-item prices on one scale); one out of
  preview; the one listed first. A price that is quoted per run or not
  published cannot be compared and sorts last, so Venice's video models,
  which are all priced by quote, tie on price. A default that still
  qualifies is not replaced when a cheaper model is connected later: that
  would change a film's look half way through.
- **Word timings**: `transcribe_word_times` is declared by a transcriber
  whose transcript says when each word was spoken. Transcription prefers it,
  because the review places each line by when its words were heard.

## Scene plan

Analysing a script runs two passes (`StudioStore::breakdown_video`). The
screenplay parser splits it into scenes and shots: it knows who speaks each
line and which names the action spells out. Then the scene plan
(`scene_plan.rs`, task `breakdown`, one structured text call per scene) reads
each scene as a script supervisor would and decides who is visible in every
shot as framed, including characters the script names only by pronoun or role
and those still in the room from earlier, how each line is delivered, and
what the camera sees. The parser gives every shot cut from one paragraph of
action that whole paragraph, so without the plan a close-up of the speaker is
drawn as whatever happened just before it.

Its answer is written onto the shots (`linked_element_ids`, `delivery`,
`description`, `plan_source = scene_plan`), so every shot carries a reference
for everyone in it and its own picture to draw. From then on the shot's cast
is who the plan linked: the film review does not read names out of a planned
shot's text. Two things the script settles outrank the plan: an on-screen speaker is in
their own shot, and a voice-over or off-screen speaker is not. With no text
service, an unreadable answer, or the offline demo, the parser's shots are left
as they are and the result says why. A picture that would show a voice-over
or off-screen speaker is not used. Editing what a shot shows by hand (its
description, its line, who is linked) marks it `plan_source = manual`; a
change of length or lens does not. `delivery` directs the speech take.

## The call sheet for a film

`callsheet.rs` (`StudioStore::film_call_sheet`) answers, for the project in
hand and each studio need: what the film asks of it ("5 frames to board, 1
face to cast"), who is routed for it and at what unit price, and whether that
has been seen to work. Proof is read from the ledger: a need is proven when
the model routed for it has finished a job of that kind, so every still, take
and line a film makes is also its proof, and a failed job shows as a failure
with its reason. `test_need` makes one small real job for a need nothing has
exercised yet. Needs the film uses that nobody is on are listed as a gap with
the fewest connections that would close them (`ai::suggest_connections_for`).
The Production Office shows all of it on the call sheet.

## Reference packs

`refpack::build_pack` chooses and orders a shot's reference images by what
each shows. A character's images are read from the label they are filed under
(`ViewRole`: face front, three-quarter, profile, full body). The pack leads
with the face of whoever speaks on screen, then one view of every other
character chosen for the framing (a face for a close or medium shot, the whole
figure for a wide one), then one view of everything else the shot links, then
second views. Characters are always generated from their own filed references,
never from another shot's output.

A shot links more reference images than most models accept. When they do not
all fit a model's `max_reference_images`, `refpack::fit_to_slots` chooses by
what each image is for: one image of every character first, then one of
everything else the shot links (location, style, props), then second views.
The order of what is kept does not change. A character with no reference is
the one whose face changes, so no character is dropped to keep a second view
of a place.

Every picture sent to a service (a reference, an opening frame, a frame for
the critic) is read through `StudioStore::load_image`, which sends a copy no
heavier than `media::WIRE_IMAGE_MAX_BYTES` (1.5 MB): a JPEG at most 2048
pixels on its long edge. Image models return 2.7K PNGs of nine megabytes;
three of those in one request overran a service's request limit. The stored
picture is never changed.

A video model's moderation sometimes refuses reference pictures (a lifelike
face it takes for a real person's) that it accepts inside an opening frame.
A take refused for what it showed, when it had both a storyboard still and
cast references, is shot once more from the still alone, which already has
the cast in it. The second job's note says the references were refused and
to check the faces; the first stays on the ledger as failed
(`generation::from_the_still_alone`). A still that is refused too is not
asked a third time.

A shot whose latest video take failed says so in the Director's Room
(`StudioStore::list_take_problems`): whether the take was refused, whether it
was also tried from the still alone, what the service said, and what the film
shows instead (the storyboard frame, or an earlier take), with a button to
shoot again. It is read from the shot's take jobs, so it is there after a
restart and whichever way the take was started, and it goes when a take is
shot or uploaded after the failure. The studio does not try a third way on
its own.

## Casting

A character is a Library element; its face is the element's reference images.
`casting.rs` is the path from a name in a script to a face and a voice every
shot holds to.

- **Sheet**: the brief as structured traits (`CharacterTraits`) and a cast
  state: `uncast`, `provisional` (the studio picked so shooting could start),
  `cast` (the filmmaker chose).
- **Casting round**: a handful of headshots for the role on a grey seamless,
  each a `design_reference` job. A round spreads its candidates across
  different faces inside the brief. Candidates are kept, rejected, or called
  back: a call-back round re-photographs kept faces, changed only as the
  round's note says. Casting one makes it the character's face and takes the
  earlier reference pictures off the character.
- **Identity views**: three-quarter, profile and full body, made from the cast
  face by a model that takes reference images, and filed under labels the
  reference pack reads (`ViewRole`).
- **Voice audition**: a line of the character's own (the sides) read in one of
  a speech model's voices. Casting a voice stores it per speech model on a
  Voice element of the character's own. Voices another character already
  speaks in are marked.
- **Cast list and warnings**: what each character lacks (a face, a voice), and
  for a film, which shots that affects. Warnings advise; they never block.

**Provisional casting** (`auto_cast.rs`, `StudioStore::auto_cast`): so a film
can be shot the moment its script is broken down, every character its shots
use who lacks a face or a voice is given one: a brief drafted from the script
(one structured text call for the whole cast), one headshot cast as the face,
a voice no other character speaks in (chosen against the brief by a text
model, else by the voice's description), and a full-length view. What the
studio picks is marked `provisional` and shows up in the cast warnings until
the filmmaker confirms or recasts. It never touches a face or voice already
chosen.

It never spends without a yes. `StudioStore::auto_cast_plan` says who a pass
would cast and about what it would cost, without making or spending anything.
The filmmaker is shown that, and the pass is given the amount they said yes to
(`approved_cents`). A pass whose plan is estimated above what was approved
does nothing and says so; one that reaches the approved amount part way stops
and names who is left. After a script breakdown the Writer's Room asks with
the names and the price, and "Not now" spends nothing. Where every service the
pass would use is free it runs without asking. Character Studio's "Let the
studio cast the rest" carries the price on the button, so the click is the
yes. When the only image service is the offline demo the plan is empty unless
the filmmaker asked (`allow_placeholder`, which that button sets): a colour
card is not a face worth casting on anyone's behalf.
Someone only heard (a narrator) gets a voice and no face. Voices come from
the speech model dialogue is routed to when it lists any, so lines stay on
the model the filmmaker chose. One pass runs over a film at a time, and each
step looks again at the character before touching it, so a face, voice or
brief set by hand while a pass runs is left alone.

**Work in hand** (`storage::InHand`): a headshot, an identity view or a
casting pass that is already under way in this process is not started again
by a second click, a second window or a background pass. The cast list
(`studio_casting`) and each identity frame (`CharacterCasting.identity`,
`in_flight`) say what is under way, so the app does not have to remember.
An identity view is filed only if the face it was made from is still the
character's face.

**In the app**: the Character Studio room (`frontend/src/rooms/CharacterStudioRoom.tsx`,
`frontend/src/components/character/`) holds the brief, the casting contact
sheet, the identity set, the voice desk and the lock. The Storyboard and the
Director's Room show the cast warnings before paid stills and takes; the
notice warns and never blocks.

Recasting a face or a voice marks the stills and takes made with the old one
to redo. Headshots, views and readings land through `finalize_job`
(`casting_candidate`, `identity_view.<view>`, `voice_audition`), so one that
finishes after a restart still takes its place.

## Audio/video sync

A shot with dialogue can be produced two ways:

- **Joint** — a video model with native audio generates picture *and* the spoken
  line (lip-synced) plus ambience in one generation. The take's embedded audio
  is the shot's dialogue; no separate TTS take is mixed.
- **Split** — the video is generated silent or ambience-only, and the line is
  produced by TTS in the character's cast voice and mixed at the shot start.

A cast voice is picked per speech model (`voice_castings`, keyed by Voice
element, provider and model), because one service's models have different
voices. When the routed model does not offer a character's cast voice, the
studio speaks the line on a connected model that does and says so on the job;
when none does, the take is refused. A line is never spoken in a voice nobody
picked. Lines by uncast speakers use the model's default voice.

`shots.sync_strategy` is `auto | joint | split`. `auto` resolves to split: a
video model that speaks in-picture picks its own voice on every take, so a
character would sound different shot to shot. Joint is used only when the shot
is set to it, and needs a routed video model with `video_native_audio` +
`video_lip_sync`.
A shot's length in the cut comes from one rule, `assembly::effective_shot_timing`,
which the review also uses. A separately voiced line sets it: the line as
spoken plus a short handle either side, never past the end of the take. The
line always fits inside its shot (handles give way first, then the last frame
holds), so it is never cut short and never runs over the next line. Shooting a
split shot voices its line first when it has not been voiced (or the line
changed), so "shoot all" produces a film with its dialogue, and the take asks
for the voiced length. With no speech service connected the picture is still
shot.

Takes record `has_audio` and `audio_role` (`none | ambient | dialogue`), and the
master assembler mixes embedded take audio on the dialogue bus (joint) or
ambience bus (split) instead of discarding it.

## Durable remote jobs

Long operations (video, queued audio) return `Submission::Pending(RemoteJob)`.
The job row persists `remote_id` + adapter-private `remote_state_json`; a
background poller resumes them after restart. Completion side-effects (set
storyboard still, create take, attach music) run in one `finalize_job` keyed by
`target_kind`, so a job finished after a restart lands exactly like one that
finished in the foreground. A paid submit that crashed *before* a remote id was
stored is marked failed with cost `unknown`, never blindly resubmitted.

## Adapter contract (Rust)

Each provider module in `crates/reelmogul-core/src/ai/providers/` exposes:

```rust
pub fn catalog() -> Vec<ModelSpec>;
pub async fn verify(ctx: &ProviderCtx) -> Result<VerifyResult, CoreError>;
// Only the categories the provider sells; the dispatcher reports the rest as
// "provider X does not offer Y".
pub async fn text(ctx, model: &ModelSpec, req: &TextRequest) -> Result<TextOutput, CoreError>;
pub async fn image(ctx, model, req: &ImageRequest) -> Result<MediaOutput, CoreError>;
pub async fn video(ctx, model, req: &VideoRequest) -> Result<Submission, CoreError>;
pub async fn speech(ctx, model, req: &SpeechRequest) -> Result<Submission, CoreError>;
pub async fn music(ctx, model, req: &MusicRequest) -> Result<Submission, CoreError>;
pub async fn sfx(ctx, model, req: &SfxRequest) -> Result<Submission, CoreError>;
pub async fn poll(ctx, job: &RemoteJob) -> Result<PollResult, CoreError>;
pub async fn quote(ctx, model, req: &VideoRequest) -> Result<Option<f64>, CoreError>; // exact USD if offered
```

`ProviderCtx.base_url` is always honored so tests point adapters at a local mock
server. Keys travel only in headers, never URLs or logs; failures are mapped to
`ProviderFailureKind` (`auth`, `billing`, `verification`, `rate_limit`,
`model_unavailable`, `safety`, `bad_request`, `upstream`, `network`) so the UI
can give directions instead of raw HTTP errors.
