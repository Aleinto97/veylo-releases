#!/usr/bin/env python3
"""Makes the clips of the MPEG-4 tests (../tests.rs) again: `make.py` in this folder, with an ffmpeg.

No free encoder has all of it, and none mixes it. So most of these are written here, macroblock by macroblock,
each of a kind drawn by lot: what is to be seen on them makes no sense, and every decoder has to agree on it
all the same (but for how it rounds the transform). The codes are read out of ../tables.rs.
"""
import random, re, subprocess, sys

TABLES = open(re.sub(r'[^/]*$', '', __file__) + '../tables.rs').read()
def table(name):
    body = re.search(r'const %s: .*? = \[(.*?)\];\n' % name, TABLES, re.S)[1]
    return [tuple(int(v) for v in re.findall(r'\d+', line)) for line in re.findall(r'\((.*?)\)', body)]
def code(name): return {value[0]: (bits, c) for bits, c, *value in table(name)}
KINDS = [code('KINDS_I'), code('KINDS_P')]
PATTERNS, MOTIONS = code('PATTERNS'), code('MOTIONS')
def runs(name): return [{(v[0 + 2 * k] // 64, v[0 + 2 * k] % 64, v[1 + 2 * k]): (bits, c) for bits, c, *v in table(name)} for k in range(2)]
RUNS, RUNS_BACK = runs('RUNS'), runs('RUNS_BACK')
FARTHEST = [{key[:2]: max(k[2] for k in runs if k[:2] == key[:2]) for key in runs} for runs in RUNS]
LONGEST = [{(key[0], key[2]): max(k[1] for k in runs if (k[0], k[2]) == (key[0], key[2])) for key in runs} for runs in RUNS]
ESCAPE = (7, 3)
def scale(luma, q):
    if q < 5: return 8
    if luma: return 2 * q if q < 9 else q + 8 if q < 25 else 2 * q - 16
    return (q + 13) // 2 if q < 25 else q - 6

class Bits:
    def __init__(self): self.all = []
    def put(self, n, v):
        assert 0 <= v < 1 << n, (n, v)
        self.all += [v >> i & 1 for i in range(n - 1, -1, -1)]
    def code(self, c): self.put(*c)
    def fill(self):
        """What is before every start code and every packet."""
        self.all += [0]; self.all += [1] * (-len(self.all) % 8)
    def start(self, code):
        if self.all: self.fill()
        self.put(32, 0x100 | code)
    def bytes(self):
        return bytes(sum(b << 7 - i for i, b in enumerate(self.all[at:at + 8])) for at in range(0, len(self.all), 8))

class Stream:
    """`size` in macroblocks. `has`: what the stream may have, by name; `odds` of others."""
    def __init__(self, seed, size, has=(), **odds):
        self.lot, self.out = random.Random(seed), Bits()
        self.wide, self.high, self.has, self.odds = *size, set(has), odds
        self.ticks = 25
    def yes(self, odds): return self.lot.random() < odds
    def any(self, *of): return self.lot.choice(of)

    def layer(self):
        out, lot, has = self.out, self.lot, self.has
        version = 5 if has & {'warped', 'quarters', 'named'} else 1
        self.version = version
        out.start(0xB0); out.put(8, 0xF5)
        out.start(0xB5); out.put(1, 1); out.put(4, version); out.put(3, 1); out.put(4, 1); out.put(1, 0)
        out.start(0x00); out.start(0x20)
        out.put(1, 0); out.put(8, 17); out.put(1, 1); out.put(4, version); out.put(3, 1); out.put(4, 1)
        out.put(1, 1); out.put(2, 1); out.put(1, 0); out.put(1, 0)
        out.put(2, 0); out.put(1, 1); out.put(16, self.ticks); out.put(1, 1); out.put(1, 0); out.put(1, 1)
        out.put(13, self.wide * 16); out.put(1, 1); out.put(13, self.high * 16); out.put(1, 1)
        out.put(1, 'fields' in has); out.put(1, 1)
        if version == 1: out.put(1, 0)
        else: out.put(2, 2 if 'warped' in has else 0)
        if 'warped' in has:
            self.points, self.fine = self.odds.get('points', 2), self.odds.get('fine', 3)
            out.put(6, self.points); out.put(2, self.fine); out.put(1, 0)
        out.put(1, 0)
        self.weighted = 'weights' in has
        out.put(1, self.weighted)
        if self.weighted:
            for _ in range(2):
                own = int(self.yes(.6)); out.put(1, own)
                if own:
                    many = self.any(3, 20, 64)
                    for i in range(many): out.put(8, 8 if i == 0 else lot.randint(8, 40))
                    if many < 64: out.put(8, 0)
        if version != 1: out.put(1, 'quarters' in has)
        # How hard its pictures are to decode: which of them say what of that, in as many bits.
        self.efforts = [0, 0, 0]
        out.put(1, 'efforts' not in has)
        if 'efforts' in has:
            out.put(2, 0)
            for group in ((0,) * 6, (0, 1, 1, 0), None, (0,) * 4, (1, 1, 2, 2, 1, 1), None):
                if group is None: out.put(1, 1); continue
                out.put(1, none := int(self.yes(.3)))
                for i, which in enumerate(group if not none else ()):
                    out.put(1, one := lot.randint(0, 1))
                    self.efforts[which] += one * (4 if len(group) == 4 and group[1] == 0 and i == 3 else 8)
        out.put(1, 'packets' not in has)
        out.put(1, 'apart' in has)
        if 'apart' in has: out.put(1, 'back' in has)
        if version != 1:
            out.put(1, 'named' in has)
            if 'named' in has: out.put(3, 0)
            out.put(1, 0)
        out.put(1, 0)
    def group(self, time):
        out = self.out
        out.start(0xB3); out.put(5, 0); out.put(6, 0); out.put(1, 1); out.put(6, time // self.ticks); out.put(2, 0)
        self.seconds = [time // self.ticks] * 2
    def name(self):
        out, long = self.out, min((self.ticks - 1).bit_length() + 3, 15)
        out.put(long, 5); out.put(1, one := int(self.yes(.5)))
        if one: out.put(long, 4)
        out.put(1, 1)

    def picture(self, kind, time):
        out, lot, has = self.out, self.lot, self.has
        out.start(0xB6)
        out.put(2, 'IPBS'.index(kind))
        second = time // self.ticks
        base = self.seconds[0] if kind == 'B' else self.seconds[1]
        for _ in range(second - base): out.put(1, 1)
        if kind != 'B': self.seconds = [self.seconds[1], second]
        out.put(1, 0); out.put(1, 1); out.put((self.ticks - 1).bit_length(), time % self.ticks); out.put(1, 1); out.put(1, 1)
        if 'named' in has: self.name()
        self.kind = kind
        if kind in 'PS': out.put(1, lot.randint(0, 1))
        for _ in range(sum(self.efforts[:{'I': 1, 'B': 3}.get(kind, 2)]) // 4): out.put(4, lot.randint(0, 15))
        self.alike = lot.randint(0, 7) if 'alike' in has and self.yes(.7) else 0
        out.put(3, self.alike)
        if 'fields' in has: out.put(1, lot.randint(0, 1)); out.put(1, int(self.yes(self.odds.get('upright', .3))))
        self.trail = []
        if kind == 'S':
            for i in range(self.points):
                self.trail.append([lot.randint(self.odds.get('low', -20), 20) if self.yes(.8) else 0 for _ in range(2)])
            self.trajectory()
        self.q = lot.randint(1, self.odds.get('q', 9))
        out.put(5, self.q)
        self.reach = [lot.randint(1, 2 if 'quarters' not in has else 3) for _ in range(2)]
        if kind != 'I': out.put(3, self.reach[0])
        if kind == 'B': out.put(3, self.reach[1])
        self.firsts, self.told = {}, []
        self.packet = 0
        if kind != 'B': self.same = [False] * (self.wide * self.high)
        at, all_ = 0, self.wide * self.high
        while at < all_:
            long = all_
            if 'packets' in has: long = lot.randint(1, self.any(3, 10, 30))
            end = min(all_, at + long)
            if at > 0: self.begin(at)
            self.packet += 1; self.first = at
            if 'apart' in has and kind != 'B': self.parts(at, end)
            else:
                for i in range(at, end): self.macroblock(i)
            at = end
    def trajectory(self):
        for two in self.trail:
            for v in two:
                size = abs(v).bit_length()
                self.out.put(*{0: (2, 0), 1: (3, 2), 2: (3, 3), 3: (3, 4), 4: (3, 5), 5: (3, 6), 6: (4, 14), 7: (5, 30)}[size])
                if size: self.out.put(size, v if v > 0 else v + (1 << size) - 1)
                self.out.put(1, 1)
    def begin(self, at):
        out, kind = self.out, self.kind
        out.fill()
        out.put({'I': 17, 'P': 16 + self.reach[0], 'S': 16 + self.reach[0], 'B': 16 + max(*self.reach, 2)}[kind], 1)
        out.put(max(1, (self.wide * self.high - 1).bit_length()), at)
        self.q = self.lot.randint(1, self.odds.get('q', 9)); out.put(5, self.q)
        again = int(self.yes(.3)); out.put(1, again)
        if again:
            out.put(1, 0); out.put(1, 1); out.put((self.ticks - 1).bit_length(), 0); out.put(1, 1); out.put(2, 'IPBS'.index(kind)); out.put(3, self.alike)
            if kind == 'S': self.trajectory()
            if kind != 'I': out.put(3, self.reach[0])
            if kind == 'B': out.put(3, self.reach[1])
        if 'named' in self.has: self.name()

    def motion(self, reach):
        """A step away from whatever is foreseen."""
        for _ in range(2):
            v = self.any(0, 0, 1, 2, 3, 5, 9, 14, 32) if self.yes(.8) else self.lot.randint(0, 32)
            self.out.code(MOTIONS[v])
            if v:
                self.out.put(1, self.lot.randint(0, 1))
                if reach > 1: self.out.put(reach - 1, self.lot.randint(0, (1 << reach - 1) - 1))
    def requantise(self):
        step = self.lot.randint(0, 3); self.out.put(2, step)
        self.q = max(1, min(31, self.q + (-1, -2, 1, 2)[step]))

    def kind_of(self, at):
        """What it is, and which blocks it has; `None` for one that nothing is told of."""
        lot = self.lot
        if self.kind != 'I' and self.yes(.15): return None
        kind = lot.choice((3, 3, 4)) if self.kind == 'I' else lot.choice((0, 0, 0, 1, 2, 2, 3, 4))
        return kind, lot.randint(0, 15) if self.yes(.7) else 0, lot.randint(0, 3) if self.yes(.6) else 0
    def macroblock(self, at):
        out, lot, has = self.out, self.lot, self.has
        if self.kind == 'B': return self.between(at)
        while self.yes(.03):
            if self.kind != 'I': out.put(1, 0)
            out.code(KINDS[self.kind != 'I'][255])
        one = self.kind_of(at)
        if one is None:
            out.put(1, 1); self.same[at] = self.kind == 'P'
            return
        kind, luma, chroma = one
        if self.kind != 'I': out.put(1, 0)
        out.code(KINDS[self.kind != 'I'][kind * 4 + chroma])
        warped = int(self.kind == 'S' and kind < 2 and self.yes(.6))
        if self.kind == 'S' and kind < 2: out.put(1, warped)
        own, before = kind > 2, self.q
        if own: out.put(1, foreseen := lot.randint(0, 1))
        out.code(PATTERNS[luma if own else 15 - luma])
        if kind in (1, 4): self.requantise()
        two = False
        if 'fields' in has:
            if own or luma or chroma: out.put(1, lot.randint(0, 1))
            if kind < 2 and not warped:
                out.put(1, two := lot.randint(0, 1))
                if two: out.put(2, lot.randint(0, 3))
        if not own and not warped:
            for _ in range(4 if kind == 2 else 2 if two else 1): self.motion(self.reach[0])
        self.blocks(at, own, luma << 2 | chroma, before)
    def blocks(self, at, own, these, before):
        for i in range(6):
            some = these >> 5 - i & 1
            if own:
                alike = before >= (32, 13, 15, 17, 19, 21, 23, 0)[self.alike]
                more = self.first_of(at, i) if some or not alike else self.as_foreseen(at, i)
                if not alike: self.size(i, more)
                if some: self.block(0, 0 if alike else 1, more if alike else None)
            elif some: self.block(1, 0)
    def around(self, at, i):
        """The first coefficients of the blocks on the left, above, and between them, as far as there are any."""
        x, y = at % self.wide, at // self.wide
        if i > 3: places = [(x - 1, y, i), (x - 1, y - 1, i), (x, y - 1, i)]
        else:
            u, v = 2 * x + i % 2, 2 * y + i // 2
            places = [(a // 2, b // 2, b % 2 * 2 + a % 2) for a, b in ((u - 1, v), (u - 1, v - 1), (u, v - 1))]
        out = []
        for a, b, k in places:
            packet, v = self.firsts.get((b * self.wide + a, k), (0, 0)) if a >= 0 and b >= 0 else (0, 0)
            out.append(v if packet == self.packet else 1024)
        return out
    def foreseen(self, at, i):
        a, b, c = self.around(at, i)
        s = scale(i < 4, self.q)
        return ((c if abs(a - b) < abs(b - c) else a) + s // 2) // s
    def as_foreseen(self, at, i):
        s = scale(i < 4, self.q)
        self.firsts[at, i] = (self.packet, min(2047, self.foreseen(at, i) * s))
        return 0
    def first_of(self, at, i):
        """The difference of a first coefficient, such that it stays one of a picture."""
        s, was = scale(i < 4, self.q), self.foreseen(at, i)
        new = max(1, min(2040 // s, was + self.lot.randint(-20, 20))) if self.yes(.8) else self.lot.randint(1, 2040 // s)
        self.firsts[at, i] = (self.packet, new * s)
        return new - was
    def size(self, i, v):
        size = abs(v).bit_length()
        if i < 4: self.out.put(*{0: (3, 3), 1: (2, 3), 2: (2, 2), 3: (3, 2), 4: (3, 1)}.get(size, (size - 1, 1)))
        else: self.out.put(*{0: (2, 3), 1: (2, 2), 2: (2, 1)}.get(size, (size, 1)))
        if size: self.out.put(size, v if v > 0 else v + (1 << size) - 1)
        if size > 8: self.out.put(1, 1)
    def block(self, of, at, first=None):
        """Coefficients from place `at` on; `first`: the first one is told, too, unless it is nothing."""
        out, lot, all_ = self.out, self.lot, []
        if first: all_.append((0, first)); at = 1
        elif first == 0: at = lot.randint(1, 3); all_.append((at, self.any(-1, 1))); at += 1
        for _ in range(self.any(0, 1, 2, 3, 6, 12) if all_ else self.any(1, 2, 3, 6, 12)):
            zeros = self.any(0, 0, 0, 1, 1, 2, 3, 5, 9, 20, 30)
            if at + zeros > 63: break
            # (Not so far from zero that it would have to be cut off.)
            far = min(self.any(1, 1, 1, 2, 3, 5, 9, 14, 30), max(1, 200 // self.q))
            all_.append((zeros, far * self.any(-1, 1))); at += zeros + 1
        for i, (zeros, v) in enumerate(all_):
            last, far = int(i + 1 == len(all_)), abs(v)
            if 'back' in self.has and self.kind != 'B':
                if (last, zeros, far) in RUNS_BACK[of] and self.yes(.9): out.code(RUNS_BACK[of][last, zeros, far]); out.put(1, int(v < 0))
                else: out.put(5, 1); out.put(1, last); out.put(6, zeros); out.put(1, 1); out.put(11, far); out.put(5, 16); out.put(1, int(v < 0))
                continue
            runs, more, longer = RUNS[of], FARTHEST[of].get((last, zeros)), LONGEST[of].get((last, far))
            ways = []
            if (last, zeros, far) in runs: ways += [0] * 9
            if more and (last, zeros, far - more) in runs: ways += [1] * 3
            if longer is not None and (last, zeros - longer - 1, far) in runs: ways += [2] * 3
            way = self.any(*ways, 3)
            if way == 0: out.code(runs[last, zeros, far])
            else: out.code(ESCAPE)
            if way == 1: out.put(1, 0); out.code(runs[last, zeros, far - more])
            if way == 2: out.put(2, 2); out.code(runs[last, zeros - longer - 1, far])
            if way == 3: out.put(2, 3); out.put(1, last); out.put(6, zeros); out.put(1, 1); out.put(12, v & 4095); out.put(1, 1)
            else: out.put(1, int(v < 0))

    def parts(self, first, end):
        """A packet that says first what all of its macroblocks are."""
        out, lot, all_ = self.out, self.lot, []
        def firsts(at, before, these):
            """(Their quantiser is known here.)"""
            if before < (32, 13, 15, 17, 19, 21, 23, 0)[self.alike]:
                for i in range(6): self.size(i, self.first_of(at, i))
                return None
            return [self.first_of(at, i) if these >> 5 - i & 1 else self.as_foreseen(at, i) for i in range(6)]
        for at in range(first, end):
            one = self.kind_of(at)
            if one is None: out.put(1, 1); self.same[at] = self.kind == 'P'; continue
            kind, luma, chroma = one
            if self.kind != 'I': out.put(1, 0)
            out.code(KINDS[self.kind != 'I'][kind * 4 + chroma])
            if self.kind == 'I':
                before = self.q
                if kind == 4: self.requantise()
                all_.append((at, kind, luma, chroma, self.q, firsts(at, before, luma << 2 | chroma)))
                continue
            warped = 0
            if self.kind == 'S' and kind < 2: out.put(1, warped := int(self.yes(.6)))
            if kind < 3 and not warped:
                for _ in range(4 if kind == 2 else 1): self.motion(self.reach[0])
            all_.append((at, kind, luma, chroma))
        out.put(*((19, 0b1101011000000000001) if self.kind == 'I' else (17, 0b11111000000000001)))
        for i, (at, kind, luma, chroma, *rest) in enumerate(all_):
            own = kind > 2
            if own: out.put(1, lot.randint(0, 1))
            out.code(PATTERNS[luma if own else 15 - luma])
            if self.kind != 'I':
                before = self.q
                if kind in (1, 4): self.requantise()
                all_[i] = (at, kind, luma, chroma, self.q, firsts(at, before, luma << 2 | chroma) if own else None)
        for at, kind, luma, chroma, q, more in all_:
            for i in range(6):
                if (luma << 2 | chroma) >> 5 - i & 1:
                    if kind < 3: self.block(1, 0)
                    else: self.block(0, 0 if more else 1, more[i] if more else None)

    def between(self, at):
        out, lot = self.out, self.lot
        if self.same[at]: return
        if self.yes(.15): out.put(1, 1); return
        out.put(1, 0)
        some = int(self.yes(.7)); out.put(1, 1 - some)
        kind = lot.randint(0, 3); out.put(kind + 1, 1)
        these = lot.randint(0, 63) if some else 0
        if some: out.put(6, these)
        if kind and these:
            step = lot.randint(0, 2); out.put(*((1, 0), (2, 2), (2, 3))[step]); self.q = max(1, min(31, self.q + (0, -2, 2)[step]))
        two = 0
        if 'fields' in self.has:
            if these: out.put(1, lot.randint(0, 1))
            if kind:
                out.put(1, two := lot.randint(0, 1))
                if two: out.put(4 if kind == 1 else 2, lot.randint(0, 15 if kind == 1 else 3))
        if kind == 0: self.motion(1)
        for side in range(2):
            if kind and kind != (2, 3)[side]:
                for _ in range(1 + two): self.motion(self.reach[side])
        for i in range(6):
            if these >> 5 - i & 1: self.block(1, 0)

    def film(self, pictures):
        """`pictures`: such as `I0 P3 B1 B2`, a kind and when it is shown."""
        packets = []
        for one in pictures.split():
            kind, time = one[0], int(one[1:])
            if kind == 'I': self.layer(); self.group(time)
            self.picture(kind, time)
            self.out.fill()
            packets.append(self.out.bytes()); self.out = Bits()
        return b''.join(packets)

def ffmpeg(*args, data=None):
    return subprocess.run(['ffmpeg', '-hide_banner', '-loglevel', 'error', '-y', *args], input=data, check=True)
def kept(name, data): ffmpeg('-fflags', '+genpts', '-r', '25', '-f', 'm4v', '-i', '-', '-c', 'copy', '-fflags', '+bitexact', name + '.mkv', data=data)

def encoded(name, codec, pictures, size, *params):
    ffmpeg('-f', 'lavfi', '-i', f'testsrc2=size={size}:rate=25,rotate=a=t*0.3:c=gray,noise=alls=12:allf=t', '-frames:v', str(pictures), '-c:v', codec, '-threads', '1', '-g', '9',
           '-fflags', '+bitexact', *params, name + '.mkv')

if __name__ == '__main__':
    WHOLE = 'I0 P1 P4 B2 B3 I5 P7 B6 P8'
    WARPED = 'I0 S1 S4 B2 B3 I5 S7 B6 P8'
    kept('plain', Stream(1, (5, 4), ('weights', 'alike', 'packets'), q=20).film(WHOLE))
    kept('fields', Stream(2, (4, 5), ('fields', 'quarters')).film(WHOLE))
    kept('warped', Stream(3, (5, 4), ('warped', 'quarters', 'named'), points=3).film(WARPED))
    kept('even', Stream(4, (4, 4), ('warped', 'packets'), points=1).film(WARPED))
    kept('apart', Stream(5, (5, 4), ('packets', 'apart', 'back', 'alike', 'efforts'), q=31).film('I0 P1 P2 P3 I4 P5'))
    # Something to look at.
    encoded('film', 'libxvid', 14, '98x70', '-b:v', '200k', '-qmin', '4', '-bf', '2', '-flags', '+mv4')
