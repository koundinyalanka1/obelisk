# From a guest draw to a displayed PS1 field

The guest chooses which geometry to project, cull and submit. Obelisk preserves two kinds of order on its behalf. CPU and device events retire on the guest clock. GPU drawing must also observe earlier writes to VRAM and to the guest texture cache. The host can have multiple batches in flight where those dependencies permit it.

| Step | What changes | Where to inspect it |
|---|---|---|
| 1. Project vertices | R3000A COP2 instructions operate on GTE data/control registers. Transform, perspective, clipping, lighting, saturation and flags determine the values guest code can read. | [COP2 dispatch](../crates/cpu-r3000a/src/cop2.rs) · [GTE implementation](../crates/obelisk-core-psx/src/devices/gte) |
| 2. Deliver the command | Guest stores and DMA2 ordering tables feed GP0. FIFO capacity, DMA request state, IRQs and command completion affect when the CPU can progress. | [DMA](../crates/obelisk-core-psx/src/devices/dma.rs) · [GPU FIFO](../crates/obelisk-core-psx/src/devices/gpu/fifo.rs) |
| 3. Decode and cost it | The board decodes drawing area, offsets, texture page and palette, masks, blend mode, colors and coordinates. It clips primitives and prepares spans. With the mobile feature the guest duration is derived from geometry, texture depth and primitive type. | [GPU commands](../crates/obelisk-core-psx/src/devices/gpu.rs) · [Geometry](../crates/obelisk-core-psx/src/devices/gpu/geometry.rs) · [Guest costs](../crates/obelisk-core-psx/src/devices/gpu/cost.rs) |
| 4. Draw into VRAM | Draw, fill and copy work uses a ring of eight native draw buffers. VRAM, texels and palette data persist between draws. Ordered shading handles cache changes, masks, transparency, dithering and blending. Overlapping accesses can require serial work. | [Raster work and shaders](../crates/gpu-hal/src/raster) · [Shader sources](../crates/gpu-hal/shaders) |
| 5. Observe memory | Reusing a slot requires its work to finish. A CPU-visible read or snapshot can require completion and transfer of pending writes. Vulkan groups the pending draw fences for shared observation. Guest cache clears, VRAM writes and context transitions must preserve the data a later command sees. | [Vulkan renderer](../crates/gpu-hal/src/vulkan) · [Metal renderer](../crates/gpu-hal/src/metal) · [Fence comparison](measurements/ps1-geometry-queue.md#vulkan-fence-waits-after-draw-batching) |
| 6. Scan out | GP1 mode, range, origin, 15/24-bit display and interlace select the field to publish. The frontend receives the image and any changed AV parameters. It controls the eventual screen presentation. | [Raster clock](../crates/obelisk-core-psx/src/devices/raster.rs) · [Video delivery](../crates/obelisk-core-psx/src/playstation_video.rs) |

## Ordered texture reads and packed pixel writes

The texture lookup pass records the first cache miss and last sample of each cache line. At `e2dd4e3`, adjacent samples in a 32-invocation workgroup started sharing these updates. Across four paired Linux Vulkan traces, Spider-Man showed the largest decrease in lookup time, from 7.83 to 7.22 ms per field. On RetroPal’s two software Android AVDs the median publication rate across 25 scenes fell from 1.90 to 1.79 FPS. Nine scenes improved and sixteen slowed. Linux and Android each matched 9,000 fields of reference video, audio and ending state. Each Android publication measurement covered 48 fields after eight warm-up fields. [Per-title results](https://github.com/koundinyalanka1/yage/blob/e52e495/docs/measurements/ps1-android-vulkan-current.csv) · [Raw field and shader timings](https://github.com/koundinyalanka1/yage/blob/e52e495/docs/measurements/ps1-android-vulkan-current.zip)

The ordered shade pass assigns both 16-bit halves of each destination word to one invocation. When both pixels survive coverage and texture transparency, neither needs blending, and the destination mask check is disabled, the invocation writes the packed word directly. The forced mask bit applies to each half. Clipped edges, zero source texels, blending and destination mask checks keep their per-pixel behavior. Texture sampling, dithering and guest GPU timing follow the existing paths. [Shade pass](../crates/gpu-hal/shaders/ps1_geometry.glsl)

The geometry variant uses a 16-bit sample index. The largest list holds 65,535 sampled texels. For each group of 32 samples the CPU supplies the first textured row and a 32-bit mask. Bits 1 through 31 mark the lane where each new consecutive row starts. Counting the set bits through the current lane gives its row offset. Bit 0 signals a gap in the row sequence, such as an untextured span. In that case the [lookup shader](../crates/gpu-hal/shaders/ps1_geometry.glsl) searches between row anchors. The extra mask costs four bytes per active group, at most 8 KiB per list. Only the final sample of an adjacent run on the same cache line stores its two source words. All lanes participate in the neighbor exchange, including unused lanes in the partial final group. The last ordinal across groups selects the outgoing line. The separate cache-timing variant retains 15-bit indices and its timing masks.

A pair with zero source coverage skips the store. For a partial, blended or mask-tested pair, the owner loads the destination word and removes any protected halves from the coverage bits. It blends only writable halves, preserving the original destination elsewhere. If both halves are protected, the result equals the original word. All covered pairs converge on [one store](measurements/ps1-geometry-queue.md#one-store-for-covered-pairs-on-16-december-2026).

### Testing the texture tiles a draw samples

The [list builder](../crates/gpu-hal/src/raster/ordered.rs) first tests the incoming texture page and palette against earlier destinations and the draw’s own spans. A page covers 256 rows. A small sprite can share a page with its destination without reading a single pixel from that destination.

When this broad check finds a possible dependency, the geometry path [checks the actual addresses](../crates/gpu-hal/src/raster/draw_list.rs). A temporary copy of the 16 × 16 destination map includes the incoming draw. Any intersection with the full palette still splits the list, including a wrapped 256-entry palette. For texels, the core walks each covered span with wrapping fixed-point addition. The [guest sampler](../crates/gpu-hal/src/raster/texture.rs) applies the odd sprite correction, texture window, depth packing and page wrap. The address check reads no pixel data. It stops at the first tile intersection. An aligned four-halfword refill never crosses a tile boundary.

For example, a direct-color page beginning at x = 960 maps U = 0 to x = 960 and U = 64 to x = 0 with the window disabled. A write at x = 0 on the same row only conflicts with the second sample. A true self-read still takes the serial path. A draw depending on an earlier command can start another list. Cache-tag conflicts and list capacity are independent constraints.

The final cache snapshot still checks **all** destination tiles against the whole page. This covers later writers that have not been seen when a draw is appended. A cache clear does not discard destination history. The check is shared by the Vulkan and Metal geometry paths and leaves guest cycle accounting alone.

### Shade flags in the row index

In a geometry list, [the CPU](../crates/gpu-hal/src/raster/ordered.rs) supplies a 32-bit index per span. Bits 0–15 hold the starting sample ordinal. Bits 16–26 select one of 2,048 command headers. Bits 27 through 31 respectively enable force mask, check mask, semi-transparency, dithering and texture sampling. The CPU packs the flags once per command. The [prefix and shade shaders](../crates/gpu-hal/shaders/ps1_geometry.glsl) mask the command number to eleven bits before indexing a header.

The prefix still resolves texture format, palette, modulation and cache hazards from the command. The ordered pass can test coverage and destination protection using the flags in the index. It looks up the blend mode only for a pair with at least one writable half that requires blending. Several pairs in the same span can therefore request the same mode. The row buffer size, VRAM layout and cache-timing variant stay unchanged.

### Sharing a workgroup across rows

The geometry shader uses eight lanes per active VRAM row, with four row lists in a group of 32 lanes. The same lane owns each packed word for the entire list. This preserves guest order when consecutive spans overlap. A final incomplete group ignores unused rows. The eight groups after the row lists finalize the 256 texture-cache lines. Vulkan and Metal obtain their dispatch counts from the same [batch layout](../crates/gpu-hal/src/raster.rs).

The lookup pass assigns each covered texture sample an ordinal in guest order. The incoming cache stays read-only through lookup. For each cache line it records the first miss before a clear and the last sample in the list. The last sample packs its one-based ordinal in bits 16–31. Bits 0–8 hold its physical tag, bit 9 selects the 4-bit layout, bit 10 selects a saved line, bit 14 invalidates the tag, and bit 15 forces a refill after a clear. A later clear can invalidate the tag while the line contents still matter to save states.

### Exchanging adjacent texture keys

Each lane computes a cache line key and an incoming miss bit for one sample. An out-of-range lane supplies a sentinel distinct from all 256 cache lines. The [prefix shader](../crates/gpu-hal/shaders/ps1_geometry.glsl) needs only the first miss and last sample of each line. It can omit a minimum candidate when the preceding ordinal already missed on the same line. A maximum candidate can be omitted when the following ordinal uses the same line, regardless of its miss bit. If that sample needs a snapshot, the winning candidate saves the original two VRAM words before the shade pass can overwrite them.

The optimized kernel exchanges keys between active lanes within a hardware subgroup. The ballot identifies participating lanes. Each shuffle carries the key and the logical lane number within the 32-sample workgroup. The shader requires consecutive logical numbers before dropping a redundant update. Missing, inactive or reordered neighbors split a run. A split can add atomic updates and snapshot candidates but preserves the minimum and maximum. The shader never reads across a workgroup boundary.

[Vulkan](../crates/gpu-hal/src/vulkan/ps1.rs) checks compute subgroup support, including ballot and shuffle operations, when a context is created. [Metal](../crates/gpu-hal/src/metal/scanout.m) tries the generated SIMD-group program on Apple GPU family 6 or newer with iOS 13 or later. Both keep the existing workgroup kernel as a fallback. It exchanges keys in shared memory with one workgroup barrier. The optimized kernel removes only this barrier. The dependencies between binning, prefix, ordered shading and scanout stay in place. [Measurements](measurements/ps1-geometry-queue.md#subgroup-texture-lookup-on-16-december-2026)

### Preparing colors and preserving stale cache hits

The [geometry prefix shader](../crates/gpu-hal/shaders/ps1_geometry.glsl) prepares the VRAM color, including any palette lookup, modulation and dithering. After a cache clear it uses VRAM directly. Before a clear there are three cases.

- A tag mismatch records a miss. The sample itself must use VRAM.
- If the tag matches and the cached and current colors agree after palette lookup, either choice gives the same output.
- If the tag matches but the colors differ, the shader prepares the cached alternative as well. The ordered pass selects it only when the sample precedes the first miss on its line. A later return to the original tag cannot resurrect an evicted color.

The `COLORS` word contains the 16-bit source, a coverage bit at bit 16 and a one-based cache line in bits 17–25 when an alternative exists. A zero selector skips both the first-miss lookup and the alternate entry in `INPUTS`. A transparent texel leaves the destination intact. A visible texel can modulate to zero and still overwrite it. The final pass owns destination mask tests, blending and packed writes, including odd endpoints. An untextured pair uses one interpolation and adds the gradient to obtain the upper half.

[Command preparation](../crates/gpu-hal/src/raster/ordered.rs) reuses word 10 of each geometry header for lookup flags and optional constant RGB. All rows must have zero horizontal RGB increments and the same in-range base values. With no dithering, a multiplier of 128 in all channels preserves the texel exactly. The optimization leaves the original draw flags and guest timing intact. For modulated textures, the shader adds 16 times the signed dither bias before shifting the product right by seven. This preserves the original rounding order. The 4 × 4 bias pattern is computed from the low bits of the destination coordinates.

### Preparing texture window addresses

The PS1 texture window replaces selected bits of the eight-bit U and V coordinates. A fixed texture page, window and color depth apply across a draw. The [geometry list builder](../crates/gpu-hal/src/raster/ordered.rs) asks [TexturePage](../crates/gpu-hal/src/raster/texture.rs) for two words that describe those constants. They occupy existing header space and require no new buffer or dispatch.

| Word | Bits | Meaning |
|---|---|---|
| 11 | 0–9 | Physical X in VRAM at U = 0, including fixed window bits |
| 11 | 10–11 | Shift from texel to 16-bit VRAM word, 2 for 4-bit, 1 for 8-bit, 0 for direct color |
| 11 | 12–15 | Low U bits tested for sprite correction |
| 11 | 16–23 | U bits retained by the window, shifted to word coordinates |
| 12 | 0–8 | Physical Y at V = 0 |
| 12 | 9 | Use 4-bit cache line addressing |
| 12 | 10 | Snapshot the source before an overlapping write |
| 12 | 11 | Invalidate the outgoing tag because a later command clears the cache |
| 12 | 12 | Refill from VRAM because an earlier command cleared the cache |
| 12 | 13–23 | Index of the command that selected the current palette |
| 12 | 24–31 | V bits retained by the window |

The [lookup kernel](../crates/gpu-hal/shaders/ps1_geometry.glsl) applies the odd-lane sprite correction to U first. A flipped sprite skips the correction. The kernel shifts U to word coordinates, keeps only the selected bits, adds the prepared X origin and wraps at 1,024 words. It combines the retained V bits with the Y origin. The replaced bits and retained bits never overlap, so adding the X terms preserves the original page wrap. The window leaves the bottom three U bits untouched. Corrected U therefore still selects the original nibble or byte for an indexed texture.

The original mode, mask, window and flags stay available for other passes. The guest clock, palette transitions, texture-cache ordering and the decision to split a batch are unchanged. The grouped and fallback kernels share this calculation on Vulkan and Metal.

### Packing the texture cache state

The list builder records the position just after the last texel clear. During preparation it also counts the clears already encountered. A textured command before the last clear sets the invalidation flag. A command after a clear sets the refill flag. Between two clears both apply. Even a line whose final tag is invalid needs the correct contents when the core serializes it. If the core keeps only a consumed prefix of a list, the builder checks whether the last clear was removed and finds the last retained one when needed.

The four flags in word 12 match the transient tag in the shader scratch buffer. A sample contributes the low nine physical tag bits. The shader takes the next four bits from the command and stores the one-based sample ordinal in the upper half. This keeps the last-sample comparison ordered. These flags never enter a guest tag or a save state. The ordered pass acts on them before storing the physical tag or the invalid sentinel.

The prefix shader uses header words 10–12 for both indexed and direct textures. Previously it also fetched a clear counter from word 2 and, for indexed samples, the palette command from word 8. The actual palette offset still comes from the bin pass, which follows selector transitions in guest order. The separate timing kernel retains its own counter and rate layout.

### Deferring a texture cache refill

A four-pixel line occupies two adjacent 32-bit words. The [lookup shader](../crates/gpu-hal/shaders/ps1_geometry.glsl) reads the word containing each sample. Within a group of 32 samples, only the last lane of a consecutive run on a cache line can win its last-sample update.

Before dispatch, [the list builder](../crates/gpu-hal/src/raster/ordered.rs) combines the destination tiles for each 256-row half of VRAM. This includes later draws and writes after a cache clear. The texture page covers 64, 128 or 256 pixels horizontally and can wrap at 1024. The page and the four-pixel lines are aligned, so a line cannot straddle the page boundary. The same test applies to standalone chunks and to a shortened list after rebuilding the destination map.

- If a page intersects any destination tile, word 12 bit 10 requests a snapshot. Each run ending reads the sibling word and saves the original pair at its own ordinal before shading. The winning ordinal selects the right pair even across a later write.
- If the page is untouched, the winning lane in the final cache pass reconstructs the address from the physical tag, line index and texture layout. It reads the pair from GPU VRAM only when a refill is due. These reads can run alongside ordered writes because the pages are disjoint. Invalidated tags still retain the correct pre-clear pixel data for serialization.

For N samples, H run endings on potentially overwritten pages and D deferred refills, the two passes read N + H + 2D packed VRAM words for texture lines and write 2H snapshot words. A sparse list can read more VRAM words than the prior algorithm. Shader access counts do not predict physical bandwidth. Palette loads are separate. No CPU readback or extra dispatch is needed.

### Blending packed pairs

The ordered pass uses bits 0 and 16 to select covered pixels. It tests the source semi-transparency bit before forcing any mask bits. Opaque pairs can skip the destination read when mask checking is disabled. Other pairs read the destination once. The shader averages, saturating-adds, saturating-subtracts or adds one quarter of the foreground to the background in six independent five-bit channels. Holding each high bit out of the initial sum prevents carries into adjacent channels. A 15-bit selection per pixel applies blending without changing mask bits. A 16-bit selection applies coverage and destination protection, preserving the other half of a partially covered word.

## CPU uploads

Each physical row has a 64-bit map of 16-pixel runs to stage. A wrapped upload can touch the last and first runs without copying the intervening pixels. Contiguous complete rows still use one transfer. Before a partial CPU edit, the resident geometry path seals earlier draws and reads back intersecting dirty 16×16 tiles to preserve neighbors and destination masks. Other tiles remain GPU-owned. Writing mapped VRAM still waits for outstanding draw writers and conflicting scanout readers. A host write always requires synchronization with other users of the mapping.

The native geometry path can [order a GP0(A0h) upload with draws](../crates/obelisk-core-psx/src/devices/gpu/geometry.rs) when an earlier writer covers a destination tile. This requires a complete buffered row (at most 16 pixels) and at most 512 pixels remaining in the transfer. The check uses the current draw list and dirty 16 × 16 tiles from work in flight. The GPU processes one or two pixels per opaque span, splitting at a horizontal wrap or change in output mask. It applies the guest mask checks, leaves neighboring pixels intact and bypasses primitive clipping, dithering and blending. This encodes an upload the guest has already paid for. It adds no primitive time to the guest clock.

Partial rows, wider edits, transfers above the remaining-pixel limit and edits without a pending overlap keep the staging path. It reads back dirty tiles needed to preserve pixels before CPU edits. The narrow path applies to both native backends.

### Queuing a fragmented edit

With geometry timing and an earlier draw in flight, both native backends can order an edit on the draw queue. The [batch](../crates/gpu-hal/src/raster.rs) counts at most 256 contiguous runs across the affected rows and at most 64 KiB of data. Each 16-pixel block is 32 bytes. Consecutive complete rows count separately for eligibility and can merge during copying. The populated spans, materials and anchors must leave the last 64 KiB of a native slot free.

The renderer waits for the selected slot to retire before writing it. It can attach the edit to a draw or use a separate slot before scanout. The source data in the slot are packed together, while each destination range retains its original VRAM offset. Copying a single bounding rectangle would overwrite GPU-owned gaps with stale CPU pixels.

- [Vulkan](../crates/gpu-hal/src/vulkan/ps1.rs) records up to 64 runs inline with `vkCmdUpdateBuffer`. For 65–256 runs it issues one `vkCmdCopyBuffer` with disjoint destinations. Barriers order prior shader and transfer writes before the edit and make the result visible to later shaders and host reads.
- [Metal V2](../crates/gpu-hal/src/metal.rs) uses the same packing for all eligible sizes. The [encoder](../crates/gpu-hal/src/metal/scanout.m) copies the source data before returning and schedules the buffer blits on the shared queue before compute. The synchronous presenter keeps its original path.

Initial VRAM loads, draws that seed the cache and edits outside the limits use synchronized mapping. This changes how CPU edits reach GPU VRAM. It does not remove the readback needed to preserve neighboring pixels, change mask tests or add per-draw writeback. Count slot waits as well as full drains when evaluating this path.

Use `queued_uploads` and `queued_upload_bytes` to count recorded transfers. `shade_only_lists` counts lists with rows but no texture or palette work and no cache invalidations. These lists still execute ordered shading, including mask tests and blending. Trace counters describe the work selected. Measure host waits separately from the GPU timestamps.

## Android Vulkan scanout and context lifetime

The geometry build draws into a persistent packed VRAM buffer. It prefers a coherent, host-visible, device-local memory type when one is compatible. Two independent scanout command buffers read that VRAM and write frontend-indexed output images. A GPU barrier orders scanout before later draws on the same queue. A mapped CPU upload waits for outstanding scanouts that read the affected rows, including a display that wraps from row 511 to row 0. Reusing a scanout command or output image also requires its previous users to finish. The trace separates scanout GPU duration (`scanout_gpu_ns`) from the host wait for scanout commands (`scanout_wait_host_ns`). [Vulkan implementation](../crates/gpu-hal/src/vulkan/ps1.rs) · [Calibrated completion and wait measurements](measurements/ps1-geometry-queue.md#calibrated-scanout-and-fence-observation-on-16-december-2026)

RetroPal on Android answers the optional `GET_CONTROLLED_DESTROY` query with version 1. A continuing session gets a destroy callback while the old device is readable. On this path Obelisk can submit outstanding geometry and scan out without draining the draw ring at each field. Guest reads, uploads that need previous pixels, state operations and controlled context teardown still synchronize. Teardown checkpoints dirty VRAM and the guest texture cache before releasing the device. Actual device loss stops the RetroPal frame loop. Other Vulkan frontends retain the pre-callback checkpoint for unannounced context replacement. This contract leaves the guest GPU clock and GPUSTAT calculation intact. [Lifecycle negotiation](../crates/obelisk-core-psx/src/playstation_vulkan.rs) · [Guest memory checkpoints](../crates/obelisk-core-psx/src/devices/gpu.rs)

## Paired Vulkan scanout

The [Vulkan compute shader](../crates/gpu-hal/shaders/ps1_scanout.comp) converts two neighboring output pixels per invocation. Each 8 × 8 workgroup covers up to 16 × 8 pixels. The image size and the four display constants (X, Y, depth and visibility) still describe the visible pixels. Each invocation owns its output pixels exclusively. A disabled display writes opaque black.

* **RGB555.** One aligned 32-bit read provides two colors. Expand both five-bit channel values in parallel, ignoring both mask bits. When X is odd, the first low halfword is offscreen. Shift the output pair left by one pixel and clip both edges. The [host dispatch](../crates/gpu-hal/src/vulkan/ps1.rs) rounds up `(width + (X & 1)) / 16` so the last visible pixel is still written.
* **RGB24.** Two pixels occupy three halfwords. Start at halfword `X + 3 × lane` and read two aligned words. Extract the six color bytes according to the starting halfword's parity. Clip an unused last pixel for odd widths. The host rounds up `width / 16` regardless of X.
* **Wrap.** Wrap each 32-bit word column modulo 512 within the same row. Wrap the source row separately modulo 512. Advancing to the next row on a horizontal wrap would read the wrong color.

This change affects only conversion from persistent packed VRAM to the Vulkan output image. The draw queue, image ownership, CPU synchronization and guest clock stay the same. Metal uses the original single-pixel fragment program. The [measurement notes](measurements/ps1-geometry-queue.md#paired-vulkan-scanout-on-17-december-2026) separate scanout duration, complete fields and scheduling delays.

## Metal scanout lifetime

[Metal V1](../crates/obelisk-abi/src/retropal_metal.rs) completes synchronously. A frontend advertising V2 can borrow the draw queue and commit the scanout before returning. The encoder context expires on return. The frontend retains the output surface until completion, and [the core](../crates/gpu-hal/src/metal.rs) retains at most two submitted commands. It retires each command before slot reuse and drains both before a mapped upload or teardown. Later compute work uses the same queue. With geometry timing and V2, a normal field boundary submits work without waiting for all the draws to finish. A CPU edit drains pending draws and scans before writing through the mapping. If staging fails the core skips that presentation. Guest reads, state operations and teardown still require synchronization. V1 finishes draws at the field boundary. RetroPal keeps V2 opt-in pending device validation.

## Testing a rendering change

Start with a generated scene that isolates the primitive, cache behavior or ordering dependency. Compare the scalar reference at the **same guest clock** with Vulkan and Metal. Test transfers, masked writes, interlace and restore where relevant. A change to the guest clock can alter the number of instructions before a field boundary and the input or audio a game sees. An identical final image alone can hide that difference. [Portable probes](../tests/bench-suite) · [Hardware GTE vectors](../tests/bench-suite/fixtures/gte/README.md)

For a retail comparison, reproduce the archived cold boot or restore the exact checkpoint and timeline. Verify rolling video, final image, full stereo PCM and final state. Then alternate build order, with tracing off for field times and separate trace runs for attribution. The 25 scenes exercise different mixes of CPU, texture, fill and copy work. The Nothing Phone (2) also exposed a shader indexing defect that both simulators missed. [Scene protocol and handset results](measurements/ps1-25-game-replays.md) · [Guest-clock comparisons](measurements/ps1-resident-vram.md)

## Reading the budget

At 60 Hz a field interval is 16.67 ms. A strict 16.00 ms target leaves approximately 0.67 ms of margin. PAL content has its own field cadence, and a game may update animation every second or third field. Record guest field progress, wall time, successful publications, audio underruns and device temperature over sustained gameplay. A GPU timestamp measures execution, and a host fence timer measures blocking. These intervals can overlap. [Current qualification](session-handoff.md)
