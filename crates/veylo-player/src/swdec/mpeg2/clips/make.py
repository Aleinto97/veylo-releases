#!/usr/bin/env python3
"""Makes the clips of the MPEG-2 tests (../tests.rs) again: `make.py` in this folder, with an ffmpeg.

No free encoder writes pictures that are fields, nor motions from both fields for one block, nor most of
what else television has. So most of these are written here, macroblock by macroblock, each of a kind drawn by
lot: what is to be seen on them makes no sense, and every decoder has to agree on it all the same (but for how
it rounds the transform). The codes are read out of ../tables.rs.
"""
import random, re, subprocess

TABLES = open('../tables.rs').read()
def table(name):
    body = re.search(r'const %s: .*? = \[(.*?)\];' % name, TABLES, re.S)[1]
    return [tuple(int(v) for v in re.findall(r'-?\d+', line)) for line in re.findall(r'\(([^)]*)\)', body)]
def code(name): return {value[0] if len(value) == 1 else tuple(value): (bits, c) for bits, c, *value in table(name)}
STEPS, PATTERNS, MOTIONS = code('STEPS'), code('PATTERNS'), code('MOTIONS')
KINDS = {k: code('KINDS_' + k) for k in 'IPB'}
SIZES = [code('SIZES_OF_LUMA'), code('SIZES_OF_CHROMA')]
RUNS = [code('RUNS_0'), code('RUNS_1')]
ORDER = re.search(r'const ORDER: .*? = \[(.*?)\];', TABLES, re.S)[1]
ORDER = [int(v) for v in re.findall(r'\d+', ORDER)]

class Bits:
    def __init__(self): self.all = []
    def put(self, n, v):
        assert 0 <= v < 1 << n, (n, v)
        self.all += [v >> i & 1 for i in range(n - 1, -1, -1)]
    def code(self, c): self.put(*c)
    def start(self, code):
        self.all += [0] * (-len(self.all) % 8)
        self.put(32, 0x100 | code)
    def bytes(self):
        self.all += [0] * (-len(self.all) % 8)
        return bytes(sum(b << 7 - i for i, b in enumerate(self.all[at:at + 8])) for at in range(0, len(self.all), 8))

