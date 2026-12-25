# Veylo • The programme

The native app wears the look of the Flutter client, which the owner prefers: true black, pearl type, glass pills and round orbs, a full-width picture that dissolves into the room, and one colour lent by the film. The sections below record how that look is built in egui and what came before it.

## Design review

We evaluated five rendered studies before implementation. These were design judgements, not benchmark results.

| Study | Interaction, type and motion | Strength | Why change it |
| --- | --- | --- | --- |
| Marquee | Vertical spine, giant folio number, serif pitch, remote page turns | Most distinctive sense of cinema | Rotated navigation and a tall filmstrip slow touch browsing |
| Mood board | Bottom dock, mixed-size mosaic, mood prompts, reflow | Fast comparison, strong for an undecided viewer | Complex focus order, costly simultaneous images, weak single-film hierarchy |
| Minimal stage | Full bleed, fine sans type, small top navigation, text index and dissolve | Quietest presentation | Low contrast on bright images and no visual preview for the next film |
| Adaptive diptych | Floating navigation, chromatic title split, subject portrait and palette transitions | Strong individual colour, consistent controls | Unpredictable contrast and composition with long titles and monochrome stills |
| Programme | Fixed masthead, editorial serif and horizontal chapter index, direct collection cuts | Easy to scan, modest GPU cost, familiar keyboard order, works as a vertical phone layout | Hard picture edge wastes space on wide windows |

The combined direction takes the numbered sequence from Marquee, the responsive composition from the diptych and the programme's direct navigation. That direction shipped first and was later re-dressed (see below).

## Implementation contract

- Outfit (800 for the wordmark and titles, 700 for section names, tracked -0.02 em) and Inter (600 for controls and labels, 500 for reading text). They are static instances cut from the two variable fonts the Flutter client ships, because egui cannot set a variable font's weight; both SIL licences accompany the fonts. Sizes are that client's logical pixels: 13–14.5 for facts, 15–17 for reading, 20 for shelves, 32 for page titles, 40–74 for a title set in type.
- True black ground, pearl `#F2EFEA` type, dust `#A4A4AC` secondary type, amber `#E8B23A` for ratings only. Controls are glass: pills as tall as they are round (38, 48, 56), 48-point orbs, a one-point edge with a brighter catch along the top, a soft shadow. Posters have 12-point corners. Page margins are 20, 40 or 48 points by width. The film page and Home put the picture under the navigation; other pages start below it.
- Composition analysis runs in the existing blocking image worker. Saliency estimates focus without face recognition. The stage centres a narrow crop on that focus. Alpha bounds trim transparent logos. The title falls back to type for unsuitable marks. The presenter uses texture UVs and vertex gradients without a blur target.
- An interruptible 240 ms quadratic reveal runs only on a new picture. Set Reduce motion in Settings or start with VEYLO_REDUCE_MOTION=1. TV mode uses VEYLO_TV=1. The native application still uses the shared recommendation, catalog, settings and playback data modules.
- VEYLO_PROFILE=1 reports the wgpu adapter and batches of 60 CPU update durations. These exclude GPU submission, display scanout and idle intervals. Decoder output, uploads and display refresh are separate measurements.

## The Flutter look, natively

The third pass replaced the neon "Filament" direction (emitted light, serif titles, a 16:9 filmstrip) after the owner compared it with the Flutter client and preferred that one. The reference is the released Flutter build, measured from its sources and from screenshots of the installed app.

