# VRAM residency and the cost of one work buffer

The first residency trial separated two questions. Could the renderer keep VRAM on the GPU between commands while preserving the existing guest clock? Could geometry alone supply a usable guest duration when the CPU no longer sampled textures? The test used the same discs, firmware, checkpoints and scripted input across the arm64 Android emulator with Vulkan and the iOS Simulator with Metal.

## Fixed clock and geometry clock

The fixed-clock resident path preserved the historical control's guest schedule. It matched rolling video, final image, full PCM and ending state in all 25 cold and restored scenes on both APIs. The geometry-clock variant based draw duration on primitive work. Nine cold boots ended on a different final RGB image from the prior clock. The recorded captures included small differences in car speed or position at the same field. A separate scalar geometry-clock implementation supplied the parity reference. [Reference and feature patches](ps1-resident-geometry-trial.zip) · [Output comparisons](ps1-geometry-replays.csv)

A GPU copy can stay resident until the guest or frontend needs the affected data. Upload and download savings alone say little about latency when a single work buffer must be reused before the next draw. The timing study below used that early design. It precedes the eight-buffer queue in the mobile build.

| Host and build in the residency trial | Mean field (ms) | Mean scene P95 (ms) | Download bytes/field |
|---|---:|---:|---:|
| iOS Simulator, control | 6.74 | 8.39 | 1,243,721 |
| iOS Simulator, fixed-clock resident | 6.71 | 8.44 | 25,290 |
| iOS Simulator, geometry clock | 10.45 | 13.71 | 23,969 |
| Android emulator, control | 6.87 | 8.48 | 279,602 |
| Android emulator, fixed-clock resident | 6.98 | 8.62 | 216,188 |
| Android emulator, geometry clock | 9.60 | 12.83 | 216,609 |

These are unpaced core calls with probe readback. The trial's extra submissions and wait time offset its transfer savings. The next integrated design retained VRAM and the texture cache, rotated native draw buffers, and profiled the shared CPU and renderer separately. [Raw residency counters](ps1-resident-mobile.csv) · [Integrated queue results](ps1-geometry-queue.md)

## How to compare a successor

Check the CPU-visible VRAM after a draw, a dependent texture read, a CPU transfer and a state round trip. Use both graphics backends and compare against the scalar renderer with the same clock. For timing attribution, report guest instruction/DMA counts as well as submissions, host waits, bytes copied and wall time. A change to guest scheduling can alter the workload submitted to the renderer. [Geometry checkpoint](../ps1-geometry-checkpoint.md)
