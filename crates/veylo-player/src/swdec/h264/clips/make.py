#!/usr/bin/env python3
"""Makes the clips of the H.264 tests (../tests.rs) again: `make.py` in this folder, with an ffmpeg
that has x264. Says what the tests expect of each: the FNV-1a sum of its pictures as ffmpeg has them.

No free encoder writes the two fields of a frame as pictures of their own, but they are the same bits
as frames of half the height: `fields.mkv` is two streams of x264's, whose slices get new headers.
What is to be seen on it makes no sense, and every decoder has to agree on it all the same. In the same
way three streams without colour become the planes of `apart.mkv`, and the slices of `switch.mkv` such
that let one stream take over from another.

What only video calls had, ffmpeg does not decode: `groups.mkv`, `parts.mkv` and `switch.mkv` are judged by
the reference software of the committee (JM 9.8, from www.itu.int/wftp3/av-arch/jvt-site), whose encoder made
the first two. Where its `lencod` and `ldecod` are not on the PATH, these three are left as they are.
"""
import os, re, shutil, subprocess, sys, tempfile

def ffmpeg(*args, data=None):
    return subprocess.run(['ffmpeg', '-hide_banner', '-loglevel', 'error', '-y', *args], input=data,
                          check=True, stdout=subprocess.PIPE).stdout

def encode(size, frames, params, pix_fmt='yuv420p', out=('-f', 'h264', '-')):
    return ffmpeg('-f', 'lavfi', '-i', f'testsrc2=size={size}:rate=25,noise=alls=12:allf=t', '-frames:v',
                  str(frames), '-pix_fmt', pix_fmt, '-c:v', 'libx264', '-x264-params',
                  'threads=1:' + params, '-bsf:v', 'filter_units=remove_types=6', *out)

class Bits:
    def __init__(self, data): self.v = ''.join(f'{b:08b}' for b in data); self.at = 0
    def u(self, n): v = self.v[self.at:self.at + n]; self.at += n; return int(v or '0', 2)
    def ue(self):
        zeros = self.v.index('1', self.at) - self.at; self.at += zeros
        return self.u(zeros + 1) - 1
    def se(self): v = self.ue(); return (v + 1) // 2 if v & 1 else -(v // 2)

def ue(v): b = f'{v + 1:b}'; return '0' * (len(b) - 1) + b
def se(v): return ue(2 * v - 1 if v > 0 else -2 * v)
def nals(stream): return [n.rstrip(b'\0') for n in re.split(b'\0\0\1', stream)[1:]]
def plain(nal): return nal[:1] + re.sub(b'\0\0\3', b'\0\0', nal[1:])
def nal(head, bits):
    bits += '1' + '0' * (-(len(bits) + 1) % 8)
    body = bytes(int(bits[i:i + 8], 2) for i in range(0, len(bits), 8))
    return b'\0\0\0\1' + bytes([head]) + re.sub(rb'\0\0(?=[\0-\3])', b'\0\0\3', body)

