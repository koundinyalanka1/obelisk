# Build and verification

Run commands from the repository root in a POSIX shell. The two entry points are [build.sh](../scripts/build.sh) and [clean.sh](../scripts/clean.sh). Run either with `--help` to list its options.

## Host setup

Install Rust through rustup. The workspace selects the stable channel with rustfmt and Clippy. Use a C linker for the host and Python 3.9 or newer. Python helpers use the standard library.

The GPU build needs three host tools. `glslc` compiles GLSL, `spirv-val` validates the resulting modules, and `spirv-cross` checks buffer layouts and translates shaders for Metal. Put them on `PATH` or point `VULKAN_SDK` at an SDK containing them. The build also searches the Android NDK shader tools under `ANDROID_NDK_HOME` and `ANDROID_HOME`. Supply SPIRV-Cross separately if the NDK lacks it.

```sh
./scripts/build.sh
```

The host library lands in `target/release/`. Look for `libobelisk_psx_libretro.dylib` on macOS, `libobelisk_psx_libretro.so` on Linux or `obelisk_psx_libretro.dll` on Windows. The build generates shaders inside Cargo's output directory. Edit the GLSL in [gpu-hal](../crates/gpu-hal/shaders) and rebuild to change a kernel.

## Dependency and test inputs

The first build resolves Rust dependencies and creates a local `Cargo.lock`. Later commands use that resolution. Cleaning removes the lock, so a new resolution can select newer compatible transitive dependencies. Retain a copy of the lock alongside a release artifact if you need to reproduce that exact dependency graph.

To prepare for offline work, install the desired Rust targets and platform tools, then run the following while connected.

```sh
./scripts/build.sh prepare
```

