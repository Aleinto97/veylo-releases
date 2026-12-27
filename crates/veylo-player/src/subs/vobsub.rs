//! DVD VobSub bitmap subtitles (`S_VOBSUB` in Matroska, `.idx` + `.sub`
//! files).
//!
//! The `.idx` text (Matroska stores it as the track's `CodecPrivate`) gives
//! the canvas size and the 16-colour RGB palette. Each subtitle is one DVD
//! Sub-Picture Unit (SPU): a 2-bit run-length coded, interlaced picture
//! followed by a display control sequence table (DCSQT) that picks four
//! palette entries and four alpha levels, places the picture and says when
//! it appears and disappears. [`decode_spu`] turns one SPU into straight
//! RGBA; [`VobSubDecoder`] keeps a short on-screen timeline for streamed
//! (Matroska) tracks, and [`VobSubFile`] indexes an external `.idx`/`.sub`
//! pair and decodes each subtitle on first lookup.

use crate::{Packet, SubtitleBitmap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

/// DCSQ delays count 1024 ticks of the 90 kHz clock.
const SPU_TICK_SECS: f64 = 1024.0 / 90_000.0;
/// How long a subtitle stays when neither a `STP_DSP` command nor the
/// packet duration says.
pub const DEFAULT_DISPLAY_SECS: f64 = 5.0;
/// Subtitles ending this long before the newest one are dropped.
const KEEP_BEHIND_SECS: f64 = 30.0;
/// Hard cap on the streamed timeline length.
const MAX_EVENTS: usize = 128;
/// Hard cap on the RGBA bytes the streamed timeline holds; oldest events go
/// first (a few full-size bitmaps would exhaust a low-RAM phone).
pub const MAX_EVENT_BYTES: usize = 24 << 20;
/// Display control sequences read per SPU (real ones hold two or three).
const MAX_DCSQ: usize = 64;
/// Largest accepted picture (DVDs use 720x576; HD rips stay far below).
const MAX_WIDTH: u32 = 4096;
const MAX_HEIGHT: u32 = 2160;
const SAME_PTS_EPSILON: f64 = 1e-3;
/// Canvas used when the header gives no `size:`.
const DEFAULT_WIDTH: u32 = 720;
const DEFAULT_HEIGHT: u32 = 576;
/// Bytes of a `.sub` file scanned for one SPU.
const MAX_SUB_SCAN: usize = 512 * 1024;
/// Subtitles one `.idx` file may list.
const MAX_IDX_ENTRIES: usize = 1 << 20;
/// Decoded `.sub` bitmaps kept around the playback position by
/// [`VobSubFile::trim_cache`].
const FILE_CACHE_KEEP: usize = 4;
/// Subtitles decoded ahead of the playback position.
const FILE_PREFETCH: usize = 2;

/// Bitmap ids of streamed VobSub tracks: bit 62 set, bit 61 clear (PGS ids
/// count up from 1, `.sup` ids set bit 63).
const STREAM_ID_TAG: u64 = 1 << 62;
/// Bitmap ids of `.idx`/`.sub` files: bits 62 and 61 set.
const FILE_ID_TAG: u64 = (1 << 62) | (1 << 61);
/// Distinguishes the bitmap ids of different loaded `.idx` files.
static FILE_SERIAL: AtomicU64 = AtomicU64::new(0);

/// What the `.idx` header (or `S_VOBSUB` codec private data) says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VobSubHeader {
    /// Canvas the subtitle positions refer to.
    pub width: u32,
    pub height: u32,
    /// The 16 RGB colours SPUs pick from.
    pub palette: [[u8; 3]; 16],
    /// Whether the header carried a `palette:` line (else a grey ramp).
    pub has_palette: bool,
}

impl Default for VobSubHeader {
    fn default() -> Self {
        let mut palette = [[0u8; 3]; 16];
        for (i, c) in palette.iter_mut().enumerate() {
            let v = (i * 17) as u8;
            *c = [v, v, v];
        }
        Self {
            width: 0,
            height: 0,
            palette,
            has_palette: false,
        }
    }
}

/// Parses `size: WxH` and `palette: RRGGBB, ...` from `.idx` text. Missing
/// or malformed values keep their defaults (no size, grey palette).
pub fn parse_idx_header(text: &str) -> VobSubHeader {
    let mut header = VobSubHeader::default();
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        match key.trim().to_ascii_lowercase().as_str() {
            "size" => {
                let (w, h) = value.trim().split_once(['x', 'X']).unwrap_or(("", ""));
                if let (Ok(w), Ok(h)) = (w.trim().parse::<u32>(), h.trim().parse::<u32>()) {
                    if (1..=MAX_WIDTH).contains(&w) && (1..=MAX_HEIGHT).contains(&h) {
                        header.width = w;
                        header.height = h;
                    }
                }
            }
            "palette" => {
                let mut n = 0;
                for (slot, colour) in header.palette.iter_mut().zip(value.split(',')) {
                    let colour = colour.trim();
                    let Ok(rgb) = u32::from_str_radix(colour, 16) else {
                        break;
                    };
                    if colour.len() > 6 {
                        break;
                    }
                    *slot = [(rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8];
                    n += 1;
                }
                header.has_palette |= n > 0;
            }
            _ => {}
        }
    }
    header
}

/// One decoded SPU. Times are relative to the packet's presentation time.
#[derive(Debug, Clone, PartialEq)]
pub struct SpuDisplay {
    /// `STA_DSP` / `FSTA_DSP` delay (0 when absent).
    pub start_secs: f64,
    /// `STP_DSP` delay, when the SPU has one.
    pub end_secs: Option<f64>,
    /// Shown even when subtitles are off on a DVD player (`FSTA_DSP`).
    pub forced: bool,
    /// The picture cropped to its visible pixels (`id` is 0); `None` when
    /// nothing visible is drawn.
    pub bitmap: Option<Arc<SubtitleBitmap>>,
}

fn be16(b: &[u8], at: usize) -> Option<usize> {
    Some(usize::from(u16::from_be_bytes([
        *b.get(at)?,
        *b.get(at + 1)?,
    ])))
}

/// Reads 4-bit units, MSB first.
struct Nibbles<'a> {
    data: &'a [u8],
    /// Position in nibbles.
    pos: usize,
}

impl Nibbles<'_> {
    fn next(&mut self) -> Option<u32> {
        let byte = *self.data.get(self.pos / 2)?;
        let v = if self.pos.is_multiple_of(2) {
            byte >> 4
        } else {
            byte & 0x0F
        };
        self.pos += 1;
        Some(u32::from(v))
    }

    fn align(&mut self) {
        self.pos += self.pos % 2;
    }

    /// One run: `(length, colour)`; length `None` fills the rest of the
    /// line. 4, 8, 12 or 16 bits: leading zero nibbles announce longer codes.
    fn run(&mut self) -> Option<(Option<usize>, u8)> {
        let mut v = self.next()?;
        let mut limit = 0x4;
        while v < limit && limit <= 0x40 {
            v = (v << 4) | self.next()?;
            limit <<= 2;
        }
        let colour = (v & 3) as u8;
        if v < 4 {
            Some((None, colour))
        } else {
            Some((Some((v >> 2) as usize), colour))
        }
    }
}

/// Bounding box of the visible pixels, accumulated run by run.
#[derive(Debug, Clone, Copy)]
struct Bbox {
    x0: usize,
    y0: usize,
    x1: usize,
    y1: usize,
}

impl Bbox {
    const EMPTY: Self = Self {
        x0: usize::MAX,
        y0: usize::MAX,
        x1: 0,
        y1: 0,
    };

    /// Adds columns `xa..=xb` of `row`.
    #[inline]
    fn add(&mut self, row: usize, xa: usize, xb: usize) {
        self.x0 = self.x0.min(xa);
        self.x1 = self.x1.max(xb);
        self.y0 = self.y0.min(row);
        self.y1 = self.y1.max(row);
    }

    fn is_empty(&self) -> bool {
        self.x0 == usize::MAX
    }
}

