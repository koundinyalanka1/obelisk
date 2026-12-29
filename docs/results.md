# PS2 optimization results

The eight historical sections starting at [GS front end on its own thread](#gs-front-end-on-its-own-thread) describe steps on the way from
[d8458ea](https://github.com/koundinyalanka1/obelisk/commit/d8458ea) to one
commit, newest first. Each was measured before that commit.

## Power-on and hardware checks

Always start a new run from firmware as well as checking saved gameplay.
A state contains the timing history of the build that created it. A shared
state can isolate a code change inside a scene but misses failures in boot,
the movie transition and the first load.

The [intermittent image upload check](#intermittent-image-uploads)
tracks a later correction to the stalled arena seen below. It checks
whether the picture continues to change as well as comparing lockstep
output. The earlier runs remain here to distinguish the two failures
that a saved scene could hide.

### Sharing the GS fragment shader

An optimized draw module had no function calls left. The compiler
inlined separate copies of the shading code for points, ordinary
lines and other primitives. The integer interpolation fallback also
appeared separately for color, texture coordinates and fog.

The shader now finds the covered fragments first and calls the same
shading code for each one. Only ordinary lines can visit the pixel
more than once. They still test every candidate step in order and
use the result of one blend as the destination of the next. Other
primitives take a single pass. Color, fixed texture coordinates and
optional fog share one integer interpolation call. STQ still uses
the separate floating-point path. Signed edge weights, depth tests
and the final rounding rules stay in place.

The comparison used `63fcbe8`, shaderc 2025.2 and the normal `-O`
build. The default workgroup remains 64 lanes, with 256 where supported.

| Draw program | Before | After |
| --- | ---: | ---: |
| Vulkan SPIR-V bytes | 1,090,736 | 367,376 |
| Vulkan SPIR-V instructions | 65,266 | 21,906 |
| SPIR-V bytes before Metal translation | 1,090,768 | 367,408 |
| Translated Metal source bytes | 3,291,657 | 1,010,688 |

The Vulkan module shrank by 66.3% and the Metal source by 69.3%.
These are static counts. A lane can take different branches and
loop counts. Check occupancy and execution time on a physical GPU.

Six pairs of offline builds alternated which revision went first.
Each compiled the draw shader for translation, validated the module
and produced Metal source. All six outputs for each revision were
byte-identical. Median combined tool CPU time was 18.75 s before
and 3.19 s after. The range divided by the median was 75% and 15%
respectively under concurrent work, still above 3% after repeats.
These tools run at build time. The earlier 2.5 s first-launch
measurement covered library and pipeline creation on the device.
That measurement needs repeating with the smaller source.

A regression test queues 84 draws combining points, lines, triangles,
sprites and antialiased edges with flat or interpolated color, three
texture paths and optional fog. A short line blends the same pixel
twice. All GS memory agreed with the scalar renderer. The software
Vulkan tests also reproduced the full GS memory and picture for
each of the six recorded fields per game in the sampler check at
64 and 256 lanes.

In release Libretro tests, each firmware boot matched lockstep for
120 fields, the following field and a replay of that field. The
saved machine payload at field 120 matched byte for byte. Separate
gameplay replays from the two power-on states used both the default
and controlled-destroy Vulkan policies. All four runs matched all
42 pictures and audio blocks and the saved machine payload. The
frontend destroyed and reset the context after the fourth picture.

The `63fcbe8` firmware runs reached 30,838 sector reads in The
Simpsons at field 6,700 and the Robot Wars arena at 9,600.
Both matched their earlier boot pictures and state files. The
40 and 180 field replays matched the current route references
with no irregular PCM block lengths. In the longer runs The
Simpsons changed picture on 164 of 179 transitions, with at most
one repeat, and Robot Wars on all 179. Both missed all 180
deadlines with the concurrent CPU renderer. Those runs bypass the
device shader. The public hardware comparison still matched 76
of 78 programs, with the VU0 transfer and VU1 elementary function
differences unchanged.

### Texture coordinates in the GS draw kernel

The general texture sampler now wraps or clamps each contributing
coordinate once per sample. Bilinear filtering needs at most two U
and two V coordinates. The earlier loop calculated two coordinates
for each of up to four texels. Nearest filtering now takes one trip
through that loop. A bilinear sample on an exact row or column can
also skip its zero-weight neighbors.

If both coordinates on one axis map to the same texel, their weights
sum to 16. The shader gives the first coordinate that full weight
before multiplying by the weight on the other axis. It still sums
the integer products before shifting by eight. This keeps rounding,
palette lookup, texture page versions and guest timing unchanged.

Two diagnostic builds counted calls with shader atomics, starting
from `45a6d15`. Each replay used the same six recorded gameplay fields
from a firmware boot. These are totals for one run. The 64 and 256
lane results agreed.

| Scene and first field | Samples | Axis calculations before | After | Loop iterations before | After | Texture word reads in either build |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| The Simpsons, 6,960 | 8,306,752 | 62,865,714 | 32,316,513 | 33,227,008 | 31,432,857 | 58,091,658 |
| Robot Wars, 9,600 | 4,150,881 | 19,984,816 | 12,276,940 | 16,603,524 | 9,992,408 | 17,188,493 |

The number of axis calculations fell by 48.6% and 38.6%. The scenes
had no coincident taps to fold. The count of word reads includes
palette entries. These are source-level counts. Compiler optimization,
lane divergence and cache reuse affect the work on a GPU.

A separate test draws sprites across both edges of an eight-texel
texture. It covers all 16 pairs of axis modes and all 256 pairs of
fractional offsets. For 4,096 bilinear samples the word count fell
from 15,376 to 9,409. The 4,096 nearest samples read one word each
in both builds. The test compares all of GS memory with the scalar
renderer.

With counters removed, software Vulkan matched the scalar picture
and all 4 MiB of GS memory at every recorded field for both games
at both workgroup sizes. The Vulkan draw module grew from 1,083,320
to 1,090,736 bytes with the same compiler. Check completed field
times, pipeline creation and GPU execution on hardware before
drawing a conclusion about speed.

The release Libretro core also ran the first 40 gameplay fields
through a Vulkan frontend, saved the machine, ran the next field and
repeated it after loading. With the default context policy all 42
pictures and PCM blocks per game matched the lockstep probe, including
the repeated field. The saved machine payload matched byte for byte.
The input came from the replay routes. This checks the frontend
callbacks without measuring delivery to a physical display or speaker.

### EE breakpoint register transfers

Both firmware routes access COP0 register 24. The interpreter previously
used the same word for every selector. A write to the data value mask
could replace the instruction address and the breakpoint control word.

The [PS2SDK breakpoint API](https://github.com/ps2dev/ps2sdk/blob/master/ee/debug/include/hwbp.h)
exposes seven separate registers. Assembling the corresponding EE
transfer instructions gives these selectors.

| Selector | Register | Contents |
| ---: | --- | --- |
| 0 | BPC | Breakpoint control |
| 2, 3 | IAB, IABM | Instruction address and mask |
| 4, 5 | DAB, DABM | Data address and mask |
| 6, 7 | DVB, DVBM | Data value and mask |

An independent PS2SDK program saved all seven words, disabled
breakpoints, wrote distinct values, read them back and restored the
original words. It observed aliasing before the change and passed
afterwards. This checks the register transfers in the emulator.
The program has no console reference. Exact write masks, comparison,
trigger signals and breakpoint exceptions still need hardware tests.
The probe continues to report access to BPC.

The existing COP0 state record keeps BPC in place. Bit 2 of its flags
byte marks six optional words after the performance counters. If the
bit is absent the loader clears all six, including when restoring over
a running core. The extra 24 bytes appear only for nonzero contents.
An older reader cannot load that extension.

The public comparison matched 76 of 78 programs with the same output
as `d272c9b`. The remaining differences concern VU0 control registers
19 and 24 and VU1 elementary functions. The VU0 controls belong to
COP2 and are separate from the EE debug bank.

### Shared multipliers in the vector units

In a VU multiply, multiply-add or multiply-subtract, the second
operand can be a single vector component or the scalar register
I or Q. The portable interpreter now exposes all four lanes to
the compiler together. The NEON path flushes the scalar to signed
zero when its exponent is zero, then widens one pair for both
halves of the vector. Addition and subtraction still align each
lane separately. The outer product uses different multipliers.
The scalar fallback, write mask, flag visibility and issue timing
are unchanged.

A VU1 test ran four groups of four arithmetic pairs, an end pair
and a delay slot. The matrix group used MULAx, MADDAy, MADDAz and
MADDw. The partial version used masks 12, 8, 14 and 10. The table
shows approximate instructions per 18-pair program relative to
`e9e85b6`. The controls use distinct multipliers or only additions
and subtractions.

| Program | x86-64 before | x86-64 after | ARM64 before | ARM64 after |
| --- | ---: | ---: | ---: | ---: |
| Matrix | 4,288 | 3,882 | 1,773 | 1,757 |
| Partial masks | 4,200 | 3,874 | 1,773 | 1,757 |
| I and Q | 4,243 | 3,841 | 1,765 | 1,749 |
| Vector | 4,313 | 3,974 | 1,757 | 1,757 |
| Add and subtract | 4,406 | 4,406 | 1,853 | 1,853 |

Cachegrind measured the increase from 1,000 to 6,000 runs on
x86-64. ARM64 counts use QEMU execution traces from 100 and 1,100
runs. Both exclude fixed startup costs by subtraction. In the first
three programs the number of ARM64 widening conversions fell from
88 to 72. Keeping the scalar in vector registers during the initial
flush added masking work that outweighed the saved instructions.
Flushing one word before duplication removed that overhead.

Cachegrind also measured the first four fields of each saved game
with the CPU renderer on the emulation thread. The arithmetic counts
combine the interpreter functions and the separate calculation helper
that the compiler previously emitted. Totals include startup and state
loading. The picture and audio hashes agreed for each pair.

| Scene | Arithmetic instructions before | After | Reduction | Whole probe reduction |
| --- | ---: | ---: | ---: | ---: |
| The Simpsons | 1,010,470,455 | 939,708,625 | 7.00% | 0.64% |
| Robot Wars | 946,379,518 | 895,493,932 | 5.38% | 0.48% |

Separately, the ARM64 interpreter under QEMU matched the previous
x86-64 lockstep build for 41 fields from each scene. All field
hashes, the final picture and the saved bytes matched. The Simpsons
produced 32,832 stereo frames and Robot Wars produced 39,360.
Playback through a physical audio device remains untested.

The release CPU renderer replayed 40 fields per run, alternating
build order on the same saved scene. The initial series overlapped
other builds and varied by more than 50%. The table gives the repeat
series with compilation idle. Rates and P95 times are medians across
runs. Spread is the fastest rate divided by the slowest, minus one.

| Scene | Build | Runs | Fields/s | P95 ms | Spread | Late fields |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| The Simpsons | Before | 6 | 5.430 | 254.050 | 18.7% | 240/240 |
| The Simpsons | After | 6 | 5.805 | 229.565 | 18.1% | 240/240 |
| Robot Wars | Before | 6 | 6.145 | 204.940 | 7.9% | 240/240 |
| Robot Wars | After | 6 | 6.340 | 182.730 | 5.7% | 240/240 |

The picture and PCM hashes agreed across both builds in every run.
Fresh firmware boots of `d272c9b` matched the previous pictures and
states at field 6,700 and the two gameplay starts. The Simpsons
had read 30,838 sectors by field 6,700 and reached the garden by
field 6,960. Robot Wars reached the arena by field 9,600. Both matched the [40- and 180-field
references](#power-on-checks-after-the-serial-changes) and the
41-field lockstep checks, including the saved state.

The counts show a reduction in interpreter work. The spread prevents
a reliable estimate of the change in gameplay speed. A field deadline
also depends on GPU work, synchronization and frontend delivery.
Measure those on the target devices.

### IOP cache control and boot ROM

A 29-bit physical mask sent reads of `0xfffe0130` to a word of ROM0
and discarded writes. The native IOP cache flush sequence saves this
configuration word, changes it and restores it. The bus now decodes
the KSEG2 register before resolving ordinary ROM aliases. Fetches
cannot execute the configuration as code. Byte enables apply to writes
and reset clears the word.

[PS2tek](https://psi-rockin.github.io/ps2tek/) describes the IOP
address space. The [PS2SDK LOADCORE implementation](https://github.com/ps2dev/ps2sdk/blob/master/iop/system/loadcore/src/loadcore.c)
identifies the word used during a cache flush. The fixed zero bits
6 and 10 follow the [R3000A BIU description](https://psx-spx.consoledev.net/memorycontrol/).
This bit mask needs confirmation on the PS2. Both private game boots
access the word. The probe reports `IOP-cache-behavior` once because
cache tags, invalidation, refills and cache miss timing remain open.

A separate IOP guest program saved the configuration, wrote and read
back `0x1e988` and `0x1e98a`, then restored the original word. It also
checked the uncached ROM alias before and after the writes. The
readback failed before the fix and passed after it. This program
tests emulator behavior and has no captured console reference.
Two Rust regressions cover address decoding, lane writes, reset and
save states. A nonzero configuration adds a four-byte suffix after
the serial registers. An older snapshot clears the configuration.
Truncation within the word or a set hardwired bit rejects the state.

### Packed display reads

A display with two enabled circuits can still have a single source.
When both DISPFB descriptors are identical and SLBG has not replaced
the second input with the background, the RGB values agree for every
alpha. A host-only display plan selects that source. It also removes
unused inputs at fixed alpha endpoints and when a PSMCT24 first
source supplies zero alpha. The guest registers and feedback path
are unchanged.

In PSMCT16 and PSMCT16S, pixels eight columns apart in the same
16-pixel block occupy the two halves of one word. With aligned origins
and no filter or scaling, each compute invocation can use both halves.
The two recorded scenes exercise different cases. In The Simpsons
both circuits pointed at the same source. In Robot Wars the second
origin was one row lower. Across two output pixels the shader now
requests one word in the first case and two in the second, down from
four. These are source-level requests. Caching, compiler optimizations
and actual bus traffic require separate measurements. The fragment
path keeps its one-pixel mapping.

The CPU processes complete aligned rows in groups of 16 and blends
three independent channels with integer division by 255. Separate
tests compare all 256 alpha values over all pairs of five-bit channel
values and check odd heights, both field parities, VRAM wrap and
background mixing. A software Vulkan run matched the CPU across 240
display cases. For six recorded fields of each scene, both 64- and
256-lane draw variants matched every picture and the complete 4 MiB
of GS memory. Validation reported no errors. Both Metal shader variants
translated for the two Apple targets. Metal execution remains untested
for this change.

The isolated CPU test filled a 640-wide PSMCT16 surface with the low
16 bits of `101*x + 17*y + 7*x*y`. The identical and single-source
pictures were 448 lines high. The two-row cases used 512 lines with
the second origin one line below the first. Fixed alpha was 128
unless otherwise indicated. Each time is the median of six alternating
runs of 100 scanouts after 12 warmups, repeated without competing jobs
after the first series exceeded 3% spread. Output digests agreed.
The time spread still exceeded 3%. Cachegrind counted x86-64
instructions per picture by subtracting a one-picture run from a
six-picture run with the same warmup and dividing by five.

| Display | Before, ms | After, ms | Before, instructions | After, instructions |
|---|---:|---:|---:|---:|
| Identical circuits | 6.700 | 0.232 | 76,286,699 | 2,094,883 |
| Two rows | 7.304 | 1.311 | 87,184,747 | 10,852,868 |
| One circuit | 0.739 | 0.207 | 8,049,138 | 2,094,899 |
| Two rows, alpha 71 | 8.040 | 1.351 | 87,184,755 | 10,852,868 |
| Two rows, pixel alpha | 7.238 | 1.462 | 87,184,743 | 11,856,377 |

The whole-game CPU comparison used the same power-on states from
`4c6a25b`, input sequences and firmware for both builds. Each pair
reversed the order of the previous pair. The table shows medians of
40-field runs. Each P95 is the median of the runs' P95 values.
Spread is the maximum field rate divided by the minimum, minus one.

| Scene | Build | Runs | Fields/s | P95, ms | Spread | Late fields |
|---|---|---:|---:|---:|---:|---:|
| The Simpsons | Before | 6 | 3.895 | 305.46 | 12.7% | 240 / 240 |
| The Simpsons | After | 6 | 3.905 | 303.76 | 20.4% | 240 / 240 |
| Robot Wars | Before | 6 | 4.315 | 263.18 | 9.2% | 240 / 240 |
| Robot Wars | After | 6 | 4.425 | 251.51 | 13.5% | 240 / 240 |

All runs matched the recorded picture and stereo PCM digests.
The output counts were 32,032 and 38,400 stereo frames per run,
respectively. There were no irregular sample counts. No physical
audio sink was measured. Field rates varied too much to attribute a
whole-game speed change to the display code. The CPU tests missed
every field deadline. Device execution, delivery latency and playback
still need to be measured.

For the display change, both power-on routes matched the prior
build's pictures and states byte for byte. The Simpsons recorded
30,838 sector reads at field 6,700. Replays at 40 and 180 fields
matched both digests. The 41-field checks also matched lockstep
and the state after 40 fields. A separate emulated ARM64 Linux build
matched the x86-64 lockstep picture, sound and final state for both
scenes. The public test suite retained the same 76 of 78 matches.

### Vector instructions near the end of a grant

A decoded group has a minimum cycle count. The vector interpreter
used to rotate the pending writes and flag pipeline, copy the flags
and set up division deadlines before deciding whether the first
group could run. If the current microprogram still matches the
cache and the group cannot fit, the interpreter now goes straight
to the existing single-pair path. It still issues the pair or
spends its stall cycle. A program upload forces the usual check
of the cached instructions.

A separate boundary error let a budget of 4,294,967,295 match the
sentinel for a group that cannot issue. In a two-pair test the
old interpreter charged the entire budget without issuing the
end instruction or its delay slot. A group now gets at most the
largest signed 32-bit deadline. The test takes two cycles and the
delay slot writes 42 on both first use and reuse. A second test
compares short grants, dependent writes and flag readers with
the single-cycle interpreter. Neither test requires a game.

In two 40-field replays, counters on the old path recorded
how often the first group was already known to exceed the
remaining budget. The counters also checked that each such
call actually returned zero cycles.

| Scene | Unit | Calls | Known too long | Of those, nonzero returns |
|---|---|---:|---:|---:|
| The Simpsons | VU0 | 280,362 | 235,128 | 0 |
| The Simpsons | VU1 | 1,400,010 | 232,160 | 0 |
| Robot Wars | VU1 | 1,449,664 | 154,604 | 0 |

The following isolated program has 16 independent vector additions,
an end instruction and a delay slot. Cachegrind counted host
instructions in optimized x86-64 builds. Each cell uses the
difference between 6,000 and 1,000 executions after warmup,
divided by 5,000 and rounded to the nearest instruction.

| Cycles allowed per call | Before | After |
|---:|---:|---:|
| 1 | 8,956 | 6,769 |
| 2 | 8,481 | 6,489 |
| 4 | 7,839 | 6,082 |
| 8 | 6,755 | 5,603 |
| 16 | 4,659 | 4,573 |
| 32 | 4,515 | 4,525 |

The 32-cycle case fits the whole program and pays for an extra
check. Two sets of six alternating pairs had more than 3% spread
even with a separate logical CPU. These counts establish how
much work changed in the isolated program. They do not establish
a change in field rate or predict ARM performance.

### Serial transfers and the start command

The old input/output processor (IOP) exchanged bytes with a
controller or card as soon as a transmit descriptor filled. A
write to a synthetic card changed its first byte from 83 to 172
even though software had never issued START. A reset at that
point could not cancel the write. Filling all 16 descriptors
before START also wrapped the cursor back to the first slot.
The controller waited for a seventeenth command and lost the
completion interrupt.

The serial controller (SIO2) now buffers outgoing data. START
allows it to execute complete descriptors, including when START
precedes the last DMA word. It checks the command length before
looking at card parameters. Transfer completion and error flags
have separate enables and write-one-to-clear bits. Restoring an
old snapshot clears the new latches. New snapshots can append
37 bytes for eight port controls, interrupt flags and FIFO errors.

An initial version deferred the exchanges but still accepted too
much data. A trace of the firmware reading a card showed seven
transfers with 543 payload bytes queued before START. The public
[PS2SDK register descriptions](https://github.com/ps2dev/ps2sdk/blob/88b94d2e9f33ac94eaa78cff827dcd7b7502bb8c/iop/sio/mx4sio_bd/src/sio2regs.h)
give a capacity of 256 bytes per direction. A separate four-block
test advanced the DMA address by 576 bytes while that queue should
have blocked after 264 bytes, including ten bytes of padding.
With the capacity check, the sender stops at 264. As the receiver
drains, the two channels finish all four blocks with the expected
data, checksums and padding.

Seven new tests cover cancellation, full queues, interrupt masking,
partial register writes, state restoration, programmed I/O and
DMA. One uses 96 queues with independent command and reply lengths,
different START positions and intermittent reads. The card import,
snapshot pairing and output protection checks passed.

A PS2SDK module launched through firmware set a known card
terminator, then queried it using every queue length from one
to 16. It checked both FIFO counts, every reply, the START bit
and interrupt acknowledgment. The previous core failed. The
updated release probe passed all 16 cases. The first version
of the test had assumed the power-on terminator would survive
firmware startup. A command trace showed the firmware changing
it, so the test now selects the value before the first query.

Twenty-five fields of Robot Wars from the earlier one-pad save
were repeated with the second port empty and with a neutral
controller newly connected. All controller requests and replies,
picture hashes and audio hashes matched the earlier release in
each configuration. No Start button press appeared in the pad
polls. The latter run still had 15 constant audio buffers. This
change does not establish the cause of the pause.

#### Saving and loading through firmware

Robot Wars created a profile on a formatted card with both
controller ports connected. The file count went from two to
18. Walking the final allocation chains found 284 clusters
and no shared or out-of-range cluster. The card changed by
273,271 bytes. Across the save the game issued 33,640 data
writes to 610 distinct pages, including repeated writes to
the backup area. Every write had the expected terminator.

Two independent starts agreed on machine state and picture at
ten points through field 6,000, with the card stored separately
in one run. Lockstep starting before the profile was created
at field 4,200 matched the mid-save and post-save pictures and
snapshots at fields 4,800 and 5,400. It also produced exactly
the same card.

The next boot used only the saved card, with no machine snapshot.
The game listed the profile and confirmed a successful load after
selection. All 16 new file contents were intact. One pre-existing
system file changed during boot. From the login screen the normal
and lockstep runs agreed on 321 picture and sound fingerprints,
990 exchanges, the final picture, machine state and card. That
sequence issued 220 card data reads and no card data writes.
This checks one profile on one card. It does not test a second
card, interruption of a write or the lifespan of a physical card.

#### Connecting a second controller

The arena was reached both with one pad and with two pads
connected from power-on. Each starting state was replayed with
either one or two neutral controllers. All four 26-field checks
matched lockstep on picture and sound for each field, controller
traffic and saved state after 25 fields.

| Controllers at boot | Controllers at replay | Picture changes out of 25 | Constant audio buffers |
|---:|---:|---:|---:|
| 1 | 1 | 25 | 0 |
| 1 | 2 | 15 | 16 |
| 2 | 2 | 25 | 0 |
| 2 | 1 | 25 | 0 |

Attaching the second controller during play brought up the pause
menu. The longest constant output lasted 10,826 stereo frames.
Two controllers present throughout did not cause the same pause
in this window. This does not establish how a console reacts or
whether two players can finish a match.

#### Power-on checks after the serial changes

Both previous CPU references changed at 40 and 180 fields.
The Simpsons passed 30,838 sector reads at field 6,700 and
reached the garden. Robot Wars reached the arena with the
robots in different positions. The firmware boots that
produced these references used the CPU renderer at `cf56c7c`.

| Scene | Fields | Video | Audio | Picture changes | Stereo frames |
|---|---:|---|---|---:|---:|
| The Simpsons | 40 | `b7fe162a9031ec80` | `6d54d69e80078dcb` | 38 | 32,032 |
| The Simpsons | 180 | `57da4baadb76ee70` | `0b704b9f457fbb32` | 164 | 144,144 |
| Robot Wars | 40 | `ab6ec95b6f02dfe1` | `0699587070f1a024` | 39 | 38,400 |
| Robot Wars | 180 | `3de9cddfb5fa6675` | `e1b1c0bc15b67357` | 179 | 172,800 |

Neither 180-field run produced a constant audio buffer or a
field with the wrong sample count. The longest repeated picture
lasted one transition. Both runs missed all 180 deadlines under
concurrent CPU load. Host playback was not measured.

To isolate a timing change, both versions ran in lockstep
from a common pre-save state at field 4,200. This comparison
omitted the new 37-byte serial register extension on both sides.
In both runs the first card write came in field 4,505. The last
write moved from 4,795 to 4,806. Audio first differed at 4,796
and picture at 4,797. The file contents agreed. Six timestamp
bytes in directory entries differed by one second. With the new
code the run without the extension matched the original run
with it on all 701 fields and on the saved card. The comparison
isolates an earlier change in the Robot Wars route. It does
not show which field a console would finish saving on.

The normal and lockstep paths agreed over the first 41 fields
of both scenes, including saved state after 40. In separate
180-field runs the previous and updated vector interpreters
matched lockstep on every video and audio hash, the picture
at the end and the state saved before the last field. All 19
vector tests selected under `vu::tests` also passed under ARM64
emulation. The other six disc routes still need a fresh check.

### Detecting constant audio during gameplay

Counting zero samples misses an output that holds a nonzero
value. The replay probe now tracks the longest run of identical
stereo pairs across field boundaries and counts entire nonempty
buffers with one repeated pair. A change on either channel
ends the run. This is a measurement of the generated PCM.
Neither counter detects whether the host audio device ran dry.

During an input test in Robot Wars, 95,997 of the first 96,000
stereo frames were nonzero. The longest run of zeros was just
one frame. Yet 82 of the 100 buffers had a constant value of
685 on both channels. The longest uninterrupted run was 36,604
stereo frames, or 763 ms at 48 kHz. The new counters agreed with
a separate trace of each buffer's minimum, maximum and number of
sample changes. The 100 picture and audio fingerprints matched
the previous probe.

The test started from field 9,600 with one controller already
connected. A second controller was attached at the first
replayed field. The screen showed the pause menu, and the game
later returned to the arena. The following checks repeated
the first 25 fields from that same save. Randomized inputs
used seed 3817. Neutral means no buttons and centered sticks.

| First controller | Second controller | Constant buffers | Picture changes out of 24 |
|---|---|---:|---:|
| Randomized | Absent | 0 | 24 |
| Neutral | Neutral | 15 | 14 |
| Neutral | Randomized | 15 | 14 |
| Randomized | Neutral | 15 | 14 |
| Gameplay route | Neutral | 15 | 14 |

The controller connection reproduced the pause without a Start
press. This tests a connection during play, not a match with
two active players. A console comparison is needed to establish
the expected response. Do not suppress controller events or
alter the mixer based on this observation.

#### Longer controller and save tests

With the updated GS, each firmware-derived gameplay state ran
for 1,241 fields using inputs on both ports with seed 3817.
The test saved after 1,200 fields, continued to the end, then
reloaded the intermediate save in lockstep. It restored the
buttons and axes held at that field before applying later events.

| Scene | Field range, inclusive | Picture changes out of 1,240 | Stereo frames | Reload field | Compared state |
|---|---|---:|---:|---:|---:|
| The Simpsons | 6,960–8,200 | 1,138 | 993,792 | 8,160 | 8,200 |
| Robot Wars | 9,600–10,840 | 1,230 | 1,191,360 | 10,800 | 10,840 |

The last 41 field fingerprints, final picture and serialized
machine state matched in both games. The state precedes the
last field, so the test also checked output after the save.
The Simpsons showed movement across the lawn. Robot Wars
returned to the arena after the pause. There were no irregular
sample counts. All 2,482 fields missed their deadlines with
other work running. These tests do not measure device speed.

The ordinary 180-field input routes had no constant buffers.
Both had a longest unchanged run of two stereo frames. The new
probe retained the 40- and 180-field digests in both games,
and matched lockstep on 41 fields and the ending state at both
starts. A targeted test changes one channel at a time, carries
a nonzero run across two rates and distinguishes a silent buffer
from an empty one.

A separate 1,241-field Robot Wars run applied the same first-port
sequence without adding a second pad. All 1,240 picture transitions
changed. The probe counted 1,191,360 stereo frames in regular
buffers, no constant fields and a longest constant run of 29
frames (0.60 ms). It reached field 10,840, missed every deadline
on this run and matched the last 41 fields and ending state after
a lockstep reload from field 10,800.

The optional VU1 worker also ran a separate two-controller check
with seed 5271. It matched lockstep on all 121 video and audio
fields in each game and on the states at 7,080 and 9,720.
The Simpsons had no constant buffers. Robot Wars had 68 and its
longest constant run spanned 56,489 stereo frames. The same
counts occurred in lockstep with the worker off. This checks
the worker's output, without establishing a speed difference.

#### Release core callbacks

A separate frontend used the default release library with
read-only Libretro file callbacks for the discs and firmware.
It wrapped the machine data from the new power-on checkpoints
in the frontend's state format and sent the gameplay buttons
and analog axes through the input callbacks. Each run covered
41 fields including the field immediately after a save. The
frontend checked one input poll and one picture per field and
collected every stereo sample delivered by the core.

All 82 picture and audio hashes, pixel counts and sample counts
matched the standalone lockstep replays. Reloading the frontend
save at 7,000 or 9,640 and running that field again reproduced
the same output. The frontend accepted every sample immediately.
This exercises the callback boundary without a speaker, a host
playback queue or a hardware presentation surface.

### Page checks during GS transfers

Sampling 40 CPU-rendered fields of Robot Wars attributed 518 of
3,338 samples on background threads to calculating the page range
of an image transfer. A separate metrics run counted 31,769,408
IMAGE words in those fields, compared with 6,942,840 in The Simpsons.
These counts include repeated writes to the same addresses.

Without a device backend or a queued operation there can be no
conflict. The first IMAGE word remembers that decision for the
rest of the upload. A draw or change to a transfer register
invalidates it. With a device attached, an empty queue can still
leave newer data on the GPU, so the page checks still run.
Where adjacent rows of pages touch or overlap, the shared page
tracker now marks the continuous range in one operation. It
preserves gaps between separate rows and handles VRAM wrap.

A regression test starts an upload, draws a sprite across it,
then finishes the upload without restarting it. It checks the
cached decision, the pending draw and the final values of the
overlapping pixels. The page test compares 9,600 combinations of
format, alignment, stride, width and height with row-wise marking.

Six alternating pairs used the same release settings and public
GS upload interface. Each pass uploaded about 2.1 million 64-bit
words per format with no pending work. Each pair ended with the
same checksum over all 4 MiB of local memory for each format.

| Format | Size | Earlier ns/word | Updated ns/word | Pairs using less CPU time |
|---|---|---:|---:|---:|
| PSMCT32 | 512 × 512 | 117.91 | 28.49 | 6/6 |
| PSMCT24 | 64 × 16 | 96.42 | 64.19 | 6/6 |
| PSMT8 | 256 × 256 | 82.55 | 35.25 | 6/6 |
| PSMT4 | 128 × 128 | 76.44 | 33.93 | 6/6 |

Times are medians of thread CPU time with other tests running.
All sample spreads exceeded 3%. The isolated direction was
consistent, but the size of the gain is uncertain. These runs
exclude device uploads, drawing, presentation and audio playback.

The Vulkan test ran 600 pseudorandom transfers per draw kernel
size (64 and 256 lanes) with validation enabled. It interrupted
uploads with draws or checkpoints, periodically compared all of
local memory with the scalar path and required more than 400
queued transfers per size. Both sizes passed on software Vulkan.
Display feedback followed by texture sampling and replay passed
as well. No validation errors were reported. These are correctness
checks only.

#### Gameplay through the Vulkan renderer

Two six-field GS command streams started at the older gameplay
checkpoints. The Simpsons produced 2,587,199 entries starting at
field 6,960 and Robot Wars produced 5,383,546 starting at 9,600.
All 12 field digests for video and PCM agreed with lockstep before
the device comparison. The [scanout replay](README.md#replay-a-gs-capture)
then compared each visible picture and the entire 4 MiB of GS
memory at every scanout against the software renderer. All 24
comparisons matched across 64 and 256 lanes under software Vulkan
with validation enabled. This exercises the GS separately from
guest execution and frontend presentation.

The updated renderer matched the same 76 of 78 public hardware
programs, including all 11 DMA tests. It type-checked with all
features in release mode for ARM64 macOS, iOS and Android.

#### Input response

Two replays from each updated bus checkpoint compared a neutral
controller with the scripted buttons and stick positions. The
scripted run used the updated GS and matched the earlier renderer
on every field's video and PCM. Both runs used the same firmware
and the same first gameplay field.

| Scene | Fields | Video fields changed by input | Audio fields changed by input | First video difference |
|---|---:|---:|---:|---:|
| The Simpsons | 41 | 39 | 40 | 6,962 |
| Robot Wars | 41 | 37 | 38 | 9,604 |

This checks that the games react to input. It does not verify
every control mapping or a physical controller.

The Robot Wars checkpoint came from a separate firmware boot of
`9f41aed`. It reached the arena with 55,268 sector reads. Its field
9,600 picture matched `911e124`, and all 42,029,022 bytes of the
older save preceded the additional 74 bytes. It matched lockstep
through field 9,640, including the saved state. The 40- and
180-field replays retained the current video and audio digests.

A separate replay used seed 3817 for buttons and analog sticks
on both ports, starting from the two `9f41aed` gameplay checkpoints.
Each scene matched lockstep on 193 field hashes, including the
extra field at the save boundary. Both ending states matched byte
for byte at fields 7,152 and 9,792 respectively. Exercising two
ports is not evidence that a second player joined either game.

#### Alternating CPU measurements

The comparison used 40 fields at a time, beginning at 6,960 and
9,600. Each scene used one `911e124` checkpoint, the same medium,
firmware and controller input across all builds. Each round ran
`911e124`, the updated bus and interpreter at `9f41aed`, the updated
GS on top of that, and the same final binary with the GS worker
disabled. All used the release probe with `reference,ps2-debug`
and CPU rendering. Builds were idle and the timing processes used
a separate set of CPU cores from the ongoing power-on checks.

Rates and per-run P95 times below are medians. Spread is the
highest field rate divided by the lowest, minus one. Late counts
include every measured field in those rounds.

| Game | Version | Runs | Fields/s | P95 ms | Late / total | Spread |
|---|---|---:|---:|---:|---:|---:|
| The Simpsons | Initial | 6 | 4.29 | 345.52 | 240 / 240 | 43.6% |
| The Simpsons | Bus changes | 6 | 4.51 | 307.40 | 240 / 240 | 20.6% |
| The Simpsons | Bus and GS changes | 6 | 3.82 | 426.47 | 240 / 240 | 62.4% |
| The Simpsons | Bus and GS, inline | 6 | 3.20 | 433.62 | 240 / 240 | 76.0% |
| Robot Wars | Initial | 6 | 3.66 | 443.20 | 240 / 240 | 34.3% |
| Robot Wars | Bus changes | 6 | 3.86 | 313.20 | 240 / 240 | 101.6% |
| Robot Wars | Bus and GS changes | 6 | 4.51 | 370.09 | 240 / 240 | 79.0% |
| Robot Wars | Bus and GS, inline | 6 | 3.11 | 465.86 | 240 / 240 | 76.2% |

The worker had the higher field rate in 10 of 12 comparisons
with inline rendering. Every run exceeded the 3% spread threshold.
Keep the GPU worker decision open for a comparison of completed
pictures on device hardware.

The initial four-way run raised a concern about The Simpsons. It
ran slower after the page change in five rounds out of six. A
second comparison gave the two renderer builds the same pair of
CPU cores and reversed the order between rounds. It kept all six
pairs for both scenes. The last column is the median of the six
individual changes in field rate.

| Scene | Before fields/s | After fields/s | Before / after P95 ms | Before / after spread | Faster pairs | Paired change |
|---|---:|---:|---:|---:|---:|---:|
| The Simpsons | 4.520 | 4.405 | 291.04 / 315.99 | 122.4% / 37.8% | 2/6 | −0.8% |
| Robot Wars | 4.410 | 5.165 | 282.24 / 256.45 | 11.5% / 19.4% | 6/6 | +19.7% |

Robot Wars sent over four times as many IMAGE words. Its repeat
pairs consistently favored the new renderer, but neither scene
met the stability criterion. The Simpsons still needs a check
for a small regression on the target hardware. All 2,880 timed
fields across both comparisons missed their deadlines. Each
scene retained its picture and PCM fingerprints, audio counts
and peak throughout. Every buffer had the expected sample count.
This does not test playback underruns.

Separate CPU profiles help explain why the effect can differ by
scene. Before the change, transfer preparation and page calculation
accounted for 609 of 3,338 background samples in Robot Wars (18.2%)
and 55 of 2,922 in The Simpsons (1.9%). With the change, the
compiler no longer emitted a separate page-calculation function.
The preparation function accounted for 21 of 1,815 and 4 of 2,467
samples respectively. Inlining can shift where samples land. The
largest remaining background cost in both profiles was software
primitive drawing. The main thread still spent time issuing VU1
instructions and servicing DMA. Repeat with GPU rendering before
prioritizing further work on the software rasterizer.

#### Power-on checks after the GS change

The updated GS and `9f41aed` produced identical checkpoint pictures
and saved bytes at fields 6,700 and 6,960 in The Simpsons and
at 9,600 in Robot Wars. The first route again reached 30,838
sector reads at field 6,700. Each fresh state matched lockstep
on 41 video and audio fields and the saved bytes after 40.
The current 40- and 180-field digests matched in both scenes.

| Scene | Picture changes in 179 transitions | Stereo frames in 180 fields | Frames per buffer | Late fields |
|---|---:|---:|---:|---:|
| The Simpsons | 164 | 144,144 | 800–801 | 180 |
| Robot Wars | 179 | 172,800 | 960 | 180 |

These two firmware boots do not cover other discs or later
levels. Measure completed Metal and Vulkan pictures and audio
delivery on physical devices before drawing platform conclusions.

### IOP subsystem bus configuration

Both firmware boots accessed the SSBUS controller during startup.
Previously its two banks read zero and discarded writes. The IOP
now stores 18 words at `1f801000–1f801020` and `1f801400–1f801420`.
The layout follows the base and delay register addresses used by
[PS2SDK SSBUSC](https://github.com/ps2dev/ps2sdk/tree/88b94d2/iop/system/ssbusc)
and the configuration operations in
[PS2tek](https://psi-rockin.github.io/ps2tek/#biosiopssbusc).

Byte enables preserve the untouched lanes. The snapshot includes
the banks when configured. Loading a state without them resets
both, even over a running system. Separate tests cover masked
writes, reset and a truncated suffix. The probe still reports
`SSBUS-remap` and `SSBUS-wait-states` because the programmed
addresses and delays do not yet change routing or guest access
time. The reset values and writable bits need console measurements.

An independent PS2SDK IOP module ran through firmware. It saved
the common timing register, replaced just its low nibble with
each of the 16 recovery settings, read each word back and restored
the original value. The baseline failed. The new core read all 16
correctly. This tests register storage within the emulator, not
the electrical timing of a peripheral.

### EE instruction fallback counts in two games

Two 40-field CPU replays compared a metrics build of `911e124`
with one containing the [DMA and interpreter changes](#interior-dma-grants-and-synchronized-stores)
and SSBUS configuration. Both read the same saves from the older
build and used the same inputs. The scalar counter increments
when the scheduler falls back to a single instruction.

| Scene | Earlier scalar steps | Updated scalar steps | Reduction | VIF1 grouped grants | PATH3 grouped grants |
|---|---:|---:|---:|---:|---:|
| The Simpsons | 98,621 | 54,164 | 45.1% | 3,035,534 | 1,672,659 |
| Robot Wars | 13,606 | 7,899 | 41.9% | 3,597,536 | 7,966,827 |

The scheduler grant histograms, DMA totals, grouped grants,
picture and PCM digests agreed in each pair. Neither scene used
VIF0 DMA. The decrease measures how often a synchronized
instruction avoids a second decode. It does not give a field rate.

The hardware output comparison matched 76 of 78 programs, with the
same differences as before on two reserved VU0 controls and 15
of 208 elementary function lines. Release type checks with all
features passed for ARM64 macOS, iOS and Android. They do not
exercise the graphics drivers or audio devices on those platforms.

#### Boot and save compatibility

In independent boots of The Simpsons, the earlier and updated builds
both read 30,838 sectors by field 6,700 and reached the garden at
field 6,960. Both pictures matched, and the complete older state
was a byte-for-byte prefix of the new one at each checkpoint. The
additional 74 bytes contain the preceding display feedback line
and the 18 SSBUS words. The new boot matched lockstep across 41
fields and the save at field 7,000. Its 40- and 180-field video and
PCM digests matched the current references.

The updated build also loaded both older gameplay saves. At the
same inputs it matched lockstep for 41 fields and the final state
in each game. Neither 180-field replay had an irregular PCM buffer.
The Simpsons produced 144,144 stereo frames and Robot Wars produced
172,800. These buffer lengths do not test audio playback on a device.

### Interior DMA grants and synchronized stores

The two vector interfaces and GIF PATH3 can now transfer runs of
quadwords between events. VIF0 only writes a group while VU0 is
idle. A VIF interrupt, partial word, channel completion, pending
launch or competing transfer can shorten or prevent the group.
The final quadword of a DMA payload still uses normal arbitration.
A CPU loop watching the moving addresses or word count still
checks each grant.

For a GIF chain draining an MFIFO, the source range ends at a wrap
or at the producer. The grant after the last available word latches
the empty event. A REF payload can continue reading from outside
the ring while its next tag waits. It reports an empty ring before
grouping and leaves the external data address unwrapped.

The tests inspect three grouped runs. A poll interrupted the first
VIF0 grant. Four more grants crossed the end of vector memory and
the sixth raised the interrupt. PATH3 grouped three grants before
wrap and two before the empty event. An external REF reported the
event on its first grant and grouped four more. They check the
same state against single grants at the tested clock phases.

A store that can start DMA or change the interrupt line must still
synchronize. At a synchronized instruction boundary the interpreter
can now retire one aligned word store and return directly to the
board. This avoids fetching and decoding it again in the scalar
interpreter. The next instruction gets a new deadline. A test
formerly returned zero retired instructions for a write to an
enabled INTC source. It now returns one. Additional checks include
the interrupt mask, DMA start, DMA interrupt mask and a store in a
taken branch's delay slot. The two bus phases agree with lockstep
at four observation points.

A PS2SDK program sent five V4-32 packets containing 4, 8, 16, 32 and
100 vectors. Every packet crossed the end of VU0 data memory.
All four lanes matched in each of the 160 vectors.
The combined development build, including SSBUS configuration,
matched lockstep over 80 fields from a common firmware state.
The video and PCM digests were `73c303d636acc740` and
`097f15f04fdd9b86`, with 64,064 stereo frames. The state at field
714 matched byte for byte. This exercise measures correctness.

#### Automatic mipmap warning during gameplay

A private CPU-rendered Robot Wars boot reached the arena at field
9,600 with 55,268 sector reads. Its 40- and 180-field replays
reported `GS-TEX1-MTBA-layout 0x1344`. This denotes a 16 by 16
PSMT8 base texture. The generated layout currently requires a
width of at least 32. A diagnostic build recorded which levels
were selected for out-of-range automatic layouts at draw and
sample time. This case enabled minification mode 5 and allowed
one smaller level. Both replays selected only level zero for
that layout. The warning stays enabled because a different
view can require a lower level.

The original and instrumented replays agreed on both video and
PCM digests. All 179 picture transitions changed. The longer
replay emitted 172,800 stereo frames, exactly 960 per field.
These concurrent runs do not establish throughput or glitch-free
audio delivery to a device.

### MFIFO address boundaries

A grouped transfer used to treat the highest selected bit of RBSR as
the end of a contiguous range. That works for the usual aligned ring
with consecutive mask bits. It fails if a bit within the range is
cleared by RBSR or forced high by RBOR. With a base of `0x100` and
mask `0x50`, the third VIF1 quadword came from `0x120` instead of
returning to `0x100`. The regression test saw 3 where it expected 1.

The DMA walker now groups only the low consecutive address bits
that can advance freely. It applies the same bound to SPR_FROM
writes, inline reads, VIF1 prediction and the memory protected
during an EE burst. Only the drain stops at the producer address.
A second case forces bit 5 high, taking the next read after
`0x130` to `0x160`. The tests check the data in VU memory, memory
guards for both directions, the predicted bytes and whole state
against individual grants. These cases test consistency with the
core's per-grant address rule. The behavior of nonstandard masks
on physical hardware still needs a measurement.

With this change the [public suite](README.md#ps2-compatibility-checks)
at revision `97469ff` matched 76 of 78 programs, including all 11
under `dma/`. It booted from firmware once, then restored from before
the first executable read for each test. The differences remain
the two reserved VU0 registers and 15 of 208 VU1 elementary function
lines. The suite does not establish physical behavior for the unusual
ring masks above.

### Portable VU arithmetic

On targets without the NEON kernel, the interpreter called the
general scalar packer for every vector add, subtract, multiply
and multiply with accumulation or subtraction. It now calculates
all four words with the same double precision expressions and
builds the sign, zero and underflow bits while narrowing. It
combines them using the write mask. Enabled words near or above
the saturation boundary still select the general packer. For sums
and differences, the 24-bit alignment cutoff is applied to the
packed operands before conversion.

The directed test compares every enabled result word and the
combined MAC bits for five operations, sixteen masks and 8,192
groups of inputs, including signed zeros, denormals and the
extended exponent range. The old portable implementation failed
the check that ordinary inputs take the fast path.
A second test sweeps all 256 exponents and operand gaps on both
sides of the cutoff in both operand orders. It compares enabled
words and flags with the independent scalar alignment rule.

#### VU flags on ARM64

The NEON kernel shifts out the sign when classifying the high
word of each result. It subtracts the mask for exact zero from
the mask for all results that flush to zero. This leaves the
underflow flag set for small nonzero values and clear for both
signed zeros. The shifted saturation bound still sends enabled
wide lanes through the scalar path.

A standalone comparison exercised all 65,536 pairs of input
exponents at all 16 masks and 131,072 further groups of random
words. The two ARM64 implementations agreed on which groups
needed fallback. For every other group, the enabled results and
MAC bits matched each other and the scalar calculation. The
five compiled test functions each contained four fewer ARM64
instructions in the Linux, Android and iOS objects. These counts
include branches and return paths.
They do not measure cycles or field times.

In the complete Linux ARM64 probes, each of the 80 compiled
VU1 handlers for the five operations also shrank by four
instructions. The comparison counts separate compiled instances
for each source type and destination. It excludes outer products.

With ARM64 user-mode emulation, all eight retail replays agreed
with x86-64 lockstep on 41 video and PCM digests, the last picture
and the saved machine after 40 fields. Check time on physical
hardware.

#### Arithmetic coverage and cost

Over 40 fields per scene, an instrumented prototype counted
212,464,254 VU1 operations in the five groups. Of these, 41,562
used the general fallback. The count excludes outer products.

An isolated comparison on x86-64 checked all enabled words and
MAC flags for 100,000 groups of arbitrary input words and 4,096
groups in a narrower range. Each timed pass through ordinary
values repeated the second set 64 times.

A first version compared exponents after widening. In an initial
test it took longer than the old path in 28 of 40 subtraction
timings. The final version compares exponents before conversion.
The following comparison used all six orders of execution in
one process. The first three numeric columns give median thread
CPU nanoseconds per vector over 48 groups. Ratios are medians
of paired times. The final column counts how often the revised
kernel took less time than the previous one.

| Operation | Previous | First | Final | Previous / final | First / final | Faster out of 48 |
|---|---:|---:|---:|---:|---:|---:|
| ADD | 22.40 | 13.31 | 10.07 | 2.34 | 1.33 | 48 |
| SUB | 22.65 | 25.02 | 10.03 | 2.30 | 2.52 | 48 |
| MUL | 21.17 | 8.06 | 7.83 | 2.72 | 1.00 | 48 |
| MADD | 21.97 | 10.27 | 9.88 | 2.22 | 1.00 | 48 |
| MSUB | 22.15 | 10.20 | 9.95 | 2.23 | 1.01 | 48 |

The kernel timing omits instruction dispatch and register access.
The ARM64 tests ran under emulation and checked the same result
bits and flags. There is no corresponding timing result on ARM.

#### Libretro callback comparison

On the preceding revision, `657a0df`, a small Libretro frontend
loaded a CHD and the matching firmware through read-only file
callbacks. It supplied the corresponding NVM for every scene and
the two extra ROM banks for both scenes that use them. Saving and
reloading during startup reproduced the next picture and PCM.

The frontend then loaded each of the eight gameplay states and
supplied controller input through the Libretro API. Tenchu used
both ports. All 320 fields matched the lockstep picture and stereo
sample hashes. The serialized machine payload matched after 40
fields in each scene. Restoring that payload and running one more
field reproduced the picture and sound in all eight scenes.

This comparison tests the software video and PCM callbacks. It
does not cover continuous gameplay from firmware, presentation
deadlines, speaker output or physical input latency.

#### Field delivery with portable arithmetic

The comparison uses `657a0df` as the baseline. In all eight
retail scenes the two builds and lockstep agreed on 41 consecutive
video and audio digests, the final picture and the full state
after 40 fields. Both builds matched the same 76 of 78 hardware
programs with identical remaining differences.

Each row covers six alternating pairs of 40 fields with CPU
drawing. The rates and P95 times are medians. Each late count
covers 240 fields. Spread measures the fastest field rate
relative to the slowest for each build.

| Scene | Before Hz | After Hz | Before P95 ms | After P95 ms | Late before / after | Spread % before / after |
|---|---:|---:|---:|---:|---:|---:|
| The Simpsons | 5.87 | 5.97 | 209.59 | 215.77 | 240 / 240 | 12.8 / 21.4 |
| Robot Wars | 5.63 | 6.10 | 213.27 | 203.01 | 240 / 240 | 31.2 / 21.6 |
| Vice City | 8.76 | 9.31 | 201.46 | 188.41 | 224 / 224 | 26.3 / 9.0 |
| San Andreas | 8.73 | 9.44 | 277.97 | 228.25 | 125 / 126 | 14.9 / 24.6 |
| Dragon Ball Z | 9.77 | 9.70 | 229.76 | 216.09 | 121 / 121 | 21.9 / 8.5 |
| Fullmetal Alchemist 3 | 12.39 | 13.87 | 169.00 | 147.59 | 148 / 159 | 16.0 / 59.6 |
| Tenchu | 10.53 | 11.12 | 119.09 | 114.59 | 240 / 240 | 36.2 / 20.6 |
| Naruto | 16.48 | 18.12 | 142.29 | 126.84 | 121 / 123 | 23.9 / 42.4 |

The new build had the higher rate in 33 of 48 pairs. The median
paired change was +4.3%. Main thread CPU time including startup
and state loading fell in 41 pairs. Late fields changed from
1,459 to 1,473 out of 1,920. Rates varied by more than 3% in
8 of 8 scenes. These short runs leave the effect of portable arithmetic
on sustained throughput unresolved. The field budget remains open.

### Paired VU memory transfers

A decoded VU line now issues two adjacent full LQ operations or
two adjacent full SQ operations through a single interpreter call.
Each still occupies its own issue cycle. Both addresses and both
registers are independent. A first store still records its old
value before the second store can touch the same address.

A pending register commit, an intervening operation, a partial
mask or a load discarded by its destination prevents pairing.
The decoder stores the second register pair and displacement in
unused operand bits. The size of a cached step stays the same.

A decoder test used to see two calls for a pair of full loads.
It also checks that unrelated accesses stay separate. Execution
tests compare the full register and memory image against single
steps for signed offsets, address wrap and aliases, with rewinds
to the start, the middle and the end of the pair.

#### VU1 calls and time

Across eight 40-field replays, 9,392,004 pairs of loads and
3,017,981 pairs of stores removed 1.83% of 676,702,476
interpreter calls. The number of decoded lines executed was
unchanged. The count includes all immediate pairs, even when
the base registers differ.

A separate comparison sampled one in 71 calls with a budget
of at least 64 cycles. Two warmed decoders ran identical VU1
intervals in alternating order. Both returned the same cycle
counts, registers, memory and undo log lengths. For intervals
of 64 cycles or longer, the table shows the median paired change
in thread CPU time and the number of faster trials out of 12
with other probes paused. Negative means lower cost.

| Scene | Previous calls | Load pairs | Store pairs | Saved % | CPU time change % | Faster |
|---|---:|---:|---:|---:|---:|---:|
| The Simpsons | 186,407,453 | 2,488,191 | 1,749,949 | 2.27 | +1.02 | 3 |
| Robot Wars | 87,251,861 | 496,396 | 23,718 | 0.60 | -1.93 | 8 |
| Vice City | 57,985,984 | 118,331 | 580,751 | 1.21 | -0.06 | 6 |
| San Andreas | 75,567,292 | 190,224 | 60,292 | 0.33 | +4.51 | 3 |
| Dragon Ball Z | 44,611,097 | 1,771,817 | 86,856 | 4.17 | +2.78 | 4 |
| Fullmetal Alchemist 3 | 103,529,803 | 3,504,467 | 147,351 | 3.53 | +0.70 | 6 |
| Tenchu | 66,699,489 | 707,562 | 8,825 | 1.07 | +1.10 | 5 |
| Naruto | 54,649,497 | 115,016 | 360,239 | 0.87 | -1.40 | 8 |

Vice City spent 6.72% more time in the first sample with
other tests active. The slowest trial for the older decoder took
6.7 times as long as its fastest trial. With those tests paused
the paired change was -0.06%. Full fields include decoding
costs and work outside VU1.

#### Field delivery with paired transfers

The comparison uses `abadb12` as the baseline. In all eight
retail scenes the two builds and lockstep agreed on 41 consecutive
video and audio digests, the final picture and the full state
after 40 fields. Both builds matched the same 76 of 78 hardware
programs with identical remaining differences.

Each row covers six alternating pairs of 40 fields with CPU
drawing. The rates and P95 times are medians. Each late count
covers 240 fields. Spread measures the fastest field rate
relative to the slowest for each build.

| Scene | Before Hz | After Hz | Before P95 ms | After P95 ms | Late before / after | Spread % before / after |
|---|---:|---:|---:|---:|---:|---:|
| The Simpsons | 5.89 | 5.49 | 228.60 | 235.31 | 240 / 240 | 36.0 / 40.8 |
| Robot Wars | 5.14 | 5.42 | 239.79 | 227.24 | 240 / 240 | 35.7 / 38.8 |
| Vice City | 8.90 | 9.17 | 196.41 | 185.91 | 222 / 223 | 8.1 / 8.9 |
| San Andreas | 9.46 | 9.22 | 236.03 | 242.50 | 123 / 122 | 11.6 / 14.4 |
| Dragon Ball Z | 9.45 | 9.62 | 235.56 | 226.09 | 121 / 120 | 8.4 / 17.4 |
| Fullmetal Alchemist 3 | 14.04 | 13.99 | 160.47 | 159.76 | 135 / 132 | 30.2 / 19.9 |
| Tenchu | 10.59 | 10.81 | 126.33 | 122.94 | 240 / 240 | 27.8 / 24.3 |
| Naruto | 16.98 | 17.06 | 132.03 | 135.43 | 120 / 121 | 22.9 / 27.7 |

The new build had the higher rate in 25 of 48 pairs. The median
paired change was +1.1%. Main thread CPU time including startup
and state loading fell in 26 pairs. Late fields changed from
1,441 to 1,438 out of 1,920. Rates varied by more than 3% in
8 of 8 scenes. These short runs leave the effect of paired transfers
on sustained throughput unresolved. The field budget remains open.

### Polling masked vector interrupts

INTC_MASK gates the interrupt request to the EE. INTC_STAT still
records a VU0 stop even when that request is masked. A loop that
polled the status register used to skip the rest of a device grant
before noticing the flag. In the smallest failing case it was
still waiting after 80 cycles. Single stepping had already left
the loop and read 13 from Count.

The board now tracks whether the EE samples INTC_STAT during its
wait. A VU0 stop can then end the wait on any cycle. If VU0 is
the only active unit, it can run directly to its stop or the
deadline. A pending IPU request, a graphics interrupt edge,
a running VU1, a graphics kick, prior execution of VU0 by the
EE or a busy bus keeps individual cycles.
The interrupt controller still applies the mask and its normal
delivery delay.

One test compares the two bus phases and 24 fault positions for
a reserved instruction and enabled D and T stops. Another checks
the clock, status and interrupt in ten cases, including concurrent
VIF0 DMA, a pending graphics transfer and a running VU1. The
random scheduler test now allows VU0 faults during status polls.

#### Firmware polling test

A PS2SDK program started VU0 with its interrupt masked and counted
reads of INTC_STAT in a seven-instruction loop. A timeout after
512 iterations kept it bounded. In four independent firmware boots
the interrupt flag and stop reason were always correct. Only the
earlier optimized run observed the flag late. The table gives poll
counts at each zero-based index in the microprogram.

| Pair | Earlier D | Earlier T | New D | New T | Lockstep, both builds and bits |
|---:|---:|---:|---:|---:|---:|
| 34 | 16 | 18 | 6 | 6 | 6 |
| 80 | 58 | 58 | 12 | 12 | 12 |
| 145 | 23 | 23 | 22 | 22 | 22 |
| 239 | 42 | 96 | 35 | 35 | 35 |

These counts test the scheduling difference within the core.
Actual hardware may issue the loop at a different rate.

#### Field delivery with status polling

The comparison uses `6d5c651` as the baseline. In all eight
retail scenes the two builds and lockstep agreed on 41 consecutive
video and audio digests, the final picture and the full state
after 40 fields. Both builds matched the same 76 of 78 hardware
programs with identical remaining differences.

Each row covers six alternating pairs of 40 fields with CPU
drawing. The rates and P95 times are medians. Each late count
covers 240 fields. Spread measures the fastest field rate
relative to the slowest for each build.

| Scene | Before Hz | After Hz | Before P95 ms | After P95 ms | Late before / after | Spread % before / after |
|---|---:|---:|---:|---:|---:|---:|
| The Simpsons | 5.08 | 5.17 | 260.17 | 261.71 | 240 / 240 | 38.0 / 50.8 |
| Robot Wars | 5.71 | 5.29 | 233.05 | 246.32 | 240 / 240 | 25.8 / 9.6 |
| Vice City | 8.53 | 8.57 | 206.62 | 195.81 | 222 / 222 | 23.7 / 20.3 |
| San Andreas | 8.37 | 8.30 | 274.20 | 271.29 | 125 / 125 | 11.9 / 18.3 |
| Dragon Ball Z | 7.99 | 8.56 | 323.52 | 261.81 | 123 / 121 | 48.7 / 31.4 |
| Fullmetal Alchemist 3 | 11.92 | 11.59 | 172.98 | 182.16 | 180 / 179 | 84.1 / 53.9 |
| Tenchu | 9.89 | 10.37 | 136.26 | 128.01 | 240 / 240 | 95.8 / 28.9 |
| Naruto | 14.46 | 14.68 | 163.18 | 150.31 | 121 / 122 | 35.1 / 58.0 |

The new build had the higher rate in 22 of 48 pairs. The median
paired change was -0.6%. Main thread CPU time including startup
and state loading fell in 24 pairs. Late fields changed from
1,491 to 1,489 out of 1,920. Rates varied by more than 3% in
8 of 8 scenes. These short runs leave the effect of INTC_STAT
on sustained throughput unresolved. The field budget remains open.

### Vector unit stops and resets

Each of the eight firmware boots accessed COP2 control 28. The old
core reported both directions as missing. A write had no effect on
either unit. In the new core an EE access to FBRST ends the current
burst. Before a write, VU1 returns to the board's clock. The two
bytes control VU0 and VU1 independently.

The VU User's Manual sections 1.3 and 7.3.1 distinguish a debugger
stop from a return to idle. A stopped unit accepts an EE restart
but holds up a waiting VIF program. A force break from Ready or
Run sets the force-break status. Another force break while stopped
leaves the reason unchanged. Reset clears the stop reason, enables
and flags without erasing vector data or program memory. The reset
strobe takes priority over a simultaneous break. An all-ones write
reads back zero in the public transfer test.

An enabled D or T instruction breaks after its own effects. A branch
executes its delay pair first, including a conditional branch that
falls through. TPC holds the next instruction address. The board
raises the interrupt at retirement. A predicted stop stays invisible
until then. The cached decoder sends pairs marked D or T through the
same issue check as a single step. The save format reuses spare bits
in the run byte for the enables and reason, including the interval
between a branch and its delay pair. An ordinary program with the
enables clear still uses the original encoding.

Tests for force break, cached issue and a save during a branch all
failed before the change. The board tests check both units through
EE instructions, a pending VIF launch, a simultaneous interrupt
from both units and a predicted halt. The release diagnostic test
still issues FBRST reads and writes and expects no gap for them.
It also expects each read and write to reserved control 25 to be
reported once.

#### Vector control program

A separate PS2SDK program booted through firmware. It issued each
enable independently to each unit. A six-pair program wrote the
one-based pair number to VI1, with a stop bit on the second pair.
One variant replaced that pair's lower instruction with a branch
to address four. The table gives zero-based instruction addresses.
Only VU0 provided the TPC and VI1 columns. VPU_STAT shows just the
run and stop bits for the selected unit.

| Case | Previous VU0 TPC / VI1 | New VU0 TPC / VI1 | New VU0 status | New VU1 status |
|---|---:|---:|---:|---:|
| D disabled | 6 / 6 | 6 / 6 | `0000` | `0000` |
| D enabled | 6 / 6 | 2 / 2 | `0002` | `0200` |
| T enabled | 6 / 6 | 2 / 2 | `0004` | `0400` |
| T on branch | 6 / 6 | 4 / 3 | `0004` | `0400` |

The old core reported zero status in all eight cases. Force break
on both units gave `0808` on the new core. Resetting only VU1 left
`0008`. The new core and lockstep produced identical output after
independent boots. These checks compare the implementation to the
documented behavior. A console measurement remains open, including
the priority of simultaneous D, T and E requests, reset during a
transfer, and the exact status of an interrupted graphics kick.

#### Additional vector control checks

With vector control implemented, all eight 40-field replays
under ARM64 emulation matched the video, audio, stereo sample
counts and peaks of the cold references. On a separate run from
firmware, The Simpsons reached 30,838 sector reads at field 6,700.
The Simpsons, San Andreas and Fullmetal Alchemist 3 each matched
their initial picture and state, the first 41 lockstep fields
and the 40-field and 180-field replays. No field produced an
unexpected number of samples. A sample count does not measure
playback continuity on a physical output.

#### Field delivery with vector control

The comparison uses `24c2077` as the baseline. In all eight
retail scenes the two builds and lockstep agreed on 41 consecutive
video and audio digests, the final picture and the full state
after 40 fields. Both builds matched the same 76 of 78 hardware
programs with identical remaining differences.
On the new build, the standalone vector program also
produced identical results in both modes after separate boots.

Each row covers six alternating pairs of 40 fields with CPU
drawing. The rates and P95 times are medians. Each late count
covers 240 fields. Spread measures the fastest field rate
relative to the slowest for each build.

| Scene | Before Hz | After Hz | Before P95 ms | After P95 ms | Late before / after | Spread % before / after |
|---|---:|---:|---:|---:|---:|---:|
| The Simpsons | 5.78 | 5.96 | 210.34 | 221.68 | 240 / 240 | 13.7 / 24.2 |
| Robot Wars | 5.49 | 5.38 | 227.52 | 260.51 | 240 / 240 | 19.7 / 33.4 |
| Vice City | 9.43 | 8.88 | 183.59 | 199.40 | 222 / 223 | 9.8 / 8.7 |
| San Andreas | 9.02 | 9.36 | 267.49 | 253.62 | 123 / 124 | 25.4 / 20.9 |
| Dragon Ball Z | 9.91 | 9.76 | 228.32 | 231.44 | 123 / 122 | 24.7 / 14.5 |
| Fullmetal Alchemist 3 | 12.45 | 15.45 | 158.64 | 127.03 | 141 / 142 | 40.0 / 68.7 |
| Tenchu | 10.33 | 11.11 | 120.12 | 115.02 | 240 / 240 | 15.6 / 33.3 |
| Naruto | 15.66 | 16.12 | 142.68 | 142.10 | 120 / 120 | 39.8 / 31.6 |

The new build had the higher rate in 29 of 48 pairs. The median
paired change was +1.8%. Main thread CPU time including startup
and state loading fell in 30 pairs. Late fields changed from
1,449 to 1,451 out of 1,920. Rates varied by more than 3% in
all eight scenes. These short runs leave the effect of FBRST
on sustained throughput unresolved. The field budget remains open.

### DMA priority and chain tags

The EE User's Manual §5.3.3 and the D_PCR register description
specify a gate for each channel. With PCE clear every armed channel
can request a transfer. With PCE set, only those whose CDE bit is
set may request one. The controller enable and suspend bits still
apply. An excluded channel keeps STR, its addresses, the remaining
count and any partial transfer. It cannot hold the EE off the bus.

The controller samples eligible channels once per grant. A source
or destination tag with bits 27 and 26 equal to 11 enables priority
for the following grant. A value of 10 disables it. A value of 00
preserves it. The probe reports reserved 01 per channel. Simultaneous
tag changes and the exact grant at which a second channel sees a
change need verification on hardware.

The EE stops its burst at a tag that could change a priority gate.
That lets the scheduler protect memory newly accessible to DMA.
Grouped VIF1 and PATH3 payloads also check the gate. EE writes to
D_PCR can still retire in a burst if PCE was clear and stays clear.
CPC bits continue to select completion flags for BC0 independently.

Three tests failed on the previous implementation. An excluded
scratchpad transfer took the bus, a source-chain scan ran three
grants past a priority boundary and a destination tag failed to
enable priority. All three now pass. A fourth test varies the bus
phase, payload length and cycle stealing. The EE polls a word that
a newly released DMA channel overwrites. All 16 cases agree with
single stepping on the value, program counter and loop count.

#### Guest program and retail coverage

A separate PS2SDK program booted through firmware. It selected all
channels except SPR_TO in D_PCR, then attempted one aligned quadword
from RAM into a cleared scratchpad. In the first case an EE write
enabled priority and a VIF0 END tag disabled it. In the second, the
tag enabled priority and an EE write disabled it. The program polled
STR for up to 4,096 reads before releasing the channel.

| Build | Enable | PCE before release | QWC before release | First word before release | PCE after release | Words copied by end |
|---|---|---:|---:|---|---:|---:|
| Previous | EE | 1 | 0 | `12340000` | 1 | 4 |
| Previous | Tag | 0 | 0 | `12340100` | 0 | 4 |
| New and lockstep | EE | 1 | 1 | `00000000` | 0 | 4 |
| New and lockstep | Tag | 1 | 1 | `00000000` | 0 | 4 |

The previous build finished both copies before release. Both runs of
the new core kept one quadword pending until release. These are
emulator results. A physical console comparison is still needed.

The eight 40-field gameplay scenes executed 932,896 DMA tags.
Of those, 932,776 left priority alone. The other 120 disabled
already inactive priority in Tenchu. None enabled it. All 23,776
D_PCR writes in the sample stayed in bursts. These runs check that
ordinary transfers still work. The guest program exercises the
suspension and release that the scenes did not cover.

In all eight scenes the new core, the previous core and lockstep
agreed on 41 fields of picture and PCM hashes, the last picture and
the complete state after 40 fields. The public test suite matched
76 of 78 programs. The differences on VU0 controls and VU1 elementary
functions were unchanged.

#### Cost of channel selection

The first implementation checked DMAE, the controller suspend bit,
PCE and the channel enables at each request for a grant. That also
added work to ordinary VIF1 and GIF payloads when priority was off.
Six alternating pairs of 40 fields per scene compared this version
to `0c20590`. The new code finished faster in 16 of 48 pairs. The
median paired change in field rate was −3.2%. Median rates were
lower in seven scenes. The number of late fields went from 1,436 to
1,435 out of 1,920. Every scene exceeded 3% variation.

One extra correctness replay ran during the first timing pair.
Both runs in that pair were repeated with the other replays paused.
Only the replacement pair contributes to those results.

The controller now computes an eligibility mask when a control
write or a tag can change it. Each grant intersects that mask with
STR. The mask includes eligible idle channels, so starting and
stopping a channel still changes only STR and its existing mirror.
Loading a state rebuilds the derived mask from the guest registers.
A test checks 60 combinations of enable, suspend, priority and channel
selection, including a new transfer after restoring each state.

#### Field delivery with DMA priority

Each scene ran for 40 fields, six times per build with the CPU
renderer. All six orders were used once. Other builds and gameplay
checks were paused. The first rate column shows the previous core at
`0c20590`. Direct reads the channel controls on each grant.
Cached updates a mask when a control changes. Hz and P95 are
medians across runs. Late counts cover 240 fields per build.
Spread is the fastest rate divided by the slowest, minus one.

| Scene | Previous Hz | Direct Hz | Cached Hz | Previous / direct / cached P95 ms | Late fields | Spread % |
|---|---:|---:|---:|---:|---:|---:|
| The Simpsons | 5.62 | 6.20 | 6.16 | 214.79 / 214.44 / 210.37 | 240 / 240 / 240 | 20.6 / 28.9 / 41.0 |
| Robot Wars | 5.21 | 5.38 | 5.39 | 268.00 / 226.67 / 284.43 | 240 / 240 / 240 | 43.7 / 64.7 / 50.1 |
| Vice City | 8.90 | 9.22 | 8.84 | 213.34 / 195.29 / 195.17 | 222 / 222 / 225 | 23.7 / 41.6 / 26.3 |
| San Andreas | 6.29 | 6.17 | 6.74 | 378.51 / 382.61 / 334.12 | 132 / 128 / 135 | 70.4 / 51.1 / 71.6 |
| Dragon Ball Z | 6.79 | 7.18 | 7.10 | 342.41 / 317.64 / 321.46 | 122 / 124 / 122 | 42.6 / 73.0 / 43.2 |
| Fullmetal Alchemist 3 | 9.14 | 9.03 | 10.04 | 248.06 / 238.42 / 222.41 | 195 / 201 / 186 | 56.8 / 59.1 / 83.8 |
| Tenchu | 8.51 | 7.17 | 8.25 | 159.17 / 205.30 / 177.31 | 240 / 240 / 240 | 46.8 / 82.1 / 41.0 |
| Naruto | 11.84 | 12.21 | 11.24 | 193.98 / 198.38 / 227.36 | 121 / 123 / 121 | 68.9 / 85.9 / 88.2 |

The cached implementation finished faster than the direct one in
26 of 48 pairs and faster than the previous core in 24 of 48.
Median paired rate changes were +0.7% and +0.3%, respectively.
The main thread used less CPU time with the cache in 29 pairs
against direct and 27 against the previous core. Those CPU
times include startup and loading the saved state.

The three builds missed 1,512, 1,518 and 1,509 deadlines out of
1,920 each. Rate variation exceeded 3% in every scene.
These measurements do not establish a sustained improvement.
The reason to keep the priority change is that the guest can now
suspend and release a transfer. Measure completed GPU pictures and
sound on a device before drawing conclusions about delivery.

#### Checking the cached selector

With channel eligibility cached, both firmware runs of the priority
program repeated the direct implementation's output. All eight
41-field retail comparisons matched the direct version and lockstep
in every picture and PCM hash, the final picture and the complete
state after 40 fields. The public suite reproduced the same 76
passes and both differences. The direct version also repeated all
eight 40-field digests under ARM64 emulation.

A separate cold boot of The Simpsons with the cached version also
matched the earlier picture and full state at field 3,350 with
15,513 sector reads. That checkpoint precedes the movie skip.

#### Firmware boots after the graphics and DMA changes

The CPU renderer ran from power-on with the same routes as the
[packet checks](#checking-packets-from-power-on). The table lists
the boots verified at this checkpoint. Each includes a picture
and state comparison at the gameplay start, replays of 40 and 180
fields with picture, PCM and sample-count checks, and a separate
41-field lockstep comparison. All listed runs matched the
`0ac3314` baseline. No replay had an unexpected PCM buffer length.

| Revision or change | Verified routes |
|---|---|
| `b761e81` | All eight |
| `9d5187b` | The Simpsons and San Andreas |
| `0c20590` | The Simpsons, Robot Wars and Fullmetal Alchemist 3 |
| Direct priority check | The Simpsons and San Andreas |

The Simpsons also matched at fields 3,350 and 6,700, with 30,838
sector reads on the latter. The eight completed routes at
`b761e81` matched all 11 checkpoint states and pictures, including
the extra Naruto checkpoint at field 6,675. These runs check
continuity with earlier boots. GPU delivery needs a separate test.

### Full quadword transfers in VU microcode

A load with all four lanes enabled replaces the destination register.
It can skip the previous register value and the mask lookup. A full
store likewise skips the masked merge. The first store to an address
inside a prediction still records the original quadword. VIF1 and
PATH1 can depend on that record. Both halves of a pair still see the
old registers, including when a load is held until its partner finishes.

The decoder selects the transfer once for LQ, SQ and their increment
and decrement forms. A directed test checks every lane mask in the
three addressing modes, with and without a paired register read. It
compares a complete run to single stepping and then rewinds to the
original state. All 84 CPU tests passed on x86-64. All 85 passed on
emulated ARM64, including the additional NEON comparison.

#### Transfer counts

This instrumented run counts the cached VU1 load and store operations
that executed in 40 fields. Work replayed after a prediction failed
is included. The table excludes integer transfers and register moves.

| Scene | Quadword transfers | All four lanes | Share |
|---|---:|---:|---:|
| The Simpsons | 46,353,427 | 37,991,788 | 81.96% |
| Robot Wars | 8,764,875 | 7,079,489 | 80.77% |
| Vice City | 19,055,945 | 13,863,417 | 72.75% |
| San Andreas | 16,777,388 | 8,038,257 | 47.91% |
| Dragon Ball Z | 15,043,692 | 15,043,692 | 100.00% |
| Fullmetal Alchemist 3 | 28,380,109 | 20,848,853 | 73.46% |
| Tenchu | 18,593,119 | 13,747,245 | 73.94% |
| Naruto | 10,699,961 | 3,524,032 | 32.93% |

Across the eight samples, 120,136,773 of 163,668,516 transfers had
the full mask. Removing a merge does not remove a memory dependency
between the guest processors or save a guest cycle.

#### Repeating the same VU1 intervals

A separate instrumented binary copied the live VU1 state before
a run up to the next kick. It sampled one in 71 calls with a budget
of at least 64 cycles, retaining those that also ran for at least 64.
The original and new decoders used separate warm caches in the
same process. The warm runs agreed on cycle count, event, registers,
touched quadwords and data memory in 9,544 intervals covering
7,550,211 cycles.

The probe then repeated each interval in 12 pairs with alternating
order. The calling thread's CPU time excludes copying the starting
state and comparing the results. Each pair sums the intervals of
one scene. Times are medians per guest cycle. The last column gives
the median of the paired percentage changes, with a negative value
meaning less time.

| Scene | Intervals | Cycles | Before ns | After ns | Faster pairs of 12 | Change |
|---|---:|---:|---:|---:|---:|---:|
| The Simpsons | 2,328 | 2,592,738 | 16.38 | 16.68 | 4 | +0.89% |
| Robot Wars | 790 | 1,103,223 | 29.85 | 29.80 | 6 | -0.96% |
| Vice City | 574 | 442,190 | 39.43 | 38.49 | 7 | -1.69% |
| San Andreas | 520 | 704,354 | 31.94 | 32.25 | 5 | +3.12% |
| Dragon Ball Z | 991 | 492,028 | 16.58 | 16.07 | 10 | -3.59% |
| Fullmetal Alchemist 3 | 2,741 | 926,060 | 24.52 | 23.98 | 7 | -1.34% |
| Tenchu | 1,032 | 630,248 | 34.49 | 33.15 | 7 | -2.75% |
| Naruto | 568 | 659,370 | 27.42 | 27.44 | 6 | -0.32% |

The new path took less time in 52 of 96 pairs. All scenes exceeded
3% spread. In The Simpsons the paired median went up by 0.89%.
In San Andreas it went up by 3.12% although the full replay rate
rose. The measurements do not isolate a consistent effect on speed.
The execution cost of consecutive loads and stores needs separate
measurement.

#### Field delivery with full quadword transfers

These runs used the same [six rounds per scene](#field-delivery-with-grouped-setup).
Both builds include grouped DMA setup. The only change between the
columns is the vector transfer path. Rates and P95 times are medians.
The two late counts each cover 240 fields.

| Scene | Before Hz | After Hz | Before P95 ms | After P95 ms | Late before / after | Spread % before / after |
|---|---:|---:|---:|---:|---:|---:|
| The Simpsons | 5.95 | 5.76 | 213.99 | 221.09 | 240 / 240 | 10.9 / 22.4 |
| Robot Wars | 5.80 | 6.11 | 228.13 | 212.30 | 240 / 240 | 38.1 / 9.7 |
| Vice City | 9.59 | 9.40 | 183.27 | 182.37 | 222 / 222 | 11.5 / 15.4 |
| San Andreas | 9.13 | 9.68 | 266.40 | 245.80 | 121 / 121 | 6.7 / 6.4 |
| Dragon Ball Z | 9.53 | 9.31 | 227.15 | 233.49 | 121 / 120 | 14.0 / 19.6 |
| Fullmetal Alchemist 3 | 15.43 | 15.58 | 126.97 | 120.07 | 128 / 134 | 37.8 / 33.0 |
| Tenchu | 11.37 | 10.79 | 119.74 | 118.25 | 240 / 240 | 55.1 / 23.9 |
| Naruto | 17.89 | 17.85 | 134.60 | 128.04 | 121 / 120 | 6.5 / 28.2 |

The new build was faster in 26 of 48 paired comparisons. Late
fields changed from 1,433 to 1,437 out of 1,920. All scenes
exceeded 3% variation. The main thread used less CPU time in
26 of 48 pairs, including process startup and state loading.
These results do not establish a repeatable change in delivery.
Measure the same scenes with completed GPU pictures before
drawing conclusions about a physical device.

#### Replaying complete transfers

In each of the eight games, starting from the same saved gameplay
state, the new decoder, the preceding build and lockstep produced
the same 41 picture and PCM hashes, final picture and state after
40 fields. The public suite matched 76 of 78 programs. The two
remaining differences were unchanged.

#### Adjacent vector transfers

A second pass counted possible pairs within each decoded line of VU1
operations over the same 40 fields per scene. The scan took two
neighboring full-width transfers of one kind with a common address
register, then resumed after the pair. It skipped loads that require
a deferred write or lose their result to the upper instruction.
It counted increment and decrement forms together.

The scan found 11,631,076 pairs in 676,702,476 dispatched operations.
Even eliminating one dispatch for every pair would save 1.72% of
these dispatches. The share ranged from 0.15% in San Andreas to 4.65%
in Dragon Ball Z. That is an upper bound for this pairing rule.
It does not predict a percentage change in field time. Keep the
original instruction order and measure other sources of cost first.

#### Power-on checks and longer input sequences

The AA1 build (`b761e81`) passed fresh boots in The Simpsons,
Robot Wars, Vice City, San Andreas, Dragon Ball Z, Tenchu and Naruto.
All 10 complete state and picture comparisons matched `0ac3314`.

Grouped DMA setup (`9d5187b`) passed fresh boots in The Simpsons
and San Andreas.
All 4 complete state and picture comparisons matched `0ac3314`.

The full-width vector transfer build passed fresh boots in The Simpsons.
All 3 complete state and picture comparisons matched `0ac3314`.

A boot counts here only after both the 40- and 180-field replays
matched the reference picture and PCM hashes. A separate 41-field
comparison checked every field in lockstep. The following numbers
are from the 180-field CPU replays after starting from firmware
on the AA1 build. The count in the third column is how often the
displayed image changed between consecutive fields.

| Scene | Start | Changes of 179 | Stereo frames | Video | PCM |
|---|---:|---:|---:|---|---|
| The Simpsons | 6,960 | 164 | 144,144 | `2e53aa41a82d3200` | `8f1d22c2a5092c78` |
| Robot Wars | 9,600 | 179 | 172,800 | `246ea0b2a9df95e7` | `708893c56709eba2` |
| Vice City | 6,450 | 178 | 172,800 | `c8443956494fbb01` | `ea300fa4aeb8daab` |
| San Andreas | 6,000 | 89 | 172,800 | `4440033438f0fa78` | `d20788ee8d02741c` |
| Dragon Ball Z | 10,350 | 89 | 144,144 | `3c8b2181aa9964a4` | `00e03532e742be80` |
| Tenchu | 4,200 | 179 | 172,800 | `2db8f4d3cabf2c4c` | `92c6f13aee5fac75` |
| Naruto | 13,350 | 90 | 172,800 | `36a877cfd54cc939` | `34b406dc0a652ed5` |

The Simpsons passed the skipped movie with 30,838 sector reads at
field 6,700 and reached the garden with 30,938 at field 6,960.
No replay above had an irregular audio sample count. This checks
sample production. Playback underruns require a separate measurement.

On the aligned VIF build (`7c7cdfd`), a two-controller input sequence
with seed 1107 ran for 601 fields in each game. Every field matched
the previous build and lockstep for picture and PCM. The complete
states after 600 fields agreed with lockstep. All eight runs kept
the expected sample cadence. Some runs paused during other tests,
so the wall times do not measure sustained delivery.

With full-width transfers enabled, emulated ARM64 Linux and x86-64
produced the same video, PCM, sample counts, peaks and nonzero counts
over all eight 40-field scenes.

The Android ARM64 library exported 25 Libretro functions and had
16 KiB segment alignment. The iOS ARM64 Rust check passed. Native
Metal execution, linking on iOS and phone performance remain untested.

### Idle DMA setup with the standard IOP limit

A scratchpad transfer often begins with several register writes.
The CPU used to return to the scheduler before the first of those
writes, even if the channel was idle and no device could observe it.
The extended IOP experiment bundled a different rule with a longer
IOP lead. This comparison changes just the write rule. Both runs
limit IOP prediction to 128 ticks.

The EE can program an idle channel's control register with STR clear,
set its scratchpad address and set the producer address outside MFIFO
mode. D_PCR selects completion flags for the BC0 branch and is visible
to the EE immediately. At the time of this measurement the controller ignored priority.
[Priority gating](#dma-priority-and-chain-tags) now limits this rule. Writes that start or stop a transfer, change a live channel
or move the ring producer still return to the scheduler. Active
interrupts still synchronize.

In the directed test the old build retired zero of the four setup
instructions before leaving the burst. The new build retires all four
and stops before STR. It preserves the address masks and the branch
condition. A separate comparison against single stepping varies the
phase and position of a D_PCR or D_STAT write while the channel runs.

#### Register writes in gameplay

Each row covers 40 fields. The first column of counts includes all
writes in the range 10008000h through 1000F010h, including unhandled
addresses in the DMA and interrupt register area. The next two
count writes that used the individual register handler. The final
column counts the subset of those remaining writes that acknowledge
an interrupt. Attempts to group a store are excluded from all counts
until the instruction actually retires.

| Scene | Writes | Individual before | Individual after | Interrupt clears |
|---|---:|---:|---:|---:|
| The Simpsons | 157,716 | 90,942 | 44,457 | 10,874 |
| Robot Wars | 6,088 | 5,848 | 5,707 | 1,802 |
| Vice City | 103,420 | 57,762 | 34,467 | 40 |
| San Andreas | 50,065 | 39,951 | 20,083 | 48 |
| Dragon Ball Z | 1,002 | 860 | 494 | 46 |
| Fullmetal Alchemist 3 | 3,542 | 2,162 | 2,046 | 80 |
| Tenchu | 5,620 | 4,258 | 3,614 | 88 |
| Naruto | 1,093 | 889 | 560 | 47 |

The change moved 91,244 writes into bursts. These included 44,675
scratchpad addresses, 23,776 writes to D_PCR, 21,205 producer addresses
and 1,588 channel controls. All 13,025 individual INTC acknowledgements
cleared an enabled, pending source. Moving these clears could change
when the EE observes an interrupt. No scene wrote the interrupt mask
in this sample. Both runs reproduced the picture and PCM digests of
all eight scenes. These counts measure dispatch work only.

#### Checking the setup writes

In all eight scenes, the previous build, the new build and lockstep
agreed on every picture and PCM digest over 41 fields, the final
picture and the complete state at the start of field 41. All three
used the same start from a firmware boot. The public tests still
matched 76 of 78 programs with the same differences on reserved VU0
registers and VU1 elementary functions.

This comparison covers the implementation of D_PCR at the time of
the test. The EE User's Manual §5.3.3 also defines priority changes
from a chain tag. Modeling those requires a new scheduling boundary
when a previously excluded channel can resume.

#### Field delivery with grouped setup

Six 40-field runs per scene used the CPU renderer at each revision.
The baseline is `b761e81`. These were two of three builds tested
together. Each possible order was used once per scene, with other
build and emulator work paused. Rates and P95 times are medians.
The two late counts each cover 240 fields. Spread measures the
fastest rate divided by the slowest, minus one, as a percentage.

| Scene | Before Hz | After Hz | Before P95 ms | After P95 ms | Late before / after | Spread % before / after |
|---|---:|---:|---:|---:|---:|---:|
| The Simpsons | 6.18 | 5.95 | 201.08 | 213.99 | 240 / 240 | 28.9 / 10.9 |
| Robot Wars | 5.35 | 5.80 | 226.76 | 228.13 | 240 / 240 | 40.7 / 38.1 |
| Vice City | 9.77 | 9.59 | 176.02 | 183.27 | 222 / 222 | 13.5 / 11.5 |
| San Andreas | 8.93 | 9.13 | 254.52 | 266.40 | 122 / 121 | 22.9 / 6.7 |
| Dragon Ball Z | 9.13 | 9.53 | 234.47 | 227.15 | 123 / 121 | 17.7 / 14.0 |
| Fullmetal Alchemist 3 | 13.86 | 15.43 | 157.67 | 126.97 | 135 / 128 | 21.6 / 37.8 |
| Tenchu | 11.04 | 11.37 | 118.48 | 119.74 | 240 / 240 | 20.9 / 55.1 |
| Naruto | 17.28 | 17.89 | 131.13 | 134.60 | 121 / 121 | 28.0 / 6.5 |

The new build was faster in 28 of 48 paired comparisons. Late
fields changed from 1,443 to 1,433 out of 1,920. All scenes
exceeded 3% variation. The main thread used less CPU time in
29 of 48 pairs, including process startup and state loading.
These results do not establish a repeatable change in delivery.
Measure the same scenes with completed GPU pictures before
drawing conclusions about a physical device.

### AA1 edges on the compute backend

The antialiasing bit affects lines and triangles. A texture lookup
on the fringe of a triangle can be outside every vertex coordinate.
For instance, if U goes from 0 to 48 between X = 1.5 and X = 2.5,
the half-covered sample at X = 3 needs texel 72 on the next page.
The dependency check now covers the full texture range allowed by
CLAMP for these triangles. It also keeps that range while splitting
a draw into bands.

The device evaluates coverage from the original edge equations.
The regular triangle bin test would discard the fringe, so these
triangles use the expanded bounds and test coverage in the draw
kernel. A negative weight or an extrapolated first corner rules out
the integer shortcut. The shader uses signed weights with the same
rounding as the scalar path. Coverage enters the alpha test after
texture and fog. A line or partially covered triangle sample can
test depth but cannot overwrite it. Points and sprites ignore AA1.
The two workgroup sizes and the draw record layout are unchanged.

The old path queued zero of five eligible primitives in the new
test. The device now accepts all five. Other tests exercise page
crossings, coverage outside the scissor, alpha failures, depth,
texture lookups with Q changing sign, and interpolation beyond
the endpoints. The CPU path still handles variable texture filters,
unsafe STQ ranges and unresolved page conflicts. The report
`GS-AA1-approximate` still applies to both backends. Console
measurements are needed for subpixel precision and corner behavior.

#### Startup and gameplay checks

A 129-field firmware startup on The Simpsons route contained
1,026,360 graphics entries. Line and triangle strips using AA1
appeared from field 46. Replaying these commands on an instrumented
in-memory backend gave the following counts. Repeated copies of the
same page count each time.

| Operation | Before | After |
|---|---:|---:|
| Draws | 144,127 | 144,127 |
| Draws queued | 135,875 | 142,367 |
| Draws rejected for AA1 | 6,492 | 0 |
| Mid-field GPU resolves | 906 | 0 |
| Readback synchronizations | 1,631 | 0 |
| Pages copied back | 39,493 | 0 |

The counts describe this particular startup. They exclude presentation
waits. The eight gameplay streams had no AA1 reports. They cannot show
how much faster an antialiased draw would be on a physical GPU.

The [per-field replay test](README.md#replay-a-gs-capture) checked every displayed
picture and every byte of the 4 MiB of GS memory against the CPU
at both 64 and 256 lanes on software Vulkan. This covered the 129
startup fields and eight gameplay fields per disc, for 193 fields
at each size. The gameplay streams contained 22,825,416 entries.
The source pictures and PCM matched lockstep for those 64 gameplay
fields. No Vulkan validation errors were reported. A separate check
of the final memory after the entire startup also passed at both
sizes. Waiting after each scanout makes the per-field check unsuitable
for benchmarking.

The Android ARM64 library exported 25 Libretro entry points and
its load segments had 16 KiB alignment. The iOS ARM64 Rust check
passed. Shader translation produced Metal sources for both OS
targets. Neither the Metal compiler nor a physical GPU was tested.

### Aligned VIF packet ends

When the last bit of a non-interrupting UNPACK fills the last
quadword, both vector interfaces can consume that quadword in the
packet decoder. Count only the input still needed after subtracting
bits carried across tags. A partial tail or an interrupting command
still finishes one word at a time. A fill cycle can produce a row
without consuming input, so it stays on the word path. No change
was made to MPG, DIRECT or the time of a DMA grant.

Previously, lockstep could use the same packet decoder for a single
grant. It now feeds both vector interfaces individual words for that
case too. A new test first observed four eligible grants instead of
five. Another test wraps vector memory and puts an interrupting MARK
in the following grant. The MARK and interrupt must stay invisible
until then. The differential test compares data, microcode, registers
and buffered input across partial prefixes, with and without the
interrupt flag.

#### Work per scene

Each row counts input words over 40 gameplay fields. The last two
columns count words handled individually, before and after the change.
The baseline is `0ac3314`.

| Scene | UNPACK words | Individual before | Individual after |
|---|---:|---:|---:|
| The Simpsons | 21,531,233 | 790,553 | 561,405 |
| Robot Wars | 14,968,400 | 239,936 | 127,064 |
| Vice City | 6,743,904 | 324,976 | 80,476 |
| San Andreas | 5,412,624 | 452,496 | 824 |
| Dragon Ball Z | 10,118,252 | 571,172 | 436,176 |
| Fullmetal Alchemist 3 | 9,745,241 | 1,875,865 | 1,420,965 |
| Tenchu | 22,745,400 | 758,040 | 603,480 |
| Naruto | 6,569,959 | 635,907 | 229,975 |

Of 97,835,013 words, 2,188,580 more used the packet path. Its share
rose from 94.2% to 96.5%. The number handled individually fell from
5,648,945 to 3,460,365. This is a 38.7% reduction in that work.
Counts of DMA grants, VU cycles and PATH1 reads stayed the same,
as did the 3,182 VIF1 rewinds and 1,395,964 cycles discarded.
Measure the complete field separately to see the effect on delivery.

#### Field timings for aligned packet ends

Both builds used the CPU renderer, the GS worker and the default
scheduler. Six pairs per scene alternated their order with other
local builds and emulator runs paused. Each replay covered 40 fields
from the same state with the same input. Rates and P95 times are
medians. Late counts are out of 240 fields per build. Spread is the
fastest rate divided by the slowest, minus one, expressed in percent.

| Scene | Before Hz | After Hz | Before P95 ms | After P95 ms | Late before / after | Spread % before / after |
|---|---:|---:|---:|---:|---:|---:|
| The Simpsons | 4.63 | 5.21 | 310.32 | 276.58 | 240 / 240 | 23.0 / 72.4 |
| Robot Wars | 5.93 | 5.57 | 220.87 | 239.15 | 240 / 240 | 116.4 / 49.1 |
| Vice City | 7.71 | 7.65 | 241.44 | 239.35 | 225 / 224 | 32.7 / 87.8 |
| San Andreas | 9.03 | 9.84 | 256.14 | 231.72 | 121 / 123 | 25.9 / 15.6 |
| Dragon Ball Z | 10.01 | 9.57 | 227.16 | 233.21 | 121 / 122 | 17.8 / 22.9 |
| Fullmetal Alchemist 3 | 15.59 | 14.58 | 139.22 | 152.55 | 130 / 128 | 32.9 / 22.2 |
| Tenchu | 11.36 | 11.88 | 109.83 | 110.72 | 240 / 240 | 23.1 / 29.9 |
| Naruto | 19.35 | 19.48 | 115.44 | 110.29 | 120 / 120 | 30.7 / 27.1 |

Both builds missed 1,437 of 1,920 deadlines. Every scene missed
deadlines and exceeded the 3% spread threshold. These measurements
do not establish a gain in end-to-end speed. Compare completed GPU
pictures with the same firmware, inputs and starting state.

#### Timing the last quadword separately

In a separate probe, VIF1 offered 444,219 final quadwords to the
individual packet routine. This excludes transfers handled by the
contiguous row copy. One in 17 of these inputs was sampled, for a
total of 26,134. On identical copies of each decoder state, four
word calls and one packet call agreed on registers, interrupt status,
remaining input and vector memory.

The following times use the calling thread's CPU clock. Each of 12
pairs per scene alternated which routine ran first, using batches
of at most 384 packets. Times are medians per final quadword.
The estimate multiplies the median paired difference by the
number of observed calls and divides by 40 fields.

| Scene | Calls | Samples | Four words ns | One packet ns | Estimated saving ms per field |
|---|---:|---:|---:|---:|---:|
| The Simpsons | 44,136 | 2,597 | 74.47 | 21.28 | 0.0589 |
| Robot Wars | 28,218 | 1,660 | 106.35 | 17.74 | 0.0628 |
| Vice City | 59,389 | 3,494 | 120.93 | 28.31 | 0.1358 |
| San Andreas | 97,937 | 5,761 | 121.30 | 24.88 | 0.2360 |
| Dragon Ball Z | 2,774 | 164 | 102.29 | 18.90 | 0.0058 |
| Fullmetal Alchemist 3 | 86,042 | 5,062 | 118.51 | 23.25 | 0.2059 |
| Tenchu | 31,994 | 1,882 | 142.97 | 39.09 | 0.0818 |
| Naruto | 93,729 | 5,514 | 168.02 | 73.92 | 0.2160 |

The packet routine used less CPU time in all 96 pairs. Every scene
had more than 3% timing variation. These estimates omit DMA dispatch,
contiguous copies, device work and waits. They explain why even a
large difference inside this routine may be hard to detect in the
[whole-field comparison](#field-timings-for-aligned-packet-ends).

#### Checking aligned packet ends

In all eight scenes, 41 consecutive picture and PCM digests, the
state after 40 fields and the final picture were identical across
the previous build, the new decoder and word-by-word lockstep.
The 40- and 180-field replays matched the earlier cold references.
The 180-field runs produced 144,144 stereo sample pairs per NTSC
scene and 172,800 per PAL scene. There were no irregular sample
counts. Sample counts do not measure underruns at an audio device.

The Simpsons and San Andreas also started from firmware on both builds. After
the movie skip in The Simpsons the garden appeared at 30,838 reads. The
original stall stopped at 29,609. The last checkpoint reached
gameplay. Each comparison below uses the same field of `0ac3314`.

| Scene | Field | Sector reads | Picture | State bytes |
|---|---:|---:|---|---|
| The Simpsons | 3,350 | 15,513 | match | match |
| The Simpsons | 6,700 | 30,838 | match | match |
| The Simpsons | 6,960 | 30,938 | match | match |
| San Andreas | 6,000 | 31,200 | match | match |

A separate Linux ARM64 run under instruction emulation agreed with
the x86-64 results on picture, sound, sample count, nonzero samples
and peak amplitude for 40 fields in each of the eight games. This
checks the two instruction sets on common inputs. It cannot measure
the performance of a mobile device.

The optional VU1 worker matched the 40-field video and PCM checks
in all eight scenes. The Android ARM64 library exported 25 Libretro
functions with 16 KiB load alignment. The iOS ARM64 Rust check passed.
Neither build check measures a physical device.

The public suite still matched 76 of 78 programs. The same two
programs differed on reserved VU0 control reads and on 15 of 208
VU1 elementary function results.

#### Processing GS commands on another thread

With `0ac3314`, the same binary processed GIF packets inline and on
the GS thread. Both used the CPU renderer. The following comparison
alternated the order in 40-field pairs. Rates and P95 times are
medians. The two late counts have a denominator of 40 times the pair
count. The last column requires both rate spreads to be at most 3%.

| Scene | Pairs | Inline Hz | Thread Hz | Inline P95 ms | Thread P95 ms | Late inline / thread | Faster on thread | Stable |
|---|---:|---:|---:|---:|---:|---:|---:|:---:|
| The Simpsons | 6 | 4.43 | 6.00 | 253.58 | 216.85 | 240 / 240 | 6 | no |
| Robot Wars | 6 | 4.18 | 5.96 | 278.58 | 219.72 | 240 / 240 | 6 | no |
| Vice City | 2 | 7.83 | 9.78 | 224.63 | 179.58 | 74 / 74 | 2 | yes |
| San Andreas | 6 | 7.59 | 8.77 | 311.67 | 256.67 | 127 / 126 | 5 | no |
| Dragon Ball Z | 6 | 7.67 | 8.52 | 285.03 | 274.73 | 122 / 128 | 6 | no |
| Fullmetal Alchemist 3 | 6 | 10.31 | 13.49 | 193.42 | 158.26 | 135 / 134 | 6 | no |
| Tenchu | 6 | 8.22 | 11.06 | 150.22 | 114.85 | 240 / 240 | 6 | no |
| Naruto | 6 | 12.30 | 17.61 | 172.65 | 136.70 | 120 / 120 | 6 | no |

The thread gave a higher rate in 43 of 44 pairs. Inline missed
1,298 of 1,760 deadlines and threaded missed 1,302. Only Vice City
was within the spread threshold. The Dragon Ball Z series resumed
after an interruption with its five completed pairs preserved.
Each scene matched lockstep on 41 field digests, the final picture
and the state after 40. CPU drawing overlaps with emulation here.
Repeat the comparison with GPU drawing and completed scanout before
deciding whether to change the default.

### VIF row arithmetic and narrow vectors

The vector interfaces now unpack complete interior quadwords for
S-32, S-16, S-8 and V2-8 and apply the existing STMOD rules to input
lanes. For example, in difference mode the second vector must add
to the first vector's result even if both arrive in the same transfer.
An input selected from ROW or COL and a write-protected lane leave
ROW unchanged. Packed V4-5 still ignores arithmetic. At this stage the word decoder
handled fill cycles, short payloads and packet ends.

The new test first failed at S-32 because the packet path declined it.
It compares every defined format against four single-word steps at a
time, including signed expansion, overflow, masks, a destination wrap
and gaps between cycles. It checks vector memory, the full register
file and the exact remaining input after each packet. A separate test
checks partial prefixes, serialized state and the final interrupt.

Over eight 40-field gameplay scenes, 1,509,764 more of the 97,835,013
words used the packet path. The number left for individual decoding
fell from 7,158,709 to 5,648,945. Of the moved words, 1,150,836 used
additive offsets and 358,928 were narrow formats in ordinary mode.
Counts of grants, DMA transfers, VU cycles and VU1 rewinds were
unchanged. The traces had no examples of difference mode or replacing
ROW with the data. Those cases rely on the differential tests.

#### Packet timings

A separate probe sampled every 79th single-quadword call, starting
with the first, up to 16,384 per scene. Contiguous multi-row copies
were outside the sample. Both decoders ran on the same 103,822
samples and agreed on memory, registers and input state. Twelve
paired measurements per scene ran at least 400,000 decodes per side,
alternating order and measuring thread CPU time. The two times
are medians in nanoseconds per quadword. The ratio is the median of
the paired earlier times divided by the new times. Wins count pairs
with less CPU time in the new decoder.

| Scene | Words moved | Samples | Earlier ns | Now ns | Ratio | Wins of 12 |
|---|---:|---:|---:|---:|---:|---:|
| The Simpsons | 169,176 | 16,384 | 22.09 | 21.63 | 1.081 | 9 |
| Robot Wars | 0 | 5,705 | 8.36 | 7.42 | 1.122 | 10 |
| Vice City | 0 | 16,384 | 20.35 | 18.40 | 1.098 | 11 |
| San Andreas | 0 | 15,047 | 16.57 | 14.76 | 1.120 | 12 |
| Dragon Ball Z | 0 | 1,150 | 6.58 | 6.15 | 1.062 | 10 |
| Fullmetal Alchemist 3 | 255,348 | 16,384 | 31.96 | 25.11 | 1.223 | 12 |
| Tenchu | 0 | 16,384 | 24.49 | 21.28 | 1.135 | 12 |
| Naruto | 1,085,240 | 16,384 | 42.41 | 31.20 | 1.352 | 11 |

The first version checked row arithmetic inside the ordinary loop.
It lost all 12 pairs in Robot Wars and 11 in Dragon Ball Z, which
only sent unmasked V4-32. In a later three-loop version the compiler
emitted an extra function call for that write. The current code keeps
the write inline, avoids shifting by a variable amount on aligned
input and separates plain packets from masks and arithmetic. When
X and Y are unmodified, it writes them together and selects only Z
and W individually. The combined change won 87 of 96 pairs. The
timing spread exceeded 3% even after repetition. These ratios describe
the isolated decoder and do not predict whole-field speed.

#### Whole-field timings for the packet decoder

The release probes used `3440a0f` and the new decoder with the
Linux CPU renderer. Each scene used the same saved state, firmware and
controller input for six pairs of 40 fields, reversing the order on
each pair. The other probes and builds were idle. Rates and P95 times
are medians of the six runs. Spread is the fastest rate divided by
the slowest minus one, in percent for the new decoder. Late counts
are totals out of 240 fields for each build and scene.

| Scene | Earlier Hz | Now Hz | Earlier P95 ms | Now P95 ms | Earlier late | Now late | Spread % |
|---|---:|---:|---:|---:|---:|---:|---:|
| The Simpsons | 5.81 | 5.82 | 218.63 | 217.39 | 240 | 240 | 26.07 |
| Robot Wars | 5.64 | 6.29 | 222.18 | 221.12 | 240 | 240 | 19.03 |
| Vice City | 8.88 | 9.16 | 204.82 | 181.63 | 223 | 224 | 16.26 |
| San Andreas | 9.45 | 9.74 | 258.70 | 229.01 | 125 | 121 | 16.99 |
| Dragon Ball Z | 9.53 | 9.41 | 240.33 | 235.05 | 121 | 120 | 23.20 |
| Fullmetal Alchemist 3 | 13.40 | 13.53 | 164.35 | 162.18 | 131 | 135 | 20.74 |
| Tenchu | 11.50 | 11.71 | 115.94 | 114.78 | 240 | 240 | 24.36 |
| Naruto | 16.33 | 15.01 | 150.56 | 158.91 | 121 | 121 | 25.99 |

All 96 runs matched the current picture and audio references, sample
counts, nonzero counts and peaks for their scenes. **Both builds
missed 1,441 of 1,920 deadlines**. Every group varied by more than
3%, even after repeating the measurements. No whole-field speedup
or slowdown is established. Naruto had the largest apparent loss
despite the largest increase in the share of packet decoding.

In a separate 40-field profiling run on the new build, Naruto had
20 fields with no draws or unpacked words and 20 with both. Their
respective median times were 6.54 and 102.14 ms. The graphics worker
spent a median of 77.44 ms on execution in the drawing fields. Those
fields had a median of 54,774 words newly handled as packets. Dragon
Ball Z also had 20 drawing fields and 20 without draws. Its medians
were 200.76 and 5.84 ms, with 190.82 ms spent by the graphics worker
in drawing fields. No words changed path in that scene. Worker and
guest execution overlap. These times cannot be added or subtracted
to deduce decoder cost. Compare the same alternating fields on a GPU
and check picture completion before changing the schedule.

#### Checking packets from power-on

Starting from firmware, the new decoder and `3440a0f` gave identical
pictures and complete states at the following checkpoints.

| Scene | Field | Sector reads |
|---|---:|---:|
| The Simpsons | 3,350 | 15,513 |
| The Simpsons | 6,700 | 30,838 |
| The Simpsons | 6,960 | 30,938 |
| Naruto | 6,675 | 16,012 |
| Naruto | 13,350 | 20,864 |

The garden was visible after the movie skip at 6,700. Naruto reached
the village with an interaction prompt at 13,350. An initial comparison
against an older archive from `b980a20` failed on state bytes even
though the five pictures matched. That archive predates several
changes, including the [pad correction](#controller-mask-queries-and-command-boundaries).
Both fresh gameplay starts gave the same video and PCM digests as
the archived starts over 40 and 180 fields.

In all eight scenes the 41 per-field video and PCM digests, the last
picture and the full state after 40 fields agreed with both `3440a0f`
and lockstep. The 40- and 180-field runs matched the current private
references. The optional VU1 worker and a separate emulated ARM64
Linux build matched at 40 fields.

Comparing controller input with idle pads over the same 40 fields
changed 31 to 38 pictures per scene. Each input variant also matched
lockstep. In Tenchu either pad alone first changed the picture at
4,207. At 4,239 only the corresponding character moved relative to
the idle run, on the left for the first pad and on the right for the
second. Driving both pads moved both characters.

A longer run used seed 1107 with randomized inputs on both pads from
each saved gameplay start. All 4,808 fields (601 per game) agreed
with the previous build and lockstep on picture and PCM. Every state
saved after 600 fields matched lockstep byte for byte. In total the
eight runs produced 4,328,640 stereo frames. Each field returned 800
or 801 at NTSC rates and 960 at PAL rates. The longest sequence of
zero stereo frames was two, about 42 microseconds at 48 kHz. These
counts cannot detect a speaker underrun. The longest sequences of
unchanged pictures spanned ten transitions in Robot Wars and seven
in Fullmetal Alchemist 3.

A separate check ran the same executable with
`OBELISK_PS2_SERIAL=1` to execute graphics on the emulation thread.
In all eight scenes, it matched the graphics worker and lockstep for
41 video and PCM hashes, the last picture and the state after 40 fields.
Test this option with the same GPU and queue settings on each side.
It controls who processes the commands. Collecting the current picture
or queuing it for later is a separate choice. Leave the optional VU1
worker disabled on both sides.

Eight fields of graphics commands per scene gave 22,825,416 entries.
Replaying them on software Vulkan at both 64 and 256 lanes produced
the same final 4 MiB of graphics memory as the CPU in all 16 checks.
Validation reported no errors. The Android ARM64 library exported
25 Libretro functions with 16 KiB load segment alignment. The iOS
ARM64 Rust check passed. These checks provide no device timings.

The public suite matched 76 of 78 programs. The differences remain
15 of 208 elementary function lines and two reserved VU0 controls.
An additional PS2SDK program used DMA to send masked signed V2-16
data through VIF1. All 64 result vectors across four STMOD modes
matched an independent integer calculation. Nine VU1 elementary
operations on 56 inputs also gave identical outputs on the previous
build, the new decoder and lockstep. These last comparisons need
independent console observations to assess accuracy.

A second PS2SDK program varied the value written, the prior VI1
value, both destination seeds and the spacing before two consecutive
reads of the reserved VU0 indices 19 and 24. Each of the three runs
reported each missing read and write once. All 16 VI1 control cases
returned the low 16 bits. All 64 reserved cases read zero in the core.
The public test instead sees `00002e30` and `00000c0c` in its one
sequence. The manual identifies both slots as reserved. Repeating
the controlled cases on a console would help distinguish retained
data from a value supplied by the unit.

A separate calculation tested signed digit recurrence in place of
rounding roots and reciprocals with a guard bit. It used a normalized
significand, one digit per step and a threshold of three quarters for
each sign. On 96 magnitudes across six instructions, using the public
ESADD results as inputs to isolate the later operations, it matched
two more reciprocal length lines but lost a previously correct
reciprocal sum. These are two scaled versions of the same length.
Without more evidence the interpreter still uses the guard bit.

### Recovering after upload conflicts

During an upload the vector interface (VIF1) can overwrite a row that
the vector processor (VU1) read or wrote during speculative execution.
To see how often the access was already in the past, a profiling build
copied VU1 immediately after each rewind, before accepting the write.
It replayed the unused portion of the old prediction on the copy, one
cycle at a time. Each step checked the same row span, including skips
and fills. The copy never supplied a result to the guest.

Over the same eight 40-field replays, 6,164 of 6,168 conflicts had
another access to the upload span in that prediction. None occurred
within its first four remaining cycles. There were 79 in cycles 5
through 32 and 6,085 later. Only four conflicts, all in Vice City,
touched the span exclusively in the past. These still need the old
values if VU1 rewinds again. There is little to gain from relaxing
the memory checks here.

The board instead predicts less work at an instruction that has
recently encountered a conflict. The affected address retains a limit
while channel 1 is armed. After an early conflict its minimum is 256
cycles. A completed run that reaches the limit adds 32 cycles, up
to 2,048. The short-term yield penalty still applies separately. The
scheduler can grant fewer cycles and outstanding work already due
takes precedence. The limit never changes guest time or state data.

A fixed 256-cycle ceiling whenever the channel was armed reduced
repeated work to 52,008 cycles but added 976,442 windows, including
166,939 in Robot Wars where the replays had no VIF1 conflicts.
A smaller recovery step of eight cycles with a 256-cycle minimum
left 755,575 repeated cycles and added 9,047 windows in the five
affected scenes. In Fullmetal Alchemist 3 alone it added 5,782.
The selected step of 32 reduced that overhead to 1,064 extra windows
in that scene. These counts measure the cost of starting shorter runs
separately from work discarded during rewinds.

| Scene | Earlier repeated cycles | Now | Change in window count |
|---|---:|---:|---:|
| The Simpsons | 823,160 | 162,336 | +104 |
| Vice City | 4,156,843 | 1,067,327 | −4,206 |
| San Andreas | 1,003,520 | 191,200 | +536 |
| Tenchu | 825,040 | 310,740 | +4,777 |
| Fullmetal Alchemist 3 | 105,360 | 98,535 | +1,064 |

The other three scenes had no VIF1 rewinds. The row counts above
come from instrumented experiments. For each replay, repeated cycles
are the sum of cycles re-executed before the conflicting write and
those discarded after it. This is distinct from elapsed time.

The replay counters in a separate metrics build confirmed the total.
VIF1 rewinds fell from 6,168 to 3,182. Replaying the useful prefix cost
434,174 cycles instead of 586,948. Discarded work fell from 6,326,975
cycles to 1,395,964. Together these dropped from 6,913,923 to 1,830,138
cycles (73.5% less) at the cost of 2,275 additional windows. PATH1
still used the undo log 80,278 times with no rewinds.

#### Alternating upload measurements

Release builds of `50fa3e8` and the new recovery rule ran six pairs of
40 fields per scene. Each successive pair reversed the running order.
The Linux CPU renderer, firmware, saved start and inputs were the
same, with builds and other probes idle. The rates and P95 times are
medians of the six runs per build. Missed deadlines are totals out of
240 per build per scene. Spread is the fastest rate divided by the
slowest, minus one, in percent for the new rule.

| Scene | Earlier Hz | Now Hz | Earlier P95 ms | Now P95 ms | Earlier late | Now late | Spread % |
|---|---:|---:|---:|---:|---:|---:|---:|
| The Simpsons | 6.51 | 5.92 | 202.42 | 208.38 | 240 | 240 | 19.05 |
| Robot Wars | 5.92 | 5.94 | 225.02 | 213.02 | 240 | 240 | 10.64 |
| Vice City | 9.20 | 9.39 | 193.60 | 186.02 | 222 | 223 | 10.21 |
| San Andreas | 9.57 | 9.38 | 244.52 | 251.94 | 120 | 122 | 16.28 |
| Dragon Ball Z | 9.64 | 9.75 | 232.77 | 221.83 | 120 | 120 | 10.25 |
| Fullmetal Alchemist 3 | 13.78 | 14.89 | 155.98 | 139.23 | 130 | 133 | 18.76 |
| Tenchu | 12.05 | 10.97 | 111.46 | 116.76 | 240 | 240 | 25.85 |
| Naruto | 17.44 | 16.43 | 127.62 | 142.30 | 121 | 120 | 16.20 |

All 96 timed runs matched their scene on picture and audio digests,
sample count, nonzero count and peak. Deadline misses changed from
1,433 to **1,438 out of 1,920**. All sixteen rate spreads exceeded
3%. The direction of the timing change remains uncertain in every
scene. In particular, both Tenchu and The Simpsons had lower median
rates despite less replayed computation. Investigate window setup,
processor time per field and completed GPU pictures on the target
hardware. No scene met the deadline requirement here.

#### Checking the recovery rule

In each of the eight scenes, all 41 fields of picture and PCM, the
final picture and the state saved after 40 fields matched the previous
build and lockstep. Both 40- and 180-field replays matched their
current private references. The optional VU1 worker and a separate
emulated ARM64 Linux run also matched at 40 fields.

Fresh boots compared the three changes starting at `d558348` with
that build. The Simpsons matched pictures and complete states at
fields 3,350, 6,700 and 6,960 with 15,513, 30,838 and 30,938 sector
reads. The garden was visible at 6,700. The two-pad Tenchu route
matched at 4,200 with 24,579 reads and split-screen play visible.

The public programs still matched 76 of 78, including 193 of 208
result lines in the failing elementary function program. The other
failure concerns reserved VU0 controls 19 and 24. The Android ARM64
library exported 25 Libretro functions with 16 KiB segment alignment.
The iOS ARM64 Rust check passed. Neither test measures device speed.

#### Two-controller stress and earlier pad replies

The private two-pad replay with seed 1107 matched lockstep on all
4,808 fields of picture and PCM (601 per scene). Each state saved
after 600 fields matched byte for byte. All fields carried 800 or
801 stereo frames at NTSC rates or 960 at PAL rates. The longest
silence was two stereo frames. Robot Wars repeated a picture across
ten successive transitions and Fullmetal Alchemist 3 across seven.
These counts describe emulator output. Speaker underruns and
presentation latency require frontend measurements.

Seven scenes also matched the earlier `0471e68` stress run. In Vice
City the first picture difference occurred at field 6,468 and the
first PCM difference at 6,798. Repeating the same input from the
same state matched the earlier run for all 601 fields at `c00d7e8`.
Starting with the [controller fix](#controller-mask-queries-and-command-boundaries)
in `d558348`, all 601 fields matched the current run. In the first
25 fields the only different pad reply was on the second port at
6,464. Query 41h now returns a zero mask in digital mode. Both
pictures at 6,468 showed the car on the street. The usual short
route did not expose this change.

### PATH1 and arithmetic field measurements

Three release probes used the CPU renderer on Linux. Base is `d558348`,
PATH1 is `d2a0a90`, and Both includes the elementary function change.
Each group played the same 40 fields using the same firmware, saved
start and controller input. Each scene ran the three builds in that
order and in reverse three times, with other builds and probes idle.
All 144 runs matched their scene's video and PCM hashes, sample count,
nonzero count and peak.

Rates and P95 times are medians of the six runs per build. The final
columns show missed deadlines out of 240 fields and the spread in rate
(fastest divided by slowest, minus one, in percent) for Both.

| Scene | Base Hz | PATH1 Hz | Both Hz | Base P95 ms | PATH1 P95 ms | Both P95 ms | Late | Spread % |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| The Simpsons | 4.68 | 4.91 | 4.30 | 302.00 | 281.41 | 324.37 | 240 | 59.31 |
| Robot Wars | 5.03 | 4.61 | 4.55 | 273.63 | 316.12 | 317.48 | 240 | 29.52 |
| Vice City | 7.63 | 7.72 | 8.18 | 224.46 | 221.68 | 212.39 | 223 | 37.88 |
| San Andreas | 9.26 | 9.13 | 9.48 | 243.63 | 241.13 | 242.12 | 124 | 8.18 |
| Dragon Ball Z | 9.87 | 9.60 | 9.63 | 230.83 | 230.80 | 232.49 | 120 | 24.66 |
| Fullmetal Alchemist 3 | 14.01 | 12.88 | 14.58 | 157.65 | 162.83 | 156.79 | 142 | 41.81 |
| Tenchu | 12.17 | 11.52 | 10.94 | 108.25 | 114.90 | 114.49 | 240 | 24.02 |
| Naruto | 18.68 | 15.39 | 16.89 | 124.98 | 148.19 | 141.58 | 120 | 32.07 |

The three builds missed 1,438, 1,436 and 1,449 deadlines out of 1,920
each. **Every scene missed deadlines.** The spread exceeded 3% in all
24 groups. There is no reliable timing gain or regression here.
Robot Wars and Naruto both had lower median rates despite using neither
the new PATH1 shortcut nor the changed polynomial operations during
profiling. Code layout and host variability remain possible factors.
Measure completed pictures on a GPU before drawing conclusions about
device speed.

### VU1 elementary function products

The VU User's Manual gives the arctangent offset as `3f490fdb` and
includes a multiplication by one before adding it to the accumulator.
The earlier code used `3f490fda` as the offset to match a unit ratio.
The interpreter now uses the documented coefficient and applies the same
reduction to each coefficient product in the sine, arctangent and
exponential sequences. When the coefficient ends in binary `11` and
the nonzero product is exactly on a 24-bit boundary, it takes the
preceding magnitude. This gives `3f490fda` for a unit ratio and
changes the result for zero from `33e70000` to the observed `33e60000`.

This is a model of a missing low correction in the multiplier. The
public examples do not uniquely identify the circuit. Applying the EE
rule to the shifted negative digit (`10`) as well moved one sine result
another bit away. Truncating every coefficient to an even word lost
previously correct results. Additional hardware tests should vary the
low bits of the input and cross normalization boundaries. P timing and
WAITP are unchanged.

The [public suite](README.md#ps2-compatibility-checks) still matched
**76 of 78** programs. The four changed result lines in `vu/lower/efu`
all moved into agreement, from 189 to **193 of 208**. Each of these
four inputs reduces to the same argument in the polynomial, so they
exercise one cancellation case. A separate firmware boot produced
the same differences. Six polynomial and nine root, length or reciprocal
lines still differ. The other failing program, `cpu/vu0_macro/transfer`,
still differs on reserved controls 19 and 24.

In eight 41-field gameplay comparisons, the new arithmetic, the
preceding build and lockstep agreed on every video and PCM digest, the
final picture and the state after field 40. A two-player Tenchu boot
also matched the earlier field 4,200 state and pictures. None of the
eight short traces reported using the changed polynomial instructions.
The direct evidence for the change comes from the hardware program.

The combined build matched all eight 40- and 180-field replays.
The Simpsons reached 30,838 reads at field 6,700 after starting from
firmware and matched the earlier state and picture at all three checks.
Both builds also matched all eight 40-field video and PCM references
under ARM64 Linux emulation. The combined Android ARM64 library
exported the 25 Libretro functions with 16 KiB segment alignment.
The iOS ARM64 Rust check passed. Metal and physical device delivery
remain unmeasured for these changes.

### First-cycle PATH1 reads

The graphics interface takes a quadword from VU1 memory before the
microinstruction of the same cycle writes it. A speculative run keeps
the value from before the first store to each row. If PATH1 hits that
row at the very start of the run, the saved quadword is exactly what
it needs. Even a second read in the same call can be too late. It
still goes through the overlap check.

A directed test overwrites one row twice. The first read sees 11 and
leaves seven of eight cycles in the window. The old code discarded the
whole window. The next read sees 22 through a rewind, then the second
store leaves 33. A separate test starts a packet at the last row and
crosses the wrap into a conflicting row during an upload.

Independent counters on identical 40-field replays compared `d558348`
with this change. All 47,975 PATH1 rewinds occurred before any of the
predicted cycles had retired. The other six scenes had no PATH1 rewinds
in either run. All eight matched their video and audio digests.

| Scene | Earlier PATH1 rewinds | Now | Earlier cycles discarded | Now |
|---|---:|---:|---:|---:|
| The Simpsons | 42,184 | 0 | 15,495,821 | 0 |
| Dragon Ball Z | 5,791 | 0 | 1,866,476 | 0 |

A separate profiling run counted 72,986 reads from the log in
The Simpsons and 7,292 in Dragon Ball Z. More reads hit the log than
previously forced a rewind because keeping a window changes where
later windows begin. None of these eight short runs needed the fallback
for a later read. The directed test above exercises that fallback.

The sum of cycles in VU1 windows fell from 562,130,327 to 544,816,005.
The old path also executed one single cycle outside those windows per
rewind. Including those cycles gives a reduction of 17,362,297 executions.
VIF1 caused the same 6,168 rewinds, 586,948 replayed cycles and 6,326,975
discarded cycles in both builds. The guest clock is unchanged. The
[`ps2-metrics` counters](README.md#measure-a-gameplay-replay) separate
the two sources of rewinds.

All eight games matched the previous build and single grants in
41 individual video and PCM digests, the final picture and the full
state saved after 40 fields. The 40- and 180-field replays matched
the earlier cold-start digests, sample counts and peaks. No field
returned an unexpected sample count. San Andreas still produced a
run of two silent stereo frames. A separate 40-field replay with the
optional VU1 worker matched all eight pairs of digests. Without a
frontend these checks cannot detect an audio device underrun.

Fresh firmware boots matched the earlier pictures and complete
states in The Simpsons at fields 3,350, 6,700 and 6,960 and in
two-player Tenchu at 4,200. The movie skip reached the garden
with 30,838 sector reads at 6,700. The public hardware suite
still matched 76 of 78 programs with identical differences.
The Android ARM64 library exported 25 Libretro entry points and
used 16 KiB segment alignment. The iOS ARM64 Rust check passed.
Neither check measures device speed.

### VIF and controller field measurements

A single series compared the previous implementation (`63a214d`),
the VIF change (`c00d7e8`) and the VIF plus controller changes.
Each group ran all three builds in that order, then in reverse.
Each used the same 40 fields, firmware, saved start, buttons and
sticks. Other checks and builds finished before timing. Every
scene needed the full six repeats per build. All 144 runs agreed
within their scene on video and audio digests, sample count,
nonzero count and peak amplitude.

The table lists median fields per second and the median of six
per-run P95 times. The last column counts missed deadlines in the
combined build out of 240 fields per row. These measurements use
the CPU renderer on Linux.

| Scene | Before Hz | VIF Hz | Both Hz | Before P95 ms | VIF P95 ms | Both P95 ms | Late |
|---|---:|---:|---:|---:|---:|---:|---:|
| The Simpsons | 5.95 | 6.09 | 5.36 | 220.26 | 202.71 | 234.48 | 240 |
| Robot Wars | 6.37 | 5.60 | 6.26 | 198.19 | 219.86 | 211.17 | 240 |
| Vice City | 9.21 | 9.06 | 8.85 | 176.24 | 202.19 | 179.48 | 222 |
| San Andreas | 9.71 | 9.81 | 10.34 | 221.24 | 232.54 | 223.82 | 121 |
| Dragon Ball Z | 9.60 | 10.13 | 9.66 | 224.32 | 226.31 | 225.52 | 124 |
| Fullmetal Alchemist 3 | 13.92 | 14.82 | 13.64 | 162.24 | 152.85 | 156.88 | 134 |
| Tenchu | 11.08 | 11.87 | 11.63 | 115.60 | 112.96 | 109.38 | 240 |
| Naruto | 15.86 | 16.15 | 18.81 | 145.07 | 143.79 | 120.32 | 120 |

The three builds missed 1,441, 1,438 and 1,441 deadlines respectively
out of 1,920 each. **None met the field budget.** The fastest
and slowest rates differed by more than 3% in all 24 groups of six.
Both gains and losses remain inconclusive. In particular, less time
spent on a VIF sample did not guarantee a faster field in Robot Wars.
Measure complete pictures and queued submission separately with
hardware graphics before attributing the change to either code path.

### Controller mask queries and command boundaries

[PS2tek, SIO2 command 41h](https://psi-rockin.github.io/ps2tek/#sio2controllercommands)
specifies a zero payload for a digital pad. The previous responder
advertised analog data after the driver switched a DualShock 2 to
digital polling. Two other cases could return data from the wrong
command. A one-byte packet retained the previous command byte and a
rejected command allowed a later parameter to act as the command.

The directed tests failed on the digital response and on a rejected
command followed by a configuration sequence. They now check the
switch back to analog, an address-only transfer and a valid poll
after the rejection. The synthetic release probe sent two unknown
commands twice each, one before and one after entering configuration
mode. It reported each once with `reference`, with the debug hooks
and with lockstep. Configurable subsets of pressure data and hardware
behavior on malformed transfers still need checks.

In a fresh two-controller boot of Tenchu, 448 pad exchanges occurred
in the first 240 fields. Exactly two replies changed from `c00d7e8`.
Each controller had been set to digital and answered one 41h query.
All 448 updated exchanges agreed with lockstep. Every picture and
audio buffer agreed in all three runs.

The field 4,200 snapshot had the same picture, program counters
and 24,579 sector reads as before. Both boots through field 4,200
produced 4,032,960 stereo frames. Seven of the 42,029,055 state
bytes changed. A separate power-on run
with only the VIF change had no byte differences. Treat the controller
response as a compatibility change. Starting from the new state,
lockstep matched every picture and audio buffer for 41 fields and all
state bytes at 4,240. The 40- and 180-field digests matched the earlier
references. The longer replay changed the picture at every transition.

The Simpsons still reached 30,838 reads at 6,700 after a movie skip.
The pictures at 3,350 and 6,700 and the garden at 6,960 matched the
earlier boot. The snapshots differed by five, four and four bytes
respectively. From that new 6,960 state, all 41 pictures and PCM
buffers and the state at 7,000 matched lockstep. Both replay digests
agreed with the references at both lengths. The longer run had 164
picture changes in 179 transitions.

All eight shared starts matched the preceding decoder build and
lockstep field by field over 41 fields, including every save byte
at the 40-field boundary. Both gameplay lengths matched the cold
references. No PCM buffer had an irregular length. A separate
40-field run in each scene with debug hooks omitted and another
under AArch64 emulation matched the same video, audio, sample counts,
nonzero counts and peaks. The public suite matched 76 of 78 programs
with the same two differences.

The Android ARM64 library linked for API 24 with 25 Libretro exports
and 16 KiB load segment alignment. The iOS ARM64 Rust check passed.
Neither check exercised presentation or audio playback on a phone.

### Masked and three-component VIF transfers

The packet decoder now handles masked vectors and the 8- and 16-bit
three-component formats. A mask can keep a component or select a row
or column even when the preceding vector spanned two transfers. The
fourth component of a triple follows the word decoder's convention.
Only bits remaining in the word containing Z are available. At a word
boundary W is zero. The fourth component remains undefined by the
format. This change preserves the existing behavior.

A directed test first failed because the previous implementation
declined the first masked packet. It checks signed and unsigned input
at four starting positions across six successive quadwords. Each
transfer has to leave the same vector memory, registers, destination,
cycle and residual bits as four calls to the word decoder. Separate
tests exercise stalls, interrupts, fill and row updates.

Counts below cover 40 gameplay fields per scene. The same states,
firmware and controller routes were used with `63a214d` and the changed
decoder. Both processed 97,835,013 input words. Counts agree by VIF,
format, mode and fill setting. The quadword path absorbed 30,328,056
words previously handled one at a time. The total on the word path
fell from 37,486,765 to 7,158,709. All counted transfers used VIF1.

| Scene | Total words | Single words before | Single words after | Moved into packets |
|---|---:|---:|---:|---:|
| The Simpsons | 21,531,233 | 17,043,281 | 959,729 | 16,083,552 |
| Fullmetal Alchemist 3 | 9,745,241 | 4,019,877 | 2,131,213 | 1,888,664 |
| Tenchu | 22,745,400 | 10,020,280 | 758,040 | 9,262,240 |
| Naruto | 6,569,959 | 3,872,451 | 1,721,147 | 2,151,304 |
| Dragon Ball Z | 10,118,252 | 571,172 | 571,172 | 0 |
| Robot Wars | 14,968,400 | 239,936 | 239,936 | 0 |
| Vice City | 6,743,904 | 1,173,196 | 324,976 | 848,220 |
| San Andreas | 5,412,624 | 546,572 | 452,496 | 94,076 |

In The Simpsons, masked V3-32 alone accounted for 9,081,608 of
the moved words. V3-16 and V3-8 together accounted for 7,166,720
in Tenchu. The two unchanged scenes used only V4-32. Across the
eight scenes, 1,509,764 single words were still inside packets.
The rest included headers sharing a transfer with data and the final
words that can raise an interrupt. These counts measure decoder work.
They do not predict the change in field time.

The first mask loop added work to the unmasked V4 path. On a sample
of transfers from each scene, both of the V4-32-only cases took about
1.5 times the earlier decoder time. Two changes address that cost.

* Unmasked V4-32 and V4-16 always emit one and two rows respectively
  per quadword, including when the first row had already started.
* Inside a DMA run that passed the existing hazard checks, unmasked
  V4-32 with CL equal to WL can copy contiguous rows. The copy preserves
  a partial row at both ends and splits at the end of vector memory.
  A directed test compares four prefix sizes, four cycle settings and
  three successive runs with single words. A stride disables the copy.

Across 320 fields the copy covered 8,470,000 quadwords in 452,673
runs. A separate instrumented replay sampled every 139th run or
individual payload up to 16,384 samples per scene. In 80,260 samples
the old and new decoders left the same vector memory, registers,
address, cycle, count and pending bits. Each pair below replays the
same inputs through both decoders in one process, alternating the
order. The ratio is the median of old over new thread CPU time.

| Scene | Quadwords copied | Runs | Sampled operations | Ratio | Faster pairs out of 8 |
|---|---:|---:|---:|---:|---:|
| The Simpsons | 117,403 | 33,879 | 16,384 | 2.10 | 8 |
| Fullmetal Alchemist 3 | 427,287 | 82,462 | 11,673 | 1.56 | 8 |
| Tenchu | 2,216,928 | 46,740 | 16,384 | 2.21 | 8 |
| Naruto | 99,204 | 8,765 | 10,023 | 1.33 | 8 |
| Dragon Ball Z | 2,295,978 | 185,131 | 1,986 | 3.20 | 8 |
| Robot Wars | 3,231,478 | 79,684 | 3,816 | 4.37 | 8 |
| Vice City | 30,341 | 5,468 | 11,366 | 1.22 | 8 |
| San Andreas | 51,381 | 10,544 | 8,628 | 1.04 | 5 |

Both V4-32-only cases favored the copy in all eight repeats. The
San Andreas result is inconclusive. At least one implementation
varied by more than 3% in each scene. These measurements isolate
decoding on samples while other work was running. They exclude the
rest of each field and cannot establish a sustained field rate.

After the contiguous copy was added, all eight scenes agreed with
`63a214d` and lockstep for every picture and PCM buffer over 41 fields
and the full state after 40. Lockstep can use the packet decoder for a
single DMA grant, so the tests against single words are also necessary.
Both replay lengths (40 and 180 fields) matched the cold reference
digests. The longer runs produced 1,296,432 stereo frames with no
irregular buffers. The public hardware suite retained the same 76
matches and two differences. The full check had 3,199 test passes
across configurations, 44 ignored and five core conformance passes.

Two fresh boots with the completed decoder also matched the cold
references from `b980a20`. The Simpsons reached 30,838 reads at field
6,700 after skipping the movie and reached the garden. The snapshots
at 3,350, 6,700 and 6,960 were byte identical. In Tenchu the second
controller joined during startup. The states at 2,100 and 4,200 were
identical, including all 42,029,055 bytes of the later state. Both
gameplay pictures matched the reference files.

### Field delivery and EE registers

All eight saved scenes produced 40 fields with the same picture
and audio digests, stereo frame counts, nonzero counts and peak
amplitudes with the new probe counters enabled. Each NTSC field
produced 800 or 801 stereo frames and each PAL field produced
960. No run contained more than one consecutive zero stereo frame.
These are samples produced by the emulator. A late field can still
leave the host audio device without data. The [delivery counters](README.md#read-the-numbers)
also report the slowest field and the longest sequence of misses.

A second check loaded **all eight states from fresh boots of
`b980a20`** with the updated scheduler and probe. Every 40- and
180-field video and PCM digest agreed with its cold reference.
Each replay also matched lockstep on 41 pictures and audio buffers
and all save bytes after 40 fields. Over the eight 180-field replays
the core produced 1,296,432 stereo frames. No field had an irregular
buffer length. The longest consecutive silence was two stereo frames.
The CPU renderer missed 1,191 of 1,440 deadlines in concurrent runs
that also included compilation and tests. Use the isolated alternating
measurements for scheduler comparisons. A repeat of the public suite
still matched 76 of 78 programs with identical differences.

A longer run from each of those starts used two controllers and
seed 1107 on `0471e68`. Every picture and PCM buffer in all 4,808
fields agreed with lockstep. The eight complete machine states
matched at the 600-field boundaries. The 601st field checks the next
output. All 4,328,640 stereo frames were in buffers of the expected
length. The longest silence was two stereo frames. Robot Wars
repeated an image for ten transitions but changed in 590 of 600.
These are short input sequences, about ten or twelve seconds each.
They do not check completion of a mission or sustained playback.
The CPU renderer missed 4,047 deadlines while other jobs were active,
including pauses for conformance checks. Exclude these timings from
performance comparisons.

The ARM64 Linux probe under emulation reproduced the 40-field
video and PCM hashes of all eight cold references on `0471e68`.
In a separate check of four fields per scene, the graphics streams
contained 11,398,082 entries in total. Both 64 and 256 draw lanes
on software Vulkan reproduced the CPU renderer's final 4 MiB of
graphics memory in each scene, with no validation errors. The
source runs also matched the lockstep picture and PCM digests.
An Android ARM64 library linked with 25 Libretro exports and
16 KiB load alignment. The iOS ARM64 Rust check passed. These
checks do not measure native performance, display or playback.

In a cold run of a separate arithmetic program, firmware accessed
FBRST and the simplified COP0 debug register. [FBRST support](#vector-unit-stops-and-resets) came later.
Repeated reads of reserved indices 19 and 24 each produced one
report. The arithmetic program printed the same results as before.
In 40 gameplay fields Vice City selected event 6 of PCR1. The EE
Core User's Manual, table 7-1, identifies it as a data-cache miss.
The core counts processor cycles but has no miss model. The other
seven saved replays made no new unsupported counter selections.
A selection alone does not establish whether a program uses the count.

The synthetic test failed on the old probe, which reported none
of the ten accesses and events. One early implementation reported
event 16, which means no event. The corrected version passed in
release with and without debug support and in lockstep. The CPU
and vector register behavior is unchanged.

### Scene checks after firmware startup

Eight independent boots with the default scheduler and CPU renderer
used four regional firmware versions. This group includes expansion
registers, with ROM0 and matching settings where available. It predates
the optional module banks. The table lists observations from the first
scene picture. For The Simpsons the read counter was sampled at
6,700, before the gameplay state at 6,960.

| Scene | Start field | Sector reads | Visible checkpoint |
|---|---:|---:|---|
| The Simpsons | 6,960 | 30,838 | Garden with both characters and HUD |
| Robot Wars | 9,600 | 55,201 | Arena visible, picture stalled |
| Vice City | 6,450 | 37,505 | Driving the Admiral |
| San Andreas | 6,000 | 31,200 | Bicycle in the alley |
| Dragon Ball Z | 10,350 | 22,344 | Fight and hit counter |
| Fullmetal Alchemist 3 | 7,200 | 27,428 | Street encounter with both health bars |
| Tenchu | 4,200 | 24,579 | Two-player split screen and countdown |
| Naruto | 13,350 | 20,864 | Village and talk prompt |

Robot Wars reached the arena and then stalled. In 180 fields there
were zero changes across 179 picture transitions despite continuing
PCM output. The other seven routes changed picture at least 89 times.
The earlier active arena state still changed at each transition. A
matching save or a visible arena alone cannot serve as a pass criterion.

In each scene the optimized path and lockstep matched picture and
PCM digests for 41 fields and the complete save after 40 fields.
Over 180 fields, all eight video digests differed from the archived
references. Three PCM digests agreed, for Dragon Ball Z, Fullmetal
Alchemist 3 and Tenchu. The arithmetic, rendering and boot paths have
changed since those references. Preserve both sets until the changes
are checked against console output. Parallel execution makes these
checks unsuitable for timing conclusions.

A separate boot of The Simpsons with display feedback and the updated
VU elementary functions reproduced the earlier states byte for byte
at fields 3,350, 6,700 and 6,960. The three pictures also matched.

### VU1 worker

The probe can predict sections of a VU1 program on a second thread.
It snapshots a bounded prefix of a VIF1 transfer and resumes long chains
as results drain. In MFIFO mode it follows inline data across wrap only up
to the producer. The board performs the real DMA, VIF launches, kicks and
interrupts. It checks the microcode revision, launch and kick order,
cycle budget, pipeline, registers and every touched input quadword before
copying any result. A late or different result leaves the interpreter
in charge. Accepted stores can still be undone on a PATH1 or VIF1 conflict.

A first attempt only used channel starts and skipped MFIFO. In 40 fields
of each scene it supplied no work in five scenes and below 4% of VU1
cycles in the other three. After continuing chains, following the ring
and matching the kick within a launch, a second 40-field pass gave the
following counts. All eight picture and PCM digests matched the previous
implementation on the same input states.

| Scene | Cycles accepted / VU1 cycles |
|---|---:|
| The Simpsons | 30.2% |
| Robot Wars | 28.3% |
| Vice City | 4.2% |
| San Andreas | 18.5% |
| Dragon Ball Z | 34.5% |
| Fullmetal Alchemist 3 | 20.2% |
| Tenchu | 5.0% |
| Naruto | 23.8% |

The numerator includes accepted work that may later be rewound. Arrival
order depends on scheduling. These ratios do not measure a speedup.
The worker stays off by default. See the [probe instructions](README.md#ps2-debug-build)
for the switches and counters.

A cold boot of The Simpsons on `f476732` with the worker enabled reached
30,838 reads at field 6,700. Both the state and the picture at that field
and at 6,960 were byte-identical to the earlier cold run without the
worker. From 6,960 the 40- and 180-field gameplay replays also agreed
on video and PCM. The longer replay produced 144,144 stereo sample frames.
These comparisons predate the arithmetic changes below.

#### Alternating worker measurements

This run included the arithmetic, texture and USB changes below. It
used the software GS with the same eight saved scenes. Each pair ran
40 fields without the worker, then 40 with it, on the same debug-enabled
release binary. Every scene reached six pairs because the range of
rates exceeded 3% of the minimum. Within each scene the timed replays
agreed on video, PCM and sample count.

Every cell lists **worker off / on**. Rates and per-run P95 field
times are medians of six runs. Late fields are totals out of 240 per
mode. Spread is the difference between fastest and slowest rates as
a percentage of the slowest rate.

| Scene | Fields/s | P95 ms | Late | Spread % |
|---|---:|---:|---:|---:|
| The Simpsons | 5.79 / 5.58 | 229.68 / 208.88 | 240 / 240 | 19.4 / 9.3 |
| Robot Wars | 6.50 / 6.13 | 207.91 / 204.82 | 240 / 240 | 34.8 / 21.1 |
| Vice City | 9.28 / 9.01 | 157.32 / 151.88 | 240 / 240 | 13.7 / 10.8 |
| San Andreas | 11.34 / 10.55 | 217.39 / 219.82 | 125 / 124 | 26.5 / 13.2 |
| Dragon Ball Z | 10.96 / 9.54 | 204.08 / 221.11 | 120 / 120 | 11.4 / 17.4 |
| Fullmetal Alchemist 3 | 13.88 / 12.64 | 152.25 / 156.28 | 135 / 132 | 24.5 / 9.5 |
| Tenchu | 11.72 / 10.63 | 109.54 / 115.89 | 240 / 240 | 38.5 / 33.3 |
| Naruto | 16.88 / 15.38 | 145.47 / 143.12 | 120 / 120 | 17.0 / 10.7 |

No run met the zero-miss requirement. Rates with the worker were
lower in all eight medians, but the variation prevents a reliable
speed estimate. Accepted VU1 cycles still cost a snapshot, scheduling
and validation. Late predictions duplicate work and a software GS
already competes for execution time. Keep the worker opt-in until a
GPU-backed comparison measures a benefit.

Separate checks compared the normal path, the VU1 worker and lockstep
for 41 fields per scene. All matched on each field of video and PCM,
the final picture and the bytes saved after 40 fields. An additional
two-player run in Tenchu used seeded button and analog inputs for 240
fields. The worker and lockstep matched through the next field and
the state at field 4,440. These checks cannot establish audio delivery
or controller response on a physical device.

### Disc identification and controls

A cooked CHD can contain a CD volume even when its container carries the DVD
tag. The original probe reached the firmware browser after two guest reads
in Robot Wars. Applying the same disc layout checks used for ISO images let
the CHD boot directly. The states and pictures at fields 500 and 1,000
agreed with the extracted image. The cold run reached the arena at 9,600.
Replays of 40 and 180 fields matched the earlier picture and PCM digests.

Tenchu reached split-screen play after scripted input on both controllers.
The 40 and 180 field PCM digests matched. Video differed from the recorded
references at both lengths. Reloading the same state for the first 40 fields
on the original build and in lockstep gave the same local pictures and
sound. That comparison does not establish cross-platform agreement. Keep
the existing references until the cause is known.

These were software-rendered correctness runs sharing CPU time with other
jobs. None establishes a sustained field rate or measures audio delivery
by a frontend.

### Scheduling and timer edges

A directed PATH1 test found that a grouped VIF1 upload could still be
pending when VU1 started a second speculative run. The run now returns
after the conflicting cycle. The scheduler applies transfers in guest order
before attempting another group. Four separate tests exercise the DMA tag,
DMA payload, EE code page and VU flag guards. Each failed with its guard
removed.

In The Simpsons, a cold boot of `3a468ae` stopped issuing reads at 29,609
by field 6,514 and stayed there through 6,700. The last 19 sectors were
present byte for byte in EE memory. The loading thread armed a 60-line
alarm and went to sleep. The firmware uses timer 3 with HBLANK as the
clock, compare enabled and overflow interrupts disabled. When the target
straddles the counter wrap, the firmware first asks for a comparison at
zero. The previous code could only see a match when the old count was
strictly below the target. No unsigned count is below zero.

The timer now compares at the transition from 0xffff to zero. Compare and
overflow have independent enables and sticky flags. Clearing INTC alone
cannot produce another edge. Tests cover the HBLANK sequence and all three
divided clocks, including zero-return mode.

With the same buttons, the parent `d8458ea` reached 30,838 reads and the
garden at field 6,700. Replaying the broken build's state from field 6,500
with only the timer change resumed reads at 6,518 and reached the same
sector count and scene. An uninterrupted boot with the timer fix on top
of `6e5a310` also reached 30,838 reads through field 6,700. The last
picture matched the corresponding replay from the hardware-corrected
build's own field 6,500 state. A second cold run with the EE and VIF
corrections continued through the garden and reached the first gameplay
input at field 6,960. These checks exercise one movie skip and one load.

### Disc formats and hardware comparison

An independent encoder produced CSO and ZSO copies of a 220,170-sector
disc. Each decoded sector matched the ISO. Replaying the same 40 fields
from CHD, CSO and ZSO gave identical scanout, PCM and final pictures.
For discs larger than a single-layer DVD, two valid ISO volumes can
identify an asymmetric layer boundary. Synthetic tests check the boundary,
a corrupt descriptor, reset and tray changes. Images without that evidence
retain the midpoint estimate and report `DVD-layer-break`. A physical
dual-layer reference remains untested.

The [hardware comparison](README.md#ps2-compatibility-checks) matched
55 of 78 programs initially and 70 of 78 after correcting EE integer and
floating-point behavior, branch delay slots, VU transfers, DMA addressing
and VIF unpacking. After correcting the performance register selectors
and allowing forward DMA to fill a VIF input FIFO during an interrupt
stall, a fresh run on `6e88b4b` matched **72 of 78** (49 of 55 EE and
23 of 23 IOP). It used the shared firmware startup state described in
the runner instructions. At that point the mismatches were the EE
floating-point branch delay, multiply/divide and square-root programs,
VU0 control transfers, the VU addition program and the EFU program.

### EE multiplier operand order

The [public test runner](README.md#ps2-compatibility-checks) matched
**76 of 78** programs after the change, up from 75. This includes 53
of 55 EE programs and all 23 IOP programs. The remaining differences
are the reserved register reads in `cpu/vu0_macro/transfer` and the
19 result lines in `vu/lower/efu`. A separate run from power-on also
matched `cpu/ee_fpu/muldiv`. The earlier results below are preserved.

For `MUL.S`, multiplying `3f800000` by `3fffffff` produces `3ffffffe`
on the console. Reversing the operands gives `3fffffff`. A symmetric
multiply followed by truncation gave the latter both times. The EE Core
User's Manual describes a Booth multiplier with a Wallace tree. The
[interpreter](../crates/cpu-r5900/src/float.rs) approximates a lost
correction in its low partial product. When the low Booth digit of Ft
is negative and the exact nonzero result is on a 24-bit boundary, the
model takes the preceding magnitude. It uses the same product for
MUL, MULA, MADD, MADDA, MSUB and MSUBA. The VUs are unchanged.

This reduction rule is inferred. In a separate test program varying
operand order, low bits and signs, 10 of 64 products differed between
the two emulator builds, each by one bit of precision. Eight of the
64 multiply-add results with an accumulator of −1 differed. That
program needs independent console measurements. The public comparison
alone cannot settle cancellation or the handling of other partial
products.

With the same eight starting states used for `ca9b4ee`, all eight
180-field video digests changed. Four PCM digests changed, in The
Simpsons, Robot Wars and both GTA scenes. The sample counts and
numbers of changing pictures stayed the same. For each scene the
updated optimized path and updated lockstep path matched for 41
fields of picture and PCM hashes and the complete state after
40 fields. These are checks of a hardware change. The same differences
would disqualify a scheduling optimization.

On field 180 of those same replays, Robot Wars differed at 300,130
of 327,680 pixels. The robots moved differently during a collision.
The last pictures in Naruto, Fullmetal Alchemist 3, Dragon Ball Z
and Tenchu differed at 0, 3, 30 and 36 pixels, respectively. A final
picture can agree even if earlier pictures differed. An emulated
AArch64 run matched the x86-64 picture and audio digests, sample
counts and peaks in all eight scenes over the first 40 fields.
This checks the two instruction paths, without measuring phone speed.

The following replays used a fresh boot with the multiplier change.
The read count for The Simpsons is from field 6,700. The first
field of gameplay is 6,960. Each row covers 180 gameplay fields.
The last two columns give the video and audio digests.

| Scene | Sector reads | Picture changes out of 179 | Stereo frames | Video | PCM |
|---|---:|---:|---:|---|---|
| The Simpsons | 30,838 | 164 | 144,144 | `2e53aa41a82d3200` | `8f1d22c2a5092c78` |
| Robot Wars | 55,268 | 179 | 172,800 | `246ea0b2a9df95e7` | `708893c56709eba2` |
| Vice City | 37,502 | 178 | 172,800 | `c8443956494fbb01` | `ea300fa4aeb8daab` |
| San Andreas | 31,200 | 89 | 172,800 | `4440033438f0fa78` | `d20788ee8d02741c` |
| Dragon Ball Z | 22,344 | 89 | 144,144 | `3c8b2181aa9964a4` | `00e03532e742be80` |
| Fullmetal Alchemist 3 | 27,428 | 89 | 144,144 | `eea5ea007dcea6cc` | `1e9aa27151e19def` |
| Tenchu | 24,579 | 179 | 172,800 | `2db8f4d3cabf2c4c` | `92c6f13aee5fac75` |
| Naruto | 20,864 | 90 | 172,800 | `36a877cfd54cc939` | `34b406dc0a652ed5` |

The garden and village remained recognizable. In Vice City the car
reached the storefront. In San Andreas the character ran along
the alley past the bicycle. Dragon Ball Z progressed from a seven-hit
sequence to a knockdown. Fullmetal Alchemist 3 reached the street
and a talk prompt. Tenchu kept both views active as the countdown
advanced. The two robots were in different positions at the arena
checkpoint. Identical inputs
can produce different trajectories after a numerical correction.
Compare against hardware before interpreting that change as better
or worse. These concurrent runs do not measure a speedup.

### Arithmetic and control transfers

A fresh comparison with the same firmware and startup method matched
**75 of 78** programs (52 of 55 EE and 23 of 23 IOP). Three formerly
failing outputs now match. The EE square-root comparison includes
reciprocal roots of signed zero and extended exponents. The nested
branch comparison distinguishes ordinary and likely COP1 branches.
The VU addition example no longer loses a bit when subtracting a term
outside the alignment window.

| Different before the multiplier change | Evidence |
|---|---|
| `cpu/ee_fpu/muldiv` | The tested divisions agree. Some products and accumulations differ by a low bit |
| `cpu/vu0_macro/transfer` | Reads of reserved registers 19 and 24 |
| `vu/lower/efu` | 19 of 208 result lines differ, down from 54 after the first polynomial implementation and 113 before it |

The divider uses a guard bit on narrowing. For the tested reciprocal
roots the closest model rounds the root and reciprocal separately, then
multiplies with truncation. This is an inference from the output data.
The branch rule outside the measured nested sequence and the exact
rounding at the edge of the VU alignment window need additional hardware
examples. The VU1 elementary functions use the coefficient tables and
operation order in the VU User's Manual. Each addition aligns its
operands with one guard bit before cancellation. The offset for the
arctangent and exponential is added before the final product. The
unit-ratio arctangent uses the observed truncated value of π/4.

A repeat of all 78 programs still matched 75. A separate power-on
run of the EFU test gave the same 19 discrepancies. All 154 previously
matching values still agreed with the reference. Ten remaining differences
involve the polynomials and nine involve roots, reciprocals or lengths.
The polynomial and divider rounding and the latency of P remain
incomplete. The probe reports each approximate EFU operation once.

With the earlier divider and arithmetic changes, the eight saved scenes each matched lockstep
for 41 fields of picture and PCM, plus the state saved after 40 fields.
This compares two execution paths using the same arithmetic. All eight
40-field picture digests changed relative to the earlier divider. Two
PCM digests changed, in The Simpsons and Vice City. The sample counts
were unchanged. The historical reference hashes are a separate comparison.

A comparison checks the emitted text. It does not prove interrupt timing or
coverage of untested hardware. For the VIF1 range change, paired short
runs in Robot Wars and Tenchu agreed field by field in video and audio.
Their end states also matched lockstep byte for byte. The timing benefit
needs a separate measurement.

### Boundaries of the latest changes

* The two remaining VU0 transfer mismatches are reads of reserved
  registers 19 and 24. The status write mask and the 23-bit random
  register readback now agree with hardware. Returning the reference
  constants for the reserved registers would conceal an unknown behavior.
* A VIF interrupt holds the decoder. A normal forward transfer can keep
  filling the input queue until it reaches eight or sixteen quadwords.
  Cancelling the stall releases those words in order. Queued data travels
  with a save state. Empty queues keep the old encoding. Tags, MFIFO and
  reverse transfers still use the conservative stall path.
* Idle-channel address and count writes stay inside an EE burst. The
  MFIFO producer pointer, channel starts and writes to running channels
  stay at bus boundaries. A masked INTC acknowledgement at the first
  cycle cannot clear an edge from a later cycle. Separate replays of
  Robot Wars and Tenchu matched the prior path and lockstep in 21 field
  digests, the last picture and a state saved after 20 fields.

### Firmware module banks

The EE and IOP share the optional ROM1 and ROM2 contents at physical
addresses `0x1e000000` and `0x1e400000`. These correspond to the
uncached aliases used by PS2SDK addrom2. A firmware scan of an
unpopulated window still reads zero on the IOP. The probe reports
`IOP-ROM-unbacked` once per affected bank. EROM and electrical behavior
past the last byte remain unverified. Tests cover both buses, writes to
the read-only mapping, missing and malformed files, and state identity
with different bank contents or positions.

With the same PAL firmware, each of two cold boots previously reported
2,048 unmapped IOP addresses during the firmware scan. With the matching
banks attached, neither reported an unmapped IOP read or an unbacked bank.
Vice City reached the driving scene with 37,505 sector reads at field
6,450. San Andreas reached the bicycle with 31,200 at field 6,000.
The sector counts matched the earlier boots at both the halfway and
gameplay checkpoints. Installing different firmware components can
change guest execution even when the starting picture agrees.

With the modules attached, both games matched lockstep for 41 fields
and the state after 40. Compared with the boots without modules, San
Andreas retained both PCM digests. Its first picture change at field
6,002 averaged 0.00002 per RGB channel on a 0 to 255 scale. Field
6,179 matched exactly. Vice City changed both picture and PCM digests
at 40 and 180 fields. Mean absolute RGB channel differences were
0.021 at field 6,450 and 0.309 at 6,629. Both runs delivered 172,800
stereo frames in 180 fields. These comparisons cannot select the
correct waveform.

A third Vice City boot kept the new code and presented only ROM0 and
its settings. Its field 6,450 picture and full state matched the original
boot without the modules byte for byte. The ROM1 scan emitted one
missing-bank diagnostic. This isolates the observed difference to the
attached firmware data.

### GS display feedback

The PCRTC samples the merged output or the second display circuit into
a 32-bit surface in local memory. The EE scheduler latches EXTWRITE at
the start of a field and samples at the end of each selected line.
The final line sets EDWINT in CSR. IMR and the normal GS interrupt edge
detector determine whether the EE gets an interrupt. Stopping leaves
the current field active. FLUSH cancels the in-progress transfer and RESET
also clears the enable. A partial field retains its beam position across
a disc request or state restore. Older states imply no active transfer.

This is a scanline approximation of the GS User's Manual, sections 5.2
and 5.3. It works without a host presentation. With EXTWRITE disabled
there is no feedback transfer and no additional GPU synchronization.
When enabled, software reads the pages needed by a row after earlier GIF
commands, stages that row before an aliasing write, and marks the
destination dirty for subsequent draws. Later rows can see intervening
writes. The model uses studio-range YCbCr and rounded integer conversion.
Verify exact conversion, field parity, beam origins and writes that race
a scanline on hardware. The legacy packed display mode is unsupported.
The probe reports invalid sources and rectangles that fail to complete.

In the new test without host scanout, CSR bit 4 stayed clear before this
change. The write, interrupt and acknowledgement now pass. Other tests
cover distinct source and destination strides, interleave, color and
alpha selection, aliasing, GS recording replay and mid-field state.
With Vulkan validation on a software implementation at 64 and 256 lanes,
two queued surfaces were a source and a target of the transfer. Another
draw read the modified target as a texture. The result matched software
replay across all of local memory. This is a correctness check only.

From the same eight saved scenes, the previous build, this change and
lockstep agreed in each scene on 41 field hashes for picture and sound,
the state saved after 40 fields and the last picture. No scene requested
display write-back. The directed tests supply the positive coverage.

### Intermittent image uploads

A firmware boot of Robot Wars on `84ee147` stalled in the arena with
55,201 sector reads and zero picture changes over 180 fields despite
regular audio. The saved gameplay check still agreed with lockstep.
On an earlier build a trace from field 9,000 matched lockstep for
all 560 overlapping picture and PCM hashes. Both stopped updating
the picture after field 9,485.

The first corrupt packet appeared at field 9,421. During a 4,096-quadword
PATH3 image upload a PATH1 kick requested a packet containing 58 loops
of three registers. VU1 reused that address while the kick waited.
The delayed read interpreted replacement data as a tag for 23,890
registers. The core then reported writes to unused GS registers.

The EE User's Manual §7.1.3 gives the arbitration interval in
intermittent transfer mode as eight **quadwords** of image payload.
PATH1 and DIRECT can interrupt at a slice boundary. DIRECTHL cannot.
Tests cover continuous transfers, partial packets, two interruptions
of one upload, saving and restoring inside an interruption, and the
actual 48 pairs of pixels read back afterwards with the worker both
enabled and disabled.

In the first implementation, grouping the final drain of a slice
skipped an eligible DIRECT grant. All 181 picture and audio hashes
agreed, but the state at field 9,600 differed in 45 bytes. A directed
test left one quadword outstanding on DMA channel 1. Keeping that grant
available to VIF1 cleared the word on time. From field 9,420 through
9,600 inclusive the corrected probe matched lockstep for each picture,
each PCM block, the final picture file and all 42,029,022 saved bytes.
It reached 55,268 sector reads and changed picture on all 180
transitions. This replay starts from a common pre-failure state.

The mask is a separate requirement. MSKPATH3 and M3R apply to the
next block. Blocking the interrupted packet on a newly asserted mask
left a two-player Tenchu replay with seven changes in 179 transitions.
The longest run of repeated pictures was 53 fields. Keeping the
current packet eligible until its end marker restored 179 changes
with the same 172,800 stereo frames and PCM digest. The invalid VIF
command and GS register diagnostics from the stalled run disappeared.
Tests set each mask during IMAGE, interrupt with PATH1, then check
that the rest of the packet drains and the next one stays queued.

Using the two-player state from field 4,200, the corrected paths
agreed through 4,380 on all 181 field hashes, the final picture and
all 42,029,055 bytes of state. The first 180 fields produced video
`bbc6b11d6efb1198` and PCM `92c6f13aee5fac75`. The picture differs
from the original reference and still shows the two views. Lockstep
checks the scheduler against the same hardware model. Confirming
the new rendering requires an independent hardware comparison.

A separate firmware boot of Tenchu reached the split screen at field
4,200 with 24,579 sector reads. The timer advanced from 5:58 to 5:54.
All 179 picture transitions changed and the 180-field digests were
`68dbb14c7dd15c6a` for video and `92c6f13aee5fac75` for audio.
The new boot produced different pictures from the older save above.

At field 4,800 a new firmware boot of Robot Wars had the same picture
as before the fix but different CPU and memory contents. The new state
included a 20-byte record for the interrupted 4,096-quadword image,
with 376 quadwords left at the last interruption. From that state
through field 4,980 the optimized scheduler and lockstep agreed on
all 181 pictures and PCM blocks and all 42,029,027 bytes of the final
state. All 180 picture transitions changed.

The independent boot reached the arena with 55,268 sector reads
at field 9,600. No unknown GS register or VIF command was reported.
The first 41 fields and the state at 9,640 matched lockstep. Over
180 fields, 179 of 179 picture transitions changed and the mixer
returned 172,800 stereo frames. The new digests are `ca56849f2a03fccf`
for video and `0ca7460a394fdd6d` for PCM. Both differ from the
historical reference. The earlier frozen arena also produced the full
audio sample count.

The Simpsons reproduced 30,838 sector reads at field 6,700 and the
garden at 6,960 from firmware. The picture files and all saved bytes
at fields 3,350, 6,700 and 6,960 matched the earlier successful boot.
Lockstep agreed for 41 more fields including the starting field and
on the state at field 7,000.

The pause registers preserve the last interruption count and the
original image tag across a restart. Physical checks of simultaneous
requests and transitions between modes remain open.

### GS edge coverage

The GS User's Manual §3.6 and its supplement §2 describe how AA1
widens lines and triangle edges. The scalar implementation samples
both sides of a line with common interpolants and never writes its
depth. A triangle keeps its interior and extrapolates attributes
onto the fringe. Coverage replaces the source alpha unless blending
was enabled with an alpha other than 128. Partial coverage suppresses
depth writes. Depth comparisons, scissor, scan mask and the alpha
test still apply.

The model approximates subpixel precision and the intersection of
edge ramps at corners. Check the exact handling of endpoints, very
thin triangles, alpha rounding and out-of-range extrapolation on a
console. At this stage only the scalar path implemented edges. The
[device path](#aa1-edges-on-the-compute-backend) followed later. Point and sprite
draws ignore AA1. The earlier backend declined both draws in the
directed test. It now queues both. Both the primary primitive register
and PRMODE are covered.

Before coverage was implemented, tests of line depth and color,
triangle fringes, and the alpha test all failed. All now pass, as does
a test in which only the fringe enters the scissor across a page
boundary and must blend with a prior queued write. Device checks used
Vulkan validation with software rendering at 64 and 256 lanes.

### Gameplay command replay

The point and sprite change was also checked using four recorded
gameplay fields from each route, before the new scalar edges. Replaying
each stream through software Vulkan at 64 and 256 lanes matched the
CPU renderer's final 4 MiB of GS memory without validation errors.
All four input fields per scene matched the lockstep picture and PCM
digests. No recorded gameplay draw exercised the missing line and
triangle edge calculation. Firmware startup did request AA1 on line
strips and triangle strips. The directed tests supply positive coverage.

The stalled Robot Wars sample had just 72 entries. A second sample
from the older moving state contained 3,572,777 entries, changed
picture at every transition and also matched at both sizes. These
comparisons check final memory for short streams. They cannot establish
that a device presented every picture or sustained a field rate.

### GS texture sampling

The [TEX1 register description](https://psi-rockin.github.io/ps2tek/)
and the GS User's Manual TEX1 register table put zero on the
minification side. The prose in §3.4.12 puts zero on the magnification
side. Keep the register table interpretation pending a hardware test.
When TEX1.LCM is clear, both STQ and UV use the absolute value of
interpolated Q and the programmed scale and signed bias. A sprite
uses its second vertex's Q. Fixed LOD uses only the bias. The sampler handles all
six minification modes and up to six additional levels. It scales
the coordinates and region limits for each level and mixes neighboring
levels before applying the texture function.

A draw that can use one level and filter keeps the existing device
record when its coordinates can be represented exactly. The record
names the selected surface, so a preceding write to that level ends
the pass. Variable filters and blends across levels use the CPU and
include every candidate surface in their page dependencies. This can
increase synchronization on a GPU. Tests cover both address tables,
an interpolated Q crossing the filter boundary, an indexed texture's
block pitch, address wrap, device writes to two levels, and the order
of filtering and color modulation.

The device dependency test also ran under Vulkan validation with a
software implementation, at 256 lanes and at 64 lanes. Two queued
writes fed a draw from level one followed by a scalar blend of both
levels. The device stayed attached and all of VRAM matched the CPU.
This checks synchronization and shader output, without measuring
mobile GPU speed.

TEX0 can generate the first three addresses in MIPTBP1 for square
color textures starting at side 32. Full word and high byte layouts
stop at 512. Halfword and packed indexed layouts extend to 1,024.
The width limit follows storage requirements for the base and its
chain. The pitches are inferred from the register description, storage
blocks and transfers. Later explicit
writes still take effect. The probe reports unsupported layouts, including
a 16 by 16 indexed setup seen in Robot Wars. Exact LOD rounding, automatic
layouts outside this subset, AA1 coverage and EXTBUF write-back still
need hardware comparisons.

A separate fixed UV check used eight gameplay states, including the
two PAL boots with module banks and the stalled arena. All eight matched lockstep over 41
fields and at the saved boundary after 40. Compared with the prior
filter, all eight PCM digests and seven picture digests stayed unchanged
at both 40 and 180 fields. Naruto first changed at field 13,353.
The village remained visible with visibly sharper HUD elements and
prompt. Mean absolute RGB channel changes on a 0 to 255 scale were
1.503 at field 13,353, 1.357 at 13,390 and 1.523 at 13,529. Use a
console comparison to check the exact filtering.

With the same starting states and inputs as the arithmetic check, 40
fields in each of eight scenes kept all eight PCM digests and sample
counts. Robot Wars and Naruto changed video. The arena and the village
jump remained visible. At the additional check field the mean absolute
RGB channel changes were 0.78 and 1.16 respectively on a 0–255 scale.
For all eight, the software renderer and lockstep agreed on 41 fields
of picture and sound and all bytes of the state saved after 40 fields.
These are consistency checks. A console capture is still needed to
judge the sampling differences.

### USB host timing

The IOP now exposes an OpenHCI 1.0a host with two empty ports. Software
reset, frame timing, the HCCA frame number, event bits and interrupt
enables run on the IOP clock. A frame boundary can change RAM and
raise interrupt 22, so the scheduler limits run-ahead to that boundary.
Tests check the fractional phase after a state reload, the two frame
high-bit transitions, masked writes, suspend and interrupt rearming.
Older state files start the new block in reset. Use a cold boot to check
driver initialization.

No USB endpoint is connected. Transfer lists, hotplug, external
devices and controller-specific extensions remain open. The probe
reports list requests and unhandled registers. The public test
comparison with these changes remained at 75 of 78. The three newly
matching arithmetic programs also passed individually from power-on.

A cold run with the new USB controller, updated arithmetic and explicit
mip levels, before the automatic mip layout support, reached the garden
in The Simpsons and the arena in Robot Wars. At fields 6,700 and 9,600
the drive had read 30,838 and 55,201 sectors respectively. Starting at
fields 6,960 and 9,600, each run agreed with lockstep for 41 fields of
picture and sound and all state bytes after 40 fields. Both routes
produced nonzero PCM in the 180-field test window, with 144,144
and 172,800 stereo sample frames in total. Both video and PCM hashes
differed from the older references at 40 and 180 fields. Multiple
hardware changes separate those boots. Keep these results separate
from the shared-state comparisons.

### Multitap routing

The two original ports keep their assignments. Sending a joypad or
analog device to Libretro ports 2 through 4 connects extra pads to the
first connector. Ports 5 through 7 do the same for the second. These
indices are zero-based. The probe uses [one-based numbers](README.md#ps2-debug-build).
The default input descriptors still expose two ports. PS1 polls two
ports even if a frontend has configured more.

SIO2 keeps a separate selected pad and memory-card socket on each
connector. Commands 12h and 13h report the socket count. Commands 21h
and 22h change the routing. Tests cover absent devices, invalid slots,
selection across state reload, analog and digital input, and keeping a
card selected when the pad changes. Only the first card on connector 1
has backing storage.

During a 40-field replay of The Simpsons, the guest queried both taps,
selected all four sockets on each and received six distinct button
masks on the extra pads. This tests the guest driver's poll sequence.
Eight-player gameplay, hotplug during a match and comparison of all
response bytes to physical multitaps remain open.

A fresh boot with extra sockets disconnected reached the garden
in The Simpsons with 30,838 reads at field 6,700. Full state bytes
at fields 3,350, 6,700 and 6,960 matched the earlier cold run with
the USB host and explicit mip levels. At 6,960 the player, the
interaction marker and the radar were visible.

### Extended replay checks

With the extra pads disconnected, all eight games matched the previous
build and lockstep for 41 fields of video and audio, the last picture
and the state after 40 fields. The public hardware programs still
matched 75 of 78 outputs.

On the preceding USB build, all eight shared starts also agreed over
180 fields in three modes. Lockstep, the ordinary scheduler and the
optional VU1 worker produced the same picture and PCM digests, sample
count, peak and nonzero count. A separate 40-field check on emulated
AArch64 Linux agreed with x86-64 on the same measures. These tests
used the software renderer.

Against the older gameplay references all eight video hashes changed
at both lengths. PCM differed in The Simpsons, Vice City and Naruto
after 40 fields and also in Robot Wars and San Andreas after 180.
These references span arithmetic, scheduling and texture changes.
Internal agreement cannot determine the more accurate output.

A seeded two-controller replay in Tenchu on the earlier USB build
with explicit mipmaps matched lockstep for 241 fields, including
231,360 stereo sample frames and the state at field 4,440. This tests
varied input and reproducibility. It does not verify a complete match.
An Android ARM64 library linked and an iOS ARM64 Rust check passed
with the multitap code. Native iOS linking, GPU execution on a phone,
thermal behavior, controller latency and audible continuity are untested.

### DMA completion acknowledgements

An EE burst may now acknowledge an idle channel in D_STAT when
the completion is masked or already clear. An idle channel cannot
complete again before another start. The new latch is visible to BC0
immediately. A pending enabled source, an armed channel, an interrupt
mask toggle or any bit outside the ten completion flags ends the
burst. A mixed write stays intact for a scalar retry. These checks
apply with the default scheduler.

The tests use real DMA starts and completions, including a second
acknowledgement after the interrupt has been cleared. A branch-likely
test places a store at eleven offsets for each of two clock phases.
It compares the condition, program counter and registers to lockstep
for both branch outcomes.

The grouped column counts the D_STAT writes that could stay inside
a burst, out of all writes in a separate 12-field trace. In Vice City
3,063 of these were redundant enabled clears. The other 156 involved
only masked sources. In Robot Wars all 12 were redundant enabled
clears. Neither the count nor the number of saved dispatches directly
measures time.

Alternating runs used the same starting states, inputs, CPU renderer
and release features as the [multiplier comparison](#ee-multiplier-operand-order).
The baseline was `b980a20`. Each pair ran 40 fields per build, at
least twice and up to six pairs when rates varied more than 3%.
Rates and P95 times are medians of the individual runs. Misses are
the totals before and after across all pairs.

| Scene | Grouped / writes | Pairs | Before Hz | After Hz | Before P95 ms | After P95 ms | Misses before / after |
|---|---:|---:|---:|---:|---:|---:|---:|
| The Simpsons | 9,934 / 9,958 | 6 | 6.32 | 5.84 | 189.96 | 221.86 | 240 / 240 |
| Robot Wars | 12 / 588 | 6 | 6.00 | 5.91 | 214.50 | 215.43 | 240 / 240 |
| Vice City | 3,219 / 6,306 | 6 | 9.24 | 9.13 | 174.66 | 178.60 | 228 / 228 |
| San Andreas | 12 / 42 | 6 | 10.46 | 10.28 | 219.35 | 217.68 | 122 / 123 |
| Dragon Ball Z | 6 / 18 | 2 | 10.75 | 10.11 | 210.07 | 224.81 | 40 / 41 |
| Fullmetal Alchemist 3 | 0 / 24 | 6 | 14.01 | 13.81 | 156.32 | 157.97 | 125 / 127 |
| Tenchu | 0 / 48 | 6 | 11.64 | 11.18 | 114.41 | 112.41 | 240 / 240 |
| Naruto | 6 / 48 | 6 | 15.06 | 18.93 | 144.18 | 125.15 | 120 / 120 |

There were 1,355 and 1,359 misses respectively in 1,760 fields per
build. In seven scenes the spread within a build exceeded 3% after
six pairs. The first two Dragon Ball Z pairs met the repeatability
threshold but showed a lower rate.

A separate six-pair check alternated which build ran first. The
Simpsons measured 6.37 to 6.39 Hz with 240 misses in each build.
Dragon Ball Z measured 10.61 to 10.12 Hz with 120 misses apiece.
Median total process CPU time per field including startup, load
and shutdown went from 256.42 to 254.99 ms and from 130.90 to
141.58 ms respectively. Rate spreads ranged from 10.6% to 21.0%.
The second Dragon Ball Z result still points down, despite only
six grouped writes in its trace. The only function whose size
changed was `burst_store`, which grew by 67 bytes. Some unrelated
functions moved by 64 bytes.

A diagnostic build kept code placement fixed. Switching the rule
inside the same executable across six more pairs gave 10.15 to
9.74 Hz in Dragon Ball Z and 5.70 to 6.27 Hz in The Simpsons. In
Dragon Ball Z the P95 decreased from 236.59 to 229.35 ms and the
miss count fell from 121 to 120 of 240. Rates varied by 18.8 to
42.9% across these four series. Repeat with a device renderer.
The measurements do not establish a speedup.

A separate 40-field trace counted grants and EE instructions that
ran individually. All four scenes kept the same VU1 work, DMA
transfer counts and draw counts across the two paths.

| Scene | Grants before | Grants after | Individual EE steps before | Individual EE steps after |
|---|---:|---:|---:|---:|
| The Simpsons | 1,856,040 | 1,800,277 | 176,240 | 143,313 |
| Vice City | 642,430 | 619,426 | 116,050 | 104,463 |
| Dragon Ball Z | 317,639 | 317,599 | 2,770 | 2,750 |
| Robot Wars | 6,742,086 | 6,742,006 | 14,005 | 13,965 |

In Dragon Ball Z, the only other counter that changed was deferred
IOP work, down by three. Both executions drew 724,581 primitives.
Counting the extra dispatches alone cannot explain a material
difference in the observed rate.

All eight 40- and 180-field video and PCM digests, stereo frame
counts, nonzero counts and peaks agreed with the baseline. Optimized
execution matched lockstep over 41 fields including the complete
state after 40 in each scene.

A separate boot of The Simpsons produced identical pictures and
save states at fields 3,350, 6,700 and 6,960. The middle checkpoint
had 30,838 sector reads. The garden replay agreed on both digests
at 180 fields and changed picture on 164 of 179 transitions.
An emulated AArch64 build also matched the x86-64 video and audio
digests, sample counts, nonzero counts and peaks in all eight
saved scenes over 40 fields. The Android library exported 25 Libretro
functions and used 16 KiB segment alignment. The iOS target passed
a Rust compile check. These checks do not exercise either mobile
graphics backend.

### Longer IOP windows

The IOP ran to its 128-tick limit with time left before the next
known event in 66–85% of leads in eight short probes. The optional
`ps2-long-windows` build raises the cap to 512 ticks. The default
remains 128. The scheduler still stops at a device access, a DMA
dependency, the next beam event or a device deadline. A test rewinds
repeated stores to the same word on both sides of the old cap and
compares the whole machine with single stepping.

At the time of this measurement the feature also let the EE write idle
channel control without STR, program a
scratchpad address, update SPR_FROM.MADR outside MFIFO mode and
write D_PCR without ending a burst. D_PCR selects the completion
bits used by BC0. The EE observes the new selection immediately.
Starting or stopping a channel, writing live channels or changing a
ring producer pointer still ends the burst. D_STAT and INTC edge
checks are unchanged. [A later comparison](#idle-dma-setup-with-the-standard-iop-limit)
isolates these setup writes with the standard IOP limit.

Each row covers the same 12 gameplay fields before and after.
The last two columns count writes through the scalar MMIO handler
in the DMAC and INTC ranges. Each scene retained its video and
audio hashes, sample count, peak and nonzero count.

| Scene | IOP leads before | After | Scalar writes before | After |
|---|---:|---:|---:|---:|
| The Simpsons | 68,114 | 25,991 | 35,365 | 22,158 |
| Robot Wars | 79,276 | 28,090 | 1,753 | 1,706 |
| Vice City | 81,931 | 36,155 | 19,260 | 12,792 |
| San Andreas | 77,664 | 31,259 | 8,991 | 3,063 |
| Tenchu | 75,178 | 28,509 | 1,274 | 1,082 |
| Naruto | 80,984 | 35,924 | 266 | 170 |
| Fullmetal Alchemist 3 | 64,260 | 21,120 | 668 | 626 |
| Dragon Ball Z | 67,928 | 30,506 | 260 | 152 |

The counts come from separate instrumented builds. A longer lead can
increase the work discarded at a rewind. Fewer entries into the
interpreter do not establish a reduction in host time.

#### IOP and DMA timing comparison

Both builds used the software renderer without VU1 prediction.
Six alternating pairs per scene started from the same gameplay state
and ran 40 fields per pass. The longer window build includes the DMA
changes above. All pairs agreed on video, PCM and sample counts.
Separate checks matched the previous build and lockstep for 41 fields
of picture and sound, the final picture and all state bytes after 40.

Values are default / extended. Rates and P95 times are medians of six
runs. Late fields are totals over 240 fields for each mode.

| Scene | Fields/s | P95 ms | Late fields |
|---|---:|---:|---:|
| The Simpsons | 5.17 / 4.99 | 293.06 / 276.62 | 240 / 240 |
| Robot Wars | 4.89 / 4.71 | 267.40 / 303.63 | 240 / 240 |
| Vice City | 7.63 / 7.22 | 213.76 / 211.26 | 240 / 240 |
| San Andreas | 8.72 / 9.21 | 267.35 / 250.08 | 136 / 131 |
| Dragon Ball Z | 9.19 / 9.04 | 249.11 / 253.24 | 121 / 120 |
| Fullmetal Alchemist 3 | 12.18 / 12.79 | 176.78 / 165.42 | 148 / 148 |
| Tenchu | 10.19 / 8.74 | 149.10 / 170.03 | 240 / 240 |
| Naruto | 15.58 / 15.70 | 137.64 / 155.71 | 120 / 120 |

Misses fell from 1,485 to 1,479 out of 1,920 in each mode. Median
throughput rose in three scenes and fell in five. Even after pausing
the other game runs, the range of rates was 26–104% of the minimum
across the sixteen sets. No scene passed the 3% repeatability check.
The measurements do not establish a speedup or a slowdown. Keep the
feature off by default and repeat with GPU rendering.

Build the probe twice with `--features reference,ps2-debug` and
`--features reference,ps2-debug,ps2-long-windows` in separate target
directories. Run the same cold route on both and compare saved scenes
in alternating order with queued Metal. Leave the VU1 worker disabled
to isolate the change. Check both probes against lockstep separately.

### Expansion interfaces

The IOP exposes a DEV9C expansion bay with the active-low adapter
detect input high. The controller revision, power, inhibit and bay
control registers cover the empty socket. There is no network
adapter, disk, PC Card or backing file. Firmware that reads the
revision now takes a different initialization path. Two writes seen
on that path, to `1600000Ah` and `1A00000Ah`, are still reported.

The disconnected iLink controller supports power, link control,
local PHY commands, interrupt flags and masks. The PHY read interrupt
is latched on IOP line 24 when the masked status rises. Tests cover
a masked event followed by unmasking, byte acknowledgements, a
second read, shutdown, reset, state restore and bay detection.
The register layout and driver protocol follow the public PS2SDK
DEV9 and iLinkman definitions.

This is a control interface only. PHY access and link power changes
currently finish on the write. A reset can produce an event but no
self-ID packets. Cycle timing, DMA, cable events, remote nodes and
packet exchange are unimplemented. Existing snapshots without the
new records start these interfaces in reset.

The expanded controller build with long windows reached 30,838
reads at field 6,700 in The Simpsons. The images at 3,350 and 6,700
matched the preceding multitap build byte for byte. The processor
positions differed at both fields. At 6,960 the player, the interaction
marker and the radar were visible in both. Mean absolute channel
difference was 3.86 on a 0–255 scale. Video and audio digests then
differed over both 40 and 180 fields. Replaying the new starting state
against lockstep matched for 41 fields and the state after 40.

On older shared states, all eight games still matched the previous
implementation and lockstep over 41 fields including the last image and
all saved bytes after 40. The same comparison passed with and without
`ps2-long-windows`. The 40-field AArch64 Linux probe under emulation
matched the x86-64 results on video and PCM, including counts and peak.

Independent cold boots of The Simpsons with the default and extended
schedulers agreed on all state bytes and pictures at 3,350, 6,700 and
6,960. Both reached the garden and gameplay. The new 40- and 180-field
digests from field 6,960 also agreed between schedulers. These are
observations from the software renderer. The older references still
differ, and no console capture has established accuracy.

| Fields | Video | PCM | Stereo frames |
|---:|---|---|---:|
| 40 | `81a17d32dec61208` | `e181caadefc8fd8c` | 32,032 |
| 180 | `8d0c50554c733a68` | `a87b755c574c14a2` | 144,144 |

### Input and output in the eight scenes

Two checks used shared gameplay starts. The first changed only the
controller input between two 40-field runs. It counted picture and
PCM hashes that differed between the recorded route and idle pads.
The second used two pads with seeded buttons and analog input. Each
compared 241 fields to lockstep, including a byte comparison of the
state after 240 fields. All eight comparisons matched, spanning 1,928
fields and 1,735,776 stereo sample frames. The last column counts
picture changes from one field to the next in this longer test.

| Scene | Picture differs from idle / 40 | Sound differs from idle / 40 | Picture changed / 240 |
|---|---:|---:|---:|
| The Simpsons | 39 | 39 | 233 |
| Robot Wars | 36 | 37 | 230 |
| Vice City | 38 | 38 | 239 |
| San Andreas | 32 | 0 | 120 |
| Dragon Ball Z | 34 | 28 | 120 |
| Fullmetal Alchemist 3 | 36 | 18 | 115 |
| Tenchu | 32 | 0 | 240 |
| Naruto | 31 | 27 | 120 |

Different output establishes that the guest responds to input. A
repeated picture can be normal at half the field rate. Unchanged
audio during a button sequence does not imply silence. These
comparisons do not verify every binding or measure audible gaps.

### Memory-card file round trip

A separate PS2SDK program booted from a generated disc and loaded
the firmware's SIO2MAN, MCMAN and MCSERV modules. It detected a
formatted PS2 card, created a file, wrote 2,048 patterned bytes,
closed and reopened the file and compared every byte successfully.
The test used the first slot.

Two later boots ran a separate reader with the previous raw card.
Each read back the same 2,048 bytes. A control run with an empty,
formatted card failed to open the file. The two exported images
changed by two bytes per boot. A counter next to the disc identifier
and its backup both advanced from 1 to 2 to 3. Comparing the entire
image across firmware boots would have rejected these valid writes.

Tenchu booted with the writer's card and reached two-player gameplay
at field 4,200. The picture differed from a boot with an empty card.
Starting with the same card, normal and lockstep execution agreed
on all 40 pictures and PCM buffers and the complete output card.
In a 180-field run, both views remained active, the timer advanced
from 5:58 to 5:54 and all 179 picture transitions changed. The guest
produced 172,800 stereo frames and made no further card changes.
Another boot of the independent reader recovered all 2,048 bytes.

An early probe allowed a snapshot taken with an empty card to load
with a different card. An in-game save then replaced an existing file
in a disposable test image. The firmware had already seen the old
directory. The [probe](README.md#keep-a-memory-card-between-runs)
now keeps the card with its snapshot when recording with a card
option. Mixing raw card input with a snapshot is an error.

Both release configurations and the debug build passed the
[card import and snapshot test](../tests/bench-suite/check_ps2_cards.py).
An intermediate format placed card data after the device records
without a length. The decoder interpreted the card as an optional
device and rejected the recording. A length in the header now marks
the boundary. The checks also reject truncated data and overwriting
an existing card, restore periodic snapshots, and carry the correct
card through a second generation of snapshots. The default unpaired
snapshot format and frontend save RAM layout are unchanged.

The new probe replayed all eight existing unpaired scenes. The
40-field and 180-field picture and sound hashes matched their
power-on references. All 41 per-field comparisons and the complete
state after field 40 matched lockstep in each scene. These replay
checks are separate from the firmware and card tests above.

The guest assigned IOP descriptor 2 to the file. Both console probes
previously treated that number as standard error. The new regression
test rejected the old filter. Restricting the probes to descriptor 1
removed exactly 2,048 file bytes from the EE trace while preserving
the same 199 bytes of console output. Keep debug traces private even
after this change, because descriptor 1 can also be redirected.
The public hardware suite using the revised filter matched 75 of 78
outputs with the same [three differences](#arithmetic-and-control-transfers).

### SIO2 memory card terminator

In a firmware trace, setting the terminator to `5A` and querying it
returned `2B 5A 5A`. The [PS2tek description of commands 27h and
28h](https://psi-rockin.github.io/ps2tek/#sio2ps2memcards) specifies
`2B 5A 55`. The last byte is fixed for the query. The configured
terminator still applies to subsequent commands. A short set command
could also copy a stale byte from the previous transfer. Two tests
failed before the change and passed after it.

A fresh Tenchu boot with the existing 8 MiB test card returned the
correct query trailer. At field 4,200 the full 42,029,055 bytes of
machine state matched the previous boot with that same card. The
paired snapshot stored the same card as the separate export. All
180 individual picture and PCM hashes agreed before and after the
change. Lockstep agreed on all 40 fields tested and on the exported
card. A further power-on with the independent reader recovered the
original test file. This exercises the first slot on two firmware
regions. The remaining card sockets and physical flash timing have
not been verified.

A repeat of the 78 public tests produced the same 76 matches
and the same two differences. On the eight earlier power-on
snapshots the 40- and 180-field digests matched before and after
the change. All eight matched lockstep for 41 fields and on the
full state after 40. An emulated ARM64 build reproduced all eight
40-field picture and sound hashes. Android ARM64 linked at 16 KiB
alignment and the iOS ARM64 Rust check passed.

In a separate timing check, each scene used six pairs of 40-field
CPU-rendered replays. The order of the two builds reversed each pair.
The same starting state, disc and inputs produced the reference hashes
in every run. The table shows medians of the field rates and P95s
from the six runs and the total late fields out of 240 per build.

| Scene | Before Hz | After Hz | Before P95 ms | After P95 ms | Misses before / after |
|---|---:|---:|---:|---:|---:|
| The Simpsons | 6.17 | 5.88 | 215.09 | 217.60 | 240 / 240 |
| Robot Wars | 5.82 | 6.18 | 204.59 | 206.03 | 240 / 240 |
| Vice City | 9.82 | 9.63 | 185.32 | 188.66 | 222 / 222 |
| San Andreas | 9.90 | 10.04 | 232.01 | 227.16 | 122 / 122 |
| Dragon Ball Z | 10.96 | 10.16 | 199.66 | 218.09 | 120 / 120 |
| Fullmetal Alchemist 3 | 14.49 | 15.59 | 153.25 | 125.00 | 131 / 128 |
| Tenchu | 11.71 | 11.59 | 112.27 | 108.20 | 240 / 240 |
| Naruto | 17.43 | 16.42 | 134.15 | 134.21 | 121 / 120 |

The run missed 1,436 of 1,920 deadlines before the change and
1,432 afterward. For each scene the spread within a build exceeded
3% even after the repeats. These samples cannot establish a speed
change from the protocol fix. The saved gameplay scenes do not
exercise the same card detection traffic as a fresh boot.

### In-game memory card save

The Simpsons started from firmware with the 2,048-byte test file on
the first card. Two boots passed 30,838 sector reads by field 6,700
and reached the garden. Both selected the first empty slot in the
pause menu. One resumed a recording at field 7,000. The other ran
from power-on without a break. All 42,029,079 bytes of machine state
and the entire card agreed at field 7,000. At field 7,650 both runs
displayed a successful save and produced identical 8 MiB card images.
The game changed 217,414 bytes. A separate program booted afterward
and read back the original test file without an error.

With the SIO2 fix, replaying fields 7,000 through 7,650 from the
paired snapshot produced the same final image and card. Normal
and lockstep execution agreed on every picture and audio buffer
and all 50,417,705 bytes of the paired snapshot at field 7,650.

A new boot with the saved card offered Resume Game at field 3,350
in place of New Game. Continuing through loading and unpausing
returned to the garden. From the same paired snapshot at field 4,863,
Homer stayed beside Marge with neutral input
and ran to the house with the left stick forward and Cross. The
first difference in both picture and sound was two fields after
the start. Each differed from neutral in 178 of 180 fields. Normal
and lockstep execution agreed on every picture and PCM buffer
of the movement replay, the card and all 50,417,710 saved bytes.
The core produced 144,144 stereo frames during movement, with
144,142 nonzero frames. All 180 fields missed the deadline with
CPU rendering. The save is early in the first level. This does
not test a later mission, a full card, a power cut or persisting
through a frontend restart.

### Retail replay checks on `6e88b4b`

These are 180 consecutive fields each, with software drawing and other
jobs active. Two scenes started from earlier gameplay snapshots. The
other six were booted from firmware with their own input scripts before
saving and reloading the scene. The same hash comparisons held for 40
fields. A match means agreement with an earlier recorded replay. It does
not establish that the guest output is correct on physical hardware.

| Scene | Start | Fields/s | P95 ms | Late / 180 | PCM frames | Video | PCM |
|---|---|---:|---:|---:|---:|---|---|
| Robot Wars | Saved | 1.61 | 691.14 | 180 | 172,800 | Match | Match |
| Tenchu | Saved | 4.78 | 330.18 | 180 | 172,800 | Differs | Match |
| Vice City | Cold | 3.17 | 743.02 | 173 | 172,800 | Match | Match |
| Fullmetal Alchemist 3 | Cold | 4.76 | 444.18 | 180 | 144,144 | Match | Match |
| Dragon Ball Z BT3 | Cold | 2.23 | 1,400.96 | 130 | 144,144 | Match | Match |
| San Andreas | Cold | 3.02 | 828.48 | 145 | 172,800 | Differs | Match |
| Naruto UN5 | Cold | 3.74 | 644.90 | 131 | 172,800 | Differs | Differs |
| The Simpsons | Cold | 1.55 | 964.68 | 180 | 144,144 | New | New |

The Simpsons reached the garden with 30,838 reads at field 6,700.
Its 40 and 180 field results agreed with lockstep on the recovered
gameplay scene. They are new replay checks without a pre-regression
reference. Naruto reached the village, but both hashes differed from
the earlier replay at both lengths.

San Andreas reached the bicycle prompt. Of 327,680 pixels at the
start, 246 differed from a power-on run of `3a468ae`. Both boots had
31,201 reads. With the earlier state the optimized build reproduced
both original video and PCM digests at both lengths. With the newer
state both versions produced the same different video at 40 fields.
The new version and lockstep agreed on all 40 fields and on the state
after 39 fields, also confirmed with emulated AArch64. A boot with
the timer correction applied to `6e5a310` already produced the new
starting picture and 40-field video hash. That places the change
before the later EE, VIF and texture-filter work. Preserve the older
reference for comparison.

The Tenchu 40-field replay gave `e530c0bc892a28f6` for video on both
x86-64 and emulated AArch64 with the same Linux state. The reference is
`4b928a4acdfb6116`. Both produced the reference audio
`b42750145f0f8b06`. The first five video and audio digests and a saved
state after four fields agreed between architectures and with lockstep.
The cause of the video difference remains unknown.

For the DMA setup change, a further 41 fields of Vice City and 21 fields
of Fullmetal Alchemist 3 agreed across the prior path, grouped path and
lockstep. Six alternating pairs of short timing runs per change in Robot
Wars and Tenchu still had more than 3% spread within each build. Do not
infer a speedup from those timings or use the table to project phone
performance. The earlier Metal measurements below used different builds.

### VIF1 transfers and VU1 rewinds

A VIF1 upload can invalidate a speculative VU1 run. The board restores
the starting state, repeats the prefix up to the current guest cycle and
drops the rest. A write can affect a filled row only after enough data
arrives to generate it. A skipped row between runs of STCYCL receives no
write. Both cases now have directed tests, including wraparound at the
end of VU1 data memory.

When channel 1 is armed, the board also remembers how far VU1 got before
a conflicting write, indexed by the starting instruction pair. The next
optional lookahead at that address is limited to the power of two above
the useful prefix, between 32 and 2,048 cycles. A completed window can
double that limit. Every memory check stays in force. Neither prediction
history nor profiling counters are part of the guest state.

The table sums the two cycle counts in `vif_rewinds` over 40 gameplay
fields. The baseline is `6e88b4b` with the same counters. Each column
starts from the same saved scene. The last column includes both changes.
Counts describe redundant guest work, not elapsed time. They exclude
PATH1 conflicts and explicit synchronization for snapshots.

| Scene | Baseline cycles | Ready rows and gaps | Adaptive limit | Reduction |
|---|---:|---:|---:|---:|
| Vice City | 12,364,510 | 11,704,310 | 4,182,536 | 66.2% |
| The Simpsons | 3,112,960 | 3,112,960 | 843,776 | 72.9% |
| San Andreas | 3,072,000 | 3,072,000 | 1,003,520 | 67.3% |
| Tenchu | 1,066,926 | 1,066,926 | 857,649 | 19.6% |
| Fullmetal Alchemist 3 | 188,578 | 169,637 | 105,460 | 44.1% |
| Robot Wars | 0 | 0 | 0 | — |
| Dragon Ball Z BT3 | 0 | 0 | 0 | — |
| Naruto UN5 | 0 | 0 | 0 | — |

All three runs agreed on the picture and PCM hashes in each scene. In
separate checks of each change against the baseline and lockstep, all
eight scenes agreed field by field for 21 fields. The serialized states
after 20 fields and the final pictures were byte-identical. These are
short comparisons. The remaining work includes proving whether accesses
overlap in time. A load in an earlier cycle can still be repeated during
rollback and must observe the original data.

The Tenchu split-screen replay also ran for 48 fields with neither
controller active, then with input on each port separately. Each port
changed the picture by the fifth field. A seeded two-player sequence
continued for 360 fields. A 450-field Vice City run with two Start
presses ended back in the street. These checks exercise input and PCM
production. They do not measure audio delivery at a physical output.

## GS front end on its own thread

Measured the working tree on the reference host on 26 December 2026. This is
part of Step 5 of the
[plan](plan.md#step-5--post-gpu-scheduler-windowing-vif0--mfifo--conditional-ipu--spu2-simd).
The [technical reference](README.md#ps2-packets-worker-and-gpu-work) describes
the design.

**All eight scenes run 9–30% faster than with the EE chains alone. Seven of
them exceed full speed on average on this machine, and The Simpsons reaches
48%.** Pictures, audio and GS memory stayed identical.

The 95th percentile lies between 14.4 and 35.4 ms. Only Tenchu keeps it within
its field budget.

### What changed

* **Packets as they are.** With a GPU backend, the emulation thread used to
  decode every GIF packet, carry out its register writes and build the
  batches. Now it only finds where tags and packets end, and passes the
  quadwords on. The `obelisk-gs` thread does the rest, and submits a full
  batch itself. The software GS already used this thread, for single register
  writes. It now gets packets as well.
* **No wait for San Andreas' blur.** One draw per field needs pages back from
  the device. The emulation thread used to wait for them. Now the worker does.
* **PATH1 in runs.** VU1 packets go to the GIF as slices of VU1 memory, not
  as single quadwords.
* **A second pixel at an address** now ends a pass. This fixes the race below.

The change revises a
[decision of the plan](plan.md#2-locked-architectural-decisions-cross-platform--device-general),
which had stopped the thread as soon as a GPU backend attached.

### A race in the passes

The tiles of a pass run in any order, so no two pixels of a pass may share an
address. The batch checked that within each draw. Between draws, it relied on
the same FRAME and ZBUF: equal pixels then have equal addresses, and different
pixels different ones. The second half is wrong past the width of the buffer.
A column there wraps into the next row of pages, where another draw of the
pass can have its own pixels. Two tiles then wrote one address, and the result
changed from run to run.

None of the eight scenes shows the error. A new test with random GIF packets
found it, on the build without the thread as well. The new rule costs the
games nothing: over 180 fields of each scene, it never ended a pass that would
have gone on.

### Timing

Three pairs of 60-field runs in A/B/B/A order, with Metal and queued
presentation. "Before" is the build with the EE chains. Rates are medians in
fields/s, and repeats of a build agree within 3%.

| Game | Before | After | Change | Full speed | p95 before, ms | p95 after, ms |
|---|---:|---:|---:|---:|---:|---:|
| The Simpsons: Hit & Run | 26.58 | 29.01 | +9.1% | 48% | 39.31 | 35.40 |
| Robot Wars | 47.17 | 51.41 | +9.0% | 103% | 23.72 | 21.10 |
| GTA: Vice City | 62.45 | 68.04 | +9.0% | 136% | 29.52 | 26.83 |
| GTA: San Andreas | 58.95 | 76.42 | +29.6% | 153% | 32.79 | 24.68 |
| Dragon Ball Z | 81.78 | 96.20 | +17.6% | 160% | 23.59 | 19.86 |
| Fullmetal Alchemist 3 | 72.73 | 82.19 | +13.0% | 137% | 22.81 | 19.40 |
| Tenchu | 56.98 | 71.71 | +25.9% | 143% | 18.40 | 14.43 |
| Naruto | 81.77 | 90.74 | +11.0% | 181% | 24.62 | 21.69 |

The next table runs the software GS and Metal on the same new build.

| Game | Software | Metal | Metal / software | Software p95, ms | Metal p95, ms |
|---|---:|---:|---:|---:|---:|
| The Simpsons: Hit & Run | 17.00 | 29.42 | 1.73 | 68.96 | 34.99 |
| Robot Wars | 19.73 | 51.55 | 2.61 | 52.37 | 21.20 |
| GTA: Vice City | 26.02 | 68.42 | 2.63 | 72.45 | 26.70 |
| GTA: San Andreas | 29.48 | 78.12 | 2.65 | 76.13 | 23.78 |
| Dragon Ball Z | 30.88 | 97.09 | 3.14 | 63.79 | 19.68 |
| Fullmetal Alchemist 3 | 41.83 | 82.65 | 1.98 | 44.65 | 19.32 |
| Tenchu | 33.90 | 72.29 | 2.13 | 30.27 | 14.30 |
| Naruto | 48.61 | 90.45 | 1.86 | 47.65 | 21.85 |

### Where the main thread spends its time

A sampling profile of each scene with Metal and queued presentation, in
percent of main-thread samples:

| Game | EE | VU | VIF, DMA, GIF | GS | Scheduler and EE bus | IOP, SPU2 | Waits and system | Probe and other |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| The Simpsons: Hit & Run | 27.7 | 35.5 | 16.4 | 0.3 | 13.6 | 0.4 | 3.8 | 2.1 |
| Robot Wars | 49.1 | 30.3 | 6.5 | 0.3 | 5.8 | 0.5 | 4.9 | 2.6 |
| GTA: Vice City | 41.6 | 33.2 | 6.9 | 0.5 | 9.1 | 1.0 | 4.0 | 3.5 |
| GTA: San Andreas | 31.4 | 43.0 | 7.1 | 0.2 | 7.8 | 0.7 | 5.9 | 4.0 |
| Dragon Ball Z | 37.7 | 31.3 | 9.1 | 0.7 | 10.3 | 1.6 | 6.0 | 3.1 |
| Fullmetal Alchemist 3 | 24.2 | 36.1 | 15.7 | 0.5 | 13.2 | 0.8 | 5.1 | 4.5 |
| Tenchu | 16.8 | 28.6 | 29.3 | 0.7 | 14.4 | 0.9 | 6.5 | 2.9 |
| Naruto | 38.7 | 27.7 | 10.2 | 0.7 | 10.4 | 2.2 | 6.3 | 4.0 |

The GS took 7–18% before, and takes less than 1% now. The worker is idle for
86–93% of the time.

### Checks

* `scripts/build.sh check` passes with 2,841 tests, and `scripts/build.sh
  cross` for all 16 targets.
* `OBELISK_PS2_VERIFY_GPU=1` found no differing pixel in any of the eight
  scenes over 40 and 180 fields, with 256 or 64 lanes.
* All eight scenes match `OBELISK_PS2_LOCKSTEP=1` over 180 fields.
* 710 streams of random GIF packets left the same GS memory on the software GS
  and on Metal, with both workgroup sizes, with and without the thread. They
  ran before a small change to how the worker submits its batches.
* The device tests pass on MoltenVK, KosmicKrisp and lavapipe, with Khronos
  validation enabled and without a message. They send random packets through
  the thread to each driver. The Tenchu and Dragon Ball Z captures match too.
* 600 random machine programs, with overflow checks, left the same state with
  grouped and single grants.
* Of 69 deliberate errors in the new code, 67 make a test fail. The other two
  only cost speed. Three errors slipped through at first, and new or longer
  tests now catch them.

### What is still missing for full speed

The [exit gate of Step 5](plan.md#step-5--post-gpu-scheduler-windowing-vif0--mfifo--conditional-ipu--spu2-simd)
asks for a 95th percentile below 5.5 ms on this machine, as a measure for
phones. That takes another factor of 2.6–6.4, and the work that is left does
not add up to it:

* **VU1 on a thread of its own** is the largest item, with 8–42% (next
  section).
* **Leads that are taken back** waste up to 9% of a field. When VIF1 or PATH1
  needs memory that VU1 has used ahead of time, VU1 returns to the board's
  clock. The board compares addresses but not times, so there is often no real
  conflict. An experiment that also compares the cycles saves 2–7% of the host
  cycles in both GTA games and Naruto. It costs up to 3% in Fullmetal
  Alchemist 3, so it is not in the tree.
* **The other open items** of the plan are worth a few percent each.

Phones are slower than this machine. If a core does 0.35–0.42 times the work
of a reference core, an average field takes 82–98 ms in The Simpsons, 46–56 ms in
Robot Wars and 25–42 ms in the other scenes. The field budget is 16.7 or 20 ms.
This is an estimate. No phone was measured.

### A thread for VU1, simulated

A probe logged when each VU1 run began and ended over 60 fields, and when its
data became available. A simulation then moved these runs to a second thread.
It assumes that this thread needs 1.1 times as long for them, and that the
emulation thread takes over a result in 60 ns plus 1.6 ns for each quadword
that the program loaded or stored.

The gain depends on when the thread learns of a program. At the launch it is
too late, because the board needs the result right away. The DMA that carries
the data starts long before that in most scenes.

| Game | Starts at the launch | Starts with the DMA |
|---|---:|---:|
| The Simpsons: Hit & Run | +5.6% | +39.7% |
| Robot Wars | +0.5% | +42.2% |
| GTA: Vice City | -1.1% | +8.5% |
| GTA: San Andreas | -1.5% | +11.6% |
| Dragon Ball Z | -6.6% | +31.5% |
| Fullmetal Alchemist 3 | -14.0% | +14.3% |
| Tenchu | -3.3% | +35.4% |
| Naruto | -1.9% | +35.8% |

The thread would have to follow the DMA chain, decode VIF1 and run VU1 on its
own copy of the memory. The emulation thread would accept a result only if
everything that the program loaded still has the same value.

### Benchmark series

* `gs_thread`: the build with the EE chains, then this one, both with Metal
  and queued presentation.
* `gs_thread_vs_software`: this build with the software GS, then with Metal.

## EE chains and longer windows

Measured the working tree on the reference host on 26 December 2026. This is
Step 4 of the [plan](plan.md#step-4--ee-instruction-chains-and-direct-data-pages)
and the scheduler part of Step 5. The
[technical reference](README.md#ee-iop-and-vector-execution) describes the
design.

**All eight scenes run 31–81% faster than with the VU1 lines alone. On this
machine six of them now exceed full speed on average. Robot Wars reaches 99%
and The Simpsons 47%.** Pictures, audio and GS memory stayed identical.

An average hides the slow fields. The 95th percentile lies between 17.7 and
36.2 ms, and only Tenchu keeps it within its field budget. A game that draws
every other field spends most of its time in one of the two.

### What changed

* **EE chains.** The burst loop used to check the budget, the page, the word,
  the opcode class and possible wait loops at every instruction. Now each
  operation has its own function. It reads the next word from RAM and calls
  the function for it, which compiles to a jump. No decoded instruction is
  kept, so the decode cache is gone.
* **Data pages.** Loads and stores find their page in a small table. One
  comparison covers the page, the address space and the alignment. Another
  one catches memory that DMA still has to read or write.
* **COP0, traps and interrupts** stay inside a burst when a guest kernel runs.
  VU0 programs also start, run and end there. Each of these used to end the
  burst.
* **VU chains.** The operations of a VU line call each other in the same way.
  STATUS is worked out only when a program reads it.
* **IOP lead.** The IOP runs ahead until it touches a device. It used to stop
  at every interrupt, and while the drive was looking for a sector.
* **Longer windows.** A window is the time that the board lets pass before it
  steps every device. It now lasts up to 1,024 ticks instead of 256 while the
  EE uses all of it. If VIF1 can interrupt, the window follows the DMA chain
  and the packet lengths to the next command that does. It used to stop eight
  ticks after the first bus grant.

### Work per field

Host instructions and cycles of the whole process per field, in millions, with
Metal and queued presentation. "Before" is the build with the VU1 lines.

| Game | Instructions before | After | Change | Cycles before | After | Change |
|---|---:|---:|---:|---:|---:|---:|
| The Simpsons: Hit & Run | 1,250 | 837 | -33.1% | 226 | 153 | -32.3% |
| Robot Wars | 896 | 471 | -47.5% | 158 | 86 | -45.7% |
| GTA: Vice City | 648 | 363 | -44.0% | 113 | 66 | -42.2% |
| GTA: San Andreas | 543 | 357 | -34.3% | 94 | 64 | -32.5% |
| Dragon Ball Z | 397 | 277 | -30.1% | 72 | 50 | -29.6% |
| Fullmetal Alchemist 3 | 445 | 334 | -25.0% | 76 | 57 | -25.1% |
| Tenchu | 560 | 432 | -22.9% | 96 | 72 | -24.3% |
| Naruto | 418 | 273 | -34.7% | 77 | 49 | -35.5% |

The scheduler has a fixed cost of about 650 host cycles for each turn. Turns
per field, in thousands, before and after VU0, COP0 and the longer windows:

| | Simpsons | Robot Wars | Vice City | San Andreas | Dragon Ball Z | FMA 3 | Tenchu | Naruto |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Before | 59.8 | 40.9 | 39.9 | 14.7 | 15.3 | 6.3 | 18.8 | 22.5 |
| After | 26.3 | 9.1 | 17.9 | 9.7 | 8.0 | 5.8 | 8.9 | 9.7 |

### Timing

Three pairs of 60-field runs in A/B/B/A order, with Metal and queued
presentation. Rates are medians in fields/s. Repeats of a build agree within
3%.

| Game | Before | After | Change | Full speed | p95 before, ms | p95 after, ms |
|---|---:|---:|---:|---:|---:|---:|
| The Simpsons: Hit & Run | 19.43 | 28.31 | +45.7% | 47% | 53.10 | 36.02 |
| Robot Wars | 27.29 | 49.50 | +81.4% | 99% | 41.55 | 22.30 |
| GTA: Vice City | 37.88 | 63.98 | +68.9% | 128% | 49.87 | 28.24 |
| GTA: San Andreas | 39.89 | 57.47 | +44.1% | 115% | 48.79 | 36.18 |
| Dragon Ball Z | 58.45 | 82.29 | +40.8% | 137% | 33.30 | 23.28 |
| Fullmetal Alchemist 3 | 55.50 | 72.95 | +31.4% | 122% | 23.56 | 22.45 |
| Tenchu | 44.06 | 57.67 | +30.9% | 115% | 30.63 | 17.70 |
| Naruto | 54.53 | 82.73 | +51.7% | 165% | 36.83 | 24.15 |

The next table runs the software GS and Metal on the same new build. Metal
now wins in every scene.

| Game | Software | Metal | Metal / software | Software p95, ms | Metal p95, ms |
|---|---:|---:|---:|---:|---:|
| The Simpsons: Hit & Run | 16.91 | 27.29 | 1.61 | 69.62 | 37.41 |
| Robot Wars | 19.47 | 47.59 | 2.44 | 52.81 | 22.81 |
| GTA: Vice City | 27.11 | 62.60 | 2.31 | 70.12 | 28.92 |
| GTA: San Andreas | 29.53 | 57.23 | 1.94 | 76.06 | 35.71 |
| Dragon Ball Z | 30.92 | 82.43 | 2.67 | 63.60 | 23.34 |
| Fullmetal Alchemist 3 | 40.77 | 72.17 | 1.77 | 44.98 | 22.75 |
| Tenchu | 33.80 | 57.13 | 1.69 | 30.46 | 17.88 |
| Naruto | 49.14 | 81.88 | 1.67 | 46.04 | 24.44 |

### Timing errors found and fixed

Random machine programs and directed tests found these. None had changed a
picture or a sound in the eight scenes.

* The delay of eight ticks before an interrupt reaches the EE counted from the
  end of the current grant, not from the request. It therefore depended on how
  the board cut the time.
* The INTC and the DMAC shared one delay counter. A request that the game
  acknowledged in time still shortened the delay of the next one.
* A wait for VU0 could run up to seven ticks past a timer interrupt of COP0.
* A polling loop could read a word before DMA had written it.
* A loop that polls VIF0_STAT could see the end of a VU0 program one tick
  late.

### Checks

* `scripts/build.sh check` passes with 2,789 tests, and `scripts/build.sh
  cross` for all 16 targets.
* `OBELISK_PS2_VERIFY_GPU=1` found no differing pixel in any of the eight
  scenes over 40 and 180 fields, with 256 or 64 lanes.
* All eight scenes match `OBELISK_PS2_LOCKSTEP=1` over 180 fields. That mode
  no longer uses wait loops either, so it now also checks those.
* Random EE programs with random budgets leave the same state as `Cpu::step`.
  They include code that changes itself, TLB writes, guarded memory, traps
  and VU0 programs.
* Random machine programs with a small kernel leave the same state with
  grouped and single grants. They start DMA, VU1 and VU0, raise interrupts
  from every source, and poll device registers.
* Deliberate errors show what the tests can find. On the final code, the tests
  catch 76 of 77 errors in the VU code. The list for the EE, the IOP and the
  scheduler has 147. Directed tests caught 72 of them, on earlier states of
  the code. The other 75 had slipped through before, or only random programs
  catch them. They ran again on the final code, and seven were not caught.
  Four of the seven only cost speed.
* **Four checks are covered by chance only.** They are the check for late
  readers of VU flags, the end of straight EE code at a page boundary, and the
  two checks for another DMA channel that replaces a tag or data which the
  window has read ahead. Earlier versions of the random programs did catch
  these errors. Each check still needs a test of its own.

### Where the main thread spends its time

A sampling profile of each scene with Metal and queued presentation, in
percent of main-thread samples:

| Game | EE | VU | VIF, DMA, GIF | GS | Scheduler and EE bus | IOP, SPU2 | Waits and system | Probe and other |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| The Simpsons: Hit & Run | 26.1 | 32.2 | 15.9 | 8.2 | 12.5 | 0.4 | 2.8 | 1.9 |
| Robot Wars | 43.7 | 26.8 | 7.0 | 11.1 | 5.9 | 0.5 | 3.0 | 2.2 |
| GTA: Vice City | 38.9 | 30.1 | 7.0 | 7.4 | 9.1 | 1.0 | 3.2 | 3.2 |
| GTA: San Andreas | 25.7 | 33.5 | 6.3 | 10.0 | 6.2 | 0.5 | 14.5 | 3.2 |
| Dragon Ball Z | 31.1 | 26.7 | 9.3 | 15.2 | 8.6 | 1.4 | 5.1 | 2.6 |
| Fullmetal Alchemist 3 | 22.1 | 31.6 | 15.4 | 10.7 | 11.6 | 0.7 | 3.7 | 4.0 |
| Tenchu | 13.6 | 23.3 | 24.9 | 18.4 | 12.3 | 0.7 | 4.4 | 2.4 |
| Naruto | 34.3 | 25.0 | 11.0 | 8.5 | 9.8 | 2.3 | 5.6 | 3.5 |

"Waits and system" is time outside the program. In San Andreas it is mostly
the wait for the pages of the blur.

### Open points

* At this point every write to a DMAC or INTC register ended a burst, up to 5,400 times
  per field in The Simpsons. See the later [DMA setup results](#idle-dma-setup-with-the-standard-iop-limit).
* Masked VU0 errors appeared late to programs polling INTC_STAT.
  [The scheduler now observes them at retirement](#polling-masked-vector-interrupts).
* The D and T bits of VU programs had no effect. [Vector unit control](#vector-unit-stops-and-resets) now implements them.
* On 32-bit Arm the functions of a chain nest, up to 256 deep. No device with
  such a processor has run them.
* No phone has run this code.

### Benchmark series

* `ee_chains`: the build with the VU1 lines, then this one, both with Metal.
* `ee_chains_vs_software`: this build with the software GS, then with Metal.

## VU1 lines

Measured the working tree on the reference host on 26 December 2026. This is
Step 3 of the [plan](plan.md#step-3--vu1-lines-and-undo-deduplication). The
[technical reference](README.md#ee-iop-and-vector-execution) describes the
design.

**The scenes run 10–26% faster. The whole process needs 13–25% fewer host
instructions per field.** Pictures, audio and GS memory stayed identical.

### What changed

* **Lines.** The issue loop asked the same questions at every pair of VU1
  instructions: whether the code had changed, whether the pair stalls, which
  flags it sees and whether the divider is done. It now decodes up to 16
  pairs at a time into a line, which holds the answers. A line runs as a flat
  list of operations.
* **Empty cycles.** Stalls and pairs without an operation make up 23% of the
  VU1 cycles in The Simpsons. They only add to the cycle count now.
* **Undo log.** While VU1 runs ahead of the board, it saves the old contents
  of a quadword once. It used to save them at every store.
* **Micro memory** can only be written through one function, which counts.
  Lines are compared with the memory again only after such a write.

EFU operations still take the scalar path. They need at most 1.5% of the VU1
cycles, in Robot Wars and Naruto.

### Work per field

Host instructions and cycles of the whole process per field, in millions, with
Metal and queued presentation. "Before" is the build with all of Step 2.

| Game | Instructions before | After | Change | Cycles before | After | Change |
|---|---:|---:|---:|---:|---:|---:|
| The Simpsons: Hit & Run | 1,585 | 1,250 | -21.1% | 292 | 227 | -22.4% |
| Robot Wars | 1,058 | 897 | -15.2% | 186 | 172 | -7.4% |
| GTA: Vice City | 745 | 648 | -12.9% | 139 | 126 | -9.3% |
| GTA: San Andreas | 648 | 544 | -16.1% | 118 | 104 | -11.8% |
| Dragon Ball Z | 479 | 397 | -17.1% | 83 | 75 | -9.7% |
| Fullmetal Alchemist 3 | 590 | 445 | -24.5% | 96 | 79 | -18.0% |
| Tenchu | 645 | 560 | -13.1% | 111 | 104 | -6.6% |
| Naruto | 505 | 418 | -17.3% | 94 | 84 | -10.8% |

### Timing

Three pairs of 60-field runs in A/B/B/A order, with Metal and queued
presentation. "Before" is the build with all of Step 2. Rates are medians in
fields/s.

| Game | Before | After | Change | p95 before, ms | p95 after, ms |
|---|---:|---:|---:|---:|---:|
| The Simpsons: Hit & Run | 15.12 | 18.50 | +22.4% | 73.32 | 55.78 |
| Robot Wars | 23.02 | 26.49 | +15.1% | 47.84 | 42.71 |
| GTA: Vice City | 33.43 | 37.25 | +11.4% | 56.39 | 51.38 |
| GTA: San Andreas | 35.92 | 40.01 | +11.4% | 53.32 | 49.14 |
| Dragon Ball Z | 49.56 | 58.16 | +17.4% | 39.33 | 33.22 |
| Fullmetal Alchemist 3 | 43.73 | 55.04 | +25.9% | 33.77 | 24.43 |
| Tenchu | 40.00 | 44.21 | +10.5% | 32.75 | 30.46 |
| Naruto | 45.51 | 51.16 | +12.4% | 44.67 | 40.41 |

### Checks

* All eight scenes match `OBELISK_PS2_LOCKSTEP=1` over 180 fields. That mode
  retires every bus grant alone and never lets VU1 run ahead.
* `OBELISK_PS2_VERIFY_GPU=1` found no differing pixel over 40 fields, with 256
  or 64 lanes.
* Random programs with random budgets leave the same saved state as the scalar
  interpreter. That includes runs that are taken back, code that changes
  between two runs, and one cache that serves several cores.
* All 65 deliberate errors in the new code made a test fail. Before that, some
  had survived. The random programs did not have flags from before a loop, a
  changed pair in the longest line, or a line that starts with an E bit.
* `scripts/build.sh check` passes with 2,719 tests, and `scripts/build.sh
  cross` for all 16 targets.

### Benchmark series

* `vu_lines`: the build with all of Step 2, then this one, both with Metal and
  queued presentation.

## Raw uploads, GPU fallbacks, two staging regions and larger passes

Measured the working tree on the reference host on 25 December 2026. These
changes build on the
[exact fast path and one-pixel lanes](#exact-interpolation-fast-path-one-pixel-lanes-and-grouped-gpu-uploads)
below. They complete Step 2 of the
[plan](plan.md#step-2--residual-gs-fallback-elimination-async-mid-field-kicks--tile-bandwidth-tuning).
The [technical reference](README.md#ps2-drawing-on-the-gpu) describes the
design.

**The GPU now draws every primitive inside the scissor, except for one blur
per field in San Andreas. GS work on the device fits the field budget in all
eight scenes. The scenes run 4–36% faster than before if the core waits for
each picture, and 20–67% faster with queued presentation.** Pictures, audio
and GS memory stayed identical.

No phone has run the new kernels. Three desktop Vulkan drivers have, without
a validation message.

### What changed

* **Raw uploads.** The CPU used to queue an address, data and a mask for
  each IMAGE word. It now stages the words as the guest sent them, with one
  descriptor per transfer. A new kernel computes the addresses. The GIF, the
  VIF and the DMA controller pass image data on in bulk.
* **Fewer draws on the CPU.** The GPU now draws into the depth formats, copies
  from tiles that start outside the target, and handles most draws that read
  their own target. It cuts such a draw into at most 16 bands of rows if two
  of its pixels depend on each other.
* **Two staging regions.** Each submission has its own region for everything
  that the host sends, and waits only for the previous one in that region.
  Before, the host could not prepare a submission while the device ran one.
* **Larger passes.** An upload into a texture of the open pass used to end the
  pass. Now the device first saves the old page, and the draws before the
  upload sample the saved copy. The same works for pages that the CPU
  replaces and for textures in the high bits of a depth buffer.
* **Cheaper kernels.** Every lane of the draw kernel stepped through every
  primitive in its tile. Each lane now looks for its own next primitive.
  Triangles with 16-bit coordinates use 32-bit edge products, and the bin
  kernel skips tiles that a triangle misses.
* **Metal V1.** With a V1 frontend, the core drew in software, except for the
  last batch of a field, which it drew on both sides. It now keeps GS memory on
  the device, as with V2.
* **Queued presentation in the probe.** `OBELISK_PS2_QUEUED=1` submits a
  picture and goes on, as a V2 frontend does. The probe used to wait for each
  picture.

### Why three scenes exceeded the device budget

Captures of four fields per scene showed two causes.

* **Small passes.** Games replace a texture between two draws that use it, or
  upload one for the next draw. Each upload ended the pass. The Simpsons ran
  187 draw passes and 196 upload passes per field and needed six submissions,
  because a batch holds at most 64 passes.
* **Tiles full of primitives that miss.** Robot Wars draws its shadows as
  about 4,100 long, thin, blended triangles in one pass, which took half of
  the device time of a field. Their bounds cover many tiles that the
  triangles do not touch.

The table counts, over 4 fields, the uploads that ended a pass and the passes
that remain.

| Game | Uploads next to the pass | Uploads into its textures | Draw passes/field | Upload passes/field |
|---|---:|---:|---:|---:|
| The Simpsons: Hit & Run | 513 | 223 | 5.8 | 4.8 |
| Robot Wars | 41 | 4 | 6.0 | 3.8 |
| GTA: Vice City | 201 | 0 | 3.0 | 2.2 |
| GTA: San Andreas | 192 | 2 | 11.5 | 2.5 |
| Dragon Ball Z | 31 | 54 | 29.5 | 5.8 |
| Fullmetal Alchemist 3 | 60 | 154 | 24.5 | 3.0 |
| Tenchu | 31 | 251 | 13.0 | 7.5 |
| Naruto | 41 | 29 | 13.5 | 4.8 |

A field now needs one submission, or two in Robot Wars.

### Accuracy errors found in the earlier code

Directed scenes reproduced each one. None had shown up in the eight games.

* A draw that sampled the depth of a page read a stale copy, if an earlier
  draw of the batch had used a texture in the high bits of that page.
* A CPU copy into a depth buffer took effect before pending draws that only
  test against it.
* If the device failed after a CPU copy and a transfer had replaced the same
  page before one draw, the pixels of the transfer were lost.
* The kernel could compute a zero Q with the wrong sign, which flips the sign
  of S/Q and T/Q.
* On Vulkan hosts that can lose the context, a stage after a GS reset copied
  the device's old pages over the new ones.

### Checks

* `OBELISK_PS2_VERIFY_GPU=1` found no differing pixel in any of the eight
  scenes over 40 and 180 fields, with 256 or 64 lanes. That build had
  assertions and overflow checks enabled.
* Synchronous and queued presentation gave the same pictures and sound over
  60 fields in all eight scenes.
* `scripts/build.sh check` passes with 2,715 tests, and `scripts/build.sh
  cross` for all 16 targets.
* Random mixes of draws, transfers, copies, readbacks and state captures on
  shared pages match the software GS, also if the device fails or changes in
  between. Other tests compare 13 upload formats, passes at their limits, and
  fields in flight.
* The device tests and the Tenchu and Dragon Ball Z captures pass on
  MoltenVK, KosmicKrisp and lavapipe, with Khronos validation and shader
  hazard checks enabled. The layer ignores buffer accesses in shaders unless
  both `VK_KHRONOS_VALIDATION_VALIDATE_SYNC` and
  `VK_KHRONOS_VALIDATION_SYNCVAL_SHADER_ACCESSES_HEURISTIC` are 1.
* Each of 110 deliberate errors in the new code made a test fail, 13 of them
  in the Vulkan backend. Two others cannot change a result: Metal waits twice
  for one event, and the bin kernel may keep a primitive that misses its tile.
* One error got through all of this. Two draws of a pass could write the same
  address. The [GS thread section](#a-race-in-the-passes) describes it.

### Timing

Three pairs of 60-field runs in A/B/B/A order, with Metal in both builds.
"Before" is the build with one-pixel lanes and grouped uploads. In these
pairs the core waits for each picture. "After, queued" is the same new build
with queued presentation, from the runs of the next section. Rates are
medians in fields/s.

| Game | Before | After | Change | p95 before, ms | p95 after, ms | After, queued | Against before |
|---|---:|---:|---:|---:|---:|---:|---:|
| The Simpsons: Hit & Run | 12.61 | 13.07 | +3.6% | 85.27 | 79.98 | 15.12 | +20% |
| Robot Wars | 13.75 | 18.76 | +36.4% | 75.98 | 58.07 | 23.02 | +67% |
| GTA: Vice City | 22.06 | 25.54 | +15.8% | 77.96 | 75.76 | 33.43 | +52% |
| GTA: San Andreas | 26.00 | 30.48 | +17.2% | 74.69 | 63.90 | 35.92 | +38% |
| Dragon Ball Z | 34.04 | 41.24 | +21.2% | 57.25 | 47.69 | 49.56 | +46% |
| Fullmetal Alchemist 3 | 33.41 | 35.58 | +6.5% | 46.99 | 45.12 | 43.73 | +31% |
| Tenchu | 25.26 | 30.56 | +21.0% | 46.71 | 42.41 | 40.00 | +58% |
| Naruto | 31.21 | 38.79 | +24.3% | 66.16 | 51.61 | 45.51 | +46% |

Each change was also timed on its own against the state before it. The raw
logs of these runs are lost, so the CSV does not include them. The first two
columns use synchronous presentation, and the last one queued presentation.

| Game | Raw uploads | GPU fallbacks | Queued presentation | Second region |
|---|---:|---:|---:|---:|
| The Simpsons: Hit & Run | +3.1% | +1.0% | +5.8% | +7.8% |
| Robot Wars | +14.9% | +0.6% | +39.1% | +0.0% |
| GTA: Vice City | +1.8% | +12.3% | +12.2% | +13.3% |
| GTA: San Andreas | +2.3% | +20.9% | +6.1% | +5.3% |
| Dragon Ball Z | -0.7% | +16.9% | +7.0% | +18.4% |
| Fullmetal Alchemist 3 | +2.9% | +1.3% | +4.9% | +10.1% |
| Tenchu | +15.3% | +0.7% | +28.8% | -0.3% |
| Naruto | +5.9% | +12.6% | +5.1% | +22.6% |

### Device time

Milliseconds per field for all GS kernels, median of three runs of 60 fields
with synchronous presentation:

| Game | Before | After | Change | Field budget | Later build |
|---|---:|---:|---:|---:|---:|
| The Simpsons: Hit & Run | 37.94 | 15.49 | -59% | 16.68 | 11.60 |
| Robot Wars | 27.31 | 16.96 | -38% | 20.00 | 11.80 |
| GTA: Vice City | 18.12 | 8.22 | -55% | 20.00 | 6.36 |
| GTA: San Andreas | 12.55 | 7.27 | -42% | 20.00 | 4.56 |
| Dragon Ball Z | 13.38 | 11.16 | -17% | 16.68 | 7.26 |
| Fullmetal Alchemist 3 | 15.96 | 8.74 | -45% | 16.68 | 6.80 |
| Tenchu | 31.06 | 7.22 | -77% | 20.00 | 5.72 |
| Naruto | 9.51 | 6.51 | -32% | 20.00 | 4.49 |

The GPU raises its clock with the load, so times of builds with different
speeds do not compare exactly. "Later build" shows this: the
[EE chains](#ee-chains-and-longer-windows) build has the same
kernels, asks for more fields per second and gets shorter times. On captured
fields, with every time divided by that of a fixed reference kernel, the
larger passes and the cheaper kernels alone cut the device time by 44–81%.

### Where the main thread spends its time

A sampling profile of each scene with queued presentation, in percent of
main-thread samples:

| Game | GS on main thread | VU | EE | VIF, DMA, GIF | Scheduler | IOP, SPU2 | GPU waits |
|---|---:|---:|---:|---:|---:|---:|---:|
| The Simpsons: Hit & Run | 5.3 | 37.9 | 37.5 | 8.7 | 8.5 | 1.0 | 0 |
| Robot Wars | 9.1 | 25.9 | 49.1 | 6.0 | 7.3 | 1.2 | 0 |
| GTA: Vice City | 4.9 | 27.7 | 49.4 | 4.3 | 10.3 | 1.7 | 0 |
| GTA: San Andreas | 7.3 | 38.7 | 37.5 | 4.6 | 4.8 | 1.6 | 3.4 |
| Dragon Ball Z | 12.5 | 29.1 | 40.1 | 6.5 | 6.1 | 3.8 | 0 |
| Fullmetal Alchemist 3 | 7.1 | 33.8 | 40.1 | 7.3 | 4.5 | 3.3 | 0 |
| Tenchu | 14.7 | 29.4 | 22.3 | 18.8 | 10.3 | 2.6 | 0 |
| Naruto | 6.9 | 24.5 | 44.7 | 7.5 | 9.2 | 4.9 | 0 |

VU and EE work take 52–77% of the main thread. The rest of this section
measures that work for Steps 3 and 4.

### VU1 work per field

Counts in thousands per field, over 60 fields. A pair has an upper and a lower
instruction.

| | Simpsons | Robot Wars | Vice City | San Andreas | Dragon Ball Z | FMA 3 | Tenchu | Naruto |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Cycles | 5,004 | 1,928 | 1,168 | 1,407 | 1,085 | 1,841 | 1,144 | 1,320 |
| Pairs with two operations | 1,248 | 579 | 876 | 906 | 416 | 817 | 738 | 636 |
| Pairs with one | 2,538 | 978 | 285 | 356 | 476 | 924 | 336 | 471 |
| Pairs with none | 681 | 339 | 2 | 23 | 181 | 79 | 53 | 34 |
| Stall cycles, % | 9.7 | 0.2 | 0.4 | 8.7 | 0.8 | 0.4 | 1.5 | 10.0 |
| Scalar fallback, % of cycles | 0.02 | 1.54 | 0 | 0.01 | 0 | 0.39 | 0 | 1.44 |
| Pairs between branches | 6.8 | 12.6 | 9.6 | 8.4 | 13.4 | 9.3 | 13.5 | 11.1 |
| Stores under a mark | 671 | 135 | 265 | 219 | 110 | 217 | 211 | 221 |
| First stores to a quadword | 338 | 96 | 172 | 163 | 97 | 193 | 190 | 177 |

* Operations on the R register never occur. EFU operations and a few flag
  writes are the only ones that leave the decoded path. Decoding them, the
  first task of the old Step 3, would gain at most 1–2% of VU1 time in two
  scenes.
* The issue loop spends about 65 host instructions per cycle on code compares,
  hazards, flag history and the divider, before any arithmetic.

### EE work per field

Counts in thousands per field, over 60 fields.

| | Simpsons | Robot Wars | Vice City | San Andreas | Dragon Ball Z | FMA 3 | Tenchu | Naruto |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Instructions | 3,054 | 3,106 | 2,243 | 1,633 | 1,208 | 937 | 760 | 1,038 |
| Per burst | 41 | 61 | 47 | 105 | 104 | 323 | 45 | 49 |
| Loads and stores, % | 41 | 38 | 33 | 31 | 30 | 32 | 26 | 32 |
| Fallback to `execute` | 125 | 133 | 144 | 115 | 100 | 29 | 49 | 48 |
| Translation hits | 1,350 | 1,246 | 765 | 534 | 396 | 306 | 215 | 350 |
| Translation misses | 117 | 47 | 48 | 35 | 11 | 20 | 18 | 18 |
| Host time per instruction, ns | 8.3 | 7.1 | 6.8 | 6.4 | 6.8 | 10.7 | 7.5 | 9.3 |

A second profile, with source lines, splits the EE time of four scenes by what
the burst loop does. Percent of main-thread samples:

| Part | Simpsons | Robot Wars | Vice City | Naruto |
|---|---:|---:|---:|---:|
| Checks around each instruction | 13.4 | 16.7 | 15.6 | 12.8 |
| Address translation for loads and stores | 7.9 | 10.2 | 9.6 | 6.5 |
| Integer dispatch and work | 6.1 | 7.9 | 8.9 | 5.8 |
| Instruction fetch and decode lookup | 2.4 | 2.5 | 3.0 | 2.0 |
| Loads and stores after translation | 2.7 | 3.8 | 3.9 | 2.3 |
| COP1, COP2, MMI and `execute` | 1.6 | 5.6 | 3.7 | 1.6 |
| Other | 1.2 | 0.8 | 1.3 | 0.6 |

The checks are the cycle budget, the page, the word, the opcode class and the
search for wait loops. Their answers are the same each time the code runs.

### Experiments for Steps 3 and 4

Each cell is the change in host cycles per field, with Metal and queued
presentation. Other programs ran at the time, so treat differences below 1% as
noise.

| Change | Simpsons | Robot Wars | Vice City | San Andreas | FMA 3 |
|---|---:|---:|---:|---:|---:|
| Translation cache with 256 entries instead of 64 | -1.4% | -2.0% | -0.2% | -3.9% | |
| Translation cache with 1,024 entries | -1.0% | -3.0% | -1.4% | -2.3% | |
| Also `LQ` and `SQ` without a bus call | -0.1% | -2.4% | -0.9% | | |
| Also 32,768 decode entries instead of 8,192 | -0.8% | +0.9% | -0.6% | | |
| VU1 lines, first prototype | -3.8% | -4.0% | | -1.9% | -5.5% |
| VU1 lines, second prototype | -2.6% | -3.5% | | -5.2% | -4.3% |

The third and fourth rows compare with the 256-entry cache. The prototypes
decode straight runs of pairs into lines, check the code once per line and
know the stalls inside it. Both match the scalar interpreter over random
programs and after rewinds. The second needs 3.6–6.1% fewer host instructions
per field. Lines that read flags or wait for the divider still take a slower
path in it, which uses 11% of the main thread in The Simpsons.

The [plan](plan.md#step-3--vu1-lines-and-undo-deduplication) uses these
numbers for Steps 3 and 4.

### Open points

* **The San Andreas blur.** Once per field, a draw samples its own target one
  pixel away. The software GS shows each pixel the results of the ones before
  it, and the GPU cannot repeat that order. Real hardware probably samples an
  older copy from its texture cache. That needs a test on hardware before the
  reference can change.
* **Frontends that use Metal V1.** RetroPal offers Metal V2 only if
  `RETROPAL_METAL_ASYNC=1`. With V1 the core waits for each picture, as in the
  synchronous rows above.
* **Failed submissions.** If a Metal command buffer fails, for example because
  the app moved to the background, the core stops presenting pictures, and
  pages that only the device had are lost. Step 7 of the plan tests this.
* **Phones.** The draw kernel has 1 MB of SPIR-V. On the reference host, Metal needs about 1.0 s for
  the library and 1.5 s for the pipeline at the first launch, and about 1 ms
  once they are cached. A phone needs longer. That is not measured yet.

### Benchmark series

* `metal_step2`: the build before raw uploads, then this one, both with Metal.
  The core waited for each picture.

## Exact interpolation fast path, one-pixel lanes and grouped GPU uploads

Measured the working tree on the reference host on 25 December 2026. These
changes build on the
[asynchronous kicks](#hardware-gs-parity-metal-timing-and-asynchronous-gpu-kicks)
below. They complete item 5 of Step 2 in the
[plan](plan.md#step-2--residual-gs-fallback-elimination-async-mid-field-kicks--tile-bandwidth-tuning)
and part of item 6. The
[technical reference](README.md#ps2-packets-worker-and-gpu-work) describes
the resulting kernel.

**GS device time fell by 16–57% per field, and the average field now fits
the device budget in five of the eight scenes, up from one. Metal beats
the software GS in Dragon Ball Z, Vice City and Fullmetal Alchemist 3, and
reaches 75–95% of its rate in the other five.** Pictures, audio and GS
memory stayed identical.

These results come from Metal. No Vulkan device has run the new kernels.

### What changed

* **Exact fast path.** For every interpolated value, the kernel repeated
  the CPU's 53-bit rounding with pairs of 32-bit integers. It now finds the
  exact quotient and remainder first. It repeats the rounding only when the
  remainder lies close enough to a boundary to change the result.
* **One pixel per lane.** Each 16 × 16 tile ran 64 lanes that shaded four
  pixels in turn. It now runs 256 lanes with one pixel each. This saved
  more time than the cheaper arithmetic. Passes with a 16-bit color or
  depth target keep both pixels of a word in one lane; without that rule
  two lanes overwrite each other's half.
* **Fallback for smaller devices.** Vulkan guarantees only 128 invocations
  per workgroup. The kernel therefore defaults to 64 lanes with four
  pixels each, and the Vulkan and Metal backends set its size constants
  for 256 lanes where the device can run them.
* **Grouped uploads.** The GPU upload path computed an address and queued
  an entry for every pixel, except in aligned 32-bit transfers. It now
  handles an aligned 64-bit IMAGE word of 16-bit, PSMT8 or PSMT4 pixels
  with one address, as the CPU path already did. PSMT4 also queues 8
  entries per IMAGE word instead of 16.
* **Debug panic.** `defer` converted infinite texture bounds to integers
  when the first vertex had a non-finite or very large texel coordinate.
  It discarded the result, so release builds drew correctly, but debug
  builds panicked. The random-triangle test below found it.

### Checks

* `scripts/build.sh check` passes: formatting, lint, tests in all four
  feature configurations, the C core probes and the release build.
  `scripts/build.sh cross` passes for all 16 targets, and the same lint
  passes for Linux and Android targets.
* `OBELISK_PS2_VERIFY_GPU=1` found no differing pixel in any of the eight
  scenes over 40 and 180 fields, with 256 or 64 lanes. Video and audio
  signatures match the asynchronous build.
* A Rust copy of the shader's fast path matches the f64 reference over 3
  million random cases. A second test places remainders next to the
  rounding boundaries, where too small a margin gives a wrong result.
* 15,000 random triangles, over five pairs of color and depth formats, give
  the same GS memory on the CPU and on Metal with either lane count. Each
  pass has more than 2,048 draws, so 64 lanes need two steps to load the
  draw masks of a tile.
* A unit test checks that the size chosen for Vulkan fits limits of 128,
  255, 256 and 1,024, and that the compiled kernel exposes both size
  constants. The kernel also passes `spirv-val` at either size.
* Each of nine deliberate errors in the lane selection fails a test or the
  shader build.
* GPU upload entries match the per-pixel CPU path for 13 formats and nine
  rectangles, and entries of one transfer never share bits. Each of six
  deliberate errors in the new path fails the test.
* The Tenchu and Dragon Ball Z captures replay on Metal with identical GS
  memory.

### Timing

Both builds of each comparison used Metal. Each rate is the median of two
60-field runs in A/B/B/A order, in fields/s. The kernel columns cover the
fast path and the new lanes together.

| Game | Before kernel | After kernel | Change | Before uploads | After uploads | Change |
|---|---:|---:|---:|---:|---:|---:|
| The Simpsons: Hit & Run | 11.045 | 11.940 | +8.1% | 11.880 | 12.600 | +6.1% |
| Robot Wars | 12.945 | 13.640 | +5.4% | 13.735 | 13.815 | +0.6% |
| GTA: Vice City | 19.040 | 22.015 | +15.6% | 22.185 | 22.525 | +1.5% |
| GTA: San Andreas | 20.470 | 26.270 | +28.3% | 26.325 | 26.385 | +0.2% |
| Dragon Ball Z | 24.390 | 33.865 | +38.8% | 34.325 | 34.190 | -0.4% |
| Fullmetal Alchemist 3 | 21.255 | 33.150 | +56.0% | 33.600 | 33.685 | +0.3% |
| Tenchu | 19.185 | 23.320 | +21.6% | 23.495 | 25.860 | +10.1% |
| Naruto | 23.290 | 27.985 | +20.2% | 28.250 | 30.745 | +8.8% |

Grouped uploads do not affect the software GS. Without Metal, builds with
and without them agree within 0.8% in Dragon Ball Z, Fullmetal Alchemist 3,
Tenchu and Naruto.

The next table runs the software GS and Metal on the binary with both
changes.

| Game | Software | Metal | Metal / software | Software p95 ms | Metal p95 ms |
|---|---:|---:|---:|---:|---:|
| The Simpsons: Hit & Run | 13.415 | 12.775 | 0.952 | 91.03 | 83.23 |
| Robot Wars | 17.215 | 13.910 | 0.808 | 61.93 | 75.43 |
| GTA: Vice City | 21.070 | 22.280 | 1.057 | 88.78 | 76.72 |
| GTA: San Andreas | 28.190 | 26.440 | 0.938 | 77.06 | 72.89 |
| Dragon Ball Z | 30.115 | 34.185 | 1.135 | 65.04 | 57.66 |
| Fullmetal Alchemist 3 | 32.485 | 33.595 | 1.034 | 48.91 | 47.02 |
| Tenchu | 33.880 | 25.525 | 0.753 | 32.75 | 46.50 |
| Naruto | 37.320 | 30.695 | 0.822 | 53.45 | 67.97 |

Other applications disturbed the first attempt at this comparison: two
software runs of Naruto differed by 11%. The table and the CSV use a
complete second run of all eight scenes, in which the runs of each build
agree within 3%.

### Device time

`recorded_case_gpu_time` replayed the same two captures as below. Each cell
is the best of three runs, in milliseconds.

| Draw kernel | Tenchu, 2 fields | Dragon Ball Z, 3 fields |
|---|---:|---:|
| Before | 76.7 | 92.0 |
| Fast path for integer channels | 63.3 | 81.8 |
| Fast path for STQ as well | 56.2 | 75.2 |
| 128 lanes, two pixels each | 41.4 | 47.5 |
| 256 lanes, one pixel each | 33.4 | 37.8 |

Each scene also ran 60 fields alone, before grouped uploads.

| Game | Before ms/field | After ms/field | Change | Field budget ms |
|---|---:|---:|---:|---:|
| The Simpsons: Hit & Run | 41.26 | 27.80 | -32.6% | 16.68 |
| Robot Wars | 31.81 | 26.62 | -16.3% | 20.00 |
| GTA: Vice City | 23.33 | 14.24 | -39.0% | 20.00 |
| GTA: San Andreas | 20.18 | 9.10 | -54.9% | 20.00 |
| Dragon Ball Z | 21.87 | 9.32 | -57.4% | 16.68 |
| Fullmetal Alchemist 3 | 34.39 | 14.79 | -57.0% | 16.68 |
| Tenchu | 41.63 | 23.38 | -43.8% | 20.00 |
| Naruto | 17.11 | 8.57 | -49.9% | 20.00 |

The Simpsons, Robot Wars and Tenchu still exceed their budget.

`OBELISK_PS2_METAL=64` runs the kernel with 64 lanes on any Mac. The table
compares both sizes with grouped uploads, as the mean of two 60-field runs.

| Game | 256 lanes ms/field | 64 lanes ms/field | 256 lanes fields/s | 64 lanes fields/s |
|---|---:|---:|---:|---:|
| The Simpsons: Hit & Run | 24.30 | 31.81 | 12.58 | 12.06 |
| Dragon Ball Z | 9.45 | 17.95 | 33.93 | 26.64 |
| Fullmetal Alchemist 3 | 14.90 | 27.96 | 33.27 | 24.87 |
| Tenchu | 24.52 | 29.36 | 25.09 | 23.05 |

That build still compiled the two sizes as separate kernels, which added
3.4 MB to the macOS probe. The single kernel takes the same device time:
over four alternating runs of Tenchu and Dragon Ball Z at each size, the
means differ by at most 5%, within the spread of the runs.

### Where the main thread spends its time

`sample` recorded 8 s of each scene with Metal and both changes. The columns
follow the [table below](#where-the-main-thread-spends-its-time-1). Each
cell is a percentage of main-thread samples.

| Game | GS waits | Present waits | GS on main thread | VU | EE | VIF, DMA, GIF | Scheduler | IOP, SPU2 | Other |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| The Simpsons: Hit & Run | 5.7 | 3.8 | 8.8 | 33.3 | 31.8 | 8.3 | 7.4 | 0.7 | 0.2 |
| Robot Wars | 12.0 | 13.4 | 13.4 | 16.6 | 33.6 | 4.8 | 4.9 | 0.8 | 0.5 |
| GTA: Vice City | 8.5 | 7.1 | 16.2 | 19.6 | 34.6 | 3.4 | 8.0 | 2.0 | 0.6 |
| GTA: San Andreas | 16.0 | 1.6 | 10.9 | 31.8 | 30.4 | 3.4 | 3.6 | 1.6 | 0.6 |
| Dragon Ball Z | 14.5 | 3.8 | 17.5 | 22.2 | 28.7 | 5.5 | 4.8 | 2.5 | 0.5 |
| Fullmetal Alchemist 3 | 19.0 | 1.8 | 8.1 | 28.4 | 27.3 | 7.2 | 3.7 | 3.0 | 1.4 |
| Tenchu | 7.5 | 10.5 | 24.4 | 20.5 | 14.5 | 13.6 | 7.2 | 1.6 | 0.2 |
| Naruto | 13.3 | 7.6 | 12.3 | 12.3 | 38.4 | 4.2 | 6.6 | 4.6 | 0.7 |

* VU and EE work together take 35–65% of the main thread, more than the GS
  work and its waits in every scene except Tenchu.
* Grouped uploads cut GS work on the main thread from 31.6% to 24.4% in
  Tenchu, from 20.7% to 12.3% in Naruto and from 14.6% to 8.8% in The
  Simpsons.
* Queuing upload entries (`push_gpu_upload`) still takes 12.3% of Tenchu's
  main thread.

### Benchmark series

[`ps2-bench.csv`](ps2-bench.csv) adds three series.

| Series | Baseline | Candidate |
|---|---|---|
| `metal_kernel` | Asynchronous binary, Metal | Fast path and 256 lanes, Metal |
| `metal_upload` | Fast path and 256 lanes, Metal | The same with grouped uploads, Metal |
| `metal_upload_vs_software` | Binary with both changes, software GS | Same binary, Metal |

The debug fix and the selectable lane count came after these runs. Neither
changes what the kernel draws with 256 lanes.

### Queued next

1. Stage raw IMAGE words and compute their addresses in the shader. An
   IMAGE word takes 8 bytes, and its queued entries take 24–192 bytes.
2. Move the remaining CPU fallbacks to the GPU: depth alias (Dragon Ball Z),
   copy origin (Fullmetal Alchemist 3), unsupported target formats (San
   Andreas, Naruto) and within-draw feedback (Vice City, San Andreas,
   Naruto). Each one stops to read pages back.
3. Stage into a second region while the device runs the previous
   submission.
4. Capture The Simpsons and Robot Wars with `OBELISK_PS2_GPU_RECORD` and
   find what keeps their device time above the budget.
5. Continue with Steps 3 and 4 of the plan, the VU1 lead `PairCache` and
   the EE data-page cache.

## Hardware GS parity, Metal timing and asynchronous GPU kicks

Measured the working tree on the reference host on 25 December 2026. These
changes build on the
[GPU checkpoint resolve](#gs-gpu-checkpoint-resolve-dirty-page-readback-and-shader-coverage)
below. They complete Step 1 of the
[plan](plan.md#5-detailed-end-to-end-next-steps-from-current-checkpoint-to-mid-tier-mobile-60-fps)
and its asynchronous kick item in Step 2. See the
[technical reference](README.md#ps2-packets-worker-and-gpu-work) for the
upload ordering and retire rules.

**The Metal GS matched the software GS in every field of all eight scenes,
and 99.96% of the primitives inside the scissor ran on the GPU. Metal was
still slower than the software GS in every scene.** Over 60 fields the
Metal build first ran at 36–76% of the software rate. Asynchronous kicks
raised it by 3.7–56.1%, to 56–89% of the software rate. The device spends
17–42 ms on GS work per field, more than the field budget in seven scenes.
Exact double-precision interpolation takes 40–45% of that time.

### Fixes found by the parity runs

* **Upload order.** Dragon Ball Z diverged at field 10,352 (green off by
  one) and Tenchu at field 4,201, and the number of differing words changed
  from run to run. Two `HOST -> LOCAL` transfers in one GPU upload pass
  wrote the same words, and the device applied their entries in no fixed
  order. The batch now tracks the 256-byte blocks that earlier transfers in
  the open pass wrote. A transfer that writes one of them again starts a
  new upload pass. With the split disabled, the two captures differ by 2
  and 16 words. With it, ten repeated replays of each match, and a
  regression test fails without it.
* **Stale pages after an asynchronous submission.** At field end, queued
  Metal and controlled-destroy Vulkan submit without waiting and clear the
  batch. The pages those passes write were not marked unmirrored until the
  next stage, so a CPU read or state save in between could use stale CPU
  pages. `Batch::retire` now marks every page the submitted passes may
  write. The byte-for-byte Metal test fails with the old clear.
* **Submission indices in the test.** The byte-for-byte test reused one
  Metal scanout for several fresh GS instances, so submission indices from
  one scene carried into the next. A session always creates its own
  scanout, so only the test was affected. It now creates one per scene.

### Coverage and staging changes

* **Upload queue.** The GPU upload path refused a zero pitch for PSMT4 or
  PSMT8 at DBW 1 (The Simpsons, Tenchu), PSMCT32 at DBW 0 (Dragon Ball Z)
  and an unaligned base near a page end (Naruto). Each refusal synced pages
  back to the CPU. Upload entries already use the CPU path's
  `Surface::address` mapping, so the queue now accepts any format and pitch
  when the destination has pending GPU work. Per field, The Simpsons fell
  from 28.6 resolves and 29.7 readback syncs to 6.6 and 0.1, Tenchu from
  13.9 and 13.9 to 6.0 and 0.0, and Dragon Ball Z from 5.2 and 12.6 to 1.5
  and 4.0. The earlier counts cover 12 fields and the later ones 40.
* **Staging.** Little-endian hosts copy the upload entries in one block,
  and Metal stages directly into its shared buffer. Each 32-entry upload
  workgroup gathers its dirty pages in shared memory and issues at most one
  device atomic per mask word. Replay device time fell from 79.4 to 76.3 ms
  on the Tenchu capture and from 92.2 to 91.2 ms on Dragon Ball Z.
* **Reject reasons.** `ps2-metrics` builds count each CPU fallback by
  reason.

### Parity

* `OBELISK_PS2_VERIFY_GPU=1` compares every Metal scanout with a CPU shadow
  and stops at the first differing pixel. All eight scenes completed 40 and
  180 fields with the final build, and 40 fields at each step before it.
  The 180-field runs kept the same video and audio signatures through
  asynchronous kicks.
* The paired runner compares the pictures and audio of both builds before
  it prints a row. It accepted all 116 runs below: 5,620 fields per build
  in the Step 1 comparison and 960 per build in each asynchronous
  comparison.
* `OBELISK_PS2_GPU_CASE=1` replays deferred records on the CPU instead of
  drawing immediately. It matched immediate drawing over 6 fields of Dragon
  Ball Z and Tenchu, so record packing preserves every draw.
* `OBELISK_PS2_GPU_RECORD` (with `ps2-debug`) captures the GS state and
  input of a field range. The ignored tests `recorded_case_matches_devices`
  and `recorded_case_gpu_time` replay a capture named by `OBELISK_GS_CASE`
  on the CPU and on Metal. They compare GS memory, bisect a divergence and
  time the device.

### Metal against the software GS

Step 1 ran one binary with the software GS (baseline) and with Metal
(candidate, `--candidate-metal`). Each cell is the median of two runs in
A/B/B/A order, in fields/s or p95 milliseconds.

| Game | Fields | Software | Metal | Metal / software | Software p95 ms | Metal p95 ms |
|---|---:|---:|---:|---:|---:|---:|
| The Simpsons: Hit & Run | 60 | 14.105 | 8.630 | 0.612 | 87.16 | 120.53 |
| Robot Wars | 60 | 18.205 | 12.290 | 0.675 | 57.79 | 85.55 |
| GTA: Vice City | 60 | 22.110 | 16.795 | 0.760 | 83.53 | 102.22 |
| GTA: San Andreas | 60 | 29.145 | 20.480 | 0.703 | 74.65 | 95.47 |
| Dragon Ball Z | 60 | 30.800 | 22.110 | 0.718 | 63.64 | 90.60 |
| Fullmetal Alchemist 3 | 60 | 33.390 | 16.870 | 0.505 | 48.02 | 109.34 |
| Fullmetal Alchemist 3 | 180 | 35.100 | 19.100 | 0.544 | 48.16 | 108.23 |
| Tenchu | 60 | 35.055 | 12.605 | 0.360 | 31.52 | 86.93 |
| Naruto | 60 | 38.475 | 21.410 | 0.556 | 51.67 | 99.43 |

The full movement sequences follow the
[input schedule](#reproducing-the-comparison), with one run per build.

| Game | Fields | Software | Metal | Metal / software | Software late | Metal late | Metal p95 ms |
|---|---:|---:|---:|---:|---:|---:|---:|
| The Simpsons: Hit & Run | 600 | 14.02 | 8.58 | 0.612 | 600 | 600 | 124.96 |
| Robot Wars | 500 | 16.68 | 11.43 | 0.685 | 500 | 500 | 102.08 |
| GTA: Vice City | 500 | 20.29 | 16.03 | 0.790 | 491 | 477 | 97.01 |
| GTA: San Andreas | 500 | 26.40 | 20.21 | 0.766 | 278 | 272 | 98.80 |
| Dragon Ball Z | 600 | 25.74 | 21.94 | 0.852 | 300 | 300 | 93.20 |
| Fullmetal Alchemist 3 | 600 | 33.94 | 18.16 | 0.535 | 300 | 300 | 112.85 |
| Tenchu | 500 | 36.67 | 14.76 | 0.403 | 500 | 500 | 80.09 |
| Naruto | 500 | 39.53 | 22.16 | 0.561 | 250 | 250 | 100.71 |

### Where the drawing ran

Each scene ran 40 fields with Metal and `ps2-metrics`. A culled primitive
has no pixel inside the scissor. Upload words are 64-bit IMAGE words, each
of which queues 2–16 upload entries.

| Game | Primitives | GPU | CPU | Culled | CPU reasons | Upload words/field | Resolves/field | Readback syncs/field |
|---|---:|---:|---:|---:|---|---:|---:|---:|
| The Simpsons: Hit & Run | 1,185,320 | 533,633 | 0 | 651,687 | | 175,333 | 6.6 | 0.1 |
| Robot Wars | 739,856 | 499,842 | 0 | 240,014 | | 790,216 | 4.0 | 0.0 |
| GTA: Vice City | 576,937 | 340,252 | 60 | 236,625 | feedback 60 | 91,454 | 2.0 | 0.2 |
| GTA: San Andreas | 287,365 | 200,900 | 480 | 85,985 | target format 400, feedback 80 | 93,814 | 2.0 | 1.5 |
| Dragon Ball Z | 781,948 | 549,173 | 320 | 232,455 | depth alias 320 | 136,931 | 1.5 | 4.0 |
| Fullmetal Alchemist 3 | 656,408 | 567,513 | 160 | 88,735 | copy origin 160 | 86,041 | 2.5 | 4.0 |
| Tenchu | 1,288,083 | 616,284 | 0 | 671,799 | | 415,360 | 6.0 | 0.0 |
| Naruto | 484,575 | 309,608 | 344 | 174,623 | target format 20, feedback 324 | 100,467 | 4.7 | 2.5 |

Of 3,618,569 primitives inside the scissor, 3,617,205 ran on the GPU.
No scene rejected a draw for AA1, a wide guard band or a target wrap.

### Where the main thread spends its time

`sample` recorded 8 s of each run. Every sample counts toward the innermost
subsystem on its stack. GS waits are waits for the software GS worker or,
with Metal, for the device in a resolve. Present waits wait for the field's
scanout. Each cell is a percentage of main-thread samples.

| Game | GS | GS waits | Present waits | GS on main thread | VU | EE | VIF, DMA, GIF | Scheduler | IOP, SPU2 | Other |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| The Simpsons: Hit & Run | Software | 8.2 | 0.0 | 3.1 | 37.2 | 34.0 | 8.3 | 8.1 | 0.7 | 0.4 |
|  | Metal, waiting | 35.2 | 3.1 | 9.5 | 21.6 | 19.7 | 5.0 | 5.0 | 0.6 | 0.3 |
|  | Metal, async | 11.7 | 3.5 | 14.5 | 27.8 | 27.8 | 6.9 | 6.5 | 1.2 | 0.2 |
| Robot Wars | Software | 18.7 | 0.0 | 6.2 | 21.2 | 41.0 | 5.8 | 5.8 | 0.8 | 0.4 |
|  | Metal, waiting | 27.5 | 11.8 | 11.0 | 14.1 | 27.4 | 4.0 | 3.6 | 0.4 | 0.2 |
|  | Metal, async | 15.0 | 13.8 | 13.0 | 15.7 | 32.4 | 4.5 | 4.5 | 0.7 | 0.4 |
| GTA: Vice City | Software | 36.8 | 0.0 | 4.0 | 17.4 | 29.7 | 3.0 | 7.0 | 1.5 | 0.6 |
|  | Metal, waiting | 29.3 | 9.0 | 12.7 | 13.9 | 24.3 | 2.6 | 6.4 | 1.4 | 0.4 |
|  | Metal, async | 18.7 | 9.6 | 14.1 | 17.0 | 28.2 | 3.0 | 7.0 | 1.8 | 0.6 |
| GTA: San Andreas | Software | 27.7 | 0.0 | 3.9 | 30.7 | 28.5 | 3.5 | 3.6 | 1.3 | 0.6 |
|  | Metal, waiting | 33.5 | 2.9 | 8.6 | 23.4 | 24.3 | 2.6 | 2.5 | 1.6 | 0.6 |
|  | Metal, async | 29.4 | 3.1 | 9.4 | 24.6 | 25.0 | 3.1 | 3.2 | 1.5 | 0.7 |
| Dragon Ball Z | Software | 42.8 | 0.0 | 4.6 | 18.6 | 22.8 | 4.3 | 4.1 | 2.4 | 0.4 |
|  | Metal, waiting | 43.1 | 8.0 | 10.4 | 13.7 | 16.2 | 3.3 | 3.1 | 1.6 | 0.5 |
|  | Metal, async | 36.4 | 7.4 | 12.3 | 15.3 | 19.6 | 3.5 | 3.2 | 1.8 | 0.5 |
| Fullmetal Alchemist 3 | Software | 37.6 | 0.0 | 5.6 | 23.7 | 20.8 | 5.7 | 3.4 | 2.3 | 0.9 |
|  | Metal, waiting | 57.5 | 1.1 | 4.4 | 17.5 | 12.3 | 3.7 | 2.0 | 0.9 | 0.6 |
|  | Metal, async | 44.0 | 1.4 | 6.3 | 20.3 | 17.8 | 5.3 | 2.7 | 1.5 | 0.8 |
| Tenchu | Software | 17.4 | 0.0 | 5.5 | 26.3 | 19.5 | 17.8 | 9.8 | 2.6 | 1.0 |
|  | Metal, waiting | 33.7 | 16.8 | 19.3 | 9.8 | 8.1 | 6.6 | 4.3 | 1.0 | 0.4 |
|  | Metal, async | 7.8 | 17.3 | 29.2 | 15.8 | 10.7 | 11.5 | 6.0 | 1.2 | 0.5 |
| Naruto | Software | 36.6 | 0.0 | 7.0 | 9.8 | 32.7 | 3.3 | 5.9 | 3.9 | 0.9 |
|  | Metal, waiting | 32.4 | 5.9 | 21.0 | 12.9 | 16.6 | 3.7 | 5.2 | 1.7 | 0.6 |
|  | Metal, async | 18.9 | 8.1 | 20.6 | 12.1 | 27.8 | 3.2 | 5.3 | 3.2 | 0.8 |

* With the software GS, the emulation thread waits for the GS worker for
  37–43% of its time in Dragon Ball Z, Fullmetal Alchemist 3, Vice City and
  Naruto. The rasterizer limits those scenes on either path.
* With waiting Metal, the device waits took 36–59% of the main thread. In
  Tenchu and Naruto, building upload entries (`Raster::upload` and
  `push_gpu_upload`) took most of the 19–21% of GS work on the main thread.
* Asynchronous kicks cut the waits most in Tenchu (33.7% to 7.8%) and The
  Simpsons (35.2% to 11.7%). Fullmetal Alchemist 3 still waits 44.0% of the
  time. About 90% of it is a resolve waiting for the previous submission
  before it reuses the shared staging buffer, reached from readback syncs
  (55%) and capacity flushes (45%).

### GPU cost

The probe sums the GPU start-to-end time of every GS command buffer and
prints it as `metal gs_gpu_ms`. Each scene ran 60 fields alone.

| Game | Device ms/field | Command buffers/field | Field budget ms |
|---|---:|---:|---:|
| The Simpsons: Hit & Run | 41.26 | 7.8 | 16.68 |
| Robot Wars | 31.81 | 5.0 | 20.00 |
| GTA: Vice City | 23.33 | 2.9 | 20.00 |
| GTA: San Andreas | 20.18 | 2.6 | 20.00 |
| Dragon Ball Z | 21.87 | 2.0 | 16.68 |
| Fullmetal Alchemist 3 | 34.39 | 2.9 | 16.68 |
| Tenchu | 41.63 | 7.0 | 20.00 |
| Naruto | 17.11 | 5.0 | 20.00 |

`recorded_case_gpu_time` replayed a 2-field Tenchu capture and a 3-field
Dragon Ball Z capture with parts of the draw kernel removed. Each cell is
device time in milliseconds.

| Draw kernel | Tenchu | Dragon Ball Z |
|---|---:|---:|
| Complete | 76.3 | 91.2 |
| Constant texture sample | 75.9 | 85.0 |
| Constant interpolation | 42.1 | 54.0 |
| Record walk and bounds only, no per-pixel work | 23.2 | 23.8 |
| None (binning and uploads only) | 8.8 | 8.2 |

Binning and uploads take about 8.5 ms, walking the binned records about
15 ms, tests, sampling and blending 19–30 ms, and interpolation 34–37 ms.
The CPU reference replays the same two Tenchu fields in 75.3 ms on one
core, so on this host the compute kernel is no faster than one CPU thread.
The kernel reproduces the CPU's 64-bit barycentric arithmetic with 32-bit
integer pairs, because Metal offers no double precision on this GPU.

### Asynchronous GPU kicks

A capacity or history flush that needs no pages back now submits without
waiting on queued Metal and controlled-destroy Vulkan. `Batch::retire`
marks the pages it may write, and the next stage waits for the device
before it reuses the staging memory. The first columns compare the Step 1
build with the asynchronous build, both with `--metal`. The last two
compare the asynchronous build with the software GS on the same binary.
Each rate is the median of two 60-field runs.

| Game | Metal before | Metal after | Change | p95 before ms | p95 after ms | Software | Metal / software |
|---|---:|---:|---:|---:|---:|---:|---:|
| The Simpsons: Hit & Run | 8.330 | 11.165 | +34.0% | 125.32 | 95.06 | 13.445 | 0.828 |
| Robot Wars | 11.915 | 13.185 | +10.7% | 88.16 | 79.56 | 17.515 | 0.752 |
| GTA: Vice City | 16.310 | 19.240 | +18.0% | 104.94 | 88.78 | 21.435 | 0.889 |
| GTA: San Andreas | 20.010 | 20.760 | +3.7% | 97.75 | 94.26 | 28.675 | 0.719 |
| Dragon Ball Z | 21.690 | 24.680 | +13.8% | 92.27 | 82.53 | 30.290 | 0.812 |
| Fullmetal Alchemist 3 | 16.665 | 21.195 | +27.2% | 110.23 | 82.89 | 32.795 | 0.648 |
| Tenchu | 12.425 | 19.395 | +56.1% | 88.45 | 59.84 | 34.550 | 0.561 |
| Naruto | 20.980 | 23.740 | +13.2% | 102.18 | 90.17 | 37.700 | 0.625 |

### Benchmark series

[`ps2-bench.csv`](ps2-bench.csv) adds five series.

| Series | Baseline | Candidate |
|---|---|---|
| `metal_paired` | Step 1 binary, software GS, 60 fields | Same binary, Metal |
| `metal_paired180` | The same for Fullmetal Alchemist 3 over 180 fields | Same binary, Metal |
| `metal_long` | Step 1 binary, software GS, full sequence | Same binary, Metal |
| `metal_async` | Step 1 binary, Metal | Asynchronous binary, Metal |
| `metal_async_vs_software` | Asynchronous binary, software GS | Same binary, Metal |

## GS GPU checkpoint resolve, dirty-page readback and shader coverage

Implemented Phases 0–2 of the GPU resolve and shader-coverage redesign in
the working tree on 24 December 2026, building directly on the
[exact bus loop, VU1 lead and IOP lead](#exact-bus-loop-vu1-lead-and-iop-lead)
changes below. See the [technical reference](README.md#ps2-packets-worker-and-gpu-work)
for the updated GS compute and residency architecture.

### Diagnosis that motivated this checkpoint

In previous builds, deferred GPU batches were cleared only by CPU software
replay (`Batch::replay`), and nothing read GPU results back into GS local
memory. Even with unlimited batch capacity and pass counts across 40-field
traces of all eight retail games, forced mid-field checkpoints would still
have replayed **89.7%** of deferred records on the CPU due to five causes:

1. **Vertex coordinate range and `STQ` sprites (23.1%):** vertices outside
   signed 16-bit range or perspective-textured `SPRITE` primitives.
2. **Texture feedback (18.1%):** primitives sampling pages written earlier
   in the open batch (or self-overlapping within a draw).
3. **256-page history pressure (15.6%):** live texture modifications and
   high-byte `Z` snapshots filling the history ring.
4. **Uploads into pending targets (15.0%):** `HOST -> LOCAL` transfers
   writing directly to CPU VRAM instead of ordering between GPU passes.
5. **`LINE` and `LINESTRIP` primitives (13.0%):** lines forcing immediate
   software checkpoints. (`LOCAL -> LOCAL` blits into pending targets
   accounted for **0 records** across all eight titles.)

### What is implemented at this checkpoint

* **Zero-overhead release replay & macOS headless Metal (`Phase 0`):**
  All `OBELISK_PS2_*` and `OBELISK_GS_TRACE` environment switches are
  latched once via `OnceLock` (eliminating `1.9%–3.8%` `getenv` lock
  overhead), snapshot save/load and `OBELISK_PS2_BENCH` run in pure
  `--release --features reference` builds without `ps2-debug`, and
  `gpu_hal::metal` builds on macOS under `feature = "reference"` (leaving
  packaged `macos/obelisk_psx_libretro.dylib` free of `Metal.framework`)
  to power `OBELISK_PS2_METAL=1` and `OBELISK_PS2_VERIFY_GPU=1`.
* **Hazard-proof GPU checkpoint resolve & demand-only readback (`Phase 1`):**
  Added `GsBackend` and `GsResidency` (`OnContextDestroy` on queued Metal V2
  and controlled-destroy Vulkan v5; `BeforeFrontend` with 1-frame
  `Batch::drop_prefix` context-loss retention on generic Vulkan hosts).
  Attaching a hardware backend drains and drops the `obelisk-gs` worker so
  `Raster` runs inline on the emulation thread without cross-thread GPU
  handle hazards or `prepare_ps2` lock cycles. Capacity is now `16,384`
  records across `64` passes (auto-split at `4,096` records per sub-pass).
  Capacity and history overflows call `flush_batch()` (`0 B` readback, no
  CPU replay); CPU fallbacks, `LOCAL -> HOST` downloads, state saves and
  controlled teardowns call `sync_for_cpu`, pulling only
  `gpu_unmirrored & needed_pages` tracked by a 512-bit (`16 × u32`) GPU
  `DIRTY` page mask (via a `HOST_VISIBLE | HOST_CACHED` Vulkan readback
  buffer when VRAM is uncached, and via `ob_metal_resolve_gs` clearing
  `header[0..2]` on Metal's internal queue to prevent double-draws).
* **Widened GS compute coverage & ordered GPU uploads (`Phase 2`):**
  Packed full 18-bit signed GS vertex coordinates (`[-65535, 65535]`) into
  unused upper bits of `record[37..38]` (`STRIDE = 42` preserved) with
  64-bit `edge64` and 53-bit `ratio64` barycentrics; added perspective
  `STQ` (`FST == 0`) and overflow-free `UV` `SPRITE` shading; added exact
  candidate-step DDA `LINE`/`LINESTRIP` shading; tightened texture page
  dependencies via clamped `Pages::texture_region` bounds; separated
  read-only `ZMSK == 1` depth tests from depth writes; and added ordered
  `HOST -> LOCAL` GPU upload sub-passes (`327,680` words in
  `ps2_gs_bin.comp`).

### Verification at this checkpoint

* **Formatting, Clippy & builds:** `cargo fmt --all -- --check`, Clippy
  with `-D warnings` across default features, `--no-default-features`, and
  `--all-targets --all-features`, and the default release Libretro library
  build all passed with zero warnings.
* **Workspace unit & conformance tests:** All tests passed across default,
  `--no-default-features`, and `--all-features` release configurations:
  `gpu-hal` (94), `obelisk-core-psx` (454), `cpu-r5900` (52),
  `cpu-r3000a` (83 across 5 suites), `audio-spu` (29), `obelisk-media`
  (51), and `emu-common` (2).
* **Focused GPU resolve & shader parity tests:** Dedicated tests verified
  4,096-record sub-pass splitting and `Batch::drop_prefix` version
  rebasing, zero-replay GPU checkpoint resolution with demand-only single-page
  readback, and byte-for-byte VRAM + scanout parity across combined
  18-bit guard-band triangles, `STQ` sprites with `NaN` `v[0].Q`,
  `LINESTRIP`, tight-bounded `1024 × 512` textures, and `HOST -> LOCAL`
  uploads into an active render target.

The parity and timing runs that this section queued are complete. The
current queue is in the [first section](#queued-next).

## Exact bus loop, VU1 lead and IOP lead

Measured the working tree against
[d8458ea](https://github.com/koundinyalanka1/obelisk/commit/d8458ea)
on 22 December 2026. See the
[technical reference](README.md) for the bus loop, the VU1 lead and
the IOP lead.

**Every scene ran faster, by 9.4–56.6%.** Busy phases now retire every
bus grant through one exact loop, and quiet phases can span IOP ticks.
The guest timing therefore differs from d8458ea. The reference is
`OBELISK_PS2_LOCKSTEP=1`, which retires every grant alone. The grouped
build matched it on all eight scenes over 181 fields: every field picture,
the audio, the pad polls and the final machine state.

### Timing

Both builds used `ps2-debug`, which snapshot loading requires. Each
scene ran 24 fields three times per build in alternating order. The
table gives the best rate of each build in fields/s.

| Game | d8458ea | Working tree | Change |
|---|---:|---:|---:|
| The Simpsons: Hit & Run | 10.91 | 14.55 | +33.3% |
| Robot Wars | 12.97 | 19.05 | +46.8% |
| GTA: Vice City | 20.69 | 22.64 | +9.4% |
| GTA: San Andreas | 31.33 | 35.62 | +13.7% |
| Dragon Ball Z | 24.60 | 30.82 | +25.3% |
| Fullmetal Alchemist 3 | 27.05 | 32.33 | +19.5% |
| Tenchu | 26.46 | 35.36 | +33.7% |
| Naruto | 23.76 | 37.21 | +56.6% |

### Accuracy fixes found by the lockstep comparison

* A Count delay loop (`MFC0 Count`, `SUBU`, `SLTIU`, `BNEZ`) repeats its
  registers at every back edge. The burst loop detector treated it as
  idle and skipped up to 1,024 cycles past its exit. Count now ends the
  proof.
* A grouped VU0 stall can spend up to eight cycles in one scalar step.
  The timer deadline now accounts for them. QMTC2.I and CTC2.I resume at
  an M bit and are not grouped.
* An IOP lead must end before an EE DMA transfer reaches IOP memory.
* VIF1 waits for a running program before a launch, but no longer
  stalls after launching onto an idle VU1.

### Not done

Mid-field GPU submission, LINE and LOCAL→LOCAL work in the compute
shader, a GPU-timed replay benchmark, multi-quadword VIF0, SIF and IPU
runs, and a direct data-page cache in the EE interpreter. VIF0, SIF and
IPU traffic was negligible in these scenes.

## Ordered GS passes, wait scheduling and EE decode

Measured [978cf35](https://github.com/koundinyalanka1/obelisk/commit/978cf3510c4d0a7c7390084ae9238ccf35a24810)
against [2593832](https://github.com/koundinyalanka1/obelisk/commit/25938320dfc87c6b3fae8b04a4228a4fdea85cba)
on 21 December 2026. See the [technical reference](README.md) for
the implementation and the [earlier checkpoint](#earlier-checkpoint-d7ab968)
for the first pass through the [plan](plan.md).

**All eight scenes reproduced the reference gameplay, audio and final
machine state. The median gain across games was 3.67%.** Long runs on
the reference host delivered **10.24–28.22 fields/s** with software scanout.
All eight missed native cadence. The separate Metal comparison measured
correctness and how much drawing reached the device.

### Timing with controller input and stereo audio

The [paired runner](../tests/bench-suite/bench_ps2.py) ran each scene
in baseline, candidate, candidate, baseline order. Each cell reports
the median of two rates in fields/s or two p95 field times. The
change is calculated from the median rates. Three decimals preserve
the midpoint of two rates printed to hundredths. The revised code was
faster in 15 of 16 pairs.

| Game | Fields/run | Before | After | Change | Before p95 ms | After p95 ms |
|---|---:|---:|---:|---:|---:|---:|
| The Simpsons: Hit & Run | 60 | 9.400 | 10.140 | +7.87% | 119.70 | 112.25 |
| Robot Wars | 60 | 11.655 | 11.740 | +0.73% | 91.76 | 91.95 |
| GTA: Vice City | 60 | 19.165 | 19.770 | +3.16% | 75.41 | 70.11 |
| GTA: San Andreas | 60 | 23.530 | 25.315 | +7.59% | 89.26 | 84.64 |
| Dragon Ball Z | 60 | 23.830 | 23.960 | +0.55% | 83.54 | 82.79 |
| Fullmetal Alchemist 3 | 180 | 24.565 | 28.025 | +14.09% | 72.32 | 61.41 |
| Tenchu | 60 | 24.385 | 25.300 | +3.75% | 41.82 | 41.46 |
| Naruto | 60 | 22.555 | 23.365 | +3.59% | 89.51 | 87.28 |

### Full movement sequences

Each scene ran alone for about ten seconds of guest time. Direction
changes and repeated button presses follow the schedule below. These
timings include emulation, sector reads, mixing and software scanout.
The game can present the same picture on two consecutive fields. The
distinct picture rate uses unique scanout fingerprints per scene.

| Game | Fields/s | p50 ms | p95 ms | Late / fields | Distinct pictures | Distinct/s |
|---|---:|---:|---:|---:|---:|---:|
| The Simpsons: Hit & Run | 10.24 | 97.79 | 111.72 | 600 / 600 | 536 | 9.15 |
| Robot Wars | 11.91 | 84.07 | 90.55 | 500 / 500 | 500 | 11.91 |
| GTA: Vice City | 18.10 | 62.25 | 73.18 | 495 / 500 | 499 | 18.06 |
| GTA: San Andreas | 23.53 | 42.45 | 87.52 | 284 / 500 | 251 | 11.81 |
| Dragon Ball Z | 21.67 | 3.95 | 119.49 | 300 / 600 | 300 | 10.84 |
| Fullmetal Alchemist 3 | 27.40 | 17.78 | 61.57 | 354 / 600 | 301 | 13.75 |
| Tenchu | 28.22 | 34.51 | 39.44 | 500 / 500 | 500 | 28.22 |
| Naruto | 24.82 | 3.25 | 84.52 | 250 / 500 | 251 | 12.46 |

Across the 4,300 fields, **3,283 exceeded their regional deadlines**
(16.68 ms NTSC, 20 ms PAL). The previous long run had 3,525 late
fields. These were separate sessions. The replays produced 3,138
distinct pictures summed across the eight games and 3,841,440 stereo
PCM frames at 48 kHz. No field was silent. Fullmetal Alchemist 3
accounted for 235 of the 242 fewer late fields. Its p95 still exceeded
60 ms. The Simpsons took 97.79 ms at the median, nearly six times its
16.68 ms budget.

### Full-length paired checks

The [first implementation](#regressions-found-during-implementation)
had more late fields in San Andreas and small, inconsistent changes
in Dragon Ball Z. We repeated the entire sequences in both orders
against the same baseline after the CPU fix. The Dragon Ball Z row
uses four measurements per build, with two runs in each order.
San Andreas uses two per build.

| Game | Fields/run | Before | After | Change | Before p95 ms | After p95 ms |
|---|---:|---:|---:|---:|---:|---:|
| Dragon Ball Z | 600 | 21.440 | 21.505 | +0.30% | 120.33 | 120.71 |
| GTA: San Andreas | 500 | 21.275 | 23.340 | +9.71% | 97.72 | 88.43 |

San Andreas missed 287 and 284 deadlines, compared with 288 in
each baseline run. Dragon Ball Z was faster in three of four pairs,
yet its median p95 rose by 0.38 ms. Every one of its eight runs missed
300 deadlines. The changes were smaller than the spread between runs,
so the evidence supports treating Dragon Ball Z as essentially unchanged.

Robot Wars was the only scene that lost a pair in the short suite.
Its median p95 also grew by 0.18 ms. In a separate 180-field repeat
it was faster in both orders, rising from 11.735 to 11.945 fields/s
(+1.79%). Median p95 fell from 91.49 to 89.82 ms. Every field in both
builds still exceeded the PAL deadline.

### What reached Metal

The graphics test ran 40 fields per game, starting from the
[same checkpoints](#reproducing-the-comparison) as the previous report.
Metal received **154,550 records on 240 fields**, up from 4,540 on 40.
The surviving commands accounted for **121,495,909 of 859,455,076
raster samples (14.136%)**. Tenchu sent only one small draw per field.
Robot Wars queued over two thirds of its draws and sent less than 2%
of its covered samples to the GPU.

| Game | Draw events | Queued | Replayed before scanout | Metal records | Submitted samples | All samples | Share |
|---|---:|---:|---:|---:|---:|---:|---:|
| The Simpsons: Hit & Run | 1,141,723 | 515,565 | 467,190 | 48,375 | 41,918,583 | 140,179,299 | 29.904% |
| Robot Wars | 739,856 | 499,831 | 489,962 | 9,869 | 2,862,034 | 159,669,539 | 1.792% |
| GTA: Vice City | 576,937 | 339,634 | 285,777 | 53,857 | 18,170,129 | 65,019,040 | 27.946% |
| GTA: San Andreas | 287,352 | 200,989 | 191,089 | 9,900 | 8,375,940 | 90,833,474 | 9.221% |
| Dragon Ball Z | 781,948 | 548,080 | 524,119 | 23,961 | 26,302,438 | 183,486,583 | 14.335% |
| Fullmetal Alchemist 3 | 656,408 | 329,489 | 322,929 | 6,560 | 13,424,640 | 62,435,153 | 21.502% |
| Tenchu | 1,288,111 | 616,484 | 616,444 | 40 | 10,200 | 89,264,806 | 0.011% |
| Naruto | 484,575 | 309,608 | 307,620 | 1,988 | 10,431,945 | 68,567,182 | 15.214% |
| **Total** | **5,956,910** | **3,359,680** | **3,205,130** | **154,550** | **121,495,909** | **859,455,076** | **14.136%** |

The [headless profiling run](README.md#attribute-field-costs) had
`gs.queued = gs.replayed = 3,359,680`. Its software scanout resolves
every remaining draw. Subtract `gs.scanout_replay` from `gs.replayed`
to isolate work the CPU had already taken back. For each of the 320 fields,
`gs.scanout_replay` equaled the Metal submission count. The two runs
also produced identical video and stereo fingerprints. The fractional
coverage uses the sum of `gs.submitted_samples` divided by the sum
of `gs.covered` across all fields. These count scissored
samples with scan masking and overdraw, before depth and alpha tests.
A sample can be overwritten. This measurement cannot tell how many final
display pixels came from the GPU or how much time it saved.

The [GS renderer](README.md#ps2-packets-worker-and-gpu-work) now
interpolates varying Z, arbitrary-area Gouraud colors and perspective
STQ. It samples indexed textures through the palette and assigns both
halves of a 16-bit word to one shader lane. A barrier orders separate
passes when a draw reads an earlier target. A barrier between draws
cannot order competing pixels **within** one draw. Such feedback still
uses the CPU, as do unsupported primitives and transfers that need
pending output. Independent uploads and blits stage dirty pages. A
later upload can replace an earlier texture without losing the bytes
that pending draws need. The history holds up to 256 pages of 8 KiB.

### Scheduler and instruction costs

Each row averages the four grant bins over 40 fields. The total change
uses the original counts. The last column counts VU1 cycles issued
while the EE had already proved it could wait.

| Game | Prior grants/field | New grants/field | Change | VU1 cycles during verified waits |
|---|---:|---:|---:|---:|
| The Simpsons: Hit & Run | 656,561 | 533,729 | −18.71% | 68,888,916 |
| Robot Wars | 439,461 | 437,681 | −0.40% | 1,239,589 |
| GTA: Vice City | 221,571 | 165,426 | −25.34% | 28,740,731 |
| GTA: San Andreas | 176,330 | 88,415 | −49.86% | 49,908,123 |
| Dragon Ball Z | 220,664 | 218,097 | −1.16% | 6,302,183 |
| Fullmetal Alchemist 3 | 296,511 | 170,017 | −42.66% | 70,446,742 |
| Tenchu | 234,353 | 203,830 | −13.02% | 22,569,518 |
| Naruto | 282,622 | 259,727 | −8.10% | 10,739,991 |

Total grants fell **17.85%**, from 101,122,883 to 83,076,865. Across
819,906,561 EE wait ticks, the scheduler issued 258,835,793 VU1 cycles
inside verified waits. This lets the unit follow live branches up to
a device deadline, stopping before a visible event such as XGKICK.
The IOP now checks multi-instruction read-only loops for an exact
repeat of registers, branch slots and delayed loads. Short jumps still
have a dedicated path.

**No retail sample exercised grouped concurrent UNPACK.** The counter
`concurrent_unpack` stayed at zero in all 320 fields. The
[scheduler test](../crates/obelisk-core-psx/src/ps2/scheduler.rs)
exercises disjoint ranges, a wrapped overlap and the bus phase. A
changed address register or unknown dependency ends the overlap proof.
The retail measurements support the change to wait scheduling. They
give no estimate of an overlap speedup.

The [EE burst interpreter](README.md#ee-iop-and-vector-execution)
caches 8,192 decodes checked against live instruction words. It keeps
the PC pair and delay flag local, commits them on exits and borrows
validated RAM or scratchpad pages for aligned integer and COP1
transfers. Host register allocation is up to the compiler. The VU
path handles more destination masks and macro instructions while
preserving delayed MAC and sticky STATUS history. It retains the
existing double-precision intermediate for cancellation. These runs
establish agreement with the reference emulator, without resolving
silicon rounding differences.

### Regressions found during implementation

* **EE burst timing.** The first cached decoder produced the same
  pictures and audio while changing a few IOP RAM bytes in Vice City,
  San Andreas, Dragon Ball Z, Fullmetal Alchemist 3 and Naruto after
  180 fields. Shortening the scheduling horizon did not fix it. The new
  SPECIAL fallback omitted MTSA, forcing a scalar exit and moving an
  IOP observation point. Restoring MTSA to the burst fixed all five.
  [The opcode regression test](../crates/cpu-r5900/src/tests.rs)
  checks retirement boundaries and the shift amount against single steps.
* **CPU cost in a field with no draws.** At [dc3d851](https://github.com/koundinyalanka1/obelisk/commit/dc3d851ac31e0c594eb315db2a25b655a2439b9b),
  San Andreas was faster overall yet missed 298 and 299 deadlines in
  two 500-field runs, up from 285 and 288. Field 6022 went from 17.52
  to 20.09 ms in an isolated metrics pass. It had no VU cycles, no
  skipped EE ticks and identical grant bins. Of 3,045,760 instruction
  visits, 1,004,903 were COP1. Routing COP1 arithmetic directly to the
  floating-point unit, using checked page offsets for narrow and COP1
  transfers, and reserving cache probes for the integer dispatcher
  brought this field back to about 18.2 ms in warm isolated runs.
  The [memory test](../crates/obelisk-core-psx/src/ps2/ee_bus.rs)
  checks sign extension, raw floating-point payloads, alignment, code
  replacement and a live DMA source in RAM and scratchpad.

### Verification of the revised implementation

| Check | Evidence |
|---|---|
| Guest movement | The long replays matched per-field video and PCM fingerprints, DualShock polling and serialized machine state against the previous checkpoint. The eight end states were compared byte for byte. An extra observation field after each snapshot is outside the timed totals. |
| Short replays | All eight passed the 180-field state comparison, the 80-field controller and audio check, and the 40-field state comparison with deferred GS work enabled. |
| Libretro | The release C harness replayed 80 fields twice per title. All 1,280 video callbacks, stereo output, input checks and repeat saves passed. |
| Android emulator | All eight 40-field tests matched on the offline arm64-v8a emulator with 16 KiB pages. Temporary replay files were removed. |
| Metal | 320 fields matched all 4 MiB of GS local memory per field and 91,041,280 output pixels. Another 24 synthetic gradient and upload combinations and four stress cases up to 4,096 draws matched on the reference host. |
| Builds and tests | Formatting, Clippy, five core conformance runs and 16 cross-target type checks passed. Focused tests passed for R5900 (55), PS2 board (95), GPU (89), audio (29), media (51) and R3000A instruction pairs (24). Two opt-in tests stayed ignored in the audio and instruction-pair suites. |

In the [individual measurements](ps2-bench.csv), the series prefix
identifies the candidate commit. Both `dc3d851_` and `978cf35_` use
2593832 as the baseline. The suffix distinguishes the initial paired
tests, longer repeats, single long runs and full-length pairs.
The [comparison procedure](#reproducing-the-comparison) describes
the input schedules. The [profiling instructions](README.md#attribute-field-costs)
include the command for summarizing the CPU replay and coverage counts.

The timing runs use the software GS worker and software scanout. Metal
validation runs the translated shader, then compares against software.
Vulkan shader compilation and cross-target checks do not establish
runtime PS2 Vulkan performance. The Android emulator provides a
portability check. Physical-device thermals, sustained mobile frame
pacing, speaker playback, latency and audio underruns remain unmeasured.

## Earlier checkpoint d7ab968

Measured [d7ab968](https://github.com/koundinyalanka1/obelisk/commit/d7ab9681da10d1058e26b9319610399dea457d29)
on 21 December 2026 against [c6b8dc8](https://github.com/koundinyalanka1/obelisk/commit/c6b8dc8c93815f36e7bc86f9ebb1961a41efa3a8).
The [plan](plan.md) describes the proposed design. The
[technical reference](README.md) describes the running code.

**The eight gameplay replays retained picture, audio, input and end-state
parity. Native cadence remains out of reach in this build.** Rates over
the long runs were **9.65–27.25 fields/s** on the reference host.
The host runs reproduced the same 3,138 distinct pictures summed across
the eight scenes. See [paired timings](#paired-timings) for per-game changes
and [verification](#other-checks) for the limits of the tests.

All 16 pairs in the eight-game timing suite favored this build. The median gain across
games was **4.35%**, with per-game gains between **0.9% and 7.4%**.
Scheduler grants fell **16.3%** in separate profiling runs. The GPU
still handles only a small part of the retail workload.
The [implementation review](#implementation-review) separates the code
in this checkpoint from outstanding work in each stage.

### Gameplay measurements

#### Paired timings

Each game ran back to back in baseline, candidate, candidate, baseline
order. The table reports the median of the two fields/s measurements
per build and the median p95 field time. The percent change uses the
unrounded medians of the rates printed by the probe. Fullmetal Alchemist
uses a longer window because the [initial implementation](#checking-the-slow-fields)
had slower heavy fields. The other games use the same 60-field window
as their first repeat tests.

| Game | Fields per run | Before | After | Change | Before p95 ms | After p95 ms |
|---|---:|---:|---:|---:|---:|---:|
| The Simpsons: Hit & Run | 60 | 9.40 | 9.66 | +2.7% | 118.73 | 115.89 |
| Robot Wars: Arenas of Destruction | 60 | 11.21 | 11.71 | +4.5% | 95.00 | 91.31 |
| GTA: Vice City | 60 | 17.93 | 19.01 | +6.0% | 81.91 | 81.23 |
| GTA: San Andreas | 60 | 22.59 | 23.61 | +4.5% | 92.19 | 89.38 |
| Dragon Ball Z: Budokai Tenkaichi 3 | 60 | 23.66 | 23.86 | +0.9% | 83.83 | 82.86 |
| Fullmetal Alchemist 3 | 180 | 23.15 | 24.86 | +7.4% | 76.85 | 71.02 |
| Tenchu: Wrath of Heaven | 60 | 23.38 | 24.37 | +4.2% | 43.95 | 42.72 |
| Naruto Shippuden: Ultimate Ninja 5 | 60 | 22.35 | 22.57 | +1.0% | 90.77 | 89.95 |

Median p95 decreased in all eight scenes. The small changes in Dragon
Ball Z and Naruto are close to run-to-run variation. Two pairs establish
the direction in these runs, with limited evidence about other sessions
or scenes. The largest gain came from correcting VU1 cache collisions
in Fullmetal Alchemist. Its p95 fell by about 5.8 ms.

#### Longer runs

Each game ran alone on a reference host with the GS worker
and software scanout. Each row covers about ten seconds of **guest** time.
The measured interval includes emulation, sector requests, mixing and
scanout. Hashing, frontend presentation and physical audio playback are
outside it. A late field exceeded its regional deadline, about 16.68 ms
for NTSC and 20 ms for PAL. A distinct picture is a unique combination
of pixel count and scanout fingerprint in that run.

| Game | Target Hz | Fields/s | p50 ms | p95 ms | Late | Distinct / fields | Distinct/s |
|---|---:|---:|---:|---:|---:|---:|---:|
| The Simpsons: Hit & Run | 59.94 | 9.65 | 103.61 | 116.83 | 600 | 536 / 600 | 8.62 |
| Robot Wars: Arenas of Destruction | 50 | 11.53 | 86.82 | 93.33 | 500 | 500 / 500 | 11.53 |
| GTA: Vice City | 50 | 17.14 | 65.13 | 76.20 | 495 | 499 / 500 | 17.11 |
| GTA: San Andreas | 50 | 21.22 | 44.08 | 97.97 | 291 | 251 / 500 | 10.65 |
| Dragon Ball Z: Budokai Tenkaichi 3 | 59.94 | 21.45 | 5.62 | 120.05 | 300 | 300 / 600 | 10.72 |
| Fullmetal Alchemist 3 | 59.94 | 23.85 | 18.76 | 72.48 | 589 | 301 / 600 | 11.96 |
| Tenchu: Wrath of Heaven | 50 | 27.25 | 35.72 | 40.98 | 500 | 500 / 500 | 27.25 |
| Naruto Shippuden: Ultimate Ninja 5 | 50 | 23.76 | 3.20 | 88.78 | 250 | 251 / 500 | 11.93 |

The eight timed runs delivered 3,841,440 stereo frames at the guest's
48 kHz sample rate. Of those, 3,841,212 had a nonzero left or right
sample. **3,525 of 4,300 fields missed the guest deadline**. The earlier
baseline missed 3,545. These counts include repeated pictures. The PCM
comparison checks sample output. At these guest speeds, the core cannot
keep an audio device supplied at the nominal rate in real time.

#### Full-length checks for possible regressions

The first long samples for Dragon Ball Z and Naruto were slightly
below the older rates of 21.63 and 23.88 fields/s respectively. Both
games ran again in both orders with identical input for the entire
sequence, including the changes in direction. These rows are recorded
as `final_long_pairs` in the [CSV](ps2-bench.csv).

| Game | Fields per run | Baseline fields/s | Final fields/s | Change | Baseline p95 ms | Final p95 ms | Late per run on both |
|---|---:|---:|---:|---:|---:|---:|---:|
| Dragon Ball Z | 600 | 21.305 | 21.335 | +0.14% | 121.09 | 120.61 | 300 |
| Naruto | 500 | 23.620 | 23.855 | +0.99% | 89.19 | 88.40 | 250 |

Dragon Ball Z was faster in one order and slower in the other. Treat
its full-length result as effectively unchanged. Naruto was slightly
faster in both orders. Neither game showed a repeatable throughput loss.

### Earlier measurements and diagnosis

The next tables document the first implementation at
[8734f38](https://github.com/koundinyalanka1/obelisk/commit/8734f3856d9b0e7f288beb3db093ce1536612ca9)
before the VU1 cache fix. The baseline was the same in both rounds. The first build
missed 3,398 of 4,300 deadlines in its long run. The final build missed
3,525. Fullmetal Alchemist accounts for 117 of that difference. Its
p95 fell from 77.42 to 72.48 ms while the number of fields over
16.68 ms rose from 472 to 589. These long passes were separate sessions. The paired tests
compare each build against the original baseline.

Both comparisons use fields per second with the same checkpoint, buttons,
sticks and firmware within each pair. The 40-field pass ran all eight
games with one binary before switching, in baseline, candidate,
candidate, baseline order. The 60-field repeat kept the two binaries
adjacent for each game and reversed order on successive pairs. Values
are the median rates for each build. Percentage changes use the unrounded
medians of the rates printed by the probe.

| Game | 40 baseline | 40 new | Change | 60 baseline | 60 new | Change |
|---|---:|---:|---:|---:|---:|---:|
| The Simpsons: Hit & Run | 8.89 | 8.36 | -6.0% | 9.02 | 9.04 | +0.3% |
| Robot Wars: Arenas of Destruction | 10.93 | 10.19 | -6.8% | 10.82 | 11.20 | +3.5% |
| GTA: Vice City | 17.21 | 18.30 | +6.3% | 17.81 | 19.00 | +6.7% |
| GTA: San Andreas | 22.84 | 22.83 | -0.1% | 21.80 | 22.26 | +2.1% |
| Dragon Ball Z: Budokai Tenkaichi 3 | 22.88 | 22.92 | +0.2% | 23.70 | 23.88 | +0.8% |
| Fullmetal Alchemist 3 | 20.30 | 20.62 | +1.6% | 20.79 | 21.29 | +2.4% |
| Tenchu: Wrath of Heaven | 22.77 | 24.02 | +5.4% | 23.30 | 24.52 | +5.2% |
| Naruto Shippuden: Ultimate Ninja 5 | 21.36 | 21.68 | +1.5% | 22.29 | 22.56 | +1.2% |

The candidate won all 32 of the 60-field pairs. The biggest gains were
in Vice City and Tenchu. The Simpsons improved by just 0.3%, small enough
to treat as effectively unchanged. The initial 40-field slowdowns in
The Simpsons and Robot Wars occurred in a pass where their candidate
rates fell to 7.63 and 9.07 fields/s respectively. The same binary reached
9.09 and 11.30 in the other pass. The four later pairs per game did
not reproduce the dip. The two comparisons have different lengths, so
a second check used the exact 40-field range.

#### Checking the slow fields

The 40-field tests repeat the exact original range in adjacent pairs.
The Fullmetal Alchemist run extends the window to 180 fields because p95 had moved in the wrong direction.

| Game | Fields × pairs | Baseline fields/s | First build fields/s | Change | Baseline p95 ms | First build p95 ms |
|---|---:|---:|---:|---:|---:|---:|
| Fullmetal Alchemist 3 | 180 × 4 | 22.84 | 23.39 | +2.4% | 77.06 | 77.80 |
| The Simpsons: Hit & Run | 40 × 3 | 9.31 | 9.29 | -0.2% | 119.93 | 120.47 |
| Robot Wars: Arenas of Destruction | 40 × 3 | 11.24 | 11.63 | +3.5% | 95.88 | 93.86 |
| GTA: San Andreas | 40 × 3 | 23.60 | 24.20 | +2.5% | 91.73 | 91.58 |

Fullmetal Alchemist's first build delivered more fields per second, yet
all four 180-field pairs had a slower p95. One active field advanced
3,627,007 VU1 cycles while 553,737 scheduler grants were spent in
recognized EE waits. A host sample showed repeated VU dependency decoding.
VU1 routines spaced 4 KiB apart shared the same entries in a 512-entry
table. One entry per microinstruction pair eliminates this collision
and allows longer lookahead without trusting stale instructions. In the
same field after the fix, the EE still waited 4,757,962 ticks, now in
454,266 grants. The VU1 cycle count stayed at 3,627,007.

In a separate 60-field comparison, deferring EE writeback and counting
down to horizontal blank still left Fullmetal Alchemist at 80.09 ms p95
against 79.03 ms. Expanding the VU1 cache brought p95 to 72.86 ms
against 78.73 ms in the corresponding two-pair test. The test
`vu1_lookahead_keeps_all_four_code_banks_and_checks_rewrites` exercises
each bank, then overwrites a local instruction with XGKICK and requires
the lookahead to stop there.

[Individual timings](ps2-bench.csv) include both development rounds. The
`initial_` rows describe the first build. The `isolate_phasebeam`
candidate has deferred register writeback and the beam countdown.
`isolate_phasecache` adds the larger dependency table. The `final_`
series describe the final build. The long baseline and
candidate were recorded at different times. Use paired results to
judge speed changes.

### Correctness and regression fixes

The comparison uses one fixed gameplay checkpoint per game and the same
scripted controller events in both builds. Each long replay advances 500
PAL or 600 NTSC fields. The comparison run saves the machine before the
next field, then executes that extra field to complete the save command.
The timed run omits it. Eight end states matched **byte for byte**. The
[log comparator](../tests/bench-suite/compare_ps2.py) also matched the
ordered pad transactions, field numbers, region rates, pixel counts,
sample counts and both fingerprints including those eight extra records.
A fingerprint is a compact check. The Metal test separately compared
memory and pixels directly.

| Failure found during development | Cause and repair | Check that exposed it |
|---|---|---|
| Vice City produced the expected video and audio but a different IOP memory image | A status sample safe in a proven polling loop was also allowed in ordinary burst execution. `EeBus::wait_word` now handles polling independently. | The comparator catches the first difference in the failing 40-field save at byte 33,794,437. `wait_samples_do_not_extend_ordinary_mmio_bursts` checks that an ordinary load still yields. |
| Vice City and Fullmetal Alchemist diverged during longer EE bursts | Extending consecutive COP2 or unaligned transfers changed when the IOP observed a clock edge. The next transfer must be local, sequential, in the same page and inside the original observation window. | `adjacent_merge_operations_stop_at_the_original_iop_edge` exercises all eight clock phases. Both games passed the full state comparison. |
| Reset during a streamed DVD read failed in the C frontend probe | Boot metadata reads populated the sector window and hid the first guest read from the VFS callback. Only guest DVD requests now prime read-ahead. | `check_ps2` triggers a reentrant reset. The cancelled field must deliver neither video nor PCM. The following field must deliver the expected audio. |

These fixes apply to hardware conditions. No title, disc ID, GPU model or
host-specific timing table selects a workaround.

#### Other checks

| Path | Result |
|---|---|
| Rust and C | `./scripts/build.sh check` passed including five core conformance runs. Formatting, Clippy and the default release build passed. The probes cover PS1 and PS2, including synthetic disc swaps, PAL/NTSC, CDVD, stereo and save/restore. |
| Focused tests | 54 R5900, 92 PS2 board, 86 GPU, 29 audio and 51 media tests passed. The R3000A instruction-pair suite passed 23 tests. Two opt-in tests across the audio and instruction-pair runs remained ignored. |
| Cross compilation | `./scripts/build.sh cross` type-checked the workspace and tests for 16 target triples. |
| Headless replays | 8/8 matched at the 40-field and 180-field state boundaries. All eight 80-field input and audio comparisons passed. The longer 4,300-field run found zero silent fields. |
| Release Libretro | Two 80-field runs per game delivered 1,280 video callbacks in all. The C harness checked input polling, dimensions, pictures, 48 kHz stereo, regional cadence and identical serialized end states after replay. |
| Local Android emulator | 8/8 passed on arm64-v8a with 16 KiB pages. Each 40-field sequence matched host picture, PCM and controller events. The read-only emulator used sparse disc inputs and shut down after temporary-file cleanup. |
| Reference Metal | 320/320 fields agreed on all 4 MiB of GS memory per field and 91,041,280 output pixels in total. 40 fields had pending commands at submission. The submitted record count rose from 4,520 to 4,540. |
| Synthetic shader cases | Two 17-record cases plus 1,031 and 4,096 records on a 64 × 64 target each produced zero differing VRAM bytes and zero differing pixels. |
| Public fixture | Afterglow from field 1,200 produced 40 distinct pictures and 32,032 stereo frames. Worker, serial and metrics builds agreed. |


### Implementation review

#### 1. Field profiling

[FieldMetrics](../crates/obelisk-core-psx/src/ps2/mod.rs) records EE
grants, scalar work, exceptions, waits, vector cycles, kick stalls,
DMA service, VIF words, deferred IOP work, sound batches, movie blocks
and GS activity. [The frontend trace](../crates/obelisk-core-psx/src/playstation/trace.rs)
and [headless probe](../crates/obelisk-core-psx/examples/ps2_bringup.rs)
split draw-active and idle fields. The
[profiling recipe](README.md#attribute-field-costs) explains the units.
Host queue waits can overlap graphics work. Worker time cannot simply be
subtracted from field time to predict a GPU speedup. Per-device MMIO
exits, individual TLB misses, SIF packet counts and backend GPU timestamp
and fence attribution remain open.

Separate 40-field profiles per game compare the original algorithms
with counters enabled against the optimized code with the same counters.
Total grants fell **16.3%** across 320 fields. The bulk unpacker
handled **61,728,640 of 98,693,373** input words (62.5%).
Input word counts, VU cycles and draw counts agreed for every game.
Each row shows averages per field except for the bulk share, which is a
fraction of words. Worker and blocking times describe the new build.

| Scene | Grants before | Grants after | Change | Bulk UNPACK | Worker ms | Queue + drain ms |
|---|---:|---:|---:|---:|---:|---:|
| The Simpsons | 718,803 | 656,561 | -8.7% | 21.0% | 49.29 | 4.23 |
| Robot Wars | 530,954 | 439,461 | -17.2% | 98.4% | 42.30 | 9.38 |
| Vice City | 321,472 | 221,571 | -31.1% | 83.0% | 29.48 | 13.44 |
| San Andreas | 234,225 | 176,330 | -24.7% | 89.9% | 28.69 | 3.78 |
| Dragon Ball Z | 231,173 | 220,664 | -4.5% | 93.4% | 30.11 | 6.70 |
| Fullmetal Alchemist 3 | 436,105 | 296,511 | -32.0% | 58.8% | 20.79 | 4.48 |
| Tenchu | 259,216 | 234,353 | -9.6% | 55.9% | 26.80 | 3.97 |
| Naruto | 289,842 | 282,622 | -2.5% | 41.1% | 18.51 | 3.87 |

The next table separates fields by the presence of GS draws. Each percentile
uses the nearest rank. With only 20 or 40 observations in a group, p99 is
the observed maximum. Alternating cheap and expensive fields explain why
a low median can coexist with missed deadlines.

| Scene | Active / idle fields | Active p50 / p95 / p99 in ms | Idle p50 / p95 / p99 in ms |
|---|---:|---:|---:|
| The Simpsons | 40 / 0 | 105.28 / 118.29 / 119.75 | — |
| Robot Wars | 40 / 0 | 86.06 / 93.17 / 94.36 | — |
| Vice City | 40 / 0 | 52.32 / 67.96 / 70.97 | — |
| San Andreas | 20 / 20 | 68.12 / 90.45 / 90.48 | 4.13 / 12.33 / 17.75 |
| Dragon Ball Z | 20 / 20 | 82.55 / 83.71 / 83.89 | 2.81 / 2.92 / 2.93 |
| Fullmetal Alchemist 3 | 20 / 20 | 71.36 / 74.02 / 74.81 | 17.75 / 18.12 / 18.66 |
| Tenchu | 40 / 0 | 40.87 / 41.68 / 44.59 | — |
| Naruto | 20 / 20 | 86.36 / 92.40 / 95.68 | 2.77 / 2.93 / 2.94 |

The host recorded 5,956,910 draw events in these 320 fields. An event
may clip away, resolve on the CPU or reach dispatch. The submitted record
count in the separate Metal test cannot establish the fraction of pixels
rendered by compute.

#### 2. Graphics Synthesizer

[Batch recording](../crates/gpu-hal/src/gs/batch.rs) holds up to 4,096
64-byte commands, previously 1,024. The [binning pass](../crates/gpu-hal/shaders/ps2_gs_bin.comp)
uses a stride based on the actual record count. Three 512-bit masks
track wrapped 8 KiB pages for color, depth and textures. Both directions
of a read/write conflict matter. A draw sampling an earlier target
must see the earlier writes. A later write to an earlier source must
wait until sampling has finished.

The [draw shader](../crates/gpu-hal/shaders/ps2_gs_draw.comp) and CPU
replay agree on the new constant-depth PSMZ32 and PSMZ24 cases, depth
comparisons, write masks and alpha-failure handling for eligible untextured
primitives. Integer Gouraud triangles require a power-of-two area up to
2²⁴. This keeps the weighted color numerator within 32 bits and lets the
integer quotient match the reference. Metal uses the same translated
shader. Aliased pitch, color/depth overlap or incompatible draws retain
ordered software rendering.

Assigning one invocation per screen pixel still allows more than one writer
to a 32-bit word. Two 16-bit destinations can share it. A color surface
and a depth surface can alias even with distinct screen coordinates.
Those cases need a different write strategy. Uploads, blits, general STQ
texturing, fog, interpolated depth, packed depth, line drawing, full
palette support and GPU-only feedback barriers remain outside this path.
The recoverable CPU image and graphics worker stay in use. The proposed
two context-loss policies and multiple asynchronous submission slots
are still open. The 99.5% residency criterion is unmet.

#### 3. EE scheduling and DMA

The [wait detector](../crates/cpu-r5900/src/wait.rs) now saves only the
control-flow state and up to four modified GPR low halves. Its undo log
restores the CPU on early failure as well as success. A 16-entry PC
table requests a fresh proof. A conservative physical page filter drops
the active proof when DMA writes can change code or sampled data. A hash
collision forces a new proof. Polling resamples the watched values on
each grant. While the proof holds, the EE advances COP0 immediately
and delays register reconstruction until an observation or exit.
Counted loops stop before the comparison changes. Horizontal blank
uses a countdown that preserves the fractional beam position across
disc yields and video mode changes.

[Scheduler](../crates/obelisk-core-psx/src/ps2/scheduler.rs) grants and
[DMA](../crates/obelisk-core-psx/src/ps2/dmac.rs) service use bounded
groups for safe VIF1 payloads, GIF PATH3 including IMAGE, and scratchpad
transfers. Producer distance, live tag and address checks, FIFO state,
timer deadlines and device observation points restrict each grant.
GIF already supported IMAGE in short groups. The change expands the
provably safe window. Isolated vector execution can scan up to 128
cycles. The IOP can retire a local jump with a NOP delay slot while
committing a pending load. General simultaneous SIF/IPU batching and
unconditional 512–1,024 tick grants remain unsafe without tighter
synchronization. The data still shows far more than 15,000 turns per
field. Skipped ticks alone cannot establish a percentage of all spin
time.

#### 4. EE interpreter

The [floating-point unit](../crates/cpu-r5900/src/float.rs) uses a
hardware double-precision square root on AArch64 with NEON and on
x86-64. Other targets use the portable implementation. Tests compare
packed roots and reciprocal roots across exponent and mantissa boundaries.
The [burst interpreter](../crates/cpu-r5900/src/lib.rs) reuses the fetch
translation within a 4 KiB page and groups eligible local operations
under the IOP guard described above.

The proposal overstates two costs. `Option<u128>` is a Rust value and
requires no heap allocation. The interpreter already has a keyed
translation cache and [vector MMI operations](../crates/cpu-r5900/src/mmi.rs).
Adding persistent host pointers requires explicit lifetime and invalidation
rules for reset, mapping changes, writes to code, DMA and state restore.
The proposed general decoded-page cache, persistent direct pointers and
a complete register-resident burst rewrite remain open. These tests do
not establish a 2× EE throughput improvement.

#### 5. Vector units and VIF

[VU0 and VU1](../crates/cpu-r5900/src/vu.rs) validate cached dependencies
against the exact instruction pair. VU0 uses 512 entries for its 4 KiB
microprogram memory. VU1 uses 2,048 entries for its 16 KiB memory.
Each entry also contains register masks and timing metadata. On the
tested arm64 host the extra 1,536 VU1 entries cost 72 KiB. Neither the
cache nor these host-only counters enter the save format. The pipeline uses a rotating index for three pending stages,
with save order independent of the cursor. Sticky flags remain visible to
later code. Skipping their updates requires a proof across branches,
delay slots and pipeline stalls.

The proposed all-normal `f32` rule fails the repository's scalar oracle.
For `a = 1 + 2⁻²³` and `b = 1 − 2⁻²³`, the widened expression
`a × b − 1` gives `−2⁻⁴⁶`. Truncating the product toward zero to a
single-precision value first gives `−2⁻²⁴` after subtraction. Neither
input has an exceptional exponent. The regression test
`packed_square_roots_and_cancellation` preserves this example. AArch64
uses NEON for widening and packing, including sign, zero, saturation and
flag handling. Exponent 255 takes the extended-range path. Arithmetic
retains wide intermediates and leaves the caller's FPCR unchanged.

[Both VIF channels](../crates/obelisk-core-psx/src/ps2/vif.rs) can
expand [masked and unmasked data](#masked-and-three-component-vif-transfers)
from complete quadwords. The loop accounts for CL/WL gaps and retains
unused bits. [Row arithmetic](#vif-row-arithmetic-and-narrow-vectors)
can also run inside a packet. Fill cycles and packet ends still use
word handling. No 3–5× field speedup has been established.

#### 6. Sound, movies and disc access

The [IOP](../crates/obelisk-core-psx/src/ps2/iop_bus.rs) accumulates
clocks toward 32 samples when both sound DMA channels and IRQ watches
are idle. Sound MMIO, DMA programming and scheduler exits force
synchronization. [SPU2](../crates/audio-spu/src/spu2.rs) preserves
sample ordering for voice state, effects and reverb. It publishes voice
addresses at block boundaries and when a voice stops.

The [IPU](../crates/obelisk-core-psx/src/ps2/ipu.rs) takes a DC shortcut
and pairs mirrored IDCT outputs using integer sums and differences.
Conversion reuses chroma terms. A test compares the result to the original
matrix on sparse, dense and extreme inputs. [Cooked DVD streams](../crates/obelisk-media/src/tracks.rs)
read up to 16 sectors, stop at the track end and retry a single sector
if speculative reading fails. Dedicated SIMD mixing and movie kernels,
and the proposed combined 2.2 ms device budget, remain unqualified.

#### 7. Platform limits

The [build matrix](README.md#verify-a-build) checks compilation across
targets. Runtime evidence here covers the host, the tested Metal path
and an Android emulator. It cannot establish 15-minute mobile frame
pacing, thermal behavior, audio-device underruns, total application RSS,
zero warm-loop allocations, both context-loss policies or Vulkan
validation on the requested mobile GPU families. None of the measured
retail scenes meets the sustained native-rate target.

## Reproducing the comparison

Use the [replay procedure](README.md#ps2-procedure) with separate release
binaries built with `reference,ps2-debug`. Use the same firmware, disc,
checkpoint and input schedule for both. Run the two builds in both orders,
then use `reference,ps2-metrics` in a separate process to explain changes.
The [paired runner](README.md#compare-release-binaries) emits CSV after
checking both runs.
The public Afterglow fixture exercises the procedure. The eight commercial
discs, firmware, memory snapshots, traces and input captures stay local.

The following table describes the input schedule relative to each local
checkpoint. A held button with no release remains down until the end of
the short comparison. The stick value is in RX, RY, LX, LY byte order.
Tenchu also has an idle second pad connected.

| Game | Start field | Initial stick | Button mask | Press offset | Hold in fields |
|---|---:|---|---|---:|---:|
| The Simpsons | 6,960 | `80808000` | `4000` | 4 | 16 |
| Robot Wars | 9,600 | `80808000` | `4010` | 0 | Held |
| Vice City | 6,450 | Neutral | `4000` | 0 | Held |
| San Andreas | 6,000 | `80808000` | `8000` | 4 | 14 |
| Dragon Ball Z | 10,350 | Neutral | `8000` | 2 | 8 |
| Fullmetal Alchemist 3 | 7,200 | `80808000` | `4000` | 4 | 14 |
| Tenchu | 4,200 | `80808000` | `4000` | 4 | 11 |
| Naruto | 13,350 | `80808000` | `4000` | 4 | 14 |

For the long replay, define a unit as 60 NTSC fields or 50 PAL fields.
Center the stick at units 2, 5 and 8. Set it to `808080ff` at unit 3 and
`80808000` at unit 6. Repeat the button at units 3, 6 and 9 for the
listed duration. For a held button, release the initial press after two
units and each later press after half a unit.
