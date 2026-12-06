//! HUB75 LED matrix driver for the RP2350, on Embassy.
//!
//! - 3 coordinated PIO state machines for pixel data, row addressing and
//!   output enable
//! - a chained DMA loop that refreshes the panel with no CPU involvement
//! - binary code modulation (8 bits per channel, gamma corrected)
//! - double buffering, with an async [`Hub75::commit`]
//!
//! # Example
//!
//! ```ignore
//! use embassy_rp::{bind_interrupts, peripherals::PIO0, pio};
//! use hub75_driver::{DisplayMemory, DmaInterruptHandler, Hub75, Hub75Dma, Hub75Pins, wiring};
//! use static_cell::StaticCell;
//!
//! bind_interrupts!(struct Irqs {
//!     PIO0_IRQ_0 => pio::InterruptHandler<PIO0>;
//!     DMA_IRQ_1 => DmaInterruptHandler;
//! });
//! static MEMORY: StaticCell<DisplayMemory> = StaticCell::new();
//!
//! let mut display = Hub75::<wiring::Gbr>::new(
//!     p.PIO0,
//!     Irqs,
//!     Hub75Dma { ch0: p.DMA_CH0, ch1: p.DMA_CH1, ch2: p.DMA_CH2, ch3: p.DMA_CH3 },
//!     MEMORY.init(DisplayMemory::new()),
//!     Hub75Pins {
//!         r1: p.PIN_0, g1: p.PIN_1, b1: p.PIN_2, r2: p.PIN_3, g2: p.PIN_4, b2: p.PIN_5,
//!         a: p.PIN_6, b: p.PIN_7, c: p.PIN_8, d: p.PIN_9, e: p.PIN_10,
//!         clk: p.PIN_11, lat: p.PIN_12, oe: p.PIN_13,
//!     },
//! );
//! display.set_pixel(10, 20, Rgb565::RED);
//! display.commit().await; // show it; the next frame starts from black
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

#[cfg(all(feature = "size_64x32", feature = "size_64x64"))]
compile_error!("Cannot enable both size_64x32 and size_64x64");

#[cfg(all(feature = "size_64x32", feature = "size_128x128"))]
compile_error!("Cannot enable both size_64x32 and size_128x128");

#[cfg(all(feature = "size_64x64", feature = "size_128x128"))]
compile_error!("Cannot enable both size_64x64 and size_128x128");

mod config;
mod dma;
mod lut;
mod memory;
mod pio;
pub mod wiring;

use config::*;
pub use config::{LOGICAL_HEIGHT, LOGICAL_WIDTH};
pub use dma::DmaInterruptHandler;
pub use memory::DisplayMemory;

use core::convert::Infallible;
use core::marker::PhantomData;
use dma::Hub75DmaChannels;
use embassy_rp::Peri;
use embassy_rp::interrupt::typelevel::{Binding, DMA_IRQ_1, PIO0_IRQ_0};
use embassy_rp::peripherals::{DMA_CH0, DMA_CH1, DMA_CH2, DMA_CH3, PIO0};
use embassy_rp::pio::{InterruptHandler, PioPin};
use embedded_graphics_core::prelude::RgbColor;
use embedded_graphics_core::{
    Pixel,
    draw_target::DrawTarget,
    geometry::{Dimensions, OriginDimensions, Size},
    pixelcolor::Rgb565,
};
use pio::Hub75StateMachines;
use wiring::Wiring;

/// The four DMA channels the refresh loop uses.
pub struct Hub75Dma<'d> {
    pub ch0: Peri<'d, DMA_CH0>,
    pub ch1: Peri<'d, DMA_CH1>,
    pub ch2: Peri<'d, DMA_CH2>,
    pub ch3: Peri<'d, DMA_CH3>,
}

/// Panel pins, by HUB75 signal name.
///
/// The PIO drives `r1 g1 b1 r2 g2 b2` and `a b c d e` as two consecutive GPIO
/// ranges, so each group must be consecutive and in this order
/// (`Hub75::new` panics otherwise). `clk`, `lat` and `oe` can be any PIO pins.
/// A board that routes the colors or address lines differently describes it
/// with its [`Wiring`].
#[allow(clippy::type_complexity)]
pub struct Hub75Pins<'d, R1, G1, B1, R2, G2, B2, A, B, C, D, E, Clk, Lat, Oe>
where
    R1: PioPin,
    G1: PioPin,
    B1: PioPin,
    R2: PioPin,
    G2: PioPin,
    B2: PioPin,
    A: PioPin,
    B: PioPin,
    C: PioPin,
    D: PioPin,
    E: PioPin,
    Clk: PioPin,
    Lat: PioPin,
    Oe: PioPin,
{
    pub r1: Peri<'d, R1>,
    pub g1: Peri<'d, G1>,
    pub b1: Peri<'d, B1>,
    pub r2: Peri<'d, R2>,
    pub g2: Peri<'d, G2>,
    pub b2: Peri<'d, B2>,
    pub a: Peri<'d, A>,
    pub b: Peri<'d, B>,
    pub c: Peri<'d, C>,
    pub d: Peri<'d, D>,
    pub e: Peri<'d, E>,
    pub clk: Peri<'d, Clk>,
    pub lat: Peri<'d, Lat>,
    pub oe: Peri<'d, Oe>,
}

