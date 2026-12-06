//! High-Performance Hub75 LED Matrix Driver for RP2350 with Embassy
//!
//! This driver achieves ~2100Hz refresh rate with zero CPU overhead using:
//! - 3 coordinated PIO state machines for pixel data, row addressing, and output enable
//! - Chained DMA for continuous operation without CPU intervention
//! - Binary Color Modulation (BCM) for smooth color gradients
//! - Double buffering for tear-free animation
//!
//! # Example
//!
//! ```no_run
//! use hub75_driver::{Hub75, DisplayMemory};
//! use embassy_rp::peripherals::*;
//!
//! // Create static display memory
//! static mut DISPLAY_MEMORY: DisplayMemory = DisplayMemory::new();
//!
//! // Initialize the driver (assuming you have the required pins)
//! let mut display = Hub75::new(
//!     pio0,                           // PIO peripheral
//!     (dma_ch0, dma_ch1, dma_ch2, dma_ch3), // DMA channels
//!     unsafe { &mut DISPLAY_MEMORY }, // Display memory
//!     r1_pin, g1_pin, b1_pin,         // Top half RGB
//!     r2_pin, g2_pin, b2_pin,         // Bottom half RGB  
//!     clk_pin,                        // Pixel clock
//!     addr_a_pin, addr_b_pin,         // Row address pins
//!     addr_c_pin, addr_d_pin, addr_e_pin,
//!     lat_pin,                        // Latch
//!     oe_pin,                         // Output enable
//! );
//!
//! // Draw pixels
//! display.set_pixel(10, 20, Rgb565::RED);
//! display.commit(); // Make changes visible
//! ```

#![no_std]

#[cfg(not(any(
    feature = "size_64x32",
    feature = "size_64x64",
    feature = "size_128x128"
)))]
compile_error!(
    "A display size feature must be enabled. Choose one of: size_64x32, size_64x64, size_128x128"
);

#[cfg(not(any(feature = "color_rgb", feature = "color_gbr")))]
compile_error!("a color order feature should be enabled. Choose one of: color_rgb, color_gbr");

#[cfg(all(feature = "color_rgb", feature = "color_gbr"))]
compile_error!("Cannot enable both color_rgb and color_gbr");

#[cfg(all(feature = "size_64x32", feature = "size_64x64"))]
compile_error!("Cannot enable both size_64x32 and size_64x64");

#[cfg(all(feature = "size_64x32", feature = "size_128x128"))]
compile_error!("Cannot enable both size_64x32 and size_128x128");

#[cfg(all(feature = "size_64x64", feature = "size_128x128"))]
compile_error!("Cannot enable both size_64x64 and size_128x128");

pub mod config;
pub mod dma;
pub mod lut;
pub mod memory;
pub mod pio;

pub use config::*;
use core::convert::Infallible;
use defmt::info;
pub use dma::{DmaStatus, Hub75DmaChannels};
use embassy_rp::peripherals::{DMA_CH0, DMA_CH1, DMA_CH2, DMA_CH3, PIO0};
use embassy_rp::pio::{InterruptHandler, PioPin};
use embassy_rp::{Peri, bind_interrupts};
use embedded_graphics_core::prelude::RgbColor;
use embedded_graphics_core::{
    Pixel,
    draw_target::DrawTarget,
    geometry::{Dimensions, OriginDimensions, Size},
    pixelcolor::Rgb565,
};
pub use memory::DisplayMemory;
pub use pio::Hub75StateMachines;

// Bind PIO interrupts
bind_interrupts!(struct Irqs {
    PIO0_IRQ_0 => InterruptHandler<PIO0>;
});

/// High-performance Hub75 LED matrix driver
///
/// This driver uses a sophisticated hardware-accelerated approach:
/// - PIO state machines handle the low-level Hub75 protocol
/// - DMA provides continuous data flow without CPU intervention
/// - Double buffering enables smooth animations
/// - Binary Color Modulation provides smooth color gradients
pub struct Hub75<'d> {
    /// Chained DMA refresh loop. Declared first so it is dropped (and the
    /// channels stopped) before the state machines it feeds.
    _dma: Hub75DmaChannels<'d>,

    /// PIO state machines for Hub75 control
    _state_machines: Hub75StateMachines<'d>,

    /// Display memory with double buffering
    memory: &'static mut DisplayMemory,

    /// Global brightness control (0-255)
    brightness: u8,
}

