# Architecture

## One library, two machine boundaries

The [core crate](../crates/obelisk-core-psx/src/lib.rs) owns every exported Libretro entry point. It translates C callbacks into internal session operations. The frontend owns the graphics device, presentation clock, input mapping, host audio queue and file grants. No Rust allocation crosses the C interface with ownership attached.

On load, [the media layer](../crates/obelisk-media/src/lib.rs) reads through a seekable frontend VFS handle. It normalizes sector layout and resolves the boot executable from the disc. A recognized PS-X EXE selects the PS1 machine. A verified PS2 boot record and ELF select the identification path. Ambiguous, unsupported and inaccessible content is rejected before publishing a session.

The PS1 board owns boot, address translation and event scheduling. The [shared devices](../crates/obelisk-core-psx/src/devices) model the compatible serial, CD, timer and DMA registers. The [PS2 module](../crates/obelisk-core-psx/src/ps2) exposes that bank for the I/O processor. Future Emotion Engine, vector unit and Graphics Synthesizer work belongs to the PS2 machine.

## What happens during a field

1. The session samples frontend input and latches the current video mode. The raster clock determines the field budget. Interlaced modes alternate field lengths.
2. The portable [R3000A interpreter](../crates/cpu-r3000a/src/lib.rs) runs up to the next observable device event. The board coordinates CPU memory accesses, DMA, timers, interrupts and the GPU command FIFO.
3. The GPU decodes drawing commands in guest order. [The graphics backend](../crates/gpu-hal/src/lib.rs) can queue independent host work. When the guest observes VRAM, the renderer must make the relevant writes visible. The portable rasterizer provides a reference for tests.
4. At scanout, the core reads the display window. For interlaced field drawing it reconstructs missing lines from the protected field. Optional filters run after guest drawing. The frontend receives geometry changes before the picture that uses them.
5. The [sound processor](../crates/audio-spu/src/lib.rs) produces 44.1 kHz stereo PCM. A carried remainder converts guest time into whole sample frames. The frontend controls buffering and playback.

A game can redraw less often than the display scans. Evaluate guest fields, distinct pictures, delivered frames and audio continuity separately.

## Ownership and state

The [ABI crate](../crates/obelisk-abi/src/lib.rs) describes the public C layouts. Vulkan uses the frontend's device and synchronization slots. On iOS the frontend supplies a Metal texture and command buffer through the versioned RetroPal handoff. Vulkan and Metal programs are compiled from the same [shader sources](../crates/gpu-hal/shaders).

The frontend can inspect the PS1's 2 MiB system RAM and persist its 128 KiB memory card. [State serialization](../crates/obelisk-core-psx/src/playstation/state.rs) checks identity and integrity before restoring guest state. Host graphics objects stay outside the state. The core currently reports achievement support as disabled.

## Extending compatibility

Fix shared hardware, media or firmware behavior. Pair each change with a small redistributable regression. A useful test describes what the guest wrote, when another device could observe it and which bytes or interrupt flags must result. Use the [C probes](../tests/bench-suite/probe.c) when the result depends on the public API or the actual shared library.

Keep the portable CPU and scalar graphics paths available for comparison. Optimize only after matching video, audio and state under the same guest clock and inputs. Mobile performance claims require physical device tests with the frontend, workload and duration recorded.
