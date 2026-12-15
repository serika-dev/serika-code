# Serika Pilot speed plan

Goal: Pilot should feel quick, and a spoken command in a game ("right") should land in well
under a second. Reference point: OpenAI's Skydive says it reacts ~17x faster than its old
screenshot loop by streaming live video and audio and running on a tuned inference stack, and
that cut OSWorld tasks from ~11 to ~2 minutes.

This document has the measurements (before and after the first round of changes), what was
changed, and the ordered list of what comes next.

## Two paths, two budgets

| | Instant path | Model path |
|---|---|---|
| What | A voice keyword ("jump", "right", "stop") turns straight into input | The agent reads the screen and decides |
| Who decides | Local keyword spotting (voice.rs) | The model |
| Pieces | wake/keyword detect -> `ComputerHost::instant()` -> SendInput | model request -> reply streams -> action -> settle -> capture -> encode -> next request |
| Budget | < 150 ms from end of word to key down (keyword spotting ~80-120 ms, our part < 1 ms) | First action < 2 s; each later step ~1.5-3 s, dominated by the model |
| Screenshot | none | one per reply |
| Consent | Pilot allowed for the session; never in read-only mode | Pilot consent per chat run |

The instant path never waits for a model. Everything the model path does should stay off it.

## Measured: before

Machine: this Windows 11 desktop, one 1920x1080 display, release build. Model time is excluded
with a loopback model server (`agent::tests::pilot_step_timing_bench`, input runs dry: every
wait happens, nothing is pressed). Real upload and model latency were measured separately with
the live API (`agent::tests::live_api_latency_probe`).

Per frame (`computer::tests::frame_cost_bench`):

| Piece | Before |
|---|---|
| list displays (twice per capture) | 23 ms each |
| capture 1920x1080 | ~48 ms |
| downscale to 1440x810 | ~50 ms |
| JPEG q72 encode | ~40 ms, 231 KB |

Per step, local work only (mean of steps 2-6: click, type, Enter, scroll, hover):

| Piece | Before |
|---|---|
| action (cursor glide, dwell, typing) | 283 ms |
| fixed settle wait | 377 ms |
| capture | 44-58 ms |
| downscale + encode | 86-103 ms |
| **local total per step** | **805-838 ms** |
| click + type + Enter in one reply (3 frames) | 2562 ms |

Live API, signed-in session, `google/gemini-2.5-flash-lite`, a synthetic 1440x900 frame
(243 KB; never the real screen):

| Piece | Measured |
|---|---|
| upload the frame (`POST /api/chat/attachments`: re-encode, CDN upload, moderation) | 1082 ms, 779 ms |
| tiny chat **with** the frame URL: first token / done | 1160 ms / 1201 ms |
| the same chat, text only: first token / done | 418 ms / 477 ms |

So on the model path, before this round a step cost roughly: model with image (~1.2 s on a
flash-class model, much more on large models) + upload (~0.8-1.1 s) + local work (~0.8 s), about
**2.8-3.1 s per action on the fastest model**, and the image alone added ~0.7 s of provider time
(fetching it back from the CDN and reading it).

## Measured: after

Same machine and benchmarks. The desktop is the user's live screen, so settle times move with
whatever else is animating; the ranges below are from three runs (one run with another release
build compiling in parallel is left out).

Per frame:

| Piece | Before | After |
|---|---|---|
| list displays | 23 ms each, twice per capture | cached (3 s); mostly a first-call cost anyway |
| capture 1920x1080 | ~48 ms | 32-42 ms (unchanged code; run-to-run noise) |
| downscale | 50 ms (to 1440) | 15.5 ms (to 1280), 19 ms (to 1440) |
| JPEG encode | 40 ms, 231 KB (1440, q72) | ~27 ms, ~120 KB (1280, q65) |

Per step, local work only (mean of steps 2-6):