impl<'d> Hub75<'d> {
    /// Create a new Hub75 driver instance
    ///
    /// # Arguments
    ///
    /// * `pio` - PIO0 peripheral
    /// * `dma_channels` - Tuple of 4 DMA channels (CH0-CH3)
    /// * `memory` - Static reference to display memory
    /// * Pin assignments following Hub75 standard:
    ///   - `r1_pin`, `g1_pin`, `b1_pin` - RGB for top half
    ///   - `r2_pin`, `g2_pin`, `b2_pin` - RGB for bottom half
    ///   - `clk_pin` - Pixel clock
    ///   - `addr_a_pin` through `addr_e_pin` - 5-bit row address
    ///   - `lat_pin` - Latch signal
    ///   - `oe_pin` - Output enable (active low)
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        pio: Peri<'d, PIO0>,
        dma_channels: (
            Peri<'d, DMA_CH0>,
            Peri<'d, DMA_CH1>,
            Peri<'d, DMA_CH2>,
            Peri<'d, DMA_CH3>,
        ),
        memory: &'static mut DisplayMemory,
        // RGB data pins
        r1_pin: Peri<'d, impl PioPin>,
        g1_pin: Peri<'d, impl PioPin>,
        b1_pin: Peri<'d, impl PioPin>,
        r2_pin: Peri<'d, impl PioPin>,
        g2_pin: Peri<'d, impl PioPin>,
        b2_pin: Peri<'d, impl PioPin>,
        // Control pins
        clk_pin: Peri<'d, impl PioPin>,
        addr_a_pin: Peri<'d, impl PioPin>,
        addr_b_pin: Peri<'d, impl PioPin>,
        addr_c_pin: Peri<'d, impl PioPin>,
        addr_d_pin: Peri<'d, impl PioPin>,
        addr_e_pin: Peri<'d, impl PioPin>,
        lat_pin: Peri<'d, impl PioPin>,
        oe_pin: Peri<'d, impl PioPin>,
    ) -> Self {
        // Initialize memory pointers to point to actual data
        memory.fb_ptr = memory.fb0.as_mut_ptr();
        memory.delay_ptr = memory.delays.as_mut_ptr();

        info!("Initializing Hub75 PIO state machines...");

        // Initialize PIO state machines
        let mut state_machines = Hub75StateMachines::new(
            pio, r1_pin, g1_pin, b1_pin, r2_pin, g2_pin, b2_pin, clk_pin, addr_a_pin, addr_b_pin,
            addr_c_pin, addr_d_pin, addr_e_pin, lat_pin, oe_pin,
        );

        info!("Starting Hub75 state machines...");

        // Start the state machines
        state_machines.start();

        info!("Initializing Hub75 DMA channels...");

        // Safety: `memory` is `'static` and owned by the returned driver, so it
        // outlives the DMA loop; its pointers were initialised above.
        let dma = unsafe { Hub75DmaChannels::new(dma_channels, memory) };

        Self {
            _dma: dma,
            _state_machines: state_machines,
            memory,
            brightness: 255, // Full brightness by default
        }
    }

    /// Set a pixel color in the draw buffer (non-blocking)
    ///
    /// Coordinates are logical: `0..LOGICAL_WIDTH` x `0..LOGICAL_HEIGHT`, the
    /// same space as the [`DrawTarget`] impl. Out-of-range pixels are ignored.
    pub fn set_pixel(&mut self, x: usize, y: usize, color: Rgb565) {
        if x >= LOGICAL_WIDTH || y >= LOGICAL_HEIGHT {
            return;
        }
        let (px, py) = logical_to_physical(x, y);
        self.memory.set_pixel(px, py, color, self.brightness);
    }

    /// Commit the current drawing buffer
    ///
    /// This swaps the double buffers, making the drawn frame visible
    /// and providing a fresh buffer for the next frame.
    ///
    /// Blocks for up to one panel scan (~3ms at 128x128) waiting for the
    /// display DMA to switch to the new buffer — see [`DisplayMemory::commit`].
    pub fn commit(&mut self) {
        self.memory.commit();
    }

    /// Clear the drawing buffer
    ///
    /// Sets all pixels in the draw buffer to black.
    /// Call `commit()` to make the cleared display visible.
    pub fn clear(&mut self) {
        self.memory.clear();
    }

    /// Get mutable access to the internal draw buffer
    ///
    /// This provides direct access to the framebuffer for advanced use cases
    /// like bulk pixel operations. The buffer uses BCM (Binary Code Modulation)
    /// format - see DisplayMemory::set_pixel for encoding details.
    ///
    /// # Returns
    /// Mutable reference to the draw buffer array
    ///
    /// # Safety
    /// You must write data in the correct BCM format. Incorrect data will
    /// cause visual artifacts or incorrect colors.
    pub const fn get_buffer_mut(&mut self) -> &mut [u8; FRAME_SIZE] {
        self.memory.get_draw_buffer_mut()
    }

    /// Set overall brightness (0-255)
    ///
    /// This affects all subsequently drawn pixels.
    /// Existing pixels in the buffer are not affected.
    pub const fn set_brightness(&mut self, brightness: u8) {
        self.brightness = brightness;
    }

    /// Get current brightness setting
    pub const fn get_brightness(&self) -> u8 {
        self.brightness
    }

    /// Draw a test pattern for verification
    ///
    /// Creates a colorful test pattern to verify correct operation:
    /// - Color blocks in different regions
    /// - Gradient in one corner
    pub fn draw_test_pattern(&mut self) {
        self.clear();

        const QW: usize = LOGICAL_WIDTH / 4;
        const QH: usize = LOGICAL_HEIGHT / 4;
        const HALF: usize = LOGICAL_HEIGHT / 2;

        for y in 0..LOGICAL_HEIGHT {
            for x in 0..LOGICAL_WIDTH {
                let color = match (x / QW, y / QH) {
                    (0, 0) => Rgb565::RED,
                    (1, 0) => Rgb565::GREEN,
                    (2, 0) => Rgb565::BLUE,
                    (3, 0) => Rgb565::WHITE,
                    (0, 1) => Rgb565::CYAN,
                    (1, 1) => Rgb565::MAGENTA,
                    (2, 1) => Rgb565::YELLOW,
                    (3, 1) => Rgb565::new(31, 31, 0), // Orange
                    _ => {
                        // Gradient in bottom half (y >= HALF here)
                        let r = (x * 31 / (LOGICAL_WIDTH - 1)) as u8;
                        let g = 31;
                        let b = ((y - HALF) * 31 / (HALF - 1)) as u8;
                        Rgb565::new(r, g, b)
                    }
                };
                self.set_pixel(x, y, color);
            }
        }
    }

    /// Get DMA status for debugging
    pub fn get_dma_status(&self) -> DmaStatus {
        let dma = embassy_rp::pac::DMA;

        DmaStatus {
            ch0_busy: dma.ch(0).ctrl_trig().read().busy(),
            ch1_busy: dma.ch(1).ctrl_trig().read().busy(),
            ch2_busy: dma.ch(2).ctrl_trig().read().busy(),
            ch3_busy: dma.ch(3).ctrl_trig().read().busy(),
            ch0_trans_count: dma.ch(0).trans_count().read().0,
            ch2_trans_count: dma.ch(2).trans_count().read().0,
        }
    }
}