- **The lamp.** The film lends the interface one colour: the most vivid well-lit colour of its backdrop, lifted until black type reads on it (`backend::artwork_accent`, the rule every Veylo client shares). It fills Play, tints glass by a few percent, and lights progress. Pages without a film use a warm grey. It eases between films. Focus, selection and the chosen tab are pearl, never the lamp.
- **The room.** Behind every page: a glow of the lamp from the upper left, the artwork's colours washed over it, and a vignette back to black (`App::ambient`). The wash is a 6 x 4 mosaic of the picture's mean colours drawn as one smoothed mesh, which stands in for the Flutter client's blurred image without an offscreen pass.
- **The stage** (`src/app/view/stage.rs`). The picture covers the full width and dissolves downward through per-vertex alpha (`art::sheet`); shade comes from the left for the copy. Rows are laid out from the bottom up at fixed heights (logo slot, one line of facts with an amber star, two lines of synopsis, the actions, the reason), so nothing moves as artwork arrives. Home shows tonight's four films in a glass tray of posters; the film page shows fact capsules and one capsule with the critics' marks.
- **Controls** (`src/app/view/glass.rs`): `pill`, `orb`, `chip`, `group`, `card`, `segmented`, `badge`, `sheet`, `rim`, `shadow`, `ring`. Icons are the Lucide set the other clients use, flattened from their SVG paths at build time of the table (`tools/gen_icons.py`, `src/icons.rs`) and drawn as egui strokes and fills.
- **What is not the same as Flutter.** There is no backdrop blur: glass is a denser fill instead (0.76 where Flutter uses 0.50 over a blur), and the navigation gathers smoke behind it when the page scrolls. Hover lift, spring curves and the pointer glare on posters are not reproduced. A phone-width window keeps a bottom bar, and a television has screens of its own (`src/app/view/tv_*.rs`) with a remote-first focus model, where Flutter has neither. Picks is the stage, filters and a grid, not Flutter's two-card duel.
- **Real title logos and film facts** come from keyless sources: BetterPosters, TVmaze and ElfHosted's TMDB mirror for logo, backdrop, cast portraits, trailers and certificate; Wikidata for critics' scores, music and cinematography credits, studios and franchise order; Metahub as the last logo fallback (its logos are close to a megabyte each). In Italian one answer of 3 to 5 KB has the logo, the synopsis, the picture and the cast. One cache (`App::extra`, `App::depth`) feeds the stage and the film page. A logo that is still loading holds the title slot for up to 850 ms so the name does not flash as text first.
- **What was fetched once** is on screen at once the next time: the services' answers (`src/backend/answers.rs`) and the pictures (`src/kept.rs`) stay on disk, are asked for compressed, and are renewed behind what is shown. A poster is asked for again by its mark after twelve hours and sent again only when it changed. **The rating is IMDb's**, from whichever source has it right for that title (`src/backend/ratings.rs`, measured against IMDb's own file).
- **Navigation.** One glass pill holds the sections; the current one opens into its name. The header is laid out before the page and painted above it, so Tab reaches it first. The first arrow press with nothing focused lands on Play (or the current section tab). A focused control that is off screen is scrolled to the middle.
- **Whatever is in the hand.** egui makes every scroll area and scrollbar a keyboard stop, which let focus land on things that draw nothing. The page tracks the last input (`Hand` in `src/app/view.rs`): with keys or a remote, scroll areas offer neither drag nor bars, so focus only lands on what can be seen; touch keeps drag-to-scroll; a mouse keeps thin bars. The page follows focus itself, because arrow travel is settled after the frame and egui's `gained_focus` never reports it. On a television, sections with nothing to press (Synopsis, Cast, Made by, Stills) take focus on their name so the remote can read the whole page. Opening a film by key lands on Play, and Back returns to the control it was opened from.

## Movement and light

- **Pages** (`src/app/view/motion.rs`). A card pressed grows into the page it opens, Back folds that page into its card, and the sections dissolve in 220 ms. No page is drawn twice for it: the shapes of its last frame are kept and painted for a few frames more, while the next page is there and answers. What both pages show (the title, its facts, Play) neither goes nor comes back, it moves to its new place. Another key ends a passage at once, and a screen that stumbles three times in a row goes without them.
- **One light** on a television (`tv_light.rs`): it glides from one control to the next and never jumps.
- **The dark room** (`lights.rs`), from Play until the film moves: the page goes dark, the title stands in the middle and fills with light as the source is found and opened, what was found is said under it, then the dark opens on the picture. It never makes the film wait.
- **Small answers** (`src/reward.rs`, `src/roll.rs`): a like sparks, a save drops into its mark, a tick is drawn, and numbers roll like a counter.
- **Words, not signs.** No play triangles, arrows or chevrons: a control says what it does, the pause sign shines while the film is held, the end of a shelf darkens and says that there is more.
- With Reduce motion nothing moves; things are simply there.

Set `VEYLO_EFFECTS=1` to keep the room's glow the picture's fade-in and the passages between pages on a software rasterizer (review captures); they are otherwise skipped there.

