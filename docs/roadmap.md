# Roadmap: films that hold together, a character studio, and frictionless AI services

Status: proposed (2026-12-22); direction confirmed by the founder the same day
(see Decided). Phases 0 and 1 are built (see Built so far); nothing else below
is built unless a table says so.
Builds on [ai-services.md](ai-services.md) and [architecture.md](architecture.md).
Competitor facts are vendor-stated as of 2026-12; verify before building on them.

## The one idea

A film holds together when every shot is made from the same locked facts: who
is in it, what they look and sound like, where they stand and where they look.
Today those facts live in per-shot prose prompts. The MVP therefore makes shots
that are correct alone and wrong together.

The three tracks move those facts into structured, locked, checked objects and
make sure every model receives them.

```text
  Track B  Character Studio          Track C  AI services
  locked face, looks, voice          verbs, model facts, connecting, Cloud
            \                              /
             v                            v
          Track A  Continuity
          scene plan -> reference pack -> generate -> check -> re-roll
```

- B produces the assets A sends on every shot.
- C tells A what each model can accept (how many references, voice reference,
  lip sync, multi-shot) and supplies the cheap "decide" calls A's checks need.
- A is what the audience sees. It leads; B and C are sequenced to feed it.

## Decided (2026-12-22)

| Question | Decision |
|---|---|
| Which track leads | Continuity. Character Studio ships in slices timed to feed it; Cloud starts as groundwork |
| Unlocked cast before paid video | Warn only. The studio shows who is unlocked and what that risks, and never blocks |
| Real people in Character Studio | Synthetic only at first: generated faces, designed or library voices |
| First film type | Photoreal dialogue drama, the hardest case |
| Where Character Studio lives | Its own room in Preproduction. The Library lists characters; the Studio is where they are cast |
| Provisional auto-casting | Yes. Uncast characters get a provisional face and voice, marked as the studio's pick until reviewed. Where that costs money the studio asks first, every time, with the price. Where every service is free it goes ahead |
| How a model is chosen for a job | The filmmaker's pick, always. The studio does not rate models: no model or vendor is ranked by name in the code. Until the filmmaker picks, the default is the model that declares the most of what the job asks for, then the one its vendor's own list marks as its default, then the cheapest |
| A take the video model refuses twice | The film holds on the storyboard frame, and the shot says so: what was refused, what the service said, and a button to shoot again. The studio does not try a third way on its own |
| Verb wire form | Published now as a schema in `specs/`, ahead of anything that speaks it |
| How Cloud is paid for | Tiered monthly plans plus pay as you go; a plan can overflow into pay as you go if the user opts in |

## Where we are

| Area | Exists today | Missing |
|---|---|---|
| Breakdown | Deterministic screenplay parser; one close-up per line | Who is present, coverage plan, blocking, delivery, V.O./O.S. |
| Shot model | Framing, lens, movement, linked elements, sync strategy | Axis, screen side, eyeline, wardrobe per scene, scene master, seeds |
| References | First 2 images per linked element, max 6, location first | Role-aware selection; cast refs dropped on Venice when a still exists |
| Characters | Library element with free-text angle labels, draft/approved/locked, per-provider voice id | Structured identity set, looks, auditions, screen tests, per-model voice |
| Audio | One TTS call per line, placed at shot start; one music bed per video | Scene dialogue, measured timing, J/L cuts, ducking, room tone, lip sync |
| Review | Vision critic in `review.rs`, used only by `film_loop` | Cross-shot identity, unlinked-person penalty, eyeline check, UI |
| AI services | 19 capabilities, 9 tasks, 6 needs, 7 providers, call sheet, proven setup gate, spend guard, render batches | A "decide" verb, lip sync, voice design, quality ranking, aggregators, Cloud |

(This table is the state before phases 0 and 1.)

## Built so far

