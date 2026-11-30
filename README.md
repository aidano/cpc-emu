# Amstrad CPC Emulator (Rust)

Work in progress!

## Running

Boot a CPC 6128:

```
cargo run -- --rom roms/cpc6128.rom
```

`cpc6128.rom` is the OS + BASIC 1.1 pair. AMSDOS — the disc filing system —
is a *third, separate* ROM on the real machine (upper ROM socket 7, the
internal disc interface), so the emulator auto-fits an `amsdos.rom` image
found next to the main ROM into slot 7 when the main ROM is a 664/6128-class
image ((c) 1985 OS). The machine then boots disc-enabled like the hardware:
`CAT` reads drive A instead of the tape catalogue.

Options:

- `--no-amsdos` — boot without the automatic fit (a tape-only machine).
- `-e/--exprom <path>[:slot]` — fit another expansion ROM (default slot 7);
  this replaces the auto-fitted AMSDOS.
- `--dsk <file>.dsk` — insert a disc image into drive 0.

- `--display slint` (window, default) or `--display terminal`
  (with `--terminal-scale full|half|braille`).
- `--mute` — disable audio output.
- `--no-joystick` — disable USB gamepad support entirely.
- `--no-joy-keys` — keep the joystick ports but stop the gamepad from
  driving the guest keyboard.
- `--screenshot-dir <DIR>` — where Ctrl+S writes screenshots
  (default: `/tmp`).

### Hotkeys (window mode)

All Ctrl-modified keys are intercepted by the host and never reach the
guest: Ctrl+P pause/resume, Ctrl+R cold reset, Ctrl+M mute, Ctrl+F
fullscreen, Ctrl+S screenshot (saves the current display frame as
`cpc-emu-YYYYMMDD-HHMMSS.png` — the window title confirms where),
Ctrl+D pick a `.dsk` file to swap into drive 0 (the window title
confirms the load), and Ctrl+Q quit.

## Swift package (iOS app)

The same core ships as a Swift package for the iOS app: the portable
emulation core (built `--no-default-features --features ffi`, so no Slint,
cpal or gilrs) compiled into an XCFramework, with UniFFI-generated Swift
bindings over the host seams in `src/ffi.rs` (start/stop, key events, frame
drain, audio-sample drain, disc swap).

```
./build-spm.sh          # regenerates CpcEmu/ (bindings + XCFramework)
```

`CpcEmu/` is fully generated and gitignored — run the script once after
cloning, and after every change to the Rust core or the FFI surface. An
Xcode project consumes it as a local path dependency (`Add Package
Dependency… → Add Local… → CpcEmu/`) and imports `CpcEmu`. The package
keeps a macOS arm64 slice so the bridge can be smoke-tested without Xcode:

```
# in any scratch SwiftPM executable depending on the local package
emu = try CpcEmulator(rom: romData, expansionRom: amsdosData, disk: nil)
emu.start(sampleRate: 44100)
let frame = emu.readFrame()        // 768×272 RGBA8
let samples = emu.readAudio(maxSamples: 4096)  // mono f32
```

### iOS app

`ios/` holds a SwiftUI app (XcodeGen project). Regenerate the package, then
the project, then build/run from Xcode as usual:

```
./build-spm.sh                # CpcEmu/ package (bindings + XCFramework)
cd ios && xcodegen generate   # CpcApp.xcodeproj (gitignored, generated)
open CpcApp.xcodeproj
```

The app starts on a boot panel: pick the OS ROM (16K or 32K OS+BASIC),
optionally an AMSDOS ROM for the disc interface, then run — or, when the
app bundles the firmware images (copied from `roms/` by `build-spm.sh`),
it boots the 6128 straight away. AMSDOS handling mirrors the desktop CLI
exactly: a bundled AMSDOS is auto-fitted into upper ROM slot 7 only for
664/6128-class OS images (the (c) 1985 marker), while a ROM picked
explicitly is always fitted. Picked files are persisted as
security-scoped bookmarks, so the next launch boots the same setup.
While running: a disc picker (inserts `.dsk` images at runtime through
the `Input` channel), eject, cold reset, pause, and an on-screen CPC
keyboard + virtual joystick (cursor keys + Space fire) wired through the
guest keyboard.

Note on signing: the project is generated with `DEVELOPMENT_TEAM` empty —
set your team in Xcode before building for a device.

### Sound

The AY-3-8912 PSG is emulated — three tone channels, the noise generator and
the envelope shapes — using the chip's timing model (1MHz PSG
clock, tone = clock/(16·period)). Samples are mixed to the default audio
output via `cpal`: WASAPI on Windows, CoreAudio on macOS, ALSA on Linux, at
the device's sample rate. On machines without an audio device the emulator
logs a warning and runs silent. The `audio` feature (on by default) can be
dropped with `--no-default-features` for a soundless build.

