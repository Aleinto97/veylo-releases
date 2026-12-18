# Veylo Flutter visual spec, RELEASED sources (git HEAD export)

- Source root for every ref: `flutter-head/apps/veylo-flutter/lib`. Refs are `dir/file.dart:LINE` relative to it. Nothing here comes from the working tree; `FLUTTER-SPEC.md` describes the uncommitted restyle and must not be mixed with this file.
- All sizes are logical px. Colours are quoted as written in code. Tokens (`VeyloColors.*`, `VeyloText.*`, `VeyloCurves.*`) are named, not restated; their HEAD values are in section 0 because they differ from the working tree.
- "lamp" = current value of `app.lampColorNotifier` (section 12). `mixLamp(a, b, f)` = `VeyloColors.mixLamp` (CSS `color-mix(in srgb, a f*100%, b)`).
- Sections 1-4, 8, 11 were re-extracted from the HEAD files. Sections 5, 6, 7, 9 were carried over, line refs re-based to HEAD, and every HEAD/working-tree diff hunk corrected. Section 10's file is byte-identical in both trees. "not found" = not present in the HEAD code.

## 0. Theme at HEAD beyond colour/text tokens (theme/veylo_theme.dart)

- Curves, the only motion tokens: `VeyloCurves.out = Cubic(0.22, 1.0, 0.36, 1.0)`, `VeyloCurves.spring = Cubic(0.34, 1.4, 0.64, 1.0)` (overshoots), `VeyloCurves.slider = Cubic(0.32, 1.15, 0.48, 1.0)` (theme/veylo_theme.dart:242-246).
- `VeyloMotion`, `PlayheadPainter`, `PlayheadProgress`, `VeyloColors.control` / `controlHover`, `legibleLamp`, `onLamp`: not found at HEAD. All durations are literals at the call sites; reduced-motion handling: not found.
- Recurring literal motion: buttons scale 1.03 on hover and 0.94 pressed (70 ms `Curves.easeOut` down, 250 ms `VeyloCurves.spring` back); fills 120-180 ms; glass tint 420 ms `VeyloCurves.out` (widgets/glass.dart:187, 434-439, 680-685).
- Layout helpers: `VeyloLayout.gutter(w)` = 20 (w <= 760), 40 (w <= 899), else 48; `VeyloLayout.posterWidth(w)` = 140 (w <= 999), else 156 (theme/veylo_theme.dart:54-65).
- HEAD colour values (they differ from the working tree): `screen #000000`, `seat #141518`, `bone #F2EFEA`, `dust #A4A4AC`, `amber #E8B23A`, `defaultLamp #D8D4CE`, `synopsis #D2D0CC`, `titleSynopsis #DCDAD6`, `glass rgba(24,25,30,0.50)`, `glassStrong rgba(18,19,23,0.82)`, `surface rgba(24,25,30,0.72)`, `surfaceHover rgba(34,36,43,0.82)`, `divider rgba(255,255,255,0.08)`, `edge rgba(255,255,255,0.13)`, `sheen rgba(255,255,255,0.22)`, `dangerRed rgba(200,48,48,0.94)`, `dangerText #FFB4AB` (theme/veylo_theme.dart:5-26).
- HEAD text style that differs from the working tree: `VeyloText.section` = Outfit 20, height 1.2, weight 700, letterSpacing -0.4 (theme/veylo_theme.dart:176-185). Fonts: display `Outfit`, UI `Inter` with features `cv02 cv03 cv04 cv11`; `display()` default letterSpacing `-0.02 * size` (theme/veylo_theme.dart:70-78, 110).

## 1. Shared widgets (widgets/glass.dart)

### GlassBox, SurfaceBox, SpecularRimPainter
- `GlassBox` defaults: `borderRadius 24`, `strong false`, `blur true`, `blurSigma 18`, `borderWidth 1`, `shadow true`, no padding (widgets/glass.dart:133-143).
- Fill = `mixLamp(lamp, base, 0.08)`; `base = backgroundOverride ?? (strong ? VeyloColors.glassStrong : (tv && blur ? rgba(24,25,30,0.76) : VeyloColors.glass))`; animates 420 ms `VeyloCurves.out`; lamp = `lamp` arg or the app lamp (widgets/glass.dart:53, 162-176, 186-190).
- Blur (skipped on TV and with `blur: false`): backdrop blur sigma 18 (clamp tile mode), then the CSS `saturate(140%)` colour matrix; clipped to the radius (widgets/glass.dart:18-39, 196-207, 223).
- Rim: `SpecularRimPainter(radius, edgeColor: borderColor ?? VeyloColors.edge, sheenColor: sheenColor ?? VeyloColors.sheen, borderWidth)`: a 1 px edge plus a top sheen by default (widgets/glass.dart:179-185).
- Shadow (outside the clip): `rgba(0,0,0,0.28)` blur 32 offset (0,12) (widgets/glass.dart:210-221).
- `SpecularRimPainter` edge: stroke of width `borderWidth` on the rounded rect = bounds deflated by `borderWidth/2`, corner radius = `radius`, colour `edgeColor` (an inside stroke) (widgets/glass.dart:72-82).
- SpecularRimPainter sheen (when its alpha > 0): 1 px stroke on bounds deflated 0.75, same radius, clipped to a top band of height `clamp(radius+2, 2, 0.45*h)`; shader = vertical gradient over height `clamp(radius+2, 2, 14)`, stops `[0, 0.25, 1]`: `sheen`, `sheen` at 0.35x alpha, `#00FFFFFF`. Result: a bright top hairline that fades down the corners (widgets/glass.dart:84-114).
- `SurfaceBox` (no blur, no shadow): radius 18 default; fill `mixLamp(lamp, hover ? VeyloColors.surfaceHover : VeyloColors.surface, hover ? 0.10 : 0.07)`; rim 1 px `VeyloColors.edge` + sheen `rgba(255,255,255,0.16)`; 160 ms (widgets/glass.dart:233, 256-273).

### VeyloOrb (circle button, default size 48)
- Icon size = `iconSize ?? (size >= 56 ? 24 : size <= 40 ? 18 : 22)`; icon colour `#000000` when `accent || active`, else `VeyloColors.bone`; icon filled when `active || accent` (widgets/glass.dart:308, 352-357, 409-414).
- Default (`glass: true`): fill `mixLamp(lamp, tv ? rgba(24,25,30,0.76) : VeyloColors.glass, 0.08)`, hover `mixLamp(lamp, rgba(40,41,46,0.62), 0.14)`; 1 px border `VeyloColors.edge`, hover `VeyloColors.sheen`; backdrop blur sigma 14 clipped to the circle (not on TV); no sheen, no shadow (widgets/glass.dart:371-378, 392-397, 417-432).
- Bare (`glass: false`): fill `#00000000`, hover `rgba(255,255,255,0.12)`; no border, no blur (widgets/glass.dart:379-383).
- `backgroundOverride: c`: fill `c`, hover `alphaBlend(rgba(255,255,255,0.12), c)`; border as default if `glass`; no blur (widgets/glass.dart:364-370, 421).
- `accent: true`: fill lamp (same on hover); glow shadow `lamp` at alpha 0.30 blur 26 offset (0,10), hover alpha 0.44 blur 32; no border, no blur (widgets/glass.dart:360-361, 398-406).
- `active: true` (selected: saved, liked, open sheet): fill `VeyloColors.bone`, icon `#000000` filled; no border, no blur, no shadow (widgets/glass.dart:362-363).
- Motion: fill 120 ms; scale hover 1.03, pressed 0.94 (70 ms `Curves.easeOut` when pressed, else 250 ms `VeyloCurves.spring`); `disabled`: opacity 0.4, no scale, basic cursor (widgets/glass.dart:386, 434-446).
- Focus: `VeyloFocus(radius: size/2)`; optional `VeyloTooltip` (widgets/glass.dart:466-475).

### VeyloPill (flags: `accent` = lamp-filled primary, `active` = selected, `small` = dense, `big`, `danger`, `confirmRed`, `disabled`; plus `icon`, `trailing`, `lamp`, `tooltip`)
- Size: `big` h 56, pad L24/R30, font 18, icon 22; default h 48, pad 20/20, font 16, icon 18; `small` h 38, pad 14/14, font 13.5, icon 16; radius = h/2; width hugs content (widgets/glass.dart:538-543, 593).
- Content: [icon, 8] label `VeyloText.ui(font, weight: 600, height: 1.0)` [6, trailing]; icon filled when `accent || active` (widgets/glass.dart:595-617).
- Variant precedence `confirmRed > accent > danger > default` (widgets/glass.dart:551-578):
- default: fill `mixLamp(lamp, glass, 0.08)`, hover `mixLamp(lamp, rgba(40,41,46,0.65), 0.14)` with `glass = tv ? rgba(24,25,30,0.76) : VeyloColors.glass`; label/icon bone; rim edge `VeyloColors.edge` (hover `VeyloColors.sheen`) + sheen `VeyloColors.sheen`; backdrop blur sigma 14 (not TV) (widgets/glass.dart:537, 566-577, 623-632).
- `active` (on default): rim edge becomes `VeyloColors.bone` at 1.5 px; icon filled; fill unchanged (widgets/glass.dart:573-575, 585, 600).
- `accent` (Play): fill lamp (same on hover); label and icon always `#000000` (no luminance rule); rim = sheen `rgba(255,255,255,0.45)` only, no edge; no blur (widgets/glass.dart:554-557).
- `danger`: fill `mixLamp(lamp, glass, 0.08)`, hover `rgba(210,58,58,0.22)`; label `VeyloColors.dangerText`, hover `#FFD7D2`; rim edge + sheen as default; blur (widgets/glass.dart:558-565).
- `confirmRed`: fill `VeyloColors.dangerRed`, label `#FFFFFF`, no rim, no blur (widgets/glass.dart:551-553).
- Shadow: `accent` and not disabled: `lamp` at alpha 0.30 blur 26 offset (0,10), hover alpha 0.44 blur 32; every other pill: `rgba(0,0,0,0.24)` blur 20 offset (0,8); 180 ms `VeyloCurves.out` (widgets/glass.dart:634-654).
- Motion: fill 140 ms; scale hover 1.03, pressed 0.94 (70 ms `Curves.easeOut` / 250 ms `VeyloCurves.spring`); `disabled` opacity 0.45, no scale; focus `VeyloFocus(radius: h/2)` (widgets/glass.dart:588, 680-696).

### VeyloTooltip, Keycap, LiftIn, KenBurnsImage
- Tooltip: Material `Tooltip`, wait 380 ms, below the target, vertical offset 10 (widgets/glass.dart:289-294). Theme: padding h10/v6, fill `rgba(16,17,22,0.94)`, radius 10, 1 px `VeyloColors.edge`, shadow `rgba(0,0,0,0.5)` blur 14 offset (0,4), text `VeyloText.ui(12.5, weight: 600, bone)` (main.dart:147-161).
- `Keycap(text)`: min width 30, height 28, padding h8, radius 7, fill `rgba(255,255,255,0.12)`, 1 px `rgba(255,255,255,0.22)`, text `VeyloText.ui(13, weight: 700, bone, height: 1.0)`. `small`: 22 / 22 / h6 / radius 6 / 12 px text. `dark`: fill `rgba(0,0,0,0.14)`, border `rgba(0,0,0,0.25)`, text `#000000` (widgets/glass.dart:788-813).
- `LiftIn`: fade in + translateY 8 -> 0, 280 ms `VeyloCurves.out` (widgets/glass.dart:711-730). `KenBurnsImage`: cover, default alignment (0,-0.4), scale 1.045 -> 1.0 over 9 s `Cubic(0.16,1,0.3,1)` unless `settle: false` (widgets/glass.dart:739-774).

### AmbientBackground (the room behind every page; bottom -> top)
- 1. Solid `VeyloColors.screen` (widgets/glass.dart:892).
- 2. Lamp glow: radial gradient, centre `Alignment(-0.4,-0.7)` (= 30% of width, 15% of height), radius 1.15 x shortest side, `lamp` at alpha 0.25 -> `#00000000`; recolours over 500 ms (widgets/glass.dart:893-908).
- 3. Artwork wash (only when `app.ambientUrlNotifier` is non-empty): the image, cover, decoded 96 px wide, opacity 0.44, image-blurred sigma 28 (clamp); 550 ms cross-fade between URLs. A blur of the image itself, not a backdrop blur (widgets/glass.dart:909-936).
- 4. Vignette: radial, centre `Alignment(-0.4,-0.6)` (30% / 20%), radius 1.25 x shortest side, stops `[0, 0.70, 1]`: `rgba(0,0,0,0)`, `rgba(0,0,0,0.56)`, `#000000` (widgets/glass.dart:937-950).

