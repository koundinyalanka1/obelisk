"""Compare an external ps2autotests checkout with PS2 debug probe output.

Requires genisoimage, an installed PS2SDK for the IRX launcher and a local
firmware dump. All boot media and states stay in a temporary directory.
"""

import argparse
import difflib
import os
from pathlib import Path
import re
import struct
import subprocess
import tempfile


# IOP modules need an EE program to load them from the disc.
LAUNCHER = r"""
#include <kernel.h>
#include <sifrpc.h>
#include <loadfile.h>

int main(void) {
    SifInitRpc(0);
    if (SifLoadFileInit() < 0)
        return 1;
    if (SifLoadModule("cdrom0:\\TEST.IRX;1", 0, NULL) < 0)
        return 2;
    SleepThread();
    return 0;
}
"""
MAKEFILE = """EE_BIN = module.elf
EE_OBJS = main.o
all: $(EE_BIN)
include $(PS2SDK)/samples/Makefile.pref
include $(PS2SDK)/samples/Makefile.eeglobal
"""


def launcher(work):
    (work / 'main.c').write_text(LAUNCHER)
    (work / 'Makefile').write_text(MAKEFILE)
    subprocess.run(['make'], cwd=work, check=True)
    subprocess.run(['mips64r5900el-ps2-elf-strip', '-s', 'module.elf'], cwd=work, check=True)
    return (work / 'module.elf').read_bytes()


def ioman_write(state):
    # Find export 8 of the IOMAN library in the booted firmware.
    data = state.read_bytes()
    exports = set()
    for name in re.finditer(b'ioman\0\0\0', data):
        start = name.start() - 12
        if start >= 0 and start + 52 <= len(data):
            words = struct.unpack_from('<13I', data, start)
            if words[0] < 0x200000 and words[2] >> 8 == 1 and 0 < words[12] < 0x200000:
                exports.add(words[12])
    if len(exports) != 1:
        raise ValueError('Could not identify the IOP write export at the chosen field')
    return hex(exports.pop())


def probe(args, disc, end, **settings):
    env = {k: v for k, v in os.environ.items() if not k.startswith('OBELISK_PS2_')}
    env.update({'OBELISK_PS2_' + key: str(value) for key, value in settings.items()})
    proc = subprocess.run([args.probe, args.bios, disc, str(end), '-'], capture_output=True,
                          env=env, timeout=args.timeout)
    if proc.returncode:
        raise RuntimeError(ascii(proc.stdout[-250:]) + ascii(proc.stderr[-250:]))
    return proc.stderr.replace(b'\r\n', b'\n')


def test_output(trace):
    data = b''.join(bytes.fromhex(line.decode('ascii')) for line in
                    re.findall(rb'^ps2-tty ([0-9a-f]+)$', trace, re.M)).replace(b'\r\n', b'\n')
    start = data.find(b'-- TEST BEGIN')
    marker = b'-- TEST END\n'
    end = data.find(marker, max(0, start))
    if start < 0 or end < 0:
        return None
    return data[start:end + len(marker)]


def compare(args, work, tests):
    loader = launcher(work) if any(t.suffix == '.irx' for t in tests) else b''
    root = work / 'disc'
    root.mkdir()
    (root / 'SYSTEM.CNF').write_bytes(
        b'BOOT2 = cdrom0:\\SLUS_000.00;1\r\nVER = 1.00\r\nVMODE = NTSC\r\n')
    disc = work / 'test.iso'
    state = work / 'boot.state'
    # Give all tests identical directory entries and file extents. The two
    # placeholders must still be unread at the chosen restart point.
    slots = []
    for name, suffix, minimum in [('SLUS_000.00', '.elf', max(len(loader), 288 * 1024)),
                                  ('TEST.IRX', '.irx', 96 * 1024)]:
        size = max([minimum] + [t.stat().st_size for t in tests if t.suffix == suffix])
        header = (loader or tests[0].read_bytes()) if suffix == '.elf' else b''
        data = header + os.urandom(size - len(header))
        slots.append(data)
        (root / name).write_bytes(data)
    subprocess.run(['genisoimage', '-quiet', '-iso-level', '2', '-sysid', 'PLAYSTATION',
                    '-V', 'AUTOTESTS', '-o', disc, root], check=True)
    base = disc.read_bytes()
    spans = [(base.index(blob), len(blob)) for blob in slots]
    # Media identification validates the ELF header before the guest runs.
    header = probe(args, disc, 1, MEDIA_READS=1)
    trace = probe(args, disc, args.start + 1, SAVE=f'{args.start}:{state}', MEDIA_READS=1)
    reads = re.findall(rb'^media-read (\d+) (\d+)$', trace, re.M)
    if not reads:
        raise ValueError('No read trace. Build the probe with reference,ps2-debug')
    if not trace.startswith(header):
        raise ValueError('Media identification changed between invocations')
    for offset, size in re.findall(rb'^media-read (\d+) (\d+)$', trace[len(header):], re.M):
        if any(int(offset) < at + length and int(offset) + int(size) > at for at, length in spans):
            raise ValueError(f'Firmware read {offset} ({size} bytes) inside {spans}. Choose an earlier --start')
    bp = ioman_write(state) if loader else None
    passed = 0
    for test in tests:
        label = test.relative_to(args.suite / 'tests').with_suffix('')
        data = test.read_bytes()
        payloads = (loader, data) if test.suffix == '.irx' else (data, b'')
        image = bytearray(base)
        for (at, size), payload in zip(spans, payloads):
            image[at:at + size] = payload.ljust(size, b'\0')
        disc.write_bytes(image)
        settings = dict(IOP_TTY=1, IOPBP=bp) if test.suffix == '.irx' else dict(TTY=1)
        if not args.cold:
            settings['LOAD'] = f'{args.start}:{state}'
        expected = test.with_suffix('.expected').read_bytes().replace(b'\r\n', b'\n')
        try:
            output = test_output(probe(args, disc, args.end, **settings))
        except (RuntimeError, subprocess.TimeoutExpired) as error:
            print('ERROR', label, error, flush=True)
            continue
        if output == expected:
            passed += 1
            print('PASS', label, flush=True)
        elif output is None:
            print('INCOMPLETE', label, flush=True)
        else:
            print('DIFF', label, flush=True)
            if args.diff:
                for line in difflib.diff_bytes(difflib.unified_diff, expected.splitlines(),
                                              output.splitlines(), n=1, lineterm=b''):
                    print(ascii(line))
    print(f'{passed}/{len(tests)} matched')
    return int(passed != len(tests))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ('probe', 'bios', 'suite'):
        parser.add_argument('--' + arg, type=Path, required=True)
    parser.add_argument('--start', type=int, default=635, help='resume before executable reads')
    parser.add_argument('--end', type=int, default=690, help='exclusive last field')
    parser.add_argument('--timeout', type=int, default=600, help='seconds per invocation')
    parser.add_argument('--cold', action='store_true', help='boot every test from power-on')
    parser.add_argument('--diff', action='store_true', help='show escaped output differences')
    parser.add_argument('--filter', help='substring of test path')
    args = parser.parse_args()
    if not 0 < args.start < args.end:
        parser.error('expected 0 < start < end')
    paths = sorted((args.suite / 'tests').rglob('*'))
    tests = [p for p in paths if p.suffix in {'.elf', '.irx'}
             and (not args.filter or args.filter in str(p.relative_to(args.suite / 'tests')))]
    if not tests:
        parser.error('no tests found')
    with tempfile.TemporaryDirectory() as tmp:
        return compare(args, Path(tmp), tests)


if __name__ == '__main__':
    raise SystemExit(main())
