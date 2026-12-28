# Obelisk technical reference for PS1 and PS2

Start at [one field through the core](#one-field-through-the-core) to trace a
frontend call. For a hardware problem, follow the corresponding row down
to the state that changes and the event that makes it observable.

| Fault | PS1 starting point | PS2 starting point |
|---|---|---|
| Instruction runs too early | [R3000A and GTE](#ps1-execution-and-geometry) | [EE, IOP and vector units](#ee-iop-and-vector-execution) |
| Drive spins while the game waits | [Drive and DMA](#ps1-drive-and-dma) | [CDVD, SIF and IPU](#ps2-drive-sif-and-ipu) |
| Wrong texture or stale framebuffer | [GPU order and feedback](#ps1-command-order-and-feedback) | [GIF paths and GS memory](#ps2-packets-worker-and-gpu-work), [GPU passes](#ps2-drawing-on-the-gpu) |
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
branch state. `Cpu::step` retires one instruction with every check. It is
the reference, and the path for an instruction that touches a device.

Everything else runs in [bursts](../crates/cpu-r5900/src/burst.rs). A burst
changes only registers, COP0, VU0 and local memory, so the other devices can
wait until it ends. Its instructions form
[chains](../crates/cpu-r5900/src/steps.rs):

* Static tables hold a function for each primary opcode, each function of
  SPECIAL, and each COP1, MMI and VU0 macro operation. Such a step covers the
  common case of its instruction. It then reads the next word and calls the
  step for it. Optimized builds turn this call into a jump. Where they
  cannot, the calls nest, and a chain ends after 256 instructions.
* No decoded instruction is kept. Every word comes from memory when its turn
  comes, so code that the EE or DMA replaces needs no special care.
* A chain follows branches and their delay slots inside a 4 KiB page. A step
  that meets an unusual case changes nothing and ends the chain. The burst
  then runs that instruction with full checks, or ends in front of it.
* Loads and stores look up their page in two tables of 256 successful
  translations, by virtual page and address space. TLB writes and state loads
  clear them. The burst also marks the pages that DMA will read or write.
  An access to one of these, a misaligned one or one without an entry gets
  the full checks. LWC1 and SWC1 preserve every bit, including payloads that
  arithmetic would flush.
* At the start of a loop the burst looks for a device poll, a countdown or an
  idle branch, and skips whole iterations. Any other loop repeats as well if
  it comes back with the same registers, provided that it has only read local
  memory and executed integer instructions.
* Count, Compare and the performance counters lag behind. They catch up
  before an instruction that uses COP0. With a guest kernel, such
  instructions, traps and interrupts stay inside the burst. It ends if one of
  them enables an interrupt line that a device may have raised by then.

The [scheduler](../crates/obelisk-core-psx/src/ps2/scheduler.rs) carries
fractional field and IOP time across calls. A grant ends at the earliest
relevant timer, blanking edge, transfer, vector event, disc deadline or
interrupt. A newly raised INTC or DMAC request takes eight EE ticks to
reach the modeled CPU. The delay counts from the tick that raises the
request, separately for the two lines. Acknowledging it before that point
can prevent a handler from running. This matters when a game polls vertical
blanking with the same interrupt enabled. The two performance counters can count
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
A counted loop cannot advance through its final comparison. A loop cannot
wait for GIF_STAT or CSR while VU1 or PATH1 runs, nor for VIF0_STAT while
VU0 runs. Those can change between two bus grants.

The [IOP](../crates/cpu-r3000a/src/lib.rs) can separately prove a
read-only period from a taken back edge. It follows up to 32 operations
on a private copy of the integer registers and pipeline. Immediate
operations, branches, NOPs and aligned, zero-wait RAM word loads are
eligible. PC, next PC, delayed load, branch slot and all registers must
repeat. A store, MMIO read or pending interrupt prevents the skip.
The scheduler checks the IOP clock, DMA and interrupt state before
extending a grant. The IOP retires the remainder of a partial period
normally. Its shorter jump-to-self loop retains a dedicated path.

The IOP also [runs ahead](../crates/obelisk-core-psx/src/ps2/iop_lead.rs)
of the EE, up to its next device access or 128 ticks (512 with `ps2-long-windows`), with an undo log of
the RAM words it stores. The EE window can then span those ticks. No device
changes the interrupt input during such a lead, so it can include a whole
handler. Every DMA channel that writes to IOP RAM has to wait meanwhile, for
example for the drive to find the next sector. An EE access to IOP space, a
SIF reset or data that arrives for the IOP takes the lead back and replays
only the ticks that have passed. Saving a state does the same, so snapshots
never contain a lead.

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
* The EE controls both units through FBRST. DE and TE enable stops
  on D and T instruction bits. A force break also stops the unit.
  VPU_STAT distinguishes these stops from ordinary completion.
  A stopped unit can restart through the EE or return to idle on
  reset. A VIF launch waits. A write to CMSAR1 during Run is ignored.
* Each pair of instruction words is decoded once, into a function and its
  operands for each half. The caches have one entry per address: 512 for VU0
  and 2,048 for VU1. A paired lower VF result stays temporary until the upper
  instruction has consumed its inputs, unless the halves can change places.
* A straight run of up to 16 pairs forms a line. It ends after a branch and
  its delay slot, or before an XGKICK, an E bit, a division or a rare
  encoding. A division can only be its first pair. Decoding a line settles
  the stalls inside it, the flags that each reader sees, the order of the
  halves and the branch targets.
  To run the line is to call its first operation. Each one calls the next as
  its last act and hands it the MAC flags in a register. STATUS is worked out
  from these when something reads it. Stalls and empty pairs only add to the
  cycle count.
* The decoder chooses full or masked quadword transfers for LQ, SQ
  and their increment and decrement forms. A full transfer skips the
  lane merge. A store still logs the original value on first use after
  a mark. The paired upper operation still reads the old register.
* Before a line, the VU checks whether older results are still pending,
  whether the divider is done and whether the grant covers the whole line.
  Otherwise it issues single pairs. These and the lines leave the same state,
  so a run can stop at any cycle. A save orders the three pending masks and
  the three flag snapshots oldest first.
* The VU1 elementary function unit computes its result in the scalar
  interpreter. The polynomial sequences multiply each coefficient by
  the corresponding power. The offset is a product with one. A
  [low-bit approximation](results.md#vu1-elementary-function-products)
  applies before each addition. The result appears in P immediately
  and WAITP does not stall. The probe reports each approximate
  operation once.
* Micro memory counts how often it was opened for writing. A line is compared
  with the memory again only after that count has changed. A changed pair
  removes every line that contains it.
* While a DMA channel, VU0, VU1 or a PATH1 kick is active, every bus
  grant runs through one exact bus loop. VU1 executes up to its next
  XGKICK or end at once. Its undo log keeps the registers and the original
  contents of each quadword it overwrites. PATH1 reads before VU1 writes on
  the same cycle. If the very first read of a new window hits a quadword
  overwritten in that window, PATH1 can take the original from the log.
  After any elapsed cycle an earlier store may already be visible. A
  conflicting read then rewinds VU1 and retries in order. VIF1 still
  checks loads and stores before committing an upload.
* VIF1 upload conflicts shorten optional predictions that start at
  the same microprogram address while DMA channel 1 is armed. The
  [per-address limit](results.md#recovering-after-upload-conflicts)
  starts at 2,048 cycles. A conflict sets it to the next power of
  two above the elapsed prefix, clamped to 256–2,048. Each run
  that reaches this limit without a rewind adds 32 up to the ceiling.
  This history is separate from the immediate yield penalty and is
  excluded from snapshots.
* An EE burst can set up an idle DMA channel, including the scratchpad
  address and a control word with STR clear. The MFIFO producer address
  is observable even on an idle channel when a ring is configured.
  Updating it, starting a transfer or changing an active channel ends
  the burst. D_PCR changes the BC0 condition immediately. When priority
  is enabled, only channels selected by CDE can transfer. A chain
  tag can change priority for the next grant. The EE stops before
  changing eligibility and the scheduler checks newly accessible
  memory before the next burst. An interrupt
  acknowledgement that changes the request line ends the burst.
  When an aligned DMA or interrupt word store is the first instruction
  after synchronization, it can retire alone. The board recomputes
  deadlines before the next instruction.
* The EE runs ahead of the devices only as far as nothing it can observe
  changes. DMA source and destination quadwords are guarded. A DMA
  register read ends the burst if a grant could have changed it. An
  enabled interrupt line ends the window eight ticks after the first grant
  that can raise it. To find that grant for VIF1, the window follows the DMA
  chain and the lengths of the packets in it up to the next command with an
  interrupt bit. A window has up to 256 ticks. This limit doubles up to 1,024
  as long as the EE uses all of it.
* VU0 shares nothing with the other devices. A burst can therefore bring it
  up to the current tick, start a microprogram in it, and let it run ahead
  while an interlocked COP2 instruction waits. QMTC2.I and CTC2.I also resume
  at an M bit and keep single steps. While VIF0 is active or the VU0
  interrupt is enabled, these instructions leave the burst instead.
* In test and `ps2-debug` builds, `OBELISK_PS2_LOCKSTEP=1` retires every
  bus grant alone. It uses no VU1 or IOP lead and no wait loops, and COP0
  and VU0 instructions leave the burst. Grouped runs must match it field for
  field, including audio, pad polls and end states.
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
ownership and IOP activity before grouping words. While either VIF or GIF
consumes a source range, an overlapping EE access or a read of the
moving DMA pointer ends the plain burst. An EE scalar instruction can
reprogram the transfer. The next grant must derive the limits again.

VIF0 groups payloads only after VU0 is idle. PATH3 and VIF1 stop
inline ring reads at the producer or the next wrap. A reference
tag can read data outside the ring even when the next tag cannot
be fetched. The controller still latches the empty event on the
first affected grant. See the [directed tests](results.md#interior-dma-grants-and-synchronized-stores).

The IOP subsystem bus controller stores base addresses and delays
in two banks. The IOP can update one byte or halfword without
overwriting adjacent settings. The programmed values survive
[save and restore](results.md#iop-subsystem-bus-configuration).
Address decoding and access timing remain fixed.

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
between words. The packet path expands complete interior quadwords
for masked and unmasked S, V2, V3 and V4 with 8-, 16- or 32-bit
components and for packed V4-5. It carries partial vectors into the next
quadword and advances the destination across STCYCL gaps. The mask
selects input, row, column or the previous destination per component.
For input components, STMOD 1 adds ROW, STMOD 2 adds and stores
the result in ROW, and STMOD 3 replaces ROW with the input. Addition
wraps at 32 bits. Each vector sees the previous vector's updates.
Packed V4-5 ignores STMOD. For unmasked V4-32 with STMOD zero
and no stride the receiver can copy several rows at once, even across
the end of vector memory. It first uses any carried input bytes and
retains the same number from the tail.
The DMA and VU checks still limit how much input is safe to consume.
A non-interrupting UNPACK may finish on the last bit of a whole
quadword. Fill cycles, partial tails and interrupting ends use the
word decoder. Lockstep feeds VIF one word at a time even when only a
single DMA grant is available.
VIF1 can send DIRECT data to the [GIF](../crates/obelisk-core-psx/src/ps2/gif.rs).
The three input paths converge on one GS command stream.

A launch (MSCAL, MSCALF or MSCNT) waits only for a program that is
already running. The rest of the stream then continues beside the new
program, so VIF1 can stream a new UNPACK while VU1 works on another
buffer. VIF1 packets move several quadwords per step while their
destinations avoid the quadwords VU1 has loaded or stored in its lead.
Addresses wrap after 1,024 VU1 quadwords. An overlap takes the lead
back to the conflicting cycle, and the bus path then interleaves the
transfer with VU1 at the original clock phase.

| GIF path | Producer | Ordering constraint |
|---|---|---|
| PATH1 | VU1 XGKICK | A second kick waits for the outstanding packet. VU1 can execute independent work while the first packet drains. |
| PATH2 | VIF1 DIRECT | A pending transfer must honor packet ownership and VIF waits. |
| PATH3 | GIF DMA | The 16-quadword FIFO can accept data while delivery is masked. Unmasking must preserve packet order. |

The [GIF](../crates/obelisk-core-psx/src/ps2/gif.rs) keeps one packet
active through its end marker, with one exception. In intermittent mode
a PATH3 image transfer can yield to PATH1 or DIRECT each time it delivers
eight payload quadwords. DIRECTHL waits. The scheduler tests PATH1
before the next FIFO drain. It tests DIRECT in the DMA grant immediately
after the drain, including the grant that finished the eighth quadword.
A PATH3 mask applies to the next block. An interrupted packet can still
resume through its end marker.

On interruption the GIF saves the image tag and remaining count. The
[worker](../crates/gpu-hal/src/gs/worker.rs) receives an ordered change
of parser state at a buffer boundary. It can resume image data at the
original transfer cursor without an extra guest word or a host wait
for rasterization. Saves made before the first interruption keep the
previous encoding. Use the new core to load saves with a suspended image.

The [GS](../crates/gpu-hal/src/gs/mod.rs) maps textures, color, depth,
palettes and transfers into the same 4 MiB of memory. The
[address calculation](../crates/gpu-hal/src/gs/swizzle.rs) returns a
word, shift and mask for each pixel. A partial write must preserve
neighboring bits, including writes that occurred earlier in the same
pixel operation. The [software rasterizer](../crates/gpu-hal/src/gs/draw.rs)
can reject hidden fragments before expensive sampling, reuse palette
addresses and handle independent sprite blocks together. Sampling from
the current destination or modifying the palette can require pixel order.

The emulation thread only finds where tags and packets end, because the
order of the paths and `GIF_STAT` depend on it. It passes the packets on as
the raw quadwords that the guest sent, to the
[graphics worker](../crates/gpu-hal/src/gs/worker.rs). There are 64 reusable
buffers of 2,048 quadwords, 2 MiB in all. The worker
[unpacks](../crates/gpu-hal/src/gs/packet.rs) them, writes the registers and
draws. With a Vulkan or Metal `GsBackend` it builds batches instead of
pixels, and submits a full one itself while the emulation thread goes on.

One thread owns the rasterizer at a time. Before a read, state capture,
reset, scanout or a change of the backend, the emulation thread waits for
ownership and carries out the last partial buffer itself. Three rules keep
the device safe:

* The emulation thread waits for the worker before it locks the renderer,
  as in `prepare_ps2`, because the worker takes the same lock to submit. A
  wait under the lock would never end, so `Reference::finished` panics if
  there is still work.
* The worker is idle when `retro_run` returns, during disc I/O and while a
  context ends.
* Each Vulkan submission holds the frontend's queue lock. The interface
  allows submissions from any thread.

SIGNAL, FINISH and LABEL have EE-visible effects at submission. The
interrupt controller latches an edge on the combined GS interrupt line.
Acknowledging INTC while the GS source remains asserted cannot create a
second edge. The emulation thread looks for these three registers in every
packet and handles them itself, so guest interrupt timing does not depend on
the worker.

### PS2 drawing on the GPU

For a transfer in the software renderer with no pending draws, the
first word can establish that the rest of the transfer needs no
page checks. Transfer register writes and queued draws invalidate
this result. An attached backend still checks for newer pages
on the device, even with an empty queue. See the
[page tests and timings](results.md#page-checks-during-gs-transfers).

The [compute batch](../crates/gpu-hal/src/gs/batch.rs) collects draws and
`HOST -> LOCAL` transfers until the guest needs their pixels, the field
ends or the batch is full. It has room for 16,384 draw records, 4,096
transfers with 4 MiB of IMAGE data, 32,767 entries for 256-byte blocks
and 64 passes. A pass has at most 4,096 records. The 42 words of a
record hold the pixel bounds, the registers that shade a pixel, the
vertices with full 18-bit signed coordinates, and the address of a page
map.

The device works in one buffer of 43 MiB.

| Part | Size | Contents |
|---|---:|---|
| Local memory | 4 MiB | The swizzled memory of the GS |
| Bins | 8 MiB | For each 16 × 16 tile, one bit per record of the current pass |
| Slots | 4 MiB | Earlier versions of up to 512 pages, for the current pass |
| Two regions | 13.5 MiB each | What the host sends for one submission |

A region holds new contents for the 8 KiB pages that the CPU changed, the
records, page maps, pages that the CPU replaced while draws still needed
them, IMAGE data, transfers and block entries. The host writes only to
regions and the device never does. A submission waits only for the
previous one in its region, so the host can prepare one while another
runs. The device first copies the changed pages to local memory. Then it
runs the passes in order. A pass has up to three dispatches, with a
barrier after each.

1. The [upload kernel](../crates/gpu-hal/shaders/ps2_gs_upload.comp)
   writes transfers. The CPU keeps their data as the guest sent it and
   lists the blocks of the rectangle. One workgroup owns a block and each
   of its 64 lanes one word. The lane finds the pixels of its word in the
   IMAGE data by undoing the swizzle. If transfers of one pass meet in a
   block, the host links their entries, and one workgroup takes them all
   in guest order. A transfer that writes an address twice depends on the
   order of its pixels and stays on the CPU.
2. The [bin kernel](../crates/gpu-hal/shaders/ps2_gs_bin.comp) sets a bit
   for each record that can touch a tile. It compares bounds and, for most
   triangles, also the edges. Long thin triangles miss most tiles of
   their bounds.
3. The [draw kernel](../crates/gpu-hal/shaders/ps2_gs_draw.comp) runs one
   workgroup per tile. A lane owns one or more pixels. It looks for the
   next record that covers its pixel, applies it and goes on, so that all
   changes to a pixel keep guest order while neighboring lanes work on
   different records. In a pass of more than 1,024 records, the lanes
   first mark which bin words are not empty.

A tile has 256 pixels, but Vulkan guarantees only 128 invocations per
workgroup. The size of the draw kernel is therefore a specialization
constant (a function constant in Metal). It defaults to 64 lanes with
four pixels each. The backends select 256 when
`maxComputeWorkGroupInvocations` (Vulkan) or the pipeline's
`maxTotalThreadsPerThreadgroup` (Metal) allows it. The shader build
rejects any kernel whose default size exceeds 128.

PSMCT32/24 and PSMZ32/24 use one word per pixel. A swizzled PSMCT16,
PSMCT16S, PSMZ16 or PSMZ16S word holds the pixels at X and X + 8, so one
lane must own both. With 64 lanes, each lane always does. For 256 lanes,
the batch marks a pass with a 16-bit color or depth target in bit 14 of
its grid width. In such a pass each lane in the left half of the tile
owns both pixels and the right half idles. Tile X starts at a multiple of
16, and masked stores preserve the other half.

`POINT`, `LINE` and `LINESTRIP` with the exact steps of the DDA, triangles
with a top-left rule, and sprites with `UV` or `STQ` all run in the draw
kernel. A triangle is *near* if its coordinates fit in 16 bits and its
extents in 15. Its edge products then fit in 32 bits. Other triangles use
64-bit products.
[Texture sampling](../crates/gpu-hal/shaders/ps2_gs_texture.glsl) resolves
CLAMP, the swizzled index and the CSM1 or CSM2 palette lookup for each
contributing tap. PSMT4, PSMT8 and high-byte indices expand before
filtering. The shader then applies the texture function, fog, alpha test,
blend, dither and write masks.
[Scanout](../crates/gpu-hal/shaders/ps2_gs_scanout.comp) uses the final
contents of local memory and the display registers.

#### What ends a pass

Tiles run in any order. A pixel's own color and depth are the only results
that a draw can use from another draw of its pass. The batch keeps sets of
pages for color, depth and textures, and starts another pass before

- a draw with another FRAME address, width or format, or another depth
  buffer;
- a draw that samples a color or depth page of the pass, or writes a page
  that the pass samples;
- a draw whose color lies in a depth page of the pass, or the reverse;
- a transfer into a color or depth page of the pass;
- a draw that would give an address of the pass a second pixel;
- a draw or transfer that needs more slots than the pass has left.

Two pixels share an address when a draw goes past the width of the buffer.
Its columns then wrap into the next row of pages, where another draw of the
pass may have pixels in other tiles. The batch therefore keeps the last
column and row that the pass draws. All pixels up to there must have
addresses of their own. A single draw that wraps into itself stays on the
CPU.

A depth buffer that the pass only tests is in use as well, but a draw may
start to write it: the lane of a pixel compares and writes its depth in
guest order.

#### Earlier versions of a page

Games often replace a texture between two draws that use it. A transfer
into a page that the pass samples therefore does not end the pass. The
upload kernel first copies the old page to a slot, in the same chain of
entries as the transfer. The draws before the transfer sample the slot,
and those after it sample the page.

A page map tells a record where its pages are. It has the word address of
each of the 512 pages. Records share a map until a page moves. A record
needs one only if it samples a group of 16 pages in which a page has
moved. The others save a lookup for every texel.

A PSMT8H, PSMT4HL or PSMT4HH texture can lie in the high bits of the Z24
page that its own draw writes. Those writes keep the high bits, but one
lane would read a word while another writes it. All draws of the pass
sample a slot copy of such a page.

The CPU also replaces sampled pages, mostly in local-to-local copies. It
saves the old ones first, up to 256 in a batch, and page maps send the
earlier draws there.

#### Draws that read what they write

A draw can sample its own target, or have color and depth in one page. The
sets of pages settle most cases. If they meet, the
[footprint](../crates/gpu-hal/src/gs/footprint.rs) of the draw decides.
It compares single words if both surfaces have the same layout, and
256-byte blocks otherwise. A triangle or sprite that still reads what it
writes is cut into at most 16 bands of rows, each free of conflicts, that
become records in guest order.

A few draws need the order of their single pixels, for example a blur
that samples its own target one pixel away. They stay on the CPU,
as do draws with nonfinite STQ values. The device
finishes conflicting draws before the CPU reads the affected pages.

The [AA1 coverage model](../crates/gpu-hal/src/gs/draw/antialias.rs)
widens edges by one pixel along the minor axis and applies coverage
before the alpha test. An expanded edge can cross a framebuffer page
or scissor boundary. The probe reports `GS-AA1-approximate` once per
affected primitive type. Points and sprites ignore AA1, so the flag
does not force them off the device.

Eligible lines and triangles use the same coverage rules in the
[draw kernel](../crates/gpu-hal/shaders/ps2_gs_draw.comp). The
kernel tests the expanded bounds and keeps the sign of each
interpolation weight on the fringe. A triangle can sample beyond
all its vertices or even cross Q = 0. For these triangles the
dependency test keeps the full texture range allowed by CLAMP,
including when it tests individual bands. The CPU still handles
unresolved feedback and unsupported texture modes.

#### Exact interpolation

[Interpolation](../crates/gpu-hal/shaders/ps2_gs_interpolate.glsl) must
give the software path's f64 result: each barycentric division, product
and sum rounds to 53 bits. The kernel interpolates depth, Gouraud
channels, fog and UV or STQ. STQ rounds to binary32 before perspective
division. Integer truncation happens after interpolation, so a boundary
value can pass an equality test.

The exact value is `a + (eb*(b-a) + ec*(c-a)) / den`, with integer edge
values `eb`, `ec` and area `den`. If `den` is below 2^30, as in every near
triangle, the kernel divides 16 bits at a time. A float estimate of each
quotient is less than one off, and the 32-bit remainder corrects it. For
larger areas the kernel finds the floor and the remainder modulo 2^64
from two float estimates, and keeps them only when the floor lies between
the vertex values and `(hi-lo)*den < 2^63`, which makes the pair exact.

The f64 steps move the value by less than `m * 2^-50` for values below
`m`. An integer channel therefore takes the floor unless the remainder
lies within that margin of a truncation boundary. STQ values of one sign,
normal and within eight binades, become integers at the smallest exponent
and round to binary32 the same way, away from midpoints. Other values,
and values within the margin, use two 32-bit limbs (`ratio64` / `Wide`)
to repeat each 53-bit rounding. The kernel builds those rounded weights
only for such a value.

#### Where the results are

A transfer goes to the device if a pending draw or transfer uses its
pages, or if the device has newer contents for them. Any other transfer
writes the CPU's copy, and the next submission sends the changed pages.

A submission does not wait for its results. `Batch::mark` marks every
page that it may write as newer on the device. The CPU waits and reads
such a page back only when it needs it: for a `LOCAL -> HOST` download,
a transfer, copy or draw that stays on the CPU, a state capture, or the
announced end of the context. A full batch goes to the device the same
way, without readback or replay.

`GsResidency` tells the GS how a context can end. With `OnContextDestroy`
(Metal, and Vulkan with controlled destruction), results stay on the
device until the frontend announces the end. With `BeforeFrontend`
(Vulkan without it), the context can disappear whenever the frontend has
control. The batch then stays in host memory after its submission, until
the CPU has its results. A new context gets the CPU's copy of local
memory and the whole batch.

If a submission fails, the CPU draws its batch in guest order and goes on
without the device. With `OnContextDestroy`, results of earlier
submissions that the CPU has not read are then lost.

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
up to 16 descriptors. Data can arrive before START. A FIFO reset
can still discard it without modifying a card or polling a controller.
Once started, the queue consumes a complete command when there
is room for its reply. IOP DMA channel 11 stalls before a word
would overflow the 256-byte transmit FIFO. Channel 12 can free
receive space for a suspended transaction. Both channels ignore
padding for the FIFO counts. Completed transfers and errors latch
in the interrupt status register until acknowledged.

The model retains port timing words and reports the missing
serial timing behavior. It exchanges whole descriptors at a time.
It limits undocumented lengths above 256 bytes and reports them.
The timing of acknowledgments, overflows and errors still needs
hardware measurements.

Polling a missing second pad must leave the first
port usable. When a pad rejects a command, the rest of that exchange
cannot issue another command. A masked-mode query in configuration
mode returns six zeroes for digital polling and the analog mask for
analog polling. The model includes pressure setup and limited card
authentication replies. Full authentication behavior remains incomplete.

## Choose what to open

| File | What the loader expects | What happens next |
|---|---|---|
| `.exe` | PS-X EXE header, addresses and payload in bounds | Starts the PS1 CPU at the declared entry point |
| `.elf` | Little-endian 32-bit MIPS ELF with usable load segments and entry | Starts the PS2 Emotion Engine (EE) with a small set of kernel services |
| `.cue` | Cue sheet with readable track files | Preserves the track layout, including separate audio tracks |
| `.bin` | Complete raw data image with 2,352-byte sectors | Reads the disc boot record |
| `.iso` | Cooked 2,048-byte sectors | Reads the disc boot record |
| `.cso`, `.zso` | Version 1 compressed ISO, 2–64 KiB power-of-two blocks and index shift 0–4 | Reads stored, raw DEFLATE (CSO) or LZ4 (ZSO) blocks on demand |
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

If you have the matching module dumps, put them next to ROM0 with
the same stem and extensions `.ROM1` and `.ROM2`. Lowercase extensions
also work. Each file must be a multiple of 16 bytes, from 16 bytes to
512 KiB. Both processors see the same read-only data. A generic file
such as `rom1.bin` is never paired by directory order. File length
alone cannot establish which console a module came from.

Libretro state identity includes the contents and position of each
attached bank. It stays unchanged when both banks are absent. The
debug probe loads raw machine states without this check. After
adding, replacing or removing a module, boot from power-on and
generate new replay states.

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
compare the graphics worker with serial execution. Snapshot replay,
benchmarking, DualShock scripts and Apple Metal headless GS compute work
directly in `--features reference` release builds (add `ps2-debug` only
when recording pad polls or subsystem traces), using the generated
[Afterglow disc](#playable-ps2-example). Run
`./examples/ps2/build.sh --disc` first. For a retail test replace both paths
with a matching ROM0 and disc. Choose an interactive field for the title
and supply the menu input script needed to reach it.

```sh
cargo build --release --locked --offline -p obelisk-core-psx \
  --features reference --example ps2_bringup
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

#### Keep a memory card between runs

Use separate input and output files in a private directory. The first
command starts with an empty, formatted card. The second starts from
firmware with the previous card. It can use a different disc.

```sh
OBELISK_PS2_CARD_OUT="$work/first.bin" "$probe" "$ps2_rom" "$disc" 1201 -
OBELISK_PS2_CARD_IN="$work/first.bin" OBELISK_PS2_CARD_OUT="$work/second.bin" \
  OBELISK_PS2_SAVE="1200:$work/at1200.state" "$probe" "$ps2_rom" "$disc" 1201 -
OBELISK_PS2_LOAD="1200:$work/at1200.state" OBELISK_PS2_CARD_OUT="$work/replay.bin" \
  "$probe" "$ps2_rom" "$disc" 1201 -
cmp "$work/second.bin" "$work/replay.bin"
python3 tests/bench-suite/check_ps2_cards.py "$probe"
```

Each card holds exactly 8 MiB of data, as in frontend save RAM.
Images that interleave spare bytes with each page are incompatible.
Finish any in-game save before ending the run. The output contains
the card after the last field. Check the exit status before using it.

With either card option, `SAVE` and `EVERY` include the card **at the
snapshot field**. Loading that snapshot restores its copy of the
card, even if a later field changed the original. Subsequent snapshots
keep this pairing. Use new output paths for paired states and cards.

Firmware can cache a directory and an allocation table in guest RAM.
Substituting a different card when resuming can overwrite another
file. The probe rejects `CARD_IN` with `LOAD`. Unpaired snapshots
still work for ordinary replays but cannot export a card. To start
a recording that can export a card, boot with a card option set.
Keep all snapshots and card data outside the repository. These
options affect the probe only. Libretro manages save RAM separately.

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
With a `--features reference` probe on macOS, `--metal` runs both builds
with the headless Metal GS backend. `--candidate-metal` runs only the
candidate with Metal. Pass the same executable twice to compare Metal
with the software GS. The fingerprint check then also proves that both
paths drew the same pictures.
Use `--sticks`, `--pad2` and `--sticks2` for the other absolute input
events. The measured range excludes the extra field used when saving.
Keep individual passes to detect thermal drift or a slow outlier.

### Read the numbers

| Metric | What it measures |
|---|---|
| `fields/s` | Guest fields divided by measured host time. PS2 headless timing includes board work, reads, mixing and software scanout. |
| `speed` | Guest duration divided by measured host duration, expressed as a percentage |
| `p50_ms`, `p95_ms`, `late` | Median, 95th percentile and count exceeding the active guest field budget |
| `delivery p99_ms`, `max_ms`, `longest_late` | 99th percentile, slowest field and longest sequence of missed deadlines. With queued Metal these are submission intervals including any backpressure. Run without queuing to wait for each picture. |
| `pcm_min`, `pcm_max`, `irregular_fields` | Smallest and largest stereo buffer in frames and the number of fields outside the two adjacent integers around 48,000 divided by the active field rate. |
| `longest_silence` | Longest sequence of zero stereo frames, including runs spanning field boundaries. A game can produce silence intentionally. |
| `constant_fields`, `longest_constant` | Nonempty buffers with one identical stereo pair throughout, and the longest run of identical pairs in stereo frames. A run can cross fields and include nonzero levels. See [the pause menu test](results.md#detecting-constant-audio-during-gameplay). |
| `audio_frames`, `nonzero`, `peak` | Stereo pairs produced, pairs with at least one nonzero sample and largest absolute sample |
| `video`, `audio` | Fingerprints over the run. Compare the same field range and inputs. |
| `scanout` | Adjacent changes and repeats. Forty fields have 39 transitions. |
| `metal gs_gpu_ms` | With `OBELISK_PS2_METAL`, device time summed over the GS command buffers since the snapshot loaded, and its mean per timed field. Other processes sharing the GPU inflate it. |
| Distinct scanouts/s | Count distinct pairs of pixel count and per-field video fingerprint, then divide by measured seconds. A return to a previous picture counts once. |

For PS2, 59.94 Hz allows about 16.68 ms per field and 50 Hz allows
20 ms. A game displaying one new picture every two NTSC fields can run
at native speed while producing about 30 distinct pictures per second.
Do not force PAL to 60 Hz, count duplicates as extra gameplay, or infer
a working audio device from a PCM fingerprint. Headless results exclude
frontend presentation and playback. Fingerprinting happens outside the
timed field interval, though extensive logging can still disturb timing.

## PS2 debug build

`ps2-debug` enables opt-in bus, pad and device trace instrumentation. Normal
release and package builds leave it off; `--features reference` alone is
sufficient for snapshot save/load, `bench_ps2.py`, and headless Metal runs.
Debug environment variables are sampled once at startup (`OnceLock`) so
unset flags add no per-grant `getenv` overhead. Many switches check whether
a variable exists. **Unset** the variable to disable it. Setting it to `0`
can leave the trace enabled. Bus traces can grow rapidly and include
private guest data.

For the experimental VU1 thread build the probe with
`--features reference,ps2-debug`. Set `OBELISK_PS2_VU_WORKER=1` before
launch and check for `PS2 VU1 worker enabled`. This requires disc boot
and is disabled by lockstep, serial execution or the VU trace. Keep the
variable unset for the baseline. Use the same snapshot and input in
both runs. Alternate the order in pairs and repeat if the rate of either
configuration varies by over 3%. Also check a separate cold boot.

In a separate `ps2-metrics` run, `vu_worker` counts DMA snapshots,
accepted sections, cycles in those sections, rejected sections and
stale results skipped while looking for a match. An accepted section
can still be rewound. These counters describe work, not elapsed time.

### PS2 compatibility checks

The standalone release probe with `reference` prints a `ps2-gap` line to
standard error the first time it encounters each instrumented operation
and identifier. It distinguishes reads from writes and includes reports
from graphics workers. Coverage includes unhandled bus accesses and
selected disc, controller, image, VIF and GS operations. The EE reports
reserved COP0 and COP2 accesses, unsupported debug selectors,
unimplemented vector control and unsupported performance events.
COP0 register 24 has separate instruction and data address, value
and mask registers. Access to the breakpoint control word still
reports a gap because comparison and traps are missing. Unsupported
selectors report the selector number with `EE-debug-read` or
`EE-debug-write`. Event numbers are specific to each counter.
A saved state can skip the original control write. Other branches still
return defaults silently. A clean log cannot establish compatibility.

Use the synthetic dual-processor reset test with a release probe
built with `reference`. It verifies the reporting of repeated operations,
both access directions, debug selectors, disabled counters, the
no-event selector and unsupported pad commands in and out of
configuration mode.
Append `--lockstep` to check a build with `reference,ps2-debug` in
single-step mode.

```sh
python3 tests/bench-suite/check_ps2_gaps.py target/release/examples/ps2_bringup
```

For hardware comparisons, use a separate checkout of
[ps2autotests](https://github.com/unknownbrackets/ps2autotests) at
`97469ffbed8631277b94e28d01dabd702aa97ef3`. Set `suite` to its root and
`bios` to the firmware image. Install `genisoimage`, set `PS2SDK` to an
installed SDK and put its EE compiler and strip tool on the search path.

```sh
cargo build --release --locked -p obelisk-core-psx \
  --features reference,ps2-debug --example ps2_bringup
probe=target/release/examples/ps2_bringup
python3 tests/bench-suite/ps2_autotests.py --probe "$probe" \
  --bios "$bios" --suite "$suite" --diff
```

The runner builds temporary test discs, boots firmware and compares output
with the suite's expected text. For a first check use `--filter` with part
of a test name. The default run shares a boot state at field 635 and ends
at 690. Set `--start` and `--end` for other firmware. Use `--cold` to boot
each disc individually. The EE path observes file I/O messages with
`OBELISK_PS2_TTY`. Both console probes restrict output to IOP
descriptor 1. Descriptor 2 can be a memory-card file. A program can
also redirect descriptor 1, so keep traces private. IOP module output
uses a firmware breakpoint and
single stepping. Exclude these diagnostic runs from speed comparisons.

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
| `path1_reads` | PATH1 quadwords read from the undo log, rewinds forced by later reads, guest cycles replayed on those rewinds and speculative cycles discarded. Uncontested reads are excluded. |
| `vif_rewinds` | VIF1 writes that force a VU1 rewind, guest cycles re-executed to recover the current state, then discarded cycles ahead of that state. Includes neither PATH1 nor snapshot synchronization. |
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

### Replay a GS capture

`OBELISK_PS2_GPU_RECORD` saves the GS input of a probe run. Three ignored
tests in [gs/tests.rs](../crates/gpu-hal/src/gs/tests.rs) replay such
a directory without the guest, firmware or disc.

```sh
OBELISK_GS_CASE="$work/case" cargo test --release -p gpu-hal \
  --features reference --lib recorded_case_matches_devices -- --ignored --nocapture
OBELISK_GS_CASE="$work/case" cargo test --release --locked -p gpu-hal \
  --features reference --lib recorded_scanouts_match_devices -- --ignored --nocapture
OBELISK_GS_CASE="$work/case" OBELISK_GS_REPEAT=5 cargo test --release \
  -p gpu-hal --features reference --lib recorded_case_gpu_time -- --ignored --nocapture
```

`recorded_case_matches_devices` replays the capture on the CPU and on each
device, with 256 and with 64 draw lanes. It submits the batch at each
recorded scanout, as the probe does. If the final GS memory differs, it
bisects to the first entry with a different result. It then prints that
draw's records, registers, vertices and changed words. A race can pass
once, so `OBELISK_GS_REPEAT` reruns the whole GPU replay.

`recorded_scanouts_match_devices` compares each visible picture and
all 4 MiB of GS memory against the CPU at every recorded scanout.
It catches transient differences even when the final memory matches.
This waits for the GPU each time. Use it for correctness checks only.

The devices are Metal on macOS and, with the `vulkan` feature, every
Vulkan device behind the loader that `OBELISK_VULKAN_LIBRARY` names. The
other GS tests that need a device use the same list.

`recorded_case_gpu_time` runs on macOS. It reports the CPU replay time and,
for each Metal replay, wall time and summed device time. It fails if the
final memory differs. Use it to compare shader changes on identical input.
A mostly idle GPU lowers its clock, so device times of short replays can
double between runs. Compare them only with a fixed workload beside
them. Keep captures outside the repository: they contain guest data.

### Input, snapshots and comparisons

| Environment variable | Effect |
|---|---|
| `OBELISK_PS2_BENCH` | Time fields, mix audio and scan out the software picture into reusable buffers |
| `OBELISK_PS2_FIELD_HASHES` | With BENCH, write individual field numbers, rates, counts and video/audio fingerprints to stderr |
| `OBELISK_PS2_SERIAL` | Run GS commands on the caller instead of the disc graphics worker |
| `OBELISK_PS2_STICKS` | `FIELD:RXRYLXLY,...` in hex bytes. `1200:80808000,1240:80808080` holds the left stick up for 40 fields. |
| `OBELISK_PS2_PAD2` | `FIELD:BUTTONS,...` for a second DualShock. `0:0` connects it idle. |
| `OBELISK_PS2_STICKS2` | Second port stick script. Either second-port script connects that port. |
| `OBELISK_PS2_PAD3` through `OBELISK_PS2_PAD8` | Optional extra DualShocks. Numbers 3–5 select the other sockets on connector 1 and 6–8 the other sockets on connector 2. Setting any extra script enables that connector's multitap. |
| `OBELISK_PS2_STICKS3` through `OBELISK_PS2_STICKS8` | Analog scripts for the same sockets. Either a button or stick script connects the pad. Use absolute field numbers, including the first field after loading a state. |
| `OBELISK_PS2_CARD_IN` | Import 8 MiB of data for the first memory card at power-on |
| `OBELISK_PS2_CARD_OUT` | Export the first card after the final field. Fails if the path already exists |
| `OBELISK_PS2_SAVE` | `FIELD:PATH` writes a raw machine snapshot before that field runs |
| `OBELISK_PS2_LOAD` | `FIELD:PATH` resumes at the matching field with the same ROM and disc. Restate held buttons and sticks at the resume field. |
| `OBELISK_PS2_EVERY` | `N:DIR` saves `fFIELD.state` and `fFIELD.png` at positive multiples of N after the first replay field. Use N greater than zero. |
| `OBELISK_PS2_DUMP` | `DIR` receives RAM, scratchpad, VU code and data, GS memory and related diagnostic output at the end |
| `OBELISK_PS2_GPU_CASE` | Enable deferred draws without a hardware backend. With DUMP (`ps2-debug`), capture `gs_buffer.bin`, the device buffer before the first pass of the remaining work, and print its passes as `GS pass` lines. Run them and compare the first 4 MiB against `gs_vram.bin`. Omit BENCH because software scanout resolves pending draws. |
| `OBELISK_PS2_METAL` | On macOS (`--features reference`) or iOS, attach the headless Metal GS compute and scanout backend (`GsResidency::OnContextDestroy`) so timed `OBELISK_PS2_BENCH` runs execute draws, uploads and scanout on Metal instead of CPU software replay. `64` runs the draw kernel with 64 lanes, as devices with smaller workgroups do; it also applies to VERIFY_GPU. |
| `OBELISK_PS2_QUEUED` | With METAL and BENCH, leave up to two pictures on the device while the guest runs on, like a frontend that offers Metal V2. The last field also has the time until the device is done. Without FIELD_HASHES, which needs each picture in its own field. |
| `OBELISK_PS2_VERIFY_GPU` | Implies `OBELISK_PS2_METAL` and steps a parallel scalar CPU shadow `Probe` from the same snapshot and input script, failing on the first differing scanout pixel at any field. The error names that pixel and the number of differing pixels. With `ps2-debug` it also lists the differing GS memory words and pages. |
| `OBELISK_PS2_GPU_RECORD` | `DIR` (`ps2-debug`). Record every GS register write, transfer, download and scanout after the snapshot loads, starting from a serialized copy of the GS. Writes `gs_state.bin` and `gs_ops.bin` at the end, or at the first VERIFY_GPU mismatch. With VERIFY_GPU it records the CPU shadow. |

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