/// Decodes one interlaced field (every other row from `first_row`) into
/// `pixels`, adding every run of a `visible` colour to `bbox`. Running out of
/// data leaves the remaining rows transparent (colour 0, which counts as
/// visible when its alpha is not 0).
#[allow(clippy::too_many_arguments)]
fn decode_field(
    data: &[u8],
    offset: usize,
    width: usize,
    height: usize,
    first_row: usize,
    pixels: &mut [u8],
    visible: &[bool; 4],
    bbox: &mut Bbox,
) {
    let mut r = Nibbles {
        data,
        pos: offset * 2,
    };
    let mut row = first_row;
    while row < height {
        let line = &mut pixels[row * width..(row + 1) * width];
        let mut x = 0;
        while x < width {
            let Some((len, colour)) = r.run() else {
                if visible[0] {
                    // The unwritten rest of this field is colour 0.
                    bbox.add(row, x, width - 1);
                    row += 2;
                    while row < height {
                        bbox.add(row, 0, width - 1);
                        row += 2;
                    }
                }
                return;
            };
            let len = len.unwrap_or(width - x).min(width - x);
            line[x..x + len].fill(colour);
            if len > 0 && visible[usize::from(colour & 3)] {
                bbox.add(row, x, x + len - 1);
            }
            x += len;
        }
        r.align();
        row += 2;
    }
}

/// Decodes one DVD Sub-Picture Unit with `header`'s palette. `None` for
/// data that is not an SPU or has no display area or picture offsets;
/// truncated pictures decode as far as their data goes.
pub fn decode_spu(data: &[u8], header: &VobSubHeader) -> Option<SpuDisplay> {
    let size = be16(data, 0)?;
    let first_dcsq = be16(data, 2)?;
    if size < 4 || first_dcsq < 4 {
        return None;
    }
    let data = &data[..size.min(data.len())];

    let mut colours = [0u8, 1, 2, 3];
    let mut alpha = [0u8, 15, 15, 15];
    let mut area: Option<(u32, u32, u32, u32)> = None;
    let mut offsets: Option<(usize, usize)> = None;
    let mut start: Option<f64> = None;
    let mut stop: Option<f64> = None;
    let mut forced = false;
    // A line may be faded in and out, or change its colours, with a sequence
    // for each step: it is drawn as it stands when it is seen best.
    let mut clearest: Option<(u32, [u8; 4], [u8; 4])> = None;

    let mut dcsq = first_dcsq;
    for _ in 0..MAX_DCSQ {
        let (Some(delay), Some(next)) = (be16(data, dcsq), be16(data, dcsq + 2)) else {
            break;
        };
        let delay = delay as f64 * SPU_TICK_SECS;
        let mut pos = dcsq + 4;
        while let Some(&cmd) = data.get(pos) {
            pos += 1;
            match cmd {
                0x00 => {
                    forced = true;
                    start.get_or_insert(delay);
                }
                0x01 => {
                    start.get_or_insert(delay);
                }
                0x02 => {
                    if stop.is_none() && start.is_none_or(|s| delay >= s) {
                        stop = Some(delay);
                    }
                }
                0x03 | 0x04 => {
                    let Some(b) = data.get(pos..pos + 2) else {
                        break;
                    };
                    let v = [b[1] & 0x0F, b[1] >> 4, b[0] & 0x0F, b[0] >> 4];
                    if cmd == 0x03 {
                        colours = v;
                    } else {
                        alpha = v;
                    }
                    pos += 2;
                }
                0x05 => {
                    let Some(b) = data.get(pos..pos + 6) else {
                        break;
                    };
                    let x1 = (u32::from(b[0]) << 4) | u32::from(b[1] >> 4);
                    let x2 = (u32::from(b[1] & 0x0F) << 8) | u32::from(b[2]);
                    let y1 = (u32::from(b[3]) << 4) | u32::from(b[4] >> 4);
                    let y2 = (u32::from(b[4] & 0x0F) << 8) | u32::from(b[5]);
                    area = Some((x1, x2, y1, y2));
                    pos += 6;
                }
                0x06 => {
                    let (Some(top), Some(bottom)) = (be16(data, pos), be16(data, pos + 2)) else {
                        break;
                    };
                    offsets = Some((top, bottom));
                    pos += 4;
                }
                0x07 => {
                    // CHG_COLCON: its 16-bit length counts itself.
                    let Some(len) = be16(data, pos) else {
                        break;
                    };
                    if len < 2 {
                        break;
                    }
                    pos += len;
                }
                // CMD_END, or a command we cannot size: end this sequence.
                _ => break,
            }
        }
        let contrast = alpha.iter().map(|a| u32::from(*a)).sum();
        let shown = start.is_some() && stop.is_none();
        if shown && clearest.is_none_or(|(most, ..)| contrast > most) {
            clearest = Some((contrast, colours, alpha));
        }
        // The last sequence points at itself.
        if next <= dcsq {
            break;
        }
        dcsq = next;
    }

    if let Some((_, best_colours, best_alpha)) = clearest {
        (colours, alpha) = (best_colours, best_alpha);
    }
    let (x1, x2, y1, y2) = area?;
    let (top, bottom) = offsets?;
    if x2 < x1 || y2 < y1 {
        return None;
    }
    let width = x2 - x1 + 1;
    let height = y2 - y1 + 1;
    if width > MAX_WIDTH || height > MAX_HEIGHT {
        return None;
    }
    // Picture data sits before the first control sequence.
    let rle = if first_dcsq <= data.len() && first_dcsq > top.max(bottom) {
        &data[..first_dcsq]
    } else {
        data
    };
    let (w, h) = (width as usize, height as usize);
    let mut pixels = vec![0u8; w * h];
    let visible = alpha.map(|a| a != 0);
    let mut bbox = Bbox::EMPTY;
    decode_field(rle, top, w, h, 0, &mut pixels, &visible, &mut bbox);
    decode_field(rle, bottom, w, h, 1, &mut pixels, &visible, &mut bbox);

    let bitmap = to_bitmap(&pixels, w, bbox, x1, y1, &colours, &alpha, header).map(|mut b| {
        b.forced = forced;
        Arc::new(b)
    });
    Some(SpuDisplay {
        start_secs: start.unwrap_or(0.0),
        end_secs: stop,
        forced,
        bitmap,
    })
}

/// Paints 2-bit pixels through the SPU colour/alpha choice, cropped to the
/// visible pixels' bounding box (found while decoding the runs).
#[allow(clippy::too_many_arguments)]
fn to_bitmap(
    pixels: &[u8],
    w: usize,
    bbox: Bbox,
    x: u32,
    y: u32,
    colours: &[u8; 4],
    alpha: &[u8; 4],
    header: &VobSubHeader,
) -> Option<SubtitleBitmap> {
    if bbox.is_empty() {
        return None;
    }
    let Bbox { x0, y0, x1, y1 } = bbox;
    let (cw, ch) = (x1 - x0 + 1, y1 - y0 + 1);
    // Without the disc's colours: the letters are what there is most of, in
    // white, and the rest is their rim.
    let letters = (!header.has_palette).then(|| {
        let mut count = [0usize; 4];
        for row in y0..=y1 {
            for &p in &pixels[row * w + x0..=row * w + x1] {
                count[usize::from(p & 3)] += usize::from(alpha[usize::from(p & 3)]);
            }
        }
        (0..4).max_by_key(|&p| count[p]).unwrap_or(1)
    });
    // The four possible pixels, packed little-endian RGBA.
    let lut: [u32; 4] = std::array::from_fn(|p| {
        let a = alpha[p];
        let [r, g, b] = match letters {
            _ if a == 0 => return 0,
            Some(letters) if p == letters => [255; 3],
            Some(_) => [0; 3],
            None => header.palette[usize::from(colours[p] & 0x0F)],
        };
        u32::from_le_bytes([r, g, b, a * 17])
    });
    let mut rgba = vec![0u8; cw * ch * 4];
    for (row, out) in (y0..=y1).zip(rgba.chunks_exact_mut(cw * 4)) {
        let src = &pixels[row * w + x0..=row * w + x1];
        for (d, &p) in out.chunks_exact_mut(4).zip(src) {
            d.copy_from_slice(&lut[usize::from(p & 3)].to_le_bytes());
        }
    }
    let bx = x + x0 as u32;
    let by = y + y0 as u32;
    let (bw, bh) = (cw as u32, ch as u32);
    let canvas = |size: u32, default: u32, reach: u32| {
        if size > 0 {
            size
        } else {
            default.max(reach)
        }
    };
    Some(SubtitleBitmap {
        id: 0,
        width: bw,
        height: bh,
        x: bx,
        y: by,
        video_width: canvas(header.width, DEFAULT_WIDTH, bx + bw),
        video_height: canvas(header.height, DEFAULT_HEIGHT, by + bh),
        rgba,
        forced: false,
    })
}

