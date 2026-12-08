# Larp adaptation: implementation and Windows handoff

Status snapshot: 7 December 2026. Research and scope are in
[larp-review-2026-12-07.md](larp-review-2026-12-07.md).

Implemented on macOS by GPT-6.2 Astra Medium, with independent Gemini 4 Neon High
static reviews and, after the user requested the switch, independent Astra 6.2
Medium reviews for the remaining work. **No candidate was compiled, tested, warmed, or run on Windows.**
No performance or memory improvement has been measured. All feature PRs remain
draft. No feature was merged into `rt-30fps` by this work programme.

Common base: `18a13b19de603067c474c2812feb60de07df0afe`.
The upstream fetch/push remote is `https://github.com/saka-at/vicity.git`.
Feature heads are published on `sak0a/vicity` because the authenticated account
reports no upstream push permission. Main PRs target upstream `rt-30fps`; the two
dependent PRs target their parent feature branches on the fork.

## Candidate commits and review state

"No blocking static findings" below does not mean compilation or runtime approval.
Reviews apply only to the listed exact snapshots.

| Candidate | Exact head | State |
|---|---|---|
| [#2 FP16 RNE](https://github.com/saka-at/vicity/pull/2) | `3c26ff43378e97b152641705c6cda3ab0ba72f37` | Astra reviewed the final numeric/routing test additions and production path: no blocking static findings. Default-off; driver numeric output and pictures await Windows. |
| [#3 recording/COM cleanup](https://github.com/saka-at/vicity/pull/3) | `7c49b88ed226fd2481bb4059abf6923213bfb0f1` | No actionable static findings. Descriptor FrameSet filtering was skipped: Vicity has no corresponding scan. |
| [#4 first-person toggle](https://github.com/saka-at/vicity/pull/4) | `9c99d18ae0839271fe0f4420ced1816640801259` | Targeted review fixes verified. Object-lifetime/aliasing/null-transition assumptions and native-camera yield behaviour require gameplay checks. |
| [#5 translator A/B](https://github.com/saka-at/vicity/pull/5) | `9639c21c7a695d177b5bab2bb05b29a0e79fa611` | Four substantive findings resolved. Reviewer raised a loader-path concern without demonstrating a failure; retain as a Windows validation item, not an established defect. |
| [#6 translation LRU](https://github.com/saka-at/vicity/pull/6) | `80b75f43d50197365ccbaecda4e6b375186840bd` | All four findings resolved; no new blocking static findings. Opt-in; active leases can exceed the retention budget. |
| [#7 catalog mapping](https://github.com/saka-at/vicity/pull/7) | `33f3f9604feadd367b2b161fc8dfd37925dd7d0e` | Astra verified recorder-ownership and recovery-deduplication fixes; no new blocker for cooperating recorders. Default-off. Older/external writers can bypass ownership; two-file transactions and exit-pending loss remain limitations. |
| [#8 translator identity](https://github.com/saka-at/vicity/pull/8) | `eedef86acaae1e833892752a87096026e39129da` | Astra verified offline publication counts, pre-scan stamp invalidation and atomic success publication; no new blocking findings. Effective-settings migration required. Inherited ineffective wave32 settings on wave64 can still over-invalidate fingerprints. |
| [#9 action reference](https://github.com/saka-at/vicity/pull/9) | `d897ff3280b6e44b2df0fb737e9799669c567971` | No blocking static findings. Four-action on-foot reference only, not contextual title-prompt replacement. Minor idle-pad/hot-plug/remapper label cases remain. Default-off. |
| [#10 Sony touchpad](https://github.com/saka-at/vicity/pull/10) | `fdc9174846b49b82141992372a0f9686326239c1` | Astra verified pair-replacement lockout and lift-during-capture fixes; no new blocking static issue. Default-off; native Sony HID in GameInput slot 0, outdoor map only. |
| [#11 diagnostic bundle](https://github.com/saka-at/vicity/pull/11) | `1b3f5f6a3d039dccd74f4c96a42c1a0be8a7e717` | Collector findings resolved; final test-only correction has no must-fix static findings. Local ZIP only; partial masking, strict UTF-8 and possible mixed log sessions disclosed. |
| [Fork #1 FOV extension](https://github.com/sak0a/vicity/pull/1) | `4000bd7c7ece9c8905ccbe3e6372367598246179` | **Deferred, do not merge.** Based on toggle `9c99d18`. Runtime detour withdrawn: all choices leave native FOV unchanged. Retained inert controls are scaffolding, not an implemented feature. |
| [Fork #2 mouse icons](https://github.com/sak0a/vicity/pull/2) | `6801d5d3f57889a26624d64b8aeec02eb764d957` | Based on action reference `d897ff32`. No blocking static findings; renderer/docs-only dependent diff. Default-off. |

## Review completion and remaining validation

Gemini exhausted its quota during the remaining reviews. Those quota-only task
results were not counted as reviews. The user then explicitly authorized Astra
6.2 Medium for the remaining work. Independent Astra reviewers completed #2, #7,
#8 and #10 and verified the follow-up fixes at the exact heads above. No requested
static re-review remains pending for those snapshots.

All implemented candidates now have independent static reviews with no confirmed
blocking findings left open. This does not certify compilation, platform API
behaviour, GPU correctness, performance or cross-feature integration. Minor and
inherited limitations remain recorded above and in the PR bodies. Runtime FOV
remains deferred and is not an implemented candidate.

The FP16 review initially demanded extra precision metadata on ordinary fadd/fsub.
That finding was retracted after primary-source verification: DXIL represents
precise ordinary floating binary operators by absent fast-math flags. Do not
reintroduce a shader-wide refactoring prohibition merely to satisfy the retracted
finding. Actual driver compliance and numeric output still require execution.

## Windows validation order

The coordinating Windows thread owns compilation and the shared GPU rig. Build
each candidate from its exact commit in a separate checkout/output directory;
fetching or testing a candidate does not require merging it into the development
branch. Do not substitute Git `main` for the active `rt-30fps` baseline.

1. Verify the selected PR heads still match this table. New changes need review.
   Read each PR's final body and source comments for candidate-specific commands
   and known limitations.
2. Compile default and diagnostics configurations, run relevant focused tests,
   repository policy checks and required Windows CI checks. None has run here.
3. Use #5's tooling only after its own process tests and a real validated A/A pass
   work. Use the same validator DLL for both sides; exercise canonical Windows DLL
   paths and record the actual build, input and validator identities.
4. For #2, validate numeric/routing tests, selected hot shaders, then the corpus
   and gameplay pictures. Keep MODE-controlled and packed RTZ routing intact.
5. Test #3 on clipped resolves, indirect clamps, joined barriers, resets and the
   send stage. Measure recording cost and frame-time tails against baseline.
6. For #6, compare default permanent behaviour and budgeted retention; validate
   lease lifetimes, diagnostics, eviction accounting and longer-session memory.
7. Test #7's reader/final-flush overlap and torn-tail recovery. Test #8's effective
   settings equivalence, version/source modes, explicit refresh, blocked writes,
   warm state and quarantine fingerprints. Never delete established caches merely
   to hide a compatibility problem.
8. For #4, check supported/unsupported hook availability, legacy F2 bindings,
   preset isolation, rapid setting saves, cutscenes, seat changes and restoration.
   First-person may yield to native camera changes until toggled again. FOV is
   deferred and must not be reported as a working setting.
9. For #9 and icons, inspect HUD-off style/size/scale transitions, input capture,
   refocus, reconnect, remappers and all Mouse1–Mouse5 icons with frame generation.
10. For #10, exercise DualSense, Edge and DS4 USB/Bluetooth, basic/short reports,
    pinch liftoff, focus/capture, replay completion, recording suppression,
    reconnects, native click-to-map, trigger effects and USB haptics.
11. Run the synthetic PowerShell support-bundle tests and separately inspect an
    actual local ZIP and CMD exit behaviour. Do not upload logs automatically.

Use the existing [gate](gate.md), [replay](replay.md) and
[input recording](input-scripts.md) protocols. Keep settings, frame cap, camera,
warm state and diagnostic overhead matched. Record repeated/interleaved frame-time
results, frames over 50 ms, CPU cost, GPU busy, committed memory and VRAM.

Keep game-derived logs, captures, shader output and screenshots outside the
repository per [asset-policy.md](asset-policy.md). Integrate only independently
validated commits; experimental defaults remain off. Address cross-feature merge
conflicts as integration work and recheck affected settings/input/render paths.


## Larp AMD and Jaxe follow-up batch

Reviewed the [Larp AMD release](https://github.com/iceboerg00/larp-amd/releases/tag/v2026.12.06-amd-4.5.1),
its open PRs, and [Jaxe's release](https://git.gtahub.st/MrEikka/jaxe/releases/tag/v2026.12.07.1)
at source commit `a89edfb947d093e6ebf7dc9b0924e2fd537136f1`.
The following independent drafts target the same `rt-30fps` baseline above.
Astra 6.2 Medium independently reviewed all nine exact heads; confirmed blocking
findings in #14, #18 and #23 were fixed and independently re-reviewed.
There are no remaining confirmed blocking static findings at these heads.
**No compilation, test execution, Windows/game/GPU validation or performance
measurement was performed. No candidate has been merged.**

| Draft | Change | Final statically reviewed head |
|---|---|---|
| [#13](https://github.com/saka-at/vicity/pull/13) | VOP3 CMPX destination decoding | `3a4032a8b9f06cabb9bf8239eec610beca51a5c9` |
| [#14](https://github.com/saka-at/vicity/pull/14) | Operandless PIPEFLUSH/CLREXCP boundaries; preserve extended NOPs | `954bcc6b0b55bd885865207d90f13b51ae60d16e` |
| [#15](https://github.com/saka-at/vicity/pull/15) | Accumulate descriptor leaves in one traversal vector | `c982e3476540d5470f7e3c09cd5a367997d19d5f` |
| [#16](https://github.com/saka-at/vicity/pull/16) | Parse and preserve controls-file UTF-8 BOM | `bf1b720e946b0a27f27a1280f784e6fc3cd2fb3c` |
| [#17](https://github.com/saka-at/vicity/pull/17) | Refuse controls edits after a failed existing-file read | `44173a0d31541dac5a1c625d03a26a154ba73a91` |
| [#18](https://github.com/saka-at/vicity/pull/18) | Keep valid saved game selection, resolve relative paths absolutely | `33402e902cde587ac02b7d0db9596c69754e0c2d` |
| [#19](https://github.com/saka-at/vicity/pull/19) | Compact submission write ranges in place | `7a3917cae85038a7c3d2caffb8fd1080dd49e5c6` |
| [#20](https://github.com/saka-at/vicity/pull/20) | Skip proven contiguous columns in tile/detile planning | `b1432d55b141e66f77b0dc09073cc187930704e3` |
| [#23](https://github.com/saka-at/vicity/pull/23) | Reject empty/truncated pipeline streams before reading headers/payloads | `f9010a4d07325a89ad953e1050a7c53e22e557c2` |

Detailed source evidence, skipped candidates and focused Windows commands are in
[AMD findings #21](https://github.com/saka-at/vicity/pull/21),
[UX findings #22](https://github.com/saka-at/vicity/pull/22), and
[Jaxe findings #24](https://github.com/saka-at/vicity/pull/24).
Those research documents describe the initial candidates; the final heads and
scope above supersede earlier descriptions of #14 and #18. #24 was updated after
the pipeline-header fix.

Windows validation should prioritize decoder boundary tests and corpus comparisons,
BOM/sharing-denied controls edits, saved paths across startup directories, range
union equivalence, tile/detile output equivalence across formats and mip layouts,
and valid/invalid pipeline creation under default and diagnostics builds.
Measure CPU and frame-time changes only after correctness checks pass.

Combining #13 (standalone epoch 14) and #14 (standalone epoch 16) requires a fresh
translator epoch of at least 17, above any intervening integrated candidate.
A title-authored one-word NOP with hash bits resembling an extension remains an
inherited ambiguity; #14 preserves the base NOP rule instead of inventing a
discriminator. #13 corrects destination metadata; downstream IR already selected
EXEC by mnemonic, so a rendering or DXIL change is not established.

The 16 GB alias-sharing release claim did not match the pinned Jaxe source,
which still gates automatic sharing on a budget below 10 GiB. Age-based view
eviction and range-indexed buffer updates were deferred pending proof that
Vicity's descriptor lifetimes and periodic release/copy discovery remain sound.
RX 9070 XT shader crash workarounds also remain investigations rather than
blind ports of another fork's descriptor assumptions. Existing Vicity features
and earlier drafts cover several advertised upscaler, controller and overlay
features; these nine additions avoid duplicating them.


## Jaxe December 7 second release follow-up

Reviewed the [.2 release](https://git.gtahub.st/MrEikka/jaxe/releases/tag/v2026.12.07.2)
at `f5227c30b5fe9ecd855eb2a30ae99cbbe3da23aa` against its sole parent,
`.1` at `a89edfb947d093e6ebf7dc9b0924e2fd537136f1`.
Two independent implementation drafts target the same baseline above. Astra 6.2
Medium reviewed both, fixes addressed all confirmed findings, and independent
final re-reviews found no new static blocker at the exact heads below.

| Draft | Change | Final statically reviewed head |
|---|---|---|
| [#25](https://github.com/saka-at/vicity/pull/25) | Optional offline gate-report p5 FPS floor; input-log preservation | `c94599e6e529b3179e40ac38cc302ed5459f22fe` |
| [#26](https://github.com/saka-at/vicity/pull/26) | Retire nulled dynamic-slot resource references, identity-check cleanup, safe diagnostic snapshots | `54b5939ca846d223d1ca00b6f3bc6f4aae5092d6` |

Detailed findings and Windows commands are in
[launcher findings #27](https://github.com/saka-at/vicity/pull/27) at
`e133982c7071016a568ef656e16cf4f06ba25037` and
[runtime findings #28](https://github.com/saka-at/vicity/pull/28) at
`9d3a7735af935079dadc7a10494f963248c4e1ec`.

For #25, sampled FPS averages roughly one second and is logged about every five
seconds, rounded to one decimal. Sampled p5 can miss slowdowns between logged
intervals and is not a frame-level 1% low. The optional floor does not tune
settings or launch a benchmark. Argument parsing now precedes logger startup;
gate-report skips runtime logging so a logging destination equal to its input
cannot truncate that input. Windows validation must include valid and invalid
floors with identical input/logging paths, malformed and nonfinite measured
samples, warm-up exclusion, output thresholds and process exits. Other commands,
the no-argument launcher and the audio-recorder child need startup smoke checks.

For #26, both cleanup batches check heap address and generation under the registry
lock. A recreated heap cannot inherit an old cleanup lease. Diagnostic sampling
formats an atomic address snapshot without acquiring or dereferencing a sampled
COM resource pointer. Windows validation must reach the device/twin assertions,
exercise ordinary and zero-lag retirement with drained submissions, force bulk
null-block failure, and check deferred cleanup with the D3D12 debug layer.
Physical residency, render-resize memory savings and performance are unmeasured.

The launch-time streaming-budget estimate was deferred because it does not prove
safe headroom on Vicity's selected adapter. The busy-place allocator option is
already present. Phone-photo barriers await a source-subresource trace. Existing
HUD cycling and prior support-bundle work overlap other release features. The
hardware rules and automated tuner were not adopted as sustainable-FPS evidence
for the RX 9070 XT, and the release's quality/default reversals were not applied.

**No builds, tests, Windows/game/GPU runs or benchmarks were executed, and no
candidate was merged.** Defaults and shader-cache identity remain unchanged by
these two candidates. Integration and runtime verification remain Windows work.


## Windows validation, 8 December 2026

The candidates below were built, tested and run on Windows on 8 December 2026
on the RX 9070 XT rig (FSR 4 Quality output at 2560x1440, hardware ray tracing,
the 60 fps frame cap, the gate's replayed input). Everything else in this
document before this section is the macOS state of 7 December and still says
what was not done there.

### What was tested

- `int1`: `b518628`, the integration base of 7 December (the performance work
  of 5-7 December, the Vicity rename, the CI fixes and the launcher backdrop on
  top of `18a13b1`).
- `int2a`: `18cb948`, which is `int1` with #13, #14, #16, #17, #18, #23 and #26
  (translator epoch 17 for #13 and #14 together), #5 and #25, one fix for #23
  and `VICTORY_CARD_OWNS_ALL=1` in the launcher, `play.ps1` and the portable
  settings.
- `int2b`: `75ac785`, which is `int2a` with the performance drafts #3, #15, #19
  and #20.
- The branch kept `int2a`, #3 and #19 and reverted #15 and #20 (see below).

### Baseline CI on 18a13b1 and how it was fixed

On `18a13b1` the CI commands did not pass with toolchain 1.98.1. Clippy with
`-D warnings` refused new and older code in the default and diagnostics builds,
xtask's documented-switch check took three placeholder names in the README and
the gate document for switches that nothing reads,
the diagnostics build's debug executable overflowed the 1 MB main-thread stack
in a test, and xtask's asset policy refused the launcher's background picture,
a binary of unknown origin. `e6eface` fixed the clippy findings without a change
of behaviour, wrote the placeholders as `VICTORY_<NAME>` and linked debug builds
with an 8 MB main-thread stack; `b518628` removed the picture from the tree (the
launcher reads one from the data folder when there is one).

### Merges and fixes

#5, #13, #14, #16, #17, #18, #23, #25 and #26 merged as reviewed. Two conflicts
were resolved keeping both sides: #18 and the base both changed the README's
settings table (both rows kept), and #26 and the base both changed the
dynamic-slot lease code in the draw path (the base's fresh-table record and
#26's heap-identity lease both kept). #25's change to the program's start
(arguments parsed before logging) was combined with the base's no-argument
start, which opens the launcher and also starts the audio recorder's child
process. `fix(#23)` adds one rate-limited warning for a refused pipeline
stream with the reason and the sizes (at most eight, then at powers of two);
no run printed it.

Translator epoch 17 is above every epoch in the tree and in the drafts (#13
alone was 14, #14 alone 16).

`VICTORY_CARD_OWNS_ALL=1` is now set by the launcher, `play.ps1` and the
portable settings, not by the program's own default. Every figure of 7 December
was measured with it; without it the club ran at 28.9 instead of 33.4 fps, and
with it 19 or more Chapter 3 loads and more than 100 runs had no device loss.
The launcher's two pinned preset fingerprints changed with it.

### CI

After the merges, the fix and the default (`18cb948`): clippy with
`-D warnings` passed for the default and the all-features build; `cargo test
--workspace --locked` passed 2,166 tests (69 ignored); the all-features run
with one test thread passed 2,271 and failed 1 (71 ignored); the release build
passed. The failure is `host::stamps::tests::a_submissions_times_are_the_pcs`,
whose GPU timestamps ran about 38 ms ahead of the processor clock on this PC;
it failed the same way on `int1` before these merges and is neither hidden nor
ignored.

After the performance drafts and the decisions below (`1353e5e`, with the
documentation merges): clippy passed for both builds; `cargo test --workspace
--locked` passed 2,169 tests (69 ignored); the all-features run with one test
thread passed 2,274 and failed the same stamps test (71 ignored); the release
build passed.

### Shader cache and epoch 17

The cache is content-addressed, and the translator epoch is part of every key,
so entries of epoch 13 and 17 live side by side and nothing removes the other
epoch's entries. The folder's shared files (the last build's list, the pipeline
library, the early and slow pipeline lists, the known-shader lists and the
warm-done mark) are rewritten by whichever build runs, so all epoch-17 runs used
their own cache folder (`VICTORY_CACHE_DIR`), seeded with copies; the
established cache was not changed. Warming it took about 3 minutes: the
translation of the title's shaders 172 s (25,985 shaders in the cache; 18,120
containers without a program do not translate, as before) and `warm --used`
8 s (88,960 known pipelines, 5,306 made, 5,264 of them from the driver's cache,
42 compiled; median 1.3 ms, longest 1.48 s). No run translated a shader during
play; one `int2a` drive reported 22 pipelines being made while driving.

#5's `translate-ab` ran on the card's profile (wave64) over the title's shader
archive with the Windows Kits validator (10.0.26100.0) on both sides. A/A
`int2a` against itself: 26,698 programs, 26,503 emitted, 0 rejected by the
validator, 0 differences. A/B `int1` (with #5's tooling) against `int2a`: the
same counts and 0 differences, so #13 and #14 change no DXIL on this title and
epoch 17 changes only the cache's identity. One pass takes 7.5-8.5 minutes on
one thread, a comparison 15-17 minutes; the passes are processes named
`victory.exe`, so the run helpers wait for them like for a game.

### Frame rate and processor time, int2a against int1

Runs of 100 s (club), Chapter 3, 110 s (opening) and 300 s (city drive),
interleaved; fps is the median of the gate's samples, p5 its fifth percentile.

| Run | int1 fps / p5 / frames over 50 ms | int2a fps / p5 / frames over 50 ms |
|---|---|---|
| Club | 33.0 / 29.3 / 5 of 2,122; 33.3 / 30.8 / 5 | 33.6 / 26.9 / 6 of 2,136; 33.0 / 27.6 / 4 |
| Chapter 3 | 38.1 / 37.5 / 8 of 2,129 | 38.0 / 32.9 / 9 of 2,290 |
| Opening | 42.2 / 40.6 / 6 of 2,926; 41.0 / 36.5 / 4; 41.0 / 39.7 / 7 | 40.3 / 39.4 / 7 of 2,839; 39.8 / 29.6 / 8; 42.0 / 37.2 / 10 |
| City drive (all) | 29.4 / 24.6 / 197 of 7,415; 28.8 / 24.7 / 290 of 7,320 | 27.9 / 23.5 / 379 of 7,189; 28.8 / 24.8 / 266 of 7,619 |
| City drive, fps while moving | 29.4, 28.1 | 27.9, 28.1 |

No run had an error line, a refused stream, a device loss, a panic or a crash.
Warnings stayed at the base's level (about 250 in the club and the drive); the
opening's count varies between 113 and 254 across both builds with one
timing-bound texture warning. Screenshots showed the same scenes without
missing geometry.

The first opening and drive pair read lower for `int2a`, so both were repeated
and profiled. The repeats were equal within the spread of single runs, and
processor time did not show a cost: in the profiled opening (45-105 s) all
sampled threads used 337.9 ms a frame for `int2a` against 339.5 for `int1`. In
the profiled drive (80-290 s) the total processor time over the window was the
same (2,744 s against 2,742 s); per frame it read 516.6 against 493.8 ms because
`int2a` made 4.3 % fewer frames, and the difference sits in the title's own code
(+4.5 ms a frame) and in streaming decompression (+3.9 ms), not in code the
merges touch: `int2a` drove 4,280 m against 3,468 m in that pair and streamed
more. #26's cleanup batches took 0.4 ms a frame on their helper thread against 0.2 ms in `int1`; #23's
stream checks run only when pipelines are made and did not show. Distances on
the same route vary between 3,246 and 4,280 m; `int2a` drove further in all
three drive pairs, which is worth watching.

### Performance drafts #3, #15, #19 and #20

`int2b` against `int2a`, interleaved: club 35.0 and 35.2 against 36.0 and
35.5 fps, opening 39.8 against 41.0 fps (frames over 50 ms 16 against 7). No
gain in frame rate; the differences are within single-run spread but all three
pairs went the same way. Each draft was therefore judged on its own routine,
with a temporary probe build (not committed) that ran the old and the new
routine on the same inputs inside one 100 s club run, alternating which went
first, and with `translate-ab --time` for #15:

- #3 kept. Command-list interface queries at submission: 531,155 calls, 131.8 ms
  old against 113.0 ms new (14 % less); at the card budget 1,643 calls, 0.91
  against 0.48 ms. Small in absolute terms (about 0.007 ms a frame).
- #19 kept. Range compaction: 81,060 calls, 49.5 ms old against 20.6 ms new;
  range joins: 699,871 calls, 295.0 against 179.4 ms; 0 mismatches. About
  0.05 ms a frame on the submitting side.
- #15 reverted (left unmerged: inconclusive). Translation of the whole archive
  took 432.7 against 445.7 s (+3.0 %) with `int2a` first and 431.7 against
  442.4 s (+2.5 %) with `int2b` first; programs under 10 ms were 0.1-0.9 %
  faster, programs over 100 ms (two thirds of the time) 3.3-4.0 % slower. The
  output was identical.
- #20 reverted (left unmerged: inconclusive). Run discovery: 249,754 walks, 52.8 ms
  old against 53.4 ms new, 0 mismatches; discovery is 6.5 % of the walk and did
  not get faster. Its random oracle test stays and passes on the old code.

### Launcher and tools

- `victory launcher --preset r32i-best --print` shows `VICTORY_CARD_OWNS_ALL=1`
  and `VICTORY_TITLE_PRIORITIES=jobs`; a preset without them shows the card
  rule on in `int2a` and off in `int1`.
- #18: with a saved relative game path and a working folder elsewhere, `int1`
  printed the relative path (a start that fails), `int2a` the absolute one.
- #25 on a copy of a real club log: no floor passes; floor 30 passes and prints
  the target; floor 33.5 fails with exit 2 against a p5 of 32.8; 0, NaN,
  infinity and -1 are refused with exit 1. With `VICTORY_LOG_FILE` set to the
  input, `int2a` left the input unchanged, while `int1` cut it to 0 bytes.
- #16 and #17 passed their focused tests on Windows (a controls file with a
  UTF-8 signature edited through the launcher's read and write keeps one
  signature and one line; a file another program holds without read sharing
  is refused and left as it was) and the hle controls tests. They were not
  tried by hand in the launcher window.

### Not done, and what still needs checking

- The D3D12 debug layer is not installed on this PC (no
  `D3D12SDKLayers.dll`; it comes with the Graphics Tools optional feature, a
  Windows change left to the owner), so #26's deferred cleanup and #3 were not run
  under it. `VICTORY_D3D12_DEBUG=1` in a diagnostics build is ready for when
  the owner installs it.
- The final branch (`int2a` with #3 and #19) has not been run on the card as one
  build; `int2b` contained both plus #15 and #20.
- #26's forced bulk null-block failure and its device/twin assertions were not
  exercised on the card; the merged unit tests pass.
- #2, #4, #6, #7, #8, #9, #10 and #11 were not evaluated in this round. Fork
  PR #1 (FOV) stays withdrawn and was not merged.

## Remaining candidates, 8 December 2026

The eight remaining opt-in drafts were merged one by one on
`integrate2/1208`, a branch of `integrate/1207`, in the order #11, #2, #6, #7,
#8, #9, #10, #4. Each merge is a real merge (`--no-ff`); a fix the merge needed
is its own commit naming the PR. `integrate/1207` was merged in twice on the
way (`b4d9f8e` and `b086917`, the latter with the minidump test fix). The fork
PR "mouse icons" (`6801d5d`) was not fetched and was not evaluated; the
withdrawn FOV PR was not merged.

Builds: `int3` is `integrate/1207` with the `streamHold` title patch (sha256
`cb08e90d…880de`); `int4` is the evaluation branch at `1ce1a8f` (sha256
`2dc9b32227a5fd76dad358cf5a5d505c8898f0e47fb12755dd6b19ea5b8aab89`).

### Final state: integrate3/1208

Merged: #11, #2, #7, #9 and #10, with `fix(#11)`, `fix(#7)` and `fix(#9)`.
Deferred: #6 (the 32 MB run was 1.9 fps lower and needs a repeat), #8 (it
makes every PC translate and warm again; it belongs with the next epoch
change), #4 (the `F2` collision), the fork PR "mouse icons" (not fetched) and
the withdrawn FOV PR.

`integrate3/1208` is `integrate2/1208` with #8, `fix(#8)` and #6 reverted
(`git revert -m 1` for the merges), then two finished local branches merged:
`fix/crash-1208` (`d8683f4`: a pending async call canceled while its work runs
is left alone, buffer views past the address space are left null, the title's
break for a full streaming pool is named in crash reports) and
`feat/joinwake-1208` at `0e71525` exactly (the join report and join wake for
the title's task graphs and `VICTORY_KEEP_PRIORITY_BOOST`, all off by default,
and how long the memory line's queries took). Nothing of `fix(#8)` is kept:
its `build.rs` change was a fix of #8's code and its inventory test is a file
#8 adds; #2's switch stays keyed in `shader_cache.rs` only when on, as #2
wrote it. None of the reverts and merges had a conflict. The shader cache
identity is again the one of `integrate/1207` (epoch 17, the same addresses as
`int3`).

The by-hand checks for #9 and #10 below still apply; nobody has tried either
with a pad or a person at the keyboard. The CI set and the two card runs of
this branch's build (`int6`, on the `cache-epoch17` folder itself) are reported
with the branch.

### Decisions during the evaluation

- #11 kept, with `fix(#11)`: the collector refused the data folder when
  `%LOCALAPPDATA%\revictory` is the junction to `vicity` left by the rename,
  so no bundle was made on a renamed PC. It now reads `VICTORY_HOME`, else
  `vicity`, else `revictory`, like the program; the script's test gained the
  junction layout and `VICTORY_HOME` cases (it fails without the fix).
- #2 kept. Off by default; no epoch change (see below).
- #6 kept on `integrate2/1208`, deferred on `integrate3/1208`. Off by
  default (budget 0 keeps every translation).
- #7 kept, with `fix(#7)`: the PR had removed the test
  `a_short_write_keeps_only_the_unwritten_suffix`; it is restored and passes.
- #8 kept on `integrate2/1208`, deferred on `integrate3/1208`, with
  `fix(#8)`: `build.rs` parsed `Cargo.toml` as a lone value,
  which toml 1 refuses, and the switch inventory test did not know #2's
  `VICTORY_NATIVE_F16_RNE` (now listed as separately keyed). #8 changes the
  cache address of every translation (see below), so taking it means one
  re-translation and warm on every PC.
- #9 kept, with `fix(#9)`: the base renamed the Y action to
  "Interact / Enter vehicle"; the PR's test expected the old label.
- #10 kept. The merge needed the base's `sony` pad field in #10's test pad and
  the new pad-trait arity; both are inside the merge commit.
- #4 reverted (`git revert -m 1`): `F2` is the base's mouse-capture key
  (`overlay/input.rs`, reserved in the controls), and #4 installs its hook and
  takes `F2` even with first person off. Two base tests failed with it: the
  launcher's pinned preset environment (#4 always sets its first-person switch)
  and the launcher layout check (its new row overlaps). Its own three tests
  passed. It needs another key and a hook that is installed only when on.

### Conflicts

- #2, `docs/shader-status.md`: both new sections kept (offline translator
  comparison from the base, native FP16 rounding from #2).
- #6, `draw.rs` tests: both kept; the base's bind census keys its groups by
  #6's `memo_id` instead of the plan's address, like the memo itself.
- #8, `shader_cache.rs`: #8's `emitter_switches` encoding kept and #2's
  `VICTORY_NATIVE_F16_RNE=1` appended only when on.
- #8, `rayquery_hook_tests.rs`: #8's `#![cfg(test)]` and the base's doc line.
- #9, `gameinput.rs`: the base's key gate and wheel filter and #9's prompt
  activity both kept in the host key poll and the mouse path.
- #10, `gameinput.rs` and `hid.rs`: #9's prompt fields and #10's scripted keys
  both kept; `pad()` samples the scripted input once per poll.
- #4 (before the revert): overlay widgets, exports and the `F2` arms of both
  sides kept, which is where the key collision showed.

### Translator epoch and the cache

`TRANSLATOR_VERSION` stays 17. No PR changes the DXIL of a translation with
its feature off: `translate-ab` on the card's profile (wave64, validator on)
over the title's archive, `int3` against `int4`: 26,698 programs on both
sides, 26,503 emitted, 0 rejected, 0 differences (998 s). With
`VICTORY_NATIVE_F16_RNE=1` and nothing else: 2 programs differ (two compute
programs that use the half wave sum, 1.9 KB smaller each), 0 rejected. #2's
switch has its own fingerprint only when on, so an epoch bump is not needed.

#8 does change the cache address of every translation (the switches are
encoded differently, and the host key returns early without lifting), so an
`int4` build misses every entry of an `int3` cache and also rewrites the
folder's shared files. `int4` therefore used new folders seeded by copying
`cache-epoch17`: `cache-epoch17-int4` and `cache-epoch17-int4-f16` (for #2
on). Translation took 174 s each (25,985 shaders, 18,120 containers without a
program as before), `warm --used` 9-10 s (5,310 pipelines made, 27-28
compiled). Every card run below read 4,784 shaders from the cache and
translated none.

### Off paths

- #11: no program code.
- #2: `f16_nearest` reads one cached flag and emits the old code when off; the
  cache key is unchanged.
- #6: `Shader::translated()` (pipeline creation only) takes a per-shader lock,
  the global cache lock and a lookup; the draw path's `Stage::translated()`
  became a plain reference. Diagnostics builds log one more memory line.
- #7: the mapped scan is opt-in (`VICTORY_PIPELINE_BOOK_MMAP=1`), but three
  recorder changes are always on: a `known-recorder.lock` claim (a second
  recorder does not record), the torn-tail repair moved to the writer handle,
  and appends retry three times 5 ms apart on a sharing violation.
- #8: identity only (above); `victory shaders` now clears the stamp first and
  exits 1 if any store fails.
- #9: with `VICTORY_ACTION_PROMPTS` unset the key poll returns as before and
  the panel draws nothing; the startup card now also needs its setting to be
  shown, so no empty overlay pass runs when it is switched off.
- #10: the hook is installed only with `VICTORY_DS_TOUCHPAD=map` on the 1.0.2.1
  executable; touch tracking is gated on it. Always on: a DualSense report 0x01
  of 64 bytes or more over Bluetooth is read as a basic report (a fix), and the
  scripted input is sampled once per poll. The touch hook carries offsets and
  signatures adapted from GPL-3.0 code (the repository is GPL-3.0-or-later).

### Tests per PR

#11's script test passes; #2's `native_f16_rne_*` 3 of 3 (card and WARP), with
the switch on the two FP16 rounding tests and the RDNA 2 single-instruction
test pass; #6's `translation_cache_*` 5 of 5; #7's `pipeline::known` 12 of 12
with and without the mapped scan; #8's `source_identity` 6, `shader_cache` 12,
the precompile, stamp and pipeline-cache tests and the shader library (361
passed, 6 ignored); #9's prompt tests 6 and the gameinput tests (46 passed,
1 ignored); #10's gameinput tests 57 passed, 1 ignored, default and
diagnostics; the loader library 188 of 188.

### Card runs

Club, quality 4, 100 s, the gate's replayed input, `VICTORY_CARD_OWNS_ALL=1`,
`VICTORY_TITLE_PRIORITIES=jobs`, one run each, in this order. The gate's
verdict is FAIL for all of them only because a 100 s run is shorter than its
300 s gameplay minimum.

| Run | Build, settings | fps | p5 | over 50 ms | longest ms | device losses | refused streams |
|---|---|---|---|---|---|---|---|
| p2-int4-off | int4, all off | 35.4 | 34.1 | 4 of 2,233 | 287 | 0 | 0 |
| p2-int3-off | int3, all off | 35.1 | 28.6 | 4 of 2,210 | 279 | 0 | 0 |
| p2-int4-f16 | int4, #2 on | 35.0 | 33.7 | 4 of 2,204 | 266 | 0 | 0 |
| p2-int4-lru | int4, #6 at 32 MB | 33.5 | 30.5 | 4 of 2,160 | 245 | 0 | 0 |
| p2-int4-mmap | int4, #7 mapped scan | 34.8 | 33.0 | 4 of 2,207 | 234 | 0 | 0 |
| p2-int4-ui | int4, #9 `keys` and #10 `map` | 34.4 | 27.8 | 5 of 2,183 | 267 | 0 | 0 |

No run had an error line, a panic or a crash; warnings were 249-250 in every
run. The #6 run is the lowest; one run each is within the spread seen before,
but it should be repeated before the budget is recommended. In the last run
the log said `Sony touchpad map gestures enabled`, and the screenshots at 60 s
and 95 s show #9's "On foot" panel in the lower right with every key
"Unbound" (the gate's controls file binds nothing); its fourth row (Shoot) is
cut at the window's lower edge in both screenshots.

### Support bundle (#11)

Made from `int4` after the runs: a 83 KB zip with three entries,
`summary.json` (Windows version, processor, memory, the two GPUs and drivers,
the executable's sha256, the saved overlay's FSR settings, log metadata),
`play.log` and `crashes.log` (the last 254 KB of each). No game file, no
picture, no save. The user profile appears 15 times as `C:\Users\[profile]`;
the user and computer names appear nowhere. The newest `play-*.log` was from
5 December, since gate runs log into their own folder, so the bundle shows an
old play session; worth a line in the script's output.

### What the owner should check by hand

- #9: set `VICTORY_ACTION_PROMPTS=auto` (launcher, Advanced, extra settings)
  with the usual controls file. On foot, the lower right shows "On foot" with
  Jump / Climb, Interact / Enter vehicle, Aim and Shoot and the first key of
  each in `controls.txt`. Touch the pad: the labels change to the pad's
  (PlayStation for a DualSense, Xbox for others); press a key: they change
  back. F1 hides the panel while the menu is open. Check that all four rows
  are inside the window at 2560x1440 and in a smaller window.
- #10: connect a DualSense by USB as player 1, set `VICTORY_DS_TOUCHPAD=map`,
  open the world map outdoors: one finger drags the map, two fingers spread
  or pinch to zoom around the reticle, lifting all fingers ends a gesture.
  Repeat over Bluetooth (the report 0x01 fix). With the setting off, the
  touchpad click must still work as before.
- #4 (not merged): if it comes back with another key, check that the mouse
  capture on `F2` still toggles with first person off and on.

### CI of the evaluation branch

On `1ce1a8f` with this section: clippy with `-D warnings` passed for the
default and the all-features build; `cargo test --workspace --locked` passed
2,213 tests (69 ignored); the all-features run with one test thread passed
2,318 and failed 1 (71 ignored), the known
`host::stamps::tests::a_submissions_times_are_the_pcs`; the release build
passed. The minidump test ran and passed in both test runs (the fix from
`integrate/1207`), so nothing was skipped. A first draft of this section named
#4's first-person switch, which no source reads after the revert, and
xtask's documented-switch check refused it; the wording was changed.

### Decision

- Into `rt-30fps` now (`integrate3/1208`): #11 (with its fix), #2, #7, #9,
  #10. They are off by default or (#7, #10) change only file sharing and a
  Bluetooth report; none changes a translation with its switch off.
- Later: #6, after a repeat of the 32 MB run against the budget off (it was
  1.9 fps lower in one run); #8, which is sound but makes every PC translate
  and warm again (about 3 minutes), so it belongs with the next epoch change.
- Not: #4 as it stands (the `F2` collision).