| Piece | Before | After |
|---|---|---|
| action (cursor, dwell, typing) | 283 ms | 206 ms |
| settle | 377 ms (fixed) | 198-480 ms (adaptive; low on a still screen, near the old value when something else animates; up to 700 ms for a page still loading) |
| capture | 44-58 ms | 32-54 ms |
| downscale + encode | 86-103 ms | 44-57 ms |
| upload (loopback in the bench) | 3-4 ms | 0 with inline frames |
| **local total per step** | **805-838 ms** | **493-794 ms** |
| click + type + Enter in one reply | 2562 ms, 3 frames | 2001-2228 ms, 1 frame |

Model path, estimated per action with the live numbers above:

| | Before | After (backend deployed) |
|---|---|---|
| upload | ~0.8-1.1 s | 0 (inline) |
| provider time for the image | ~0.7 s extra (fetch from CDN + read) | read only; the fetch is gone (not measurable until deployed) |
| local work | ~0.8 s | ~0.5-0.8 s |
| three steps a model batches into one reply | 3 model round trips + 3 frames | 1 model round trip + 1 frame |

On a flash-class model that is roughly 2.8-3.1 s -> 1.7-2.0 s for a single action, and for a
batched click/type/Enter ~8.5 s -> ~3.5 s. Large models keep a bigger share in model time, which is
why a fast model and prompt caching come next.

Instant path (voice commands), `computer::tests::instant_latency_bench` and a live test that types
into a window it opens:

| Piece | Measured |
|---|---|
| `instant()` to SendInput, our code (release) | 0.7 us median, 19 us p99 |
| SendInput, one event | 34 us median, 204 us p99 |
| whole call, debug build, live window | 0.5-1.1 ms per key |

Our part of the instant path costs well under a millisecond; the budget goes to keyword
spotting and to the game's own frame time.

## What changed in this round

By file:

- `computer.rs`
  - **Batch mode** for Serika's own loop: actions return no screenshot; the loop takes one fresh
    frame after the last call of a reply (`set_deferred_frames`, `fresh_frame`). Each action
    still waits for the previous action's screen to settle before it lands.
  - **Adaptive settle**: instead of a fixed 450/350/150 ms, wait a minimum (60-120 ms), then
    capture until two looks in a row match (a caret or spinner does not count), capped at
    400-900 ms. A slow page gets more time, a quick UI less. Desktops that cannot keep the
    overlay out of captures keep the old fixed wait (polling would flash the overlay).
  - **Change note**: every frame's text says what changed since the model's previous frame
    ("Nothing on the screen changed", or the changed box), so a click that did nothing is
    obvious without a second look.
  - **Leaner frames**: 1280 px long side (was 1440) and JPEG q65 (was 72): 231 KB -> ~150 KB
    and ~20% fewer image tokens on Claude models (Gemini and GPT tile both sizes the same).
    `computer_zoom` is there for small print.
  - **Faster downscale** (rows summed in memory order, same output, test against the old
    algorithm) and a **3 s display-list cache** (listing cost 23 ms per capture).
  - **Faster default cursor**: 3200 px/s (was 1800), capped at 0.45 s (was 1.2 s), dwell before
    a click 70 ms (was 140), typing in 10-character pieces every 20 ms. The speed slider still
    scales all of it.
  - **Timing**: `StepTiming` (capture, encode, action, settle, frame bytes) per step.
  - **Instant input API** for voice commands: `InstantInput::{KeyDown, KeyUp, Tap, Click,
    Scroll, Text}`, `ComputerHost::instant`, `instant_hold`, `release_held`, `held_keys`,
    `instant_latency`, `KeyCombo::parse`, `foreground_process()`. Windows sends keys as hardware
    scan codes (`KEYEVENTF_SCANCODE`, extended flag for arrows/Home/End/...), so DirectInput and
    raw-input games see them; media keys stay virtual. A Tap holds for 30 ms so games that poll
    once a frame see it. Read-only chats refuse it; Pilot's watcher treats it as Pilot's own
    input (injected on Windows; a 40 ms quiet window for the macOS/X11 pollers); stopping Pilot
    and app exit release every held key.
