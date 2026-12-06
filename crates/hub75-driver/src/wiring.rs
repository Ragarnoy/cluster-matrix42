//! How a panel and its board are wired, as seen by the pixel encoder.
//!
//! The PIO shifts the six data pins (`r1 g1 b1 r2 g2 b2`) and the five address
//! pins (`a..e`) as consecutive GPIO ranges, so a board that routes those
//! signals differently cannot be fixed by passing the pins in another order.
//! The correction happens when a pixel is encoded instead, described by a
//! [`Wiring`] type the application picks. Its values are associated constants,
//! so the encoder is specialised at compile time and pays nothing for it.

/// A color channel of the source pixel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Channel {
    Red = 0,
    Green = 1,
    Blue = 2,
}

/// Panel and board wiring.
pub trait Wiring {
    /// The color each data bit carries, in pin order: index 0 drives `r1`/`r2`,
    /// 1 drives `g1`/`g2`, 2 drives `b1`/`b2`.
    ///
    /// A plain RGB panel is `[Red, Green, Blue]`; a panel whose LEDs are
    /// ordered GBR is `[Blue, Red, Green]`.
    const DATA_BITS: [Channel; 3];

    /// Rotate the row address left by this many bits before it is sent.
    ///
    /// For boards whose address lines are wired rotated (e.g. GPIO `a` drives
    /// the panel's `E`). Must be smaller than the number of address bits.
    const ADDR_ROTATE: u32 = 0;
}

/// A panel with the usual RGB order, wired straight.
pub struct Rgb;

impl Wiring for Rgb {
    const DATA_BITS: [Channel; 3] = [Channel::Red, Channel::Green, Channel::Blue];
}

/// A panel with GBR-ordered LEDs, wired straight.
pub struct Gbr;

impl Wiring for Gbr {
    const DATA_BITS: [Channel; 3] = [Channel::Blue, Channel::Red, Channel::Green];
}
