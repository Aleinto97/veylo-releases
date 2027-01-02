# How fast Veylo is

Each version goes through the same walk: a made-up world of four add-ons and 480 posters on the same machine, without a
network, with the same presses in every frame (`src/bench.rs`; how to run it is in `AGENTS.md`). A walk is about twenty
seconds of somebody using Veylo: Home, its shelves, a title, the other pages, a film and its controls.

A round that wants to beat the numbers below sets its own beside them (`tools/do.sh bench … --as <name>` keeps them in
`target/bench/numbers`, or in `--folder`). Times waver with whatever else a machine does, so both versions are measured
one after the other on it; what is counted hardly wavers at all. A number that became worse is mended before the
release, or said here with the reason.

## The walk

Apple M1, its own graphics, 1920 x 1080 (phone: 1080 x 2400); three runs of each version, the middle one counts.

| | Frames | Of them the same as the one before | Processor, all frames | Worst frame of a scene, on average | Graphics, all frames | Instructions | Asked for memory | Screens painted |
|---|---|---|---|---|---|---|---|---|
| **Television** 0.49.0 | 1,543 | 310 | 259 ms | 1.46 ms | 3.31 s | 2,049 M | 948,000 | 8,933 |
| 0.50.0 | 1,250 | 35 | **150 ms** | **0.81 ms** | **1.71 s** | **1,093 M** | **484,000** | **2,965** |
| **Phone** 0.49.0 | 1,074 | 63 | 298 ms | 2.62 ms | 2.30 s | 2,051 M | 637,000 | 4,839 |
| 0.50.0 | 1,074 | 63 | **130 ms** | **0.90 ms** | **1.65 s** | **1,231 M** | **360,000** | **2,774** |
| **Computer** 0.49.0 | 1,253 | 192 | 442 ms | 2.32 ms | 2.68 s | 4,826 M | 1,400,000 | 5,322 |
| 0.50.0 | 1,250 | 192 | **239 ms** | **1.33 ms** | **1.93 s** | **2,330 M** | **616,000** | **2,795** |

0.51.0 was a round for the eye, and measured against 0.50.0 on another evening, one after the other, so here are the
differences: instructions **-23 %** on a phone and **-7 %** on a computer (the cards of a shelf that are far from what
is seen only take their room), the same on a television; requests for memory -10 %, -6 % and the same. The time of the
processor went the same way (phone 150 to 129 ms, computer 299 to 294 ms, television 190 to 180 ms), the graphics do
as much as before. More goes to the graphics for a phone's posters (+15 %): they come as sharp as its screen now.

(Which frames are the same as the one before is counted since 0.50.0; what stands beside 0.49.0 is what its pages did
under that count.) "Screens painted" is how often every point of the screen was painted in all frames together: what a television's
graphics have most to do with. The heaviest frame of a television (its Search opened for the first time) went from 37
to 3 million instructions.

## Start and rest

| | First frame | Pictures of Home | Memory | Frames at rest | Processor at rest |
|---|---|---|---|---|---|
| **Television** 0.49.0 | 22 ms | 72 ms | 142 MB | 0 | 0.2 ms a second |
| 0.50.0 | 22 ms | 88 ms | 135 MB | 0 | 0.2 ms a second |
| **Phone** 0.49.0 | 38 ms | 439 ms | 152 MB | 0 | 0.2 ms a second |
| 0.50.0 | 22 ms | 419 ms | 131 MB | 0 | 0.1 ms a second |
| **Computer** 0.49.0 | 27 ms | 425 ms | 156 MB | 0 | 0.2 ms a second |
| 0.50.0 | 35 ms | 434 ms | 145 MB | 0 | 0.1 ms a second |

(Of the memory about 85 MB are the graphics driver's here. The pictures of a television's Home come one frame later
than in 0.49.0: they go to the graphics bit by bit now, so that nothing that moves stands still for them. First frames
waver by ten milliseconds from one run to the next.)