Audio production is tied to executed machine time, rendered in ~5ms slices
inside the emulation loop: the audio timeline always matches the machine's,
and PSG register writes land in the audio within one slice. The emulation
itself runs in a dedicated thread — paced by a drift-correcting 50Hz
schedule, feeding the display through a latest-wins mailbox and the audio
stream through a lock-free ring — so window/UI work can never stall sound
production. If the host genuinely can't keep 50Hz the emulated machine —
and with it music tempo — slows coherently; build with `--release`.
`RUST_LOG=debug` metering shows the render, machine and stream rates.

### Joysticks

USB gamepads drive the CPC's joystick ports through the `joystick` feature
(on by default), polled cross-platform with `gilrs`: XInput/DirectInput on
Windows, evdev/libudev on Linux, IOKit HID on macOS. The
CPC wires its joystick ports into the keyboard matrix — joystick 0 owns
matrix line 9, joystick 1 shares line 6 with keys — so the gamepad state is
applied to the same matrix the PSG scan reads, and games see it like real
hardware. With no gamepad the emulator logs the detection result and runs
normally; on Linux the `libudev` system library must be present.

Mapping (per pad): D-pad or left stick are the directions, the bottom face
button (A/✕) is fire 1, the right face button (B/○) is fire 2, and Start is
the CPC's Return. The first two pads connected map to players 1 and 2; a
disconnect re-slots the rest. With keyboard mirroring on (default), the
directions also press the guest's cursor keys, the face buttons press
Space, and Start presses Return — so keyboard-only games work from the pad
too; `--no-joy-keys` restricts the pad to the joystick ports alone.

Mirroring is applied from the polled pad state on every matrix read
(alongside the joystick ports), so it cannot leave a stuck key behind,
and a reset re-applies it within one frame. The terminal display accepts
pad input the same way.

### Logging

`RUST_LOG=debug` is safe to run games with: the emulator's debug output is
event-driven — guest key events (`key '\n' pressed=true`), joystick mask
changes (`player 1 mask 00 -> 21 [fire1]`), gamepad connect/disconnect and
once-per-second audio metering — enough to pinpoint a pad whose idle state
drifts into held input or a host key whose event text never maps. Scope it
to the emulator's own input modules to silence third-party noise:

```
RUST_LOG=cpc_emu::joystick=debug,cpc_emu::host=debug
```

A once-per-second `keyboard reads/s` line shows what the guest polled from
the matrix — which lines, and any output-mode reg 14 reads — so a game whose
input code stops polling (or never polls line 7 while you press `3`) is
visible directly, independent of whether keys are pressed.

The per-instruction Z80 trace (machine code, assembly, registers — millions
of lines a second, throttling the machine) lives at `trace` level and is
opt-in only:

```
RUST_LOG=cpc_emu::runtime=trace
```

## Tests

```
cargo test                                              # unit tests
cargo test --test boot -- --ignored --nocapture         # full boot to READY (needs roms/)
```

## Known issues

- Register writes take effect at the next ~5ms audio slice boundary: music
  and firmware beeps are correct, but digidrum-style PCM tricks that
  rewrite registers mid-frame are not cycle-accurate yet.
- Long instructions (block copies) execute atomically between yields: an
  interrupt that arrives mid-block is taken at the block-op yield boundary,
  not the exact Z80 instruction end.

## Interrupt / event machinery

The gate array's interrupt counters run per scanline boundary, interleaved
with the CRTC's advance: one HSYNC per line, a 52-line wrap asserting INT,
and the VSYNC+2 counter reset issuing the frame-fly interrupt when the
counter is below 32. Long instructions (block copies crossing many lines at
once) produce exactly the same cadence as line-granular execution — the
firmware's boot delay and its frame-fly event machinery both count these
edges. This is what makes the boot-order-sensitive firmware work: AMSDOS's
disc operations schedule their motor spin-up and motor-off handlers through
the firmware's frame-fly event queues (B8B9/B8BB/B8BD), and raster games
like Gryzor key their per-frame display-band reprogramming off the same
event stream. The full `CAT` directory listing and Gryzor's in-game
raster splits both depend on it; `tests/chunk_bisect.rs` asserts the
cadence stays chunk-independent.

## CPU coverage

The full ED block-I/O family is implemented with hardware-accurate
semantics — INI/IND/OUTI/OUTD and their repeat forms (the transfer loops
inside AMSDOS and commercial disc loaders, e.g. Gryzor), including the
NMOS flag quirks (N from the data's bit 7, H/C from the bus-address
leak, the parity-of-B+k P/V behavior) and the undocumented `ED 70`
(IN F,(C)) / `ED 71` (OUT (C),0). An opcode the emulator does not
implement aborts the process loudly, logging the opcode and the
instruction's PC (`Unimplemented instruction: ED AB at PC=0x...`); on
iOS that abort produces a real crash report for diagnosis.