- `agent.rs`
  - **Stream-time execution**: a Pilot call starts the moment its closing tag streams in (or
    its native call event arrives), while the rest of the reply streams. Only leading Pilot
    calls run early; a non-Pilot call stops that for the rest of the reply. Calls that already
    ran survive a stream that dies (no double clicks on retry). `SERIKA_PILOT_EARLY=0` turns it
    off.
  - **One frame per reply**, sent **inline** when the server advertises it, else uploaded; an
    identical frame reuses what was sent before.
  - **History trimming**: older Pilot results lose their stale "screenshot is attached" lines
    and the repeated coordinate preamble. A result is rewritten once, when it enters the
    history, so a cached prompt prefix stays valid.
  - **Step timing event** (`{"kind":"timing", stepMs, modelFirstMs, modelCallMs, modelDoneMs,
    actionMs, settleMs, captureMs, encodeMs, uploadMs, frameBytes, inline, early}`) to the
    desktop, and to stderr and the log with `SERIKA_PILOT_TIMING=1`.
- `protocol.rs`: `SettledCalls`, which finds tool calls whose closing tag has streamed in,
  parsing exactly as the end of the reply does.
- `client.rs`: `chat_with_hooks` (raw text and native-call hooks), `inlineImages` for `data:`
  attachments, and feature detection from `X-Serika-Features` (`supports("inline-images")`).
- `testsupport.rs`: servers with extra headers and timed streaming chunks.
- `qml/PilotPill.qml`: a dim "step 1.4 s · model 0.9 s" line under the status.
- Backend (local branch `pilot-speed` in `serika-dev-backend-speed`, not pushed): chat routes
  send `X-Serika-Features: inline-images`; temporary desktop chats accept up to two inline
  images (`inlineImages: [{data}]`, JPEG/PNG/WebP data URLs, magic bytes checked, 64 B-3 MB),
  sent to the model only, never stored, never cached by the captioner.

## Ideas, expected gain, cost, order

Gains are per step unless noted. "Model" is the provider's time to the tool call.

| # | Idea | Expected gain | Cost / risk | Status |
|---|---|---|---|---|
| 1 | Inline images instead of upload + URL | the whole upload round trip (0.8-1.1 s measured) plus the provider fetching the image from the CDN | backend change (done, not deployed); request bodies grow ~200 KB | client done, backend on branch |
| 2 | Batch several actions per reply, one screenshot after the last | ~0.5 s per extra action (settle + capture + encode) and, more importantly, one model round trip per extra action | the model must be confident; it is told to look again before acting on unseen things | done |
| 3 | Run a call when it closes in the stream | the rest of the reply after the call (small for native calls, bigger with several text calls) | events interleave with streamed text; mitigated by order rules | done |
| 4 | Adaptive settle | 100-300 ms on quick UIs; fewer "still loading" retries on slow ones (each costs a model round trip) | a constantly animating screen waits for the cap | done |
| 5 | Faster cursor and typing by default | 100-400 ms per click/drag | less visible animation; slider still slows it | done |
| 6 | Leaner frames (1280, q65), faster downscale, display cache | ~100 ms local per frame; fewer image tokens (Claude ~20%) | slightly softer text; zoom covers it | done |
| 7 | Change note / skip re-sending an identical frame | model reads "nothing changed" directly; no upload for an identical frame | none | done |
| 8 | History trimming | fewer prompt tokens per step; cache-friendly | none | done |
| 9 | Prompt caching | 30-80% lower time to first token on long Pilot runs with Claude/Gemini (cached prefix) | backend: pass `cache_control` breakpoints for Anthropic via OpenRouter, keep the system prompt and tool list stable; client already keeps history stable | next |
| 10 | A fast model for Pilot / "Fast" mode | model time is 60-90% of a step; a flash-class model answers in ~1 s | quality on hard screens; let the user pick; Fast mode = flash model + 1024 px frames + speed 2x + batching nudges | next |
| 11 | Accessibility tree tool (`computer_elements`: Windows UI Automation, macOS AX, Linux AT-SPI) | many steps need text, not pixels: click by element id, read values; fewer zooms and misclicks; smaller prompts | COM/AX code per platform, a `windows` crate dependency with UIA features | next |
| 12 | Prefetch: keep a low-rate capture running while the model thinks | a `computer_screenshot` call answers at once from a fresh frame | CPU while idle; only helps explicit screenshot calls | later |
| 13 | Crop to the changed region (send the small changed box plus coordinates) | 2-10x fewer image tokens on small changes | the model needs the previous full frame in context (cost), more complex prompts | later |
| 14 | Faster JPEG encoder (turbojpeg / jpeg-encoder with SIMD) | ~25-30 ms per frame | a C or new Rust dependency | later |
| 15 | True streaming (video/audio in, actions out) | Skydive-class reaction: the model sees changes as they happen, no capture/encode/request per step | needs a realtime multimodal API (OpenAI Realtime / Gemini Live) with function calling over a WebSocket, a backend relay that meters it, and a frame pump (1-5 fps, delta frames); costs per second, not per step | research |

