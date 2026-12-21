# Obelisk

Obelisk runs PlayStation and PlayStation 2 software in a single Rust
[Libretro core](crates/obelisk-core-psx/src/lib.rs). A frontend supplies the
display, audio queue, controllers and storage. Both CPU interpreters run
without a JIT.

| | PlayStation | PlayStation 2 |
|---|---|---|
| Start without firmware | Standalone PS-X EXE | Standalone EE ELF, including [Afterglow](examples/ps2/afterglow.c) |
| Start from disc | Recognized 512 KiB BIOS | Compatible 4 MiB ROM0, optional 1 KiB settings file |
| Graphics | Vulkan or the RetroPal Metal interface on iOS | Same interfaces, plus XRGB8888 software output |
| Audio and saves | 44.1 kHz stereo, 128 KiB card | 48 kHz stereo, 8 MiB card |
| Status | Primary platform. Compatibility varies by title. | Experimental. All eight test discs reached interactive scenes. None sustained real time across the measured gameplay runs. |

## Get started

1. [Install the build tools](docs/README.md#build-the-core) and run
   `./scripts/build.sh` from the checkout.
2. Load `obelisk_psx_libretro` from `target/release/` in a compatible frontend.
3. Open an executable, or [configure firmware](docs/README.md#firmware-and-settings)
   and select a disc. Choose the CUE for a multi-track rip.
4. For analog input, select **DualShock** on the port and **analog** for
   its power-on mode. Reload the content after changing core options.

For a playable example without a console dump, use Zig 0.14.1 to run
`./examples/ps2/build.sh` and open `target/ps2-examples/afterglow.elf`.
Press Start, change lanes with the D-pad and boost with Cross.

## Handbook

The [combined PS1 and PS2 handbook](docs/README.md) covers
[media and controls](docs/README.md#choose-what-to-open),
[saves](docs/README.md#save-progress-and-restore-states),
[the two machines](docs/README.md#one-field-through-the-core),
[building and testing](docs/README.md#build-the-core),
[replay measurements](docs/README.md#measure-a-gameplay-replay),
[compatibility](docs/README.md#compatibility-and-measurements)
and [PS2 optimization results](docs/results.md).

Run `./scripts/build.sh check` for the host verification suite. It uses
generated programs, synthetic media and public test vectors. Keep private
discs, firmware, cards and memory captures outside the checkout.

Licensed under [Apache 2.0](LICENSE).