// Implement embedded-graphics traits for easy integration
impl OriginDimensions for Hub75<'_> {
    fn size(&self) -> Size {
        Size::new(LOGICAL_WIDTH as u32, LOGICAL_HEIGHT as u32)
    }
}

impl DrawTarget for Hub75<'_> {
    type Color = Rgb565;
    type Error = Infallible;

    fn draw_iter<I>(&mut self, pixels: I) -> Result<(), Self::Error>
    where
        I: IntoIterator<Item = Pixel<Self::Color>>,
    {
        for Pixel(point, color) in pixels {
            if point.x < 0 || point.y < 0 {
                continue;
            }
            self.set_pixel(point.x as usize, point.y as usize, color);
        }
        Ok(())
    }

    fn clear(&mut self, color: Self::Color) -> Result<(), Self::Error> {
        if color == Rgb565::BLACK {
            // Black encodes as all-zero bit planes (GAMMA8[0] == 0).
            self.memory.clear();
            Ok(())
        } else {
            self.fill_solid(&self.bounding_box(), color)
        }
    }
}

/// Map logical drawing coordinates onto the physical scan chain.
///
/// A 128x128 panel is driven as a 256x64 chain: logical rows 0..64 land on
/// physical columns 128..256, rows 64..128 on columns 0..128. Other sizes map 1:1.
const fn logical_to_physical(x: usize, y: usize) -> (usize, usize) {
    if cfg!(feature = "size_128x128") {
        if y < 64 { (x + 128, y) } else { (x, y - 64) }
    } else {
        (x, y)
    }
}
