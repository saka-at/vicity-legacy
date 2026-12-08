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
