#!/bin/bash
# Makes the clips of the VP8 tests (../tests.rs) again, in this folder, with an ffmpeg that has libvpx.
# Says the sum of each clip as ffmpeg shows it, which the tests know too.
set -e
cd "$(dirname "$0")"
said() { # what the tests expect: as many pictures, and the FNV-1a sum of them all
  ffmpeg -loglevel error -i $1.mkv -fps_mode passthrough -noautoscale -pix_fmt nv12 -f rawvideo - </dev/null |
    python3 -c 'import sys
h = 0xcbf29ce484222325
for b in sys.stdin.buffer.read(): h = ((h ^ b) * 0x100000001b3) & 0xffffffffffffffff
print(sys.argv[1], hex(h))' "$1"
}
clip() { # NAME SOURCE PICTURES PARAMETERS
  local name=$1 source=$2 pictures=$3
  shift 3
  ffmpeg -hide_banner -loglevel error -y -f lavfi -i "$source" -frames:v $pictures -pix_fmt yuv420p \
    -c:v libvpx -deadline good -cpu-used 0 -g 100 -fflags +bitexact "$@" $name.mkv </dev/null
  said $name
}
film() { echo "testsrc2=size=$1:rate=25,noise=alls=12:allf=t"; }
# (The camera of the second is never still, so that much of a picture lies beyond the edges of others.)
shaken="testsrc2=size=640x360:rate=25,rotate='0.06*sin(n*0.9)':ow=600:oh=330"
shaken="$shaken,crop=182:98:'200+80*sin(n*0.8)':'100+48*cos(n*1.1)',noise=alls=6:allf=t"
clip frames "$(film 98x70)" 16 -b:v 300k -crf 20 -auto-alt-ref 1 -lag-in-frames 10
clip shaken "$shaken" 14 -b:v 300k -crf 30 -slices 4 -error-resilient 1
clip plain "$(film 90x66)" 10 -b:v 200k -crf 30 -profile:v 1
clip simple "$(film 90x66)" 10 -b:v 200k -crf 30 -profile:v 3 -sharpness 5
clip fine "$(film 40x40)" 4 -b:v 5M -qmin 0 -qmax 2 -crf 0
