//! What the board and panel look like to the HUB75 driver: the color order,
//! the board's wiring quirks and the pins. Everything devkit-specific lives
//! here, selected by the `panel-*` / `board-devkit` features.

use embassy_rp::bind_interrupts;
use embassy_rp::peripherals::PIO0;
use hub75_driver::wiring::{Channel, Wiring};

bind_interrupts!(
    /// Interrupts the display driver needs.
    pub struct DisplayIrqs {
        PIO0_IRQ_0 => embassy_rp::pio::InterruptHandler<PIO0>;
        DMA_IRQ_1 => hub75_driver::DmaInterruptHandler;
    }
);

/// The `embassy_rp::init` configuration for this board.
///
/// Clocks run from the ring oscillator: the devkit's crystal oscillator is
/// faulty, and `embassy_rp::init(Default::default())` (XOSC) hangs before the
/// first log line. Every binary must start with
/// `embassy_rp::init(firmware::board::rp_config())`.
pub fn rp_config() -> embassy_rp::config::Config {
    let mut clocks = embassy_rp::clocks::ClockConfig::rosc();
    clocks.core_voltage = embassy_rp::clocks::CoreVoltage::V1_20;
    embassy_rp::config::Config::new(clocks)
}

/// The devkit PCB with its 128x128 GBR panel.
///
/// The panel alone is [`Gbr`](hub75_driver::wiring::Gbr): its R1/G1/B1 inputs
/// light the blue/red/green LEDs. The board's level shifter swaps two data
/// lines (GPIO1 drives B1, GPIO2 drives G1, same for the bottom half), so the
/// data bits light blue, green, red. Its address lines are rotated (GPIO6
/// drives E, GPIO7..10 drive A..D), so the row address is rotated left by one.
/// The CLK/LAT swap is in [`hub75_display!`](crate::hub75_display).
pub struct Devkit;

impl Wiring for Devkit {
    // Gbr's [Blue, Red, Green] with bits 1 and 2 swapped. (Master's
    // devkit_remap swapped bits 0 and 1 instead: red showed as blue,
    // green as red, blue as green.)
    const DATA_BITS: [Channel; 3] = [Channel::Blue, Channel::Green, Channel::Red];
    const ADDR_ROTATE: u32 = 1;
}

/// The wiring of the selected board/panel.
#[cfg(feature = "board-devkit")]
pub type PanelWiring = Devkit;
/// The wiring of the selected board/panel.
#[cfg(all(not(feature = "board-devkit"), feature = "panel-waveshare-64x32"))]
pub type PanelWiring = hub75_driver::wiring::Rgb;
/// The wiring of the selected board/panel.
#[cfg(all(not(feature = "board-devkit"), not(feature = "panel-waveshare-64x32")))]
pub type PanelWiring = hub75_driver::wiring::Gbr;

/// The display driver for this board.
pub type Display = hub75_driver::Hub75<'static, PanelWiring>;

/// Start the display on this board's pins: `let display = hub75_display!(p);`
/// with `p` the `embassy_rp::Peripherals`. Takes PIO0, DMA CH0-3, GPIO 0-13 and
/// the [`DISPLAY_MEMORY`](crate::DISPLAY_MEMORY) cell.
///
/// Stock wiring: GPIO 11 = CLK, 12 = LAT. The devkit swaps them.
#[macro_export]
macro_rules! hub75_display {
    ($p:ident) => {{
        #[cfg(not(feature = "board-devkit"))]
        let (clk, lat) = ($p.PIN_11, $p.PIN_12);
        #[cfg(feature = "board-devkit")]
        let (clk, lat) = ($p.PIN_12, $p.PIN_11);

        $crate::board::Display::new(
            $p.PIO0,
            $crate::board::DisplayIrqs,
            ::hub75_driver::Hub75Dma {
                ch0: $p.DMA_CH0,
                ch1: $p.DMA_CH1,
                ch2: $p.DMA_CH2,
                ch3: $p.DMA_CH3,
            },
            $crate::DISPLAY_MEMORY.init(::hub75_driver::DisplayMemory::new()),
            ::hub75_driver::Hub75Pins {
                r1: $p.PIN_0,
                g1: $p.PIN_1,
                b1: $p.PIN_2,
                r2: $p.PIN_3,
                g2: $p.PIN_4,
                b2: $p.PIN_5,
                a: $p.PIN_6,
                b: $p.PIN_7,
                c: $p.PIN_8,
                d: $p.PIN_9,
                e: $p.PIN_10,
                clk,
                lat,
                oe: $p.PIN_13,
            },
        )
    }};
}