| Step | What exists | Where |
|---|---|---|
| A0 Measure | The critic names every person on screen as a cast member, an extra or a stranger, and a stranger is a high-severity fault. A cross-shot pass compares each character's appearances with their reference. Voice and pacing checks read the takes. The film is heard shot by shot, so a line is placed by the audio it is in. The critic says where each person's eyes are (in the scene, on the lens, hidden); a look into the lens that the blocking did not ask for is a high-severity fault and caps the shot's adherence. The scorecard adds "holds together" (same face, one voice, pacing, only the cast on screen, eyes in the scene) and says how many shots nobody could judge | `review.rs` |
| A1 Cheap fixes | Cast references go to Venice as reference-to-video; voices are cast per speech model; the assembler and the review share one shot length; V.O. and O.S. stay on the speaker | `venice.rs`, `takes.rs`, `assembly.rs` |
| A2 Scene plan (presence and picture) | A script supervisor's pass per scene sets who is on screen in each shot (pronouns, listeners, non-speakers), each line's delivery, and what the camera sees in that shot. The parser's result stands when the pass fails or only the offline demo is connected. Coverage is not built | `scene_plan.rs` |
| A2 Scene plan (blocking) | The same pass lays the scene's set out once (where its fixed things are, with nobody in it) and blocks every shot in it: where the camera is, where each person is and on which side of frame, what each looks at and which way that is on screen, what is in front of them and behind. Eyelines are then settled by rule so two people who face each other look opposite ways from shot to shot. A later scene in the same place is given the earlier set. Every still and video prompt says all of it, after the framing, and ends by saying nobody looks into the lens. A face reference is sent as a face only: stance and gaze come from the words. A scene's set and a shot's blocking can be edited in the Storyboard | `blocking.rs`, `scene_plan.rs`, `production.rs`, `BlockingEditor.tsx` |
| A3 Reference pack | References are chosen by view and framing: the speaker's face first, one view of every other character, then everything else, sized to the model's slots. No face crops by camera angle, no scene master yet | `refpack.rs` |
| B1 Character Studio | A room with the brief, the character's sides, casting rounds on a contact sheet (keep, pass, call back, cast), the identity set (front, three-quarter, profile, full length), voice auditions on the character's own lines, confirm and lock. After a script breakdown the studio offers to cast provisionally, with the price, and waits for a yes when it costs money. The Storyboard and Director's Room warn about uncast characters and never block | `casting.rs`, `auto_cast.rs`, `frontend/src/components/character/` |
| C1 Verbs | Thirteen verbs with what goes in, what comes out and what a model must declare; Decide and Transcribe are tasks on the ledger. Converse is not a task. The wire form is a schema in `specs/`; nothing speaks it yet | `ai/verbs.rs`, [verbs.md](verbs.md), `specs/rmverbs.schema.json` |
| C2 Call sheet | For the film in hand: what it asks of each department, who is on it, unit price, proof read from finished jobs, a test for any department, and the fewest connections that close a gap. Every qualifying model is listed with its price; a line the filmmaker picked is marked as theirs | `callsheet.rs`, `CallSheet.tsx` |
| C1 Routing | No model or vendor is ranked by name. Defaults go by declared capabilities, the vendor's own default mark and price (`ai::ranked_for`); word timings are a declared capability | `ai/routing.rs`, [ai-services.md](ai-services.md) |
| A0 Refused takes | A shot whose latest take failed says so in the Director's Room, with what the service said, what the film shows instead and a button to shoot again | `takes.rs`, `DirectorsRoom.tsx` |

### Measured on the benchmark film

Harbor Light (two characters, eleven shots, five lines), rendered on one
service (Venice) on 2026-12-22 from the same script with the code as it stood
at the end of phase 0 and at the end of phase 1, both judged by the same
review code.