class Slice:
    """A slice of x264's in variable-length codes: what its header says, and the bits after it."""
    def __init__(self, nal, frame_num_bits, order_bits, refs):
        self.idr = nal[0] & 31 == 5; b = Bits(plain(nal)[1:])
        self.first = b.ue(); self.kind = b.ue() % 5; b.ue(); b.u(frame_num_bits)
        if self.idr: b.ue()
        b.u(order_bits)
        self.spatial = b.u(1) if self.kind == 1 else None
        self.refs = list(refs)
        if self.kind != 2:
            if b.u(1):
                self.refs[0] = b.ue() + 1
                if self.kind == 1: self.refs[1] = b.ue() + 1
            for _ in range(1 + (self.kind == 1)): assert not b.u(1), 'no list in another order'
        if nal[0] >> 5:
            if self.idr: b.u(2)
            else: assert not b.u(1), 'no marks'
        self.qp = b.se(); self.edges = b.ue()
        self.offsets = [b.se(), b.se()] if self.edges != 1 else []
        end = b.v.rindex('1'); self.data = b.v[b.at:end]

    def write(self, kept, number, order, field, fields=True, apart=None, switch=None):
        """`field`: 0 or 1, None for a frame; `fields`: the stream may have some. `apart`: the plane it is of,
        where each is made by itself. `switch`: what it becomes, whether it takes over from another stream, and
        how much coarser its second quantiser is."""
        idr = number == 0 and field != 1; kind, data = self.kind, self.data
        if switch: kind = {'SP': 3, 'SI': 4}[switch[0]]
        if kind == 4:
            # Its one macroblock: in parts becomes the kind that only such slices have, the others count on.
            b = Bits(b''); b.v = data; v = b.ue(); data = ue(v + (v > 0)) + data[b.at:]
        b = ue(self.first) + ue(kind) + ue(0) + (f'{apart:02b}' if apart is not None else '')
        b += f'{number % 16:04b}' + ('' if not fields else '0' if field is None else f'1{field}')
        if idr: b += ue(0)
        b += f'{order % 64:06b}'
        if self.kind == 1: b += str(self.spatial)
        if self.kind != 2: b += '1' + ue(self.refs[0] - 1) + (ue(self.refs[1] - 1) if self.kind == 1 else '')
        if self.kind != 2: b += '0' * (1 + (self.kind == 1))
        if kept: b += '00' if idr else '0'
        b += se(self.qp)
        if switch: b += (str(switch[1]) if kind == 3 else '') + se(switch[2])
        b += ue(self.edges) + ''.join(map(se, self.offsets))
        return nal((kept and 0x60) | (5 if idr else 1), b + data)

