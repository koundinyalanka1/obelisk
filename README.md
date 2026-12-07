# Obelisk

Obelisk is a JIT-less Libretro core written in Rust. One library, `obelisk_psx_libretro`, will emulate both the PlayStation and PlayStation 2. It is loaded by existing Libretro frontends such as RetroArch; it is not a frontend.

## Status

Early development. The core runs BIOS-independent PS1 homebrew executables (`PS-X EXE`). That includes the R3000A CPU, interrupts, timers, DMA, a software GPU with textured and blended polygons, and the GTE for guest-projected, lit 3D geometry. It identifies PS1 and PS2 discs (ISO, BIN/CUE, CHD) but does not boot them yet. BIOS boot, controllers, memory cards, CD-ROM, sound, video decoding, save states and all PS2 emulation are still to come. See the [roadmap](AGENTS.md#roadmap-and-exit-gates).

## Platforms

| Platform | Core file |
|---|---|
| macOS (universal) | `obelisk_psx_libretro.dylib` |
| iOS, tvOS | `obelisk_psx_libretro_ios.dylib`, `obelisk_psx_libretro_tvos.dylib` |
| Android (arm64-v8a, armeabi-v7a, x86_64, x86) | `obelisk_psx_libretro_android.so` |
| Linux (x86_64, aarch64, armv7) | `obelisk_psx_libretro.so` |
| Windows (x86_64, i686) | `obelisk_psx_libretro.dll` |

The test suite and conformance probes run on macOS, Linux, the iOS Simulator and Android. Mobile performance has not yet been measured on physical devices.

## Building

You need stable Rust (1.88 or newer). All dependencies are vendored, so builds work offline.

```sh
cargo build --release -p obelisk-core-psx     # this host's core, under target/release/
scripts/package.sh                            # this host, Libretro-named, under target/dist/
scripts/package.sh apple android              # macOS, iOS, tvOS and all Android ABIs
scripts/build.sh check                        # formatting, lints, tests and C ABI probes
```

Android packages need the Android NDK, and Apple packages need Xcode. [docs/building.md](docs/building.md) covers every platform, the verification stages, and on-device testing.

No BIOS, games or other copyrighted media are included or needed for the tests. Supply your own legally obtained content.

## License

Apache License 2.0; see [LICENSE](LICENSE). Vendored dependencies in `vendor/`, the pinned Libretro headers and the GTE test vectors keep their own licenses.
