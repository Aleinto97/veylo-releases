#!/bin/bash
# Makes the clips of the AV1 tests (../tests.rs) again, in this folder: with aomenc, and an ffmpeg that
# has dav1d. Says the sum of each clip as ffmpeg shows it, film grain and all, which the tests know too.
set -e
cd "$(dirname "$0")"
said() { # what the tests expect: as many pictures, and the sum of them all
  bash ../../../../../../tools/do.sh clips sum --with libdav1d $1.mkv
}
clip() { # NAME SOURCE FORMAT PICTURES PARAMETERS
  local name=$1 source=$2 format=$3 pictures=$4
  shift 4
  ffmpeg -hide_banner -loglevel error -y -f lavfi -i "$source" -frames:v $pictures -strict -1 -pix_fmt $format \
    $name.y4m </dev/null
  aomenc $name.y4m -o $name.webm --disable-warnings --quiet --passes=1 --end-usage=q --cpu-used=1 --threads=4 "$@"
  # (Without the packets' own times, which would tell who made it.)
  ffmpeg -hide_banner -loglevel error -y -i $name.webm -map 0:v:0 -c copy -fflags +bitexact $name.mkv </dev/null
  rm $name.y4m $name.webm
  said $name
}
film() { echo "testsrc2=size=$1:rate=25,noise=alls=12:allf=t"; }
clip frames "$(film 98x70)" yuv420p 14 --cq-level=40 --sb-size=128
clip deep "$(film 136x72)" yuv420p10le 10 --cq-level=44 --sb-size=64 --film-grain-test=4 --enable-qm=1 --qm-min=0
clip tiles "$(film 520x136)" yuv420p 6 --cq-level=58 --sb-size=64 --tile-columns=1 --tile-rows=1 \
  --num-tile-groups=2 --aq-mode=1 --deltaq-mode=2 --delta-lf-mode=1 --error-resilient=1
clip exact "$(film 40x40)" yuv420p 3 --lossless=1
# (A camera that is never still: so the whole picture has a motion of its own, which leads out of it.)
shaken="testsrc2=size=640x360:rate=25,rotate='0.06*sin(n*0.9)':ow=600:oh=330"
shaken="$shaken,crop=224:128:'200+80*sin(n*0.8)':'100+48*cos(n*1.1)',noise=alls=6:allf=t"
clip shaken "$shaken" yuv420p 16 --cq-level=48 --sb-size=64
clip narrow "$(film 170x90)" yuv420p10le 8 --cq-level=44 --superres-mode=2 --resize-mode=2 --sb-size=64
clip screen "testsrc2=size=128x96:rate=25" yuv420p 6 --cq-level=20 --tune-content=screen
# (Which aomenc does not take.)
ffmpeg -hide_banner -loglevel error -y -f lavfi -i "$(film 74x58)" -frames:v 6 -pix_fmt yuv422p12le \
  -c:v libaom-av1 -cpu-used 1 -crf 44 -b:v 0 -fflags +bitexact half.mkv </dev/null
clip full "$(film 72x64)" yuv444p10le 6 --cq-level=44 --profile=1
clip grey "$(film 74x58)" yuv420p 6 --cq-level=40 --monochrome --film-grain-test=1