class Stream:
    """`size` in macroblocks; `chroma`: 1 for 4:2:0, 2 for 4:2:2, 3 for 4:4:4."""
    def __init__(self, seed, size, chroma, progressive=False):
        self.lot, self.out = random.Random(seed), Bits()
        self.wide, self.high, self.chroma, self.progressive = *size, chroma, progressive
        self.blocks = [6, 8, 12][chroma - 1]
    def yes(self, odds): return self.lot.random() < odds
    def any(self, *of): return self.lot.choice(of)

    def weights(self):
        """Weights of their own, for a while."""
        out = self.out
        for most in (60, 40):
            out.put(1, own := int(self.yes(.7)))
            if own:
                for i in range(64): out.put(8, 8 if i == 0 and most == 60 else self.lot.randint(8, most))
    def sequence(self):
        out = self.out
        out.start(0xB3)
        out.put(12, self.wide * 16 - 6); out.put(12, self.high * 16 - 10)
        out.put(4, 2); out.put(4, 3); out.put(18, 5000); out.put(1, 1); out.put(10, 112); out.put(1, 0)
        self.weights()
        out.start(0xB5)
        out.put(4, 1); out.put(8, 0x48 if self.chroma == 1 else 0x85); out.put(1, self.progressive); out.put(2, self.chroma)
        out.put(4, 0); out.put(12, 0); out.put(1, 1); out.put(8, 0); out.put(1, 0); out.put(7, 0)
    def group(self, first):
        """(The first pictures of the others are made from what is before the group, too.)"""
        self.out.start(0xB8); self.out.put(25, 1 << 12); self.out.put(1, int(first)); self.out.put(1, 0)

    def picture(self, kind, number, lines):
        """`lines`: 1 for the upper field, 2 for the lower one, 3 for all."""
        out, lot = self.out, self.lot
        out.start(0)
        out.put(10, number); out.put(3, 'IPB'.index(kind) + 1); out.put(16, 0xFFFF)
        if kind in 'PB': out.put(4, 7)
        if kind == 'B': out.put(4, 7)
        out.put(1, 0)
        self.kind, self.lines = kind, lines
        self.reach = [[lot.randint(2, 3), lot.randint(2, 3)] if s < 'IPB'.index(kind) or s == 0 and kind == 'I' else [15, 15] for s in range(2)]
        self.finer, self.upper_first = lot.randint(0, 3), int(lines == 3 and self.yes(.5))
        self.frames = int(self.progressive or lines == 3 and self.yes(.2))
        self.spare, self.scaled, self.codes, self.order = (int(self.yes(.5)) for _ in range(4))
        out.start(0xB5)
        out.put(4, 8)
        for s in range(2):
            for t in range(2): out.put(4, self.reach[s][t])
        out.put(2, self.finer); out.put(2, lines); out.put(1, self.upper_first); out.put(1, self.frames)
        out.put(1, self.spare); out.put(1, self.scaled); out.put(1, self.codes); out.put(1, self.order)
        out.put(1, 0); out.put(1, int(self.progressive and self.chroma == 1)); out.put(1, int(self.progressive)); out.put(1, 0)
        if self.yes(.4):
            out.start(0xB5); out.put(4, 3)
            self.weights()
            for _ in range(2):
                own = int(self.chroma > 1 and self.yes(.5)); out.put(1, own)
                if own:
                    for i in range(64): out.put(8, 8 if i == 0 else lot.randint(8, 50))
        rows = self.high if lines == 3 else self.high // 2
        for row in range(rows):
            x = 0
            while x < self.wide:
                long = lot.randint(1, self.wide - x) if self.yes(.4) else self.wide - x
                self.slice(row, x, x + long); x += long

    def slice(self, row, first, end):
        out, lot = self.out, self.lot
        out.start(row + 1)
        self.quantiser(); out.put(1, 0)
        self.before = [128 << self.finer] * 3
        self.last = [[[0, 0], [0, 0]], [[0, 0], [0, 0]]]
        self.sides = None
        x, step = first, first + 1
        while x < end:
            # Nothing is said of some: not of the first one and not of the last.
            if first < x < end - 1 and self.kind != 'I' and not self.from_first and self.sides != 'own' and self.yes(.2) and self.skips(x, row):
                x += 1; step += 1
                continue
            while step > 33: out.code(STEPS[0]); step -= 33
            out.code(STEPS[step]); step = 1
            self.macroblock(x, row); x += 1
    def skips(self, x, row):
        self.before = [128 << self.finer] * 3
        if self.kind == 'P':
            self.last = [[[0, 0], [0, 0]], [[0, 0], [0, 0]]]
            return True
        # (By the last motions, which must not lead out of the picture from here.)
        return all(self.inside(self.last[0][s], x, row * 16, 16, self.lines != 3) for s in range(2) if self.sides >> s & 1)
    def quantiser(self): self.out.put(5, self.lot.randint(1, 12 if self.scaled else 6))

    def inside(self, far, x, y, high, field):
        lines = self.high * 16 // (2 if field else 1)
        return (0 <= x * 32 + far[0] <= (self.wide - 1) * 32 and 0 <= y * 2 + far[1] <= (lines - high) * 2)
    def far(self, x, y, high, field, s, half):
        """A motion that stays in the picture, and within its reach; `half` of it, for the lines of a field."""
        reach = [16 << self.reach[s][t] - 1 for t in range(2)]
        if half: reach[1] //= 2
        while True:
            most = self.any(3, 12, 60)
            far = [max(-r, min(r - 1, self.lot.randint(-most, most))) for r in reach]
            if self.inside(far, x, y, high, field): return far
    def motion(self, far, r, s, down):
        """Writes one, as what it is more than the last one."""
        for t in range(2):
            more, last = self.reach[s][t] - 1, self.last[r][s][t]
            if down and t: last >>= 1
            half, v = 16 << more, far[t] - last
            v = (v + half) % (2 * half) - half
            size = (abs(v) - 1 >> more) + 1 if v else 0
            self.out.code(MOTIONS[size if v >= 0 else -size])
            if v and more: self.out.put(more, (abs(v) - 1) & (1 << more) - 1)
            self.last[r][s][t] = far[t] * 2 if down and t else far[t]
            if self.off is not None: self.out.code({0: (1, 0), 1: (2, 2), -1: (2, 3)}[self.off[t]])
    def field(self):
        """Which one something is taken from. (Of the frame before there is none for the second field of the first.)"""
        return 2 - self.lines if self.from_first else self.any(0, 1)
    def motions(self, how, x, row, s):
        out, frame, self.off = self.out, self.lines == 3, None
        if how == 'both':
            # (All that come of it stay in the picture, too: so it lies well inside.)
            self.off = [self.any(-1, 0, 1), self.any(-1, 0, 1)]
            self.motion(self.both, 0, s, frame)
        elif how == 'halves':
            for r in range(2):
                out.put(1, self.field())
                y = row * 8 if frame else row * 16 + r * 8
                self.motion(self.far(x, y, 8, True, s, frame), r, s, frame)
            return
        else:
            if not frame: out.put(1, self.field())
            self.motion(self.far(x, row * 16, 16, not frame, s, False), 0, s, False)
        self.last[1][s] = list(self.last[0][s])

    def macroblock(self, x, row):
        out, lot, frame = self.out, self.lot, self.lines == 3
        # As the kinds have it: a quantiser, motions forward and backward, a pattern, by itself.
        kinds = [k for k in KINDS[self.kind] if self.kind == 'I' or not k & 16 or self.yes(.3)]
        while True:
            kind = lot.choice(kinds)
            new, sides, pattern, own = kind & 1, kind >> 1 & 3, kind >> 3 & 1, kind >> 4 & 1
            # (The second field of a picture that needs no other is made from the first one alone.)
            if self.from_first and not own and not sides: continue
            break
        out.code(KINDS[self.kind][kind])
        how = 'whole'
        if sides and not (frame and self.frames):
            hows = ['whole', 'halves']
            if self.kind == 'P' and self.near and not self.from_first and self.well_inside(x, row): hows.append('both')
            how = lot.choice(hows)
            out.put(2, {'both': 3, 'halves': 1 if frame else 2, 'whole': 2 if frame else 1}[how])
        if frame and not self.frames and (own or pattern): out.put(1, self.any(0, 1))
        if new: self.quantiser()
        for s in range(2):
            if sides >> s & 1: self.motions(how, x, row, s)
            elif own and self.spare and s == 0: self.motions('whole', x, row, 0)
        if own and self.spare: out.put(1, 1)
        elif own: self.last = [[[0, 0], [0, 0]], [[0, 0], [0, 0]]]
        elif not sides: self.last = [[[0, 0], [0, 0]], [[0, 0], [0, 0]]]
        self.sides = 'own' if own else sides
        these = (1 << self.blocks) - 1
        if pattern:
            these = lot.randint(1, these)
            if self.chroma == 1 and these == 0: these = 1
            out.code(PATTERNS[these >> self.blocks - 6]); out.put(self.blocks - 6, these & (1 << self.blocks - 6) - 1)
        elif not own: these = 0
        if not own: self.before = [128 << self.finer] * 3
        for i in range(self.blocks):
            if these >> self.blocks - 1 - i & 1: self.block(0 if i < 4 else 1 + i % 2, own)
    def well_inside(self, x, row):
        y, lines = row * (8 if self.lines == 3 else 16), self.high * 8
        high = 8 if self.lines == 3 else 16
        self.both = [self.lot.randint(-6, 6), self.lot.randint(-4, 4)]
        return 0 < x < self.wide - 1 and all(0 <= 2 * y + f <= 2 * (lines - high) for f in (-10, 10))

    def block(self, c, own):
        out, lot = self.out, self.lot
        runs, at = RUNS[self.codes if own else 0], 0
        if own:
            top = (256 << self.finer) - 1
            new = max(0, min(top, self.before[c] + lot.randint(-24, 24) * (1 << self.finer)))
            v = new - self.before[c]; self.before[c] = new
            size = abs(v).bit_length()
            out.code(SIZES[c > 0][size])
            if size: out.put(size, v if v > 0 else v + (1 << size) - 1)
            at = 1
        many = self.any(0, 1, 2, 3, 6, 12) if own else self.any(1, 2, 3, 6)
        for i in range(many):
            zeros = self.any(0, 0, 0, 1, 1, 2, 3, 5, 9, 20)
            if at + zeros > 63: break
            v = self.any(1, 1, 1, 2, 3, 5, 9) * self.any(-1, 1)
            if at == 0 and i == 0 and (zeros, abs(v)) == (0, 1): out.put(2, 2 | (v < 0))
            elif (zeros, abs(v)) in runs and self.yes(.95): out.code(runs[zeros, abs(v)]); out.put(1, int(v < 0))
            else: out.code(runs[65, 0]); out.put(6, zeros); out.put(12, v & 4095)
            at += zeros + 1
        out.code(runs[64, 0])

    def film(self, pictures):
        """`pictures`: such as `I12`, a kind and which lines: a field after the other, or `P3`, a whole frame."""
        self.near = True
        for i, (kinds, number) in enumerate(pictures):
            if kinds[0] == 'I': self.sequence(); self.group(i == 0)
            kinds = re.findall(r'[IPB]\d', kinds)
            for k, one in enumerate(kinds):
                # (There must be none in between where a block is made from both fields.)
                self.near = not any(p[0][0] == 'B' for p in pictures[i + 1:i + 2]) or k == 1
                self.from_first = k == 1 and kinds[0][0] == 'I'
                self.picture(one[0], number, int(one[1]))
        self.out.start(0xB7)
        return self.out.bytes()

