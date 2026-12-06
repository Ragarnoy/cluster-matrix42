//! Configuration constants and types for the Hub75 driver

/// Width of the physical scan chain the framebuffer is laid out for.
pub(crate) const DISPLAY_WIDTH: usize = if cfg!(feature = "size_128x128") {
    256
} else {
    64
};

/// Height of the physical scan chain.
pub(crate) const DISPLAY_HEIGHT: usize = if cfg!(feature = "size_64x32") { 32 } else { 64 };

/// Logical width as seen by drawing code (`Hub75::set_pixel`, `DrawTarget`).
///
/// `DISPLAY_WIDTH`/`DISPLAY_HEIGHT` describe the physical scan chain the
/// framebuffer is laid out for. A 128x128 panel is driven as a 256x64 chain,
/// so its logical size differs; every other size maps 1:1.
pub const LOGICAL_WIDTH: usize = if cfg!(feature = "size_128x128") {
    128
} else {
    DISPLAY_WIDTH
};

/// Logical height as seen by drawing code. See [`LOGICAL_WIDTH`].
pub const LOGICAL_HEIGHT: usize = if cfg!(feature = "size_128x128") {
    128
} else {
    DISPLAY_HEIGHT
};

/// Number of rows that need to be addressed (dual-scan panels use half)
pub(crate) const ACTIVE_ROWS: usize = DISPLAY_HEIGHT / 2; // 32 rows (requires 5 address bits)

/// Color depth in bits (affects refresh rate vs color quality trade-off)
pub(crate) const COLOR_BITS: usize = 8;

/// Total memory required for one complete frame
/// Layout: \[row]\[bit_plane]\[column] -> packed RGB data
pub(crate) const FRAME_SIZE: usize = ACTIVE_ROWS * COLOR_BITS * DISPLAY_WIDTH;

/// OE on-time unit at full brightness: bit plane `n` is lit for
/// `2^n * BCM_BRIGHTNESS` cycles when [`crate::Hub75::set_brightness`] is 255.
///
/// Refresh rate is unaffected as long as the top bit plane's on-time
/// (128 * BCM_BRIGHTNESS OE cycles) stays below the time the data SM
/// needs to shift one line (DISPLAY_WIDTH * 2 * DATA_SM_CLOCK_DIV sys
/// cycles, i.e. 1536 at 256px/div 3) — values above ~11 start trading
/// refresh for brightness. If overall brightness or gradient linearity
/// looks wrong, this constant and `compute_bcm_delays` are the knobs.
const BCM_BRIGHTNESS: u32 = 5;

/// Compute the BCM delay table for a brightness (0-255).
///
/// Bit plane `n` is lit for `2^n * BCM_BRIGHTNESS * brightness / 255` cycles,
/// rounded, and at least 1. The OE state machine's `jmp x-- delay` loop runs
/// for delay+1 cycles, hence the -1. At 255 the on-times are exactly binary
/// (B, 2B, 4B, ...); at low brightness the lowest planes bottom out at one
/// cycle, so dim settings lose a little color depth.
pub(crate) const fn compute_bcm_delays(brightness: u8) -> [u32; COLOR_BITS] {
    let mut delays = [0u32; COLOR_BITS];
    let mut i = 0;
    while i < COLOR_BITS {
        let full = (1u32 << i) * BCM_BRIGHTNESS;
        let on = (full * brightness as u32 + 127) / 255;
        delays[i] = if on == 0 { 0 } else { on - 1 };
        i += 1;
    }
    delays
}

/// PIO clock dividers for different state machines
pub(crate) mod pio_clocks {
    use fixed_macro::__fixed::types::U24F8;

    pub(crate) const DATA_SM_CLOCK_DIV: U24F8 = U24F8::lit("3.0");
    pub(crate) const ROW_SM_CLOCK_DIV: U24F8 = U24F8::lit("1.0");
    pub(crate) const OE_SM_CLOCK_DIV: U24F8 = U24F8::lit("1.0");
}

/// DMA DREQ (Data Request) values for PIO0
pub(crate) mod dma_dreq {
    /// PIO0 SM0 TX FIFO data request
    pub(crate) const DATA_SM: u8 = 0; // PIO0_TX0

    /// PIO0 SM2 TX FIFO data request
    pub(crate) const OE_SM: u8 = 2; // PIO0_TX2
}