### PosterCard
- Art: aspect 2:3, width = `width` arg or the parent cell; radius 12; base fill `rgba(255,255,255,0.06)`; poster cover, aligned top-centre, decoded 320 px wide, 180 ms fade-in (widgets/glass.dart:865, 1038-1041, 1265-1266, 1305-1311).
- No poster: name centred, padding 12, `VeyloText.display(18, weight: 700, height: 1.15, color: rgba(255,255,255,0.6))` (widgets/glass.dart:1042-1055).
- Hover / `lifted: true` (with `animateMotion: true`, the default): translateY `-0.018 x card height` and scale 1.048, 280 ms `VeyloCurves.spring`. Pressed: scale 0.965, 75 ms `Curves.easeOut`. With `animateMotion: false` (Home shelves, TV) the card never moves or scales (widgets/glass.dart:1183, 1267-1276).
- Hover glare (only when `rimColor == null`): radial gradient centred on the pointer (`Alignment(nx, ny)`, start `(0,-1)`), radius 0.75 x shortest side, stops `[0, 0.32, 0.62]`: `mixLamp(lamp, #FFFFFF, 0.25)` at alpha 0.24, `rgba(255,255,255,0.05)`, `rgba(255,255,255,0)`; fades 220 ms `VeyloCurves.out` (widgets/glass.dart:1014, 1184, 1200-1229, 1390-1402).
- Rim `SpecularRimPainter(radius: 12)`: edge rest 1 px `rgba(255,255,255,0.10)`, raised `mixLamp(lamp, bone, 0.45)` at alpha 0.34 (tween 180 ms `VeyloCurves.out`); sheen `rgba(255,255,255,0.20)` rest, `rgba(255,255,255,0.34)` raised; `rimColor: c` -> edge `c` at 1.5 px, no sheen (widgets/glass.dart:1318-1345).
- Shadow: `rgba(0,0,0,0.3024)` (= 0.72 x 0.42) rest, `rgba(0,0,0,0.72)` raised; blur 24, offset (0,12); 220 ms `VeyloCurves.out` (widgets/glass.dart:1284-1302).
- Focus: `VeyloFocus(radius: 12)`; OK opens the title, media Play key plays it (widgets/glass.dart:1404-1411).
- Watched badge: top 6 / right 6, 24x24, radius 12, fill `rgba(0,0,0,0.72)`, 1 px `rgba(255,255,255,0.16)`, `Check` 14 bone (widgets/glass.dart:1058-1072).
- Progress (fraction > 0, not watched): bar on the bottom edge, full width, height 3, track `rgba(0,0,0,0.55)`, lit part `VeyloColors.bone` (not lamp); grows 0 -> fraction over 450 ms `VeyloCurves.out` when `animateMotion` (widgets/glass.dart:1232-1254).
- Caption overlay on the art ("Genre, rating"): not found. `overlayBuilder(context, hovered)` is an empty slot callers fill (Library's discard control) (widgets/glass.dart:1258-1260).
- Under the card (`showMetaBelow: true` only): 6 gap, one line `media.metaLine`, `VeyloText.ui(13, weight: 500, color: dust, tabular)`, ellipsis; no title line. `metaLine` / `metaLineTyped` are strings from the bridge JSON (`meta_line`, `meta_line_typed`); their wording is composed outside `lib` (widgets/glass.dart:1074-1084, 1366; bridge/veylo_bridge.dart:814-815).
- `lite: true` (TV): same art, badge and progress bar; 1 px `rgba(255,255,255,0.10)` border, fixed shadow `rgba(0,0,0,0.34)` blur 10 offset (0,6); no hover, glare or press; focus is the only motion (widgets/glass.dart:1088-1174).

### ShelfStrip + _StripArrow
- No heading inside `ShelfStrip`; callers place their own above it (section 4). Defaults `gap 16`, `height 266`; horizontal list, padding h `gutter` / v 14, unclipped (widgets/glass.dart:1424-1425, 1491-1499).
- Edge fade (alpha mask): on each side that can still scroll (4 px threshold) alpha 0 -> 1 across fraction `clamp(gutter/width, 0.02, 0.14)` of the strip width (widgets/glass.dart:1465-1466, 1503-1524).
- Arrows: at left 12 / right 12, vertically centred, built only for a side that can scroll; opacity 0, and 1 while the strip is hovered or the arrow has focus (180 ms). Click pages by `clamp(viewport*0.78, 240, 1400)` over 340 ms `VeyloCurves.out` (widgets/glass.dart:1475-1486, 1541-1566, 1600-1602).
- `_StripArrow`: 42x42 circle, fill `rgba(14,15,20,0.80)`, hover `rgba(242,239,234,0.94)` (160 ms); 1 px `VeyloColors.edge`; shadow `rgba(0,0,0,0.45)` blur 16 offset (0,6); `ChevronLeft`/`ChevronRight` 22, bone, `#000000` on hover; scale hover 1.08, pressed 0.94 (160 ms `VeyloCurves.out`); `VeyloFocus(radius: 21)` (widgets/glass.dart:1596-1643).

### FactPill, ScoresPill, GroupHead, SkeletonBox
- `FactPill`: height 34, radius 17, padding h 12 (arg), fill `rgba(255,255,255,0.08)`, rim edge `rgba(255,255,255,0.13)` + sheen `rgba(255,255,255,0.14)`; child text default `VeyloText.ui(14, weight: 600, bone, height: 1.0)`; no states (widgets/glass.dart:1654, 1660-1679).
- `ScoresPill`: one `FactPill(horizontalPadding: 13)`; entries in order IMDb, Tomatometer, Metascore, each = mark (height 15) + 6 + value `VeyloText.ui(14, weight: 700, tabular, height: 1.0)` in bone; values `imdb` as given, `N%`, `N`; hidden when all three are missing (widgets/glass.dart:1696-1753).
- Marks are bundled SVG assets, not drawn in code: `assets/ratings/imdb.svg`, `rotten-tomatoes-fresh.svg` when tomatometer >= 60 else `rotten-tomatoes-rotten.svg`, `metacritic.svg` (widgets/glass.dart:1706, 1721-1725, 1741).
- Separator between entries: 11, a 1x14 bar `rgba(255,255,255,0.16)`, 11 (widgets/glass.dart:1758-1766).
- `GroupHead`: row of `VeyloIcon(icon, size: 19, color: dust)` (stroke), 9, title `VeyloText.groupName`, [8, count `VeyloText.ui(14, weight: 600, color: rgba(242,239,234,0.45), tabular)`], spacer, optional `trailing` (widgets/glass.dart:1791-1810).
- `SkeletonBox`: fill `rgba(255,255,255,0.05)`, radius 12 default; a shimmer sweeps it in `rgba(255,255,255,0.08)` every 1400 ms, repeating; still on TV (widgets/glass.dart:1822, 1830-1844).

### VeyloSegmented (On/Off and other 2-4 way switches)
- Track: padding 3, fill `rgba(255,255,255,0.06)`, radius 24, 1 px `VeyloColors.edge`; outer height = item height + 6 + 2 = 48, or 40 with `compact: true` (widgets/glass.dart:1919-1926).
- Item: height 40 (compact 32), padding h 16 (compact 13), [icon 16, 6] label `VeyloText.ui(14 (compact 13), weight: 600, height: 1.0)`; width hugs content (widgets/glass.dart:2025-2051).
- Selected thumb: `VeyloColors.bone`, radius 20, a 1 px top-only border `rgba(255,255,255,0.65)`, shadow `#33000000` blur 8 offset (0,2); exactly the selected item's rect; slides (left and width) over 240 ms `VeyloCurves.slider` (widgets/glass.dart:1930-1955).
- Label colour: selected `#000000`; rest `VeyloColors.dust`; hover bone at alpha 0.78; tween 180 ms `VeyloCurves.out`. No pressed state; focus `VeyloFocus` per item, default radius 18 (widgets/glass.dart:2010-2017, 2029-2032).

## 2. Focus ring (widgets/veylo_focus.dart)

- Shown only for keyboard / remote focus (`onShowFocusHighlight`), never for hover or a mouse click, and only when the control has an activate callback (widgets/veylo_focus.dart:69-82).
- Scale: the whole control scales to 1.035 while highlighted, 140 ms, default (linear) curve (widgets/veylo_focus.dart:74-76).
- Ring: a foreground `Border.all(color: VeyloColors.bone, width: 2)` with corner radius = `radius`, drawn inside the control's bounds (the outer edge of the ring is the control's edge); no gap, no dark keyline, no glow, no layout shift. `FocusRingPainter`: not found at HEAD (widgets/veylo_focus.dart:77-84).
- `radius` default 18; callers pass their own (orb `size/2`, pill `h/2`, poster 12, tab 24) (widgets/veylo_focus.dart:16).
- Activate keys: Select, Enter, Numpad Enter, Game Button A, Space. Media Play and Play/Pause call `onPlay` where given (widgets/veylo_focus.dart:45-59).
- Focus moving off-screen scrolls it into view: 160 ms `Curves.easeOut`, alignment 0.5 (widgets/veylo_focus.dart:115, 129-130).
- `showsKeyboardHints` = not TV, not Android, not iOS (widgets/veylo_focus.dart:263-268). `TvTextGate`: on TV a text field stays read-only until OK; elsewhere always editable (widgets/veylo_focus.dart:315-339).

## 3. Top bar (widgets/top_bar.dart)

One bar at every width: there is no phone bottom bar and no separate phone layout at HEAD; controls and gutters shrink instead. Tabs sit in a blurred glass pill ("dock"); the selected tab shows icon + label on a lighter inner pill.

### Frame, scrims, scroll
- Mounted as `Positioned(top: 0, left: 0, right: 0, child: VeyloTopBarHost())` in the page stack, floating over the page (main.dart:539-544).
- Widget height `insets.top + 84 + 32` (`_barHeight` 84, `_smokeHeight` 32); the controls row is `Positioned(top: insets.top, left: insets.left, right: insets.right, height: 84)`, children vertically centred, inside a `BackdropGroup` (widgets/top_bar.dart:14-15, 77, 222-227, 361).
- Rest scrim (always): covers `0..insets.top+84`, vertical, stops `[insets.top/(insets.top+84), 1]`: `rgba(0,0,0,0.55)` -> `#00000000` (widgets/top_bar.dart:82-98).
- Scrolled layer: opacity 0 -> 1 over 180 ms `Curves.ease` when `app.pageScrolledNotifier` is true (pages set it at scroll offset > 4) (widgets/top_bar.dart:108-114; screens/home_screen.dart:77-78).
- Scrolled layer, non-TV = 3 backdrop-blur bands + smoke: band `0..insets.top+70` blur sigma 14 + `veyloSaturate140Matrix`; band `+70..+92` blur sigma 8; band `+92..+116` blur sigma 3; over them a vertical gradient on the full height, stops `[0, (insets.top + 0.58*116)/(insets.top+116), 1]`: `rgba(0,0,0,0.78)`, `rgba(0,0,0,0.52)`, `#00000000` (widgets/top_bar.dart:143-215).
- Scrolled layer, TV = gradient only (no blur), same stops: `rgba(6,6,8,0.88)`, `rgba(6,6,8,0.62)`, `#00000000` (widgets/top_bar.dart:118-137).
- The bar never moves on scroll except on TV: when `pageScrolled && !dockFocused` it slides up 0.6 of its height (220 ms `VeyloCurves.out`), fades to 0 (180 ms) and ignores pointers; it returns when a tab takes focus (widgets/top_bar.dart:1009-1029).

### Sizing and fit modes
- `trailingCount` = 2 with keyboard hints (not TV, not Android, not iOS), else 1; `slots = 4 + trailingCount + 1`; `dockChrome = 2*5 + 3*4 = 22`; `trailingChrome = 12*trailingCount + 4 + 4` (widgets/top_bar.dart:248-254; widgets/veylo_focus.dart:263-268).
- `gutter = clamp(VeyloLayout.gutter(width), 0, max(0, (width - (dockChrome + trailingChrome + slots*32))/2))`; `available = width - 2*gutter` (widgets/top_bar.dart:257-261).
- `controlSize = clamp((available - dockChrome - trailingChrome)/slots, 0, 48)`: 48 once `available >= 390` (desktop, 7 slots) or `>= 330` (Android/TV, 6 slots); it is the size of every tab, orb and the last-played disc (widgets/top_bar.dart:262-263).
- Modes, widest that fits wins, moving up needs 12 px spare (`_upgradeMargin`): `icons` (all tabs icon-only) < `active` (selected tab shows its label) < `hover` (hovered/focused tab also expands; the dock reserves the widest other label) < `hoverAndLastPlayed` (last-played pill shows text) (widgets/top_bar.dart:50-58, 324-344).
- Wordmark only in `hoverAndLastPlayed` with room for it (+12 hysteresis): text `Veylo` in `VeyloText.wordmark`, then 20 gap; left of the dock (widgets/top_bar.dart:19, 346-353, 396-399).

### The glass dock (tab pill)
- `GlassBox(borderRadius: 30, padding: EdgeInsets.all(5))` with all GlassBox defaults (blur, rim, shadow, lamp tint: section 1); inner height = `controlSize`, so the pill is 58 high at full size (widgets/top_bar.dart:16, 642-646).
- Pill width hugs its tabs: `sum(tab widths) + 3*4 + 2*5` (gap between tabs 4), capped at the reserved `dockWidth`; it grows as a hovered label expands, nothing beside it moves (widgets/top_bar.dart:17, 609-621, 636-641).
- Tabs, in order: Home `House`, Picks `Sparkles`, Library `Stack`, Settings `Sliders` (state/app_state.dart:10-25).
- Tab width = `controlSize + labelExtra * fraction`; `labelExtra = max(0, 13 + 22 + 8 + textWidth + 16 - controlSize)`; `fraction` = 1 for the selected tab (modes above `icons`), 0..1 for a hovered/focused tab (hover modes), else 0. Fully open tab = `13 | icon 22 | 8 | label | 16` (widgets/top_bar.dart:20-23, 288-299, 597-608).
- Selected indicator (the lighter inner pill): fill `rgba(255,255,255,0.14)`, radius 24, a 1 px top-only border `rgba(255,255,255,0.18)`; exactly the selected tab's rect (height `controlSize`); slides with `AnimatedPositioned` 260 ms `VeyloCurves.slider` (0 ms while a hover expansion is animating) (widgets/top_bar.dart:649-673).
- Hover/focus expansion: 220 ms, `Curves.easeOutCubic` (widgets/top_bar.dart:483-487, 513-517).
- Tab icon: `VeyloIcon(tab.iconName, size: min(22, controlSize))`, stroke only (never filled), x = `lerp((controlSize - icon)/2, 13, fraction)`; label at `x + icon + 8`, opacity = `fraction`, `VeyloText.ui(15, weight: 650, height: 1)`, 1 line (widgets/top_bar.dart:31, 747-752, 788-808).
- Colour of icon + label: `VeyloColors.bone` when selected or highlighted (hover or focus), else `VeyloColors.dust` (widgets/top_bar.dart:744-746).
- Tab background: highlighted and not selected `rgba(255,255,255,0.07)`, radius 24, 180 ms; otherwise `#00FFFFFF` (widgets/top_bar.dart:777-784).
- Pressed: scale 0.92 (60 ms down, 180 ms back, `VeyloCurves.out`). Keyboard focus: `VeyloFocus(radius: 24)`; a focused tab counts as highlighted (widgets/top_bar.dart:760-764, 773-776).
- Caption under a highlighted tab when its label cannot expand (modes `icons`/`active`): `GlassBox(strong: true, borderRadius: 12, padding: h12/v7)` holding the title in the tab label style, top-centre anchored 10 px below the tab's bottom-centre (widgets/top_bar.dart:562-592).
- Update dot (Settings tab, add-on updates > 0): 9x9 circle, fill lamp, 1.5 px border `rgba(0,0,0,0.5)`, at `top: 8, right: 8` of the tab (widgets/top_bar.dart:689-691, 810-828).
- TV: focusing a non-selected tab selects it after 380 ms (widgets/top_bar.dart:536-546).

### Right side (left -> right): [last-played pill, 12] [Keyboard orb, 12] Search orb
- `VeyloOrb(size: controlSize, icon: 'Keyboard', tooltip: 'Page shortcuts (?)')` only with keyboard hints; `VeyloOrb(size: controlSize, icon: 'Search', tooltip: 'Search (Ctrl+K)')` always (widgets/top_bar.dart:18, 434-450).
- Last-played pill (when `app.lastPlayedNotifier` has an item): `GlassBox(borderRadius: 28)`, padding LTRB `4, 4, (text ? 18 : 4), 4`; height `controlSize + 8` (56); width icon-only `controlSize + 8`, with text `min(280, controlSize + 4 + 18 + 12 + max(titleW, lineW))`; text only in `hoverAndLastPlayed` (widgets/top_bar.dart:24-28, 306-319, 419-431, 887-895).
- Disc (`controlSize` square): circle fill `rgba(255,255,255,0.06)`; ring track `rgba(255,255,255,0.10)` stroke 2 at radius `size/2 - 1.5`; progress arc `VeyloColors.bone` (not lamp), stroke 2, round cap, from -90 deg, sweep `2*pi*progress`, animated 0 -> value over 550 ms `VeyloCurves.out`; centre `VeyloIcon('Play', size: 17, color: bone, filled: true)` nudged 2 px right (widgets/top_bar.dart:899-925, 971-991).
- Pill text: 12 gap; title `VeyloText.ui(15, weight: 650, height: 1.15)`; 2 gap; line `VeyloText.ui(12.5, weight: 500, color: rgba(255,255,255,0.58), tabular, height: 1.15)` = resume context / `Carry on` / `Watch again` / `Next episode`; both 1 line, ellipsis (widgets/top_bar.dart:32-48, 928-950).
- Pill states: pressed scale 0.96 (100 ms); `VeyloFocus(radius: 28)`; tooltip `"<line>: <name>"`; no hover fill change defined here (widgets/top_bar.dart:870-884).

### Title page open
- Wordmark + dock are replaced by `VeyloOrb(icon: 'ArrowLeft', tooltip: 'Back (Esc)')` at default size (48), left-aligned; right-side controls stay. Swap: 190 ms, fade + scale 0.94 -> 1.0 (`VeyloCurves.out` in, `Curves.easeIn` out) (widgets/top_bar.dart:367-391).

### Phone / TV
- Phone bottom bar: not found. Narrow screens use the same row: gutters collapse first, then `controlSize` drops below 48 (icon = `min(22, controlSize)`), mode falls to `icons` (widgets/top_bar.dart:255-263, 747).
- TV: same bar; differences are the blur-free scrolled scrim, hide-on-scroll and focus-opens-tab above (widgets/top_bar.dart:118, 542, 1009).

## 4. Home (screens/home_screen.dart)

Page = one `CustomScrollView`: hero, Continue watching, catalog shelves, demo row, bottom inset (screens/home_screen.dart:115-274). The hero's picker is a glass tray of up to 4 poster thumbnails. TV replaces the whole page with `TvHome` (screens/home_screen.dart:84).

### Variables and breakpoints
- `gutter = VeyloLayout.gutter(w)`, `posterW = VeyloLayout.posterWidth(w)` (screens/home_screen.dart:86-87).
- Hero height = `clamp(h*0.64, min, 660) + insets.top + (textScale > 1 ? (textScale-1)*270 : 0)`; `min` = 620 when `w < 400`, 560 when `w <= 960`, else 440 (screens/home_screen.dart:15-22, 90-94).
- In the hero: `width = viewportWidth - horizontal insets`; `narrow = width <= 960`; `phone = width <= 430`; tray shown when picks > 1 (screens/home_screen.dart:629-632).
- Hero items: `tonightPicks` minus titles disliked at launch, first 4. No picks once Home has settled, or no add-ons: hero collapses to `insets.top + 116` and is empty (screens/home_screen.dart:25, 133-148).

### Hero backdrop, bottom layer -> top layer
- Image: `KenBurnsImage(settle: false, fadeIn: Duration.zero)` (default alignment `(0,-0.4)`, cover, no zoom); a new film cross-fades over 500 ms (`AnimatedSwitcher`); copy and buttons swap without animation (screens/home_screen.dart:660-670).
- Image alpha mask (`dstIn`), vertical, stops `[0, 0.54, 1]`: alpha 1, 1, 0: the lowest 46% dissolves into the ambient background behind the page (screens/home_screen.dart:648-659).
- Scrim A, horizontal left -> right, stops `[0, 0.44, 0.78]`: `rgba(0,0,0,0.84)`, `rgba(0,0,0,0.46)`, `rgba(0,0,0,0.10)` (screens/home_screen.dart:691-703).
- Scrim B over A, vertical top -> bottom, stops `[0, 0.28, 0.72, 1]`: `rgba(0,0,0,0.52)`, `rgba(0,0,0,0.0)`, `rgba(0,0,0,0.28)`, `rgba(0,0,0,0.72)` (screens/home_screen.dart:705-718).
- Both scrims share the same vertical alpha mask as the image, stops `[0, 0.54, 1]` alpha 1, 1, 0 (screens/home_screen.dart:676-687).
- Whole hero fades in 0 -> 1 over 180 ms once its art is decoded (screens/home_screen.dart:640-643).
- Loading (`_HeroSkeleton`): padding LTRB `gutter, 108, gutter, 34` + insets; vertical gradient, even stops: `rgba(255,255,255,0.03)`, `rgba(255,255,255,0.01)`, `#00000000`; centred `FindingRunner(lamp, scene: projector, width: 300, height: 104)` (screens/home_screen.dart:1116-1139).