def fields():
    """Pictures of two fields, and whole ones between them, that are made from each other."""
    common = ('cabac=0:weightp=0:weightb=1:scenecut=0:keyint=99:b-adapt=0:b-pyramid=none:aud=0:'
              '8x8dct=1:partitions=all:crf=24:subme=7:ref=2:')
    streams = {}
    for name, size in (('field', '64x32'), ('frame', '64x64')):
        for direct in ('spatial', 'temporal'):
            units = nals(encode(size, 13, common + f'bframes=2:direct={direct}'))
            sps, pps = (plain(next(u for u in units if u[0] & 31 == t)) for t in (7, 8))
            b = Bits(sps[4:]); b.ue(); b.ue(); b.ue(); b.ue(); b.u(2)
            frame_num_bits = b.ue() + 4; assert b.ue() == 0; order_bits = b.ue() + 4
            b = Bits(pps[1:]); b.ue(); b.ue(); b.u(2); b.ue()
            refs = [b.ue() + 1, b.ue() + 1]
            slices = [Slice(u, frame_num_bits, order_bits, refs) for u in units if u[0] & 31 in (1, 5)]
            streams[name, direct] = ([s for s in slices if s.kind == 2], [s for s in slices if s.kind == 0],
                                     [s for s in slices if s.kind == 1])
            picture = pps
    head = [100, 0, 30]
    sps = ''.join(f'{b:08b}' for b in head) + ue(0) + ue(1) + ue(0) + ue(0) + '00'
    sps += ue(0) + ue(0) + ue(2) + ue(3) + '0' + ue(3) + ue(1) + '0' + '0' + '1' + '0'
    # It says how far its pictures are out of order.
    sps += '1' + '0' * 8 + '1' + '1' + ue(0) + ue(0) + ue(10) + ue(10) + ue(2) + ue(4)
    out = nal(0x67, sps) + b'\0\0\0\1' + picture
    number = 0; turn = 0
    # How each is made, and when it is shown: kept for others (big letters) or not, of two fields or whole.
    for kind, order in (('F', 0), ('F', 3), ('f', 1), ('w', 2), ('W', 6), ('f', 4), ('w', 5), ('F', 9), ('f', 7),
                        ('f', 8), ('W', 10), ('F', 13), ('w', 11), ('f', 12)):
        direct = ('spatial', 'temporal')[turn // 3 % 2]; turn += 1
        kept = kind.isupper()
        def pick(size, of):
            fits = [s for s in streams[size, direct][of] if number > 0 or s.kind == 2 or s.refs[0] == 1]
            return fits[turn % len(fits)]
        if kind in 'Ff':
            for field in (0, 1):
                of = 2 if not kept else 0 if number == 0 and field == 0 else 1
                out += pick('field', of).write(kept, number, 4 * order + 2 * field, field)
        else:
            out += pick('frame', 1 if kept else 2).write(kept, number, 4 * order, None)
        number += kept
    return out

def planes_apart():
    """Green, blue and red, or any three planes that know nothing of each other: three streams in one."""
    params = 'cabac=0:weightp=0:scenecut=0:keyint=99:bframes=0:aud=0:8x8dct=1:partitions=all:crf=26:ref=2'
    slices, plane = [], []
    for c in range(3):
        stream = ffmpeg('-f', 'lavfi', '-i', 'testsrc2=size=64x64:rate=25,noise=alls=12:allf=t', '-frames:v', '6',
                        '-vf', f'format=gbrp,extractplanes={"gbr"[c]}', '-c:v', 'libx264', '-x264-params',
                        'threads=1:' + params, '-bsf:v', 'filter_units=remove_types=6', '-f', 'h264', '-')
        units = nals(stream); plane.append(stream)
        sps, pps = (plain(next(u for u in units if u[0] & 31 == t)) for t in (7, 8))
        b = Bits(sps[4:]); b.ue(); assert b.ue() == 0, 'no colour'; b.ue(); b.ue(); b.u(2)
        frame_num_bits = b.ue() + 4; kind = b.ue(); order_bits = b.ue() + 4 if kind == 0 else 0
        b = Bits(pps[1:]); b.ue(); b.ue(); b.u(2); b.ue()
        refs = [b.ue() + 1, b.ue() + 1]
        slices.append([Slice(u, frame_num_bits, order_bits, refs) for u in units if u[0] & 31 in (1, 5)])
    # High 4:4:4 Predictive, 8 bits, each plane by itself; frames whose order is that of their numbers.
    sps = ''.join(f'{b:08b}' for b in (244, 0, 30)) + ue(0) + ue(3) + '1' + ue(0) + ue(0) + '00'
    sps += ue(0) + ue(0) + ue(2) + ue(2) + '0' + ue(3) + ue(3) + '1' + '1' + '0' + '0'
    packets = [b''.join(slices[c][i].write(True, i, 2 * i, None, apart=c, fields=False) for c in range(3))
               for i in range(6)]
    matroska('apart.mkv', nal(0x67, sps) + b'\0\0\0\1' + pps, packets, 64)
    each = [ffmpeg('-f', 'h264', '-i', '-', '-pix_fmt', 'gray', '-f', 'rawvideo', '-', data=p) for p in plane]
    return [b''.join(each[c][i * 4096:][:4096] for c in range(3)) for i in range(6)]

def switching():
    """P slices become SP, and I slices SI: the bits after their headers are the same. (That decoder takes luma of
    SI for that of I: the sum of `still.mkv` in the tests is our own.)"""
    # (Without `psy` chroma has the quantiser of luma: that decoder is wrong about another one here, against its
    # own encoder.)
    params = 'cabac=0:weightp=0:scenecut=0:keyint=99:bframes=0:aud=0:8x8dct=0:partitions=all:crf=24:ref=2:psy=0:'
    streams = []
    for more, frames in (('slices=2', 8), ('slice-max-mbs=1:keyint=1', 2)):
        units = nals(encode('64x64', frames, params + more))
        sps, pps = (plain(next(u for u in units if u[0] & 31 == t)) for t in (7, 8))
        b = Bits(sps[4:]); b.ue()
        if sps[1] >= 100: b.ue(); b.ue(); b.ue(); b.u(2)
        frame_num_bits = b.ue() + 4; kind = b.ue(); order_bits = b.ue() + 4 if kind == 0 else 0
        b = Bits(pps[1:]); b.ue(); b.ue(); b.u(2); b.ue()
        refs = [b.ue() + 1, b.ue() + 1]
        pictures = []
        for u in units:
            if u[0] & 31 in (1, 5):
                one = Slice(u, frame_num_bits, order_bits, refs)
                if one.first == 0: pictures.append([])
                pictures[-1].append(one)
        streams.append((pictures, pps))
    # The Extended profile, frames whose order is that of their numbers.
    sps = ''.join(f'{b:08b}' for b in (88, 0, 30)) + ue(0)
    sps += ue(0) + ue(0) + ue(2) + ue(2) + '0' + ue(3) + ue(3) + '1' + '1' + '0' + '0'
    (moving, pps), (still, _) = streams
    write = lambda slices, i, way: b''.join(one.write(True, i, 2 * i, None, False, switch=way) for one in slices)
    head = nal(0x67, sps) + b'\0\0\0\1' + pps
    # How each is made: as it is, for others to take over from it, or taking over.
    ways = [None, ('SP', 0, 4), None, ('SP', 1, -3), ('SP', 0, 9), None, ('SP', 1, 0), ('SP', 0, -9)]
    packets = [write(moving[i], i, way) for i, way in enumerate(ways)]
    matroska('switch.mkv', head, packets, 64)
    # From itself alone.
    matroska('still.mkv', head, [write(moving[0], 0, None), write(still[1], 1, ('SI', 1, 2))], 64)
    return judged(head + b''.join(packets), 64)

def reference(name, frames, **params):
    """A stream of the committee's encoder: its Extended profile, with these settings besides."""
    base = dict(InputFile='"s.yuv"', SourceWidth=64, SourceHeight=64, ReconFile='"r.yuv"', OutputFile='"o.264"',
                TraceFile='"t.txt"', LeakyBucketRateFile='"l.cfg"', LeakyBucketParamFile='"p.cfg"', FramesToBeEncoded=frames, ProfileIDC=88, LevelIDC=30, SearchRange=8,
                NumberReferenceFrames=3, UseHadamard=1, SliceArgument=50, RDOptimization=1, DirectInferenceFlag=1, SymbolMode=0,
                QPISlice=27, QPPSlice=27, QPBSlice=29, FrameRate=25.0, SliceGroupConfigFileName='"g.cfg"',
                **{f'InterSearch{way}': 1 for way in ('16x16', '16x8', '8x16', '8x8', '8x4', '4x8', '4x4')})
    groups = params.pop('groups', [])
    with tempfile.TemporaryDirectory() as d:
        source = 'testsrc2=size=64x64:rate=25,noise=alls=8:allf=t'
        ffmpeg('-f', 'lavfi', '-i', source, '-frames:v', '20', '-pix_fmt', 'yuv420p', '-f', 'rawvideo', d + '/s.yuv')
        open(d + '/g.cfg', 'w').write(''.join(f'{v}\n' for v in groups))
        open(d + '/e.cfg', 'w').write(''.join(f'{k} = {v}\n' for k, v in {**base, **params}.items()))
        subprocess.run(['lencod', '-d', 'e.cfg'], cwd=d, check=True, stdout=subprocess.DEVNULL)
        stream = open(d + '/o.264', 'rb').read()
    head, packets, orders, fields, last = b'', [], [], False, None
    for u in nals(stream):
        unit, b = b'\0\0\0\1' + u, Bits(plain(u)[1:40]); kind = u[0] & 31
        if kind in (7, 8):
            head += unit
            if kind == 7:
                b.u(24); b.ue(); bits = [b.ue() + 4]; assert b.ue() == 0; bits.append(b.ue() + 4)
                b.ue(); b.u(1); b.ue(); b.ue(); frames_only = b.u(1)
            continue
        if kind in (1, 2, 5):
            b.ue(); b.ue(); b.ue()
            now = (b.u(bits[0]), 0 if frames_only else b.u(1) and 1 + b.u(1), kind == 5 and b.ue(), b.u(bits[1]))
            if now != last: packets.append(b''); orders.append(now[3]); fields |= bool(now[1])
            last = now
        packets[-1] += unit
    # (Each at its turn: there is one key picture, and its order begins anew nowhere.)
    turns = None if fields else [sorted(orders).index(order) for order in orders]
    matroska(name, head, packets, 64, turns)
    return judged(stream, 64)

def judged(stream, size):
    """Its pictures as the committee's decoder has them."""
    with tempfile.TemporaryDirectory() as d:
        open(d + '/i.264', 'wb').write(stream)
        said = ['i.264', 'o.yuv', 'none.yuv', 1, 0, 0, 2, 500000, 104000, 73000, 'none.cfg']
        open(d + '/d.cfg', 'w').write(''.join(f'{v} .\n' for v in said))
        subprocess.run(['ldecod', 'd.cfg'], cwd=d, check=True, stdout=subprocess.DEVNULL)
        raw = open(d + '/o.yuv', 'rb').read()
    each = size * size * 3 // 2
    return [raw[i:i + each] for i in range(0, len(raw), each)]

def matroska(name, head, packets, size, turns=None):
    """A file with a packet for each picture, 25 a second, in the order they are read unless `turns` says when it
    is each one's."""
    def element(name, body): return bytes.fromhex(name) + (len(body) | 1 << 56).to_bytes(8, 'big') + body
    def number(name, v): return element(name, v.to_bytes(8, 'big'))
    video = element('E0', number('B0', size) + number('BA', size))
    track = number('D7', 1) + number('73C5', 1) + number('83', 1) + number('23E383', 40_000_000)
    track += element('86', b'V_MPEG4/ISO/AVC') + element('63A2', head) + video
    body = element('1549A966', number('2AD7B1', 1_000_000) + element('4D80', b'x') + element('5741', b'x'))
    body += element('1654AE6B', element('AE', track))
    for i, packet in enumerate(packets):
        block = b'\x81\0\0' + (b'\x80' if i == 0 else b'\0') + packet
        body += element('1F43B675', number('E7', (turns[i] if turns else i) * 40) + element('A3', block))
    kind = number('4286', 1) + number('42F7', 1) + number('42F2', 4) + number('42F3', 8)
    kind += element('4282', b'matroska') + number('4287', 4) + number('4285', 2)
    open(name, 'wb').write(element('1A45DFA3', kind) + element('18538067', body))

def packed(picture, wide, high, halved, depth):
    """Three planes as ours go to the screen: a line of chroma lies between two of more, and a sample beside
    every other one, with half of its neighbours."""
    each = 1 if depth == 8 else 2
    v = [int.from_bytes(picture[i:i + each], 'little') for i in range(0, len(picture), each)]
    out = v[:wide * high]; w, h = wide >> halved[0], high >> halved[1]
    def line(c, x, y):
        of = lambda y: v[wide * high + c * w * h + y * w + x]
        return of(y) if halved[1] else (of(2 * y) + of(2 * y + 1) + 1) >> 1
    def sample(c, x, y):
        if halved[0]: return line(c, x, y)
        return (line(c, max(2 * x - 1, 0), y) + 2 * line(c, 2 * x, y) + line(c, min(2 * x + 1, w - 1), y) + 2) >> 2
    out += [sample(c, x, y) for y in range(high // 2) for x in range(wide // 2) for c in (0, 1)]
    return bytes(out) if depth == 8 else b''.join((v << 16 - depth).to_bytes(2, 'little') for v in out)

def sum_of(pictures):
    v = 0xcbf29ce484222325
    for byte in b''.join(pictures): v = (v ^ byte) * 0x100000001b3 & (1 << 64) - 1
    return hex(v)

def say(name, wide, high, pix_fmt='yuv420p'):
    halved = [1, 0] if '422' in pix_fmt else [0, 0] if '444' in pix_fmt else [1, 1]
    depth = 10 if '10' in pix_fmt else 8
    raw = ffmpeg('-i', f'{name}.mkv', '-fps_mode', 'passthrough', '-pix_fmt', pix_fmt, '-f', 'rawvideo', '-')
    each = (wide * high + 2 * (wide >> halved[0]) * (high >> halved[1])) * (1 if depth == 8 else 2)
    pictures = [packed(raw[i:i + each], wide, high, halved, depth) for i in range(0, len(raw), each)]
    print(name, len(pictures), sum_of(pictures))

if __name__ == '__main__':
    mkv = lambda name: ('-fflags', '+bitexact', '-map_metadata', '-1', name)
    encode('80x64', 14, 'crf=24:8x8dct=1:bframes=3:b-pyramid=normal:ref=3:weightp=2:direct=auto:'
           'partitions=all:cqm=jvt', out=mkv('frames.mkv'))
    encode('64x64', 12, 'crf=24:interlaced=1:8x8dct=1:bframes=2:ref=2:direct=temporal:partitions=all',
           out=mkv('pairs.mkv'))
    encode('64x64', 10, 'crf=24:interlaced=1:cabac=0:bframes=2:ref=2:direct=spatial:constrained-intra=1:'
           'slices=2', 'yuv420p10le', out=mkv('deep.mkv'))
    ffmpeg('-f', 'h264', '-framerate', '25', '-i', '-', '-c', 'copy', '-bsf:v',
           'setts=dts=N*48000:pts=N*48000:duration=48000', *mkv('fields.mkv'), data=fields())
    encode('80x64', 8, 'crf=27:interlaced=1:8x8dct=1:bframes=2:ref=2:partitions=all', 'yuv422p10le',
           out=mkv('wide.mkv'))
    encode('80x64', 8, 'crf=27:8x8dct=1:bframes=2:ref=2:partitions=all', 'yuv444p', out=mkv('full.mkv'))
    encode('48x32', 3, 'qp=0:cabac=0:8x8dct=1:bframes=1:ref=2', 'yuv444p', out=mkv('plain.mkv'))
    for clip in (('frames', 80, 64), ('pairs', 64, 64), ('fields', 64, 64), ('deep', 64, 64, 'yuv420p10le'),
                 ('wide', 80, 64, 'yuv422p10le'), ('full', 80, 64, 'yuv444p'), ('plain', 48, 32, 'yuv444p')):
        say(*clip)
    made = {'apart': ([0, 0], planes_apart())}
    if shutil.which('lencod') and shutil.which('ldecod'):
        smooth = dict(LoopFilterParametersFlag=1, LoopFilterAlphaC0Offset=1, LoopFilterBetaOffset=-1)
        # Four groups, by a map, in slices of three macroblocks at most.
        made['groups'] = [1, 1], reference('groups.mkv', 6, NumberBFrames=1, FrameSkip=1, num_slice_groups_minus1=3,
                                           slice_group_map_type=6, SliceMode=1, SliceArgument=3, DirectModeType=1,
                                           groups=[0, 1, 1, 2, 3, 0, 1, 2, 3, 3, 0, 1, 2, 2, 3, 0], **smooth)
        # A box that grows from the middle, in fields; coefficients come apart.
        made['parts'] = [1, 1], reference('parts.mkv', 7, PicInterlace=1, PartitionMode=1, num_slice_groups_minus1=1,
                                          slice_group_map_type=3, slice_group_change_rate_minus1=2,
                                          RandomIntraMBRefresh=3, WeightedPrediction=0, **smooth)
        made['switch'] = [1, 1], switching()
    else:
        print('no reference software: groups, parts, switch and still stay as they are', file=sys.stderr)
    for name, (halved, pictures) in made.items():
        print(name, len(pictures), sum_of([packed(p, 64, 64, halved, 8) for p in pictures]))
