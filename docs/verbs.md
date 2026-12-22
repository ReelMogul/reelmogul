# Verbs

A verb is one thing the studio asks an AI service to do: what goes in, what
comes out, and what a model must declare to be asked. The studio never asks
"which vendor?" It asks "who can do this verb?", and a vendor's API, an
aggregator, a local server and ReelMogul Cloud are all answers to that
question.

```text
need (the filmmaker's word)  ->  task (a job in the studio)  ->  verb  ->  model
"Voices"                         dialogue                        speak     any model that declares speech
```

The code is `crates/reelmogul-core/src/ai/verbs.rs` (`Verb`, and
`ProductionTask::verbs`). A test fails when this table and the code disagree.

| Verb | In | Out | Asked for by | Status |
|---|---|---|---|---|
| `write` | text, pictures | text | `screenplay` | built |
| `structure` | text, pictures | JSON to a schema | `director_notes`, `continuity_review`, `breakdown` | built |
| `decide` | a question, its choices, pictures | one of the choices, with a reason | `decide` | partial |
| `picture` | text | a picture | `design_reference`, `storyboard_still` | built |
| `repicture` | pictures, text | a picture | `storyboard_still` | built |
| `shoot` | text, an opening frame, reference pictures | a video, with sound if the model makes it | `shot_take` | built |
| `lip_sync` | a shot or a still, a spoken line | a video | none | planned |
| `speak` | a line, a voice, a delivery | audio | `dialogue` | built |
| `converse` | a scene's lines, a voice for each speaker | audio, with each line's time | `dialogue` | partial |
| `make_voice` | a description or a sample | a voice | none | planned |
| `score` | text | music | `score` | built |
| `sound` | text | sound effects | `sound` | built |
| `transcribe` | audio | text, with each word's time | `transcribe` | built |

## What the statuses mean

- **built**: a production task asks for it, and every call is priced first,
  checked against the budget and recorded on the ledger.
- **partial**: asked for, short of the contract. `decide` is only ever shown
  pictures (nothing asks it about audio or video). `converse` is used where a
  model can voice several speakers in one request, but no line times come
  back, so the studio still cuts dialogue from separately spoken lines.
- **planned**: described so that services can be compared on it. Nothing asks
  for it yet. `lip_sync` has a capability flag (`video_lip_sync`); `make_voice`
  has none, so no model is treated as offering it.

## What a model must declare

Each verb names capability flags (`Capability` in `ai/spec.rs`); a model
offers the verb when it declares one flag from every group.

| Verb | Must declare |
|---|---|
| `write` | `text_write` |
| `structure` | `text_structured` |
| `decide` | `vision_image` and `text_structured` |
| `picture` | `image_generate` |
| `repicture` | `image_reference` |
| `shoot` | `video_text` or `video_image` |
| `lip_sync` | `video_lip_sync` |
| `speak` | `speech` |
| `converse` | `speech_multi_speaker` |
| `make_voice` | nothing can yet |
| `score` | `music` |
| `sound` | `sfx` |
| `transcribe` | `transcribe` |

A task that lists two verbs uses the first its model offers: a storyboard
frame is a `repicture` (the cast's faces go in) on a model that takes
reference pictures, and a plain `picture` on one that does not.

## Not here yet

The wire form of each verb (request and response schemas under `specs/`) is
not published. It is needed once something other than the studio's own
adapters speaks it: ReelMogul Cloud and self-hosted gateways. See
`docs/roadmap.md`, Track C.