This populates Cargo's cache and verifies the pinned Libretro headers and PlayStation GTE test table. The [input helper](../tests/bench-suite/inputs.py) checks SHA-256 digests and converts the table into 1,150 little-endian register cases under `target/test-inputs/`. The cases come from Jakub Czekański's [hardware tests](https://github.com/JaCzekanski/ps1-tests/tree/f727802fead11f1daa7549285548392ef87749cb/gte/test-all) under the [MIT license](../tests/bench-suite/fixtures/gte/LICENSE).

After preparation, `CARGO_NET_OFFLINE=true ./scripts/build.sh check` uses the local inputs. A downstream build invoking Cargo with `--locked --offline` also needs the lock and crate cache prepared in its checkout.

## Verification

| Command | Coverage |
| --- | --- |
| `./scripts/build.sh test` | Rust tests with default, fixed-clock, GPU timing and all-feature configurations, including the GTE vectors |
| `./scripts/build.sh check` | Formatting, Clippy, Rust tests, C probes against release libraries, and the host release build |
| `./scripts/build.sh diagnostic` | Separate diagnostic library under `target/diagnostic/release/` |
| `./scripts/build.sh vulkan` | Linux Vulkan diagnostic validation, including the local-read path |
| `./scripts/build.sh ios-simulator` | Rust tests and C probes in an iPhone simulator |
| `./scripts/build.sh android` | Rust tests and C probes on an Android device or emulator selected by `ANDROID_SERIAL` |
| `./scripts/build.sh cross` | Type checks for the Rust targets listed in the script |
| `./scripts/build.sh bench` | Serial host microbenchmarks |
| `./scripts/build.sh docs` | Rust API documentation under `target/doc/` |

The C release probes need a C compiler, Vulkan headers and loader, an available Vulkan driver, and MAME's `chdman` with CD and DVD creation support. They generate synthetic media in temporary directories. On macOS the probe can use the Android emulator's SwiftShader and NDK headers when `VULKAN_SDK` is unset. The Linux validation command additionally needs the Khronos validation layer and a driver with the required extensions.

The [PS2 fixture generator](../tests/bench-suite/ps2_fixtures.py) builds MIPS code, VU microcode and a synthetic reset ROM for the [Libretro probe](../tests/bench-suite/ps2_probe.h). The probe compares every pixel of a 640×448 scene with an overlapping sprite, blended triangle and edge points. It checks progressive and line-doubled output, NTSC and PAL pacing, Vulkan context recreation, a 48 MiB state round trip, corrupt-state rejection and stable memory pointers.

The synthetic ROM starts both processors, programs SPU2 and streams sectors through IOP DMA. The probe checks empty-drive startup, VFS settings reads, stereo output, DVD sector framing, ISO and CHD reads, a raw CD to DVD swap through an M3U playlist, region checks during disc replacement and cancellation during a VFS callback. These tests need no Sony BIOS or game files.

To generate just the two standalone test programs, run this from the repository root.

```sh
PYTHONPATH=tests/bench-suite python3 - <<'PY'
from pathlib import Path
from ps2_fixtures import elf
out = Path("target/ps2-examples")
out.mkdir(parents=True, exist_ok=True)
for name in ("ntsc", "pal"):
    (out / f"{name}.elf").write_bytes(elf(pal=name == "pal"))
PY
```

Open either ELF with the core. It draws a small orange square and a translucent red triangle at the top left, with green points along the bottom right. The image stays still and the program produces silence. The disc test exercises audio separately.

The simulator requires Xcode, an installed iOS runtime and the `aarch64-apple-ios-sim` Rust target. Android tests require the NDK, adb and the Rust target for the device ABI. These tests check execution and the frontend interface. Measure sustained frame pacing, audio underruns, memory and temperature separately on physical hardware.

### Playable PS2 example

[Afterglow](../examples/ps2/afterglow.c) is a small game compiled to MIPS code. Its [EE device routines](../examples/ps2/ee.h) poll a pad through SIO2, draw through GIF DMA and play ADPCM voices on SPU2.

Build it with Zig 0.14.1 using `./examples/ps2/build.sh`. Open `target/ps2-examples/afterglow.elf` in RetroPal. Start begins, pauses or resumes a race. Use the D-pad to change lanes and Cross to boost. The optional `--disc` build produces the [synthetic disc and reset ROM](architecture.md#playable-guest-test) for the headless probe. Keep that ROM separate from the frontend system directory used for commercial discs.

### Local PS2 firmware test

The [headless example](../crates/obelisk-core-psx/examples/ps2_bringup.rs) accepts a local ROM0 path, an optional disc path, a field count, an optional output PNG and a pad script. Use `-` for an empty drive or to skip the PNG. The firmware and media stay outside the source tree. This manual test is separate from the synthetic release suite.

```sh
cargo run --release --locked --offline -p obelisk-core-psx --features reference --example ps2_bringup -- \
    /path/to/scph39001.bin - 600 /tmp/ps2-menu.png
target/release/examples/ps2_bringup /path/to/scph39001.bin /path/to/disc.iso 420
```

The report includes the firmware region and version, both CPU program counters, guest sector reads, stereo frame count, image dimensions and number of nonblack pixels. The sector count excludes host-side validation of the boot record. The last optional argument uses the PS1 probe's zero-based `FIELD:BUTTONS` format. For example, `570:4000,590:0000` presses Cross for 20 fields. The menu may take several minutes to appear on the reference interpreter.

For a repeatable menu input check on the tested European 2.00 firmware, run 615 fields with `510:0040,520:0000`. Down should move the highlight from Browser to System Configuration. The labels depend on the settings file. For the North American 1.60 firmware, the corresponding check used 680 fields with `590:0040,605:0000`. A nonblack picture alone does not prove a game booted. Check the captured image and the guest read count together.

For a retail menu check, the tested European release of Naruto Shippuden Ultimate Ninja 5 with European 1.60 firmware accepted `1200:0040,1215:0000,1260:0010,1275:0000,1350:4000,1365:0000` to move down and back up, then confirm the language. Button values are hexadecimal masks. Release the button with `0000` before pressing it again. Field numbers depend on the disc, firmware and starting state.

### PS2 debug build

The `ps2-debug` Cargo feature adds traces, IOP breakpoints and snapshots for PS2 bring-up. Normal and packaged builds leave it off. Without the feature every trace condition is a constant `false`, so the code still compiles but never runs or reads the environment. Enable it with `reference` to build the headless example:

```sh
cargo build --release --locked --offline -p obelisk-core-psx --features reference,ps2-debug --example ps2_bringup
```

Each trace is enabled by its own environment variable and prints to standard error. Some print a line per bus access.

| Variable | Output |
| --- | --- |
| `OBELISK_PS2_TRACE` | CDVD N and S commands with their parameters, BREAK requests with the interrupted sector and remaining count, the IOP registers and stack at each N command, SIF register writes, drive DMA starts, unmapped EE loads and stores, and EE kernel console text. The example adds the sector count after each field that read sectors. Passing `--trace` in place of the PNG path sets this variable. |
| `OBELISK_PS2_SYSCALL` | EE system calls with their first three arguments, program counter and EE tick count. |
| `OBELISK_PS2_EXCEPTION` | EE exceptions other than interrupts and system calls. Reports the faulting PC, EPC, BadVAddr, Cause, tick and low 32 bits of each general register before the handler runs. BadVAddr can retain an earlier value for non-address faults. |
| `OBELISK_PS2_PROFILE` | On shutdown, reports EE cycles, scheduler grant counts (1–2, 3–16, 17–128 and 129–1024 cycles), VU running cycles and the busiest 64-byte EE RAM regions and primary opcodes. Counts visits by the burst decoder, including retries and excluding folded iterations. Each `EE short` line groups 1–2 cycle grants by armed DMA channel mask and flags. Bits 0 through 4 indicate VU1 running, a pending XGKICK, VIF1 waiting, PATH3 ready to drain and VU0 running. The three VU1 tables sample the micro PC and both instruction halves at grant boundaries while running. Stalled pairs may appear more than once. Extended opcode indices add 64 to upper subcodes and 128 to lower subcodes. Lower index 256 indicates an immediate. |
| `OBELISK_PS2_IOPBP=ADDR,...` | IOP registers each time the IOP reaches one of the hexadecimal addresses. While the variable is set the IOP runs one instruction at a time, which changes its timing. |
| `OBELISK_PS2_IOP_IRQ` | Changes to I_STAT during IOP execution and device advancement, with elapsed IOP ticks, both program counters and the size of the IOP time slice. Preserves normal execution timing. |
| `OBELISK_PS2_WATCH=ADDR,...` | Changes to aligned 16-byte blocks containing the specified hexadecimal EE RAM offsets. Reports the current EE PC, return address, tick and new data, including changes by DMA. The PC need not be the writer. Watching memory limits the EE to one tick at a time and can change timing. |
| `OBELISK_PS2_RPC` | SIF command packets sent to the IOP, four quadwords from each header. |
| `OBELISK_PS2_PAD` | Controller transfers with the bytes sent and received. |
| `OBELISK_PS2_CARD` | Memory card transfers, SIO2 control writes and SIO2 DMA starts with the first bytes and descriptor of each block. |
| `OBELISK_PS2_ADMA` | Writes to SPU2 AutoDMA control and IOP DMA channel 4 or 7 control, with address, block count, queued audio words and capture position. |
| `OBELISK_PS2_DMATAG` | Chain tags on the EE VIF, GIF and scratchpad channels with the tag pointer, tag contents, channel control and scratchpad address. |
| `OBELISK_PS2_CSR` | GS CSR and IMR reads and writes with interrupt status. |
| `OBELISK_PS2_IPU` | IPU register writes with the prior IPU state and the DMA channel 3 and 4 registers. |
| `OBELISK_PS2_VU` | VIF launches with the microprogram counter, running state, TOP, first data quadword and integer registers. Also reports the instruction pair on a VU1 execution error. |
| `OBELISK_PS2_MPG` | Microinstruction addresses and pairs after each completed VIF MPG upload, including wrapped writes. |
| `OBELISK_PS2_XGKICK` | VU1 PC after issue, integer registers, first GIF tag and up to 1,023 following quadwords from that tag at issue time. The VU can change memory before PATH1 reads it. |
| `OBELISK_PS2_PIXEL` | Decimal framebuffer coordinates `x,y`. For immediate triangles and sprites covering the point, prints vertex and register data with color and depth before and after the draw. Includes suppressed kicks and excludes deferred draws. |
| `OBELISK_PS2_DRAWS` | Primitive, rectangle, texture, blend and depth settings for draws with a clipped bounding box of at least 8,192 pixels. |
| `OBELISK_PS2_MEDIA_READS` | Successful disc file reads as `media-read OFFSET LENGTH` in decimal bytes. Includes disc identification and the boot record. Excludes ROM0 and companion files. For a multi-file image the offsets are relative to each file. |
| `OBELISK_GS_TRACE` | GS texture setup (TEX0) and local memory transfers (TRXDIR). |

The example also reads snapshot variables. A snapshot holds the complete machine state, including guest memory, and the probe's sector and audio counters. Guest memory contains firmware and game data, so store snapshots outside the source tree with the dumps. The snapshot format follows the core's save-state layout and changes with it.

| Variable | Effect |
| --- | --- |
| `OBELISK_PS2_EVERY=N:DIR` | Writes `fFIELD.state` and `fFIELD.png` to the directory every N fields. |
| `OBELISK_PS2_SAVE=FIELD:PATH` | Writes one snapshot before the given zero-based field runs. |
| `OBELISK_PS2_LOAD=FIELD:PATH` | Loads the snapshot and continues from the given field, which should be the one it was written before. Use the same ROM0 and disc. The field count still gives the last field. |
| `OBELISK_PS2_PAD2=FIELD:BUTTONS,...` and `OBELISK_PS2_STICKS2=FIELD:RXRYLXLY,...` | Either script connects a second analog DualShock. Use the same button and stick formats as port 1. The second pad starts released and centered. Use `OBELISK_PS2_PAD2=0:0` for an idle controller. Leave both unset to disconnect port 2. |
| `OBELISK_PS2_STICKS=FIELD:RXRYLXLY,...` | Sets four hexadecimal DualShock bytes in wire order (right X, right Y, left X, left Y). Axes start centered and hold until changed. For example, `1200:80808000,1240:80808080` holds the left stick up for 40 fields. Button masks are independent. Start the script at the first replay field when resuming with a held stick. |
| `OBELISK_PS2_DUMP=DIR` | After the run, writes EE RAM, IOP RAM, scratchpad, GS memory, both vector units’ code and data, and a register report to the directory. The printed report includes VU, VIF, GS and SPU2 registers, active voices and the pending XGKICK address. |
| `OBELISK_PS2_GPU_CASE` | Enable deferred draws for the headless probe. With `OBELISK_PS2_DUMP`, write the full GPU input to `gs_buffer.bin` and report its tile grid. The first 4 MiB after running the bin and draw kernels should match the CPU replay in `gs_vram.bin`. A zero grid means no draws remained at the dump. Omit the benchmark option for this test because software scanout drains pending draws. |

`OBELISK_PS2_OLDIPU` and `OBELISK_PS2_NOWAIT` convert snapshots written before the hardware IPU state or the EE interrupt latency field. Set them while loading such a snapshot. `OBELISK_PS2_OLDGIF` adds an empty path 3 FIFO to snapshots that predate the queue. The two earlier conversion options already include this step. Current snapshots also store the flag pipeline and M bit for each running VU. For older snapshots, resume at a field where both VUs were idle. Older SPU2 snapshots load with a fresh volume sweep clock.

### PS2 replay benchmarks

Use the debug build above. Set `OBELISK_PS2_BENCH=1` to time each field through disc reads, stereo mixing and software scanout. For a repeatable comparison, run the same snapshot and button script twice, adding `OBELISK_PS2_SERIAL=1` to disable the graphics worker on the second run.

```sh
export OBELISK_PS2_LOAD=1200:/path/to/f1200.state
OBELISK_PS2_BENCH=1 target/release/examples/ps2_bringup /path/to/ROM0 /path/to/disc.iso 1240 -
OBELISK_PS2_BENCH=1 OBELISK_PS2_SERIAL=1 target/release/examples/ps2_bringup /path/to/ROM0 /path/to/disc.iso 1240 -
unset OBELISK_PS2_LOAD
```

The example measures 40 fields starting at field 1,200. It reports fields per second, speed relative to the active video mode, median and 95th percentile times, missed field deadlines, stereo frame counts, nonzero frames and peak magnitude. Compare the video and audio fingerprints to check for changes in output. Fingerprinting and snapshot I/O are outside the timed interval. Leave tracing off during performance runs.

The `scanout` line compares adjacent field images using their pixel counts and fingerprints. For 40 fields there are 39 transitions. A still image produces zero changes and a longest repeat of 39. A change can come from interlacing, a menu animation or a moving camera. Verify control by replaying the same interval with and without input and checking the resulting scene.

Set `OBELISK_PS2_FIELD_HASHES=1` alongside `OBELISK_PS2_BENCH=1` to print a line to stderr for each field. The field number matches the input script. Each line gives the guest field rate, pixel and stereo frame counts, and independent fingerprints of that field's picture and audio. Compare two runs from the same checkpoint to locate the first field affected by a button or stick change. The offset measures guest response through software scanout. Physical controller, display and speaker latency require separate measurements. Leave field logging off when timing runs.

A field can repeat the previous picture. The native budgets are about 16.68 ms at 59.94 Hz and 20 ms at 50 Hz. Check visual progress and audio as well as timing. A fast idle loop may indicate a stalled guest. The headless timings exclude frontend presentation, GPU execution and the audio device.

## Platform packages

Package builds validate the 25 exported entry points, library naming and applicable platform constraints. Files go under `target/dist/<platform>/`. The optional `SHA256SUMS` file is generated when a supported checksum tool is available.

```sh
rustup target add aarch64-apple-darwin x86_64-apple-darwin aarch64-apple-ios aarch64-apple-ios-sim
./scripts/build.sh package macos ios ios-simulator
```

Apple packaging requires Xcode on macOS. The macOS library includes Intel and Apple Silicon slices. The iOS device and simulator packages are separate arm64 builds. Use `package tvos` with the `aarch64-apple-tvos` target for tvOS.

```sh
rustup target add aarch64-linux-android armv7-linux-androideabi x86_64-linux-android i686-linux-android
./scripts/build.sh package android
```

Set `ANDROID_NDK_HOME` to the NDK directory or `ANDROID_HOME` to the SDK root. The Android build checks load-segment alignment for 16 KiB pages. Set `OBELISK_ANDROID_API` to override the default minimum API level of 21.

For Linux and Windows, use a matching native toolchain or configure a target linker. For cross-builds the script can also use `zig` and `cargo-zigbuild` on `PATH`. For example, `./scripts/build.sh package linux-x86_64` builds the x86-64 Linux library. Packaging also needs the LLVM binary inspection tools for the selected format.

## Cleanup

```sh
./scripts/clean.sh --dry-run
./scripts/clean.sh
```

Cleanup removes this checkout's `target/`, local lockfile and Python bytecode caches. It leaves the source, guides, toolchains and Cargo's global cache in place. A custom external `CARGO_TARGET_DIR` remains under its owner's control.