| | End of phase 0 | End of phase 1 |
|---|---|---|
| Overall | 6.8 | 7.4 |
| Identity | 5.8 | 7.0 |
| Adherence to the script | 4.5 | 5.3 |
| Only the cast on screen | 6.4 | 10.0 |
| People nobody called for | 4 | 0 |
| Same face across shots | 10.0 | 10.0 |
| One voice per character | 10.0 | 10.0 |
| Lines heard in their shots | 5 of 5 | 5 of 5 |
| High-severity issues | 11 of 38 | 4 of 31 |
| Shots with a video take | 10 of 11 | 10 of 11 |

Phase 1's exit test is met on this film: one face and one voice per character
in every shot, and nobody on screen the script did not call for. Phase 0
already held each face steady once it was linked; what phase 1 removed is the
stranger at the desk, the speaker's close-up drawn as a two-shot or as a pair
of hands, and the listener left out of the frame.

What still fails, in order of how much it shows:

- The film scores 7.4, not 9. Adherence is the weakest mark: a lighthouse
  that should flash long, short, long stays lit or goes dark, and one take
  barely moves. Timed action inside a shot is not something a prompt
  reliably gets.
- One take in eleven is refused by the video model's moderation, with the
  cast's references and again from the still alone, so that shot is a held
  frame. The engine falls back once and then stops, and the shot now says
  what happened and offers to shoot again.
- The room is not the same room from every angle: the last shot grows a
  bulkhead the others do not have. The blocking half of A2 is built since
  (below) and puts the windows, console and door on the same walls in
  every shot; A4 (a scene master) is still unbuilt, so the room's details
  are redrawn each time.
- Wardrobe drifts in the details: the raincoat is zipped in one shot and
  open in the next, and gains drawstrings. That is B2 (looks), unbuilt.

Found by rendering and fixed along the way: reference pictures went out at
nine megabytes each and overran the request limit; a review whose critic
failed still printed a flattering score; a location's reference picture with
a man in it put that man in three shots; a video model's moderation refuses
some lifelike faces as references, and says so on the first poll, not when
the take is queued; a transcript of the whole film slid lines out of their
shots, and over music alone the speech model made words up; every shot cut
from one paragraph of script was drawn as the whole paragraph.

### Blocking, measured on stills

The same film's eleven storyboard stills, drawn on Venice on 2026-12-22
before and after the blocking half of A2, both judged by the same review
code. No video was made, so the overall mark (3.0 both times) says only
that nothing moves.

| | Before | After |
|---|---|---|
| Eyes in the scene | 9.1 | 10.0 |
| Looks into the lens | 1 | 0 |
| Only the cast on screen | 10.0 | 10.0 |
| Composition | 5.8 | 5.9 |
| Location | 6.6 | 5.6 |

The critic's count understates what changed. Before, the four speaking
close-ups were frontal heads against the window wall, the eyes a few
degrees off the lens, and the window was behind whoever was in the shot.
After, MARA's eyes are on the radar scope or the lighthouse, JONAS and
MARA look opposite ways in their singles, and the windows, the console and
the door are on the same walls in all eleven shots.

What still fails:

- Three of five close-ups are drawn as medium shots. Saying the framing
  before the room fixed two of them.
- Location is marked down: the room now follows the plan's set, not the
  location's reference picture, where the two differ. A scene master (A4)
  would make them one thing.
- A model that thinks before it writes can spend a plan's whole allowance
  thinking. The plan asks for more room and asks once more when cut off;
  the Google and Ollama adapters do not yet report a cut-off answer.

Found by rendering and fixed along the way: a set that said where MARA
sits put a woman in a shot of the empty room; the second scene's plan came
back as the first third of its JSON and was handed on as whole, so six
shots were drawn unplanned.

## Track A: Continuity

Ordered by impact per effort. Each step is testable on the fixed benchmark
script before the next starts.

