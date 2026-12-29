#!/bin/bash
# Makes the clips of the HEVC tests (../tests.rs) again, in this folder: with an ffmpeg whose x265 has
# 8, 10 and 12 bits, and kvazaar, for x265 knows no tiles. Every picture carries its own sum, and the
# tests compare each with that. Says the sum of all as ffmpeg shows them, which the tests know too.
set -e
cd "$(dirname "$0")"
source() { echo "testsrc2=size=$1:rate=25,noise=alls=12:allf=t"; }
said() { # what the tests expect: as many pictures, and the FNV-1a sum of them all
  case $(ffprobe -v error -show_entries stream=pix_fmt -of csv=p=0 $1.mkv) in
    yuv420p) f=nv12 ;; yuv420p10le) f=p010le ;; *) echo "$1"; return ;;
  esac
  ffmpeg -loglevel error -i $1.mkv -fps_mode passthrough -pix_fmt $f -f rawvideo - </dev/null |
    python3 -c 'import sys
h = 0xcbf29ce484222325
for b in sys.stdin.buffer.read(): h = ((h ^ b) * 0x100000001b3) & 0xffffffffffffffff
print(sys.argv[1], hex(h))' "$1"
}
clip() { # NAME FORMAT SIZE PICTURES PARAMETERS
  ffmpeg -hide_banner -loglevel error -y -f lavfi -i "$(source $3)" -frames:v $4 -pix_fmt $2 -c:v libx265 \
    -x265-params "log-level=none:hash=1:info=0:$5" $1.mkv </dev/null
  said $1
}
clip frames yuv420p 96x64 14 "crf=26:ctu=32:bframes=4:b-pyramid=1:ref=4:weightb=1:rect=1:amp=1:tskip=1:slices=2"
clip deep yuv420p10le 136x72 12 "crf=28:ctu=64:bframes=3:ref=3:scaling-list=default:cu-lossless=1:tu-inter-depth=3:tu-intra-depth=3:constrained-intra=1"
clip half yuv422p10le 72x64 8 "crf=28:ctu=16:bframes=2:cbqpoffs=-4:crqpoffs=5"
clip full yuv444p12le 72x64 8 "crf=26:ctu=32:bframes=2:tskip=1"
clip grey gray 72x64 6 "crf=28:ctu=32:bframes=2"
ffmpeg -hide_banner -loglevel error -y -f lavfi -i "$(source 512x128)" -frames:v 9 -pix_fmt yuv420p -f rawvideo tiles.yuv </dev/null
kvazaar -i tiles.yuv --input-res 512x128 -o tiles.hevc --preset medium -q 37 --tiles 2x2 --slices tiles --hash md5 \
  --gop 8 --period 16 --ref 3 --transform-skip --threads 0 2>kvazaar.log || { cat kvazaar.log; exit 1; }
ffmpeg -hide_banner -loglevel error -y -framerate 25 -i tiles.hevc -c copy \
  -bsf:v "setts=dts=N*40:pts=N*40:duration=40:time_base=1/1000" tiles.mkv </dev/null
rm tiles.yuv tiles.hevc kvazaar.log
said tiles
