# Obelisk technical reference for PS1 and PS2

Start at [one field through the core](#one-field-through-the-core) to trace a
frontend call. For a hardware problem, follow the corresponding row down
to the state that changes and the event that makes it observable.

| Fault | PS1 starting point | PS2 starting point |
|---|---|---|
| Instruction runs too early | [R3000A and GTE](#ps1-execution-and-geometry) | [EE, IOP and vector units](#ee-iop-and-vector-execution) |
| Drive spins while the game waits | [Drive and DMA](#ps1-drive-and-dma) | [CDVD, SIF and IPU](#ps2-drive-sif-and-ipu) |
| Wrong texture or stale framebuffer | [GPU order and feedback](#ps1-command-order-and-feedback) | [GIF paths and GS memory](#ps2-packets-worker-and-gpu-work) |
| Missing or discontinuous samples | [SPU](#ps1-spu) | [SPU2](#ps2-spu2) |
| Pad initialization or card writes | [Serial transfers](#controllers-and-memory-card-transfers) | [SIO2 and card DMA](#controllers-and-memory-card-transfers) |

For reproduction, see [builds](#build-the-core), [media](#choose-what-to-open),
[firmware](#firmware-and-settings), [save formats](#save-progress-and-restore-states)
and [replay measurement](#measure-a-gameplay-replay). The
[optimization plan](plan.md) records proposals and targets. The
[implementation and measurements](results.md) identify tested paths and
the limits of the evidence.

## One field through the core

A **field** is one interval of the guest's video clock. A **scanout** is
the picture read from video memory for that interval. A game can hold a
picture for several fields, change only one set of interlaced lines, or
update its simulation independently of either. A **stereo frame** is one
left and right sample pair. Keeping these units separate is essential to
diagnosing slow play and choppy sound.

### Workspace map

| Component | Responsibility in the two machines |
|---|---|
| [obelisk-abi](../crates/obelisk-abi/src/lib.rs) | C layouts, callback types and frontend graphics interfaces |
| [obelisk-core-psx](../crates/obelisk-core-psx/src/lib.rs) | Libretro exports, content negotiation, shared session, console boards and devices |
| [obelisk-media](../crates/obelisk-media/src/lib.rs) | Path resolution, sector formats, tracks, optical containers, boot records and ELF validation |
| [cpu-r3000a](../crates/cpu-r3000a/src/lib.rs) | PS1 processor and the compatible processor inside the PS2 I/O Processor (IOP) |
| [cpu-r5900](../crates/cpu-r5900/src/lib.rs) | PS2 EE, system control, packed arithmetic, floating point and vector units |
| [gpu-hal](../crates/gpu-hal/src/lib.rs) | PS1 raster operations, PS2 Graphics Synthesizer (GS), Vulkan and Metal |
| [audio-spu](../crates/audio-spu/src/lib.rs) | PS1 SPU, PS2 SPU2, ADPCM decoding, interpolation, gain envelopes and delay effects |
| [emu-common](../crates/emu-common/src/lib.rs) | Page-backed memory, state streams and identity helpers |

### Loading, running and unloading

1. The frontend registers environment, input, video and audio callbacks.
   The core requests full paths and negotiates the VFS. A guest owns
   emulated addresses. The frontend retains ownership of its resources.
2. [Media identification](../crates/obelisk-media/src/iso.rs) examines the
   executable or disc boot record. The [session loader](../crates/obelisk-core-psx/src/playstation.rs)
   selects a board, firmware, disc policy and graphics output before
   publishing a live session.
3. On `retro_run` the core polls input, samples both ports and begins
   one guest field. [GuestMachine](../crates/obelisk-core-psx/src/playstation/machine.rs)
   dispatches to the selected board. The board advances to device events
   or yields a sector request with part of its field budget still available.
4. A cached raw sector can satisfy a request immediately. On a host read
   the session releases the guest lock before entering the VFS. If the
   frontend resets or unloads during the callback, a generation check
   discards the obsolete result. Otherwise the drive receives the data
   and the same field resumes.
5. The session stages the picture, drains PCM and collects rumble changes.
   It announces a changed video rate through system AV information or a
   size-only change through geometry before presenting that picture.
   It then delivers interleaved audio through the batch callback, falling
   back to individual left and right samples when necessary.
6. Reset, load-state and unload invalidate work for the previous generation.
   A running-frame guard protects staged memory across callbacks. Frontends
   should copy anything they need after a callback returns and release any
   cached core memory pointers when the session ends.

The ABI exposes system RAM and save RAM through the Libretro memory calls.
The scratchpad is a separate memory mapping. The core does not advertise
achievement support. For frontend integration, exercise callback reentry
and context loss as well as uninterrupted play.

## Clocks and processors

Both boards run interpreters. Each can group instructions when the result
at the next observable event is the same as stepping the guest. A device
register with read side effects, a possible exception or a transfer that
can change a later operand can end such a group. Timers, pending loads,
interrupts and branch delay slots must still agree at the boundary.

| Property | PlayStation | PlayStation 2 |
|---|---|---|
| Main processor | R3000A, 33,868,800 system ticks/s | R5900 EE, 294,912,000 ticks/s |
| Additional execution | COP2 geometry engine (GTE) | VU0, VU1 and an R3000A-compatible IOP at one tick per eight EE ticks |
| Video budget | Derived from line length, number of lines and interlace mode | 60,000/1,001 fields/s for NTSC, 50 for PAL |
| Sound clock | One stereo frame per 768 PS1 ticks | One stereo frame per 768 IOP ticks |
| Video and sound memory | 1 MiB GPU VRAM, 512 KiB SPU RAM | 4 MiB GS VRAM, 2 MiB SPU2 RAM |
| Other working memory | 2 MiB main RAM and 1 KiB scratchpad | 32 MiB EE RAM, 16 KiB scratchpad, 2 MiB IOP RAM, separate VU code and data |

### Read a bus trace

Identify the processor before interpreting an address. PS1 and IOP traces
can show the same register address with different interrupt widths and
device behavior. The following are selected physical register locations
in the [PS1 bus](../crates/obelisk-core-psx/src/ps1/bus.rs), [EE bus](../crates/obelisk-core-psx/src/ps2/ee_bus.rs)
and [IOP bus](../crates/obelisk-core-psx/src/ps2/iop_bus.rs).

| Subsystem | PS1 | PS2 |
|---|---|---|
| Interrupts | I_STAT and I_MASK at `0x1f801070` and `0x1f801074` | IOP also has control at `0x1f801078`. EE INTC status and mask are `0x1000f000` and `0x1000f010`. |
| DMA | Channel registers start at `0x1f801080` | IOP banks start at `0x1f801080` and `0x1f801500`. EE channels start at `0x10008000`. |
| Graphics | GP0 at `0x1f801810`, GP1 at `0x1f801814` | EE GIF status at `0x10003020`. VIF0 and VIF1 status at `0x10003800` and `0x10003c00`. |
| Optical drive | CD registers at `0x1f801800` | CDVD register window at `0x1f402000` |
| Pad and card | SIO0 at `0x1f801040` | IOP SIO2 at `0x1f808200` |
| Sound | SPU at `0x1f801c00` | SPU2 at `0x1f900000` |

Check access width and direction as well as the address. Reading a status
register can acknowledge an event, and a DMA transfer can change a word
without any CPU store at the PC reported by a watch.

### PS1 execution and geometry

The [EXE loader](../crates/obelisk-core-psx/src/ps1/exe.rs) checks a
2,048-byte header, maps the payload into RAM, checks the entry and stack,
and initializes the zero-filled section. Firmware startup instead begins
at reset. With firmware present the guest kernel handles exceptions.
During direct boot a synchronous exception can halt execution. A refused
bus access is reported with the PC and access details when available.

The [PS1 board](../crates/obelisk-core-psx/src/ps1/mod.rs) latches the
display mode at field start. The [raster clock](../crates/obelisk-core-psx/src/devices/raster.rs)
uses integer sub-ticks. The model uses 263 NTSC or 314 PAL lines for
non-interlaced modes. Interlaced modes alternate 262/263 or 312/313 lines.
The reported field rate averages the pair. Video geometry and the audio
remainder advance from this same clock. A CPU operation that crosses a
field boundary carries its excess cost into the next budget.

The [system bus](../crates/obelisk-core-psx/src/ps1/bus.rs) routes RAM
mirrors, scratchpad, firmware, cache control and device registers.
The interpreter accounts for load delay, branch delay, access faults and
COP0 interrupt state. It can run plain RAM instructions through a bounded
interval. The [counted-loop detector](../crates/cpu-r3000a/src/counted_loop.rs)
tracks a changing counter and requires fixed addresses. If a side effect
can become visible, the board returns to ordinary execution.

A projection command on the [GTE](../crates/obelisk-core-psx/src/devices/gte.rs)
updates its register FIFOs, arithmetic results, saturation flags and
derived registers. The [COP2 port](../crates/obelisk-core-psx/src/devices/gte/port.rs)
tracks transfer latency separately from command completion. CPU writes
arrive three ticks after the transferred data becomes available. Other
CPU work and DMA can cover part of a wait. If a GTE access is still
blocked, the scheduler retries it before issuing a fresh CPU turn.
This ordering matters when the game immediately reads projected vertices
and sends a DMA list to the GPU.

### EE, IOP and vector execution

[Direct ELF boot](../crates/obelisk-core-psx/src/ps2/hle_elf.rs) initializes
the entry, stack and global pointer, copies loadable segments and clears
their remaining memory. The single-thread handler covers selected display,
heap and interrupt operations. A firmware session starts both processors
at ROM0 reset. The guest firmware and its IOP modules perform disc startup.

The [EE interpreter](../crates/cpu-r5900/src/lib.rs) keeps 128-bit general
registers, COP0 control and translation state, floating-point registers and
branch state. Common packed integer instructions have host vector paths.
A small translation cache keys successful 4 KiB translations by virtual
page, address space and access kind. TLB writes and state loads invalidate
it. Consecutive register transfers can reuse address translation within a
page. Fetching each subsequent instruction after a store preserves writes
to code.

The [burst decoder](../crates/cpu-r5900/src/decode.rs) stores 8,192
eight-byte entries, the equivalent of eight pages of EE instructions.
A physical address selects a slot. The slot holds the full instruction,
the operation number and its register indices. A hit requires a match
with the live word. Identical instructions can share an entry because
branch destinations are computed from the current PC. The cache belongs
to the board and has no serialized state.

Within a burst the current PC, next PC and delay flag stay local through
common arithmetic, branches and transfers. The interpreter commits them
before an operation that inspects the pipeline and at every exit.
The cache flattens integer and SPECIAL operations. COP1 arithmetic
decodes directly from its floating-point fields. Memory transfers
extract their register indices from the current instruction word.

For aligned integer transfers up to 64 bits and LWC1 or SWC1 the
[EE bus](../crates/obelisk-core-psx/src/ps2/ee_bus.rs) checks the translated
address against the current DMA source, then lends the interpreter
a 4 KiB RAM or scratchpad slice for one instruction. The low twelve
address bits locate the data. Floating-point transfers preserve every
bit, including payloads that arithmetic would flush. A misaligned
access, a TLB permission failure or a device access requiring scalar
execution leaves the instruction at its original PC.

The [scheduler](../crates/obelisk-core-psx/src/ps2/scheduler.rs) carries
fractional field and IOP time across calls. A grant ends at the earliest
relevant timer, blanking edge, transfer, vector event, disc deadline or
interrupt. A newly raised INTC or DMAC request takes eight EE ticks to
reach the modeled CPU. Acknowledging it before that point can prevent a
handler from running. This matters when a game polls vertical blanking
with the same interrupt enabled. The two performance counters can count
processor cycles under their privilege masks. Other events and counter
overflow exceptions remain incomplete.

The [read-only loop detector](../crates/cpu-r5900/src/wait.rs) can replay
a short integer loop while the sampled words and register evolution stay
predictable. It keeps the intermediate PC and delay-slot state for a grant
that ends partway through the loop. A compact undo log
restores PC, branch state and up to four GPR low halves after detection.
A 16-entry table remembers promising PCs. A hit triggers a fresh proof
against live code. The active proof watches physical pages containing
instructions and loads. DMA writes to those pages invalidate it. Hash
collisions cause conservative rechecking. During a proven wait the CPU
updates COP0 clocks on each grant and records the number of pending loop
ticks. The scheduler reconstructs the exact PC, branch slot and GPR
values before invalidation, scalar execution, a trace observation,
a disc yield or a field boundary. A pending interrupt stops skipping.
A counted loop cannot advance through its final comparison.

The [IOP](../crates/cpu-r3000a/src/lib.rs) can separately prove a
read-only period from a taken back edge. It follows up to 32 operations
on a private copy of the integer registers and pipeline. Immediate
operations, branches, NOPs and aligned, zero-wait RAM word loads are
eligible. PC, next PC, delayed load, branch slot and all registers must
repeat. A store, MMIO read or pending interrupt prevents the skip.
The scheduler checks the IOP clock, DMA and interrupt state before
extending a grant. The IOP retires the remainder of a partial period
normally. Its shorter jump-to-self loop retains a dedicated path.

The beam keeps its fractional position across disc yields. The scheduler
counts down the EE ticks left in the current line and recomputes the
deadline on a horizontal blank or a change of display mode. The grant
that writes the mode finishes at the previous beam rate.

The [vector engine](../crates/cpu-r5900/src/vu.rs) implements VU0 and VU1
with separate microprogram and data memories. VU0 has 4 KiB of each, VU1
has 16 KiB of each. COP2 on the EE can issue VU0 macro operations. VU1
normally runs microcode loaded through VIF1.

* An upper and lower instruction issue together. A pending vector write
  blocks dependent components for three cycles. A simultaneous upper write
  wins across the destination register. Lower flag tests see delayed results.
* VU0 has 512 cached dependency entries and VU1 has 2,048, one per pair
  of instruction words. A hit requires both words to match live code.
  Live operands, flags, branch targets and division state still belong to
  the processor. A code upload can change the next instruction at the same PC.
  The accelerated path rotates a cursor through three pending masks and
  three flag snapshots, including stalls. A save orders those entries
  oldest first. A paired lower VF result stays temporary until the upper
  instruction has consumed its inputs. The upper write wins a collision.
* With VIF1 blocked on VU1, ordinary EE code uses bounded lookahead.
  In a verified EE wait, the scheduler checks all sampled words, the
  timeout and COP0 before issuing VU1 pairs. It can then follow live
  branches and count stalls up to the IOP or device deadline, with
  an outer limit of 1,024 EE ticks. It stops before XGKICK, E or an
  unrecognized pair. Only the cycles actually issued advance the EE.
  The later device update skips those pairs to avoid running them twice.
* The arithmetic path covers partial masks, OPMULA, OPMSUB and eligible
  EE macro operations. Each MAC nibble uses the destination lane mask.
  Disabled lanes preserve their register values. The sticky STATUS bits
  and delayed flag history remain visible to later instructions.
* [Floating-point conversion](../crates/cpu-r5900/src/float.rs) widens the
  significand, handles exponent 255 and truncates when packing. MAX and
  MINI select the operand bits, taking the right operand on a tie. Packing
  the numeric result instead could erase a GIF descriptor carried in an
  exponent-zero lane. AArch64 widens four inputs in pairs and computes
  in double precision. The output kernel packs sign, magnitude and MAC
  flags together. No change to the caller's floating-point mode is needed.

## Disc I/O, DMA and movies

The two boards share sector readers and portions of the processor and
peripheral models. Their transfer protocols and interrupt timing differ.

### PS1 drive and DMA

The [CD controller](../crates/obelisk-core-psx/src/devices/cdrom.rs) has
parameter, response and data queues. Command processing schedules the
first response, and a later response can wait for an interrupt
acknowledgement. A read yields a physical sector request when the drive
is ready. The [track reader](../crates/obelisk-media/src/tracks.rs)
supplies sector layout and track information. Data moves into the
controller FIFO, while CD audio and [XA decoding](../crates/obelisk-core-psx/src/devices/cdrom/xa.rs)
feed the sound path.

The [DMA controller](../crates/obelisk-core-psx/src/devices/dma.rs) handles
GPU lists, optical data, MDEC, SPU transfers and ordering-table clears.
A channel's start bit alone cannot show whether its endpoint is ready.
The board checks requests, transfer counts, device deadlines and the CPU
turn between grants. A full GPU queue or empty decoder FIFO can postpone
the next word. Completion and interrupt acknowledgement are distinct events.

For movie playback the [MDEC](../crates/obelisk-core-psx/src/devices/mdec.rs)
accepts compressed words through the same bounded input FIFO for CPU and
DMA writes. Its transform and output packing feed a second FIFO for
readback. A black movie can arise from a missing sector, a stalled DMA
request, a decoder waiting for input or an incorrect display origin.
Check those boundaries in order.

### PS2 drive, SIF and IPU

The [CDVD controller](../crates/obelisk-core-psx/src/ps2/cdvd.rs) keeps
the normal and system command parameters separate. CD transfers can
request 2,048, 2,328 or 2,340 bytes. A DVD transfer to IOP DMA channel 3
uses a 2,064-byte frame with its 2,048-byte payload starting at byte 12.
The current timing model approximates 24× CD and 4× DVD. It overlaps the
next sector interval with DMA and holds an unread sector until consumed.
Seek distance and spindle position are outside that model.
[Cooked DVD reads](../crates/obelisk-media/src/tracks.rs) reuse the
track's 16-sector buffer. A failing speculative read retries just the
requested sector. Only the requested LBA reaches the guest CDVD controller.

A newly asserted drive interrupt reason latches IOP interrupt 2 once.
Polling a still-asserted reason must not produce a second callback.
The [SIF](../crates/obelisk-core-psx/src/ps2/sif.rs) carries register
signals and FIFO traffic between the processors. Follow the source tag,
payload length, receiving DMA and interrupt on each side before diagnosing
a blocked guest RPC.

The [EE DMAC](../crates/obelisk-core-psx/src/ps2/dmac.rs) tracks channel
control, tag addresses, payload counts and return stacks. The scratchpad
can hold the bus, and a circular transfer can wait for its producer at the
end of a packet. A stopped chain can still own part of a payload. On
restart the controller finishes those words and observes the saved tag's
end or interrupt condition before fetching another tag.

| EE channel | Endpoint | Boundary that matters |
|---|---|---|
| 0, 1 | VIF0, VIF1 | An UNPACK can span tags. Stop before an IRQ, microprogram launch, wait or partial quadword. |
| 2 | GIF PATH3 | Drain the oldest FIFO word before reusing its slot. Packed A+D writes may signal the EE. |
| 3, 4 | IPU output, input | A full input FIFO or empty output FIFO blocks that direction. |
| 5, 6 | SIF0, SIF1 | An armed empty receiver can sleep while another channel moves data. |
| 8, 9 | Scratchpad from, to | A single burst master stalls EE fetches. Interleave skips and ring wrap still apply per word. |

The scheduler caps a grouped DMA payload at 256 quadwords or 512 EE ticks. It checks the
remaining field and beam time, timer deadlines, DMA phase, channel
ownership and IOP activity before grouping words. While VIF1 or GIF
consumes a source range, an overlapping EE access or a read of the
moving DMA pointer ends the plain burst. An EE scalar instruction can
reprogram the transfer. The next grant must derive the limits again.

The [IPU](../crates/obelisk-core-psx/src/ps2/ipu.rs) receives compressed
video on EE DMA channel 4 and emits data on channel 3. Its command state
tracks the input FIFO, bit window, variable-length codes, quantization,
inverse transform and color conversion. An all-DC block still
rounds once per axis. For other blocks the transform shares the even and
odd cosine terms of mirrored outputs. The vertical sum uses 64 bits.
Two adjacent rows reuse the chroma contributions of eight Cb/Cr pairs. A decoder can wait mid-command
for another transfer. A movie player can inspect `IPU_BP` to recover its
position in the compressed stream. An incorrect bit count or premature
chain advance can leave a game reading sectors while the visible movie
stops.

## Rendering and presentation

The frontend and core agree on an output path at load. On non-iOS builds
the hardware path requests [Vulkan](../crates/obelisk-core-psx/src/playstation_vulkan.rs).
On iOS it negotiates the RetroPal Metal interface, trying queued submission
(version 2) before synchronous rendering (version 1). The frontend supplies
the destination and graphics context. PS2 can also negotiate XRGB8888
software frames. A PS1 release session requires its hardware presenter.

The [shader build](../crates/gpu-hal/shaders) uses shared sources for the
two hardware backends. An accelerated presentation path can display a
scene whose primitives were drawn mostly on the CPU. Profile the drawing,
synchronization and presentation costs individually.

### PS1 command order and feedback

[GPU commands](../crates/obelisk-core-psx/src/devices/gpu.rs) arrive from
the CPU or DMA. The command decoder tracks drawing area, offsets, texture
page, palette, mask policy and blend mode. A surface can be used for a
draw, then sampled as a texture and finally read back by DMA. Reordering
any of these operations can change the guest.

The [raster interface](../crates/gpu-hal/src/raster.rs) represents work
as scanline spans with fixed-point color and texture increments. Fills,
copies and draws share a 1,024 × 512 array of 16-bit VRAM words. Texture
reads can use packed indices and a palette or direct color. Transparency,
the source semi-transparency bit, dithering, destination mask checks and
mask writes affect the final word. A transparent texel and a visible black
texel can have different effects on a later draw.

* [Independent draws](../crates/gpu-hal/src/raster/draw_list.rs) use
  a conservative 16 × 16 tile map to exclude conflicting texture reads
  and writes across workgroups.
* [Ordered draws](../crates/gpu-hal/src/raster/ordered.rs) encode per-command
  state, row links and completion data. VRAM, texture cache and palette
  state can advance between primitives within the same dispatch.
* [Readback tracking](../crates/gpu-hal/src/raster/readback.rs) records
  affected ranges so a guest read observes required writes. The
  [reference rasterizer](../crates/gpu-hal/src/raster/reference.rs)
  supplies a comparison for tests.

Display start, active range, depth and field parity determine the output
window. A packed 24-bit display reads the same VRAM through a different
byte layout. When investigating a misplaced or striped picture, first
compare the guest VRAM words, then display origin, depth and field parity,
and finally the filtered image.

### PS2 packets, worker and GPU work

[VIF0 and VIF1](../crates/obelisk-core-psx/src/ps2/vif.rs) unpack data,
upload vector code and launch microprograms. A wait can suspend a transfer
between words. The unmasked packet path expands V4-32, V3-32, V2-32,
V4-16, V2-16, V4-8 and V4-5. It carries partial vectors into the next
quadword and advances the destination across STCYCL gaps. Row updates,
masks, fill and the terminating word use the word decoder. VIF1 can send DIRECT data to the [GIF](../crates/obelisk-core-psx/src/ps2/gif.rs).
The three input paths converge on one GS command stream.

VIF1 can stream a new UNPACK while VU1 works on a different buffer.
The scheduler derives the destination interval from the current packed
bit residue, vector width, remaining payload and STCYCL gaps. Addresses
wrap after 1,024 VU1 quadwords. The dependency check follows the cached
microprogram, including branch slots, and checks loads and stores against
that interval. A changed base register ends the proof. Fill, MPG, a
pending kick or an overlap prevents this grouping. The ordinary bus
path then interleaves transfers with VU1 at the original clock phase.

| GIF path | Producer | Ordering constraint |
|---|---|---|
| PATH1 | VU1 XGKICK | A second kick waits for the outstanding packet. VU1 can execute independent work while the first packet drains. |
| PATH2 | VIF1 DIRECT | A pending transfer must honor packet ownership and VIF waits. |
| PATH3 | GIF DMA | The 16-quadword FIFO can accept data while delivery is masked. Unmasking must preserve packet order. |

The [GS](../crates/gpu-hal/src/gs/mod.rs) maps textures, color, depth,
palettes and transfers into the same 4 MiB of memory. The
[address calculation](../crates/gpu-hal/src/gs/swizzle.rs) returns a
word, shift and mask for each pixel. A partial write must preserve
neighboring bits, including writes that occurred earlier in the same
pixel operation. The [software rasterizer](../crates/gpu-hal/src/gs/draw.rs)
can reject hidden fragments before expensive sampling, reuse palette
addresses and handle independent sprite blocks together. Sampling from
the current destination or modifying the palette can require pixel order.

For disc boot the [graphics worker](../crates/gpu-hal/src/gs/worker.rs)
uses 64 reusable buffers of 2,048 packed commands. The register byte and
64-bit payload occupy 1,152 KiB across those buffers. The producer submits
full buffers while the worker draws. One thread owns the rasterizer at a
time. Before a read, state capture, reset, scanout or GPU submission, the
producer waits for ownership and completes any final partial buffer.
The serial path uses the same register and image operations.

SIGNAL, FINISH and LABEL have EE-visible effects at submission. The
interrupt controller latches an edge on the combined GS interrupt line.
Acknowledging INTC while the GS source remains asserted cannot create a
second edge. Keeping this logic on the emulation thread avoids making
guest interrupt timing depend on host worker scheduling.

The [compute batch](../crates/gpu-hal/src/gs/batch.rs) holds up to
4,096 draws and 32 ordered passes. Each record contains 42 words,
including the vertices, tests, masks, texture state and a page map
pointer. A pass contains the first record index, count, packed tile
origin and packed grid size. A submission after a partially presented
batch rebases these indices to the remaining draws. Rebuilding a lost
context uploads the complete 4 MiB mirror and submits every pending draw.

Each pass follows these steps.

1. The host stages dirty 8 KiB pages. Separate page masks track color,
   depth and sampling dependencies, including palettes. Changing targets,
   reusing a sampled page for output or sampling a previous output starts
   another pass. Vulkan inserts compute barriers. Metal uses serial
   encoders on a shared, hazard-tracked buffer. Color and depth aliasing
   inside a draw still requires the ordered CPU pixel path.
2. The [bin kernel](../crates/gpu-hal/shaders/ps2_gs_bin.comp) records
   one bit per draw per 16 × 16 tile. The
   [draw kernel](../crates/gpu-hal/shaders/ps2_gs_draw.comp) assigns
   four positions to each of 64 lanes. Tile X starts at a multiple of
   16, so one invocation owns both pixels at X and X + 8 that share a
   swizzled PSMCT16, PSMCT16S, PSMZ16 or PSMZ16S word. Masked stores
   preserve the other half. PSMCT32/24 and PSMZ32/24 use one word per
   pixel. Pitch and wrap checks prevent collisions between tiles.
3. Integer edge functions with a top-left rule determine coverage.
   [Interpolation](../crates/gpu-hal/shaders/ps2_gs_interpolate.glsl)
   uses two 32-bit limbs to reproduce the software path's 53-bit
   significand and rounding at each step. The kernel interpolates
   depth, Gouraud channels, fog and UV or STQ. STQ rounds to binary32
   before perspective division. Integer truncation happens after
   interpolation so a boundary value can pass an equality test.
4. [Texture sampling](../crates/gpu-hal/shaders/ps2_gs_texture.glsl)
   resolves CLAMP, the swizzled index and CSM1 or CSM2 palette lookup
   for each contributing tap. PSMT4, PSMT8 and high-byte indices
   expand before filtering. The shader applies the texture function,
   fog, alpha tests, blend, dither and write masks in guest order.
   [Scanout](../crates/gpu-hal/shaders/ps2_gs_scanout.comp) uses the
   final contents of local memory and the display registers.

An IMAGE upload writes the CPU mirror and marks dirty pages. A
local-to-local blit also checks the source. A transfer independent
of pending targets can proceed while draws remain queued. Overwriting
a sampled texture preserves its old pages in a bounded history. Each
draw samples the page versions that existed at issue. During CPU replay
the renderer swaps the old contents back, then restores each replacement
at the corresponding record boundary. Up to 256 pages share this space
with immutable copies of high-byte indices over 24-bit depth. Those
copies avoid a concurrent read and write of the same 32-bit word.

A guest readback, state save, transfer touching a pending target, full
history or unsupported draw can require CPU replay. Lines, STQ sprites,
nonfinite texture inputs, unrepresentable coordinates and unresolved
within-draw feedback remain on the software path. The renderer retains
submitted records for later reconstruction until a checkpoint clears
them. A successful presentation alone does not make CPU VRAM current.

## Audio from guest to frontend

Both systems mix signed 16-bit stereo samples. The [voice engine](../crates/audio-spu/src/voice.rs)
combines block decoding, pitch, interpolation and envelope progression.
Samples have to be generated in guest order even when a voice is muted
or a game holds the same video image. A DMA reader can observe capture
memory independently of what reaches the speakers.

### PS1 SPU

The [SPU](../crates/audio-spu/src/lib.rs) has 24 voices and 512 KiB of
sound RAM. Key-on and key-off alter voice and ADSR state. Voice gains,
noise, pitch modulation and ADPCM block flags affect subsequent samples.
CD audio enters through separate volume and routing controls. An enabled
send contributes to the reverb input. The return is mixed before the
master gains. The capture rings can contain CD and voice samples even
when a final mix sounds quiet.

The [reverb engine](../crates/audio-spu/src/reverb.rs) operates on a
work area in sound RAM. It filters the input, alternates channels,
computes same-side and cross-channel reflections, combines delayed taps
and applies two all-pass stages. It tracks read and write positions,
wraparound and filter history. Those values matter when resuming a state
in the middle of a decaying sound.

### PS2 SPU2

[SPU2](../crates/audio-spu/src/spu2.rs) runs two 24-voice cores sharing
2 MiB of sound RAM. Voice and master sweeps advance at the sample clock.
Each core has 512-sample rings for selected voices and the dry and wet
voice sums. Core 0 also captures its output. AutoDMA feeds streaming
audio through IOP DMA channels 4 and 7. A full buffer can delay the next
write. Disabling the stream discards its queued input for that core.

When both sound DMA channels are inactive and neither IRQ address
is watched, the IOP accumulates sound clocks toward a 32-sample block.
Sound accesses, DMA setup and scheduler exits flush outstanding clocks.
The two cores still mix in sample order. The voice next-address register
is published at the end of the block or when that voice goes inactive.
An enabled IRQ watch or active AutoDMA restores the sample boundary.

The dry path carries the direct sound. The wet path feeds the delay
network. MMIX routes voice sums, AutoDMA and external inputs separately
to each. Core 1 can receive the output of Core 0. Each effect has its
own start and end registers, cursor, filter history and signed return
gains. A delay-memory access can match either core's interrupt address.
The return joins the direct signal before master volume. Old states
without these histories initialize them empty.

The SPU2 implementation shares fixed-point processing with the PS1
effect, using PS2 register offsets, memory bounds and sample clock.
Exact coefficient response, rounding and interrupt timing still need
hardware comparison. For the register layout and routing, see the
[SPU2 Overview, pp. 33–37, 51, 59–60 and 64](https://github.com/ninjadynamics/PS2Docs/blob/main/SPU2_Overview_Manual.pdf#page=33)
and the [PS2SDK register definitions](https://akuhak.github.io/ps2sdk-doxy/iop/spu2regs_8h.html).

### Verify timing and continuity

At 48 kHz a 50 Hz PS2 field delivers 960 stereo frames. NTSC averages
800.8, so 800 and 801 are both normal. Over 600 NTSC fields expect
480,480 frames. At 44.1 kHz PS1 uses the latched field duration and carries
the fraction onward. A frontend that requests exactly the same number of
samples every video callback can accumulate a timing error.

Check the PCM before playback for zero runs, channel differences, clipping,
large steps at field boundaries and changes after a state restore. Then
measure the frontend. The core prefers a batch callback and does not
retry a partially accepted batch. A frontend should queue the complete
batch, resample for its output device if needed and monitor underruns.
Correct sample counts at half speed still supply only half the audio
required per wall-clock second.

## Controllers and memory-card transfers

The [PS1 SIO0 model](../crates/obelisk-core-psx/src/devices/sio.rs)
advances serial shifting, receive bytes, acknowledgement and interrupt
timing. A transaction selects a pad or a card. The card protocol tracks
sector number, payload, checksum and command progress. A readable save
RAM pointer alone cannot confirm that a game completed a card exchange.

The [PS2 SIO2 model](../crates/obelisk-core-psx/src/ps2/sio2.rs) uses
descriptors to delimit exchanges. IOP DMA channel 11 ignores bytes past
the descriptor's transmit length. Channel 12 pads the reply to the
programmed block size. Preserving data already queued at START is essential
for card detection. Polling a missing second pad must leave the first
port usable. The model includes pressure setup and limited card
authentication replies. Full authentication behavior remains incomplete.

## Choose what to open

| File | What the loader expects | What happens next |
|---|---|---|
| `.exe` | PS-X EXE header, addresses and payload in bounds | Starts the PS1 CPU at the declared entry point |
| `.elf` | Little-endian 32-bit MIPS ELF with usable load segments and entry | Starts the PS2 Emotion Engine (EE) with a small set of kernel services |
| `.cue` | Cue sheet with readable track files | Preserves the track layout, including separate audio tracks |
| `.bin` | Complete raw data image with 2,352-byte sectors | Reads the disc boot record |
| `.iso` | Cooked 2,048-byte sectors | Reads the disc boot record |
| `.chd` | Standalone version 5 optical image using a supported codec | Reads sectors through the CHD reader |
| `.m3u` | UTF-8 list of relative disc paths for a single console | Mounts the initial image and registers the others for disc changes |
| No file | Frontend supports launching without content | Starts the selected console firmware with an empty tray in the normal core |

**Standalone programs** can run without a BIOS. A standalone PS1 program
must be able to run without a resident kernel. A PS2 ELF that waits for
IOP modules can hang because direct loading starts only the EE and a
limited syscall handler. Use the disc route for software that needs the
console boot environment. Renaming a file cannot convert its format.

**Disc images** go through the frontend's virtual file system (VFS). Give
the frontend access to the system directory and every file that belongs
to the image. On a mobile frontend a grant for the CUE alone may leave its
BIN files inaccessible. If a mixed-mode disc has a cue sheet, open that
sheet. A permissive completeness check cannot reconstruct a missing track.

**Disc sets** use one path per line, with forward slashes for subfolders.
The [playlist reader](../crates/obelisk-media/src/playlist.rs) accepts
up to 99 entries and 64 KiB. Empty lines and lines starting with `#` are
ignored. Keep the files under the playlist directory. For example, save
this as `Game.m3u` alongside two subdirectories.

```text
Disc 1/Game.cue
Disc 2/Game.cue
```

Open the playlist once. At the game's disc prompt, eject the tray with the
frontend, select the requested image and close the tray. Give the guest
time to detect the new medium. A manual reload starts a new session.

## Firmware and settings

Place the files in the **frontend system directory**. Keep dumps and
settings from different consoles separate. File names are case-sensitive
on some hosts. The diagnostic core uses its no-content entry for graphics
tests, so use a normal build for the console menu.

### PS1 firmware

Each slot takes exactly 524,288 bytes. The [firmware selector](../crates/obelisk-core-psx/src/firmware.rs)
checks the image against the [recognized builds](../crates/obelisk-core-psx/src/ps1/firmware.rs).
The identity comes from the bytes. A filename alone cannot establish the
model or region.

| Slot in automatic search order | Recognized release | Region |
|---|---|---|
| `scph5501.bin` | SCPH-5501 v3.0A or SCPH-1001 v2.2 | North America |
| `scph5500.bin` | SCPH-5500 v3.0J | Japan |
| `scph5502.bin` | SCPH-5502 v3.0E | Europe |
| `openbios.bin` | Recognized RetroPal OpenBIOS build | Fallback |

Use **auto** for a matching Sony image with OpenBIOS as fallback. Select
**sony** or **openbios** to restrict the choice. Explicit OpenBIOS mode
checks its conventional slot first. A loading error may
identify an unreadable slot, wrong size, unknown image or region conflict.
Check that message before replacing any files.

### PS2 firmware

The [ROM0 loader](../crates/obelisk-core-psx/src/ps2/firmware.rs) checks
the 4 MiB image, reset instruction, ROM directory and ROMVER. It accepts
14-byte and padded 16-byte ROMVER entries. The release search runs in the
following order, left to right within each row.

| Group | Recognized filenames |
|---|---|
| Frontend import | `PS2_BIOS.bin` |
| North American conventions | `scph39001.bin`, `scph70012.bin` |
| European conventions | `scph39004.bin`, `scph70004.bin`, `scph30004r.bin`, `SCPH-70004_BIOS_V12_PAL_200.BIN`, `PS2 Bios 30004R V6 Pal.bin` |
| Japanese conventions | `scph39000.bin`, `scph70000.bin`, `scph10000.bin` |
| Generic slot | `ps2-bios.bin` |

With a known disc region, **auto** requires a matching image.
**strict_region** also requires a known product region and checks every
playlist entry and replacement. **any_region** prefers a match and allows
a valid fallback. Empty-drive startup uses the first valid image.

A matching 1,024-byte settings file is optional. Give it the same stem,
for example `scph39001.NVM` next to `scph39001.bin`. Lowercase `.nvm`
also works. RetroPal's import names are `PS2_BIOS.bin` and `PS2_BIOS.NVM`.
Without settings, the firmware may ask for language and time zone. Guest
configuration changes survive reset within a session and are in save
states. The original companion file stays read-only.

For a menu check, set **Console for no-content launch** to **ps2**,
connect an analog DualShock on port 1 and start without content. North
American 1.60 and European 2.00 reached Browser and System Configuration.
On the tested North American image the digital pad failed to move the
selection and opening Browser with Cross led to a black screen.

## Controls and core options

Both machines use the same [RetroPad mapping](../crates/obelisk-core-psx/src/input.rs).
A port starts with a joypad unless the frontend sets its device type.
Choose **DualShock** for a port that needs sticks. Set **DualShock mode
at power-on** to **analog** and reload. Selecting a power-on mode alone
does not connect an analog controller. Disconnect an unused second port
if a game treats it as another player.

| Physical position | RetroPad button | PlayStation switch | Script mask in hex |
|---|---|---|---|
| Bottom, right, top, left | B, A, X, Y | Cross, Circle, Triangle, Square | `4000`, `2000`, `1000`, `8000` |
| Directions | Up, Right, Down, Left | D-pad | `0010`, `0020`, `0040`, `0080` |
| Shoulders | L, R, L2, R2 | L1, R1, L2, R2 | `0400`, `0800`, `0100`, `0200` |
| Stick clicks | L3, R3 | L3, R3 | `0002`, `0004` |
| Center | Select, Start | Select, Start | `0001`, `0008` |

A set bit means pressed in a probe script. Combine switches with bitwise
OR. For example `4010` holds Cross and Up. Send `0000` to release every
button. Stick bytes are independent. The wire order is right X, right Y,
left X, left Y, with `80` at center. Rumble uses the frontend's strong
and weak effects when it exposes them.

The following option keys apply at load. The first value is the default.
Several shared keys keep their original PS1 names for frontend compatibility.

| Option key | Values | Applies to |
|---|---|---|
| `obelisk_no_game` | `ps1`, `ps2` | Console selected when launching without content |
| `obelisk_ps1_bios` | `auto`, `sony`, `openbios` | PS1 firmware choice |
| `obelisk_ps2_bios` | `auto`, `strict_region`, `any_region` | PS2 region policy |
| `obelisk_ps1_incomplete_disc` | `disabled`, `enabled` | Permit certain incomplete PS1 images with a verified boot record |
| `obelisk_ps1_analog` | `digital`, `analog` | Starting mode of DualShock devices on either console |
| `obelisk_ps1_filter` | `native`, `pixel`, `smooth`, `sharp`, `enhanced` | Presentation on both consoles |
| `obelisk_ps2_deinterlace` | `auto`, `weave`, `bob` | PS2 full-height interlaced pictures |
| `obelisk_ps1_trace` | `disabled`, `enabled` | Playtest counters through the frontend log on both consoles |

Start with **native** when checking a rendering issue. **Pixel** doubles
pixels and lines. **Sharp** reconstructs edges, **smooth** reduces small
color steps and **enhanced** combines the latter two. The filters operate
on the displayed image. They leave game coordinates, VRAM and the 4:3
display aspect unchanged.

* PS1 can double 15-bit sources up to 512 × 312. Smoothing can still
  apply to larger 15-bit images. Packed 24-bit movies pass through.
* PS2 hardware output can double progressive images up to 640 × 512.
  Software output uses nearest-neighbor doubling for the doubling modes.
  Auto weaves full-height interlaced pictures. Bob repeats lines from the
  current field, which can reduce combing on motion. Half-height field
  buffers always duplicate their own lines to avoid reading the next buffer.

## Save progress and restore states

Use in-game saves for lasting progress. Back up the frontend's card before
switching builds or testing old states. The two consoles treat card data
differently when rewinding.

| Storage | PS1 | PS2 |
|---|---|---|
| Frontend save RAM, card 1 | 128 KiB | 8 MiB of data, without interleaved spare bytes |
| Frontend system RAM | 2 MiB | 32 MiB of EE memory |
| Scratchpad | 1 KiB at `0x1f800000` | 16 KiB at `0x70000000` |
| Libretro state | 4 MiB, `OBLKPS1` | 48 MiB, `OBLKPS2` |
| Effect of loading a state | Restores the [card image and transaction](../crates/obelisk-core-psx/src/devices/sio/card.rs) | Restores the [SIO2 transaction](../crates/obelisk-core-psx/src/ps2/sio2.rs) and keeps current card bytes |

Use separate save files per console. A PS2 raw dump containing page spare
bytes has a different layout. Obelisk generates the spare error-correction
bytes during reads. Rewinding after a PS2 save can therefore leave an
earlier game in RAM with newer progress on the card.

The [state envelope](../crates/obelisk-core-psx/src/playstation/state.rs)
has a 72-byte header and a fixed capacity per console. Restore checks the
signature, version, length, CRC, machine and disc identities, power-on
mode and port device IDs. Match the content, firmware, disc selection and
controllers before retrying a rejected state. If decoding fails partway,
the core restores the previous machine in place. GPU objects, frontend
audio queues and diagnostic counters stay outside the state.

A raw headless snapshot uses a different container. Keep snapshots, dumps,
card images, firmware and discs outside Git. They can contain private game
and system data.

## Troubleshooting

First reproduce with the native filter, one known controller and an
unchanged save. Change one setting per attempt. A useful report includes
the build revision, frontend, graphics path, console, disc revision,
firmware region, exact input and the last screen that worked.

| Symptom | First checks | Next evidence to collect |
|---|---|---|
| Core will not load | Match the library to the host ABI. Check the frontend's graphics interface. | Frontend log, platform package and exported symbols |
| File opens in a file manager but the core rejects it | Grant VFS access to the parent, tracks and system files. Verify case and image size. | Error from the first inaccessible file, detected boot record and region |
| Menu appears instead of a game | Check the tray, disc product region and firmware choice. An empty-drive launch opens the menu by design. | Guest sector count and the last drive command |
| Picture stays black | Compare several fields around the transition. Check display enable, display origin, drive progress and both PS2 program counters. | First changed field, then first differing VRAM page or GPU command |
| Menu ignores the pad | Confirm device type, analog power-on mode, port and release between presses. | A short input-versus-idle replay and the pad response bytes |
| Audio breaks up | Check emulation speed and sample counts. Inspect the generated signal for silence or clipping. | Guest stereo fingerprints, frontend queue depth and underrun count separately |
| Colors, lines or depth change on one backend | Use native output, then compare equivalent fields and texture formats. | Raw VRAM before scanout, then final pixels and interlace mode |
| Loading an old state fails | Confirm console, build, content, tray, ports and file type. | Try a fresh state from the same build and check card progress independently |

## Build the core

Use a POSIX shell at the repository root. The [workspace](../Cargo.toml)
uses Rust 2024. Install stable Rust through rustup, rustfmt, Clippy,
a host C toolchain and Python 3.9 or later. Shader generation needs
`glslc`, `spirv-val` and `spirv-cross`. Put them on `PATH` or set
`VULKAN_SDK`. The [shader compiler](../crates/gpu-hal/shaders/compile.py)
also searches Android shader tools. Supply SPIRV-Cross separately when
it is missing from that installation.

```sh
./scripts/build.sh --help
./scripts/build.sh
```

The [build driver](../scripts/build.sh) resolves Cargo dependencies,
then builds the release library. It creates a local `Cargo.lock` on a
clean tree. Save that lock with a build whose dependency versions need to
be reproduced. Edit shader sources in [gpu-hal](../crates/gpu-hal/shaders),
then rebuild to regenerate the compiled shaders under Cargo's output tree.

| Host | Default release output |
|---|---|
| Linux | `target/release/libobelisk_psx_libretro.so` |
| macOS | `target/release/libobelisk_psx_libretro.dylib` |
| Windows | `target/release/obelisk_psx_libretro.dll` |

### Prepare for offline work

Install the toolchains and Rust targets needed for the desired platforms.
With network access, run `./scripts/build.sh prepare` once. This populates
the Cargo cache and downloads pinned public test inputs. The [input
helper](../tests/bench-suite/inputs.py) checks their digests and converts
the GTE vectors to `target/test-inputs/test-all.le32`. The 1,150 cases come
from [Jakub Czekański's hardware tests](https://github.com/JaCzekanski/ps1-tests/tree/f727802fead11f1daa7549285548392ef87749cb/gte/test-all)
under the [fixture license](../tests/bench-suite/fixtures/gte/LICENSE).

With the lock, cached crates and test inputs available, run the host
checks without Cargo network access.

```sh
CARGO_NET_OFFLINE=true ./scripts/build.sh check
```

Use `./scripts/clean.sh --dry-run` to preview cleanup. Running
[clean.sh](../scripts/clean.sh) without that option removes the checkout's
`target/`, local lock and Python bytecode under the source and tests.
That includes locally built examples, packages and downloaded test inputs.
It leaves an external `CARGO_TARGET_DIR` and the global Cargo cache alone.

### Platform packages

`./scripts/build.sh package` defaults to the host. A named package goes
under `target/dist/`, or the corresponding directory inside
`CARGO_TARGET_DIR`. Packaging checks the core name, 25 exported Libretro
functions and format-specific properties. A checksum tool, when available,
produces `SHA256SUMS`. Use LLVM's binary inspection utilities for the
chosen format.

| Target names | Requirements and output |
|---|---|
| `macos`, `ios`, `ios-simulator`, `tvos` | macOS and Xcode. macOS combines x86-64 and arm64. iOS device and simulator have separate arm64 outputs. |
| `android` | Android NDK under `ANDROID_NDK_HOME` or an SDK under `ANDROID_HOME`. Builds four ABIs and checks 16 KiB load-segment alignment. `OBELISK_ANDROID_API` defaults to 21. |
| `linux-x86_64`, `linux-aarch64`, `linux-armv7` | Native linker, configured cross-linker or suitable Zig and cargo-zigbuild installation |
| `windows-x86_64`, `windows-i686` | Native or cross-linker for the selected Windows target. Inspect the final DLL export list. |

The group names `apple`, `linux` and `windows` expand to their respective
targets. Two common package builds are shown below. Run only the group
supported by the host setup.

```sh
rustup target add aarch64-apple-darwin x86_64-apple-darwin aarch64-apple-ios aarch64-apple-ios-sim
./scripts/build.sh package macos ios ios-simulator
```

```sh
rustup target add aarch64-linux-android armv7-linux-androideabi x86_64-linux-android i686-linux-android
./scripts/build.sh package android
```

### Verify a build

The normal suite needs no retail disc or console dump. For the C probes,
install `chdman` with CD and DVD support, Vulkan headers, a loader and a
driver. On macOS the test harness can use the Android emulator's SwiftShader
and NDK headers when `VULKAN_SDK` is unset.

| `./scripts/build.sh` argument | Scope and prerequisites |
|---|---|
| `test` | Rust tests with default geometry timing, fixed clock and immediate readback, GPU timing, then all features |
| `check` | Formatting, Clippy, the Rust matrix, C probes against built release libraries and a final host build |
| `diagnostic` | Separate library in `target/diagnostic/release/` for graphics diagnostics |
| `vulkan` | Linux Vulkan validation. Requires the Khronos validation layer and the local-read path. |
| `ios-simulator` | Rust and C tests under an installed iOS simulator runtime with Xcode and the arm64 simulator Rust target |
| `android` | Rust and C tests on the target selected by `ANDROID_SERIAL`. For emulator testing set this explicitly to the local emulator serial and verify its identity first. |
| `cross` | Type-check all listed Rust targets and tests. The driver reports any missing targets. |
| `bench` | Serial release microbenchmarks for CPU instruction pairs, core routines and audio |
| `docs` | Rust API reference under `target/doc/` |

The [host runner](../tests/bench-suite/check_core.py) checks the C and
Rust ABI layouts and builds test media in temporary directories. Its
[Libretro host](../tests/bench-suite/probe.c) exercises the real shared
library, including repeated loads, callbacks, failure paths and reset.

| Area | PS1 coverage | PS2 coverage |
|---|---|---|
| CPU and memory | [EXE headers, faults, interrupts and DMA](../tests/bench-suite/ps1_probe.h) | [EE code, VU microprograms, DMA, ROM and IOP](../tests/bench-suite/ps2_fixtures.py) |
| Graphics | [Guest projection](../tests/bench-suite/ps1_projection_probe.h), [overlap and mask order](../tests/bench-suite/ps1_composition_probe.h), [mode changes](../tests/bench-suite/ps1_display_probe.h) | [Pixel-by-pixel check](../tests/bench-suite/ps2_probe.h) of a 640 × 448 scene with blended geometry, edge points and field doubling |
| Media and sound | [Synthetic firmware](../tests/bench-suite/firmware_probe.h), disc streaming, controller, card and SPU programs | Synthetic drive reads, DVD framing, DMA, stereo, empty drive, ISO and CHD, CD-to-DVD playlist changes |
| Session behavior | Geometry announcements, state replay, controller and memory lifetime | VFS reentry, region rejection, context recreation, state corruption and stable RAM pointers |

A successful program launch says little about a failing transfer halfway
through a game. Use the narrowest relevant fixture first, then a full
host run and a scene that exercises the changed device.

### Try both consoles without firmware

This example creates a fresh directory and emits synthetic test programs
from the repository. It also creates intentionally invalid PS1 fixtures
for rejection tests. Open the named examples first.

```sh
python3 -I -B - <<'PY'
from pathlib import Path
import sys
import tempfile

sys.path.insert(0, str(Path("tests/bench-suite").resolve()))
from ps1_fixtures import make_exes
from ps2_fixtures import elf

Path("target").mkdir(exist_ok=True)
out = Path(tempfile.mkdtemp(prefix="console-examples-", dir="target"))
make_exes(out)
for mode in ("ntsc", "pal"):
    (out / f"{mode}.elf").write_bytes(elf(pal=mode == "pal"))
print(out)
PY
```

* Open `phase1h-projection.exe` for a PS1 geometry exercise. The guest
  projects the mesh through COP2 and builds its draw order. Try
  `phase1i-display.exe` for mode changes or `phase1m-spu.exe` for audio.
* Open `ntsc.elf` and `pal.elf` for PS2. Look for a small orange square,
  an overlapping triangle and green marks near the far edge. A stationary
  image and silence are expected in these two programs. The synthetic
  disc test covers sound separately.

### Playable PS2 example

[Afterglow](../examples/ps2/afterglow.c) is a small original driving game.
Use Zig 0.14.1 on `PATH` or set `ZIG` to the compiler executable.

```sh
./examples/ps2/build.sh
./examples/ps2/build.sh --disc
```

The first command produces `target/ps2-examples/afterglow.elf`. Open it
directly, press Start to begin or pause, move with the D-pad and boost with
Cross. The [guest routines](../examples/ps2/ee.h) read SIO2, send GIF DMA
and play SPU2 voices.

The optional second command builds `afterglow.iso` and
`test-system/ps2-bios.bin` beside the ELF. Use an isolated system directory
for this pair. The [reset code](../examples/ps2/reset.S) splits the EE
and IOP paths by processor ID. The IOP reads sectors 16 through 39 of the
40-sector disc, then SIF0 delivers their user data to the EE. The
[loader](../examples/ps2/loader.c) resolves the root BOOT2 file, loads
its segment and clears BSS. This fixture is specific to that layout.

## Headless firmware tests

Use these commands from the repository root after [preparing dependencies](#prepare-for-offline-work).
Replace the example paths with private local files. The examples run the
boards directly. They do not open a frontend, a display or an audio device.

```sh
cargo build --release --locked --offline -p obelisk-core-psx \
  --features reference --example firmware_bringup --example ps2_bringup
umask 077
work=$(mktemp -d)
ps1_bios=/path/to/scph5501.bin
ps2_rom=/path/to/scph39001.bin
disc=/path/to/game.iso
target/release/examples/firmware_bringup "$ps1_bios" 600 "$work/ps1.png"
target/release/examples/ps2_bringup "$ps2_rom" - 680 "$work/ps2.png" '590:0040,605:0000'
target/release/examples/ps2_bringup "$ps2_rom" "$disc" 420 -
```

The [PS1 example](../crates/obelisk-core-psx/examples/firmware_bringup.rs)
takes a BIOS, optional field count, PNG path and pad script. It reports
identity, PC, elapsed fields, picture size and rate. On a halt, inspect
the refused access and nearby RAM words. This example tests firmware
startup. For a PS1 disc use a frontend with the normal firmware policy.

The [PS2 example](../crates/obelisk-core-psx/examples/ps2_bringup.rs)
takes ROM0, a disc or `-`, field count, PNG path or `-` and optional
pad script. It checks a strict boot record and rejects a known region
mismatch. Its report gives both PCs, guest sector reads, stereo frame
count, picture size and number of nonblack pixels. Guest reads exclude
host-side identification of the image. Look for the first unsupported
CDVD command if startup stops.

Both Rust examples count fields from zero. A script entry
`FIELD:BUTTONS` sets the [PlayStation switch mask](#controls-and-core-options)
from that field until changed. In the empty-drive example Down is held for
15 fields. The corresponding European 2.00 menu check used 615 fields
with `510:0040,520:0000`. Timing depends on firmware, settings and media.

For a PS1 frontend investigation, enable `obelisk_ps1_trace` and supply
the Libretro log callback. The [session trace](../crates/obelisk-core-psx/src/playstation/trace.rs)
reports CPU and device work, transfers, GPU batches and waits. PS2 reports
the EE PC and tick totals, board and presentation times, sector reads and
audio frames every 120 fields. Compare the same interval after a reset.
The optional C operator harness in
[firmware_probe.h](../tests/bench-suite/firmware_probe.h) requires an
operator VFS adapter. Its `OBELISK_OPERATOR_SCRIPT` uses **RetroPad ID
bits**. In that harness Cross is `1`. In the Rust examples it is `4000`.

## Measure a gameplay replay

A good comparison holds the guest clock, content revision, settings,
starting state, card, controller types, input sequence and output path
constant. Record the revision and build features. Run correctness checks
and performance measurements in separate passes. Keep other heavy jobs
off the benchmark host.

### PS1 procedure

1. Establish an input that produces a visible change, such as moving a
   cursor. Repeat with the controller idle. Check the initial picture,
   RAM signature and PCM before timing.
2. In a Libretro test host, capture a state at a field boundary with
   `retro_serialize_size` and `retro_serialize`. Preserve the content and
   controller configuration. Restore with `retro_unserialize` before
   each pass. A PS1 restore includes the card image.
3. Poll once per field, record the input and collect the actual width,
   height, pitch and audio frame count. For hardware presentation use
   a completed image readback in a correctness run. Do not treat an
   opaque framebuffer handle as pixel data.
4. Compare the full image, stereo pairs and final state on a traced run.
   Time a second run without readback overhead. Use the current AV rate
   and track interlace changes. The [PS1 Vulkan probe](../tests/bench-suite/ps1_vulkan_probe.c)
   and [display fixture](../tests/bench-suite/ps1_display_probe.h) show
   how the host validates pictures and timing.

### PS2 procedure

The following commands save the boundary just before field 1,200, then
compare the graphics worker with serial execution. Use the
[debug build](#ps2-debug-build) and the generated
[Afterglow disc](#playable-ps2-example). Run
`./examples/ps2/build.sh --disc` first. For a retail test replace both paths
with a matching ROM0 and disc. Choose an interactive field for the title
and supply the menu input script needed to reach it.

```sh
cargo build --release --locked --offline -p obelisk-core-psx \
  --features reference,ps2-debug --example ps2_bringup
umask 077
work=$(mktemp -d)
probe=target/release/examples/ps2_bringup
ps2_rom=target/ps2-examples/test-system/ps2-bios.bin
disc=target/ps2-examples/afterglow.iso
OBELISK_PS2_SAVE="1200:$work/start.state" \
  "$probe" "$ps2_rom" "$disc" 1201 -
```

The final field argument is an **exclusive end**. Loading field 1,200
and stopping at 1,240 executes 40 fields. The example below holds Cross
for eight of them. Run the same script with the worker enabled and
disabled. The subshell confines the variables to this comparison.

```sh
(
  export OBELISK_PS2_LOAD="1200:$work/start.state"
  export OBELISK_PS2_BENCH=1
  export OBELISK_PS2_FIELD_HASHES=1
  "$probe" "$ps2_rom" "$disc" 1240 - '1202:4000,1210:0000' 2>"$work/worker.log"
  OBELISK_PS2_SERIAL=1 "$probe" "$ps2_rom" "$disc" 1240 - \
    '1202:4000,1210:0000' 2>"$work/serial.log"
  python3 -I tests/bench-suite/compare_ps2.py "$work/worker.log" "$work/serial.log" --fields 40
)
```

The [comparator](../tests/bench-suite/compare_ps2.py) requires 40 consecutive
field records on each side. It checks field index, rate, pixel and sample
counts, both fingerprints and any recorded SIO2 pad polls in order. Zero
recorded polls means there is no pad evidence in the logs. Pass
`--states "$work/a.state" "$work/b.state"` to check two raw saves byte for
byte as well. A divergent register can take many more fields to affect
a picture. A mismatch exits with status 1 and reports the first different
event or state offset.

The tested example produced 39 picture changes and
32,032 stereo frames on each path, including 30,657 nonzero pairs.
For an input check, keep the same renderer and compare the action against
`0:0` with no stick movement. The first different picture is a measure of
**guest response**. Also inspect the actual scene. Field parity and idle
animation can change pixels even when input has no effect.

For timing, omit field logging and other traces. Reverse the order on the
second pass. Extend promising changes through 500 PAL or 600 NTSC fields,
including transitions and sound. Save a second boundary to check machine
state. To save immediately before field 1,240, run through 1,241 and
exclude the extra field from the timing comparison.

### Compare release binaries

After the logs and saves agree, use [bench_ps2.py](../tests/bench-suite/bench_ps2.py)
to run one checkpoint with two builds. Preserve the two
`ps2_bringup` executables under distinct paths. The first pair runs
baseline then candidate and the second reverses the order.

```sh
python3 -I tests/bench-suite/bench_ps2.py "$baseline" "$candidate" \
  "$ps2_rom" "$disc" "$work/start.state" --start 1200 --fields 40 \
  --buttons '1202:4000,1210:0000' --pairs 2 --require-sound
```

The runner clears inherited `OBELISK_PS2_` switches and prints CSV only
after the runs agree on scanout changes, aggregate fingerprints, audio
counts and peak. Omit `--require-sound` for an intentionally silent test.
Use `--sticks`, `--pad2` and `--sticks2` for the other absolute input
events. The measured range excludes the extra field used when saving.
Keep individual passes to detect thermal drift or a slow outlier.

### Read the numbers

| Metric | What it measures |
|---|---|
| `fields/s` | Guest fields divided by measured host time. PS2 headless timing includes board work, reads, mixing and software scanout. |
| `speed` | Guest duration divided by measured host duration, expressed as a percentage |
| `p50_ms`, `p95_ms`, `late` | Median, 95th percentile and count exceeding the active guest field budget |
| `audio_frames`, `nonzero`, `peak` | Stereo pairs produced, pairs with at least one nonzero sample and largest absolute sample |
| `video`, `audio` | Fingerprints over the run. Compare the same field range and inputs. |
| `scanout` | Adjacent changes and repeats. Forty fields have 39 transitions. |
| Distinct scanouts/s | Count distinct pairs of pixel count and per-field video fingerprint, then divide by measured seconds. A return to a previous picture counts once. |

For PS2, 59.94 Hz allows about 16.68 ms per field and 50 Hz allows
20 ms. A game displaying one new picture every two NTSC fields can run
at native speed while producing about 30 distinct pictures per second.
Do not force PAL to 60 Hz, count duplicates as extra gameplay, or infer
a working audio device from a PCM fingerprint. Headless results exclude
frontend presentation and playback. Fingerprinting happens outside the
timed field interval, though extensive logging can still disturb timing.

## PS2 debug build

`ps2-debug` enables opt-in instrumentation. Normal release and package
builds leave it off. Use `reference,ps2-debug` for the example above.
Many switches check whether a variable exists. **Unset** the variable to
disable it. Setting it to `0` can leave the trace enabled. Bus traces can
grow rapidly and include private guest data.

### Attribute field costs

Build the [headless example](../crates/obelisk-core-psx/examples/ps2_bringup.rs)
with `ps2-metrics` for a separate profiling pass. It includes `ps2-debug`.
With the variables from the [PS2 procedure](#ps2-procedure), use the same
start boundary, buttons and exclusive end.

```sh
cargo build --release --locked --offline -p obelisk-core-psx \
  --features reference,ps2-metrics --example ps2_bringup
OBELISK_PS2_LOAD="1200:$work/start.state" OBELISK_PS2_BENCH=1 \
  "$probe" "$ps2_rom" "$disc" 1240 - '1202:4000,1210:0000' 2>"$work/cost.log"
grep '^render=' "$work/cost.log"
```

Each `metrics field=` line includes elapsed microseconds and the counters
for that field. Reading them drains the counters. The final `render=`
lines give nearest-rank percentiles for each populated group. Active means
at least one GS draw. An idle field can still execute guest code, upload
data and mix audio. The frontend trace uses 120-field windows and reports
`idle_active_n_p50_p95_p99_us` in idle then active order.

| Counters | Interpretation |
|---|---|
| `grants` | Scheduler turns by EE grant size, at most 2, 3–8, 9–32 and over 32 ticks |
| `probes`, `hits`, `wait_ticks` | Loop detection attempts, grants with a skip and EE ticks advanced. One proof can serve multiple grants. |
| `vu`, `stalls` | VU0 and VU1 cycles and time blocked on graphics kicks in guest cycles |
| `dma`, `grouped` | Service counts by channel and the subset served in groups. Do not add the arrays. |
| `unpack` | Scalar and bulk VIF input words, each 32 bits |
| `wait_vu_cycles`, `concurrent_unpack` | VU1 cycles issued inside verified EE waits and VIF1 quadwords grouped while VU1 runs |
| `iop_bursts`, `deferred`, `mix_blocks`, `macroblocks` | IOP dispatches, deferred ticks, SPU2 batches and IPU macroblocks |
| `gs` | Draw and transfer counts plus host queue, worker and drain time. Queued draws can be replayed in software. |

To measure GS coverage, use `OBELISK_PS2_GPU_CASE=1` with the metrics
build and `OBELISK_PS2_BENCH=1`. Headless software scanout forces the
remaining queued records to replay. Subtract `gs.scanout_replay` from
`gs.replayed` to isolate earlier CPU replays. `gs.submitted_samples`
counts scissored fragments still pending at scanout. Divide by
`gs.covered` for their share of raster coverage. Both counts include
overdraw and precede depth and alpha rejection. This diagnostic adds
span counting and should be excluded from throughput runs.

The [metrics summarizer](../tests/bench-suite/summarize_ps2.py) checks
field order and the accounting at each headless scanout. It emits CSV
with per-log and accumulated counts. Use separate log names per game.
The total sample percentage uses the summed counts, so a field with
very little drawing carries proportionally less weight.

```sh
OBELISK_PS2_LOAD="1200:$work/start.state" OBELISK_PS2_BENCH=1 \
  OBELISK_PS2_GPU_CASE=1 "$probe" "$ps2_rom" "$disc" 1240 - \
  '1202:4000,1210:0000' 2>"$work/coverage.log"
python3 tests/bench-suite/summarize_ps2.py --fields 40 "$work/coverage.log"
```

Worker execution overlaps the board. Summing both times double counts
that overlap. Rebuild without `ps2-metrics` for throughput comparisons.

### Input, snapshots and comparisons

| Environment variable | Effect |
|---|---|
| `OBELISK_PS2_BENCH` | Time fields, mix audio and scan out the software picture into reusable buffers |
| `OBELISK_PS2_FIELD_HASHES` | With BENCH, write individual field numbers, rates, counts and video/audio fingerprints to stderr |
| `OBELISK_PS2_SERIAL` | Run GS commands on the caller instead of the disc graphics worker |
| `OBELISK_PS2_STICKS` | `FIELD:RXRYLXLY,...` in hex bytes. `1200:80808000,1240:80808080` holds the left stick up for 40 fields. |
| `OBELISK_PS2_PAD2` | `FIELD:BUTTONS,...` for a second DualShock. `0:0` connects it idle. |
| `OBELISK_PS2_STICKS2` | Second port stick script. Either second-port script connects that port. |
| `OBELISK_PS2_SAVE` | `FIELD:PATH` writes a raw machine snapshot before that field runs |
| `OBELISK_PS2_LOAD` | `FIELD:PATH` resumes at the matching field with the same ROM and disc. Restate held buttons and sticks at the resume field. |
| `OBELISK_PS2_EVERY` | `N:DIR` saves `fFIELD.state` and `fFIELD.png` at positive multiples of N after the first replay field. Use N greater than zero. |
| `OBELISK_PS2_DUMP` | `DIR` receives RAM, scratchpad, VU code and data, GS memory and related diagnostic output at the end |
| `OBELISK_PS2_GPU_CASE` | Enable deferred draws. With DUMP, capture `gs_buffer.bin` and compare the first 4 MiB after all bin and draw passes against `gs_vram.bin`. Omit BENCH because software scanout resolves pending draws. An empty grid has no remaining work. |

A [raw probe snapshot](../crates/obelisk-core-psx/src/ps2/bringup.rs)
starts with two 64-bit counters for sector reads and audio frames followed
by the machine stream. Keep the matching build and field number. Older
formats can require `OBELISK_PS2_OLDIPU`, `OBELISK_PS2_NOWAIT` or
`OBELISK_PS2_OLDGIF` for their respective IPU, IRQ latency or PATH3 FIFO
changes. The first two already supply an empty PATH3 FIFO. Use these only
for a known historical format. A legacy state without the running VU
pipeline needs an idle-VU checkpoint. Missing SPU2 sweep or effect history
starts from its default state.

### Trace a subsystem

All entries below except `OBELISK_GS_TRACE` use the prefix
`OBELISK_PS2_`. For example, `OBELISK_PS2_PAD=1` prints controller
transfers.

| Suffix or complete name | Evidence |
|---|---|
| `TRACE` | Drive commands, parameters, BREAK and transfer progress, SIF writes, IOP call context, unmapped EE accesses, console text and fields with guest reads. `--trace` in the PNG position enables it. |
| `MEDIA_READS` | Successful disc reads as byte offset and length, including identification. Offsets are per file and exclude ROM0 and settings. |
| `SYSCALL`, `EXCEPTION` | EE system calls with arguments, or non-interrupt faults with PC, EPC, cause, address and registers |
| `IOPBP` | Comma-separated hexadecimal PCs for IOP register reports. Single stepping changes timing. |
| `IOP_IRQ` | IOP interrupt status transitions, both PCs, ticks and grant length |
| `WATCH` | Hexadecimal EE RAM offsets separated by commas. Tracks aligned 16-byte blocks, including DMA writes. Limits EE grants to one tick and can change timing. |
| `PROFILE` | EE cycle totals, grant sizes, short-grant flags, busy PC regions, opcodes and VU samples. Folded iterations and issue counts differ from instruction visits. |
| `RPC`, `DMATAG` | SIF packet headers and EE VIF, GIF or scratchpad chain tags |
| `PAD`, `CARD` | Pad request and reply bytes, card commands, SIO2 descriptors and DMA setup |
| `ADMA` | SPU2 AutoDMA control, channel 4/7 setup, queued words and capture position |
| `IPU` | Command writes with prior decoder state and DMA registers |
| `VU`, `MPG` | Vector launch state, VU1 execution errors and completed microcode uploads |
| `XGKICK` | VU1 launch address, registers and packet words at issue. PATH1 can see later edits to the same data. |
| `CSR`, `OBELISK_GS_TRACE` | GS interrupt registers, or TEX0 and TRXDIR setup |
| `PIXEL` | Decimal `x,y`. Immediate triangle and sprite activity at that point, including suppressed kicks. Deferred draws are excluded. |
| `DRAWS` | Draw settings for clipped bounding boxes covering at least 8,192 pixels |

## Compatibility and measurements

See the [PS2 performance report](results.md) for the baseline, validation
scope, measurements and remaining work. The following PS1 examples describe
the public conformance suite recorded at `1d8749a`.

### PS1 evidence

The host suite checked the R3000A, GTE, ordering tables, framebuffers,
controllers, memory cards and sound with public vectors and generated
programs. These are repeatable without a retail game.

| Test | Observed result and what it exercises |
|---|---|
| Timer and interrupt guest | Nine vertical blanks in nine fields. The sample count was 6,634 at a reported 59.8261 Hz, with at most 738 stereo frames per field. The guest is intentionally silent. |
| DMA and GPU | A six-word ordering table, linked fill and 3 × 3 upload/readback completed with three DMA interrupt entries. Reset reproduced the run. |
| Composition | Swapping the draw order changed the overlap. The probe checked 262,144 pairs of RGB555 pixels across full VRAM, with blend and mask combinations. |
| Geometry | Guest projection, clipping, lighting and depth sorting fed textured triangles through DMA. The probe checked the clipping signs, ordering and the resulting overlap. |
| Display transitions | The guest switched among 640 × 480i packed video, two PAL sizes and NTSC 256 × 240. The frontend received three AV updates and one geometry-only update. |
| Vulkan | Each of the three default probe passes checked 319 PS1 frames. The diagnostic and firmware-probe builds checked 319 and 14 respectively. |

These counts describe correctness tests. The suite did not time a PS1
retail set for this checkpoint. A game-specific performance claim needs
a named scene, reproducible inputs and a measured host interval.

## Change and review a hardware path

1. Describe the failing behavior in guest terms. Identify the register,
   memory range, timestamp, data format or input transaction on which
   the result depends. Record a baseline for every affected workload.
2. Add a small synthetic regression. Compare the optimized operation
   with scalar execution at intermediate boundaries, including stalls,
   wraparound, aliasing, masked writes, interrupts and save/restore.
3. When a change helps one game and hurts another, isolate the workload
   difference. For example, checking that AutoDMA was merely active
   prevented batching while its buffer was full. Testing when the buffer
   could next make progress let more titles use the same optimization.
   Prefer a hardware condition that applies to every title sharing it.
4. Compare input, sector progression, full state, memory and PCM before
   interpreting speed. For an intentional audio change, trace the affected
   delay work area and confirm that unrelated state remains stable.
5. Run the host suite and repeat the timing with order reversed. Report
   differences by scene, compiler mode, renderer and host. Keep cold boot,
   steady play, interlaced output and queued audio distinct.
6. For a sustained-performance claim, measure field deadlines, distinct
   pictures, input latency, queue underruns, memory and thermal behavior
   over a representative session on the intended platform. Keep the
   private test files outside the repository. Commit the regression test
   and the measurement method with the implementation.
