#!/usr/bin/env python3
"""Makes the clips of the H.264 tests (../tests.rs) again: `make.py` in this folder, with an ffmpeg
that has x264. Says what the tests expect of each: the FNV-1a sum of its pictures as ffmpeg has them.

No free encoder writes the two fields of a frame as pictures of their own, but they are the same bits
as frames of half the height: `fields.mkv` is two streams of x264's, whose slices get new headers.
What is to be seen on it makes no sense, and every decoder has to agree on it all the same.
"""
import re, subprocess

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
        first = b.ue(); self.kind = b.ue() % 5; b.ue(); b.u(frame_num_bits)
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
        end = b.v.rindex('1'); self.data = b.v[b.at:end]; assert first == 0

    def write(self, kept, number, order, field):
        """`field`: 0 or 1, None for a frame."""
        idr = number == 0 and field != 1
        b = ue(0) + ue(self.kind) + ue(0) + f'{number % 16:04b}' + ('0' if field is None else f'1{field}')
        if idr: b += ue(0)
        b += f'{order % 64:06b}'
        if self.kind == 1: b += str(self.spatial)
        if self.kind != 2: b += '1' + ue(self.refs[0] - 1) + (ue(self.refs[1] - 1) if self.kind == 1 else '')
        if self.kind != 2: b += '0' * (1 + (self.kind == 1))
        if kept: b += '00' if idr else '0'
        b += se(self.qp) + ue(self.edges) + ''.join(map(se, self.offsets))
        return nal((kept and 0x60) | (5 if idr else 1), b + self.data)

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

def sum_of(name, pix_fmt):
    v = 0xcbf29ce484222325
    for byte in ffmpeg('-i', name, '-fps_mode', 'passthrough', '-pix_fmt', pix_fmt, '-f', 'rawvideo', '-'):
        v = (v ^ byte) * 0x100000001b3 & (1 << 64) - 1
    return v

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
    for name in ('frames', 'pairs', 'fields', 'deep'):
        print(name, hex(sum_of(f'{name}.mkv', 'p010le' if name == 'deep' else 'nv12')))
