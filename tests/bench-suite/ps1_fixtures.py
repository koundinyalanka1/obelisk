import struct


BLOCK = 2048
ENTRY = 0x80010000
BSS = 0x80011000
ZERO, T0, T1, T2, T3, GP, SP, RA = 0, 8, 9, 10, 11, 28, 29, 31
BEQ, BNE = 0x04, 0x05


def _i(op, rs, rt, immediate):
    return (op << 26) | (rs << 21) | (rt << 16) | (immediate & 0xFFFF)


def _li(rt, value):
    return _i(0x0F, ZERO, rt, value >> 16), _i(0x0D, rt, rt, value)


def _sw(rt, offset, base):
    return _i(0x2B, base, rt, offset)


def _lw(rt, offset, base):
    return _i(0x23, base, rt, offset)


def _addiu(rt, rs, immediate):
    return _i(0x09, rs, rt, immediate)


def _r(function, rs, rt, rd, shift=0):
    return (rs << 21) | (rt << 16) | (rd << 11) | (shift << 6) | function


def _lhu(rt, offset, base):
    return _i(0x25, base, rt, offset)


def _sh(rt, offset, base):
    return _i(0x29, base, rt, offset)


def _mfc0(rt, rd):
    return _i(0x10, 0, rt, rd << 11)


def _mtc0(rt, rd):
    return _i(0x10, 4, rt, rd << 11)


# GPUSTAT bits a guest waits on, as PS1 software does: 26 when the GPU is
# idle and ready for a command, 27 before reading VRAM through GPUREAD, and
# 28 when the GP0 FIFO is empty.
GPU_IDLE, GPU_READABLE, GPU_EMPTY = 1 << 26, 1 << 27, 1 << 28
WAIT_COUNT, WAIT_POLL, WAIT_MASK = 23, 24, 25


def _gpu_wait(io, bits, attempts=1 << 20):
    """Polls GPUSTAT until every bit in `bits` is set; BREAK on timeout."""
    return (
        *_li(WAIT_MASK, bits), *_li(WAIT_COUNT, attempts),
        _lw(WAIT_POLL, 0x814, io), 0, _r(0x24, WAIT_POLL, WAIT_MASK, WAIT_POLL),
        _i(BEQ, WAIT_POLL, WAIT_MASK, 4), _addiu(WAIT_COUNT, WAIT_COUNT, -1),
        _i(BNE, WAIT_COUNT, ZERO, -6), 0, 0x0000000D,
    )


def _gp0_stream(io, start, count):
    """Stores `count` words from `start` to GP0. Before each store it waits
    for an empty FIFO, so a drawing GPU never receives a word it has no room
    for. The R3000A load delay is covered; the store is in the delay slot."""
    return (
        *_li(T1, start), _addiu(T2, T1, 4 * count), *_li(WAIT_MASK, GPU_EMPTY),
        _lw(WAIT_POLL, 0x814, io), 0, _r(0x24, WAIT_POLL, WAIT_MASK, WAIT_POLL),
        _i(BEQ, WAIT_POLL, ZERO, -4), _lw(T0, 0, T1),
        _addiu(T1, T1, 4), _i(BNE, T1, T2, -7), _sw(T0, 0x810, io),
    )


def _image(words, *, bss_size=64, fill_command=0, blocks=1):
    size = blocks * BLOCK
    if ENTRY + size > BSS:
        raise ValueError("PS1 fixture text overlaps BSS")
    if len(words) * 4 > size - 4:
        raise ValueError("PS1 fixture code overlaps its final data word")
    image = bytearray(BLOCK + size)
    image[:8] = b"PS-X EXE"
    struct.pack_into("<4I", image, 0x10, ENTRY, BSS, ENTRY, size)
    struct.pack_into("<4I", image, 0x28, BSS, bss_size, 0x801F0000, 0xFF0)
    struct.pack_into(f"<{len(words)}I", image, BLOCK, *words)
    struct.pack_into("<I", image, len(image) - 4, fill_command)
    return bytes(image)


def _exe(seed, fill_command):
    jal = 0x0C000000 | (((ENTRY + 12) >> 2) & 0x03FFFFFF)
    words = (
        jal,
        _sw(SP, 12, GP),
        _addiu(GP, ZERO, 0),
        _sw(RA, 16, GP),
        *_li(T0, seed),
        _lw(T0, 0, GP),
        _addiu(T1, T0, 0x10),
        _i(BNE, T1, ZERO, 2),
        _addiu(T1, T1, 1),
        _addiu(T1, ZERO, -1),
        _sw(T1, 4, GP),
        _sw(T0, 8, GP),
        *_li(T2, 0x1F800000),
        _sw(T1, 0, T2),
        _sw(T0, 1020, T2),
        *_li(T2, 0x1F801810),
        *_li(T3, 0x02000000),
        _sw(T3, 0, T2),
        _sw(ZERO, 0, T2),
        *_li(T3, (240 << 16) | 256),
        _sw(T3, 0, T2),
        _lw(T3, ENTRY + BLOCK - 4 - BSS, GP),
        0,
        _sw(T3, 0, T2),
        _sw(T0, 0, T2),
        *_li(T3, (19 << 16) | 48),
        _sw(T3, 0, T2),
        *_li(T3, 0x03000000),
        _sw(T3, 4, T2),
        _lw(T3, 0, GP),
        0,
        _i(BEQ, T3, T0, -3),
        0,
        _sw(T3, 20, GP),
        _i(BEQ, ZERO, ZERO, -6),
        _addiu(T0, T3, 0),
    )
    return _image(words, fill_command=fill_command)


