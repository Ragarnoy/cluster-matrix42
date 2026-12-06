//! Display memory management with double buffering

use crate::config::*;
use crate::lut::GAMMA8;
use crate::wiring::Wiring;
use core::mem::MaybeUninit;
use core::sync::atomic::{Ordering, compiler_fence};
use embedded_graphics_core::pixelcolor::Rgb565;
use embedded_graphics_core::prelude::RgbColor;

/// Double-buffered framebuffer with hardware-optimized layout
///
/// The memory layout is optimized for the PIO+DMA scanning pattern:
/// - Data is arranged as \[row]\[bit_plane]\[column]
/// - Each byte contains packed RGB data for 2 pixels (top/bottom half)
/// - Double buffering allows drawing while previous frame displays
///
/// `repr(C, align(4))` is load-bearing:
/// - DMA CH0 reads the framebuffers with word-sized transfers, so `fb0` and
///   `fb1` must be 4-byte aligned.
/// - The two framebuffers must not be adjacent. After a pass, CH0's read
///   address is left one past the end of the buffer it scanned; if that were
///   the start of the other buffer, `commit()` (which watches the read
///   address) could take "just finished fb0" for "now scanning fb1" and return
///   a frame early. `fb_ptr` sits between them for that reason.
///
/// With `repr(Rust)` the field order, and so both properties, is unspecified.
#[repr(C, align(4))]
pub struct DisplayMemory {
    /// Primary framebuffer
    pub(crate) fb0: [u8; FRAME_SIZE],

    /// Pointer to the currently active buffer (read by DMA CH1). Also keeps
    /// `fb0` and `fb1` apart, see above.
    pub(crate) fb_ptr: *mut u8,

    /// Secondary framebuffer
    pub(crate) fb1: [u8; FRAME_SIZE],

    /// Binary Color Modulation delay values (read by DMA CH2 every scan)
    pub(crate) delays: [u32; COLOR_BITS],

    /// Pointer to delay array (read by DMA CH3)
    pub(crate) delay_ptr: *mut u32,

    /// Which buffer is currently active (false = fb0, true = fb1)
    current_buffer: bool,
}

// Word DMA needs both framebuffers 4-byte aligned.
const _: () = assert!(
    FRAME_SIZE.is_multiple_of(4)
        && core::mem::offset_of!(DisplayMemory, fb0).is_multiple_of(4)
        && core::mem::offset_of!(DisplayMemory, fb1).is_multiple_of(4),
    "framebuffers must be word aligned for DMA"
);
// Neither framebuffer may start where the other ends (see `DisplayMemory`).
const _: () = assert!(
    core::mem::offset_of!(DisplayMemory, fb1)
        != core::mem::offset_of!(DisplayMemory, fb0) + FRAME_SIZE
        && core::mem::offset_of!(DisplayMemory, fb0)
            != core::mem::offset_of!(DisplayMemory, fb1) + FRAME_SIZE,
    "fb0 and fb1 must not be adjacent"
);

impl Default for DisplayMemory {
    fn default() -> Self {
        Self::new()
    }
}

impl DisplayMemory {
    /// Create zeroed display memory at full brightness.
    ///
    /// It is large (two frames), so put it in a `static` (e.g. a `StaticCell`)
    /// and hand the `&'static mut` to [`crate::Hub75::new`].
    pub fn new() -> Self {
        unsafe {
            let mut memory = MaybeUninit::<Self>::uninit();
            let ptr = memory.as_mut_ptr();

            // Initialize framebuffers to zero
            core::ptr::write_bytes(
                core::ptr::addr_of_mut!((*ptr).fb0).cast::<u8>(),
                0,
                FRAME_SIZE,
            );
            core::ptr::write_bytes(
                core::ptr::addr_of_mut!((*ptr).fb1).cast::<u8>(),
                0,
                FRAME_SIZE,
            );

            // Initialize delays
            core::ptr::write(
                core::ptr::addr_of_mut!((*ptr).delays),
                compute_bcm_delays(u8::MAX),
            );

            // Initialize other fields
            core::ptr::write(
                core::ptr::addr_of_mut!((*ptr).fb_ptr),
                core::ptr::null_mut(),
            );
            core::ptr::write(
                core::ptr::addr_of_mut!((*ptr).delay_ptr),
                core::ptr::null_mut(),
            );
            core::ptr::write(core::ptr::addr_of_mut!((*ptr).current_buffer), false);

            memory.assume_init()
        }
    }