/// Absolute on-screen interval of an SPU shown at `pts_secs`; the packet
/// duration stands in for a missing `STP_DSP`.
fn display_interval(disp: &SpuDisplay, pts_secs: f64, duration_secs: f64) -> (f64, f64) {
    let start = pts_secs + disp.start_secs;
    let end = match disp.end_secs {
        Some(e) => pts_secs + e,
        None if duration_secs > 0.0 && duration_secs.is_finite() => pts_secs + duration_secs,
        None => start + DEFAULT_DISPLAY_SECS,
    };
    let end = if end > start {
        end
    } else {
        start + DEFAULT_DISPLAY_SECS
    };
    (start, end)
}

fn same_picture(a: &SubtitleBitmap, b: &SubtitleBitmap) -> bool {
    (a.width, a.height, a.x, a.y, a.video_width, a.video_height)
        == (b.width, b.height, b.x, b.y, b.video_width, b.video_height)
        && a.rgba == b.rgba
}

/// What is on screen from `start_secs` until `end_secs` (`None`: nothing).
#[derive(Debug, Clone, PartialEq)]
pub struct VobSubEvent {
    pub start_secs: f64,
    pub end_secs: f64,
    /// Shared so the engine can hand the picture on without copying it.
    pub bitmap: Option<Arc<SubtitleBitmap>>,
}

/// RGBA bytes held by an event.
fn event_bytes(e: &VobSubEvent) -> usize {
    e.bitmap.as_ref().map_or(0, |b| b.rgba.len())
}

/// Streamed VobSub decoder (one SPU per packet) with a bounded on-screen
/// timeline.
#[derive(Debug, Clone, Default)]
pub struct VobSubDecoder {
    header: VobSubHeader,
    events: Vec<VobSubEvent>,
    /// Last bitmap id handed out (never reset, so ids stay unique).
    last_id: u64,
}

impl VobSubDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// A decoder using the palette and canvas of an `.idx` header.
    pub fn with_header(header: VobSubHeader) -> Self {
        Self {
            header,
            ..Self::default()
        }
    }

    /// Replaces the palette/canvas (track switch) and forgets the timeline.
    pub fn set_header(&mut self, header: VobSubHeader) {
        self.header = header;
        self.events.clear();
    }

    pub fn header(&self) -> &VobSubHeader {
        &self.header
    }

    /// Decodes one demuxed SPU packet into the timeline.
    pub fn push_packet(&mut self, packet: &Packet) {
        self.push_data(&packet.data, packet.pts_secs, packet.duration_secs);
    }

    /// Decodes one SPU presented at `pts_secs`; corrupt data is ignored.
    pub fn push_data(&mut self, data: &[u8], pts_secs: f64, duration_secs: f64) {
        if !pts_secs.is_finite() {
            return;
        }
        let Some(disp) = decode_spu(data, &self.header) else {
            return;
        };
        let (start, end) = display_interval(&disp, pts_secs, duration_secs);
        self.insert_event(start, end, disp.bitmap);
    }

    fn insert_event(&mut self, start: f64, end: f64, bitmap: Option<Arc<SubtitleBitmap>>) {
        // The same SPU read again after a seek: keep the cached id when the
        // picture is unchanged.
        if let Some(e) = self
            .events
            .iter_mut()
            .find(|e| (e.start_secs - start).abs() <= SAME_PTS_EPSILON)
        {
            let same = match (&e.bitmap, &bitmap) {
                (Some(a), Some(b)) => same_picture(a, b),
                (None, None) => true,
                _ => false,
            };
            if !same {
                e.bitmap = bitmap.map(|mut b| {
                    self.last_id += 1;
                    // Fresh from the decoder: unique, so no copy.
                    Arc::make_mut(&mut b).id = STREAM_ID_TAG | self.last_id;
                    b
                });
            }
            return;
        }
        let bitmap = bitmap.map(|mut b| {
            self.last_id += 1;
            Arc::make_mut(&mut b).id = STREAM_ID_TAG | self.last_id;
            b
        });
        let at = self.events.partition_point(|e| e.start_secs <= start);
        let next_start = self.events.get(at).map_or(f64::INFINITY, |e| e.start_secs);
        if at > 0 {
            let prev = &mut self.events[at - 1];
            prev.end_secs = prev.end_secs.min(start);
        }
        self.events.insert(
            at,
            VobSubEvent {
                start_secs: start,
                end_secs: end.min(next_start),
                bitmap,
            },
        );
        self.events
            .retain(|e| e.end_secs >= start - KEEP_BEHIND_SECS);
        if self.events.len() > MAX_EVENTS {
            let excess = self.events.len() - MAX_EVENTS;
            self.events.drain(..excess);
        }
        // Bounded bytes as well as count: evict the oldest, but always keep
        // the newest event.
        let mut total: usize = self
            .events
            .iter()
            .fold(0usize, |acc, e| acc.saturating_add(event_bytes(e)));
        let mut evict = 0;
        while total > MAX_EVENT_BYTES && evict + 1 < self.events.len() {
            total -= event_bytes(&self.events[evict]);
            evict += 1;
        }
        self.events.drain(..evict);
    }

    /// The bitmap on screen at `time_secs` (stream time, no delay).
    pub fn active_at(&self, time_secs: f64) -> Option<&SubtitleBitmap> {
        if !time_secs.is_finite() {
            return None;
        }
        let idx = self.events.partition_point(|e| e.start_secs <= time_secs);
        let e = self.events.get(idx.checked_sub(1)?)?;
        if time_secs < e.end_secs {
            e.bitmap.as_deref()
        } else {
            None
        }
    }

    /// Like [`VobSubDecoder::active_at`], but a shared handle: cloning it
    /// copies no pixels.
    pub fn active_bitmap_arc_at(&self, time_secs: f64) -> Option<Arc<SubtitleBitmap>> {
        if !time_secs.is_finite() {
            return None;
        }
        let idx = self.events.partition_point(|e| e.start_secs <= time_secs);
        let e = self.events.get(idx.checked_sub(1)?)?;
        if time_secs < e.end_secs {
            e.bitmap.clone()
        } else {
            None
        }
    }

    /// Bytes of the pictures held.
    pub(crate) fn held(&self) -> usize {
        self.events.iter().map(event_bytes).sum()
    }

    /// Drops what was over before `time_secs`.
    pub(crate) fn drop_before(&mut self, time_secs: f64) {
        self.events.retain(|e| e.end_secs >= time_secs);
    }

    /// The timeline, sorted by start time.
    pub fn events(&self) -> &[VobSubEvent] {
        &self.events
    }

    /// Forgets the timeline (seek); header and id counter stay.
    pub fn reset(&mut self) {
        self.events.clear();
    }
}

// ---------------------------------------------------------------------------
// External .idx + .sub
// ---------------------------------------------------------------------------

/// One `timestamp:` line of an `.idx` file.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct IdxEntry {
    /// Presentation time (with any `delay:` applied).
    pub start_secs: f64,
    /// Offset of the SPU's first MPEG-PS pack in the `.sub` file.
    pub filepos: u64,
}

/// `[-]hh:mm:ss:ms` (the last separator may also be `.` or `,`).
fn parse_idx_time(s: &str) -> Option<f64> {
    let s = s.trim();
    let (sign, s) = match s.strip_prefix('-') {
        Some(rest) => (-1.0, rest),
        None => (1.0, s.strip_prefix('+').unwrap_or(s)),
    };
    let parts: Vec<&str> = s.split([':', '.', ',']).map(str::trim).collect();
    let [h, m, sec, ms] = parts.as_slice() else {
        return None;
    };
    let n = |v: &str| v.parse::<u64>().ok();
    let total =
        n(h)? as f64 * 3600.0 + n(m)? as f64 * 60.0 + n(sec)? as f64 + n(ms)? as f64 / 1000.0;
    Some(sign * total)
}

/// The `timestamp:`/`filepos:` entries of the first language stream of an
/// `.idx` file, sorted by time.
pub fn parse_idx_entries(text: &str) -> Vec<IdxEntry> {
    let mut entries = Vec::new();
    let mut delay = 0.0;
    let mut seen_id = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        match key.trim().to_ascii_lowercase().as_str() {
            "id" => {
                if seen_id && !entries.is_empty() {
                    break;
                }
                seen_id = true;
                delay = 0.0;
            }
            "delay" => {
                if let Some(d) = parse_idx_time(value) {
                    delay += d;
                }
            }
            "timestamp" => {
                let Some((time, pos)) = value.split_once(',') else {
                    continue;
                };
                let Some((pos_key, pos)) = pos.split_once(':') else {
                    continue;
                };
                if !pos_key.trim().eq_ignore_ascii_case("filepos") {
                    continue;
                }
                let (Some(t), Ok(filepos)) =
                    (parse_idx_time(time), u64::from_str_radix(pos.trim(), 16))
                else {
                    continue;
                };
                if entries.len() >= MAX_IDX_ENTRIES {
                    break;
                }
                entries.push(IdxEntry {
                    start_secs: t + delay,
                    filepos,
                });
            }
            _ => {}
        }
    }
    entries.sort_by(|a, b| a.start_secs.total_cmp(&b.start_secs));
    entries
}

