#!/bin/bash
# Makes the clips of the VP9 tests (../tests.rs) again, in this folder: with an ffmpeg whose libvpx has
# 8, 10 and 12 bits, and vpxenc, for ffmpeg does not let it change the size of its pictures. Says the
# sum of each clip as ffmpeg shows it, which the tests know too.
set -e
cd "$(dirname "$0")"
source() { echo "testsrc2=size=$1:rate=25,noise=alls=12:allf=t"; }
said() { # what the tests expect: as many pictures, and the FNV-1a sum of them all
  case $(ffprobe -v error -show_entries stream=pix_fmt -of csv=p=0 $1.mkv) in
    yuv420p) f=nv12 ;; yuv420p10le) f=p010le ;; *) echo "$1"; return ;;
  esac
  ffmpeg -loglevel error -i $1.mkv -fps_mode passthrough -noautoscale -pix_fmt $f -f rawvideo - </dev/null |
    python3 -c 'import sys
h = 0xcbf29ce484222325
for b in sys.stdin.buffer.read(): h = ((h ^ b) * 0x100000001b3) & 0xffffffffffffffff
print(sys.argv[1], hex(h))' "$1"
}
clip() { # NAME FORMAT SIZE PICTURES PARAMETERS
  local name=$1 format=$2 size=$3 pictures=$4
  shift 4
  ffmpeg -hide_banner -loglevel error -y -f lavfi -i "$(source $size)" -frames:v $pictures -pix_fmt $format \
    -c:v libvpx-vp9 -deadline good -cpu-used 1 -b:v 0 -g 100 "$@" $name.mkv </dev/null
  said $name
}
clip frames yuv420p 98x70 16 -crf 34 -auto-alt-ref 1 -lag-in-frames 10
clip deep yuv420p10le 136x72 12 -crf 36 -auto-alt-ref 1 -lag-in-frames 8
clip tiles yuv420p 520x136 8 -crf 50 -tile-columns 1 -tile-rows 1 -error-resilient 1 -aq-mode 2
clip half yuv422p 74x58 8 -crf 40
clip full yuv444p12le 72x64 8 -crf 40
clip tall yuv440p 74x58 8 -crf 40
clip exact yuv420p 40x40 4 -lossless 1
# (Too few bits for so much noise: the encoder makes the pictures smaller, and those before them serve
# at their own size.)
# (At five pictures a second it makes up its mind after ten.)
ffmpeg -hide_banner -loglevel error -y -f lavfi -i "testsrc2=size=432x244:rate=5,noise=alls=12:allf=t" \
  -frames:v 20 -pix_fmt yuv420p sizes.y4m </dev/null
vpxenc --codec=vp9 --rt --cpu-used=7 --passes=1 --end-usage=cbr --target-bitrate=8 --min-q=2 --max-q=63 \
  --undershoot-pct=50 --overshoot-pct=50 --buf-sz=1000 --buf-initial-sz=500 --buf-optimal-sz=600 --resize-allowed=1 \
  --kf-max-dist=9999 --lag-in-frames=0 --quiet --webm -o sizes.webm sizes.y4m
ffmpeg -hide_banner -loglevel error -y -i sizes.webm -map 0:v:0 -c copy sizes.mkv </dev/null
rm sizes.y4m sizes.webm
said sizes