| Step | What changes | Why |
|---|---|---|
| A0 Measure | Critic compares every cast member across all shots, scores an unlinked or unexpected person as a high-severity fault, checks eyelines against the blocking log, checks one voice per character, checks dead air and clipped lines. Scorecard saved per render. | In the 2026-12-17 render the critic scored identity 9.8/10 while the lead changed face. Nothing else can be tuned until the critic sees it. |
| A1 Cheap fixes | Send cast references on Venice (reference-to-video, or start frame plus refs); correct lip-sync and reference-slot flags; rank TTS by quality; assemble on real take and audio lengths. | Known defects, no design needed. |
| A2 Scene plan | An LLM "script supervisor" pass replaces the regex breakdown: characters present per scene and shot (pronouns, listeners, non-speakers), coverage (master, over-shoulder, singles, reactions, inserts), blocking per scene (axis of action, each character's side of frame, eyeline target), delivery from parentheticals, V.O./O.S. kept. Parser stays as the offline fallback. | A single close-up per line cannot cut together. Blocking has nowhere to live today. |
| A3 Reference pack | One resolver builds each shot's references by role, sized to the routed model's slots: face crops chosen for the camera angle, full body in the scene's look, location plate, scene master frame as layout. Always from canonical locked sources, never from the previous shot's output. | Models hold identity from separate, role-labelled references. Chaining outputs compounds drift. |
| A4 Sound first | Dialogue is generated per scene as one conversation in per-model cast voices. Measured line lengths set shot lengths (line plus handles, rounded to the model's duration tiers). Lip strategy per shot: joint with a voice reference, audio-driven video, or a lip-sync pass. Assembly gains J/L cuts, ducking, continuous room tone, per-scene beds. | Word-count timing and per-line TTS produce the metronome effect. |
| A5 Master first | Approve one master frame per scene; derive every coverage still from it with a reference-conditioned edit and the blocking log. Review a scene's stills as one board before any video is paid for. | Lighting, set and positions are decided once per scene instead of re-rolled per shot. |
| A6 Supervise | The critic becomes a Screening Room report that names the failing attribute per shot. Auto re-roll (best of two, one targeted correction) inside a budget the user authorizes once. | Catch faults before the cut; spend stays under user control. |
| A7 Scene takes | Optional multi-shot generation: one take covers a run of shots where the model supports timestamped cuts, then is split. | Strongest within-scene coherence available; needs takes that span shots, so it comes last. |

Data model additions (schema and `.rmproject` spec):

- `Scene`: location element id, cast list with a look per character, blocking
  (axis, positions), master frame, dialogue track.
- `Shot`: subjects with side and eyeline, coverage role and the master it
  derives from, delivery, measured line length, seed.
- `ShotGroup` (A7): a run of shots produced by one take.

## Track B: Character Studio

Competing tools stop at "save some images as an element". None has staged
approvals, version history, wardrobe across a script, or a test on the real
video model. The studio follows the path a production already uses.

| Department | The filmmaker does | The studio keeps |
|---|---|---|
| Brief | Reviews the role drawn from the script and Bible: age, build, manner, arc, the scenes they are in | Structured traits; the character's sides (their own lines) |
| Casting | Runs a casting call: a sheet of generated candidate headshots from the brief, or a library actor. Keeps a few, calls them back with notes, compares finalists beside their scene partner | Rounds, selects, rejected candidates; an identity set of separate face views |
| Looks | Fits costumes, hair and makeup onto the cast face. Assigns a look to each scene on a wardrobe plot the script pre-fills | `Look` = identity x costume x hair/makeup x state (soaked, injured, older), with its own reference views |
| Voice | Hears candidate voices read the character's real lines against the face. Picks from a library or designs one from a description | A portable voice: sample audio, design text, an id per model |
| Screen test | Shoots a few seconds on the routed video model: this look, the project's lens and lighting, a real line in the cast voice | The clip, the model, and the critic's verdict per attribute |
| Lock | Approves a revision. Later changes fork a new one and list the shots and cost affected | Immutable revision pinned by every shot |

Principles:

- A character is locked when proven on the production models, the same rule
  the setup gate applies to services.
- Characters stay Library elements. The studio is a workflow over them, and a
  locked character exports as an `.rmlibrary` actor pack.
- Nothing is blocked. Before paid video the studio lists the on-screen
  characters that are not locked and what that risks, then proceeds if asked.
- One-click films still work: for characters the filmmaker never opens, the
  studio casts a provisional face and voice so every shot has references.
- Synthetic only at first. Casting from a real person's photo or cloning a
  recorded voice is a later decision and will need consent records.

Phases: B1 brief, casting, identity set, voice audition, lock. B2 looks,
wardrobe plot, screen test. B3 state variants, pair tests, actor-pack export.

### Design direction

Follows the existing language: dark room, amber accent, paper props set in
Courier Prime, tally red reserved for the render lamp. No new typefaces.

| Token | Value | Role |
|---|---|---|
| Canvas | `#0b0b0e` | The room (existing) |
| Seamless | `#77777c` | Backdrop every headshot is generated on, and the tile behind it |
| China marker | `#f59e0b` | Selects circled on the sheet (the existing accent) |
| Paper | `#ecebe5` | The character's sides (existing prop) |
| Ink | `#1f1d1a` | Type on paper (existing) |

Type: system sans for controls; Courier Prime only on paper (sides, slate
lines), where it is the screenplay's own face.

The one bold element is the casting contact sheet. Candidates are generated
flat-lit on grey seamless so they compare fairly and make clean references.
Keeping a candidate draws a hand-made amber ring around the frame, as a china
marker does on a real sheet. Everything around it stays quiet.

Rejected first draft: a six-step wizard of rounded cards over an image grid.
It is what every element editor looks like and says nothing about casting.

```text
 Cast          Mara Voss      Brief  Casting  Looks  Voice  Screen test  Lock
+-----------+ +--------------------------------------------+ +----------------+
| Mara      | | Second round            12 shown, 3 kept   | | Mara's sides   |
|  4 of 6   | | [ 01 ] ( 02 ) [ 03 ] [ 04 ] ( 05 ) [ 06 ]  | | (paper)        |
| Jonas     | | [ 07 ] [ 08 ] ( 09 ) [ 10 ] [ 11 ] [ 12 ]  | | Sc 3           |
|  1 of 6   | |            ( ) = circled, kept             | | Nothing out    |
| Keeper    | |                                            | | there, Jonas.  |
|  not cast | | Note for the next round                    | | Sc 7 ...       |
|           | | "Older, weathered, keep 05's eyes"         | |                |
|           | | [Call back the 3 kept]  [Start over]       | | In 9 of 14     |
+-----------+ +--------------------------------------------+ | scenes         |
                                                             +----------------+
```

```text
 Looks for Mara                                        [Fit a costume]
 +----------+  +----------+  +----------+
 |  photo   |  |  photo   |  |  photo   |
 | Wool     |  | Oilskin  |  | Oilskin, |
 | jumper   |  |          |  | soaked   |
 | Sc 1-4   |  | Sc 5-9   |  | Sc 10-12 |
 +----------+  +----------+  +----------+

 Wardrobe plot      1  2  3  4  5  6  7  8  9  10 11 12 13 14
 Mara               wool------  oilskin-------  soaked--  ?  ?
 Jonas              greatcoat--------------------------------
 ? = no look chosen; the storyboard will use the first look
```

```text
 Screen test
 +------------------------------+   Mara, oilskin
 |                              |   Take 2, 35 mm, lantern key
 |         4 second clip        |   "Nothing out there, Jonas."
 |                              |   Voice: Wren
 +------------------------------+
 Face matches her headshots      yes
 Wardrobe matches the look       yes
 Lips follow the line            no     [Shoot again with lip sync]

 [Lock Mara, revision 3]   Pins her face, 3 looks and voice for every shot.
```

## Track C: AI services

### Verbs

A verb is a typed contract: what goes in, what comes out, and the facts a
model must declare to qualify. Needs (user words) map to tasks, tasks to verbs,
verbs to models. The contract is published in `specs/` so Cloud, aggregators
and self-hosted gateways all implement the same thing.

| Verb | In | Out | Today |
|---|---|---|---|
| Write | text, images | text | yes |
| Structure | text | JSON to a schema | yes |
| Decide | any of text, image, audio, video | yes/no or one of A-D, with a reason | partial (image only, no task for audio or video) |
| Picture | text | image | yes |
| Repicture | images, text | image | yes |
| Shoot | text, start/end frame, image/video/audio refs | video, optional sound | yes; ref counts by type missing |
| Lip sync | video or image, audio | video | no |
| Speak | text, voice | audio | yes |
| Converse | multi-speaker script, voices | audio with line timings | flag only |
| Make a voice | description or sample | voice | no |
| Score | text | music | yes |
| Sound | text or video | effects | yes |
| Transcribe | audio | text with timings | flag only |

Model facts to add: reference slots by type, start frame and refs together,
voice reference, multi-shot. There is no quality tier: the studio does not
rate models (see Decided). What a model is good for has to be something it
declares, as word timings now are for transcription, or the filmmaker's own
pick after a test on the call sheet.

Decide is first-class because Track A's checks and Track B's verdicts are
thousands of small, interchangeable, cheap calls. They route to the cheapest
proven model and never define the film's look.

### Connecting

The capability-first call sheet and proven setup gate stay. Added on top:

| Step | What changes |
|---|---|
| C1 | Verb contract and model facts; Decide, Transcribe, Converse as tasks; routing by declared capabilities, vendor marks and price |
| C2 | The call sheet lists every need the film in hand uses, with who covers it, proof state and unit price. Gaps name the fewest connections that close them |
| C3 | One-click OpenRouter sign-in (OAuth PKCE from the desktop app; the user sets the spend cap; covers writing, judging, images, video, voices and transcription). Detect keys already in the environment and on the clipboard. Discover local servers |
| C4 | New adapters chosen to close verb gaps: ElevenLabs (scene dialogue, voice design, music, effects), one media aggregator for lip sync and reference-heavy video (fal is the first candidate) |
| C5 | Health: balance and lifecycle warnings before a batch starts, per-vendor spend, a monthly cap that resets, per-key caps where the vendor supports them |
| C6 | A typed key test: one cheap probe per verb a connection claims, reported as proven, refused, no credit, rate-limited or unreachable. A model list alone proves nothing |

Every paid action already shows a price first. Keep that rule for every new
verb: the vendor's quote endpoint where one exists, a catalog formula otherwise.

### Design direction

The boldness here is already spent on the call sheet. It stays the single
place where needs meet services, in setup and in Production Office.

Rejected first draft: a grid of vendor tiles with Connect buttons. It is
vendor-first, which this project has already ruled out.

Model names and prices in the sketch are illustrative.

```text
 Call sheet (paper)                         for "Harbor Light", episode 1
 Need         Who does it              Proof      About
 Writing      Claude Sonnet 5.5        proven     $3 in, $15 out per 1M
 Judging      Gemini Flash-Lite        proven     under 1 cent each
 Images       gpt-image-2.6            proven     4 cents an image
 Video        nobody yet                          [Fill this]
 Lip sync     nobody yet
 Voices       ElevenLabs via Venice    out of credit   [Add credit]
 Music        Lyria 3.5                not tested      [Test]

 2 needs have nobody. One Venice key covers both.   [Connect Venice]
 Or sign in to ReelMogul Cloud and every line is covered.   [Sign in]
```

### ReelMogul Cloud (the client's side)

Optional, one account, covers every verb. The open studio treats it as one
more provider and never degrades the other routes.

- Provider id `reelmogul_cloud`, kind `Managed` (slot already reserved).
- Sign in from the app through the browser; a token lands in the OS keychain.
  No key to paste.
- Speaks the published verb contract. The studio can pin a model for
  look-defining work; Cloud routes the rest.
- Paid by a monthly plan with included usage, by pay as you go, or both: a
  plan can overflow into pay as you go if the user opts in.
- Usage is counted in dollars, not opaque credits. Every paid action shows its
  price before it runs, holds that amount, and settles to actual cost. Failed
  generations are not charged.
- When a user has both, their own key is used first and Cloud fills the gaps.
- Media is pulled into the local store on completion; Cloud does not keep it.
- The service, ledger, pricing and upstream choices are planned in the private
  cloud repo.

## Phases

| Phase | Continuity | Character Studio | AI services | Exit test |
|---|---|---|---|---|
| 0 See it | A0, A1 | | C1 (Decide) | Scorecard flags every known fault in the last render; baseline recorded |
| 1 Keep the cast | A2 (presence), A3 | B1 | C1 complete, C2 | Benchmark film: same face and one voice per character in every shot; no unlinked people |
| 2 Stage the scene | A2 (blocking), A4, A5 | B2 | C3, C4; Cloud private alpha | Dialogue scene cuts as shot/reverse with opposed eyelines; no dead air; lips follow lines |
| 3 Supervise | A6, A7 | B3 | C5; Cloud open | Two-episode micro-drama reuses locked cast with no manual fixes; re-rolls stay in budget |

## Evidence behind the choices

- Reference slots differ by an order of magnitude: Seedance 2.5 takes 30
  images, 10 videos and 10 audio clips; Wan 3.0 20 in total; Kling 4.0 15;
  Veo 3.1 3 images. Hence a reference pack sized per model (A3).
- Luma's published method uses one canonical source per character and rejects
  chaining; its agent review caught 26 of 33 identity splits against 6 for a
  plain judge model. Hence canonical sources (A3) and a named-attribute critic
  (A6).
- ViMax found best-of-two with a VLM judge optimal. Hence the re-roll budget.
- Kling 4, Seedance 2.5 and Wan 3 generate timestamped multi-shot clips of up
  to 30 seconds with voice references. Hence A7.
- Only one product (LucidPro) stages casting then wardrobe and detects costume
  changes from the script. None offers screen tests on the video model, voice
  auditions against the face, revision history, or a blocking model.
- OpenRouter's PKCE flow works from a localhost app and now spans text, image,
  video and speech. Venice and fal return a price before a job runs. Developer
  platforms have moved from opaque credits to dollar balances.

## Risks

- Provenance. EU AI Act Article 50 expects generated media to be marked
  machine-readably; exports need a provenance mark before a public launch.
- Model churn. Slot counts and lip-sync support change monthly; all such facts
  live in the catalog with a lifecycle, never in prompt code.
- Critic trust. A VLM judge misses identity splits; pair it with a local face
  comparison where licences allow, and track its hit rate on seeded faults.
- Cost of checking. Checks and re-rolls must be budgeted and shown like any
  other spend.
- Likeness and voice rights. Synthetic only for now; consent records and
  takedown paths come before any real-person feature. Generated faces can
  still resemble real people, so casting needs a resemblance check.

## Unresolved questions

1. New vendors for the missing verbs: OpenRouter, ElevenLabs and fal are
   proposed. Any to add or rule out?
2. Should the 2026-12-17 consistency study be checked in under `docs/`?
3. Venice prices video by quote, so its video models cannot be compared on
   price and the default falls to the order Venice lists them in. Should the
   studio ask for a quote per model to rank them?
4. The benchmark film has not been rendered on the studio's new defaults
   (cheapest first). Its numbers above come from models picked by hand with
   `--pick`. Is a cheapest-first render worth its cost as a second baseline?
