//! What the host adds to the player's own figures in the stats overlay.

/// Frame counters the host keeps itself (the engine's `decoded_frames` counts engine-side).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct HostCounters {
    /// Frames received from the engine.
    pub decoded: u64,
    /// Frames whose pixels were uploaded (CPU path) or imported (DMA-BUF).
    pub uploaded: u64,
    /// Frames presented.
    pub drawn: u64,
    /// Frames replaced by a newer one before they were drawn.
    pub coalesced: u64,
    /// Peak brightness measured in the picture (HDR), if measured.
    pub dynamic_peak_nits: Option<f32>,
    /// Which output shows the picture, where the platform has more than one (Android).
    pub video_output: Option<VideoOutput>,
}

/// The video output of a stream: the GPU renderer, or the decoder straight into a display layer
/// under the interface.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VideoOutput {
    /// The decoder renders into the display's own layer (no copy, no draw).
    pub direct: bool,
    /// The picture reaches the display as HDR (not tone-mapped).
    pub hdr: bool,
    /// What reaches the display, in words: "Dolby Vision", "HDR10", "HDR10+", "HLG", "SDR",
    /// or "SDR tone-mapped" (HDR made SDR by the GPU renderer).
    pub signal: &'static str,
    /// Why this output (fixed words from the player's policy), e.g. why direct was declined.
    pub reason: &'static str,
    /// Direct output: pictures released to the display in this session, and dropped as late.
    pub rendered: u64,
    pub late: u64,
}
