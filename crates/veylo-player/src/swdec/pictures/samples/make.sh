#!/bin/bash
# Makes the small pictures the tests read, all of them of one scene, with other people's programs: ImageMagick,
# libjpeg-turbo's cjpeg and jpegtran, libwebp's img2webp by way of ImageMagick. Run it here.
set -e
magick -size 61x47 gradient:'#16305a'-'#f0b070' \( -size 61x47 xc:none \
    -fill '#fff0c0' -draw 'circle 44,12 44,5' -fill '#1f6b34' -draw 'polygon 0,47 0,33 22,25 61,41 61,47' \
    -fill '#c02040' -draw 'rectangle 8,16 16,31' -stroke white -strokewidth 1 -draw 'line 3,3 30,9' \
    -stroke black -draw 'line 20,44 56,44 line 20,42 56,42 line 20,40 56,40' \) -composite \
    -depth 8 -define png:color-type=2 scene.png
# The same, and nothing of it to be seen at its edges.
magick scene.png \( -size 61x47 radial-gradient:white-black -level 10%,60% \) -alpha off -compose CopyOpacity -composite \
    -depth 8 -define png:color-type=6 clear.png

magick scene.png ppm:- > scene.ppm
cjpeg -quality 90 -sample 1x1 -outfile full.jpg scene.ppm
cjpeg -quality 85 -sample 2x2 -restart 3B -outfile halves.jpg scene.ppm
cjpeg -quality 85 -sample 2x1 -optimize -outfile across.jpg scene.ppm
cjpeg -quality 85 -sample 1x2 -outfile down.jpg scene.ppm
cjpeg -quality 85 -sample 2x2 -progressive -outfile passes.jpg scene.ppm
cjpeg -quality 85 -grayscale -outfile grey.jpg scene.ppm
cjpeg -quality 95 -rgb -outfile rgb.jpg scene.ppm
printf '0;\n1;\n2;\n' > scans
cjpeg -quality 85 -sample 2x2 -scans scans -outfile apart.jpg scene.ppm
magick scene.png -colorspace CMYK -quality 90 -sampling-factor 1x1 inks.jpg

magick scene.png -colorspace Gray -depth 1 -define png:bit-depth=1 -define png:color-type=0 one-bit.png
magick scene.png -colorspace Gray -depth 16 -define png:bit-depth=16 -define png:color-type=0 grey-16.png
magick clear.png -dither None -colors 14 PNG8:table.png
magick clear.png -interlace PNG -define png:color-type=6 -define png:bit-depth=8 in-parts.png
magick clear.png -define png:color-type=6 -define png:bit-depth=16 rgba-16.png
magick clear.png -colorspace Gray -define png:color-type=4 -define png:bit-depth=8 grey-clear.png
magick scene.png -define png:color-type=2 -define png:compression-filter=3 -transparent '#c02040' mean.png

magick scene.png -quality 80 loss.webp
magick clear.png -quality 75 -define webp:alpha-filtering=2 loss-clear.webp
magick clear.png -quality 60 -define webp:alpha-compression=0 loss-raw.webp
magick clear.png -define webp:lossless=true -define webp:exact=true -define webp:method=6 without-clear.webp
magick scene.png -define webp:lossless=true -define webp:method=2 without.webp
magick scene.png -colors 12 -define webp:lossless=true few.webp
rm scene.ppm scans