### What true streaming would need

- Provider: a realtime session API that takes a continuous video track (or frames at 1-5 fps)
  and audio, and can call functions mid-stream (OpenAI Realtime with image input, Gemini Live
  API). Classic chat-completions endpoints cannot do it.
- Backend: a WebSocket relay per Pilot session (auth, metering by seconds and tokens, limits),
  passing client tool calls down and results up; today's `POST /api/chat/message` is one
  request per step.
- Client: a frame pump (capture at a low rate, send only when the screen changed, small frames),
  a microphone track (the voice work), and running tool calls as events arrive (the batch and
  stream-time execution pieces of this round already fit that model).
- Cost: billed by connected time; needs an idle cut-off and a visible "live" state.

## Next steps, in order

1. Deploy the backend branch (see below), then confirm in the pill that `uploadMs` drops to ~0
   and `inline` is true.
2. Prompt caching for Pilot runs on the backend (stable system prompt + tools, cache breakpoints).
3. Fast mode: a flash-class default for Pilot when the user has not picked a model, 1024 px
   frames, batching encouraged.
4. `computer_elements` on Windows (UI Automation), with macOS/Linux stubs that say "not
   available yet", then AX and AT-SPI.
5. Prefetch and changed-region crops, after measuring how often they would hit.
6. Realtime streaming prototype behind a flag.

## Deploying the backend change

The change is commit `Desktop chats take Serika Pilot screenshots inline` on the local branch
`pilot-speed` in `_serika-research/serika-dev-backend-speed` (a worktree of serika-dev-backend,
based on `c18c84a`). It was not pushed: pushing `main` deploys production.

1. Review: `git -C ../serika-dev-backend-speed show pilot-speed`.
2. Test: `bun test test/inlineImages.test.js test/clientTools.test.js` (passes), then a full
   `bun test.js` with dependencies installed.
3. Push the branch, open a PR, merge to `main` (deploys). The desktop app needs no release for
   it: it switches to inline frames as soon as a chat response carries
   `X-Serika-Features: inline-images`, and keeps uploading until then.
4. Rollback: revert the commit; the app falls back to uploads on its own.

## How to measure

- In the app: the Pilot bar shows the last step's time; `SERIKA_PILOT_TIMING=1` logs every step
  (`[pilot timing] {...}`) to stderr and the log file.
- Local work: `cargo test --release -p serika-runtime --lib pilot_step_timing_bench -- --ignored --nocapture`
- Frame costs: `cargo test --release -p serika-runtime --lib frame_cost_bench -- --ignored --nocapture`
- Instant path: `cargo test --release -p serika-runtime --lib instant_latency_bench -- --ignored --nocapture`
- Live API: `cargo test --release -p serika-runtime --lib live_api_latency_probe -- --ignored --nocapture`
  (two uploads of a synthetic frame and two tiny chats; `SERIKA_PROBE_MODEL` picks the model).