### Hero copy: bottom-left column, max width 640
- Anchors: `left = gutter + insets.left`; `right = gutter + insets.right + (narrow ? 0 : trayWidth + 32)`; `bottom = narrow ? 170 : 34` (screens/home_screen.dart:724-731).
- 1. Logo box 400 wide x 120 high (108 when narrow), height times text scale; logo `BoxFit.contain` aligned bottom-left, decoded 800 px wide; click opens the title (screens/home_screen.dart:503, 784-804).
- 1b. No logo / load error: name bottom-left, `VeyloText.display(clamp(vw*0.054, 40, 62), weight: 800, height: 0.95)`, shadow `rgba(0,0,0,0.55)` blur 24 offset (0,4), max 2 lines, ellipsis (screens/home_screen.dart:966-984).
- gap 8 (screens/home_screen.dart:808).
- 2. Meta row: box height 24 (46 when phone, the `Wrap` may take 2 lines): `VeyloIcon('Star', size: 14, color: VeyloColors.amber, filled: true)`, 5, rating `VeyloText.ui(14.5, weight: 600, tabular)` in bone; star + rating omitted when rating is empty (screens/home_screen.dart:809-826).
- Facts after it: year, first genre, runtime, each `VeyloText.ui(14.5, weight: 600, color: rgba(242,239,234,0.82), tabular)`; separator before each (not before the first when there is no rating) = `·` with 9 px on both sides, `VeyloText.ui(14.5, weight: 600, color: rgba(242,239,234,0.38))` (screens/home_screen.dart:770-774, 827-851).
- gap 8 (screens/home_screen.dart:855).
- 3. Synopsis (always present): box height 50, max width 560, `VeyloText.ui(16, height: 1.48, color: rgba(242,239,234,0.84))` (weight 500) with shadow `rgba(0,0,0,0.65)` blur 14, max 2 lines, ellipsis; text = artwork tagline, else description (screens/home_screen.dart:562-564, 856-873).
- gap 12 (screens/home_screen.dart:875).
- 4. Action row: box height 56 (88 when phone and width < 360), `Wrap(spacing: phone ? 8 : 10, runSpacing: 8)`, vertically centred (screens/home_screen.dart:876-887).
- `VeyloPill(label: 'Play', icon: 'Play', accent: true, big: !phone, small: phone)` (label is always `Play`) (screens/home_screen.dart:889-899).
- `VeyloPill(label: 'Details', icon: 'Info', small: phone)` (default 48-high pill beside the 56-high Play) (screens/home_screen.dart:900-905).
- `VeyloOrb(icon: 'ThumbDown', size: phone ? 40 : 48, tooltip: 'Not for me')`, then `VeyloOrb(icon: 'ArrowRight', size: phone ? 40 : 48, tooltip: 'More picks')` (opens Picks) (screens/home_screen.dart:906-917).
- gap 8 (screens/home_screen.dart:921).
- 5. Reason line ("Because you saved ...", text from the core in `media.reason`): box height 38, reserved even when empty; `VeyloIcon('Sparkles', size: 13, filled: true)` coloured `mixLamp(lamp, rgba(242,239,234,0.55), 0.65)`, top padding 2.5; 6; text `VeyloText.ui(13, weight: 500, height: 1.38, color: rgba(242,239,234,0.54))`, max 2 lines (screens/home_screen.dart:922-958).

