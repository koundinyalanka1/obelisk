"""Phase 1H: BIOS-independent MIPS program. Only the guest projects the mesh."""

from ps1_fixtures import (
    BEQ, BNE, BLOCK, BSS, ENTRY, GP, T0, T1, T2, T3, ZERO,
    GPU_IDLE, GPU_READABLE, _addiu, _area, _gp0_stream, _gpu_wait, _i, _image, _li, _lw,
    _mfc0, _mtc0, _r, _sw, _xy,
)


def _halfwords(low, high):
    return (low & 0xFFFF) | ((high & 0xFFFF) << 16)


def _cop2(transfer, gpr, reg):
    return _i(0x12, transfer, gpr, reg << 11)


def _swc2(reg, offset, base):
    return _i(0x3A, base, reg, offset)


def projection_exe():
    # Three model-space positions per face, then RGBC and UVs. No SXY,
    # depths, bucket indices or links are supplied in the executable.
    page = 0x115  # direct RGB555 at (320,256)
    faces = (
        (((640, -32, -24), (512, 16, -16), (256, -80, -128)), 0x2440C080, (0, 0x10, 0x1000)),
        (((256, 80, 16), (640, 8, -36), (-256, 304, 64)), 0x24802040, (0, 0x10, 0x1000)),
        (((-256, -208, 96), (256, 16, 32), (512, -64, -64)), 0x24E040C0, (0, 0x1000, 0x10)),
    )
    mesh = []
    for vertices, rgbc, (uv0, uv1, uv2) in faces:
        for x, y, z in vertices:
            mesh.extend((_halfwords(x, y), z & 0xFFFF))
        mesh.extend((rgbc, uv0, (page << 16) | uv1, uv2))

    def texel(u, v):
        if v == 0 and u < 2:
            return u << 15  # transparent, then drawable black
        return (4 + u) | ((5 + v) << 5) | ((3 + (u + 2 * v) % 16) << 10) | (((u ^ v) & 1) << 15)

    x, y, width, height = 48, 36, 48, 28
    setup = [
        _area(0xE3, 0, 0), _area(0xE4, 255, 239), 0xE1000400, 0xE2000000, 0xE6000000,
        0x02603828, _xy(x, y), _xy(width, height),
        0xA0000000, _xy(320, 256), _xy(16, 16),
        *(_halfwords(texel(u, v), texel(u + 1, v)) for v in range(16) for u in range(0, 16, 2)),
    ]

    signature, beat, boot_gpu, otc_chcr, link_chcr, link_madr = range(0, 0x18, 4)
    draw_gpu, read_gpu, read_chcr, read_madr, read_bcr, idle_gpu = range(0x18, 0x30, 4)
    gate, enabled_sr, boot_sr, logs, log_stride = 0x30, 0x34, 0x38, 0x40, 0x50
    ot, ot_words, packets, readback = 0x140, 8, 0x180, 0x200
    read_bytes = width * height * 2
    ram = BSS & 0xFFFFFF
    head = ram + ot + 4 * (ot_words - 1)
    dma2, dma6, dpcr, gp0, gp1 = 0xA0, 0xE0, 0xF0, 0x810, 0x814
    io, heartbeat, model, record, packet, buckets, model_end = range(16, 23)
    winding, depth, bucket = 12, 13, 14
    words = list(_li(io, 0x1F801000))
    labels, branches = {}, []

    def label(name):
        if name in labels:
            raise ValueError(f"duplicate MIPS label: {name}")
        labels[name] = len(words)

    def branch(op, rs, rt, target, delay_slot=0):
        branches.append((len(words), op, rs, rt, target))
        words.extend((0, delay_slot))

    def put(base, offset, word):
        words.extend((*_li(T0, word), _sw(T0, offset, base)))

    def capture(port, dest):
        words.extend((_lw(T0, port, io), 0, _sw(T0, dest, GP)))

    def transfer(channel, address, bcr, chcr, dest):
        put(io, channel, address)
        if bcr is not None:
            put(io, channel + 4, bcr)
        put(io, channel + 8, chcr)
        words.extend((*_li(T1, 0x11000000), _addiu(T2, ZERO, 1024)))
        poll, done = f"poll DMA {dest}", f"finished DMA {dest}"
        label(poll)
        words.extend((_lw(T0, channel + 8, io), 0, _r(0x24, T0, T1, T3)))
        branch(BEQ, T3, ZERO, done, _addiu(T2, T2, -1))
        branch(BNE, T2, ZERO, poll)
        words.append(0x0000000D)  # BREAK instead of spinning on a bad DMA
        label(done)
        words.append(_sw(T0, dest, GP))

    capture(gp1, boot_gpu)
    words.extend((_mfc0(T0, 12), 0, _sw(T0, boot_sr, GP), *_li(T1, 1 << 30),
                  _r(0x25, T0, T1, T0), _mtc0(T0, 12), 0, 0,
                  _mfc0(T0, 12), 0, _sw(T0, enabled_sr, GP)))
    # R*V+T = (y+16, -z-32, 768-x). Powers of two in SZ make the GTE's
    # reciprocal exact at H=64. DQB deliberately clips only IR0 (FLAG.12).
    # L maps the normal (1024,2048,4096) to (2048,4096,1024). BK + the
    # color matrix halves green then adds 1024: RGB multipliers 1/2,3/4,1/4.
    controls = {
        0: 0x10000000, 1: 0, 2: 0xF0000000, 3: 0x0000F000, 4: 0,
        5: 16, 6: -32, 7: 768,
        8: 0x10000000, 9: 0, 10: 0x10000000, 11: 0x00001000, 12: 0,
        13: 0, 14: 1024, 15: 0,
        16: 4096, 17: 0, 18: 2048, 19: 0, 20: 4096,
        24: 64 << 16, 25: 48 << 16, 26: 64, 27: 0, 28: 4097 << 12, 29: 16,
    }
    for reg, value in controls.items():
        words.extend((*_li(T0, value), _cop2(6, T0, reg)))  # CTC2
    # Prime known tails so even the first FIFO shift is observable.
    for reg, value in ((19, 0x1357), (21, 0xCE103254), (22, 0xDEC0AD75)):
        words.extend((*_li(T0, value), _cop2(4, T0, reg)))  # MTC2

    put(io, dpcr, 0x0F654B21)
    put(io, gp1, 0x03000000)
    put(GP, ot - 4, 0x4F544C4F)
    put(GP, ot + ot_words * 4, 0x4F544849)
    words.extend(_li(T0, 0xA55A5AA5))
    words.extend(_sw(T0, ot + i * 4, GP) for i in range(ot_words))
    put(GP, readback - 4, 0x51A7C0DE)
    put(GP, readback + read_bytes, 0xC0DECAFE)
    words.extend((*_li(T0, 0xDEAD0BAD), _addiu(T1, GP, readback), _addiu(T2, T1, read_bytes)))
    label("poison readback")
    words.extend((_sw(T0, 0, T1), _addiu(T1, T1, 4)))
    branch(BNE, T1, T2, "poison readback")
    transfer(dma6, head, ot_words, 0x11000002, otc_chcr)
    put(GP, signature, 0x31485244)  # 1HRD: frontend can inspect the unlinked OTC
    words.extend((_addiu(heartbeat, ZERO, 0), *_li(T2, 1 << 18)))
    label("wait for frontend")
    words.extend((_lw(T0, gate, GP), _addiu(heartbeat, heartbeat, 1)))
    branch(BNE, T0, ZERO, "draw", _sw(heartbeat, beat, GP))
    words.append(_addiu(T2, T2, -1))
    branch(BNE, T2, ZERO, "wait for frontend")
    words.append(0x0000000D)

    label("draw")
    data_start = ENTRY + BLOCK
    setup_start = data_start + 4 * len(mesh)
    words.extend(_gp0_stream(io, setup_start, len(setup)))
    words.extend((*_li(model, data_start), *_li(model_end, setup_start), _addiu(record, GP, logs),
                  *_li(packet, ram + packets), *_li(buckets, ram + ot)))
    label("face")
    words.extend(_i(0x32, model, reg, reg * 4) for reg in range(6))  # LWC2 V0,V1,V2
    words.extend((0, 0, 0x4A280030))  # RTPT sf=1,lm=0
    for i in range(3):
        words.extend((_lw(T0, 28 + i * 4, model), _swc2(12 + i, 4 * i, record),
                      _sw(T0, 12 + i * 8, packet), _swc2(12 + i, 8 + i * 8, packet)))
    words.extend(_swc2(16 + i, 0x0C + i * 4, record) for i in range(4))
    words.extend((
        _cop2(2, T0, 31), _swc2(8, 0x40, record), _sw(T0, 0x1C, record), _swc2(27, 0x4C, record),
        0x4B400006, _cop2(0, winding, 24), _cop2(2, T0, 31),  # NCLIP; MFC2 MAC0, CFC2 FLAG
        _sw(winding, 0x20, record), _sw(T0, 0x24, record),
        0x4B58002D, _cop2(0, depth, 7), _swc2(24, 0x2C, record),  # AVSZ3; MFC2 OTZ
        _sw(depth, 0x28, record), _cop2(2, T0, 31), 0, _sw(T0, 0x30, record),
        *_li(T0, _halfwords(1024, 2048)), _cop2(4, T0, 0), _addiu(T0, ZERO, 4096), _cop2(4, T0, 1),
        _i(0x32, model, 6, 24), 0, 0, 0x4B08041B,  # LWC2 RGBC; NCCS sf=1,lm=1
        _swc2(22, 4, packet), _swc2(22, 0x34, record),  # RGB2's CODE is the 24h GP0 opcode
        _cop2(2, T0, 31), _swc2(20, 0x44, record), _sw(T0, 0x38, record), _swc2(21, 0x48, record),
    ))
    branch(0x06, winding, ZERO, "next face", _i(0x0B, depth, T0, ot_words))  # BLEZ; SLTIU
    branch(BNE, T0, ZERO, "insert")
    words.append(0x0000000D)  # out-of-range OTZ must not corrupt RAM
    label("insert")
    words.extend((
        _r(0, ZERO, depth, bucket, 2), _r(0x21, buckets, bucket, bucket),
        _lw(T0, 0, bucket), _i(0x0F, ZERO, T1, 7 << 8), _r(0x25, T0, T1, T0),
        _sw(T0, 0, packet), _sw(packet, 0, bucket), _sw(bucket, 0x3C, record),
    ))
    label("next face")
    words.extend((_addiu(model, model, 40), _addiu(record, record, log_stride)))
    branch(BNE, model, model_end, "face", _addiu(packet, packet, 32))

    put(io, gp1, 0x04000001)
    transfer(dma2, head, None, 0x01000401, link_chcr)
    capture(dma2, link_madr)
    words.extend(_gpu_wait(io, GPU_IDLE))  # DrawSync: the list is drawn
    capture(gp1, draw_gpu)
    for word in (0xC0000000, _xy(x, y), _xy(width, height)):
        put(io, gp0, word)
    put(io, gp1, 0x04000003)
    words.extend(_gpu_wait(io, GPU_READABLE))
    capture(gp1, read_gpu)
    transfer(dma2, ram + readback, (height << 16) | (width // 2), 0x01000200, read_chcr)
    capture(dma2, read_madr)
    capture(dma2 + 4, read_bcr)
    capture(gp1, idle_gpu)
    put(GP, signature, 0x3148C0DE)
    label("heartbeat")
    words.append(_addiu(heartbeat, heartbeat, 1))
    branch(BEQ, ZERO, ZERO, "heartbeat", _sw(heartbeat, beat, GP))

    for pc, op, rs, rt, target in branches:
        delta = labels[target] - (pc + 1)
        if not -32768 <= delta <= 32767:
            raise ValueError(f"MIPS branch out of range: {target}")
        words[pc] = _i(op, rs, rt, delta)
    if len(words) * 4 > BLOCK:
        raise ValueError("PS1 projection fixture code overlaps model-space vertices")
    words.extend([0] * (BLOCK // 4 - len(words)))
    return _image(words + mesh + setup, blocks=2, bss_size=readback + read_bytes + 4)
