# Performance notes

The first milestone, 30 fps or more in every test scene with even frames, is reached
in the night club, Chapter 3 and the opening. The city drive, at 28–30 fps, is the
scene still missing; with balanced detail (`VICTORY_TITLE_PATCH=cascades=3,grassShadows=0`,
`VICTORY_TITLE_QUALITY=lodScale=0.85`, `VICTORY_TITLE_TEX_POOL_MB=4400`: three instead
of four sun shadow cascades, no grass shadows, slightly nearer detail steps) it ran at
30.6–31.1 fps in five drives. 40 fps and more is reached in Chapter 3 walking and in the
opening at FSR 4 Quality.

Every scene is limited by the processor, not the graphics card: FSR Balanced and
Performance give no more frames than Quality (night club 32.5 and 31.8 fps against
34.0). The biggest single gain of 7 December was the title-thread priority mode
`jobs`: +1.5 to +4 fps in every scene, and the frames over 50 ms fell from 3–5 % to
0.2–0.7 %.

In the city drive the title loads streamed data again and again: 86 % of what it
loads was loaded earlier in the same run. This is the open lead for that scene and
for the late textures there.

| | |
|---|---|
| Target | 40–60 fps at 1440p with ray tracing, never under 30 fps, few frames over 50 ms, about 20 GB of RAM |
| Working set | The game's working set is 17.0–18.2 GB (7 December) |
| Translator threads (5 December) | 6 are faster than 10 or 12 on this 8-core processor (26.8 against 25 fps in the city); 4 are 1.5 fps slower but leave only 1–2 % of frames over 50 ms |
| Series S profile (5 December) | Chapter 3, standing: 32 fps, no frames over 50 ms |
| Ray tracing | Hardware ray tracing (DXR 1.1 ray queries) in place of the title's own builder and walk: about twice the frame rate of the software path |
| FSR | FSR 4 or 3.1 upscaling, and frame generation: about 60 pictures a second shown from about 30 made |
| Committed memory (5 December) | Up to 30 GB committed after a long drive in the city (goal: about 20 GB of real RAM); the card's memory at 12.7 of 13.7 GB |
| Streaming | No freezes; textures and models keep up at normal speeds and catch up quickly at high speed |
| Shaders | Every shader the title uses translates |
| Audio | Music, effects, TV and phone-call speakers, reverb |

**Being built (December 2026):**

- *Table lists.* Translated shaders read their views through a list of slots instead
  of the title's own descriptor order, so the per-draw table work goes away (the
  design of [larp](#credits)). The runtime side is built and its audit matches today's
  path entry for entry; it is not yet cheaper and no shader reads lists yet.
- Frame generation: a HUD-free picture, async compute, smoother pacing.
- Memory: the streaming heap's size, tighter texture blocks, a budget for the card.
- Card time: streamed geometry copied once to the card, and a split of our own steps.

**Presets to start from** (launcher, see [The launcher](runtime-guide.md#the-launcher)): `walk-six`
(native 1440p, 6 translator threads), `walk-four` (4 threads, fewest long frames),
`walk-six-framegen` (FSR Quality with frame generation and the detailed stats
overlay), `walk-series-s`.

**Working well:** streaming without freezes, TV and phone audio, car lamps, lit
interiors and outdoor lighting without ray tracing (a stand-in for the title's
traced indirect light), no popping objects, the intro movie playing as it should.

