# PS1 texture timing at guest observation boundaries

RetroPal remains on its qualified renderer. A larger native work queue and deferred timing receipts improved the exact experimental build. The 25-game Mac Metal run still exceeded the proposed gate of roughly one to three submissions per field and near-zero mid-field timing waits.

| Per field on Mac Metal | Shipped | Eager GPU timing | Deferred GPU timing |
|---|---:|---:|---:|
| Native draw submissions | 2.82 | 32.97 | 22.39 |
| All native draw, fill and copy submissions | 3.32 | 33.47 | 22.89 |
| Mean field time | 5.92 ms | 11.60 ms | 10.04 ms |
| Host time inside native fence waits | 0.70 ms | 6.44 ms | 4.91 ms |
| Field time outside those waits | 5.22 ms | 5.17 ms | 5.12 ms |

Each build replayed the same 180-field scene twice for each game. One process ran at a time, with build order rotated across games. The table uses the two completed 120-field trace windows per game, or 6,000 fields per build. The measured call includes the test frontend's frame capture. The shipped core is RetroPal's pinned Obelisk revision `d4197c9`. The eager control uses the earlier opt-in GPU timing implementation. These are unpaced measurements on an M4 Pro. The Vulkan correctness run used desktop SwiftShader. Physical phone latency and tile-memory behavior remain unmeasured. [Earlier measurements and corpus](ps1-25-game-replays.md#why-field-time-increased)

## What caused the remaining waits

The deferred build made 21.69 mid-field timing collection calls per field. In 21.43 of them, the native command buffer was still unfinished when sampled immediately before the wait. The mid-field waits consumed 4.55 ms per field. The median scene averaged 6.50 unfinished fences per field. Three scenes averaged fewer than one. Excluding Doom, the remaining 24 games still averaged 6.28 unfinished mid-field fences per field.

- **Need for Speed: Porsche Unleashed** fell from 59.97 to 10.60 draw submissions per field. A single list carried as many as 1,250 entries. The game averaged 6.04 timing collections when draining its GP0 FIFO, zero from a GPUSTAT read, and 8.17 unfinished mid-field timing fences in total. Its mean field time went from 21.15 ms with eager timing to 14.68 ms with deferred timing. The shipped build measured 11.52 ms.
- **Doom** averaged 360.61 timing collections per field from GPUSTAT reads inside a draw's uncertainty interval. Across all mid-field reasons, 384.98 collections per field found unfinished work, accounting for 52.47 ms per field. Expanding the DMA lookahead leaves direct CPU writes and subsequent status reads in their original guest order.

A FIFO collection counts the scheduler's conservative decision to retire queued work at the first possible completion time. DMA direction 2 can sample the next ordering-table node when the FIFO empties. Changing that tick can change which RAM words the DMA engine reads, the bus arbitration order and the DMA completion interrupt. GPUSTAT bit 26 reports command readiness, bit 27 reports readback readiness, and bit 28 reflects FIFO emptiness. DMA2 completion and draw completion are separate events. The counters distinguish FIFO service from a guest read of GPUSTAT.

In the core trace, `timing_fifo`, `timing_gp0` and `timing_status` count receipts required during FIFO retirement, a new GP0 word and a GPUSTAT read. `timing_hazard`, `timing_standalone` and `timing_replay` include rendering dependencies, multi-chunk cache handoffs and reconstruction of an interrupted prediction. `timing_field` counts field-end collections. `mid_pending` and `field_pending` count unfinished native command buffers at those points. `mid_wait_ns` and `field_wait_ns` measure time inside the native wait. The native status query succeeded for every tagged collection. SwiftShader saw the same 21.69 mid-field timing calls per field and reported every tagged fence complete when polled. That result describes the desktop software Vulkan driver.

## Implementation and parity

The opt-in `gpu-timing` build holds up to 2,048 command and cache-clear entries, 4,096 spans and 32,767 covered pixels in one native ordered dispatch. It stops a list at a resource limit or a conflicting VRAM access. DMA lookahead follows a bounded iterator over RAM and stops reading as soon as decoding stops. The largest measured Metal list carried 1,566 entries.

The CPU bounds each draw using clipped row widths, setup costs, the palette capacity, and the minimum and maximum row, shading and cache-refill charges. Both ends use the same per-command rounding as the exact shader result. With an empty FIFO, the GPU is busy before the lower bound and idle at or after the upper bound. Both answers are available without collecting the clock. Within that interval a guest status read or new GP0 work can require the exact receipt. Queued commands that could change FIFO readiness or issue IRQ1 retain their event deadline. Rendering dependencies, field publication and save states can still require a fence after the guest clock no longer needs it. The core counts collection calls and samples native fence status separately.

Both native backends cold-booted all 25 discs, matching all archived boot states and each other's complete boot video and audio signatures. Both replayed every scene twice with the archived rolling video checksum, RGB image, stereo PCM and final state. That covers 249,680 emulated fields across the two backends. Both backends also matched the shipped control’s retired-instruction totals, DMA service counts, exception counts, GTE wait ticks and final PC in both trace windows for every scene. The synthetic probes each checked 302 native frames. Separate regressions cover the full 2,048-entry layout, completion before and after polling, queued IRQ1, command reset, transparency bounds and clipped palette charges. The known Bust-A-Groove geometry issue remains in the reference corpus. [Per-game field times and fence counters](ps1-deferred-timing.csv)

The portable check, Rust 1.88, cross-target checks and release benchmarks passed. The experimental ARM64 Android and iOS release libraries linked, and the checked-in SPIR-V modules passed validation.

## Address-only timing and command order

The alternative computes source cache-line misses from affine UV addresses, the texture window and 256 address tags. Two palette selectors track CLUT reloads. A unit-stride horizontal run can advance to the next cache-line boundary in one step. The clock charges each covered pixel as a write. This deliberately changes the cost of some transparent spans. The timing calculation neither reads nor copies guest VRAM and needs no GPU result. The native renderer still samples the actual colors, preserves guest texture-cache data, shades the pixels and publishes VRAM. This trial retains the earlier native rendering kernels, including their unused timing arithmetic. Rendering dependencies and field publication still issue GPU fences. [Reproducible timing-only and command-batching patches](ps1-address-timing-trial.zip)

A timing-only control used the previous rendering order. Its 180 FIFA 98 menu fields matched the exact reference. An early version that queued already-issued GP0 draws produced black background patches on both APIs. In 169 of the 180 Metal fields, over 100 reference-colored pixels turned black. The final image lost 12,312 colored pixels. Rendering each native list one command at a time reproduced its pixels. The ordering error was between lists. A large untextured background exceeded the texture-sample limit and entered the older untextured queue, where it could overwrite newer draws. Counting only textured pixels against texture scratch keeps the background and later sprites in issue order. All 180 FIFA fields then matched the reference. A synthetic regression covers a 102,400-pixel background followed by a textured sprite. The fix is shared by every title in the trial.

At the same estimated clock, all 25 restored scenes produced identical video sequences, final images, PCM and save states under the old and corrected rendering order on Metal. The corrected Vulkan build reproduced the same outputs. Against the shipped clock, 20 of 25 rolling video checksums, 23 final images and 18 PCM recordings matched. Changed audio samples establish a different waveform. The probes do not establish how audible that difference is on a phone. Both corrected native builds passed the 302-frame C conformance probe.

### Cold boots and gameplay

Running from firmware exposed differences that restoring a checkpoint can hide. Each build booted each disc with the archived input timeline, ran through the end of its 180-field scene and recorded those final 180 fields. The shipped control also saved its state at scene entry. All 25 entry states and all four shipped scene outputs matched the archive. Metal and desktop Vulkan agreed on all four outputs for every cold boot with the address-only clock. [Address-only comparisons, hashes and PCM differences by game](ps1-address-timing.csv)

| Address-only versus shipped, exact matches | Rolling video | Final image | Stereo PCM | Final state |
|---|---:|---:|---:|---:|
| Restored from the same archived state | 20/25 | 23/25 | 18/25 | 7/25 |
| Played from firmware with the same input | 18/25 | 20/25 | 14/25 | 5/25 |

Five cold-boot final images differed. Gran Turismo 2 showed the same Corvette in third at 60 mph. Need for Speed showed the red Porsche in fourth at 53 mph. Nightmare Creatures II showed the character in the same lamplit interior. Spider-Man appeared in red and blue on the same rooftop. **Tekken 3 reached a different match.** At the same field, the shipped clock showed Xiaoyu fighting Yoshimitsu in the forest. The address-only clock showed Xiaoyu fighting Law in the courtyard. Both showed stage 1 with 34 seconds left. Both native backends reproduced the alternate match. This identifies a guest-visible divergence under identical input. Its effect on unscripted play remains unmeasured.

All recordings retained their expected stereo frame count. Every previously audible scene still produced nonzero samples, and the four silent checkpoints stayed silent. The CSV counts stereo frames with either sample changed and reports RMS error in signed 16-bit sample units. These offline captures measure core output. They do not measure phone speaker output or frontend underruns.

### Field times and release decision

The paired Metal run restored each archived state and replayed its 180 fields twice per build, with tracing enabled. One process ran at a time and build order alternated by game. Mean and nearest-rank P95 use all 360 calls per scene, including test frontend readback. GPU counters use the two complete 120-field windows. Each table entry is the mean of the 25 scene results. This pass has its own shipped control.

| Per field on Mac Metal | Shipped control | Address-only clock |
|---|---:|---:|
| Mean field time | 5.96 ms | 7.43 ms |
| Mean of scene P95 field times | 7.38 ms | 10.43 ms |
| Draw, fill and copy submissions | 3.32 | 5.75 |
| Host time in native fence waits | 0.68 ms | 2.35 ms |

The address-only clock recorded zero timing collections for FIFO retirement, GP0 writes and GPUSTAT reads in every measured scene. Rendering and VRAM publication still needed fences. Both mean and P95 field time increased in all 25 scenes. Doom averaged 6.41 ms against its 4.75 ms shipped control. Need for Speed averaged 12.92 ms against 11.07 ms. Across the corpus, mean field time increased 24.6%.

Keep RetroPal on its shipped core. The deferred GPU clock preserves the archived results but misses the mid-field wait target. The address-only clock removes those timing queries, changes a verified gameplay outcome and still costs more than the shipped core. The next generic experiment is to keep texture-cache state and dirty VRAM on the GPU across consecutive draw submissions. Measure which operations still require a CPU-visible copy, using the same exact guest clock and the same cold-boot and replay checks before changing guest timing again.