def _irq_exe():
    io, heartbeat = 16, 17
    count, slot, pending, enabled, scratch, ret = 12, 13, 14, 15, 26, 27
    status, cause, epc = 12, 13, 14
    stat, mask = 0x70, 0x74
    vblank, tmr0, tmr1, tmr2 = 1, 0x10, 0x20, 0x40
    dotclock, hblank, div8, irq_on_target = 0x100, 0x100, 0x200, 0x10
    boot_stat, boot_mask, masked_stat, masked_cause = 0, 4, 8, 12
    dots, lines, beat, entries, log = 16, 20, 24, 28, 32
    log_slots, log_shift = 16, 5
    isr_offset = 0x200
    jump_isr = 0x08000000 | (((ENTRY + isr_offset) >> 2) & 0x03FFFFFF)
    words = [
        *_li(T0, 0x80000080), *_li(T1, jump_isr),
        _sw(T1, 0, T0), _sw(ZERO, 4, T0),
        *_li(io, 0x1F801000), _addiu(heartbeat, ZERO, 0),
        _lhu(T0, stat, io), _lhu(T1, mask, io),
        _sw(T0, boot_stat, GP), _sw(T1, boot_mask, GP),
        _addiu(T0, ZERO, 0x401), _mtc0(T0, status),
        _addiu(T0, ZERO, vblank | tmr1), _sh(T0, mask, io),
    ]
    for base, target, clock in ((0x100, 128, dotclock), (0x110, 32, hblank), (0x120, 2048, div8)):
        words.extend((
            _addiu(T0, ZERO, target), _sh(T0, base + 8, io),
            _addiu(T0, ZERO, clock | irq_on_target), _sh(T0, base + 4, io),
        ))
    words.extend((
        _addiu(T2, ZERO, tmr0 | tmr2),
        _lhu(T0, stat, io), 0,
        _i(0x0C, T0, T1, tmr0 | tmr2), _i(BNE, T1, T2, -4), 0,
        _sw(T0, masked_stat, GP),
        _mfc0(T0, cause), _lhu(T1, 0x100, io), _sw(T0, masked_cause, GP),
        _lhu(T0, 0x110, io), _sw(T1, dots, GP), _sw(T0, lines, GP),
        _addiu(T0, ZERO, vblank | tmr0 | tmr1 | tmr2), _sh(T0, mask, io),
        _addiu(heartbeat, heartbeat, 1), _i(BEQ, ZERO, ZERO, -2), _sw(heartbeat, beat, GP),
    ))
    if len(words) * 4 > isr_offset:
        raise ValueError("PS1 IRQ fixture main overlaps its ISR")
    words.extend([0] * (isr_offset // 4 - len(words)))

    sll, jr, addu, subu, bit_and, nor = 0, 8, 0x21, 0x23, 0x24, 0x27
    rfe = 0x42000010
    words.extend((
        _lw(count, entries, GP), _lhu(pending, stat, io),
        _i(0x0C, count, slot, log_slots - 1), _r(sll, ZERO, slot, slot, log_shift), _r(addu, GP, slot, slot),
        _sw(pending, log, slot),
        _mfc0(scratch, cause), _lhu(enabled, mask, io), _sw(scratch, log + 4, slot),
        _sw(enabled, log + 20, slot), _mfc0(scratch, status),
        _sw(heartbeat, log + 24, slot), _sw(scratch, log + 28, slot),
        _r(bit_and, pending, enabled, enabled), _r(subu, ZERO, enabled, scratch),
        _r(bit_and, enabled, scratch, enabled), _sw(enabled, log + 16, slot),
        _r(nor, enabled, ZERO, scratch), _sh(scratch, stat, io), _lhu(scratch, stat, io),
        _addiu(pending, ZERO, tmr2), _sw(scratch, log + 12, slot),
        _i(BNE, enabled, pending, 4), _addiu(scratch, ZERO, vblank | tmr0 | tmr1),
        _sh(scratch, mask, io), _addiu(scratch, ZERO, div8 | irq_on_target), _sh(scratch, 0x124, io),
        _mfc0(ret, epc), _addiu(count, count, 1), _sw(ret, log + 8, slot), _sw(count, entries, GP),
        _r(jr, ret, ZERO, ZERO), rfe,
    ))
    return _image(words, bss_size=log + (log_slots << log_shift))


def _dma_exe():
    io, heartbeat, masked = 16, 17, 18
    count, slot, value, temp, ret = 12, 13, 14, 15, 27
    status, cause, epc = 12, 13, 14
    stat, mask, dma2, dma6, dpcr, dicr, gp0, gp1 = 0x70, 0x74, 0xA0, 0xE0, 0xF0, 0xF4, 0x810, 0x814
    irq3, channels, master, flag2, flag6 = 8, (1 << 18) | (1 << 22), 1 << 23, 1 << 26, 1 << 30
    stage, gate, entries, beat = 0, 4, 8, 12
    boot_dpcr, boot_dicr, active_dpcr = 0x10, 0x14, 0x18
    otc_madr, otc_bcr, otc_chcr, otc_dicr, otc_stat = 0x1C, 0x20, 0x24, 0x28, 0x2C
    link_chcr, link_dicr, link_stat, link_gpu = 0x30, 0x34, 0x38, 0x3C
    upload_chcr, read_chcr, read_gpu, returned_sr, log = 0x40, 0x44, 0x48, 0x4C, 0x50
    ot, packet, readback, upload = 0xC4, 0xE0, 0xF4, 0x110
    link_madr, upload_madr, upload_bcr, read_madr, read_bcr, idle_gpu = range(0x130, 0x148, 4)
    ot_words, insertion = 6, ot + 3 * 4
    ram = BSS & 0xFFFFFF
    ot_head = ram + ot + (ot_words - 1) * 4
    xy, size = (25 << 16) | 76, (3 << 16) | 3
    upload_words = (0xA0000000, xy, size, 0x03E0001F, 0x7FFF7C00, 0x03FF7C1F, 0x00007FE0, 0x5AA5C210)
    isr_offset = 0x600
    jump_isr = 0x08000000 | (((ENTRY + isr_offset) >> 2) & 0x03FFFFFF)
    words = [
        *_li(T0, 0x80000080), *_li(T1, jump_isr), _sw(T1, 0, T0), _sw(ZERO, 4, T0),
        *_li(io, 0x1F801000),
    ]

    def put(base, offset, word):
        words.extend((*_li(T0, word), _sw(T0, offset, base)))

    def capture(port, dest):
        words.extend((_lw(T0, port, io), 0, _sw(T0, dest, GP)))

    def wait_for(load, bits, expected, attempts=1024):
        words.extend((
            *_li(T1, bits), _addiu(T2, ZERO, expected), *_li(T3, attempts),
            load, 0, _r(0x24, T0, T1, masked), _i(BEQ, masked, T2, 4), _addiu(T3, T3, -1),
            _i(BNE, T3, ZERO, -6), 0, 0x0000000D,
        ))

    def transfer(channel, address, blocks, control, result):
        put(io, channel, address)
        if blocks is not None:
            put(io, channel + 4, blocks)
        put(io, channel + 8, control)
        wait_for(_lw(T0, channel + 8, io), 0x11000000, 0)
        words.append(_sw(T0, result, GP))

    def checkpoint(number):
        words.extend((_addiu(T0, ZERO, number), _sw(T0, stage, GP)))
        wait_for(_lw(T0, gate, GP), 0xFFFFFFFF, number, attempts=1 << 18)

    capture(dpcr, boot_dpcr)
    capture(dicr, boot_dicr)
    put(io, dpcr, 0x0F654B21)
    capture(dpcr, active_dpcr)
    put(io, dicr, channels)
    words.extend((_addiu(T0, ZERO, irq3), _sh(T0, mask, io), _addiu(T0, ZERO, 0x401), _mtc0(T0, status)))
    put(io, gp1, 0x03000000)
    put(GP, ot - 4, 0x61C0FFEE)
    put(GP, ot + ot_words * 4, 0x18375A9C)
    words.extend(_li(T0, 0xAAAA5555))
    words.extend(_sw(T0, ot + i * 4, GP) for i in range(ot_words))
    put(GP, readback - 4, 0xA55A39C6)
    put(GP, readback + 5 * 4, 0x1428BEEF)
    words.extend(_li(T0, 0xDEAD0BAD))
    words.extend(_sw(T0, readback + i * 4, GP) for i in range(5))

    transfer(dma6, ot_head, ot_words, 0x11000002, otc_chcr)
    capture(dma6, otc_madr)
    capture(dma6 + 4, otc_bcr)
    capture(dicr, otc_dicr)
    capture(stat, otc_stat)
    checkpoint(1)

    words.extend((_lw(T0, insertion, GP), *_li(T1, 3 << 24), _r(0x25, T0, T1, T0), _sw(T0, packet, GP)))
    put(GP, insertion, ram + packet)
    for i, word in enumerate((0x02101808, (20 << 16) | 48, (8 << 16) | 32), 1):
        put(GP, packet + 4 * i, word)
    put(io, gp1, 0x04000002)
    capture(gp1, link_gpu)
    transfer(dma2, ot_head, None, 0x01000401, link_chcr)
    capture(dma2, link_madr)
    capture(dicr, link_dicr)
    capture(stat, link_stat)
    checkpoint(2)

    put(io, dicr, channels | master)
    wait_for(_lw(T0, entries, GP), 0xFFFFFFFF, 1)
    for i, word in enumerate(upload_words):
        put(GP, upload + 4 * i, word)
    transfer(dma2, ram + upload, (2 << 16) | 4, 0x01000201, upload_chcr)
    wait_for(_lw(T0, entries, GP), 0xFFFFFFFF, 2)
    capture(dma2, upload_madr)
    capture(dma2 + 4, upload_bcr)
    for word in (0xC0000000, xy, size):
        put(io, gp0, word)
    put(io, gp1, 0x04000003)
    capture(gp1, read_gpu)
    transfer(dma2, ram + readback, (1 << 16) | 5, 0x01000200, read_chcr)
    wait_for(_lw(T0, entries, GP), 0xFFFFFFFF, 3)
    capture(dma2, read_madr)
    capture(dma2 + 4, read_bcr)
    capture(gp1, idle_gpu)
    words.extend((
        _mfc0(T0, status), 0, _sw(T0, returned_sr, GP),
        _addiu(T0, ZERO, 3), _sw(T0, stage, GP), _addiu(heartbeat, ZERO, 0),
        _addiu(heartbeat, heartbeat, 1), _i(BEQ, ZERO, ZERO, -2), _sw(heartbeat, beat, GP),
    ))
    if len(words) * 4 > isr_offset:
        raise ValueError("PS1 DMA fixture main overlaps its ISR")
    words.extend([0] * (isr_offset // 4 - len(words)))
    words.extend((
        _lw(count, entries, GP), _mfc0(ret, epc), _i(0x0B, count, slot, 3),
        _i(BNE, slot, ZERO, 2), 0, 0x0000000D,
        _r(0, ZERO, count, slot, 5), _r(0x21, GP, slot, slot), _sw(ret, log + 24, slot),
        _mfc0(value, cause), _mfc0(temp, status), _sw(value, log + 20, slot), _sw(temp, log + 28, slot),
        _lw(value, dicr, io), 0, _sw(value, log, slot),
        *_li(temp, channels | master | flag6), _sw(temp, dicr, io),
        _lw(value, dicr, io), 0, _sw(value, log + 4, slot),
        *_li(temp, channels | master | flag2), _sw(temp, dicr, io),
        _lw(value, dicr, io), _lhu(temp, stat, io), _sw(value, log + 8, slot), _sw(temp, log + 12, slot),
        _addiu(value, ZERO, ~irq3), _sh(value, stat, io), _lhu(value, stat, io),
        _addiu(count, count, 1), _sw(value, log + 16, slot), _sw(count, entries, GP),
        _r(8, ret, ZERO, ZERO), 0x42000010,
    ))
    return _image(words, bss_size=idle_gpu + 4)


def _xy(x, y):
    return (x & 0x7FF) | ((y & 0x7FF) << 16)


def draw_benchmark():
    """Draw one 256-pixel red row per VBlank with 256 untextured GP0 commands."""
    io, dot, position = 16, 17, 18
    words = [*_li(io, 0x1F801000), *_li(dot, 0x680000FF),
             *_li(T0, 0x03000000), _sw(T0, 0x814, io),  # enable display
             *_li(T0, 0xE403BCFF), _sw(T0, 0x810, io)]  # 256x240 drawing area
    field = len(words)
    words.extend([_lhu(T0, 0x70, io), 0, _i(12, T0, T0, 1), _i(BEQ, T0, ZERO, -4), 0,
                  _sh(ZERO, 0x70, io), _addiu(position, ZERO, 0), _addiu(T3, ZERO, 256)])
    draw = len(words)
    words.extend([*_gpu_wait(io, GPU_IDLE), _sw(dot, 0x810, io), _sw(position, 0x810, io),
                  _addiu(position, position, 1)])
    words.extend([_i(BNE, position, T3, draw - len(words) - 1), 0])
    words.extend([_i(BEQ, ZERO, ZERO, field - len(words) - 1), 0])
    return _image(words)


def _area(op, x, y):
    return (op << 24) | (y << 10) | x


def _offset(x, y):
    return 0xE5000000 | ((y & 0x7FF) << 11) | (x & 0x7FF)


def _polygon_exe():
    def square(x, reverse):
        tl, tr, bl, br = _xy(x, 32), _xy(x + 8, 32), _xy(x, 40), _xy(x + 8, 40)
        red = (0x200000FF, tl, tr, bl)
        green = (0x2000FF00, tr, br, bl)
        return green + red if reverse else red + green

    gradient = (0x30F02010, _xy(64, 32), 0x00702090, _xy(72, 32), 0x0070A010, _xy(64, 40))
    first = (
        0x2000FFFF, _xy(8, 8), _xy(12, 8), _xy(8, 12),
        _area(0xE3, 0, 0), _area(0xE4, 255, 239), _offset(0, 0), 0xE1000000, 0xE6000000,
        *square(32, False), *square(48, True), *gradient[:3],
    )
    second = (
        *gradient[3:],
        _area(0xE3, 32, 43), _area(0xE4, 36, 46), _offset(-50, 50), 0xE6000001,
        0x28FF0000, _xy(78, -10), _xy(92, -10), _xy(78, 2), _xy(92, 2),
        _area(0xE3, 0, 0), _area(0xE4, 255, 239), _offset(0, 0), 0xE6000002,
        0x2800FFFF, _xy(34, 44), _xy(40, 44), _xy(34, 48), _xy(40, 48),
        _offset(70, -10), 0xE1000200, 0xE6000000,
        0x389E6240, _xy(-5, 53), 0x009E6260, _xy(-1, 53),
        0x009E8240, _xy(-5, 57), 0x00BE8260, _xy(-1, 57), 0xE6000003,
    )
    return _scene_exe(first, second, 0x1D06C1EA, 0x1D50C0DE)


def _line_exe():
    first = (
        _area(0xE4, 255, 239), 0xE1000020,             # additive flat strip
        0x4A000008, _xy(33, 33), _xy(43, 33), _xy(43, 43), _xy(33, 43), _xy(33, 33),
        0x50085008, 0xE1000000,
        0x58000000, _xy(48, 32), 0x000000FF,           # split between color and position
    )
    second = (
        _xy(63, 32), 0x0000FF00, _xy(63, 40), 0x55555555,
        0xE6000001, 0x400000FF, _xy(48, 44), _xy(56, 40),
    )
    return _scene_exe(first, second, 0x4C4E5244, 0x4C4EC0DE)


def _copy_exe():
    # RGB555 A..H; the downward copy replaces row 33's E..H before it is read.
    a, b, c, d, e, f, g, h = 0x001F, 0x03E0, 0x7C00, 0x7FFF, 0x0010, 0x0200, 0x4000, 0x0421
    first = (                                          # drawing area left at its 1-pixel reset
        0xA0000000, _xy(32, 32), _xy(4, 2), b << 16 | a, d << 16 | c, f << 16 | e, h << 16 | g,
        0x80000000, _xy(32, 32), _xy(33, 32), _xy(4, 2),   # one pixel right: buffered, exact
        0x80000000, _xy(32, 32), _xy(32, 33), _xy(5, 2),   # one row down: row 32 repeats twice
        0xE6000001, 0x80000000, _xy(32, 32),               # set mask; split before destination
    )
    second = (
        _xy(40, 32), _xy(2, 1),
        0xE6000002, 0x9F000000, _xy(32, 34), _xy(39, 32), _xy(4, 1),   # check mask keeps 40..41
        0xE6000000,
        0xA0000000, _xy(1022, 511), _xy(4, 1), 0x00220011, 0x00440033,
        0xA0000000, _xy(48, 35), _xy(4, 1), 0x00018234, 0x92340002,
        0xE6000003, 0x80000000, _xy(1022, 511), _xy(48, 35), _xy(4, 1),
        0xE6000000,
    )
    # Nine dependent copies force reuse of the eight work slots. Every
    # destination is checked both on screen and by the guest DMA readback.
    for x in range(52,70,2):
        second += (0x80000000, _xy(x - 2, 35), _xy(x, 35), _xy(2, 1))
    return _scene_exe(first, second, 0x43505244, 0x4350C0DE)


def _state_exe():
    # GP1(10h) info, captured NOPs and IRQ1, after the SCPH-5501 gpustate tests.
    # Interrupts stay masked; the guest polls I_STAT and records each result.
    io, heartbeat = 16, 17
    gp0, gp1, i_stat, dma2, dpcr = 0x810, 0x814, 0x70, 0xA0, 0xF0
    signature, beat = 0, 4
    log = iter(range(8, 0x5C, 4))
    packet = 0x60
    words = list(_li(io, 0x1F801000))

    def put(base, offset, word):
        words.extend((*_li(T0, word), _sw(T0, offset, base)))

    def capture(port):
        words.extend((_lw(T0, port, io), 0, _sw(T0, next(log), GP)))

    def load_latch():
        # Two uploaded pixels read back leave 2BCD1234h in GPUREAD.
        for word in (0xA0000000, _xy(1000, 500), _xy(2, 1), 0x2BCD1234,
                     0xC0000000, _xy(1000, 500), _xy(2, 1)):
            put(io, gp0, word)
        words.extend((_lw(T0, gp0, io), 0))

    capture(gp1)                                       # boot GPUSTAT
    for word in (0xE205A5A5, 0xE304B011, 0xE40781F4, 0xE5155923):
        put(io, gp0, word)
    load_latch()
    capture(gp0)                                       # the latch, read again
    for command in (0x10000002, 0x10000003, 0x10000004, 0x10000005, 0x50000003):
        load_latch()
        put(io, gp1, command)
        capture(gp0)
    for command in (0x10000007, 0x10000003, 0x10000008):  # version, partial, zero
        put(io, gp1, command)
        capture(gp0)
    for word in (0x04FFFFFF, 0x1EFFFFFF, 0xE0FFFFFF, 0xE7FFFFFF, 0xEFFFFFFF):
        put(io, gp0, word)
    capture(gp1)
    for word in (0x020000FF, _xy(0, 16), _xy(16, 1), 0xC0000000, _xy(0, 16), _xy(2, 1)):
        put(io, gp0, word)                             # decoded only if no NOP took a word
    words.extend(_gpu_wait(io, GPU_READABLE))         # the readback waits for the fill
    capture(gp0)
    put(io, i_stat, 0xFFFD)
    capture(i_stat)
    put(io, gp0, 0x1F000000)
    capture(gp1)
    capture(i_stat)
    put(io, i_stat, 0xFFFD)
    put(io, gp0, 0x1FFFFFFF)                           # still requested: no new edge
    capture(i_stat)
    put(io, gp1, 0x02FFFFFF)
    capture(gp1)
    put(GP, packet, 0x1F000000)
    put(io, dpcr, 0x07654B21)
    put(io, dma2, (BSS & 0xFFFFFF) + packet)
    put(io, dma2 + 4, 1)
    put(io, dma2 + 8, 0x11000001)                      # one word from RAM, forced start
    words.extend((
        *_li(T1, 0x11000000), _addiu(T2, ZERO, 1024),
        _lw(T0, dma2 + 8, io), 0, _r(0x24, T0, T1, T3),
        _i(BEQ, T3, ZERO, 4), _addiu(T2, T2, -1), _i(BNE, T2, ZERO, -6), 0, 0x0000000D,
    ))
    capture(gp1)
    capture(i_stat)
    capture(dma2 + 8)
    put(io, gp1, 0)
    capture(gp1)
    if next(log, None) is not None:
        raise ValueError("PS1 state fixture left log slots unused")
    put(GP, signature, 0x5354C0DE)
    words.extend((
        _addiu(heartbeat, ZERO, 0), _addiu(heartbeat, heartbeat, 1),
        _i(BEQ, ZERO, ZERO, -2), _sw(heartbeat, beat, GP),
    ))
    return _image(words, bss_size=packet + 4)


# Display modes, one change per VBlank. Each GP1(08h) or (07h) write in a
# field's VBlank takes effect at the next field start; GPUSTAT is logged at
# each IRQ0 before that field's writes.
DISPLAY_STEPS = (
    (0x08000037,),                                  # 640x480 interlaced, 24-bit
    (0x03000000,),                                  # display on
    (0x08000008, 0x07000000 | (1000 << 10)),        # PAL 256, range past the field
    (0x08000009,),                                  # PAL 320: size change only
    (0x08000000, 0x07000000 | (256 << 10) | 16),    # back to NTSC 256x240
    (0x05000000 | (48 << 10) | 101,),              # odd start inside the upload
    (0x05000000 | (48 << 10) | 865,),              # wrap so the last pixel reads X=96
)


def _display_exe():
    io, heartbeat = 16, 17
    gp0, gp1, i_stat = 0x810, 0x814, 0x70
    signature, beat, log = 0, 4, 8
    words = list(_li(io, 0x1F801000))

    def put(offset, word):
        words.extend((*_li(T0, word), _sw(T0, offset, io)))

    # Two fills and an upload with bit 15 set in some halfwords.
    for word in (0x020080FF, _xy(96, 48), _xy(64, 32)):
        put(gp0, word)
    words.extend(_gpu_wait(io, GPU_IDLE | GPU_EMPTY))
    for word in (0x02FF4010, _xy(160, 64), _xy(48, 300)):
        put(gp0, word)
    words.extend(_gpu_wait(io, GPU_IDLE | GPU_EMPTY))
    halfwords = (0x8001, 0x1234, 0xFEDC, 0x0F0F, 0x7C00, 0x83E0,
                 0xABCD, 0x5555, 0xAAAA, 0x0000, 0xFFFF, 0x4321)
    put(gp0, 0xA0000000)
    put(gp0, _xy(101, 50))
    put(gp0, _xy(6, 2))
    for i in range(0, len(halfwords), 2):
        put(gp0, halfwords[i] | (halfwords[i + 1] << 16))
    words.extend(_gpu_wait(io, GPU_IDLE | GPU_EMPTY))
    put(gp1, 0x05000000 | (48 << 10) | 96)
    for index, step in enumerate(DISPLAY_STEPS):
        words.extend((
            *_li(WAIT_COUNT, 1 << 20),
            _lhu(T0, i_stat, io), 0, _i(0x0C, T0, T0, 1),
            _i(BNE, T0, ZERO, 4), _addiu(WAIT_COUNT, WAIT_COUNT, -1),
            _i(BNE, WAIT_COUNT, ZERO, -6), 0, 0x0000000D,
        ))
        put(i_stat, 0xFFFE)
        words.extend((_lw(T0, gp1, io), 0, _sw(T0, log + 4 * index, GP)))
        for word in step:
            put(gp1, word)
    words.extend((*_li(T0, 0x4453C0DE), _sw(T0, signature, GP)))
    words.extend((
        _addiu(heartbeat, ZERO, 0), _addiu(heartbeat, heartbeat, 1),
        _i(BEQ, ZERO, ZERO, -2), _sw(heartbeat, beat, GP),
    ))
    return _image(words, bss_size=log + 4 * len(DISPLAY_STEPS))


def _sprite_exe():
    first = (
        _area(0xE4, 255, 239),
        0x78FF0000, _xy(32, 32),                      # blue 16x16
        0x7000FF00, _xy(50, 34),                      # green 8x8
        0xE6000001, 0x680000FF, _xy(33, 33), 0xE6000000,
        0xA0000000, _xy(512, 256), _xy(4, 2),
        0x0000001F, 0x03E08000, 0x7C1F2468, 0x0000801F,
        0xE1003318,                                    # direct, both flips, dither enabled
        0x67000000, _xy(34, 36),                      # split before UV
    )
    second = (0x0103, _xy(3, 2))
    return _scene_exe(first, second, 0x31495244, 0x3149C0DE)


def _texture_exe():
    page = (2 << 7) | (2 << 5) | (1 << 4) | 5
    mode = 0xE10006CA
    window = 0xE2000000 | 3 | (5 << 5) | (21 << 10) | (22 << 15)

    def vertex(x, y):
        return _xy(x + 4, y - 36)

    def uv(u, v, high):
        return (high << 16) | (v << 8) | u

    def texel(u, v):
        if v == 0 and u < 2:
            return u << 15
        return (1 + u) | ((5 + v) << 5) | ((1 + 3 * u + v) << 10) | (((u ^ v) & 1) << 15)

    def cache_draw(x):
        return (
            0x35E13967, vertex(x, 43), uv(50, 75, 0x60C3),
            0x001CA728, vertex(x + 2, 43), uv(50, 75, page),
            0x00B421E3, vertex(x, 45), uv(50, 75, 0x9741),
        )

    triangle = (
        0x25AB3471, vertex(32, 32), uv(16, 0, 0x70B9), vertex(40, 32), uv(24, 0, page),
        vertex(32, 40), uv(32, 16, 0xA067),
    )
    quad = (
        0x2D3971C3, vertex(44, 32), uv(23, 8, 0xEEA0), vertex(52, 32), uv(23, 16, page),
        vertex(44, 40), uv(15, 8, 0xC20B), vertex(52, 40), uv(23, 8, 0xB8CA),
    )
    first = (
        _area(0xE3, 32, 32), _area(0xE4, 63, 47), _offset(-4, 36), window,
        0x02281810, _xy(32, 32), _xy(32, 16),
        0xA0000000, _xy(44, 32), _xy(2, 1), 0x1462A933,
        0xA0000000, _xy(328, 288), _xy(8, 8),
        *(texel(x, y) | (texel(x + 1, y) << 16) for y in range(8) for x in range(0, 8, 2)),
        0xA0000000, _xy(362, 355), _xy(2, 1), 0x37C5A903,
        *triangle[:4],
    )
    second = (
        *triangle[4:], *cache_draw(34), 0x02B06020, _xy(352, 355), _xy(16, 1),
        *cache_draw(38), 0x01000000, *cache_draw(42), mode, 0xE6000003, *quad,
    )
    return _scene_exe(first, second, 0x1E06C1EA, 0x1E50C0DE, mode_probe=(mode, triangle))


def _indexed_texture_exe():
    def upload(x, y, pairs):
        return (0xA0000000, _xy(x, y), _xy(2 * len(pairs), 1), *pairs)

    def palette(x, y, default, entries):
        colors = [default] * 256
        for i, value in entries.items():
            colors[i] = value
        return upload(x, y, [colors[i] | (colors[i + 1] << 16) for i in range(0, 256, 2)])

    a, b = 0x4B3F, 0x4BE8  # (1008,300), (640,303)
    setup = (
        *upload(240, 300, [0x93746A53]), *upload(0, 301, [0xDEB13579]),
        *upload(960, 256, [0x012FF210]), *upload(960, 257, [0xFF80100F, 0x0F020100]),
        *palette(1008, 300, 0x2BAD, {
            0: 0x001F, 1: 0, 2: 0x8000, 15: 0xFC00, 16: 0x03E0, 128: 0x1234, 255: 0x7FFF,
        }),
        *palette(640, 303, 0x1555, {
            0: 0, 1: 0x83E0, 2: 0x001F, 15: 0x7C1F, 16: 0x8000, 128: 0x9357, 255: 0x03FF,
        }),
    )

    def quad(y, depth, clut):
        v = depth << 8  # constant V=0 for 4-bit, V=1 for 8-bit
        page = 0x1F | (depth << 7)
        return (
            0x2D7139AB, _xy(40, y), (clut << 16) | v, _xy(48, y), (page << 16) | v | 8,
            _xy(40, y + 1), 0x71B30000 | v, _xy(48, y + 1), 0xA5C20000 | v | 8,
        )

    # Probe the 8-bit UV1 page before enabling drawing. Use an unrelated CLUT
    # so even a culled primitive cannot warm either palette used by the scene.
    triangle = (0x25000000, _xy(80, 60), 0x73000100, _xy(88, 60), 0x009F0108, _xy(80, 61), 0x0100)
    four_a = quad(34, 0, a)
    first = (
        _area(0xE3, 0, 0), _area(0xE4, 255, 239), 0xE2000000, 0xE6000000,
        0x02808080, _xy(32, 33), _xy(32, 7), *four_a[:4],
    )
    # UV0/CLUT is in the first node; UV1/TPAGE and the draw are in the next.
    # Neither packed source nor palette is written between these five draws.
    second = (*four_a[4:], *quad(36, 0, b), *quad(37, 1, b), *quad(35, 1, a), *quad(38, 0, a))
    return _scene_exe(
        first, second, 0x1F06C1EA, 0x1F50C0DE, mode_probe=(0xE10006CA, triangle),
        setup=setup, guard_origins=(_xy(240, 300), _xy(0, 301)), park_on_gate=True,
    )


def _composition_exe():
    # A and B cover a 4x4 intersection, not just a shared edge. Both copies
    # have the same background, local coordinates, color planes and dither phase.
    def horizontal(x):
        # A: 4-bit flat modulated, half-add on STP, CLUT (1008,300).
        return (
            0x2E60A040, _xy(x, 34), 0x4B3F0000, _xy(x + 8, 34), 0x001F0008,
            _xy(x, 38), 0, _xy(x + 8, 38), 8,
        )

    def vertical(x):
        # B: direct Gouraud modulated, saturating add; constant texel DD71.
        return (
            0x3E20C040, _xy(x + 2, 32), 0x010C, 0x20C040, _xy(x + 6, 32), 0x0135010C,
            0xA040C0, _xy(x + 2, 40), 0x010C, 0xA040C0, _xy(x + 6, 40), 0x010C,
        )

    stream = [
        _area(0xE3, 0, 0), _area(0xE4, 255, 239), 0xE1000400, 0xE6000000,
        0xA0000000, _xy(0, 0), _xy(2, 1), 0x24689357,
        0xA0000000, _xy(1022, 511), _xy(2, 1), 0xA57C6B35,
        0xA0000000, _xy(960, 256), _xy(2, 1), 0x76543210,
        0xA0000000, _xy(1008, 300), _xy(8, 1), 0x0000C210, 0x1CF38000, 0x7FFFD695, 0x80210001,
        0xA0000000, _xy(332, 257), _xy(2, 1), 0x0002DD71,
        0x02683848, _xy(32, 32), _xy(48, 8),
        *horizontal(32), *vertical(32), *vertical(64), *horizontal(64),
    ]
    # Each E6 setting gets the four STM backgrounds; alternate destinations
    # already have bit 15. Rows select ABR; flat 2Ah needs no source STP.
    for mask in range(4):
        x = 32 + 8 * mask
        stream.extend((0xE6000000, 0xA0000000, _xy(x, 48), _xy(4, 4), *(0xA1080000, 0xFFFF5EF7) * 4))
        stream.append(0xE6000000 | mask)
        for abr in range(4):
            y = 48 + abr
            stream.extend((0xE1000400 | (abr << 5), 0x2A808080,
                           _xy(x, y), _xy(x + 4, y), _xy(x, y + 1), _xy(x + 4, y + 1)))
    # Both spans start on the high half of a word and end on the low half.
    # The first uses raw indexed texels (including 0000 and 8000) with a
    # deliberately black vertex color. The second has a negative red slope.
    stream.extend((
        0xE6000000, 0xE1000400, 0x02808080, _xy(48, 64), _xy(16, 4),
        0x2D000000, _xy(49, 64), 0x4B3F0000, _xy(57, 64), 0x001F0008,
        _xy(49, 66), 0, _xy(57, 66), 8,
        0x380020E0, _xy(49, 66), 0x40A020, _xy(57, 66),
        0x0020E0, _xy(49, 68), 0x40A020, _xy(57, 68),
    ))

    # The last sample in the first direct-color cache line is in its low
    # word, the next in its high word. Overwrite the backing VRAM with a
    # black fill, then fetch both *other* words from the still-live cache.
    stream.extend((
        0xE1000515, 0xA0000000, _xy(352, 260), _xy(8, 1),
        0x12471236, 0x14691358, 0x168B157A, 0x18AD179C, 0x01000000,
        0x65000000, _xy(32, 72), 0x0420, _xy(2, 1),
        0x65000000, _xy(34, 72), 0x0426, _xy(2, 1),
        0x02000000, _xy(352, 260), _xy(16, 1),
        0x65000000, _xy(36, 72), 0x0422, _xy(4, 1),
    ))

    # The DTH red-2 swatch dithers with neutral modulation, but not raw.
    stream.extend((0xE6000000, 0xE1000600))
    for x, command in ((32, 0x2C808080), (40, 0x2D707070)):
        stream.extend((command, _xy(x, 56), 0x010D, _xy(x + 4, 56), 0x0115010D,
                       _xy(x, 60), 0x010D, _xy(x + 4, 60), 0x010D))

    io, heartbeat = 16, 17
    dma2, dpcr, gp0, gp1 = 0xA0, 0xF0, 0x810, 0x814
    readback, read_bytes = 0x30000, 1024 * 512 * 2
    signature, beat, boot_gpu, gate = 0, 4, 8, 0x30
    draw_gpu, read_gpu, read_chcr, read_madr, read_bcr, idle_gpu = range(0x18, 0x30, 4)
    words = list(_li(io, 0x1F801000))

    def put(base, address, word):
        words.extend((*_li(T0, word), _sw(T0, address, base)))

    def capture(port, dest):
        words.extend((_lw(T0, port, io), 0, _sw(T0, dest, GP)))

    capture(gp1, boot_gpu)
    put(io, gp1, 0x03000000)
    words.extend(_li(T1, 0x80000000 | readback))
    put(T1, -4, 0x13572468)
    words.extend(_li(T1, 0x80000000 | (readback + read_bytes)))
    put(T1, 0, 0xBDF09ACE)
    put(GP, signature, 0x31475244)  # 1GRD
    words.extend((
        *_li(T2, 1 << 18), _lw(T0, gate, GP), 0, _i(BNE, T0, ZERO, 4), _addiu(T2, T2, -1),
        _i(BNE, T2, ZERO, -5), 0, 0x0000000D,
        *_gp0_stream(io, ENTRY + BLOCK, len(stream)),
        *_gpu_wait(io, GPU_IDLE),
    ))
    capture(gp1, draw_gpu)
    for command in (0xC0000000, 0, (512 << 16) | 1024):
        put(io, gp0, command)
    put(io, gp1, 0x04000003)
    words.extend(_gpu_wait(io, GPU_READABLE))
    capture(gp1, read_gpu)
    put(io, dpcr, 0x07654B21)
    put(io, dma2, readback)
    put(io, dma2 + 4, (512 << 16) | 512)  # 512 rows, 512 packed words per row
    put(io, dma2 + 8, 0x01000200)
    words.extend((
        *_li(T1, 1 << 24), _addiu(T2, ZERO, 4096),
        _lw(T0, dma2 + 8, io), 0, _r(0x24, T0, T1, T3), _i(BEQ, T3, ZERO, 4), _addiu(T2, T2, -1),
        _i(BNE, T2, ZERO, -6), 0, 0x0000000D, _sw(T0, read_chcr, GP),
    ))
    capture(dma2, read_madr)
    capture(dma2 + 4, read_bcr)
    capture(gp1, idle_gpu)
    put(GP, signature, 0x3147C0DE)
    words.extend((_addiu(heartbeat, ZERO, 0), _addiu(heartbeat, heartbeat, 1),
                  _i(BEQ, ZERO, ZERO, -2), _sw(heartbeat, beat, GP)))
    if len(words) * 4 > BLOCK:
        raise ValueError("PS1 composition fixture code overlaps its GP0 stream")
    words.extend([0] * (BLOCK // 4 - len(words)))
    return _image(words + stream, blocks=2)


def _scene_exe(first, second, otc_signature, final_signature, *, mode_probe=None,
               setup=(), guard_origins=(), park_on_gate=False):
    io, heartbeat = 16, 17
    dma2, dma6, dpcr, gp0, gp1 = 0xA0, 0xE0, 0xF0, 0x810, 0x814
    signature, beat, boot_gpu, otc_chcr, link_chcr, link_madr = range(0, 0x18, 4)
    draw_gpu, read_gpu, read_chcr, read_madr, read_bcr, idle_gpu = range(0x18, 0x30, 4)
    gate, stage, uv0_gpu, ot, ot_words = 0x30, 0x34, 0x38, 0x40, 4
    uv1_gpu, tri_gpu, readback = 0x54, 0x58, 0x60
    read_width, read_height = 40, 16
    read_words = read_width * read_height // 2
    ram = BSS & 0xFFFFFF
    ot_head = ram + ot + (ot_words - 1) * 4
    nodes = ((2, 0x600, first), (1, 0x700, second))
    words = list(_li(io, 0x1F801000))

    def put(base, address, word):
        words.extend((*_li(T0, word), _sw(T0, address, base)))

    def capture(port, dest):
        words.extend((_lw(T0, port, io), 0, _sw(T0, dest, GP)))

    def transfer(channel, address, blocks, control, result):
        put(io, channel, address)
        if blocks is not None:
            put(io, channel + 4, blocks)
        put(io, channel + 8, control)
        words.extend((
            *_li(T1, 0x11000000), _addiu(T2, ZERO, 1024),
            _lw(T0, channel + 8, io), 0, _r(0x24, T0, T1, T3),
            _i(BEQ, T3, ZERO, 4), _addiu(T2, T2, -1), _i(BNE, T2, ZERO, -6), 0, 0x0000000D,
            _sw(T0, result, GP),
        ))

    capture(gp1, boot_gpu)
    if setup:
        # Stream the second text sector's GP0 words.
        words.extend(_gp0_stream(io, ENTRY + BLOCK, len(setup)))
    if mode_probe is not None:
        mode, triangle = mode_probe
        put(io, gp0, mode)
        put(io, gp0, triangle[0])
        for pos, uv, slot in zip(triangle[1::2], triangle[2::2], (uv0_gpu, uv1_gpu, tri_gpu)):
            put(io, gp0, pos)
            put(io, gp0, uv)
            # The GPU has taken the UV word; after the last, it has drawn.
            words.extend(_gpu_wait(io, GPU_IDLE if slot == tri_gpu else GPU_EMPTY))
            capture(gp1, slot)
        put(io, gp0, mode)
    put(io, dpcr, 0x0F654B21)
    put(io, gp1, 0x03000000)
    put(GP, ot - 4, 0x6F746C6F)
    put(GP, ot + ot_words * 4, 0x6F746869)
    words.extend(_li(T0, 0xA55A5AA5))
    words.extend(_sw(T0, ot + i * 4, GP) for i in range(ot_words))
    put(GP, readback - 4, 0x51A7C0DE)
    put(GP, readback + read_words * 4, 0xC0DECAFE)
    words.extend((
        *_li(T0, 0xDEAD0BAD), _addiu(T1, GP, readback), _addiu(T2, T1, read_words * 4),
        _sw(T0, 0, T1), _addiu(T1, T1, 4), _i(BNE, T1, T2, -3), 0,
    ))
    transfer(dma6, ot_head, ot_words, 0x11000002, otc_chcr)
    put(GP, signature, otc_signature)
    if mode_probe is None:
        words.extend((_lw(T0, gate, GP), 0, _i(BEQ, T0, ZERO, -3), 0))
    else:
        put(GP, stage, 1)
        words.extend((
            *_li(T2, 1 << 18), _lw(T0, gate, GP), 0, _i(BNE, T0, ZERO, 4), _addiu(T2, T2, -1),
            _i(BNE, T2, ZERO, -5), 0, 0x0000000D,
        ))
    for slot, start, _ in nodes:
        entry = ot + 4 * slot
        header = ENTRY + start - BSS
        words.extend((_lw(T0, entry, GP), _lw(T1, header, GP), 0, _r(0x25, T0, T1, T0), _sw(T0, header, GP)))
        put(GP, entry, (ENTRY & 0xFFFFFF) + start)
    put(io, gp1, 0x04000001)
    transfer(dma2, ot_head, None, 0x01000401, link_chcr)
    capture(dma2, link_madr)
    words.extend(_gpu_wait(io, GPU_IDLE))             # DrawSync: the list is drawn
    capture(gp1, draw_gpu)
    if guard_origins:
        # Read actual VRAM guards into the RAM redzones before the bulk DMA.
        before, after = guard_origins
        for origin, dest in ((before, readback - 4), (after, readback + read_words * 4)):
            for word in (0xC0000000, origin, _xy(2, 1)):
                put(io, gp0, word)
            words.extend(_gpu_wait(io, GPU_READABLE))
            capture(gp0, dest)
    for word in (0xC0000000, _xy(32, 32), _xy(read_width, read_height)):
        put(io, gp0, word)
    put(io, gp1, 0x04000003)
    words.extend(_gpu_wait(io, GPU_READABLE))
    capture(gp1, read_gpu)
    block_words = 16
    transfer(dma2, ram + readback, ((read_words // block_words) << 16) | block_words, 0x01000200, read_chcr)
    capture(dma2, read_madr)
    capture(dma2 + 4, read_bcr)
    capture(gp1, idle_gpu)
    if mode_probe is not None:
        put(GP, stage, 2)
    put(GP, signature, final_signature)
    if park_on_gate:
        # Keep proving CPU progress until the frontend requests termination.
        # A missing gate times out with BREAK; stage 3 acknowledges a clean park.
        words.extend((
            _addiu(heartbeat, ZERO, 0), _addiu(T1, ZERO, 2), *_li(T2, 1 << 20),
            _lw(T0, gate, GP), _addiu(heartbeat, heartbeat, 1), _i(BEQ, T0, T1, 5), _sw(heartbeat, beat, GP),
            _addiu(T2, T2, -1), _i(BNE, T2, ZERO, -6), 0, 0x0000000D,
            _addiu(T0, ZERO, 3), _sw(T0, stage, GP), _i(BEQ, ZERO, ZERO, -1), 0,
        ))
    else:
        words.extend((
            _addiu(heartbeat, ZERO, 0), _addiu(heartbeat, heartbeat, 1),
            _i(BEQ, ZERO, ZERO, -2), _sw(heartbeat, beat, GP),
        ))
    for _, start, payload in nodes:
        if len(words) * 4 > start:
            raise ValueError(f"PS1 scene code ({len(words) * 4} bytes) overlaps its DMA packet at {start:#x}")
        if len(payload) > 255:
            raise ValueError("PS1 DMA node exceeds its 8-bit word count")
        words.extend([0] * (start // 4 - len(words)))
        words.extend((len(payload) << 24, *payload))
    if setup:
        if len(words) * 4 > BLOCK:
            raise ValueError("PS1 scene DMA packet overlaps its setup sector")
        words.extend([0] * (BLOCK // 4 - len(words)))
        words.extend(setup)
    return _image(words, bss_size=readback + read_words * 4 + 4, blocks=2 if setup else 1)


def _fields(image, updates):
    result = bytearray(image)
    for offset, value in updates.items():
        struct.pack_into("<I", result, offset, value)
    return result


def _spu_exe():
    # SPU and DMA registers share the I/O base in s0. GP points at the
    # mailbox, source and guarded destination. All waits poll guest MMIO.
    io = 16
    words = [*_li(io, 0x1f801000)]

    def put(offset, value, store=_sh):
        words.extend([*_li(T0, value), store(T0, offset, io)])

    def log(offset, mailbox, load=_lhu):
        words.extend([load(T0, offset, io), 0, _sw(T0, mailbox, GP)])

    def wait(offset, mask, expected, load=_lhu):
        words.extend([*_li(T1, mask), *_li(T2, expected), load(T0, offset, io), 0,
                      _r(0x24, T0, T1, T0), _i(BNE, T0, T2, -4), 0])

    def dma(address, blocks, control):
        put(0xc0, address, _sw)
        put(0xc4, blocks, _sw)
        put(0xc8, control, _sw)
        wait(0xc8, 1 << 24, 0, _lw)

    put(0x014, 0x220931e1, _sw)    # stable DEV4 read timing
    put(0x0f0, 0x00080000, _sw)
    put(0x0f4, 0x00900000, _sw)   # DMA4 completion and master IRQ
    put(0xdac, 4)
    put(0xd74, 0x13572468, _sw)   # voice 23 pitch + start
    put(0xd74, 0x12345678, lambda rt, off, base: _i(0x28, base, rt, off))
    put(0xd75, 0xaa, lambda rt, off, base: _i(0x28, base, rt, off))
    log(0xd74, 4, _lw)
    put(0xda4, 0x6001)
    put(0xda6, 0x6000)
    for half in [0x0123, 0x4567, 0x89ab, 0xcdef]:
        put(0xda8, half)
    put(0xdaa, 0x8050)
    wait(0xdae, 0x47f, 0x50)
    log(0x070, 8)
    log(0xdae, 12)
    put(0x070, 0xfdff)           # CPU IRQ ack independent of SPUSTAT
    log(0x070, 16)
    put(0xdaa, 0x8000)
    wait(0xdae, 0x7f, 0)
    log(0xdae, 20)
    for i in range(16):
        words.extend([*_li(T0, 0xa001a000 + 0x20002 * i), _sw(T0, 0x80 + 4*i, GP)])
    put(0xda6, 0x6001)
    put(0xdaa, 0x8020)
    dma(BSS + 0x80, 0x00020008, 0x01000201)
    wait(0xdae, 0x7ff, 0x2a0)
    log(0x0f4, 24, _lw)
    log(0x070, 28)
    put(0x0f4, 0x10900000, _sw)
    put(0x070, 0xfff7)
    put(0xdaa, 0x8000)
    wait(0xdae, 0x3f, 0)
    put(0xda6, 0x6000)
    put(0xda4, 0x6008)           # immediately after the read block
    put(0xdaa, 0x8070)
    words.extend([*_li(T0, 0xfeedbeef), _sw(T0, 0x100, GP), _sw(T0, 0x144, GP)])
    dma(BSS + 0x104, 0x00010010, 0x01000200)
    log(0x070, 32)
    log(0x0c0, 36, _lw)
    log(0x0c4, 40, _lw)
    log(0xda6, 44)
    words.extend([*_li(T0, 0x53505534), _sw(T0, 0, GP), _i(BEQ, ZERO, ZERO, -1), 0])
    return _image(words, bss_size=0x148)


def _cdrom_exe():
    # The CD controller with the lid open, as a no-content session starts.
    # Each command gets a 16-byte record in BSS from +0x10: HSTS just after
    # the command, the interrupt type, I_STAT (bit 2 is IRQ2), the response
    # length, then up to 12 response bytes.
    io, rec = 16, 17
    words = [*_li(io, 0x1F801000), *_li(rec, BSS + 0x10)]

    def sb(value, offset):
        words.extend([_addiu(T0, ZERO, value), _i(0x28, io, T0, offset)])

    def lbu(rt, offset, base=io):
        return _i(0x24, base, rt, offset)

    def send(command, params):
        sb(0, 0x800)
        for p in params:
            sb(p, 0x802)
        sb(command, 0x801)
        words.extend([lbu(T0, 0x800), 0, _i(0x28, rec, T0, 0)])

    def wait_and_log(acknowledge=True):
        sb(1, 0x800)
        # Poll HINTSTS until an interrupt type is flagged.
        words.extend([lbu(T0, 0x803), 0, _i(0x0C, T0, T0, 7),
                      _i(BEQ, T0, ZERO, -4), 0, _i(0x28, rec, T0, 1)])
        words.extend([_lhu(T0, 0x070, io), 0, _i(0x28, rec, T0, 2)])
        # Copy response bytes while RSLRRDY is set.
        words.extend([_addiu(T2, rec, 4),
                      lbu(T0, 0x800), 0, _i(0x0C, T0, T0, 0x20),
                      _i(BEQ, T0, ZERO, 5), 0,
                      lbu(T1, 0x801), _addiu(T2, T2, 1),
                      _i(BEQ, ZERO, ZERO, -8), _i(0x28, T2, T1, -1),
                      _r(0x23, T2, rec, T0), _addiu(T0, T0, -4), _i(0x28, rec, T0, 3)])
        words.extend([*_li(T0, 0xFFFB), _sh(T0, 0x070, io)])
        if acknowledge:
            sb(0x1F, 0x803)
        words.append(_addiu(rec, rec, 16))

    sb(1, 0x800)
    sb(0x1F, 0x802)                # enable every interrupt
    sb(0x1F, 0x803)
    words.append(_sh(ZERO, 0x070, io))
    for command, params in [
        (0x19, [0x20]),            # Test 20h: controller version
        (0x01, []),                # Getstat: shell open
        (0x1A, []),                # GetID: no disc with the lid open
        (0x00, []),                # invalid command
        (0x02, [0]),               # Setloc with one parameter
        (0x0E, [0x00]),            # Setmode
        (0x02, [0x00, 0x02, 0x00]),  # Setloc needs a disc
    ]:
        send(command, params)
        wait_and_log()
    # Getstat left unacknowledged holds a Test 20h back: log HSTS and the
    # interrupt type after about 60,000 clocks, then acknowledge.
    send(0x01, [])
    wait_and_log(acknowledge=False)
    send(0x19, [0x20])
    words.extend([*_li(T1, 20000), _addiu(T1, T1, -1), _i(BNE, T1, ZERO, -2), 0,
                  lbu(T0, 0x800), 0, _i(0x28, rec, T0, 0)])
    sb(1, 0x800)
    words.extend([lbu(T0, 0x803), 0, _i(0x0C, T0, T0, 7), _i(0x28, rec, T0, 1),
                  _addiu(rec, rec, 16)])
    sb(0x1F, 0x803)
    wait_and_log()
    words.extend([*_li(T0, 0x4344C0DE), _sw(T0, 0, GP), _i(BEQ, ZERO, ZERO, -1), 0])
    return _image(words, bss_size=0xC0)


def _pad_exe():
    # Reads a pad as the kernel does, once after each of eight VBlanks,
    # alternating ports 1 and 2. Each poll gets an 8-byte record in BSS from
    # +0x10: the bytes received (up to five), the /ACK interrupts (IRQ7)
    # seen, the port, then 0. A missing /ACK ends the exchange, as in the
    # kernel. After each /ACK it waits for the line to rise before
    # acknowledging, as psx-spx advises.
    io, rec, field = 16, 17, 18

    def sb(rt, offset, base):
        return _i(0x28, base, rt, offset)

    words = [*_li(io, 0x1F801000), *_li(rec, BSS + 0x10), _addiu(field, ZERO, 0),
             _sh(ZERO, 0x074, io),
             _addiu(T0, ZERO, 0x0D), _sh(T0, 0x048, io),   # 8-bit, factor 1
             _addiu(T0, ZERO, 0x88), _sh(T0, 0x04E, io)]   # 250 kHz
    loop = len(words)
    words += [_lhu(T0, 0x070, io), 0, _i(0x0C, T0, T0, 1)]
    words += [_i(BEQ, T0, ZERO, loop - len(words) - 1), 0]
    words += [*_li(T0, 0xFFFE), _sh(T0, 0x070, io)]
    # CR: TX enable, /CS on the port, /ACK interrupt.
    words += [_i(0x0C, field, T0, 1), sb(T0, 6, rec),
              _r(0x00, 0, T0, T1, 13), _i(0x0D, T1, T1, 0x1003), _sh(T1, 0x04A, io),
              _addiu(T3, ZERO, 0)]
    done = []
    for k, tx in enumerate([0x01, 0x42, 0, 0, 0]):
        words += [_addiu(T0, ZERO, tx), sb(T0, 0x040, io)]
        rx = len(words)
        words += [_lhu(T0, 0x044, io), 0, _i(0x0C, T0, T0, 2)]
        words += [_i(BEQ, T0, ZERO, rx - len(words) - 1), 0]
        words += [_i(0x24, io, T0, 0x040), 0, sb(T0, k, rec)]
        if k == 4:
            break
        # Up to 400 tries for IRQ7, then wait for /ACK to rise.
        words.append(_addiu(T2, ZERO, 400))
        irq = len(words)
        words += [_lhu(T0, 0x070, io), 0, _i(0x0C, T0, T0, 0x80),
                  _i(BNE, T0, ZERO, 5), _addiu(T2, T2, -1),
                  _i(BNE, T2, ZERO, -6), 0]
        done.append(len(words))
        words += [None, 0]
        high = len(words)
        assert high == irq + 9
        words += [_lhu(T0, 0x044, io), 0, _i(0x0C, T0, T0, 0x80)]
        words += [_i(BNE, T0, ZERO, high - len(words) - 1), 0]
        words += [_addiu(T3, T3, 1), _addiu(T0, ZERO, -0x81), _sh(T0, 0x070, io),
                  _i(0x0D, T1, T0, 0x10), _sh(T0, 0x04A, io)]
    end = len(words)
    for at in done:
        words[at] = _i(BEQ, ZERO, ZERO, end - at - 1)
    words += [_sh(ZERO, 0x04A, io), sb(T3, 5, rec), _addiu(rec, rec, 8),
              _addiu(field, field, 1), _addiu(T0, ZERO, 8)]
    words += [_i(BNE, field, T0, loop - len(words) - 1), 0]
    words += [*_li(T0, 0x5041C0DE), _sw(T0, 0, GP), _i(BEQ, ZERO, ZERO, -1), 0]
    return _image(words, bss_size=0x50)


def _card_exe():
    # Memory card 1 through SIO0. Every byte goes through one exchange
    # routine that logs the reply in BSS from +0x10 and, unless it is a
    # command's last byte, waits for IRQ7 and the rising /ACK before
    # acknowledging. BSS+4..+9 count the /ACKs of each command: Get ID, a
    # read of sector 0, a good write of sector 3Fh, a write of sector 40h
    # with a bad checksum, then reads of sectors 3FFh (which the frontend
    # wrote) and 3Fh.
    io, log, acks, ackp, pat, chk, cnt = 16, 17, 18, 19, 20, 21, 22
    a0, a1, v0, ra = 4, 5, 2, 31
    words = [*_li(io, 0x1F801000), *_li(log, BSS + 0x10), *_li(ackp, BSS + 4),
             _sh(ZERO, 0x074, io),
             _addiu(T0, ZERO, 0x0D), _sh(T0, 0x048, io),
             _addiu(T0, ZERO, 0x88), _sh(T0, 0x04E, io)]
    calls = []

    def call(load_a0, ack=True):
        words.append(load_a0)
        calls.append(len(words))
        words.extend([None, _addiu(a1, ZERO, int(ack))])

    def send(byte, ack=True):
        call(_addiu(a0, ZERO, byte), ack)

    def repeat(body):
        words.append(_addiu(cnt, ZERO, 128))
        top = len(words)
        body()
        words.append(_addiu(cnt, cnt, -1))
        words.extend([_i(BNE, cnt, ZERO, top - len(words) - 1), 0])

    def command(index, body):
        words.extend([_addiu(T0, ZERO, 0x1003), _sh(T0, 0x04A, io), _addiu(acks, ZERO, 0)])
        body()
        words.extend([_sh(ZERO, 0x04A, io), _i(0x28, ackp, acks, index)])

    def read(sector):
        def body():
            for byte in (0x81, 0x52, 0, 0, sector >> 8, sector & 0xFF, 0, 0, 0, 0):
                send(byte)
            repeat(lambda: send(0))
            send(0)
            send(0, ack=False)
        return body

    def write(sector, first, bad):
        def body():
            for byte in (0x81, 0x57, 0, 0, sector >> 8, sector & 0xFF):
                send(byte)
            words.extend([_addiu(pat, ZERO, first),
                          _addiu(chk, ZERO, (sector >> 8) ^ (sector & 0xFF))])

            def data():
                call(_r(0x21, pat, ZERO, a0))
                words.extend([_r(0x26, chk, pat, chk), _addiu(pat, pat, 7),
                              _i(0x0C, pat, pat, 0xFF)])
            repeat(data)
            call(_i(0x0E, chk, a0, 0xFF if bad else 0))
            send(0)
            send(0)
            send(0, ack=False)
        return body

    def get_id():
        for byte in (0x81, 0x53, 0, 0, 0, 0, 0, 0, 0):
            send(byte)
        send(0, ack=False)

    command(0, get_id)
    command(1, read(0))
    command(2, write(0x3F, 1, False))
    command(3, write(0x40, 0x80, True))
    command(4, read(0x3FF))
    command(5, read(0x3F))
    words += [*_li(T0, 0x4D43C0DE), _sw(T0, 0, GP), _i(BEQ, ZERO, ZERO, -1), 0]
    # The exchange: a0 is sent, a1 says whether /ACK follows.
    xfer = len(words)
    words += [_i(0x28, io, a0, 0x040)]
    rx = len(words)
    words += [_lhu(T0, 0x044, io), 0, _i(0x0C, T0, T0, 2)]
    words += [_i(BEQ, T0, ZERO, rx - len(words) - 1), 0]
    words += [_i(0x24, io, v0, 0x040), 0, _i(0x28, log, v0, 0), _addiu(log, log, 1)]
    ret = []
    ret.append(len(words))
    words += [None, 0]
    # Up to 20,000 tries for IRQ7: a read's seventh byte takes about 31,000
    # clocks longer.
    words.append(_addiu(T1, ZERO, 20000))
    irq = len(words)
    words += [_lhu(T0, 0x070, io), 0, _i(0x0C, T0, T0, 0x80),
              _i(BNE, T0, ZERO, 5), _addiu(T1, T1, -1),
              _i(BNE, T1, ZERO, -6), 0]
    ret.append(len(words))
    words += [None, 0]
    high = len(words)
    assert high == irq + 9
    words += [_lhu(T0, 0x044, io), 0, _i(0x0C, T0, T0, 0x80)]
    words += [_i(BNE, T0, ZERO, high - len(words) - 1), 0]
    words += [_addiu(acks, acks, 1), _addiu(T0, ZERO, -0x81), _sh(T0, 0x070, io),
              _addiu(T0, ZERO, 0x1013), _sh(T0, 0x04A, io)]
    end = len(words)
    words += [_r(0x08, ra, 0, 0), 0]   # jr ra
    words[ret[0]] = _i(BEQ, a1, ZERO, end - ret[0] - 1)
    words[ret[1]] = _i(BEQ, ZERO, ZERO, end - ret[1] - 1)
    jal = 0x0C000000 | (((ENTRY + 4 * xfer) >> 2) & 0x03FFFFFF)
    for at in calls:
        words[at] = jal
    return _image(words, bss_size=0x2E0)


DUALSHOCK_COMMANDS = [
    (0, [0x01, 0x42]),                          # 0 port 1, digital at power-on
    (1, [0x01, 0x42]),                          # 1 port 2
    (0, [0x01, 0x43, 0, 0x01]),                 # 2 enter config mode
    (0, [0x01, 0x45]),                          # 3 status
    (0, [0x01, 0x46, 0, 0x01]),                 # 4 table, ii = 1
    (0, [0x01, 0x47]),                          # 5
    (0, [0x01, 0x4C, 0, 0x01]),                 # 6 table, ii = 1
    (0, [0x01, 0x44, 0, 0x01, 0x03]),           # 7 analog mode, locked
    (0, [0x01, 0x4D, 0, 0x00, 0x01, 0xFF, 0xFF, 0xFF, 0xFF]),  # 8 motor map
    (0, [0x01, 0x43, 0, 0x00]),                 # 9 leave config mode
    (0, [0x01, 0x42, 0, 0x00, 0x00]),           # 10 analog read
    (0, [0x01, 0x42, 0, 0x01, 0x80]),           # 11 small on, large 80h
    (1, [0x01, 0x42]),                          # 12 port 2 again
    (0, [0x01, 0x42, 0, 0x00, 0xFF]),           # 13 small off, large FFh
    (0, [0x01, 0x42, 0, 0x40, 0x01]),           # 14 one-motor method
    (0, [0x01, 0x42, 0, 0x40, 0x01]),           # 15
]


def _dualshock_exe():
    # One nine-byte command per field from DUALSHOCK_COMMANDS, through one
    # exchange routine. The first runs at once; each later one waits for the
    # VBlank of the field before, then about 24,000 clocks, which carries it
    # past the field end (VBlank lasts about 15,000) into the field whose
    # input the core read. Each command gets a 16-byte record in BSS from
    # +0x10: the nine bytes received, then the /ACKs seen (IRQ7). Bytes past
    # a command's end get the idle line and no /ACK.
    io, log, acks, cr, n, k, tab = 16, 17, 18, 19, 20, 21, 22
    a0, v0, ra = 4, 2, 31
    table = b"".join(bytes([port, *tx, *[0] * (9 - len(tx))])
                     for port, tx in DUALSHOCK_COMMANDS)
    words = [*_li(io, 0x1F801000), *_li(log, BSS + 0x10), None, None,
             _sh(ZERO, 0x074, io),
             _addiu(T0, ZERO, 0x0D), _sh(T0, 0x048, io),
             _addiu(T0, ZERO, 0x88), _sh(T0, 0x04E, io),
             _addiu(n, ZERO, 0)]
    table_li = 4
    command = len(words)
    skip = len(words)
    words += [None, 0]
    vblank = len(words)
    words += [_lhu(T0, 0x070, io), 0, _i(0x0C, T0, T0, 1)]
    words += [_i(BEQ, T0, ZERO, vblank - len(words) - 1), 0]
    words += [*_li(T0, 0xFFFE), _sh(T0, 0x070, io), _addiu(T0, ZERO, 8000)]
    delay = len(words)
    words += [_addiu(T0, T0, -1)]
    words += [_i(BNE, T0, ZERO, delay - len(words) - 1), 0]
    first = len(words)
    words[skip] = _i(BEQ, n, ZERO, first - skip - 1)
    # CR: TX enable, /CS on the table's port, /ACK interrupt.
    words += [_i(0x24, tab, cr, 0), 0, _r(0x00, 0, cr, cr, 13), _i(0x0D, cr, cr, 0x1003),
              _sh(cr, 0x04A, io), _addiu(acks, ZERO, 0), _addiu(k, ZERO, 9)]
    byte = len(words)
    words += [_i(0x24, tab, a0, 1), None, _addiu(tab, tab, 1)]
    call = byte + 1
    words.append(_addiu(k, k, -1))
    words += [_i(BNE, k, ZERO, byte - len(words) - 1), 0]
    words += [_sh(ZERO, 0x04A, io), _i(0x28, log, acks, 0), _addiu(log, log, 7),
              _addiu(tab, tab, 1), _addiu(n, n, 1), _addiu(T0, ZERO, len(DUALSHOCK_COMMANDS))]
    words += [_i(BNE, n, T0, command - len(words) - 1), 0]
    words += [*_li(T0, 0x414EC0DE), _sw(T0, 0, GP), _i(BEQ, ZERO, ZERO, -1), 0]
    # The exchange: sends a0, logs the reply, and counts an /ACK if one comes
    # within 400 tries, waiting for the line to rise before acknowledging.
    xfer = len(words)
    words += [_i(0x28, io, a0, 0x040)]
    rx = len(words)
    words += [_lhu(T0, 0x044, io), 0, _i(0x0C, T0, T0, 2)]
    words += [_i(BEQ, T0, ZERO, rx - len(words) - 1), 0]
    words += [_i(0x24, io, v0, 0x040), 0, _i(0x28, log, v0, 0), _addiu(log, log, 1)]
    words.append(_addiu(T1, ZERO, 400))
    irq = len(words)
    words += [_lhu(T0, 0x070, io), 0, _i(0x0C, T0, T0, 0x80),
              _i(BNE, T0, ZERO, 5), _addiu(T1, T1, -1),
              _i(BNE, T1, ZERO, -6), 0]
    timeout = len(words)
    words += [None, 0]
    high = len(words)
    assert high == irq + 9
    words += [_lhu(T0, 0x044, io), 0, _i(0x0C, T0, T0, 0x80)]
    words += [_i(BNE, T0, ZERO, high - len(words) - 1), 0]
    words += [_addiu(acks, acks, 1), _addiu(T0, ZERO, -0x81), _sh(T0, 0x070, io),
              _i(0x0D, cr, T0, 0x10), _sh(T0, 0x04A, io)]
    end = len(words)
    words += [_r(0x08, ra, 0, 0), 0]   # jr ra
    words[timeout] = _i(BEQ, ZERO, ZERO, end - timeout - 1)
    words[call] = 0x0C000000 | (((ENTRY + 4 * xfer) >> 2) & 0x03FFFFFF)
    words[table_li:table_li + 2] = _li(tab, ENTRY + 4 * len(words))
    table += bytes(-len(table) % 4)
    words += list(struct.unpack(f"<{len(table) // 4}I", table))
    return _image(words, bss_size=0x110)


def make_exes(out):
    from ps1_projection_fixture import projection_exe

    first = _exe(0x13579BCE, 0x020F0517)
    images = {
        "phase1a-a.exe": first,
        "filter-edge.exe": _exe(0x13579BCE, 0x020000FF),
        "filter-step.exe": _exe(0x13579BCE, 0x02000008),
        "phase1m-spu.exe": _spu_exe(),
        "phase1l-cdrom.exe": _cdrom_exe(),
        "phase1k-pad.exe": _pad_exe(),
        "phase1k-card.exe": _card_exe(),
        "phase1k-dualshock.exe": _dualshock_exe(),
        "phase1a-b.iso": _exe(0x2468ACCF, 0x0206170B),
        "phase1a-break.exe": first[:BLOCK] + struct.pack("<I", 0x0000000D).ljust(BLOCK, b"\0"),
        "phase1b-irq.exe": _irq_exe(),
        "phase1c-dma.exe": _dma_exe(),
        "phase1d-poly.exe": _polygon_exe(),
        "phase1e-texture.exe": _texture_exe(),
        "phase1f-indexed.exe": _indexed_texture_exe(),
        "phase1g-composition.exe": _composition_exe(),
        "phase1h-projection.exe": projection_exe(),
        "phase1i-sprites.exe": _sprite_exe(),
        "phase1i-lines.exe": _line_exe(),
        "phase1i-copy.exe": _copy_exe(),
        "phase1i-state.exe": _state_exe(),
        "phase1i-display.exe": _display_exe(),
        "phase1a-bad-magic.exe": b"PS-X BAD" + first[8:],
        "phase1a-short-header.exe": first[:0x18],
        "phase1a-short-payload.exe": first[:-1],
        "phase1a-nonsector.exe": _fields(first[:-4], {0x1C: BLOCK - 4}),
        "phase1a-entry-range.exe": _fields(first, {0x10: 0xBFC00000}),
        "phase1a-entry-gap.exe": _fields(first, {0x10: ENTRY + BLOCK}),
        "phase1a-gp-range.exe": _fields(first, {0x14: 0x1F801810}),
        "phase1a-text-range.exe": _fields(first, {0x10: 0x801FFC00, 0x18: 0x801FFC00}),
        "phase1a-bss-range.exe": _fields(first, {0x28: 0x801FFFE0}),
        "phase1a-stack-range.exe": _fields(first, {0x30: 0x9F801800, 0x34: 16}),
    }
    for name, image in images.items():
        with (out / name).open("xb") as stream:
            stream.write(image)