### Poster picker tray (`_heroRail`)
- Position: `bottom: 34`; wide: right edge at `gutter + insets.right` (copy's right edge is 32 px left of it); narrow: left edge at `gutter + insets.left`, under the copy (copy bottom 170 = 34 + 118 + 18) (screens/home_screen.dart:726-727, 746-757).
- Tray box: width `trayWidth = 4*thumbW + 46`, height 118; `thumbW = clamp((width - 2*gutter - 46)/4, 32, 68)`, so 318 x 118 at full size; the width is fixed even with 2 or 3 picks (thumbs start at the left) (screens/home_screen.dart:633-634, 751-755, 992).
- Tray glass: `GlassBox(borderRadius: 18, padding: EdgeInsets.all(8), backgroundOverride: rgba(16,17,22,0.56))`, other GlassBox defaults (blur, rim, shadow, lamp tint: section 1) (screens/home_screen.dart:988-991).
- Thumbs: gap 10; each `thumbW` x 102, poster cover decoded 160 px wide (screens/home_screen.dart:995, 1053-1054, 1078-1080).
- Thumb frame: 2 px border, radius 11 (image clip radius 9.5); selected border `VeyloColors.bone`, others `rgba(255,255,255,0.14)`; border/shadow animate 240 ms `VeyloCurves.out` (screens/home_screen.dart:1050-1062, 1077).
- Selected thumb adds shadow `rgba(0,0,0,0.65)` blur 30 offset (0,14); no scale, no lift (screens/home_screen.dart:1063-1071).
- Image opacity: selected 1.0, hovered 0.94, rest 0.56, 200 ms (screens/home_screen.dart:1073-1075).
- No poster: fill `rgba(255,255,255,0.08)`, name centred, padding 6, `VeyloText.display(11, weight: 700, color: bone)`, max 3 lines (screens/home_screen.dart:1081-1095).
- Input: click selects; click on the selected thumb opens its title; `VeyloFocus(radius: 12)`; tooltip = name. Dots, arrows, auto-advance timer: not found (screens/home_screen.dart:1001-1008, 1039-1049).

### Shelves below
- `_SectionHeader`: fixed-height box (default 56), content bottom-left with 4 px bottom padding; title `VeyloText.section` 1 line; optional subtitle 3 px below in `VeyloText.micro`; inside `gutter` horizontal padding (screens/home_screen.dart:252-258, 1427, 1435-1458).
- Continue watching (only if something was in progress at launch, else an 8 px spacer): padding top 8 / bottom 26; header height 38; `ShelfStrip(gutter: gutter, gap: 18, height: 214)`; empty text `Nothing to continue` (screens/home_screen.dart:164-174, 301-334).
- Continue card: fixed 312 x 176, radius 18, fill `rgba(255,255,255,0.06)`; shadow rest `rgba(0,0,0,0.42)` blur 28 spread 0 offset (0,12); hover `rgba(0,0,0,0.78)` blur 48 spread -12 offset (0,24); 260 ms `VeyloCurves.out`; no scale or lift; click opens the title; `VeyloFocus` (default radius) (screens/home_screen.dart:1185-1210).
- Card picture: artwork backdrop, else `m.backdrop`, else poster, cover; over it a vertical gradient, stops `[0.24, 0.64, 1.0]`: `rgba(0,0,0,0.04)`, `rgba(0,0,0,0.52)`, `rgba(0,0,0,0.92)` (screens/home_screen.dart:1214-1243).
- Card border (on top): 1 px `rgba(255,255,255,0.11)`, hover `rgba(255,255,255,0.22)`, radius 18 (screens/home_screen.dart:1401-1410).
- Episode chip at top 12 / left 12: height 24, padding h 9, radius 12, fill `rgba(10,11,14,0.82)`, 1 px `rgba(255,255,255,0.16)`, `VeyloText.ui(12, weight: 750, tabular)` (screens/home_screen.dart:1248-1267).
- Card text at left 16 / right 72 / bottom 16: name `VeyloText.display(22, weight: 750, height: 1.05)` with shadow `rgba(0,0,0,0.7)` blur 12, 1 line; 3; remaining text `VeyloText.ui(13, weight: 600, color: rgba(242,239,234,0.75), tabular)` (screens/home_screen.dart:1318-1356).
- Card play: right 14 / bottom 14, `VeyloOrb(icon: 'Play', size: 44, iconSize: 18, tooltip: 'Resume <name>', backgroundOverride: rgba(16,17,22,0.80))` (screens/home_screen.dart:1361-1371).
- Card remove at top 10 / right 10 (opacity 0, 1 on hover or armed, 160 ms): `VeyloOrb(icon: 'Trash', size: 36, iconSize: 17, backgroundOverride: rgba(10,11,15,0.78))`; armed: `VeyloPill(label: 'Remove', icon: 'Trash', confirmRed: true, small: true)`, 6, `VeyloOrb(icon: 'Close', size: 36, same background)` (screens/home_screen.dart:1269-1315).
- Card progress (fraction > 0): bar on the bottom edge, full width, height 3.5, track `rgba(0,0,0,0.55)`, lit part = lamp with glow `lamp.withValues(alpha: 0.65)` blur 10 (screens/home_screen.dart:1373-1397).
- Catalog row: bottom padding 26; header (56); strip height `posterW*1.5 + 32`; `ShelfStrip(gutter: gutter, gap: 16, height: ...)` of `PosterCard(media, width: posterW, animateMotion: false)`, max 40 cards (screens/home_screen.dart:29, 246-267, 398-419).
- Loading shelf: 7 `SkeletonBox(posterW x posterW*1.5)`, gap 16, padding `gutter` / 14 (screens/home_screen.dart:1475-1485).
- Shelf message: padding `gutter` / 14; `VeyloText.ui(15, color: dust)` (`Empty`); error: `VeyloIcon('Alert', size: 20, color: amber)`, 10, amber text (max 3 lines), `VeyloOrb(icon: 'Refresh', size: 38, tooltip: 'Try again')` (screens/home_screen.dart:442-469).
- No rows: padding LTRB `gutter, 24, gutter, 48`; `VeyloText.section` (`Could not load Home` / `No catalogs to show` / `No add-ons yet`); 12; `Wrap(spacing: 10, runSpacing: 8)`: `VeyloPill(label: 'Retry', icon: 'Refresh')` (error only), `VeyloPill(label: 'Open add-ons', icon: 'Stack')` (screens/home_screen.dart:189-222).
- Demo row after the last shelf, padding LTRB `gutter, 8, gutter, 56`: `GlassBox(borderRadius: 32, padding: LTRB 14,10,22,10)` with `VeyloIcon('PlayCircle', size: 36, bone)`, 14, `Test player` in `VeyloText.bodyStrong` over `Sintel, CC BY 3.0 Blender Foundation` in `VeyloText.credit`; `VeyloFocus` default radius (screens/home_screen.dart:234-241, 1499-1520).

### Lamp in these files
- Home calls `app.setLampSource(<hero backdrop URL>)` each time the shown hero film changes (only on the Home tab, no title or player open) (screens/home_screen.dart:614-621).
- Uses: Settings-tab update dot (widgets/top_bar.dart:814-821); reason-line sparkle `mixLamp(lamp, rgba(242,239,234,0.55), 0.65)` (screens/home_screen.dart:936-940); Continue-card progress fill + glow (screens/home_screen.dart:1378-1393); hero skeleton runner (screens/home_screen.dart:1132-1135); plus the Play pill (`accent: true`) and every `GlassBox` tint via glass.dart. The last-played ring is bone, not lamp (widgets/top_bar.dart:981).

### TV branch (`screens/tv_home.dart`)
- No action buttons, no tray; `AmbientBackground` is offstage; full-screen backdrop of the focused poster (cover, aligned top-right, 420 ms cross-fade) (screens/home_screen.dart:84; main.dart:498-503; screens/tv_home.dart:234-243).
- Scrims: horizontal left -> right, stops `[0, 0.42, 0.78]`: `rgba(6,6,8,0.94)`, `rgba(6,6,8,0.70)`, `rgba(6,6,8,0.0)`; then vertical, stops `[0.30, 0.56, 1.0]`: `rgba(6,6,8,0.0)`, `rgba(6,6,8,0.82)`, `rgba(6,6,8,0.98)` (screens/tv_home.dart:252-272).
- Copy box at `top: insets.top + 76, left: 48`, 520 x 176: logo box 360 x 70 bottom-left (fallback `VeyloText.display(34, weight: 800, height: 1.0)`); 10; facts (22 high) `VeyloText.ui(16, weight: 600, bone)` = year, 2 genres joined `", "`, runtime, `"★ rating"`, joined by 3 spaces; 6; synopsis (44 high) `VeyloText.ui(15, weight: 500, height: 1.45, dust)` 2 lines; 4; resume line (20 high) `VeyloText.ui(14, weight: 600, bone)` (screens/tv_home.dart:220-225, 276-346, 362).
- Shelves fill the bottom 48% of the height: gutter 48, row extent 247 = title (top padding 14, height 26, `VeyloText.display(20, weight: 700)`) + strip 207; `PosterCard(width: 118, animateMotion: false, lite: true)`, gap 16, vertical padding 12 (screens/tv_home.dart:25-29, 146-150, 430-458).

## 5. Title page (screens/title_screen.dart)

### Page structure, backdrop, scroll
- Layer order (bottom to top): app-level `AmbientBackground` (main.dart:503) → page-wide left reading scrim → vertical `SingleChildScrollView` (hero + body) → source sheet overlay. screens/title_screen.dart:879-902,1951
- Page-wide scrim (fixed, does not scroll): horizontal linear, stops 0.0 / 0.50 / 0.85 → rgba(0,0,0,0.80) / rgba(0,0,0,0.35) / rgba(0,0,0,0). screens/title_screen.dart:884-901
- Scroll view bottom padding `72 + viewPadding.bottom`. screens/title_screen.dart:904
- Hero box: full width, height `clamp(0.68 * screenH, 440, 680) + viewPadding.top`. screens/title_screen.dart:909-911
- Backdrop image: cover, alignment (0, -0.4), `KenBurnsImage(settle: false, fadeIn: 0)` (no zoom on this page); frames = backdrop + stills, rotated every 9 s with a 900 ms cross-fade. screens/title_screen.dart:100,787-792,949-969
- Parallax: image translated down by `scrollY * 0.28`, scrollY clamped to 0..320, clipped to the hero rect; no blur, no opacity change on scroll. screens/title_screen.dart:126,935-942
- In-hero scrim over the image: horizontal linear, stops 0.0 / 0.50 / 0.85 → rgba(0,0,0,0.55) / rgba(0,0,0,0.20) / rgba(0,0,0,0). screens/title_screen.dart:976-990
- Image + in-hero scrim share one vertical alpha mask (dstIn): stops 0.0 / 0.45 / 0.72 / 0.90 / 1.0 → alpha 1.0 / 1.0 / 0.60 (0x99) / 0.149 (0x26) / 0; the hero dissolves into the ambient + page scrim, no hard edge. screens/title_screen.dart:916-929
- Scrolling past 4 px calls `app.setScrolled(true)` (top bar reacts). screens/title_screen.dart:125
- Reveal: hero content fades opacity 0→1 in 220 ms once art is decoded (cap 900 ms); body fades 0→1 in 260 ms easeOutCubic; before that the body is a 320 px-high blank placeholder. screens/title_screen.dart:1012-1014,1499-1504,529-532
- Lamp: `app.setLampSource(frames.first)` on reveal — sampled from the first backdrop frame. screens/title_screen.dart:540
### Hero content
- Back orb: not found in this file (provided by the top bar; hero top padding reserves 96 px for it).
- Content block: bottom-left aligned, padding L/R `VeyloLayout.gutter(w)` + horizontal safe insets, top `96 + viewPadding.top`, bottom 12; max width 780. screens/title_screen.dart:996-1008
- Logo slot: fixed 460 w × 144 h, image `BoxFit.contain` aligned bottom-left (slot never resizes). screens/title_screen.dart:1023-1032
- Fallback title (no logo / logo error): `VeyloText.display(clamp(screenW * 0.056, 42, 74), weight 800, height 0.95, letterSpacing -1.4)`, bone, max 2 lines, ellipsis, bottom-left in the same slot. screens/title_screen.dart:2070-2080
- Tagline (optional): 12 px below logo, `VeyloText.ui(18, weight 500, italic, color rgba(242,239,234,0.86))`, max 2 lines. screens/title_screen.dart:1082-1101
- Gap 18 → fact row → gap 22 → action row. screens/title_screen.dart:1106,1240
- Fact row: single non-wrapping line, horizontally scrollable, gap 8; order: runtime (`Clock`), year (`Calendar`, tabular), kind (`Film`→"Film" / `Tv`→"Series"), genres (`Tag`, first 3 joined ", "), rank (`Trophy` bone, "#N today", tabular), certificate (text only, `VeyloText.ui(13.5, weight 800)`), series status (text only), then `ScoresPill(imdb, tomatometer, metascore)` last. screens/title_screen.dart:1115-1235
- Each fact = `FactPill(child: Row[VeyloIcon(size 16, color VeyloColors.dust), 6 px gap, Text])`; text style inherited from FactPill. screens/title_screen.dart:1120-1133
- Action row: single non-wrapping line, horizontally scrollable, gap 10. screens/title_screen.dart:1246-1249
- Order, film: `VeyloPill(label "Play"/"Resume", icon 'Play', accent: true, big: true)` → `VeyloOrb('Bookmark', active: saved)` → `VeyloOrb('ThumbUp', active: liked>0)` → `VeyloOrb('ThumbDown', active: liked<0)` → `VeyloPill("Already watched", icon 'EyeOff' or 'Check' when watched, active: watched)` → `VeyloOrb('Download', disabled while downloading)` → `VeyloOrb('Layers')` → `VeyloPill("Trailer", icon 'Clapper')` if clips exist. screens/title_screen.dart:1257-1474
- Order, series: Play pill (label "Play S1E1" / "Resume S1E1" / "Loading…", min width 196, disabled while loading with no episode) → Bookmark, ThumbUp, ThumbDown orbs → `VeyloPill("Mark series watched" / "Series watched", icon 'EyeOff'/'Check', active, min width 224, disabled until episodes exist)` → Trailer pill. No Download/Layers orbs for series. screens/title_screen.dart:1253-1286,1413-1425
- Orbs use default VeyloOrb size (no size arg); tooltips "Save to Library (S)" / "Saved to Library (S)", "Like"/"Liked", "Not for me", "Download best source", "Choose a source (O)". screens/title_screen.dart:1321-1409
- `_TitleStrip` (both rows): at screen width >= 700 plain horizontal scroll with `Clip.none`; below 700 hard-clipped plus an 18 px alpha fade (capped at 25% of row width) on whichever side has hidden content. screens/title_screen.dart:3481-3504
### Body
- Body padding: L/R gutter + safe insets, top 12; max width 1180, left aligned. screens/title_screen.dart:1493-1498
- Synopsis: `VeyloText.ui(17, weight 400, height 1.55, color VeyloColors.titleSynopsis)`, max width 760, no max-lines, no expand control. screens/title_screen.dart:1511-1524
- Studio idents row: 22 px below synopsis, 24 px high; up to 6 logos, each 104 × 24 box, contain, left aligned, 28 px gap, tinted with `VeyloColors.bone` at alpha 0.72 (srcIn); tooltip = studio name; row height animates 260 ms. screens/title_screen.dart:1530-1612
- Meta error: 20 px gap, `GlassBox(borderRadius: 20, padding 16 h / 12 v)` with `VeyloIcon('Alert', 18, VeyloColors.amber)`, 10 px gap, `VeyloText.meta`. screens/title_screen.dart:1623-1641
- Section order: seasons + episodes (series only) → Trailers & Clips → Cast → More like this → crew credits → collection. screens/title_screen.dart:1646-1940
- Gap before each section: seasons 28, trailers 32, cast 32, more-like-this 28, crew 28, collection 28. GroupHead→content gap: 12 (trailers, cast), 8 (more like this, collection). screens/title_screen.dart:1648,1761,1768,1832,1838,1866,1872,1891,1902,1915
### Series: seasons and episodes (no GroupHead)
- Season strip: horizontal list, height 196, gap 14. screens/title_screen.dart:1649-1655
- `_SeasonCard`: width 102; poster 2:3, outer radius 12 (image clip 11); border 1 px rgba(255,255,255,0.12) at rest, 2 px `VeyloColors.bone` when selected; selected card translated up 4 px (220 ms, `VeyloCurves.out`); placeholder fill rgba(255,255,255,0.06) with season number `VeyloText.display(24, 800, dust)`. screens/title_screen.dart:2440-2480
- Season count badge: top 6 / right 6, height 20, h-padding 6, radius 10, fill rgba(10,11,16,0.76), text `VeyloText.ui(10.5, weight 700, tabular)`; all watched → fill bone with `Check` icon size 11 black. screens/title_screen.dart:2482-2510
- Season progress (partly watched): 3 px bar at poster bottom, track rgba(0,0,0,0.55), fill = lamp. screens/title_screen.dart:2512-2527
- Season label: 6 px below, "Season N" / "Specials", `VeyloText.ui(13.5, weight 600)`, bone when selected else dust. No hover or focus styling defined. screens/title_screen.dart:2431,2535-2544
- Episodes are a grid, not a list: 12 px below the season strip; columns `clamp(floor(bodyW / 280), 1, 4)`; spacing 18 both ways; tile aspect (w/h) 0.92. screens/title_screen.dart:1680-1696
- `_EpisodeTile` container: radius 20; border 1 px: rest `VeyloColors.edge`, hover rgba(255,255,255,0.22), up-next episode `mixLamp(lamp, rgba(255,255,255,0.18), 0.55)`; shadow rest rgba(0,0,0,0.44) blur 26 offset (0,10), hover rgba(0,0,0,0.72) blur 42 offset (0,20); hover lifts the tile 3 px (220 ms, `VeyloCurves.out`). screens/title_screen.dart:2592-2641
- Tile fill (vertical gradient): normal `mixLamp(lamp, rgba(255,255,255,0.065), 0.04)` → rgba(255,255,255,0.032); up-next `mixLamp(lamp, rgba(255,255,255,0.08), 0.12)` → `mixLamp(lamp, rgba(255,255,255,0.035), 0.05)`. screens/title_screen.dart:2599-2622
- Thumbnail: 16:9, full tile width at top, wrapped in `VeyloFocus` (focus target, activates play); opacity 0.62 when watched and not hovered; fallback fill `mixLamp(lamp, #1A1C24, 0.12)` with episode number `VeyloText.display(44, 800, rgba(255,255,255,0.14))`. screens/title_screen.dart:2648-2684
- Thumbnail scrim: vertical, stops 0.0 / 0.35 / 0.65 / 1.0 → rgba(0,0,0,0.36) / rgba(0,0,0,0) / rgba(0,0,0,0.16) / rgba(10,11,15,0.86). screens/title_screen.dart:2687-2699
- Badges row at top 10 / left 10 / right 10: left = episode label chip (h 24, h-pad 9, radius 12, fill rgba(10,11,16,0.72), border rgba(255,255,255,0.14), `VeyloText.ui(11.5, 700, tabular)`); right = "Up next" chip (always that label; h 24, h-pad 10, radius 12, fill lamp, text `ui(11.5, 800, #000000)`) or "Watched" chip (same dark chip, h-pad 8, `Check` 12 + 4 px + `ui(11, 600)`). screens/title_screen.dart:2702-2803
- Play orb: left 10 / bottom 10, `VeyloOrb('Play', size 34, iconSize 15, accent: hovered, active: isNext && !hovered, backgroundOverride rgba(12,13,18,0.78) unless isNext or hovered)`. screens/title_screen.dart:2807-2820
- Episode progress: bar on the thumbnail's bottom edge (left 0 / right 0 / bottom 0), height 3, track rgba(255,255,255,0.14), lit part = lamp at `widthFactor = progress`; only when in progress and not watched. screens/title_screen.dart:2822-2840
- Text block padding 14/10/14/6: title `VeyloText.ui(15.5, weight 700)` 1 line (rgba(242,239,234,0.74) when watched, else bone; fallback "Episode N"); 4 px; overview `ui(13, weight 400, height 1.4, rgba(226,224,220,0.74))` 2 lines. Runtime: not found. screens/title_screen.dart:2849-2883
- Footer: top border rgba(255,255,255,0.06), padding 14/6/10/8; date `ui(12.5, weight 500, dust)`; then `VeyloOrb('Check', size 32, iconSize 14, active: seen, backgroundOverride rgba(255,255,255,0.05) when not seen)`, 6 px, `VeyloOrb('Layers', size 32, iconSize 14, backgroundOverride rgba(255,255,255,0.05))`. screens/title_screen.dart:2892-2940
- Loading (series, no episodes yet): 28 px gap then two `SkeletonBox(height: 56, borderRadius: 16)` 10 px apart. screens/title_screen.dart:1752-1756
### Trailers & Clips — `GroupHead(icon: 'Film', title: 'Trailers & Clips', count: n)`
- Horizontal strip height 196, gap 16, first 12 videos. screens/title_screen.dart:1762-1775
- `_VideoCard`: width 260; thumbnail 16:9 (260 × 146.25), radius 14 (clip 13), border `VeyloColors.edge` → `VeyloColors.sheen` on hover; shadow rest rgba(0,0,0,0.35) blur 16 offset (0,6), hover rgba(0,0,0,0.65) blur 28 offset (0,12); hover lifts 3 px (220 ms, `VeyloCurves.out`); placeholder #14151A. screens/title_screen.dart:2114-2146
- Thumbnail scrim: vertical rgba(0,0,0,0.15) → rgba(0,0,0,0.55). screens/title_screen.dart:2148-2157
- Play badge: centred 46 px circle, fill rgba(12,13,18,0.78), border `VeyloColors.edge`, filled `Play` icon 20 bone; hover: fill bone, icon black, scale 1.08 (180 ms). screens/title_screen.dart:2160-2182
- Kind chip (e.g. "Trailer"): top 8 / left 8, padding 8 h / 3 v, radius 10, fill rgba(10,11,16,0.78), border edge, `VeyloText.ui(11, weight 700, bone)`. screens/title_screen.dart:2186-2206
- Label: 8 px below, `VeyloText.ui(14, weight 600)`, 1 line. No keyboard-focus styling defined (plain GestureDetector). screens/title_screen.dart:2215-2220
### Cast — `GroupHead(icon: 'Users', title: 'Cast')` (no count)
- Horizontal strip height 242, gap 16, first 18 people; tap opens search for the name. screens/title_screen.dart:1833-1857
- `_CastCard`: width 124; portrait 2:3 (124 × 186), radius 12 (clip 11), border rgba(255,255,255,0.10) → `VeyloColors.sheen` on hover, hover lifts 3 px (220 ms); image top-aligned; fallback fill rgba(255,255,255,0.08) with first initial `VeyloText.display(28, 800, dust)`. screens/title_screen.dart:2258-2293
- Name: 8 px below, `VeyloText.ui(14, weight 600)` 1 line; role directly under, `VeyloText.ui(13, weight 500, dust)` 1 line. screens/title_screen.dart:2300-2312
### More like this — `GroupHead(icon: 'Sparkles', title: 'More like this')` (no count)
- Horizontal list, height `posterW * 1.5 + 28`, gap 16, `PosterCard(media, width: posterW)` with `posterW = VeyloLayout.posterWidth(screenW)`; plain ListView, not ShelfStrip (no arrow orbs). screens/title_screen.dart:783,1873-1883
### Crew credits (no GroupHead)
- `Wrap` of role groups, spacing 36, runSpacing 14; role label `VeyloText.ui(12.5, weight 600, dust)`; 4 px; names in a `Wrap` (spacing 10, runSpacing 4), max 5 per role. screens/title_screen.dart:2345-2364
- Name link: `VeyloText.ui(14.5, weight 600, bone)`; hover = underline with decoration colour rgba(242,239,234,0.5); click opens search. screens/title_screen.dart:2394-2403
### Collection — `GroupHead(icon: 'Stack', title: <collection name> or 'Collection', count: parts)`
- Same strip as More like this: height `posterW * 1.5 + 28`, gap 16, `PosterCard(width: posterW)`; shown only after extras have answered. screens/title_screen.dart:1901-1936
### Source picker sheet (`_SourceBottomSheet`)
- Full-screen overlay: backdrop blur sigma 12 + fill rgba(0,0,0,0.62); tap outside closes; sheet bottom-centred, max width 900, max height 82% of screen, slides in via `LiftIn(offsetY: 28, 220 ms)`. screens/title_screen.dart:2994-3012
- Sheet: top corners radius 28 (bottom square), `GlassBox(borderRadius: 0, strong: true)`; grab handle 40 × 4, radius 2, rgba(255,255,255,0.22), 10 px from top. screens/title_screen.dart:3014-3035
- Header: padding 20/12/16/12, bottom border `VeyloColors.divider`; title `VeyloText.groupName` 1 line ("<name> · <episode>"); `VeyloOrb('Close', size 40, autofocus)`. screens/title_screen.dart:3038-3067
- Loading: `FindingRunner(width 280, height 96)` centred, padding 20 h / 34 v. Empty: `FindingRunner(noir, 220 × 78)` + 10 px + "No sources found for this title." in `VeyloText.meta`. Error: padding 24, `VeyloText.ui(15, amber)`. screens/title_screen.dart:3072-3129
- Source list padding 16/14/16/24, row gap 8. screens/title_screen.dart:3136-3144
- Source row: padding 12/8/8/8, radius 18, fill rgba(255,255,255,0.05), border rgba(255,255,255,0.09); expanded: fill rgba(255,255,255,0.085), border `VeyloColors.edge` (160 ms). screens/title_screen.dart:3167-3202
- Row layout: 66 px badge column → 12 px → name/meta (expanded) → Info orb → Download orb → Play orb. screens/title_screen.dart:3210-3394
- Quality badge: h 24, h-pad 8, radius 12, fill bone, `VeyloText.ui(12, weight 800, #000000)`; HDR badge 4 px below: h 22, h-pad 7, radius 11, fill `lamp.withAlpha(0.25)`, border `lamp.withAlpha(0.6)`, `VeyloText.ui(11.5, weight 700)`. screens/title_screen.dart:3214-3285
- Name `VeyloText.ui(15, weight 600)` 1 line; meta "size · addon" `VeyloText.ui(13, weight 500, dust, tabular)` 1 line; non-direct sources at opacity 0.55 and not clickable. screens/title_screen.dart:3310-3348
- Orbs: `VeyloOrb('Info', size 36, iconSize 16, active: expanded)`, `VeyloOrb('Download', size 38, iconSize 17)`, `VeyloOrb('Play', size 40, iconSize 18, accent: true)`, 6 px gaps; Download/Play only for direct sources. screens/title_screen.dart:3357-3393
- Expanded details: 8 px below, full width, padding 10, radius 12, fill rgba(0,0,0,0.35), `VeyloText.ui(12.5, weight 400, height 1.45, VeyloColors.synopsis)`. screens/title_screen.dart:3397-3426
### Platform branches and lamp
- TV (`app.isTv`): only difference in this file is that the Play pill takes autofocus once revealed. No phone-specific layout beyond `VeyloLayout.gutter`/`posterWidth` and the `_TitleStrip` < 700 fade. screens/title_screen.dart:1258-1270
- Lamp uses in this file: season progress fill, up-next episode border + tile tint + "Up next" chip, episode progress line, HDR badge, FindingRunner. Hero pills/orbs take the lamp inside VeyloPill/VeyloOrb (glass.dart). screens/title_screen.dart:2517,2586,3079,3261

## 6. Library (screens/library_screen.dart)

### Page frame and header
- One `CustomScrollView`, no max-width centring: side padding = `VeyloLayout.gutter(width)` + horizontal safe-area insets; `contentWidth = clamp(width - 2*gutter - insets.horizontal, 240, 2400)`. `screens/library_screen.dart:174-177`
- Top padding = `96 + insets.top` (fixed, no phone variant); bottom spacer `64 + insets.bottom`. `screens/library_screen.dart:230,533`
- Header is a `Wrap` (spaceBetween, cross-axis end, spacing 16, runSpacing 10): `'Library'` in `VeyloText.title` left, stats line right; the stats line wraps under the title when it does not fit. `screens/library_screen.dart:238-244`
- Count = the stats line (no number beside the title): `VeyloText.ui(13.5, weight: 500, color: VeyloColors.dust, tabular: true)`, bottom padding 3; parts joined with `' · '`: `N film(s) watched`, `N series finished`, `N in progress`, `N saved`, `X GB/MB offline` (zero parts omitted). `screens/library_screen.dart:191-198,246-251`
- 14 below the header, then the toolbar. `screens/library_screen.dart:256`
- Ambient: the screen builds none of its own; it sits on the shared `AmbientBackground()` (no args) from `main.dart:503` and calls `app.setLampSource('')` on mount, which sets `ambientUrlNotifier = ''` (no artwork wash) and lamp = `VeyloColors.defaultLamp`. `screens/library_screen.dart:79` / `state/app_state.dart:467-473`

### Toolbar: filter pills + filter field
- One row when `viewportWidth > 680 && maxW >= 886`: `[Expanded(pill strip), 16, field]`, field width `clamp(maxW - 666, 220, 300)`. Otherwise a column: strip, 12, field (width = `maxW` when viewport <= 680, else `clamp(maxW, 220, 300)`). `screens/library_screen.dart:702-728`
- Pill strip: horizontal scroll (touch/mouse/trackpad drag, no scrollbar), padding LTRB(2,2,2,4), shifted x -2, 8 between pills; 7 pills in order `All, Movies, Series, In progress, Watched, Saved, Downloads`. `screens/library_screen.dart:18-24,667-685`
- `_FilterPill` box: height 40, horizontal padding 16, radius 20, label `VeyloText.ui(14, weight: 650, height: 1.0)`. `screens/library_screen.dart:867-881`
- Rest: fill `rgba(255,255,255,0.06)`, label `VeyloColors.dust`, rim `SpecularRimPainter(radius: 20, edgeColor: VeyloColors.edge, sheenColor: rgba(255,255,255,0.13))` (1 px edge + top sheen), no shadow. `screens/library_screen.dart:863,873,884-893`
- Hover: fill `rgba(255,255,255,0.11)`, label `VeyloColors.bone`, rim unchanged; fill and label colour animate 150 ms. `screens/library_screen.dart:863-880`
- Selected: fill `VeyloColors.bone`, label `#000000`, no rim, shadow `rgba(0,0,0,0.30)` blur 20 offset (0,6); no close icon, tapping a selected pill does nothing new. `screens/library_screen.dart:689,863,872-877,884-886`
- Pressed: scale 0.94 over 120 ms `Curves.ease`. Keyboard focus: the pill gains 2 px padding and a 2 px `VeyloColors.bone` border, radius 23 (the pill grows by 4 in each axis, so neighbours shift); Enter/Space activate. `screens/library_screen.dart:903-905,926-938`
- `_LibrarySearchField`: height 40, radius 20, animated 140 ms; rest fill `rgba(255,255,255,0.075)` + 1 px `rgba(255,255,255,0.11)`; focused fill `rgba(255,255,255,0.11)` + 2 px `VeyloColors.bone`. `screens/library_screen.dart:773-783`
- Field contents: `VeyloIcon('Search', size: 18, color: dust)` at left 14; text inset left 40 / right 36; text `VeyloText.ui(14, weight: 500, height: 1.0)` (bone), cursor bone; hint `'Filter library…'` same style in `VeyloColors.dust`. `screens/library_screen.dart:787-809`
- Clear button (only with a non-blank query): 32x32 hit box at right 4 holding `VeyloIcon('Close', size: 18, color: dust)`; no hover/focus state. `screens/library_screen.dart:771,814-832`
- Sort control: not found.

### Sections (in order) and grids
- Every section head is `GroupHead(icon, title, count)` with 26 above (28 for month groups) and 14 below: `('Download','Downloads')`, `('Bookmark','Saved')`, `('Clock','This week')`, `('Calendar', <month label>)`. `screens/library_screen.dart:277-283,306-311,469-470,499-500`
- Saved head trailing (when >= 2 saved): `VeyloPill(label: 'Pick from Saved', icon: 'Sparkles', small: true)`. `screens/library_screen.dart:312-321`
- Poster grid (Saved, month groups): columns `clamp(floor(contentWidth / 156), 2, 10)`, crossAxisSpacing 16, mainAxisSpacing 22, childAspectRatio 2/3; cell = `PosterCard(media, lifted: armed, rimColor: armed ? VeyloColors.dangerRed : null)` with no `width` and no `showMetaBelow` (nothing under the card). `screens/library_screen.dart:178,329-334,505-510,1417-1421`
- Poster overlay (`left 8, right 8, bottom 10`, fades in 170 ms `VeyloCurves.out` on hover or armed): 34x34 circle `rgba(10,11,15,0.84)`, shadow `rgba(0,0,0,0.45)` blur 14 offset (0,4), `SpecularRimPainter(radius: 17, edgeColor: rgba(255,255,255,0.16), sheenColor: rgba(255,255,255,0.20))`, icon `Trash` 16 bone (`Close` when armed, 140 ms switch). `screens/library_screen.dart:1431-1441,1507-1531`
- Armed poster adds, left of the orb (gap 6), an expanding pill: height 34, radius 17, padding h 10, fill `VeyloColors.dangerRed`, same shadow, `Trash` 14 white (only when overlay width >= 140) + 5 + label `'Unsave'`/`'Remove'` `VeyloText.ui(13, weight: 650, color: #FFFFFF, height: 1.0)`; busy = opacity 0.65. `screens/library_screen.dart:343,519,1444-1494`
- Arming rules (posters and week cards): disarm on scroll, Esc, tap outside, or 800 ms after the pointer leaves; confirm ignored for the first 250 ms; removal animates opacity -> 0 and scale -> 0.92 over 160 ms. `screens/library_screen.dart:96,216-223,1394,1411-1416,1427`
- This-week grid: columns `clamp(floor(contentWidth / 340), 1, 4)`, spacing 18 / 18, childAspectRatio 16/9. `screens/library_screen.dart:179,475-480`
- `_WeekCard` box: radius 18, base fill `rgba(255,255,255,0.06)`; rest shadow `rgba(0,0,0,0.42)` blur 32 offset (0,14); hover or armed: translateY -4, scale 1.02, shadow `rgba(0,0,0,0.78)` blur 48 offset (0,24), 240 ms `VeyloCurves.out`. `screens/library_screen.dart:1116-1132`
- Week card picture: backdrop (artwork backdrop, then `m.backdrop`, then poster) cover; scrim = vertical linear gradient, stops `[0.28, 0.58, 1.0]`, black at alpha `0.0 / 0.55 / 0.90`. `screens/library_screen.dart:1147-1165`
- Week card border (drawn on top): 1 px `rgba(255,255,255,0.12)` rest, 1 px `VeyloColors.sheen` hover, 1.5 px `VeyloColors.dangerRed` armed. No keyboard focus ring is defined for the card body (plain `GestureDetector`). `screens/library_screen.dart:1139-1140,1309-1313`
- Week card text block at `left 20, right 84, bottom 18`: when-label `VeyloText.ui(13, weight: 700, color: rgba(242,239,234,0.75))`; 3; title `VeyloText.display(26, weight: 800, height: 1.05)` 1 line ellipsis; 6; state row. `screens/library_screen.dart:1210-1229`
- State row: episode chip (height 22, padding h 8, radius 11, fill bone, `VeyloText.ui(12, weight: 700, color: #000000, tabular: true)`), 8, watched tick (20 px bone circle, `Check` 13 black), 8, text `VeyloText.ui(14, weight: 500, color: VeyloColors.synopsis)` = `'Watched'` / remaining resume text / `'Started'`. `screens/library_screen.dart:1093,1232-1264`
- Week card controls: play `VeyloOrb(icon: 'Play', size: 46, iconSize: 18, glass: false, backgroundOverride: rgba(16,17,22,0.78))` at right 16 / bottom 16 (not watched only); progress = bar on the card's bottom edge, full width, height 3.5, track `rgba(0,0,0,0.55)`, lit part = lamp, animating 0 -> fraction over 450 ms `VeyloCurves.out`. `screens/library_screen.dart:1272-1302`
- Week card discard at top 12 / right 12, opacity 0 until hover or armed (160 ms): `VeyloOrb(icon: 'Trash' -> 'Close', size: 36, iconSize: 17, glass: false, backgroundOverride: rgba(10,11,15,0.80))`; armed prepends `VeyloPill(label: 'Remove', icon: 'Trash', confirmRed: true, small: true)` + 6. `screens/library_screen.dart:1173-1204`
- Download rows: `GlassBox(borderRadius: 16, padding: LTRB(18,12,14,12))`, 8 between rows; title `VeyloText.ui(15, weight: 600)`, line 2 `'<subtitle> · <size>'` `VeyloText.ui(13, weight: 500, color: dust, tabular: true)`; right side `VeyloPill(label: 'Play', icon: 'Play', accent: true, small: true)`, 8, `VeyloOrb(icon: 'Trash', size: 38)`. `screens/library_screen.dart:596-640`
- Active download row: `GlassBox(borderRadius: 16, padding: LTRB(18,14,14,14))`, `VeyloPill('Cancel' | 'Dismiss', icon: 'Close', small: true)`; then 10 and a square-cornered bar: height 3, track `rgba(255,255,255,0.08)`, lit part = lamp at `widthFactor = downloaded/total`. `screens/library_screen.dart:548-587`

### Empty, loading, error
- `_EmptyCard`: full width, padding h 24 / v 34, radius 22, fill `rgba(255,255,255,0.04)`, `SpecularRimPainter(radius: 22, edgeColor: VeyloColors.edge, sheenColor: rgba(255,255,255,0.12))`; centred column: `FindingRunner(lamp, scene, 230x80)` (or `VeyloIcon(icon, size: 30, color: dust)` when no scene), 10, title `VeyloText.bodyStrong`, 4, subtitle `VeyloText.ui(13.5, weight: 500, color: dust)` centred, 14, optional small `VeyloPill`. `screens/library_screen.dart:959-993`
- Empty-card copy: Downloads `'No offline downloads yet'` (scene glider); Saved filter `'No saved titles yet'` / `'No saved titles match'` + pill `'Clear search'` (icon `Undo`, scene noir); filtered history `'No titles match this filter'` + pill `'Show all'` (icon `Undo`, scene noir). `screens/library_screen.dart:285-289,358-375,447-455`
- Nothing at all: 80 above, centred `FindingRunner(scene: projector, 240x84)`, 10, `'Nothing watched yet'` `VeyloText.ui(15, weight: 500, color: dust)`. `screens/library_screen.dart:418-436`
- Loading: 26 above, `Wrap` (spacing 18, runSpacing 18) of three `SkeletonBox(width: 320, height: 180, borderRadius: 18)`. `screens/library_screen.dart:403-414`
- Load error: 24 above, left-aligned `GlassBox(borderRadius: 28, padding: h 16 / v 10)` with `VeyloIcon('Alert', size: 18, color: amber)`, 10, message in `VeyloText.meta`. `screens/library_screen.dart:382-397`
- TV/phone: no layout branch on `isTv`; the only TV code is `TvTextGate` (field read-only until OK) and disabled text selection. Phone differences come only from the 680 toolbar breakpoint, the gutter and the column formulas. `screens/library_screen.dart:795-803`

## 7. Settings (screens/settings_screen.dart)

Refs: the last ref of each bullet is spelled out; bare `:N` inside a bullet is a line of the same file. No slider, no side rail and no modal dialog/sheet are defined in this file; blur comes only through `GlassBox` (group cards, dropdown menu).

### Page frame
- One vertical `ListView`; padding `EdgeInsets.fromLTRB(gutter, 92, gutter, 72) + insets` with `gutter = VeyloLayout.gutter(width)`: top is a fixed 92 below the safe inset (no phone variant); `scrollCacheExtent` 600 px. screens/settings_screen.dart:313
- Every list child is wrapped `Center > ConstrainedBox(maxWidth: 860) > Align(centerStart)`: a centred 860 px lane, content start-aligned, groups stretch to the lane width. screens/settings_screen.dart:1666
- No page background/ambient wash is painted here (not found in this file); scroll offset > 4 px calls `app.setScrolled(true)` (top bar reacts). screens/settings_screen.dart:183
- Header row: `Text('Settings', VeyloText.title)` left, version badge right, `spaceBetween`, baseline-aligned (alphabetic). screens/settings_screen.dart:317
- Version badge: text `v{version}`, `VeyloText.ui(13, weight: 600, color: dust, tabular: true)`; padding 11 h / 4 v; fill `rgba(255,255,255,0.06)`; radius 12; no border. screens/settings_screen.dart:323
- Vertical rhythm: header → 18 → category pills → 26 → [GroupHead → 10 → group card] repeated with 26 between sections. screens/settings_screen.dart:344 (:392, :411-413)
- Loading state: 28 gap then `SkeletonBox(height: 180, borderRadius: 22)` in place of all sections. screens/settings_screen.dart:386

### Category pills (`_NavPill`)
- Order (icon, label): `Sliders` All · `Users` Account · `Play` Playback · `Stack` Add-ons · `Tv` Display · `Lock` Privacy & About; selecting one filters sections (All shows every section). screens/settings_screen.dart:353
- Layout: width ≥ 700 → `Wrap(spacing: 8, runSpacing: 8)`; width < 700 → single horizontally scrolling `Row(spacing: 8)` with 2 px vertical padding. Never a side rail. screens/settings_screen.dart:374
- Geometry: height 40, horizontal padding 16, radius 20; content = icon 16 → 7 gap → label `VeyloText.ui(14, weight: 600, height: 1.0)`. screens/settings_screen.dart:1774
- Rest: fill `rgba(255,255,255,0.06)`, 1 px border `VeyloColors.edge`, icon + label `VeyloColors.dust`. screens/settings_screen.dart:1781
- Hover: fill `rgba(255,255,255,0.11)`, icon + label `VeyloColors.bone`, border unchanged; animated 160 ms. screens/settings_screen.dart:1773,1780
- Selected: fill solid `VeyloColors.bone`, no border, icon + label `#000000`; no lamp colour. screens/settings_screen.dart:1778
- Notification dot (Add-ons when updates > 0; Account when sync key needed): 6 gap then 7×7 circle; colour = lamp (Add-ons) or `VeyloColors.amber` (Account key needed); `#000000` when the pill is selected. screens/settings_screen.dart:1809 (:365-370)
- Focus: `VeyloFocus(radius: 20)`; no pressed state or scale defined here. screens/settings_screen.dart:1763

### Section heading + group card (`_SettingsGroup`)
- Headings are `GroupHead(icon, title)`: `Users` "Account & Sync" (:2511), `Play` "Playback" (:412), `Stack` "Add-ons" with `trailing: VeyloPill(label: 'Check updates' / 'Checking…', icon: 'Refresh', small: true)` (:583), `Tv` "Display & Discovery" (:1206), `Lock` "Privacy & About". screens/settings_screen.dart:1433
- Card: `GlassBox(borderRadius: 22, backgroundOverride: rgba(255,255,255,0.045))`, all other GlassBox defaults (backdrop blur, lamp tint, edge + sheen rim, shadow: section 1); no inner padding; children stretch full width; clipped to the radius, so sub-panel fills follow the rounded corners. screens/settings_screen.dart:1840-1842
- Divider between consecutive children: height 1, colour `rgba(255,255,255,0.075)`, full width (no inset); none before the first child. screens/settings_screen.dart:1846-1850

### Row (`_SettingRow`)
- Padding 20 h / 15 v. screens/settings_screen.dart:1915
- Title `VeyloText.ui(15, weight: 600)` (bone); 3 px gap; description `VeyloText.ui(13.5, weight: 400, height: 1.45, color: dust)`, unlimited lines. screens/settings_screen.dart:1882 (:1901-1909)
- Inline row badge (e.g. "Private default", "Active"/"Default"): beside the title in a `Wrap(spacing: 8, runSpacing: 4)`; padding 9 h / 2 v, fill `rgba(255,255,255,0.08)`, radius 11, `VeyloText.ui(11.5, weight: 700, color: dust)`. screens/settings_screen.dart:1884
- Row inner width ≥ 520: `Row[Expanded(copy), 16 gap, control]`, vertically centred, control max width = 0.64 × row inner width. screens/settings_screen.dart:1927
- Row inner width < 520: `Column[copy, 10 gap, control]`, start-aligned. No control → copy takes the full width. screens/settings_screen.dart:1921

### Controls
- On/Off: `VeyloSegmented<bool>(compact: true, value, options: [(true,'On',null),(false,'Off',null)])`; third tuple slot (icon) is always null. Variants: `('On','Always SDR')` (:1221), `('Auto','Copy','Off')` (:1246), `('Auto','Rec.709','P3')` (:1345), add-on tabs `('Link','Bundle','Stremio','Directory')` (:705). screens/settings_screen.dart:454
- Dropdown trigger (`_GlassDropdown`): height 40, min width 180, padding L16 / R12, radius 20; label `VeyloText.ui(14, weight: 600)` 1 line ellipsis → 10 gap → `Chevron` icon 16 `VeyloColors.dust` (no rotation when open). screens/settings_screen.dart:2075
- Dropdown trigger states: rest fill `rgba(255,255,255,0.08)` + 1 px border `rgba(255,255,255,0.11)`; hover or open fill `rgba(255,255,255,0.13)`; open border `VeyloColors.sheen`; 140 ms; `VeyloFocus(radius: 20)`. screens/settings_screen.dart:2079
- Dropdown menu: `GlassBox(borderRadius: 18, strong: true, padding: all 6)`, min width 210, max width 260, max height = available space clamped 140..320 (scrolls); right edges aligned with the trigger, 6 px gap below; opens upward (6 px above) when space below < 240 and space above is larger; entrance `LiftIn(offsetY: ∓4, 140 ms)`; tap outside closes, no scrim. screens/settings_screen.dart:2025 (:1975-1979, :2012-2018)
- Menu item: padding 12 h / 9 v (height not fixed: text + 18), radius 12, label `VeyloText.ui(13.5, weight: 500, color: bone)`; hover fill `rgba(255,255,255,0.08)`; selected fill `lamp.withValues(alpha: 0.16)`, weight 700, trailing `Check` icon 15 in lamp; selected item autofocused; `VeyloFocus(radius: 12)`. screens/settings_screen.dart:2150
- Text field (`_SettingsField`): height 40, max width = `width` arg (default 280; call sites 210/240/260/280/340/360/380), padding 15 h, radius 20, fill `rgba(255,255,255,0.075)`; text `VeyloText.ui(14, weight: 500)`, hint `VeyloText.ui(13.5, weight: 500, color: dust)`, cursor colour lamp; no leading icon, no clear button. screens/settings_screen.dart:2210
- Text field border: rest 1 px `rgba(255,255,255,0.11)`; focused 1.5 px solid lamp; 140 ms. No hover state. screens/settings_screen.dart:2216
- Masking: `obscureText: true` on add-on link (default), bundle, Stremio password, account password, recovery key, sign-in code; the only reveal affordance is a separate `VeyloPill(label: 'Show' / 'Hide', small: true)` next to the add-on link field (no in-field eye icon). screens/settings_screen.dart:733 (:740)
- Buttons are all `VeyloPill(small: true)` (account ones via `_AccountPill`, same args): neutral = no flag; primary = `accent: true`; destructive at rest = `danger: true`; armed confirm = `confirmRed: true`; toggled panel = `active: true`; `disabled: true` while busy / empty input. screens/settings_screen.dart:2310
- Two-step destructive pattern: `danger` pill ("Remove", "Delete account") or neutral ("Start over") is replaced in place by `Row[VeyloPill(confirmRed, icon: 'Trash'), 6 gap, VeyloOrb(icon: 'Close', size: 36)]`. screens/settings_screen.dart:1396 (:2705, :3592)
- Button groups in a row: `Wrap(spacing: 8, runSpacing: 8)`. Text link "Forgot password?": `VeyloText.ui(13.5, weight: 600, color: dust)`, padding 10 h / 8 v, no fill, no hover style. screens/settings_screen.dart:2912
- Status chip (`_StatusPill`): padding 9 h / 3 v, radius 11, optional icon 12.5 + 4 gap, `VeyloText.ui(11.5, weight: 700, tabular: true)`; tones ok = bg `rgba(46,204,113,0.16)` fg `#86EFAC`; warn = bg `rgba(245,197,24,0.18)` fg `VeyloColors.amber`; muted = bg `rgba(255,255,255,0.08)` fg dust. Used: "E2EE active"(`Lock`, ok), "Key needed"(`Alert`, warn), "Installed"(`Check`, ok), "Verification code: …"(ok). screens/settings_screen.dart:2256
- hw/sw decode chips: not found in this file (hardware decoding is a plain 3-way `VeyloSegmented`). screens/settings_screen.dart:1243

### In-card sub-panels and special rows
- Expanding drawer (add-on install, history import, recovery key, email sign-in, QR): full-width `Container`, padding all 20, fill `rgba(0,0,0,0.22)`, no radius/border; contents in `Wrap(spacing: 8, runSpacing: 8)` (email fields 10/10). screens/settings_screen.dart:660 (:1534, :2577, :2816)
- Drawer heading (add-ons): title `VeyloText.ui(15, weight: 600)`, 3 gap, sub `VeyloText.ui(13.5, weight: 500, color: dust)`, with the 4-way `VeyloSegmented` on the right via `Wrap(spaceBetween, spacing: 12, runSpacing: 10)`; 12 gap to the fields. screens/settings_screen.dart:667
- Note strip: padding 20 h / 12 v, fill `rgba(255,255,255,0.05)`, text `VeyloText.ui(13.5, weight: 500)`; account variant fill `rgba(46,204,113,0.11)` with `Check` icon 17 `#86EFAC` + 10 gap. screens/settings_screen.dart:1158 (:2984)
- Error strip: padding 20 h / 12 v, fill `rgba(255,110,95,0.14)`, `Alert` icon 17 + 10 gap + text `VeyloText.ui(13.5, weight: 500)`, both `#FFD2C8`. screens/settings_screen.dart:1171
- Monospace boxes: diagnostics = drawer fill `rgba(0,0,0,0.28)`, max height 220 scroll, 12 px mono, dust, line height 1.4 (:1638); recovery key = fill `rgba(0,0,0,0.45)`, radius 14, border `VeyloColors.edge`, padding 14 h / 12 v, 13.5 px mono w600 bone, letterSpacing 0.3 (:2593). Mono family: Menlo (macOS) / Consolas (Windows) / DejaVu Sans Mono (Linux) / monospace. screens/settings_screen.dart:26
- Add-on row (`_AddonRow`): padding 20 h / 14 v; name `VeyloText.ui(15, weight: 600)` + chips `v{ver}` and `Core` (padding 8 h / 2 v, fill `rgba(255,255,255,0.08)`, radius 10, `VeyloText.ui(11.5, weight: 600, color: dust)`), 2 gap, offers line `VeyloText.ui(13, weight: 400, color: dust)`; right side `Wrap(spacing: 8)` of `VeyloPill(small)`: "Update x" (`Refresh`, accent), "Configure" (`Sliders`), "Remove" (`Trash`, danger). Does not stack on narrow widths. screens/settings_screen.dart:3502
- Directory results: list max height 260, 1 px `VeyloColors.divider` separators (no inset), row padding 8 v, name `ui(14, weight: 600)`, offers `ui(12.5, weight: 400, dust)`, trailing "Installed" chip or `VeyloPill('Install', icon: 'Plus', small)`. screens/settings_screen.dart:1036
- Signed-in hero row: padding 20 h / 16 v; avatar 44×44 circle, fill `lamp.withValues(alpha: 0.22)`, 1 px border `lamp.withValues(alpha: 0.55)`, initial `VeyloText.display(19, weight: 700)`; 14 gap; name `VeyloText.ui(15.5, weight: 650)` + status chip; 3 gap; sub line parts joined by ` · `, `VeyloText.ui(13.5, weight: 400, dust, tabular)`; 14 gap; "Sync now" pill (`Refresh`). screens/settings_screen.dart:3165
- Signed-out block: padding 20 h / 16 v; blurb `ui(13.5, weight: 400, height: 1.45, dust)`; 12 gap; `Wrap(8, 8)` of `GoogleSignInButton` (white `#FFFFFF` pill, min height 40, radius 20, border `#747775`, 20 px mark, label 14 px w500 `#1F1F1F`; widgets/google_sign_in_button.dart:46) + pills "Email" (`Pen`) and "Sign in with a code" (`Grid`), `active` when their panel is open. screens/settings_screen.dart:2745
- QR panel: white `#FFFFFF` tile, padding 8, radius 16, side 176 (240 on TV); side-by-side with 20 gap when width ≥ side + 265, else stacked with 16 gap; body copy `ui(13.5, weight: 400, height: 1.45, dust)`. screens/settings_screen.dart:3360 (:3453)

### Platform / TV branches
- TV: text fields are wrapped in `TvTextGate` (read-only, no cursor until OK) and disable interactive selection; QR is 240 and its code is always shown (no Show/Hide pill). screens/settings_screen.dart:2223 (:3358-3360, :3415)
- Android only: "Scan code" pill in the link-sender; Google button busy label differs. Desktop OS switches change copy/rows only (native-player rows shown when `_nativePlayerAbout != null`), not styling. screens/settings_screen.dart:3097 (:493, :1254)
- "View licences" opens Material's stock `showLicensePage` (unstyled Material page, not Veylo chrome). screens/settings_screen.dart:1450

## 8. Search (screens/search_screen.dart)

### Overlay frame and background
- `SearchOverlay` is a full-screen layer, not a tab page: `Positioned.fill` inside `VeyloModalFocus`, mounted as `BackdropGroup(child: Stack([SearchOverlay()]))` while `app.searchOpen` and no theatre/player is active. `screens/search_screen.dart:222-223` / `main.dart:595-598`
- Open animation: 200 ms `VeyloCurves.out`, opacity 0 -> 1 and scale 0.985 -> 1.0. `screens/search_screen.dart:27-34,224-232`
- Layer 1: opaque `#000000`. `screens/search_screen.dart:236`
- Layer 2 (only when `app.ambientUrlNotifier` is non-empty): that image, cover, decoded at `memCacheWidth: 96`, opacity 0.36, under `ImageFilter.blur(sigmaX: 28, sigmaY: 28, tileMode: clamp)` (image blur, not backdrop blur). `screens/search_screen.dart:237-265`
- Layer 3: radial gradient, centre `Alignment(0, -1)`, radius 1.3, colours `#00000000` -> `rgba(0,0,0,0.55)` -> `rgba(0,0,0,0.90)`, no explicit stops (even: 0, 0.5, 1). `screens/search_screen.dart:266-280`
- Head and body each centred with `maxWidth: 1280`; head padding LTRB(`gutter + inset.left`, `24 + inset.top`, `gutter + inset.right`, 0); body is a vertical scroll view with padding LTRB(`gutter + inset.left`, 20, `gutter + inset.right`, `48 + inset.bottom`); `gutter = VeyloLayout.gutter(width)`. `screens/search_screen.dart:195,285-294,437-447`
- Breakpoints: only one, Films/Series side by side when `width - insets.horizontal >= 700` and both groups exist. Narrow/phone variant of the head: not found (field is 76 high at every width). `screens/search_screen.dart:217-220,301`

### Head row
- Order: `[Expanded(field)]`, 12, Vibe pill (omitted when `app.aiFailed`), 10, `VeyloOrb(icon: 'Keyboard', tooltip: 'Page shortcuts (?)')`, 10, `VeyloOrb(icon: 'Close', tooltip: 'Close (Esc)')`; both orbs default size and always shown (no keyboard-hints / platform check). `screens/search_screen.dart:295-430`
- Field: height 76, clipped to radius 38, `GlassBox(borderRadius: 38, padding: LTRB(24,0,14,0))` stretched to the full 76 (default blur/fill of GlassBox). `screens/search_screen.dart:300-323`
- Field border: rest `borderColor: VeyloColors.edge, borderWidth: 1`; text focus `borderColor: lamp, borderWidth: 1.5`; no other focus ring. `screens/search_screen.dart:312-317`
- Leading icon: `VeyloIcon('Search', size: 28, color: bone)`; vibe mode `VeyloIcon('Sparkles', size: 28, filled: true)`; then 14. `screens/search_screen.dart:326-334`
- Text: `VeyloText.display(34, weight: 700)` (bone), cursor = lamp; hint `'Search'` / vibe `'Describe a vibe or plot…'` in `VeyloText.display(34, weight: 700, color: rgba(242,239,234,0.35))`. `screens/search_screen.dart:339-361`
- Clear button (query non-empty): `VeyloOrb(icon: 'Backspace', size: 42, glass: false, tooltip: 'Clear')` at the right inside the field. `screens/search_screen.dart:376-386`
- Searching indicator `_SweepBar` on the field's bottom edge: height 2.5, segment width 36% of the field, horizontal gradient `lamp α0 -> lamp -> lamp α0`, x from `-barW` to field width, linear, 1000 ms, repeating. `screens/search_screen.dart:390-396,829-869`
- Vibe pill: `VeyloPill(label: 'Vibe', icon: 'Sparkles', accent: _vibeMode, tooltip: 'On-device semantic search by mood, plot or vibe')`, default size; off = plain pill, on = `accent` variant; toggling re-runs the query. `screens/search_screen.dart:403-417`
- Behaviour: field focused on open; debounce 280 ms (vibe 420 ms); Enter re-runs at once and stores queries of >= 2 chars (does not open the best match). `screens/search_screen.dart:67,107,363-373`

### Empty query: recents
- Shown when there are past queries or recent items: `Wrap(spacing: 8, runSpacing: 8, cross-axis centre)` of up to 8 query chips followed by the clear control. `screens/search_screen.dart:480-486`
- Chip: height 40, padding LTRB(12,0,15,0), radius 20, fill `rgba(255,255,255,0.075)`, 1 px `VeyloColors.edge`; `VeyloIcon('History', size: 17, color: dust)`, 8, text `VeyloText.ui(14, weight: 600)` (bone). `screens/search_screen.dart:497-516`
- Chip states: click cursor only; hover, pressed and keyboard-focus states not found (bare `GestureDetector`); no per-chip remove. `screens/search_screen.dart:487-490`
- Clear-all at the end of the wrap: `VeyloOrb(icon: 'Trash', size: 38, glass: false, tooltip: 'Clear history')`; armed it becomes `VeyloPill(label: 'Clear', icon: 'Trash', confirmRed: true, small: true)` + `VeyloOrb(icon: 'Close', size: 36)`. `screens/search_screen.dart:520-547`
- Shelf 1: 24, `GroupHead(icon: 'History', title: 'Recent')`, 12, horizontal list height 236, 16 between cards, up to 10 `PosterCard(media, width: 132, showMetaBelow: true)`; plain `ListView` (no ShelfStrip arrows/fades). `screens/search_screen.dart:550-568`
- Shelf 2, same metrics: `GroupHead(icon: 'Sparkles', title: 'From your picks')`, up to 10 of `app.tonightPicks` not already in Recent. `screens/search_screen.dart:472-476,569-587`

### Results
- "Best match" card: shown when not in vibe mode, results exist and `top_rank <= 3`; wrapped in `LiftIn` (defaults), 24 below; that item is removed from the groups. `screens/search_screen.dart:199-205,673-682`
- Card shell: `ClipRRect(24)` around `GlassBox(borderRadius: 24)` (no padding arg), full width; hover = translateY -2, 220 ms `VeyloCurves.out`; whole card is one tap target; keyboard focus, pressed state and buttons inside: not found. `screens/search_screen.dart:902-916`
- Card backdrop (`m.background` when non-empty): from x = 220 to the right edge, full height, cover, decoded 640 wide, opacity 0.62, alpha-masked (`dstIn`) by a horizontal gradient alpha 0 at 0.0 -> alpha 1 at 0.45. `screens/search_screen.dart:919-938`
- Card content: padding 18 all round; poster 100x150, radius 12 (`FallbackImage(sources: m.posters, cacheWidth: 240)`); 20; text column max width 620 (card is 186 tall unless the text is taller). `screens/search_screen.dart:939-957`
- Badge: height 26, padding LTRB(9,0,11,0), radius 13, fill `mixLamp(lamp, rgba(16,17,22,0.72), 0.20)`, 1 px border `mixLamp(lamp, rgba(255,255,255,0.16), 0.45)`; `VeyloIcon('Star', size: 13, color: lamp, filled: true)`, 6, `'Best match'` `VeyloText.ui(12, weight: 700, color: bone)`. `screens/search_screen.dart:962-1012`
- Card text: 6, title `VeyloText.display(34, weight: 800, height: 1.04)` (no line cap); 4, `m.metaLineTyped` in `VeyloText.meta`; 8, description `VeyloText.ui(15, weight: 400, color: VeyloColors.synopsis)` max 2 lines, ellipsis. `screens/search_screen.dart:1014-1036`
- Groups ordered movie, series, anime, other; heads `GroupHead(icon, title, count)` = `Film`/`'Films'`, `Tv`/`'Series'`, `Blossom`/`'Anime'`, `Grid`/capitalised kind (or `'Other'`); 14 between head and grid. `screens/search_screen.dart:207-216,758-779`
- Side by side (>= 700 and both present): `Row(top-aligned)[Expanded(Films), 40, Expanded(Series)]`, no spacer after that row; every other group stacked full width with 24 after it. `screens/search_screen.dart:683-696`
- Grid in a group: columns `clamp(floor(availableWidth / 144), 2, 8)`, crossAxisSpacing 16, mainAxisSpacing 22, childAspectRatio 0.58; cell = `PosterCard(media, showMetaBelow: true)` with no `width`. `screens/search_screen.dart:782-804`
- Vibe results: `GroupHead(icon: 'Sparkles', title: 'Vibe matches', count)`, 14, the same grid (no Best match card, no kind split). `screens/search_screen.dart:651-658`
- Dimming of stale results while a newer query runs: not found.

### Loading, empty, error
- Loading (standard, no results yet): `Wrap(spacing: 16, runSpacing: 22)` of 8 `SkeletonBox(width: 132, height: 198, borderRadius: 12)`. `screens/search_screen.dart:667-669,806-815`
- Loading (vibe): centred `FindingRunner(lamp, scene: CinemaScene.orbit, width: 280, height: 98)`, 72 above. `screens/search_screen.dart:594-608`
- No results: centred, 64 above, `FindingRunner(lamp, scene: CinemaScene.noir, width: 240, height: 84)`, 10, text `VeyloText.ui(15, weight: 500, color: dust)`: `'No results'`, `'No add-on can search'` (0 catalogs), vibe `'No matching vibes in your catalog yet'`. `screens/search_screen.dart:625-649,724-753`
- Error / add-on offline (standard): 20 above, `GlassBox(borderRadius: 28, padding: LTRB(16,6,8,6))`: `VeyloIcon('Alert', size: 18, color: amber)`, 10, `'Search unavailable'` or `'<names> offline'` in `VeyloText.meta`, 8, `VeyloOrb(icon: 'Refresh', size: 36, glass: false)`. `screens/search_screen.dart:697-723`
- Error (vibe): `GlassBox(borderRadius: 28, padding: h 18 / v 12)`, same icon, 10, raw error text in `VeyloText.meta`; no retry orb. `screens/search_screen.dart:610-622`
- TV/phone: no `isTv` branch, no `TvTextGate`, no width-dependent sizes in this file besides the 700 column rule and `VeyloLayout.gutter`.

## 9. Player HUD (screens/player_screen.dart)

All bare `:N` refs are `screens/player_screen.dart:N`. Shared-widget internals (GlassBox, VeyloOrb, VeyloPill, Keycap, VeyloFocus) are in sections 1-2; only call-site args here. VeyloPill flags used in this file are named `accent` (lamp-filled), `active` (selected), `small` (dense), `disabled`.
### Visibility, scrims, glass mode
- Canvas: `#000000` behind video; transparent when the native picture is a surface below Flutter. :4193
- `visible = chromeVisible || sheet open || scrubbing || (!isTv && (!playing || error || !loaded))`; so on desktop/phone the HUD stays up while paused/loading, on TV it does not. :3920
- Auto-hide: 3 s after last poke, only if playing, no sheet, not scrubbing (TV: also root has primary focus). Mouse-move pokes throttled to one per 200 ms. Cursor = `none` while hidden. :3780 :3772 :4190
- Scrims (one layer, fades 0↔1 in 280 ms `VeyloCurves.out`, pointer-ignored): top band height 152, vertical linear `rgba(0,0,0,0.58)` → `rgba(0,0,0,0)`; bottom band height 152, `rgba(0,0,0,0)` → `rgba(0,0,0,0.64)`; two stops each (0, 1); nothing between the bands. :4296 :4302 :4315
- Glass mode: `_useGlassBlur` = false on TV and whenever the Rust player draws below Flutter (`NativeVideo.textureId == null`: Wayland subsurface, Android SurfaceView, Windows child window, macOS layer); then every GlassBox here gets `blur: false, backgroundOverride: rgba(16,17,21,0.86)`. Blur is kept only for libmpv / X11 texture mode. :3236 :3244 :3928
- Compact layout: `Platform.isAndroid && safeWidth < 660` (safeWidth = viewport width − horizontal insets); `bottomRowOffset` = 48 compact, else 0. No other width breakpoints. :3939
- All positions add `MediaQuery.viewPadding` insets. :3936
### Top bar
- Positioned top 20, left 20, right 20. Hide: slide to `Offset(0,-0.35)` of own height, 260 ms `VeyloCurves.out`, + opacity 240 ms linear. :4709 :4719 :4724
- Back: `VeyloOrb(icon:'ArrowLeft', glass:false, tooltip:'Back (Esc)')` default size; then gap 10. :4727 :4734
- Title: `VeyloText.display(22, weight:700, height:1.15)`, 1 line, ellipsis; gap 2 below. :4745 :4751
- Subline: `Wrap(spacing:8)` of: episode subtitle `VeyloText.ui(13, weight:500, color: rgba(242,239,234,0.72))`; `· quality` same style; `· HDR` `ui(13, weight:700, color: lamp)`; `· size` same as subtitle + tabular. :4752 :4758 :4788 :4797
- Right actions, left→right, all `VeyloOrb(glass:false)` default size, no gap between neighbours, `active:` = its sheet is open: [sleep badge + gap 8] · `Stack` Episodes (if episodes) · `Film` Trailers & Clips (clips > 1) · `Layers` Switch source (sources > 1) · `List` Chapters (chapters ≥ 2) · gap 12 (only if any of those four) · `Gauge` speed · `Pip` (Android + PiP supported) · `Moon` sleep (also active while a timer runs) · `Sliders` picture (also active when any picture value ≠ 0) · gap 12 · `Keyboard` shortcuts · gap 4 · `Info`. :4877-5014
- Sleep badge (only while a timer runs): `GlassBox(borderRadius:999, lamp:lamp, padding h12 v7)`; `BreathingMoonIcon(size:16)` + gap 6 + label `ui(13, weight:650, bone, tabular)`. :4826 :4844 :4858
- Compact: the right actions become one `Flexible(flex:2)` horizontally scrolling row. :3955
### Centre transport (play/pause lives here, not in the bottom bar)
- Shown only when loaded and no error; centred in the safe area. Hide: scale 0.94, 240 ms `VeyloCurves.out`, + opacity 220 ms. :5025 :5032 :5037
- Row: `VeyloOrb(icon:'Rewind10', glass:false, size:54, iconSize:30)` · gap 52 · centre play · gap 52 · `VeyloOrb(icon:'Forward10', glass:false, size:54, iconSize:30)`. Skip amount ±10 s. :5049-5083
- Kick on seek: orb rotates `direction × 0.34 rad` → 0 over 260 ms `VeyloCurves.out`. :6225-6229
- Centre play: 84×84 circle; fill rest `rgba(10,11,15,0.42)`, hover `rgba(18,19,24,0.58)`; border 1 px `VeyloColors.edge`, hover `VeyloColors.sheen`; colour change 160 ms. :6675-6685
- Centre play scale: rest 1.0, hover 1.06, pressed 0.91; 70 ms `Curves.easeOut` going down, 240 ms `VeyloCurves.spring` otherwise. Focus: `VeyloFocus(radius:42)`. :6671-6673 :6657
- Icon `Pause`/`Play`, size 44, `VeyloColors.bone`, `filled:true`; swap 200 ms: rotate 0.92→1.0 turns + scale 0.84→1.0 + fade. :6689-6704
### Bottom bar
- Positioned left 24, right 20, bottom 16. Hide: slide `Offset(0,0.35)`, 260 ms `VeyloCurves.out`, + opacity 240 ms. :5095-5111
- Wide: one Row = timeline (Expanded) then actions. Compact: Column (right-aligned) = timeline row, then actions in a horizontal scroll row. :3959-3972
- Timeline row: elapsed label (box width 58, centred) · gap 8 · scrubber (Expanded) · gap 8 · remaining label (box width 62, centred, text `-m:ss`). :5141-5216
- Labels: elapsed `ui(13, weight:600, bone, tabular)`; remaining `ui(13, weight:600, dust, tabular)`. Format `h:mm:ss` when h > 0, else `m:ss` (minutes unpadded). :5152 :5209 :3870
- Actions, left→right: gap 6 · `Headphones` audio · `Subtitles` · `Resize` fit/fill · `Expand` fullscreen (`active` when fullscreen) · `Audio`/`Muted` mute · volume slider · [gap 8 + `VeyloPill(label:'Next' or 'Next clip', icon:'Next', small:true)`]. Orbs are `VeyloOrb(glass:false, size:42)`, no gaps between them. :5222-5322
### Seek bar (`_ScrubberBar`)
- Hit area: full width × 36; tap seeks, horizontal drag scrubs and commits on release; cursor `click`. :6837 :6822-6835
- Track height 3.0 rest → 5.5 on hover or drag, 120 ms `VeyloCurves.out`; corner radius = height / 2; vertically centred. :6842 :6935
- Paint order: track `rgba(255,255,255,0.18)`; buffered (0→buffered) `rgba(242,239,234,0.36)`; hover preview (played→pointer, only when pointer is ahead) `rgba(242,239,234,0.22)`; played (0→played) = `lamp` unmodified; skip segments (intro/recap) `rgba(242,239,234,0.58)`, min width 2, drawn over the played fill. :6942 :6955 :6966 :6980 :6985-6992
- Chapter marks: 1.5 px vertical line, `rgba(12,12,15,0.74)`, spanning the track height; chapters starting ≤ 0.5 s or ≥ duration are skipped. :7004-7009
- Thumb: always drawn; 14 circle `VeyloColors.bone`; scale 0.85 rest, 1.2 hover, 1.35 drag (150 ms `VeyloCurves.spring`); shadow `rgba(0,0,0,0.6)` blur 6; on hover/drag adds glow `lamp.withValues(alpha:0.45)` blur 10 spread 2; left = `clamp(w×played − 7, 0, w − 14)`. :6866-6890
- Hover bubble: bottom edge 30 above the bottom of the 36 box; max width 96 (200 when inside a chapter), centred on the pointer, clamped to the bar; padding h10 v4; fill `rgba(12,12,15,0.90)`; radius 10; border 1 px `rgba(242,239,234,0.18)`; optional chapter title `ui(12, weight:600, bone)` 1 line, then time `ui(12, weight:600, bone, tabular)`. Thumbnail preview: not found. :6764-6799
### Volume (`_VolumeSlider`)
- Box 78×36; range 0..130; track 78 wide, height 3.0 rest / 4.5 hover, radius 3, `rgba(255,255,255,0.22)`; fill = `lamp`, or `VeyloColors.amber` when value > 100. :6345 :6358-6368
- Thumb 11 circle `VeyloColors.bone`, shadow `rgba(0,0,0,0.55)` blur 4, scale 1.2 on hover (120 ms); left = `clamp(78×frac − 5.5, 0, 67)`. :6373-6387
### Sheets (audio, subtitles, sources, episodes, clips, chapters, speed, sleep, picture, details, shortcuts)
- One floating panel, never a full-screen modal or scrim: Positioned right 20, bottom 74 + bottomRowOffset; maxWidth `clamp(safeWidth − 40, 0, 420)`; maxHeight `viewportH − vertical insets − 180 − bottomRowOffset`. :5334-5380
- Shell: `GlassBox(borderRadius:24, strong:true, blur:glassBlur, backgroundOverride:glassFill)` inside `VeyloModalFocus`. :5367 :5382
- Enter 180 ms `VeyloCurves.out`, exit 130 ms `Curves.easeIn`: fade + scale 0.96→1.0 anchored bottom-right + slide from `Offset(0,0.05)`. :5337-5360
- Header: padding L20 T12 R14 B12; bottom border 1 px `VeyloColors.divider`; title `VeyloText.groupName`; right `VeyloOrb(icon:'Close', size:38, autofocus:true)` (default glass). Body: scroll view, padding 8. :5391-5446
- Option row (`_PlayerOptionRow`): padding h12 v10, radius 16, no fixed height, no dividers; fill selected `lamp.withValues(alpha:0.16)`, hover `rgba(255,255,255,0.07)`, rest transparent; label `ui(15, weight:600, bone)` (dust when disabled) 1 line; second line `ui(13, weight:400, dust)` 1 line; selected mark `VeyloIcon('Check', size:18, color:lamp)` at the right. :6579-6621
- Stepper / toggle row: margin v3, padding h12 v8, fill `rgba(255,255,255,0.04)`, radius 16; label `ui(14, weight:600)`; stepper = `−` button · value (box 58, centred, `ui(13, weight:650, tabular)`) · `+` button; toggle = one button reading `On`/`Off` (not VeyloSegmented). :6424-6442 :6465-6478
- Step button: height 34, min width 36, padding h10, radius 10; fill rest `rgba(255,255,255,0.09)`, hover `rgba(255,255,255,0.16)`, on = `lamp` (fallback `VeyloColors.defaultLamp`) with `#000000` text; text `ui(13, weight:650, height:1.0)` bone; 140 ms; `VeyloFocus(radius:10)`. :6508-6535
- In-sheet sub-heads: `VeyloText.micro`, padding L12 T12 R12 B4 (T14 for 'Timing & Appearance', B6 for 'Online subtitles'). :5540 :5591 :6069
- Subtitle colour swatches: 24 circle, 6 left gap each; border selected 2.5 px `VeyloColors.bone`, else 1 px `rgba(255,255,255,0.2)`; colours `#F2EFEA #FFFFFF #F5C518 #7DD3FC`. :5632-5656
- Subtitle search field: height 40, margin L8 R8 B8, padding h12, fill `rgba(255,255,255,0.075)`, border 1 px `VeyloColors.edge`, radius 20; `VeyloIcon('Search', size:16, dust)` + gap 8; text `ui(14, weight:500, bone)`; hint `ui(13.5, weight:500, dust)`. Language chips: `VeyloPill(small:true, active:…)`, Wrap spacing 6. Status text `VeyloText.credit`, padding 12. :6073-6096 :6130-6138 :6106
- Details sheet: padding 12; line = v5, key box 96 `ui(14, weight:500, dust)`, value `ui(14.5, weight:600)`; gap 12; `VeyloPill(icon:'Gauge', small, active)` stats toggle, `VeyloPill(icon:'Expand', small)`. :5951 :6195-6205 :5991-6004
- Shortcuts sheet: padding 10; row padding v5 h6; `Keycap(k, small:true)` · gap 12 · `ui(13.5, weight:500)`. :6017 :6040-6046
### Prompts and overlays
- OSD toast: top = inset + 18% of safe height, centred; `GlassBox(borderRadius:18, strong:true, padding h16 v8)`; text `VeyloText.bodyStrong`; in 170 ms `VeyloCurves.out` / out 130 ms `Curves.easeIn`, fade + scale 0.94→1.0; shown 1400 ms. :4494-4535 :3795
- Skip pill: right 24, bottom `86 + bottomRowOffset` (32 when HUD hidden); default `VeyloPill` labelled `Skip intro` / `Skip recap` (icon `Next`) or `Undo` (icon `Undo`, offered 5 s). :4563-4573 :3541
- Up Next card: right 24, bottom `88 + bottomRowOffset` (32 hidden) + 58 if the skip pill shows; width `clamp(safeWidth − 48, 0, 336)`; `LiftIn(offsetY:12, 220 ms)`; `GlassBox(borderRadius:20, strong:true, padding 16/14/16/14)`. :4583-4611
- Up Next content: eyebrow `UP NEXT · {n}S` `ui(12, weight:700, lamp, letterSpacing:0.7, tabular)`; gap 5; title `ui(16, weight:700, height:1.25)` 2 lines; gap 10; Wrap spacing 8: `VeyloPill('Play now', icon:'Play', accent:true, small:true)` and `VeyloPill('Dismiss', small:true)`. :4618-4692
- Countdown ring on 'Play now': 2.0 px stroke, `lamp.withValues(alpha:0.92)`, round caps, pill outline inset 1 px, drawn length = `remaining / 25 s`. :4654-4657, widgets/finding_runner.dart:1090-1103
- Error panel: centred, max width 520, `GlassBox(borderRadius:24, strong:true, padding 28)`; `VeyloIcon('Alert', size:30, VeyloColors.amber)`; gap 10; message `VeyloText.bodyStrong` centred; gap 16; Wrap spacing 10: `VeyloPill('Retry', icon:'Refresh', accent:true)`, `VeyloPill('Switch source', icon:'Layers')` (sources > 1), `VeyloPill('Close', icon:'Close')`. :4438-4482
- Buffering / loading indicator inside the player: not found (no spinner; before load the centre transport is simply absent). The pre-player "finding" overlay is `_PendingOverlay` in main.dart:590. Only spinner: 16 px `CircularProgressIndicator(strokeWidth:2)` in the subtitle sheet header during a download. :5423
- Stats HUD: top 86, left 24. Rust engine uses `RustStatsHud` (rust_stats_hud.dart, not covered). libmpv fallback: `GlassBox(borderRadius:16, strong:true, padding h14 v10)`; heading `ui(12, weight:700, lamp)`; gap 6; lines v1.5, key box 74 `ui(12, weight:500, dust)`, value `ui(12, weight:600, bone, tabular)`. :4337 :4362-4380 :5470-5488
- Lamp (`app.lampColorNotifier`) is used for: played fill and thumb glow, volume fill, HDR tag, Up Next eyebrow and ring, selected option row tint and check, `On` button fill, sleep badge, telemetry heading. :4188
- Pointer/TV: tap on picture = play/pause (or closes the sheet), double tap = fullscreen. TV: Up/Down reveals the HUD and focuses centre play (back orb if not loaded); Left/Right seek ±10 s without showing the HUD; Back hides the HUD first. Gesture feedback bubbles, lock button, swipe brightness/volume: not found. :4202-4210 :4041-4055 :4032-4038 :3905

## 10. Icons (widgets/veylo_icons.dart)

- `VeyloIcon(name, size = 20, color, filled = false)`; geometry is a 24x24 viewBox scaled to `size` (widgets/veylo_icons.dart:8-14, 84).
- Stroke: always drawn, width 1.85 in viewBox units (`1.85 * size / 24` px), round caps and round joins, anti-aliased (widgets/veylo_icons.dart:96-105).
- Fill: drawn under the stroke in the same colour only when `filled == true` AND the name is in `kVeyloFillableIcons` = `ThumbUp, ThumbDown, Play, Sparkles, Star, Heart, Bookmark, Next, Pause, Moon`; every other icon stays stroke-only whatever the flag (widgets/veylo_icons.dart:59, 86-94; widgets/veylo_icons.g.dart:30-41).
- Who asks for fill: `VeyloOrb` when `active || accent`, `VeyloPill` when `accent || active`, plus explicit call sites (hero rating star, last-played Play, centre play/pause). Top-bar tab icons are never filled, selected or not (widgets/glass.dart:413, 600; widgets/top_bar.dart:747-752, 922).
- Colour: `color` arg, else the ambient `DefaultTextStyle` colour, else `#F2EFEA` (widgets/veylo_icons.dart:56). Unknown name: an empty `size` x `size` box (widgets/veylo_icons.dart:58).
- Sizes set by shared widgets: orb 24 / 22 / 18 (orb size >= 56 / between / <= 40); pill 22 / 18 / 16 (big / default / small); segmented 16; GroupHead 19; strip arrow 22; watched check 14 (widgets/glass.dart:352-354, 543, 1070, 1640, 1793, 2039).
- Other literal sizes at call sites: 22 for top-bar tabs, 16 in fact pills, 28 in the search field, 14 for the hero rating star, 44 in the player's centre play, 30 on the +/-10 s orbs; see sections 3-9 and 11.

## 11. Picks (screens/picks_screen.dart)

- Frame: one non-scrolling column, padding LTRB(`gutter`, 88, `gutter`, 18) + `viewPadding` insets; no max width; cards take all height left between header and footer. `compact = width < 700`. No `isTv` branch in the file. `screens/picks_screen.dart:332,375,476-478`
- Background: none of its own; it sits on the shared `AmbientBackground()` (`main.dart:503`). Lamp/wash source = backdrop of the left (else right) duel card via `app.setLampSource(bg)`; `setLampSource('')` when there is no card. `screens/picks_screen.dart:109-123`
- Header layout: width >= 960 `Row(bottom-aligned)[Expanded(heading), 16, pills]`; below 960 a column: heading, 10, pills. 16 below the header before the cards. `screens/picks_screen.dart:749-766,771`
- Heading line 1 (row spacing 12): `'Tonight'` `VeyloText.display(34, weight: 800, height: 1.02)`; 5 meter segments 18x6, radius 3, 4 apart, lit = lamp with glow `lamp α0.6` blur 10, unlit `rgba(255,255,255,0.14)`, 450 ms `VeyloCurves.out`; `'N vote(s)'` `VeyloText.ui(14.5, weight: 600, color: dust, tabular)` when votes > 0. `screens/picks_screen.dart:492-555`
- Heading line 2: 8 below, fixed 30 high, horizontal scroll, spacing 8: `'Leaning'` `VeyloText.ui(14.5, weight: 500, color: dust)` + leaning chips, or the hint `'Keep the one you'd rather watch. Picks learns as you go.'` / `'Getting to know tonight…'` in the same style. `screens/picks_screen.dart:556-621`
- Leaning chip (static): height 30, padding h 12, radius 15, fill `mixLamp(lamp, rgba(255,255,255,0.08), 0.18)`, 1 px `rgba(255,255,255,0.14)`, text `VeyloText.ui(13, weight: 600, color: bone)`. `screens/picks_screen.dart:574-610`
- Active-mood chip (tap removes it): height 30, padding h 12, radius 15, fill `VeyloColors.bone`, no border; `VeyloIcon('Sparkles', size: 14, #000000, filled)`, 6, label `VeyloText.ui(13, weight: 700, color: #000000)`, 6, `VeyloIcon('Close', size: 14, #000000)`; `VeyloFocus(radius: 15)`; hover/pressed not found. `screens/picks_screen.dart:622-671`
- Header pills: `Wrap(spacing: compact ? 6 : 10, runSpacing: 6)`, every pill `small: compact`: [`VeyloPill('Saved only', icon: 'Bookmark', active: true)` when saved-only], `VeyloPill('Mood', icon: 'Sparkles', active: popover open || moods set, disabled: aiFailed)`, [`VeyloPill(filterLabel (compact: 'Filters'), icon: 'Sliders', active: popover open || any filter set)` unless saved-only], `VeyloPill('New night', icon: 'Moon')`. `screens/picks_screen.dart:678-717,732-746`
- `filterLabel` = `'Filters'` or the set parts joined with `' · '` (`Films`/`Series`, `Live`/`Animation`, first 2 genres, `from–to`). Armed New night: `VeyloPill('Reset tonight', icon: 'Moon', confirmRed: true)` + `VeyloOrb(icon: 'Close', size: 42)`. `screens/picks_screen.dart:362-373,718-730`
- Popovers (Mood, Filters): top-right aligned at `top = (compact ? 206 : 158) + inset.top`, `LiftIn(offsetY: -6, 180 ms)`, `GlassBox(borderRadius: 22, strong: true, padding: all 18)`, max 580x480 (mood) / 600x540 (filters), scrollable; no visible scrim (tap-catcher `#01000000`). `screens/picks_screen.dart:931-957,998-1003,1131-1136`
- `_OptionChip` (mood presets, genres; `Wrap(spacing: 6, runSpacing: 6)`): height 40, padding h 15, radius 20, no border, label `VeyloText.ui(14, weight: 600)`; rest fill `rgba(255,255,255,0.06)` + dust; hover `rgba(255,255,255,0.12)` + bone; selected fill `VeyloColors.bone` + `#000000`; 140 ms; `VeyloFocus(radius: 20)`; pressed not found. `screens/picks_screen.dart:1014-1028,1368-1400`
- Popover fields: mood field height 46, radius 23 (year inputs 82x36, radius 18); fill `rgba(255,255,255,0.08)`; border 1 px `rgba(255,255,255,0.12)`, focused 1.5 px lamp; cursor lamp; text `VeyloText.ui(14.5, weight: 500)` (years `ui(14, weight: 600, tabular)`), hint `ui(14 | 13.5, weight: 500, color: dust)`. `screens/picks_screen.dart:1035-1060,1305-1333`
- Popover controls: `VeyloPill('Add', icon: 'Sparkles', accent: true)`, `VeyloPill('Clear moods' | 'Clear filters', icon: 'Undo')`, `VeyloPill('Done', icon: 'Check', accent: true)`; filters add two icon-only `VeyloSegmented` (`Grid`/`Film`/`Tv`, `Layers`/`Camera`/`Blossom`, empty labels) and `VeyloPill('Hide watched', icon: 'EyeOff', active, small: true)`. `screens/picks_screen.dart:1075-1108,1147-1177,1262-1284`
- Card layout: not compact, 2 cards: `Row(stretch)[Expanded(card), 16, VS, 16, Expanded(card)]`; one card fills the area; compact with 2 cards: `PageView`, one per page. VS = `GlassBox(borderRadius: 26, strong: true)` 52x52 with `'VS'` `VeyloText.display(16, weight: 800, letterSpacing: 0.7)`, turns 180 deg per vote over 520 ms. `screens/picks_screen.dart:831-849,969-992`
- Card shell (`_DuelCard`): radius 28, clipped; no fill (the picture fills it); shadow `rgba(0,0,0,0.56)` blur 48 offset (0,22); border drawn on top: rest 1 px `rgba(255,255,255,0.12)`, hover 1.5 px `mixLamp(lamp, bone, 0.55)`, kept 1.5 px `mixLamp(lamp, bone, 0.7)`, 200 ms `VeyloCurves.out`. `screens/picks_screen.dart:1743-1754,2391-2419`
- Card lamp: `_cardLamp = app.fetchAccent(backdrop)` per card, falling back to the app lamp; it feeds the border, match badge, Keep pill and spark bursts. `screens/picks_screen.dart:1513-1519,1636`
- Card picture: artwork backdrop, else `m.backdrop`, else poster; cover, decoded 900 wide; scale 1.035 on hover (450 ms `VeyloCurves.out`); scrim vertical, stops `[0, 0.24, 0.52, 1]`: `rgba(0,0,0,0.38)`, `rgba(0,0,0,0.04)`, `rgba(0,0,0,0.42)`, `rgba(0,0,0,0.92)`. Tapping the picture = Keep. `screens/picks_screen.dart:1640-1645,1759-1788`
- Card motion: hover translateY -4 plus pointer tilt (perspective entry 0.0007, `rotateX(-ny*0.024)`, `rotateY(nx*0.024)` rad, nx/ny in -1..1), 220 ms `VeyloCurves.spring`; not compact: horizontal drag moves it `0.35*dx` and rotates `dx*0.00045` rad (dx clamped ±140), release at |dx| >= 72 keeps. Kept: scale 1.024 (240 ms spring); loser: opacity 0 (200 ms `Curves.easeInCubic`), x ∓36, rotate ∓0.028 rad. Entrance `LiftIn(offsetY: 0, 280 ms)`. Keyboard-focus styling on the card itself: not found. `screens/picks_screen.dart:1492-1498,1629-1631,1656-1742`
- Card top row (top 16, left 16, right 16, space-between). Left `Wrap(spacing: 8, runSpacing: 4)`: match badge `GlassBox(borderRadius: 18, lamp: cardLamp)`, padding h 14 / v 7, `'N%'` `VeyloText.ui(17, weight: 800, tabular, height: 1.0)`, 5, `'match'` `VeyloText.ui(13, weight: 600, color: dust)`, plus a 3 px lamp bar on its bottom edge at width `N/100` (counts up over 600 ms); wins chip height 36, padding h 13, radius 18, fill `VeyloColors.amber`, `Trophy` 17 `#000000`, 6, count `VeyloText.ui(15, weight: 800, color: #000000, tabular)`. `screens/picks_screen.dart:1794-1931`
- Card top-right: `VeyloOrb(icon: 'Bookmark', size: 44, active: saved)`, 8, `VeyloOrb(icon: 'ThumbUp', size: 44, active: liked)`, 8, `VeyloOrb(icon: 'ThumbDown', size: 44)`; the first two wrapped in `LampSparkBurst(lamp: cardLamp)`. `screens/picks_screen.dart:1935-1996`
- Card copy block at left 26 / right 26 / bottom 24, fades in over 220 ms once extras load. Reason line: `VeyloIcon('Sparkles', size: 16, bone, filled)`, 7, text `VeyloText.ui(14.5, weight: 600)` 1 line; then 10. `screens/picks_screen.dart:2003-2049`
- Title slot: fixed 72 high, bottom-left: logo `BoxFit.contain` max 320x68, else name `VeyloText.display(36, weight: 800, height: 0.98)` max 2 lines; then 12. `screens/picks_screen.dart:2053-2086,2439-2444`
- Facts: one horizontally scrolling row, right 10% alpha-faded, 8 between: `ScoresPill(imdb, tomatometer, metascore)`, `FactPill(Clock 16 dust, 6, runtime)`, `FactPill(Calendar 16 dust, 6, year tabular)`, `FactPill(Tag 16 dust, 6, first 2 genres joined ', ')`. `screens/picks_screen.dart:2089-2190`
- Not compact only: 10, `'Feels'` `VeyloText.ui(13, weight: 500, color: dust)` + up to 3 chips (height 26, padding h 10, radius 13, fill `rgba(255,255,255,0.12)`, `ui(13, weight: 600, bone)`, spacing 6); 8, director line `VeyloIcon('Clapper', size: 15, dust)`, 6, `VeyloText.ui(13.5, weight: 500, color: rgba(242,239,234,0.78))`. `screens/picks_screen.dart:2191-2273`
- Card actions: 16 above, `Wrap(spacing: 10, runSpacing: 8)`: `VeyloPill('Keep', icon: 'Check', accent: true, lamp: cardLamp, small: compact, trailing: Keycap('←' | '→', dark: true, small: true))` (keycap only with keyboard hints and not compact), `VeyloPill('Play' | 'Resume', icon: 'Play', small: compact)`, `VeyloOrb(icon: 'Clapper', tooltip: 'Trailer')` when clips exist, `VeyloOrb(icon: 'Info', tooltip: 'Details')`. `screens/picks_screen.dart:2274-2382`
- Footer (12 below the cards, height 70; compact: pills row, 8, shortlist row 64): `VeyloPill('Skip', icon: 'Next', trailing: Keycap('S', small: true))`, 10, `VeyloPill('Neither', icon: 'Close', trailing: Keycap('N', small: true))`, 20, `VeyloIcon('Trophy', size: 18, amber)`, 7, `'Shortlist'` `VeyloText.ui(15, weight: 700, color: dust)`, 12, shortlist items 10 apart (or hint `ui(14, weight: 500, dust)`). `screens/picks_screen.dart:413-445,851-925`
- Shortlist item: `SurfaceBox(borderRadius: 18, hover: hovered, padding: LTRB(6,6,8,6))`; thumb 92x52 radius 12 with a 4 px bar at left 6 / right 6 / bottom 3 (track `rgba(0,0,0,0.55)`, lamp fill at `pct/100`, radius 2); 10; [`Star` 14 amber filled, 5] name `VeyloText.ui(14, weight: 600)` max width 130; 8; `VeyloOrb(icon: 'Play', size: 36, iconSize: 15, backgroundOverride: rgba(255,255,255,0.09))`, 4, same orb with `'Close'`. `screens/picks_screen.dart:2475-2583`
- Loading: each card slot is `SkeletonBox(borderRadius: 28)` (two with the VS medallion between when not compact, one when compact). `screens/picks_screen.dart:775-790`
- Empty: centred `FindingRunner(lamp, scene: CinemaScene.projector, width: 240, height: 84)`, 12, `'Nothing matches these filters'` `VeyloText.ui(15, weight: 600, color: dust)`, 16, `VeyloPill('Clear filters', icon: 'Undo')`. `screens/picks_screen.dart:791-830`

## 12. Lamp

### How it is obtained
- Bridge call: `bridge.accent(url)` = native call `'accent'` with `{'url': url}`; the hex string is `res['accent']`. The sampling itself runs in the Rust core, not in `lib` (bridge/veylo_bridge.dart:216-220).
- `app.fetchAccent(url)`: `VeyloColors.parseHex(hex)` (6-digit hex, alpha forced to FF), cached per URL in `accentCache`; returns null on failure. No luminance floor or other post-processing at HEAD (state/app_state.dart:239, 453-465; theme/veylo_theme.dart:43-51).
- `app.setLampSource(url)`: first `ambientUrlNotifier = bridge.ambientUrl(url)` (native `'ambient_url'`, the image for the ambient wash), then `lampColorNotifier = fetchAccent(url)` (kept if null). Empty URL: ambient `''` and lamp `VeyloColors.defaultLamp` (`#D8D4CE`), which is also the start value (state/app_state.dart:140-143, 467-485; bridge/veylo_bridge.dart:222-226; theme/veylo_theme.dart:10).
- Who sets the source: Home = the shown hero backdrop (screens/home_screen.dart:614-621); Title page = first backdrop frame (screens/title_screen.dart:540); Picks = the left (else right) card's backdrop, and each duel card also samples its own colour with `fetchAccent` (screens/picks_screen.dart:109-123, 1513-1519). Switching to Library or Settings resets to `''` (state/app_state.dart:521-523; screens/library_screen.dart:79).
- Colour changes are animated where consumed: GlassBox fill 420 ms, ambient glow 500 ms (widgets/glass.dart:187, 896).

### Where it is used
- Play / primary pill (`VeyloPill(accent: true)`) and `VeyloOrb(accent: true)`: fill = lamp, unchanged on hover; label and icon are always `#000000` (there is no light/dark rule, so a dark lamp gives black on dark); glow shadow `lamp` alpha 0.30 blur 26 offset (0,10), hover alpha 0.44 blur 32; pill sheen `rgba(255,255,255,0.45)` (widgets/glass.dart:360-361, 398-406, 554-557, 639-646).
- Tint of every glass surface: GlassBox `mixLamp(lamp, base, 0.08)`; SurfaceBox 0.07 (hover 0.10); default orb and pill 0.08 (hover 0.14) (widgets/glass.dart:176, 256-260, 372-378, 567-571).
- Ambient glow behind all pages: radial `lamp` alpha 0.25 (widgets/glass.dart:893-908).
- PosterCard hover: rim `mixLamp(lamp, bone, 0.45)` alpha 0.34 and glare `mixLamp(lamp, #FFFFFF, 0.25)` alpha 0.24 (widgets/glass.dart:1216-1220, 1321-1325).
- Selected marks that ARE lamp: settings dropdown item (fill lamp alpha 0.16, weight 700, `Check` in lamp) (screens/settings_screen.dart:2150); player sheet option row (fill lamp alpha 0.16 + `Check` in lamp) and the `On` step button (lamp fill, `#000000` text) (screens/player_screen.dart:6508-6535, 6579-6621); episode "Up next" tile border `mixLamp(lamp, rgba(255,255,255,0.18), 0.55)`, tile tint and chip (screens/title_screen.dart:2599-2629, 2702-2803); Picks card border on hover/kept (screens/picks_screen.dart:2398-2409).
- Selected marks that are NOT lamp: top-bar tab indicator (`rgba(255,255,255,0.14)` pill), segmented thumb, `active` orb, Library filter pills, Settings category pills, Picks mood/option chips (all `VeyloColors.bone`); `active` pill = bone 1.5 px rim; Home tray's selected poster = 2 px bone border (widgets/top_bar.dart:649-673; widgets/glass.dart:362-363, 573-575, 1937-1939; screens/home_screen.dart:1050-1062).
- Progress in lamp: Home Continue card bar + glow `lamp` alpha 0.65 blur 10 (screens/home_screen.dart:1373-1397); Library week-card bar and active-download bar (screens/library_screen.dart:548-587, 1272-1302); title season bar and episode bar (screens/title_screen.dart:2512-2527, 2822-2840); player played fill, thumb glow `lamp` alpha 0.45, volume fill (screens/player_screen.dart:6358-6368, 6866-6890, 6980); Picks "Tonight" meter, match bar, shortlist bar (screens/picks_screen.dart:517-534, 1883-1885, 2511-2525); search `_SweepBar` (screens/search_screen.dart:829-869).
- Progress NOT in lamp: PosterCard bar and the top bar's last-played ring are `VeyloColors.bone` (widgets/glass.dart:1250; widgets/top_bar.dart:981).
- Focus: the keyboard ring is `VeyloColors.bone`, never lamp (widgets/veylo_focus.dart:77-84). Text-entry focus is lamp: 1.5 px border on the search field, settings fields and Picks fields, and the text cursor (screens/search_screen.dart:312-317, 343; screens/settings_screen.dart:2216-2234; screens/picks_screen.dart:1043-1053, 1314-1330).
- Dots, badges, tags: Settings-tab update dot 9x9 (widgets/top_bar.dart:814-826) and the Add-ons category-pill dot (screens/settings_screen.dart:1809); account avatar fill `lamp` alpha 0.22 + border alpha 0.55 (screens/settings_screen.dart:3165); HDR badge on source rows (fill alpha 0.25, border alpha 0.6) and the player's `HDR` tag (screens/title_screen.dart:3214-3285; screens/player_screen.dart:4797); Search "Best match" badge and star (screens/search_screen.dart:962-1012); Home reason-line sparkle `mixLamp(lamp, rgba(242,239,234,0.55), 0.65)` (screens/home_screen.dart:936-940); Picks leaning chips `mixLamp(lamp, rgba(255,255,255,0.08), 0.18)` and match badge (screens/picks_screen.dart:580-589, 1820-1822); player Up Next eyebrow + countdown ring and sleep badge (screens/player_screen.dart:4618-4692, 4826-4858).
- Loading art: every `FindingRunner(lamp: ...)` (screens/home_screen.dart:1132-1135; screens/search_screen.dart:594-608; screens/picks_screen.dart:796-803).