/// Whether `data` starts like a VobSub `.sub` file (an MPEG-PS pack).
pub fn looks_like_sub(data: &[u8]) -> bool {
    data.starts_with(&[0, 0, 1, 0xBA])
}

/// Start of the elementary data in a PES body (after the PES length).
fn pes_payload_start(body: &[u8]) -> Option<usize> {
    if body.first()? & 0xC0 == 0x80 {
        // MPEG-2: flags, flags, header length.
        return Some(3 + usize::from(*body.get(2)?));
    }
    // MPEG-1: stuffing, optional STD buffer, timestamps.
    let mut i = 0;
    while *body.get(i)? == 0xFF {
        i += 1;
    }
    if body.get(i)? & 0xC0 == 0x40 {
        i += 2;
    }
    let b = *body.get(i)?;
    Some(
        i + match b >> 4 {
            0x2 => 5,
            0x3 => 10,
            _ => 1,
        },
    )
}

/// Collects the SPU starting in the MPEG-PS pack at `pos`: private stream 1
/// (`0xBD`) payloads of one sub-stream (`0x20..=0x3F`) until the SPU's own
/// size is reached.
pub fn read_ps_spu(sub: &[u8], pos: usize) -> Option<Vec<u8>> {
    if pos >= sub.len() {
        return None;
    }
    let limit = sub.len().min(pos.saturating_add(MAX_SUB_SCAN));
    let mut p = pos;
    let mut out: Vec<u8> = Vec::new();
    let mut substream: Option<u8> = None;
    while p + 4 <= limit {
        if sub[p..p + 3] != [0, 0, 1] {
            p += 1;
            continue;
        }
        match sub[p + 3] {
            0xBA => {
                let Some(&mark) = sub.get(p + 4) else { break };
                if mark & 0xC0 == 0x40 {
                    let Some(&stuff) = sub.get(p + 13) else { break };
                    p += 14 + usize::from(stuff & 0x07);
                } else {
                    p += 12;
                }
            }
            0xB9 => break,
            0xBB..=0xFF => {
                let id = sub[p + 3];
                let Some(len) = be16(sub, p + 4) else { break };
                let body_end = (p + 6 + len).min(sub.len());
                let body = &sub[p + 6..body_end];
                if id == 0xBD {
                    if let Some(payload) = pes_payload_start(body).and_then(|s| body.get(s..)) {
                        if let Some((&sid, spu)) = payload.split_first() {
                            if (0x20..=0x3F).contains(&sid) && *substream.get_or_insert(sid) == sid
                            {
                                out.extend_from_slice(spu);
                                if let Some(size) = be16(&out, 0) {
                                    if out.len() >= size {
                                        out.truncate(size);
                                        return Some(out);
                                    }
                                }
                            }
                        }
                    }
                }
                p = body_end;
            }
            _ => p += 1,
        }
    }
    (!out.is_empty()).then_some(out)
}

/// The bitmap timeline of an external `.idx` + `.sub` pair.
///
/// Loading only parses the `.idx` index; each SPU is read from the `.sub`
/// and decoded when first looked up, and cached. [`VobSubFile::trim_cache`]
/// drops cached bitmaps away from the playback position.
#[derive(Debug, Clone)]
pub struct VobSubFile {
    header: Arc<VobSubHeader>,
    /// The `.sub` as loaded: the `Vec` is moved into the `Arc`, never copied.
    sub: Arc<Vec<u8>>,
    entries: Vec<IdxEntry>,
    /// Shared with the prefetch worker, which fills the slots of the
    /// subtitles about to be shown.
    cache: Vec<Arc<OnceLock<Option<SpuDisplay>>>>,
    /// A prefetch worker is running.
    prefetching: Arc<std::sync::atomic::AtomicBool>,
    serial: u64,
    /// The window centre of the last [`VobSubFile::trim_cache`], so an
    /// unchanged position costs nothing.
    last_centre: Option<usize>,
}

impl VobSubFile {
    /// Indexes an `.idx` text and its `.sub` contents. `None` when the
    /// `.idx` lists no subtitles.
    pub fn parse(idx_text: &str, sub: impl Into<Arc<Vec<u8>>>) -> Option<Self> {
        let entries = parse_idx_entries(idx_text);
        if entries.is_empty() {
            return None;
        }
        Some(Self {
            header: Arc::new(parse_idx_header(idx_text)),
            sub: sub.into(),
            cache: (0..entries.len())
                .map(|_| Arc::new(OnceLock::new()))
                .collect(),
            prefetching: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            entries,
            serial: FILE_SERIAL.fetch_add(1, Ordering::Relaxed) + 1,
            last_centre: None,
        })
    }

    pub fn header(&self) -> &VobSubHeader {
        &self.header
    }

    /// The index entries, sorted by time.
    pub fn entries(&self) -> &[IdxEntry] {
        &self.entries
    }

    fn decode(&self, i: usize) -> Option<SpuDisplay> {
        decode_entry(
            &self.sub,
            &self.header,
            self.entries[i].filepos,
            self.serial,
            i,
        )
    }

    /// The bitmap on screen at `time_secs` (file time, no delay), decoded on
    /// first use.
    pub fn active_at(&self, time_secs: f64) -> Option<&SubtitleBitmap> {
        self.active_bitmap_ref_at(time_secs).map(|b| &**b)
    }

    /// Like [`VobSubFile::active_at`], but a shared handle: cloning it copies
    /// no pixels.
    pub fn active_bitmap_arc_at(&self, time_secs: f64) -> Option<Arc<SubtitleBitmap>> {
        self.active_bitmap_ref_at(time_secs).cloned()
    }

    fn active_bitmap_ref_at(&self, time_secs: f64) -> Option<&Arc<SubtitleBitmap>> {
        if !time_secs.is_finite() {
            return None;
        }
        let i = self
            .entries
            .partition_point(|e| e.start_secs <= time_secs)
            .checked_sub(1)?;
        let entry = self.entries[i];
        let disp = self.cache[i].get_or_init(|| self.decode(i)).as_ref()?;
        let (start, end) = display_interval(disp, entry.start_secs, 0.0);
        let next = self
            .entries
            .get(i + 1)
            .map_or(f64::INFINITY, |e| e.start_secs);
        (start <= time_secs && time_secs < end.min(next))
            .then_some(disp.bitmap.as_ref())
            .flatten()
    }

    /// Drops cached bitmaps other than the few around `time_secs`.
    pub fn trim_cache(&mut self, time_secs: f64) {
        let centre = if time_secs.is_finite() {
            self.entries.partition_point(|e| e.start_secs <= time_secs)
        } else {
            0
        };
        // Lookups only decode the entry on screen, which is inside the
        // window around `centre`: nothing to drop until the position moves.
        if self.last_centre == Some(centre) {
            return;
        }
        self.last_centre = Some(centre);
        let keep = centre.saturating_sub(FILE_CACHE_KEEP)..centre + FILE_CACHE_KEEP;
        for (i, slot) in self.cache.iter_mut().enumerate() {
            if !keep.contains(&i) && slot.get().is_some() {
                *slot = Arc::new(OnceLock::new());
            }
        }
        self.prefetch(centre);
    }

    /// Decodes the next subtitles on a worker thread, so the frame that
    /// first needs one finds it ready. One worker at a time.
    fn prefetch(&self, centre: usize) {
        let end = (centre + FILE_PREFETCH).min(self.entries.len());
        let jobs: Vec<_> = (centre..end)
            .filter(|&i| self.cache[i].get().is_none())
            .map(|i| (i, Arc::clone(&self.cache[i]), self.entries[i].filepos))
            .collect();
        if jobs.is_empty() || self.prefetching.swap(true, Ordering::AcqRel) {
            return;
        }
        let (sub, header) = (Arc::clone(&self.sub), Arc::clone(&self.header));
        let serial = self.serial;
        let flag = Arc::clone(&self.prefetching);
        let spawned = std::thread::Builder::new()
            .name("vobsub-prefetch".into())
            .spawn(move || {
                for (i, slot, filepos) in jobs {
                    slot.get_or_init(|| decode_entry(&sub, &header, filepos, serial, i));
                }
                flag.store(false, Ordering::Release);
            });
        if spawned.is_err() {
            self.prefetching.store(false, Ordering::Release);
        }
    }