def ffmpeg(*args, data=None):
    return subprocess.run(['ffmpeg', '-hide_banner', '-loglevel', 'error', '-y', *args], input=data, check=True)
def kept(name, data): ffmpeg('-fflags', '+genpts', '-f', 'mpegvideo', '-i', '-', '-c', 'copy', '-fflags', '+bitexact', name + '.mkv', data=data)
def encoded(name, codec, pictures, size, *params):
    ffmpeg('-f', 'lavfi', '-i', f'testsrc2=size={size}:rate=25,noise=alls=12:allf=t', '-frames:v', str(pictures), '-c:v', codec, '-threads', '1', '-g', '9',
           '-fflags', '+bitexact', '-flags', '+bitexact' + (params[0] if params else ''), *params[1:], name + '.mkv')

WHOLE = [('I3', 0), ('P3', 1), ('P3', 2), ('P3', 5), ('B3', 3), ('B3', 4), ('P3', 8), ('B3', 6), ('B3', 7)]
# (Pictures of two fields among them, either one first.)
MIXED = [('I1P2', 0), ('P2P1', 1), ('P1P2', 2), ('P3', 5), ('B1B2', 3), ('B2B1', 4), ('I2I1', 8), ('B3', 6), ('B1B2', 7), ('P1P2', 9), ('P3', 10)]
kept('frames', Stream(1, (5, 6), 1).film(WHOLE))
kept('fields', Stream(2, (5, 8), 1).film(MIXED))
kept('half', Stream(3, (4, 6), 2).film(MIXED))
kept('full', Stream(4, (4, 4), 3).film(MIXED))
encoded('film', 'mpeg2video', 11, '98x70', '+ildct+ilme', '-b:v', '200k', '-qmin', '4', '-bf', '2', '-alternate_scan', '1', '-pix_fmt', 'yuv420p')
encoded('old', 'mpeg1video', 11, '90x66', '', '-b:v', '200k', '-qmin', '4', '-bf', '2', '-pix_fmt', 'yuv420p')