    /// Swap buffers and publish the newly drawn one to DMA CH1.
    ///
    /// Returns the published buffer's address range. The old buffer must not be
    /// touched until DMA CH0 reads from inside that range: CH1 only picks up
    /// `fb_ptr` at the end of the current scan pass, so clearing or drawing into
    /// the old buffer before then blanks the rest of the frame being scanned out
    /// (the cause of visible shimmering at 128x128). Call [`Self::clear`] after
    /// that wait to start the next frame from black.
    pub(crate) fn publish(&mut self) -> core::ops::Range<u32> {
        self.current_buffer = !self.current_buffer;

        let new_ptr = if self.current_buffer {
            self.fb1.as_mut_ptr()
        } else {
            self.fb0.as_mut_ptr()
        };
        // The fence keeps every pixel write above ordered before the pointer
        // store, and the volatile write guarantees the store is emitted: the
        // compiler cannot see the hardware reading `fb_ptr`.
        compiler_fence(Ordering::Release);
        // Safety: `fb_ptr` is a valid, aligned field of `self`.
        unsafe { core::ptr::write_volatile(&raw mut self.fb_ptr, new_ptr) };

        let start = new_ptr as u32;
        start..start + FRAME_SIZE as u32
    }

    /// Replace the BCM delay table. DMA CH2 re-reads it every scan, so the
    /// change shows on the next pass; one pass may mix old and new values.
    pub(crate) fn set_delays(&mut self, delays: [u32; COLOR_BITS]) {
        for (i, value) in delays.into_iter().enumerate() {
            // Safety: in-bounds, aligned field of `self`; volatile because the
            // DMA engine reads it behind the compiler's back.
            unsafe { core::ptr::write_volatile(&raw mut self.delays[i], value) };
        }
    }

    /// Get the currently inactive buffer for drawing
    const fn get_draw_buffer(&mut self) -> &mut [u8; FRAME_SIZE] {
        if self.current_buffer {
            &mut self.fb0
        } else {
            &mut self.fb1
        }
    }

    /// Encode a pixel into the draw buffer.
    ///
    /// `x`/`y` are physical scan-chain coordinates (`0..DISPLAY_WIDTH`,
    /// `0..DISPLAY_HEIGHT`); out-of-range pixels are ignored.
    pub(crate) fn set_pixel<W: Wiring>(&mut self, x: usize, y: usize, color: Rgb565) {
        if x >= DISPLAY_WIDTH || y >= DISPLAY_HEIGHT {
            return;
        }

        // Bottom half of the panel goes to r2/g2/b2.
        let shift = if y >= ACTIVE_ROWS { 3 } else { 0 };

        // Gamma-corrected 8-bit channels, indexed by `Channel`.
        let channels = [
            GAMMA8[(color.r() << 3) as usize],
            GAMMA8[(color.g() << 2) as usize],
            GAMMA8[(color.b() << 3) as usize],
        ];
        let bit0 = channels[W::DATA_BITS[0] as usize];
        let bit1 = channels[W::DATA_BITS[1] as usize];
        let bit2 = channels[W::DATA_BITS[2] as usize];

        // Boards with rotated address lines: rotate the row address left so the
        // panel sees the intended row. ACTIVE_ROWS is a power of two on every
        // HUB75 panel.
        const ADDR_BITS: u32 = ACTIVE_ROWS.trailing_zeros();
        const _: () = assert!(ACTIVE_ROWS.is_power_of_two());
        let row = y % ACTIVE_ROWS;
        let row = if W::ADDR_ROTATE == 0 {
            row
        } else {
            ((row << W::ADDR_ROTATE) | (row >> (ADDR_BITS - W::ADDR_ROTATE))) & (ACTIVE_ROWS - 1)
        };

        let base_idx = x + row * DISPLAY_WIDTH * COLOR_BITS;
        let draw_buffer = self.get_draw_buffer();

        for b in 0..COLOR_BITS {
            let packed = (((bit2 >> b) & 1) << 2) | (((bit1 >> b) & 1) << 1) | ((bit0 >> b) & 1);
            let idx = base_idx + b * DISPLAY_WIDTH;
            draw_buffer[idx] = (draw_buffer[idx] & !(0b111 << shift)) | (packed << shift);
        }
    }

    /// Clear the draw buffer
    pub(crate) fn clear(&mut self) {
        self.get_draw_buffer().fill(0);
    }
}

// Safety: the raw pointers only ever point into this same struct, and all
// mutation goes through `&mut self`. The DMA engine reads concurrently, which
// is why `publish` and `set_delays` use volatile writes.
unsafe impl Send for DisplayMemory {}
unsafe impl Sync for DisplayMemory {}