/// HUB75 panel driver.
///
/// `W` describes the panel's color order and the board's wiring (see
/// [`wiring`]). Drawing goes into a back buffer; [`Self::commit`] shows it.
pub struct Hub75<'d, W: Wiring> {
    /// Chained DMA refresh loop. Declared first so it is dropped (and the
    /// channels stopped) before the state machines it feeds.
    _dma: Hub75DmaChannels<'d>,

    /// PIO state machines for Hub75 control
    _state_machines: Hub75StateMachines<'d>,

    /// Display memory with double buffering
    memory: &'static mut DisplayMemory,

    brightness: u8,

    _wiring: PhantomData<W>,
}

impl<'d, W: Wiring> Hub75<'d, W> {
    /// Start the panel: configure the PIO state machines and the DMA refresh
    /// loop. The panel shows `memory`'s (black) front buffer until the first
    /// [`Self::commit`].
    ///
    /// `irqs` must bind `PIO0_IRQ_0` to `embassy_rp::pio::InterruptHandler<PIO0>`
    /// and `DMA_IRQ_1` to [`DmaInterruptHandler`].
    #[allow(clippy::type_complexity)]
    pub fn new<R1, G1, B1, R2, G2, B2, A, B, C, D, E, Clk, Lat, Oe>(
        pio: Peri<'d, PIO0>,
        irqs: impl Binding<PIO0_IRQ_0, InterruptHandler<PIO0>>
        + Binding<DMA_IRQ_1, DmaInterruptHandler>
        + 'd,
        dma: Hub75Dma<'d>,
        memory: &'static mut DisplayMemory,
        pins: Hub75Pins<'d, R1, G1, B1, R2, G2, B2, A, B, C, D, E, Clk, Lat, Oe>,
    ) -> Self
    where
        R1: PioPin,
        G1: PioPin,
        B1: PioPin,
        R2: PioPin,
        G2: PioPin,
        B2: PioPin,
        A: PioPin,
        B: PioPin,
        C: PioPin,
        D: PioPin,
        E: PioPin,
        Clk: PioPin,
        Lat: PioPin,
        Oe: PioPin,
    {
        memory.fb_ptr = memory.fb0.as_mut_ptr();
        memory.delay_ptr = memory.delays.as_mut_ptr();

        let p = pins;
        let mut state_machines = Hub75StateMachines::new(
            pio, irqs, p.r1, p.g1, p.b1, p.r2, p.g2, p.b2, p.clk, p.a, p.b, p.c, p.d, p.e, p.lat,
            p.oe,
        );
        state_machines.start();

        // Safety: `memory` is `'static` and owned by the returned driver, so it
        // outlives the DMA loop; its pointers were initialised above.
        let dma = unsafe { Hub75DmaChannels::new((dma.ch0, dma.ch1, dma.ch2, dma.ch3), memory) };

        Self {
            _dma: dma,
            _state_machines: state_machines,
            memory,
            brightness: u8::MAX,
            _wiring: PhantomData,
        }
    }

    /// Set a pixel color in the draw buffer.
    ///
    /// Coordinates are logical: `0..LOGICAL_WIDTH` x `0..LOGICAL_HEIGHT`, the
    /// same space as the [`DrawTarget`] impl. Out-of-range pixels are ignored.
    pub fn set_pixel(&mut self, x: usize, y: usize, color: Rgb565) {
        if x >= LOGICAL_WIDTH || y >= LOGICAL_HEIGHT {
            return;
        }
        let (px, py) = logical_to_physical(x, y);
        self.memory.set_pixel::<W>(px, py, color);
    }

    /// Show the drawn frame, then clear the draw buffer for the next one.
    ///
    /// Waits (without blocking the executor) until the display DMA has moved
    /// onto the new frame, which takes up to one panel scan: the old buffer
    /// can only be reused once nothing reads it any more.
    ///
    /// Not cancel-safe: always await it to completion. If the future is
    /// dropped mid-wait (`select`, `with_timeout`), the buffers have already
    /// been swapped, so the next frame is drawn into the buffer that may still
    /// be on screen (tearing), and it was never cleared.
    pub async fn commit(&mut self) {
        let shown = self.memory.publish();
        dma::wait_for_scan_in(shown).await;
        self.memory.clear();
    }

    /// Clear the draw buffer to black.
    pub fn clear(&mut self) {
        self.memory.clear();
    }

    /// Set the panel brightness (255 = full).
    ///
    /// Scales how long each bit plane is lit, so it applies to what is on the
    /// panel now, from the next scan, without redrawing. Low values cost some
    /// color depth (the darkest bit planes bottom out at one cycle), and 0 is
    /// very dim rather than off: clear the frame for black.
    pub fn set_brightness(&mut self, brightness: u8) {
        self.brightness = brightness;
        self.memory.set_delays(compute_bcm_delays(brightness));
    }

    /// The current brightness.
    pub const fn brightness(&self) -> u8 {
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
}

// Implement embedded-graphics traits for easy integration
impl<W: Wiring> OriginDimensions for Hub75<'_, W> {
    fn size(&self) -> Size {
        Size::new(LOGICAL_WIDTH as u32, LOGICAL_HEIGHT as u32)
    }
}

impl<W: Wiring> DrawTarget for Hub75<'_, W> {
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
