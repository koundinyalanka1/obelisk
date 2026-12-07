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
        *_li(T1, ENTRY + BLOCK), _addiu(T2, T1, 4 * len(stream)),
        _lw(T0, 0, T1), _addiu(T1, T1, 4), _i(BNE, T1, T2, -3), _sw(T0, gp0, io),
    ))
    capture(gp1, draw_gpu)
    for command in (0xC0000000, 0, (512 << 16) | 1024):
        put(io, gp0, command)
    put(io, gp1, 0x04000003)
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
    nodes = ((2, 0x400, first), (1, 0x600, second))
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
        # Stream the second text sector's GP0 words. The pointer increment
        # covers the R3000A load delay; the last store is in the branch delay slot.
        words.extend((
            *_li(T1, ENTRY + BLOCK), _addiu(T2, T1, 4 * len(setup)),
            _lw(T0, 0, T1), _addiu(T1, T1, 4), _i(BNE, T1, T2, -3), _sw(T0, gp0, io),
        ))
    if mode_probe is not None:
        mode, triangle = mode_probe
        put(io, gp0, mode)
        put(io, gp0, triangle[0])
        for pos, uv, slot in zip(triangle[1::2], triangle[2::2], (uv0_gpu, uv1_gpu, tri_gpu)):
            put(io, gp0, pos)
            put(io, gp0, uv)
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
    capture(gp1, draw_gpu)
    if guard_origins:
        # Read actual VRAM guards into the RAM redzones before the bulk DMA.
        before, after = guard_origins
        for origin, dest in ((before, readback - 4), (after, readback + read_words * 4)):
            for word in (0xC0000000, origin, _xy(2, 1)):
                put(io, gp0, word)
            capture(gp0, dest)
    for word in (0xC0000000, _xy(32, 32), _xy(read_width, read_height)):
        put(io, gp0, word)
    put(io, gp1, 0x04000003)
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
            raise ValueError("PS1 polygon fixture overlaps a DMA packet")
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


def make_exes(out):
    from ps1_projection_fixture import projection_exe

    first = _exe(0x13579BCE, 0x020F0517)
    images = {
        "phase1a-a.exe": first,
        "phase1a-b.iso": _exe(0x2468ACCF, 0x0206170B),
        "phase1a-break.exe": first[:BLOCK] + struct.pack("<I", 0x0000000D).ljust(BLOCK, b"\0"),
        "phase1b-irq.exe": _irq_exe(),
        "phase1c-dma.exe": _dma_exe(),
        "phase1d-poly.exe": _polygon_exe(),
        "phase1e-texture.exe": _texture_exe(),
        "phase1f-indexed.exe": _indexed_texture_exe(),
        "phase1g-composition.exe": _composition_exe(),
        "phase1h-projection.exe": projection_exe(),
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
