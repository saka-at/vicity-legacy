<p align="center">
  <img src="apps/victory/assets/logo.png" alt="Vicity logo" width="160">
</p>

# Vicity

Vicity (formerly ReVIctory) runs one Xbox Series X title on Windows using Direct3D 12. It targets the Radeon RX 9070 XT.

> **This repository contains no game files, code or assets.** You need your own copy
> of the game. The project is not affiliated with or endorsed by the game's developer
> or publisher.

## Status

*As of 2026-12-08.* Measured on one PC: Ryzen 7 9800X3D, 32 GB RAM, Radeon RX 9070 XT
(16 GB), 2560×1440 output at 60 Hz. Series X settings, **hardware ray tracing on**,
FSR 4, 60 fps cap unless a row says otherwise. Each figure is from a run of 100–300 s;
two runs of the same build differ by about ±0.7 fps.

| Scene | Rendering | Frame rate | Frames over 50 ms |
|---|---|---|---|
| Vice City night club (the heaviest scene), standing | FSR 4 Quality | **33–35.7 fps** | 0.2–0.3 % |
| the same | native 1440p (FSR Native AA) | 30.1 fps (slowest 5 %: 29.6) | 2 % |
| the same | native 1440p with frame generation | 30.4 fps made, 60 pictures a second shown (98.8 % of pictures up for exactly one refresh) | |
| Chapter 3, standing | FSR 4 Quality | **38–40 fps** | under 1 % |
| Chapter 3, standing | native 1440p | 37.8 fps | |
| Chapter 3, walking | FSR 4 Quality | 42–44 fps (slowest 5 %: 34–36) | |
| Chapter 3, walking | native 1440p | 39.8 fps (slowest 5 %: 29.7) | |
| Opening (coffee shop, cuts, chapter 1 cutscene, boat ride), 300 s | FSR 4 Quality | 40.2 fps, slowest 5 % 31.1, no 5-second stretch under 30 | 17 of 9,928 frames |
| Opening | native 1440p | 36.8 fps | |
| City drive (the game's own driver in traffic), while moving | FSR 4 Quality | **28–30 fps** (slowest tenth 25–26) | 7–8.5 % of pictures stay up 50 ms |
| City drive, while moving, balanced detail (see below) | FSR 4 Quality | 30.6–31.1 fps (slowest tenth 27–28) | |
| City drive, while moving | native 1440p | 28.9 fps | |
| Any scene with the 30 fps cap and `VICTORY_PRESENT_ALIGN=1` | FSR 4 Quality | 30.0 fps with 149–150 of 150 pictures up for exactly two refreshes (33.3 ms); city drive 29.1 | |

[Detailed measurements and development notes](docs/performance-notes.md)

**Known issues:**

- With ray tracing the frame rate is 30 fps or more in the night club, Chapter 3 and
  the opening, but not in the city drive, which runs at 28–30 fps with FSR 4 Quality
  (slowest tenth 25–26 fps). Textures and vehicles appear late there and shadows
  arrive late.
- At the 60 fps cap frames are still uneven: in the night club about 62 % of pictures
  stay up for 33 ms, 36 % for 17 ms and 2 % for 50 ms. The 30 fps cap with
  `VICTORY_PRESENT_ALIGN=1` gives even 33 ms frames; frame generation shows 60
  pictures a second from 30 made.
- On the drawbridge in the city the steel grating road can turn black for one to
  seven seconds just after it comes into view: the traced light does not reach it.
  Seen in 4 of 13 test drives at the standard title texture pool (3,977 MB), in 3 of
  3 at 3,600 MB, in 1 of 8 with `VICTORY_TITLE_TEX_POOL_MB=4400`, and in 4 of 7 with
  that pool and the `streamHold` title patch, which is why the patch is off by
  default. The cause is being looked for.
- Committed memory grows to about 30 GB in long sessions; with 32 GB of RAM a large
  page file is needed.
- A surface can still turn gray for a moment while its texture is swapped. Two fixes
  made this rarer (2026-11-29); not every cause is found.
- In some sessions trees and props vanish for single frames. One fault behind it is
  fixed; the flashes were still recorded after that, so the cause is not settled.
- Some cars and trucks lose their painted body at certain angles and look black. Being
  investigated.
- Frame generation can leave faint ghosts of moving things at low frame rates. FSR 4's
  ghosts less than 3.1's, but it is given a fixed camera in place of the game's.
- Interiors lit mainly by visible lamps can look slightly dimmer than intended
  (raise the lighting stand-in with `F7` or in the menu).
- The first run of a new build stutters until the driver has made its pipelines
  (see [Quick start](docs/runtime-guide.md#quick-start), step 4).
- Mouths don't move with speech in cutscenes and conversations (blinks, brows and
  bodies do); being investigated.

## Requirements

- Windows 10 or 11, x64, a CPU with AVX2
- A Direct3D 12 GPU with shader model 6.6 and mesh shaders. Developed on an RX 9070 XT
  (16 GB); other GPUs may work but are not tested here.
- 32 GB of RAM at the very least; **64 GB recommended**
- [Rust](https://rustup.rs/) (the toolchain version is pinned in `rust-toolchain.toml`)
  and the MSVC build tools (Visual Studio Build Tools, "Desktop development with C++")
- Your own dump of the game

## Quick start

1. Download the Windows zip from [Releases](https://github.com/saka-at/vicity/releases). Extract it and place the executable beside your own `game_scarlett_master.exe`. To build from source, follow the [build instructions](docs/runtime-guide.md#quick-start).
2. Open `victory.exe` and choose a profile under Basic.
3. Open Advanced, then Game & Tools. There, translate the shaders and warm the used pipelines.
4. Press Play when preparation finishes.

## Built-in profiles

Quality starts with Series X detail, hardware ray tracing, FSR 4 Quality at 1440p and a 60 fps cap. The measurements below used a Ryzen 7 9800X3D and Radeon RX 9070 XT.

- **Quality**. Series X detail. Night club 35 fps, Chapter 3 39, opening 42, city drive 29-30.
- **Balanced**. Three sun cascades, grass shadows off, detail steps 15% nearer. City drive 30.6-31.1 fps.
- **Smooth 30**. Display-aligned 30 fps. In the club every measured frame lasted 33 ms.
- **Smooth 30 Native**. Native 1440p at a 30 fps cap. In the club 98-99% of frames lasted 33 ms.
- **Frame generation**. Adds a picture between game frames. Keeps the measured 60 fps cap. Select a 30 fps cap for a 30-to-60 target.
- **Series S / Performance**. Lower console detail, hardware ray tracing and the game's own upscaler. Chapter 3 standing still measured 32.5 fps.
- **No ray tracing**. Quality with hardware ray tracing off. Frame rate unmeasured.

[Launcher, controls, switches, portable scripts and troubleshooting](docs/runtime-guide.md) | [Windows release workflow](docs/release/README.md)

## Support

For a bug report, choose **Report a problem** on the launcher's Basic page. Review the local ZIP before sharing it. [Support bundle instructions](docs/runtime-guide.md#support-bundle).

Vicity is developed in spare time and costs nothing to use. If you want to help with
the costs, you can do so at <https://www.paypal.me/sakacom>. It is entirely optional.

## Credits

This is a tree of other people's work with more on top. The history is kept, and
commits taken from elsewhere name the commit and its author.

- **[VIctory](https://github.com/Marvisak/VIctory)** by Marvisak and its contributors:
  the loader, the runtime services, the Direct3D 12 back end and the shader recompiler.
- **[fxceless/victory-fork](https://github.com/fxceless/victory-fork)**: the fork this
  line started from, and the people whose pull requests it carries.
- **VIctory on an RX 7900 XTX**: the porting approach, renderer patches and much of the
  submit pipeline this fork builds on.
- **[DexNom/VIctory](https://github.com/DexNom/VIctory)**: ray tracing fixes, cube
  gradients, sparse textures, the title profile and the PC FidelityFX bridge.
- **[Belobug/VIctory-Belobug-AMD](https://github.com/Belobug/VIctory-Belobug-AMD)**: the
  ambient light idea, pipeline workers, and work by romainhedouin.
- **[FQY55kai/ZJOU-VICTORY](https://github.com/FQY55kai/ZJOU-VICTORY)**.
- **[myokex/victory-amd](https://github.com/myokex/victory-amd)**: the guard over every
  view of a page (with Spexivus, joroyt and tightfall), and Joshua Odom's reads into
  title memory.
- **Geckomacabre** and **cxy0072019-sketch**: the texture read-back.
- **[XCL](https://github.com/ivall/xcl)** (GPL-2.0-only) was read for how the same title
  behaves under another layer; no code of it is here.
- **[ReTerryDavis/ReVIctory](https://github.com/ReTerryDavis/ReVIctory)** and the
  people behind its pull requests: the tree this one was forked from; fixes are still
  taken from it (the console-instruction race, the upload scan, the pipeline library
  per adapter, the in-place copy fix, the present release).

**Projects this one learned from.** Their code is not all here, but their ideas and
measurements shaped the work:

- **larp** (the "CNF" build) and its AMD forks,
  **[gamingwithhomie/larp](https://github.com/gamingwithhomie/larp)** and
  **[iceboerg00/larp-amd](https://github.com/iceboerg00/larp-amd)** (GPL-3.0-or-later):
  the table-list descriptor design, classing the title's buffers at their creation
  call, the frame-rate setting, the detailed statistics panel; the forks' AMD fixes
  were read for what applies to RDNA 4.
- **[lobomfz/VIctory-xmem](https://github.com/lobomfz/VIctory-xmem)** and its
  contributors: memory work, the sweep that runs behind flights, FSR on the Series S
  profile, and many measurements on AMD cards.
- **[eikkapine/jaxe](https://github.com/eikkapine/jaxe)**: compared against on the same
  PC, scene by scene.
- **mandy**, another line of the same family: read for comparison.

This fork's changes were made with [Claude Code](https://claude.com/claude-code).

## License

GPL-3.0-or-later, as VIctory. See [LICENSE](LICENSE); the one file that is not covered
is named in [docs/asset-policy.md](docs/asset-policy.md).