    /// Number of decoded subtitles currently cached.
    pub fn cached_count(&self) -> usize {
        self.cache.iter().filter(|s| s.get().is_some()).count()
    }
}

/// Reads and decodes the SPU at `filepos` of a `.sub` file.
fn decode_entry(
    sub: &[u8],
    header: &VobSubHeader,
    filepos: u64,
    serial: u64,
    i: usize,
) -> Option<SpuDisplay> {
    let pos = usize::try_from(filepos).ok()?;
    let spu = read_ps_spu(sub, pos)?;
    let mut disp = decode_spu(&spu, header)?;
    if let Some(b) = &mut disp.bitmap {
        // Stable per file and subtitle, distinct from streamed ids.
        Arc::make_mut(b).id = FILE_ID_TAG | ((serial & 0x1FFF_FFFF) << 32) | (i as u64 + 1);
    }
    Some(disp)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::subs::SubtitleEngine;
    use crate::{SubtitleCodec, TrackKind};

    pub(crate) const IDX_HEADER: &str = "# VobSub index file, v7 (do not modify this line!)\n\
        size: 720x480\n\
        org: 0, 0\n\
        palette: 000000, ffffff, ff0000, 00ff00, 0000ff, 808080, 101010, 202020, \
        303030, 404040, 505050, 606060, 707070, 909090, a0a0a0, b0b0b0\n\
        custom colors: OFF, tridx: 0000, colors: 000000, 000000, 000000, 000000\n";

    /// Nibble writer for test SPUs.
    #[derive(Default)]
    struct NibbleWriter {
        bytes: Vec<u8>,
        half: bool,
    }

    impl NibbleWriter {
        fn put(&mut self, v: u8) {
            if self.half {
                *self.bytes.last_mut().unwrap() |= v & 0x0F;
            } else {
                self.bytes.push(v << 4);
            }
            self.half = !self.half;
        }

        fn code(&mut self, value: u32, nibbles: u32) {
            for i in (0..nibbles).rev() {
                self.put(((value >> (i * 4)) & 0x0F) as u8);
            }
        }

        fn align(&mut self) {
            self.half = false;
        }
    }

    /// RLE-encodes rows (2-bit pixel values); the last run of a row is
    /// written as "fill to end of line" when `fill_last`.
    fn encode_rows<'a>(rows: impl Iterator<Item = &'a Vec<u8>>, fill_last: bool) -> Vec<u8> {
        let mut w = NibbleWriter::default();
        for row in rows {
            let mut runs: Vec<(usize, u8)> = Vec::new();
            for &p in row {
                match runs.last_mut() {
                    Some((n, c)) if *c == p && *n < 255 => *n += 1,
                    _ => runs.push((1, p)),
                }
            }
            let last = runs.len() - 1;
            for (i, (n, c)) in runs.into_iter().enumerate() {
                let c = u32::from(c);
                let n = n as u32;
                if fill_last && i == last {
                    w.code(c, 4);
                } else if n < 4 {
                    w.code((n << 2) | c, 1);
                } else if n < 16 {
                    w.code((n << 2) | c, 2);
                } else if n < 64 {
                    w.code((n << 2) | c, 3);
                } else {
                    w.code((n << 2) | c, 4);
                }
            }
            w.align();
        }
        w.bytes
    }

    pub(crate) struct SpuSpec {
        pub x: u16,
        pub y: u16,
        pub rows: Vec<Vec<u8>>,
        /// Palette index for pixel values 0..3.
        pub colours: [u8; 4],
        /// Alpha 0..15 for pixel values 0..3.
        pub alpha: [u8; 4],
        pub start_ticks: u16,
        pub stop_ticks: Option<u16>,
        pub forced: bool,
        pub chg_colcon: bool,
    }

    impl SpuSpec {
        /// A 6x4 picture at (100, 400): colour 1 frame with a colour 2/3
        /// middle, background transparent.
        pub(crate) fn sample() -> Self {
            Self {
                x: 100,
                y: 400,
                rows: vec![
                    vec![0, 1, 1, 1, 1, 0],
                    vec![0, 1, 2, 2, 1, 0],
                    vec![0, 1, 3, 3, 1, 0],
                    vec![0, 1, 1, 1, 1, 0],
                ],
                colours: [0, 1, 2, 3],
                alpha: [0, 15, 15, 8],
                start_ticks: 0,
                stop_ticks: Some(176), // ~2.0 s
                forced: false,
                chg_colcon: false,
            }
        }

        pub(crate) fn build(&self) -> Vec<u8> {
            let width = self.rows[0].len() as u16;
            let height = self.rows.len() as u16;
            let top = encode_rows(self.rows.iter().step_by(2), true);
            let bottom = encode_rows(self.rows.iter().skip(1).step_by(2), false);
            let top_off = 4u16;
            let bottom_off = top_off + top.len() as u16;
            let mut spu = vec![0, 0, 0, 0];
            spu.extend(&top);
            spu.extend(&bottom);
            let dcsq1 = spu.len() as u16;

            let mut cmds = Vec::new();
            let c = self.colours;
            let a = self.alpha;
            cmds.extend([0x03, (c[3] << 4) | c[2], (c[1] << 4) | c[0]]);
            cmds.extend([0x04, (a[3] << 4) | a[2], (a[1] << 4) | a[0]]);
            let (x1, x2) = (self.x, self.x + width - 1);
            let (y1, y2) = (self.y, self.y + height - 1);
            cmds.extend([
                0x05,
                (x1 >> 4) as u8,
                (((x1 & 0x0F) << 4) | (x2 >> 8)) as u8,
                x2 as u8,
                (y1 >> 4) as u8,
                (((y1 & 0x0F) << 4) | (y2 >> 8)) as u8,
                y2 as u8,
            ]);
            cmds.push(0x06);
            cmds.extend(top_off.to_be_bytes());
            cmds.extend(bottom_off.to_be_bytes());
            if self.chg_colcon {
                // Length 8 (itself included) + 6 bytes of colour-change data.
                cmds.extend([0x07, 0x00, 0x08, 0x0F, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
            }
            cmds.push(if self.forced { 0x00 } else { 0x01 });
            cmds.push(0xFF);

            let dcsq2 = dcsq1 + 4 + cmds.len() as u16;
            let next1 = if self.stop_ticks.is_some() {
                dcsq2
            } else {
                dcsq1
            };
            spu.extend(self.start_ticks.to_be_bytes());
            spu.extend(next1.to_be_bytes());
            spu.extend(cmds);
            if let Some(stop) = self.stop_ticks {
                spu.extend(stop.to_be_bytes());
                spu.extend(dcsq2.to_be_bytes());
                spu.extend([0x02, 0xFF]);
            }
            let size = spu.len() as u16;
            spu[0..2].copy_from_slice(&size.to_be_bytes());
            spu[2..4].copy_from_slice(&dcsq1.to_be_bytes());
            spu
        }
    }

    pub(crate) fn sample_spu() -> Vec<u8> {
        SpuSpec::sample().build()
    }

    fn packet(pts: f64, duration: f64, data: &[u8]) -> Packet {
        Packet {
            track_id: 5,
            kind: TrackKind::Subtitle,
            pts_secs: pts,
            dts_secs: pts,
            duration_secs: duration,
            is_keyframe: true,
            data: data.to_vec(),
        }
    }

    fn pixel(b: &SubtitleBitmap, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * b.width + x) * 4) as usize;
        b.rgba[i..i + 4].try_into().unwrap()
    }

    #[test]
    fn header_size_and_palette() {
        let h = parse_idx_header(IDX_HEADER);
        assert_eq!((h.width, h.height), (720, 480));
        assert!(h.has_palette);
        assert_eq!(h.palette[0], [0, 0, 0]);
        assert_eq!(h.palette[1], [255, 255, 255]);
        assert_eq!(h.palette[2], [255, 0, 0]);
        assert_eq!(h.palette[4], [0, 0, 255]);
        assert_eq!(h.palette[15], [0xb0, 0xb0, 0xb0]);

        let none = parse_idx_header("garbage\nsize: 99999x1\npalette: zz, 00\n");
        assert_eq!((none.width, none.height), (0, 0));
        assert!(!none.has_palette);
        assert_eq!(none.palette[15], [255, 255, 255], "grey ramp default");

        let partial = parse_idx_header("SIZE: 1920X1080\nPalette: 112233,445566\n");
        assert_eq!((partial.width, partial.height), (1920, 1080));
        assert_eq!(partial.palette[1], [0x44, 0x55, 0x66]);
        assert_eq!(partial.palette[2], [34, 34, 34], "rest stays default");
    }

    #[test]
    fn decodes_interlaced_rle_with_controls() {
        let header = parse_idx_header(IDX_HEADER);
        let mut spec = SpuSpec::sample();
        spec.chg_colcon = true;
        spec.start_ticks = 44; // ~0.5 s
        let disp = decode_spu(&spec.build(), &header).unwrap();
        assert!((disp.start_secs - 44.0 * 1024.0 / 90_000.0).abs() < 1e-9);
        assert!((disp.end_secs.unwrap() - 176.0 * 1024.0 / 90_000.0).abs() < 1e-9);
        assert!(!disp.forced);
        let b = disp.bitmap.unwrap();
        // Transparent columns 0 and 5 are cropped away.
        assert_eq!((b.x, b.y, b.width, b.height), (101, 400, 4, 4));
        assert_eq!((b.video_width, b.video_height), (720, 480));
        assert_eq!(b.rgba.len(), 4 * 4 * 4);
        assert_eq!(pixel(&b, 0, 0), [255, 255, 255, 255]); // colour 1 -> white
        assert_eq!(pixel(&b, 1, 1), [255, 0, 0, 255]); // colour 2 -> red (bottom field)
        assert_eq!(pixel(&b, 2, 2), [0, 255, 0, 8 * 17]); // colour 3 -> green, alpha 8
        assert_eq!(pixel(&b, 3, 3), [255, 255, 255, 255]);

        // Different SET_COLOR / SET_CONTR choices, forced start.
        let mut spec = SpuSpec::sample();
        spec.colours = [0, 4, 5, 2];
        spec.alpha = [15, 15, 0, 15];
        spec.forced = true;
        spec.stop_ticks = None;
        let disp = decode_spu(&spec.build(), &header).unwrap();
        assert!(disp.forced);
        assert_eq!(disp.end_secs, None);
        let b = disp.bitmap.unwrap();
        // The opaque background keeps the full 6x4 area.
        assert_eq!((b.x, b.y, b.width, b.height), (100, 400, 6, 4));
        assert_eq!(pixel(&b, 0, 0), [0, 0, 0, 255]);
        assert_eq!(pixel(&b, 1, 0), [0, 0, 255, 255]);
        assert_eq!(pixel(&b, 2, 1), [0, 0, 0, 0], "alpha 0");
        assert_eq!(pixel(&b, 2, 2), [255, 0, 0, 255]);
    }

    /// The `to_bitmap` this one replaced: a per-pixel bounding-box scan and
    /// four byte pushes per pixel.
    #[allow(clippy::too_many_arguments)]
    fn reference_to_bitmap(
        pixels: &[u8],
        w: usize,
        h: usize,
        colours: &[u8; 4],
        alpha: &[u8; 4],
        header: &VobSubHeader,
    ) -> Option<(usize, usize, usize, usize, Vec<u8>)> {
        let visible = |p: u8| alpha[usize::from(p)] != 0;
        let (mut x0, mut y0, mut x1, mut y1) = (usize::MAX, usize::MAX, 0, 0);
        for row in 0..h {
            for col in 0..w {
                if visible(pixels[row * w + col]) {
                    x0 = x0.min(col);
                    x1 = x1.max(col);
                    y0 = y0.min(row);
                    y1 = y1.max(row);
                }
            }
        }
        if x0 == usize::MAX {
            return None;
        }
        let mut rgba = Vec::new();
        for row in y0..=y1 {
            for &p in &pixels[row * w + x0..=row * w + x1] {
                let p = usize::from(p);
                let a = alpha[p];
                if a == 0 {
                    rgba.extend_from_slice(&[0, 0, 0, 0]);
                } else {
                    let [r, g, b] = header.palette[usize::from(colours[p] & 0x0F)];
                    rgba.extend_from_slice(&[r, g, b, a * 17]);
                }
            }
        }
        Some((x0, y0, x1 - x0 + 1, y1 - y0 + 1, rgba))
    }

    /// Regression: a line that is faded out was drawn with the contrast of the last step, none.
    #[test]
    fn a_line_that_fades_is_drawn_as_it_stands() {
        let spec = SpuSpec::sample();
        let mut spu = SpuSpec {
            stop_ticks: None,
            ..spec
        }
        .build();
        // The first sequence of commands leads to more: half the contrast, none, and the end.
        let first = usize::from(u16::from_be_bytes([spu[2], spu[3]]));
        let at = spu.len();
        spu[first + 2..first + 4].copy_from_slice(&(at as u16).to_be_bytes());
        let steps: [(u16, &[u8]); 3] = [
            (150, &[0x04, 0x77, 0x70, 0xFF]),
            (160, &[0x04, 0x00, 0x00, 0xFF]),
            (170, &[0x02, 0xFF]),
        ];
        for (i, (delay, commands)) in steps.iter().enumerate() {
            let here = spu.len();
            let next = if i + 1 < steps.len() {
                here + 4 + commands.len()
            } else {
                here
            };
            spu.extend(delay.to_be_bytes());
            spu.extend((next as u16).to_be_bytes());
            spu.extend(*commands);
        }
        let size = spu.len() as u16;
        spu[..2].copy_from_slice(&size.to_be_bytes());
        let header = parse_idx_header(IDX_HEADER);
        let faded = decode_spu(&spu, &header).unwrap();
        let still = decode_spu(&sample_spu(), &header).unwrap();
        assert_eq!(faded.bitmap.expect("seen").rgba, still.bitmap.unwrap().rgba);
        assert!(faded.end_secs.unwrap() > 1.5);
    }

    /// Regression: without the disc's colours letters came black in black.
    #[test]
    fn letters_without_the_colours_of_the_disc_are_white() {
        let mut spec = SpuSpec::sample();
        // Two rows of letters in their rim.
        let row = |inner| {
            std::iter::once(1)
                .chain([inner; 10])
                .chain([1])
                .collect::<Vec<u8>>()
        };
        spec.rows = vec![row(1), row(2), row(2), row(1)];
        spec.alpha = [0, 15, 15, 15];
        let line = decode_spu(&spec.build(), &VobSubHeader::default()).unwrap();
        let bitmap = line.bitmap.unwrap();
        let pixel = |x: usize, y: usize| &bitmap.rgba[(y * bitmap.width as usize + x) * 4..][..4];
        assert_eq!(pixel(5, 1), pixel(5, 2));
        let (rim, letters) = (pixel(0, 0), pixel(5, 1));
        assert_ne!(rim, letters);
        assert!([rim, letters].contains(&&[255, 255, 255, 255][..]));
        assert!([rim, letters].contains(&&[0, 0, 0, 255][..]));
    }

    #[test]
    fn run_level_bbox_and_lut_match_the_per_pixel_original() {
        let mut state = 0xC0FFEEu64;
        let mut next = |n: u64| {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (state >> 33) % n
        };
        let mut header = VobSubHeader {
            has_palette: true,
            ..VobSubHeader::default()
        };
        for (i, c) in header.palette.iter_mut().enumerate() {
            *c = [(i * 16) as u8, (255 - i * 11) as u8, (i * 7 + 3) as u8];
        }
        let mut shown = 0;
        for round in 0..30_000 {
            let (w, h) = (1 + next(40) as usize, 1 + next(12) as usize);
            // Random (often truncated or garbled) RLE; alpha[0] sometimes set.
            let data: Vec<u8> = (0..next(60)).map(|_| next(256) as u8).collect();
            let alpha = [
                if next(3) == 0 { 1 + next(15) as u8 } else { 0 },
                if next(5) == 0 { 0 } else { 15 },
                next(16) as u8,
                if next(4) == 0 { 0 } else { 8 },
            ];
            let colours = [0u8, 1, 2, 3].map(|c| c.wrapping_add(round as u8) & 15);
            let visible = alpha.map(|a| a != 0);
            let mut pixels = vec![0u8; w * h];
            let mut bbox = Bbox::EMPTY;
            let (top, bottom) = (
                next(data.len() as u64 + 1) as usize,
                next(data.len() as u64 + 1) as usize,
            );
            decode_field(&data, top, w, h, 0, &mut pixels, &visible, &mut bbox);
            decode_field(&data, bottom, w, h, 1, &mut pixels, &visible, &mut bbox);
            let got = to_bitmap(&pixels, w, bbox, 7, 9, &colours, &alpha, &header);
            let want = reference_to_bitmap(&pixels, w, h, &colours, &alpha, &header);
            match (got, want) {
                (None, None) => {}
                (Some(g), Some((x0, y0, cw, ch, rgba))) => {
                    shown += 1;
                    assert_eq!(
                        (g.x, g.y, g.width as usize, g.height as usize),
                        (7 + x0 as u32, 9 + y0 as u32, cw, ch),
                        "round {round}"
                    );
                    assert_eq!(g.rgba, rgba, "round {round}");
                }
                (g, w) => panic!("round {round}: {:?} vs {:?}", g.is_some(), w.is_some()),
            }
        }
        assert!(shown > 5000, "{shown}");
    }

    #[test]
    fn long_runs_use_wide_codes() {
        let header = parse_idx_header(IDX_HEADER);
        let mut spec = SpuSpec::sample();
        // Runs of 1, 5 (8-bit), 20 (12-bit) and 100 (16-bit) pixels.
        let row: Vec<u8> = std::iter::repeat_n(1, 1)
            .chain(std::iter::repeat_n(2, 5))
            .chain(std::iter::repeat_n(3, 20))
            .chain(std::iter::repeat_n(1, 100))
            .collect();
        spec.rows = vec![row.clone(), row.clone(), row];
        spec.alpha = [0, 15, 15, 15];
        let b = decode_spu(&spec.build(), &header).unwrap().bitmap.unwrap();
        assert_eq!((b.width, b.height), (126, 3));
        for y in 0..3 {
            assert_eq!(pixel(&b, 0, y), [255, 255, 255, 255]);
            assert_eq!(pixel(&b, 5, y), [255, 0, 0, 255]);
            assert_eq!(pixel(&b, 6, y), [0, 255, 0, 255]);
            assert_eq!(pixel(&b, 25, y), [0, 255, 0, 255]);
            assert_eq!(pixel(&b, 26, y), [255, 255, 255, 255]);
            assert_eq!(pixel(&b, 125, y), [255, 255, 255, 255]);
        }
    }

    #[test]
    fn corrupt_and_truncated_spus_never_panic() {
        let header = parse_idx_header(IDX_HEADER);
        let spu = sample_spu();
        for len in 0..spu.len() {
            let _ = decode_spu(&spu[..len], &header);
        }
        // Every single-byte corruption.
        for i in 0..spu.len() {
            for v in [0x00, 0x07, 0xFF, 0x80] {
                let mut bad = spu.clone();
                bad[i] = v;
                let _ = decode_spu(&bad, &header);
            }
        }
        // Self-referencing and backwards DCSQ chains terminate.
        let mut looped = spu.clone();
        let dcsq1 = usize::from(u16::from_be_bytes([spu[2], spu[3]]));
        looped[dcsq1 + 2..dcsq1 + 4].copy_from_slice(&[0, 4]);
        let _ = decode_spu(&looped, &header);
        assert!(decode_spu(&[0, 2, 0, 1], &header).is_none());
        assert!(decode_spu(&[0xFF; 64], &header).is_none());
        // Huge display areas are refused rather than allocated.
        let mut spec = SpuSpec::sample();
        spec.rows = vec![vec![1; 2]; 2];
        let mut big = spec.build();
        // SET_DAREA follows SET_COLOR (3 bytes) and SET_CONTR (3 bytes);
        // make x2 = y2 = 0xFFF with x1 = y1 = 0.
        let dcsq = usize::from(u16::from_be_bytes([big[2], big[3]]));
        let area = dcsq + 4 + 6;
        assert_eq!(big[area], 0x05);
        big[area + 1] = 0;
        big[area + 2] = 0x0F;
        big[area + 4] = 0;
        big[area + 5] = 0x0F;
        big[area + 2] |= 0x0F;
        big[area + 3] = 0xFF;
        big[area + 5] |= 0x0F;
        big[area + 6] = 0xFF;
        assert!(decode_spu(&big, &header).is_none());
        // Random-ish bytes.
        let mut seed = 0x1234_5678u32;
        for _ in 0..500 {
            let data: Vec<u8> = (0..64)
                .map(|_| {
                    seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
                    (seed >> 16) as u8
                })
                .collect();
            let _ = decode_spu(&data, &header);
            let _ = read_ps_spu(&data, 0);
        }
    }

    fn big_bitmap(bytes: usize) -> SubtitleBitmap {
        SubtitleBitmap {
            id: 0,
            width: 1,
            height: 1,
            x: 0,
            y: 0,
            video_width: 1,
            video_height: 1,
            rgba: vec![0u8; bytes],
            forced: false,
        }
    }

    #[test]
    fn timeline_bytes_are_bounded() {
        let mut d = VobSubDecoder::new();
        for i in 0..10 {
            let t = f64::from(i);
            d.insert_event(t, t + 0.9, Some(Arc::new(big_bitmap(6 << 20))));
        }
        let bytes: usize = d.events().iter().map(event_bytes).sum();
        assert!(bytes <= MAX_EVENT_BYTES, "{bytes}");
        assert_eq!(d.events().len(), 4);
        assert_eq!(d.events().last().map(|e| e.start_secs), Some(9.0));
    }

    #[test]
    fn decoder_timeline_with_stop_duration_and_default() {
        let mut d = VobSubDecoder::with_header(parse_idx_header(IDX_HEADER));
        // STP_DSP at ~2 s.
        d.push_packet(&packet(10.0, 0.0, &sample_spu()));
        assert!(d.active_at(9.9).is_none());
        let id = d.active_at(10.0).unwrap().id;
        assert!(d.active_at(11.9).is_some());
        assert!(d.active_at(12.1).is_none());
        assert_eq!(id & STREAM_ID_TAG, STREAM_ID_TAG);

        // No STP_DSP: the packet duration, else the default.
        let mut spec = SpuSpec::sample();
        spec.stop_ticks = None;
        let no_stop = spec.build();
        d.push_packet(&packet(20.0, 3.0, &no_stop));
        assert!(d.active_at(22.9).is_some());
        assert!(d.active_at(23.1).is_none());
        d.push_packet(&packet(30.0, 0.0, &no_stop));
        assert!(d.active_at(34.9).is_some());
        assert!(d.active_at(35.1).is_none());

        // A new subtitle cuts the previous one short.
        d.push_packet(&packet(40.0, 0.0, &no_stop));
        d.push_packet(&packet(41.0, 0.0, &sample_spu()));
        let a = d.active_at(40.5).unwrap().id;
        let b = d.active_at(41.5).unwrap().id;
        assert_ne!(a, b);

        // Re-read after a seek keeps the id.
        d.push_packet(&packet(10.0, 0.0, &sample_spu()));
        assert_eq!(d.active_at(10.5).map(|b| b.id), Some(id));
        // Corrupt data and non-finite times are ignored.
        d.push_packet(&packet(50.0, 0.0, b"garbage"));
        d.push_packet(&packet(f64::NAN, 0.0, &sample_spu()));
        assert!(d.active_at(50.5).is_none());
        assert!(d.active_at(f64::NAN).is_none());

        // Bounded.
        for i in 0..1000 {
            d.push_packet(&packet(100.0 + f64::from(i) * 0.1, 0.0, &sample_spu()));
        }
        assert!(d.events().len() <= MAX_EVENTS);

        d.reset();
        assert!(d.events().is_empty());
        d.push_packet(&packet(10.0, 0.0, &sample_spu()));
        assert!(d.active_at(10.5).unwrap().id > b);
    }

    #[test]
    fn engine_streams_vobsub_packets() {
        let mut engine = SubtitleEngine::new();
        engine.set_track_header(&SubtitleCodec::VobSub, IDX_HEADER.as_bytes());
        engine.push_packet(&SubtitleCodec::VobSub, &packet(10.0, 0.0, &sample_spu()));
        assert_eq!(engine.cue_count(), 0);
        assert!(engine.active_text_at(10.5).is_none());
        let b = engine.active_bitmap_at(10.5).expect("VobSub bitmap");
        assert_eq!((b.video_width, b.video_height), (720, 480));
        assert_eq!(pixel(b, 0, 0), [255, 255, 255, 255], "palette from header");
        let id = b.id;
        assert!(engine.active_bitmap_at(12.5).is_none());

        // PGS and VobSub ids never collide.
        engine.push_packet(
            &SubtitleCodec::Pgs,
            &packet(20.0, 0.0, &crate::subs::pgs::tests::white_display_set()),
        );
        let pgs_id = engine.active_bitmap_at(20.5).unwrap().id;
        assert_ne!(pgs_id, id);
        assert_eq!(engine.active_bitmap_at(10.5).map(|b| b.id), Some(id));

        engine.set_delay(1.0);
        assert!(engine.active_bitmap_at(10.5).is_none());
        assert!(engine.active_bitmap_at(11.5).is_some());
        engine.set_delay(0.0);
        engine.set_enabled(false);
        assert!(engine.active_bitmap_at(10.5).is_none());
        engine.set_enabled(true);

        engine.clear();
        assert!(engine.active_bitmap_at(10.5).is_none());
        engine.push_packet(&SubtitleCodec::VobSub, &packet(10.0, 0.0, &sample_spu()));
        assert!(engine.active_bitmap_at(10.5).unwrap().id > id);
    }

    /// One MPEG-2 pack + private stream 1 PES carrying `chunk` of sub-stream
    /// `sid`.
    fn ps_pack(sid: u8, chunk: &[u8], with_pts: bool) -> Vec<u8> {
        let mut v = vec![0, 0, 1, 0xBA, 0x44, 0, 4, 0, 4, 1, 0x01, 0x89, 0xC3, 0xF8];
        let mut hdr = vec![0x81, if with_pts { 0x80 } else { 0 }];
        if with_pts {
            hdr.push(5);
            hdr.extend([0x21, 0x00, 0x01, 0x00, 0x01]);
        } else {
            hdr.push(0);
        }
        let len = hdr.len() + 1 + chunk.len();
        v.extend([0, 0, 1, 0xBD, (len >> 8) as u8, len as u8]);
        v.extend(hdr);
        v.push(sid);
        v.extend_from_slice(chunk);
        v
    }

    /// A `.sub` holding `spus`, each split into two packs (plus a padding
    /// packet and another sub-stream in between); returns the file and the
    /// offset of each SPU.
    pub(crate) fn sample_sub(spus: &[Vec<u8>]) -> (Vec<u8>, Vec<usize>) {
        let mut sub = Vec::new();
        let mut offsets = Vec::new();
        for spu in spus {
            offsets.push(sub.len());
            let half = spu.len() / 2;
            sub.extend(ps_pack(0x20, &spu[..half], true));
            sub.extend([0, 0, 1, 0xBE, 0, 4, 0xFF, 0xFF, 0xFF, 0xFF]);
            sub.extend(ps_pack(0x21, &[0, 8, 0, 4, 1, 2, 3, 4], false));
            sub.extend(ps_pack(0x20, &spu[half..], false));
            // Padding to a "sector" boundary.
            sub.extend(std::iter::repeat_n(0u8, 32));
        }
        (sub, offsets)
    }

    pub(crate) fn sample_idx(offsets: &[usize], times: &[&str]) -> String {
        let mut idx = IDX_HEADER.to_string();
        idx.push_str("\n# English\nid: en, index: 0\n");
        for (pos, t) in offsets.iter().zip(times) {
            idx.push_str(&format!("timestamp: {t}, filepos: {pos:09x}\n"));
        }
        // A second language is ignored.
        idx.push_str("\nid: fr, index: 1\ntimestamp: 00:00:00:500, filepos: 000000000\n");
        idx
    }

    #[test]
    fn idx_entries_and_delay() {
        let idx = "id: en, index: 0\ntimestamp: 00:00:01:500, filepos: 00000a000\n\
            delay: 00:00:02:000\ntimestamp: 00:01:00:000, filepos: 00000b000\n\
            timestamp: bad, filepos: 1\n\
            id: de, index: 1\ntimestamp: 00:00:00:100, filepos: 0\n";
        let e = parse_idx_entries(idx);
        assert_eq!(e.len(), 2);
        assert!((e[0].start_secs - 1.5).abs() < 1e-9);
        assert_eq!(e[0].filepos, 0xa000);
        assert!((e[1].start_secs - 62.0).abs() < 1e-9);
        assert_eq!(parse_idx_time("-00:00:01:250"), Some(-1.25));
        assert_eq!(parse_idx_time("01:02:03"), None);
    }

    #[test]
    fn ps_spu_reassembly() {
        let spu = sample_spu();
        let (sub, offsets) = sample_sub(&[spu.clone(), spu.clone()]);
        assert!(looks_like_sub(&sub));
        assert_eq!(read_ps_spu(&sub, offsets[0]).as_deref(), Some(&spu[..]));
        assert_eq!(read_ps_spu(&sub, offsets[1]).as_deref(), Some(&spu[..]));
        // Truncated file: whatever was found.
        let cut = &sub[..offsets[1] + 30];
        assert!(read_ps_spu(cut, offsets[1]).is_some_and(|s| s.len() < spu.len()));
        assert_eq!(read_ps_spu(&sub, sub.len() + 10), None);
    }

    #[test]
    fn file_timeline_decodes_on_demand() {
        let mut other = SpuSpec::sample();
        other.colours = [0, 2, 2, 2];
        other.stop_ticks = None;
        let (sub, offsets) = sample_sub(&[sample_spu(), other.build()]);
        // Ten more subtitles (reusing the first SPU) from 100 s on.
        let times: Vec<String> = ["00:00:10:000".to_string(), "00:00:20:000".to_string()]
            .into_iter()
            .chain((0..10).map(|i| format!("00:01:{:02}:000", 40 + i)))
            .collect();
        let mut all_offsets = offsets.clone();
        all_offsets.extend(std::iter::repeat_n(offsets[0], 10));
        let times: Vec<&str> = times.iter().map(String::as_str).collect();
        let idx = sample_idx(&all_offsets, &times);
        let mut file = VobSubFile::parse(&idx, sub).unwrap();
        assert_eq!(file.entries().len(), 12);
        assert_eq!(file.cached_count(), 0);
        assert!(file.active_at(9.0).is_none());
        let a = file.active_at(10.5).unwrap().clone();
        assert_eq!(pixel(&a, 0, 0), [255, 255, 255, 255]);
        assert!(file.active_at(12.5).is_none(), "STP_DSP after ~2 s");
        let b = file.active_at(21.0).unwrap();
        assert_eq!(pixel(b, 0, 0), [255, 0, 0, 255]);
        assert!(file.active_at(24.9).is_some());
        assert!(file.active_at(25.1).is_none(), "default display time");
        assert!(file.active_at(100.5).is_some());
        assert_ne!(a.id, b.id);
        assert_eq!(a.id & FILE_ID_TAG, FILE_ID_TAG);
        assert_eq!(file.cached_count(), 3);
        file.trim_cache(10_000.0);
        assert_eq!(file.cached_count(), 0, "far from the playback position");
        assert_eq!(file.active_at(10.5).map(|b| b.id), Some(a.id), "stable ids");

        assert!(VobSubFile::parse(IDX_HEADER, Vec::new()).is_none());
    }

    #[test]
    fn engine_loads_idx_and_sub_files() {
        let (sub, offsets) = sample_sub(&[sample_spu()]);
        let idx = sample_idx(&offsets, &["00:00:05:000"]);
        let dir = std::env::temp_dir().join(format!("veylo-vobsub-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let idx_path = dir.join("movie.idx");
        let sub_path = dir.join("movie.sub");
        std::fs::write(&idx_path, &idx).unwrap();
        std::fs::write(&sub_path, &sub).unwrap();

        let mut engine = SubtitleEngine::load_file(&idx_path).unwrap();
        assert!(engine.is_bitmap_file());
        assert_eq!(engine.cue_count(), 0);
        assert!(engine.active_bitmap_at(4.0).is_none());
        let b = engine.active_bitmap_at(5.5).expect("bitmap from .idx/.sub");
        assert_eq!((b.x, b.y, b.width, b.height), (101, 400, 4, 4));
        engine.set_delay(2.0);
        assert!(engine.active_bitmap_at(5.5).is_none());
        assert!(engine.active_bitmap_at(7.5).is_some());
        engine.trim_bitmap_cache(7.5);
        assert!(engine.active_bitmap_at(7.5).is_some());

        // Opening the binary .sub finds its .idx.
        let engine = SubtitleEngine::load_file(&sub_path).unwrap();
        assert!(engine.active_bitmap_at(5.5).is_some());

        // An .idx without its .sub fails cleanly.
        std::fs::remove_file(&sub_path).unwrap();
        let e = SubtitleEngine::load_file(&idx_path).unwrap_err();
        assert!(e.to_string().contains(".sub"), "{e}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn read_ps_spu_extreme_pos_does_not_overflow() {
        let data = [0u8; 32];
        assert_eq!(read_ps_spu(&data, usize::MAX), None);
        assert_eq!(read_ps_spu(&data, usize::MAX - 2), None);
        assert_eq!(read_ps_spu(&data, data.len()), None);
    }
}
