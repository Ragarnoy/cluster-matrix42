//! Core types and enums for cluster representation

use core::ops::Not;
use embedded_graphics::prelude::RgbColor;
use serde::{Deserialize, Serialize};

// Fixed-capacity types, the same on every target (see `constants` for the limits).
pub type ClusterString = heapless::String<{ crate::constants::MAX_CLUSTER_NAME }>;
pub type MessageString = heapless::String<{ crate::constants::MAX_MESSAGE_LENGTH }>;
pub type SeatId = heapless::String<{ crate::constants::MAX_SEAT_ID_LENGTH }>;

#[doc = r" Error types."]
pub mod error {
    #[doc = r" Error from a `TryFrom` or `FromStr` implementation."]
    pub struct ConversionError(&'static str);

    impl core::error::Error for ConversionError {}

    impl core::fmt::Display for ConversionError {
        fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> Result<(), core::fmt::Error> {
            f.write_str(self.0)
        }
    }

    impl core::fmt::Debug for ConversionError {
        fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> Result<(), core::fmt::Error> {
            f.write_str(self.0)
        }
    }

    impl From<&'static str> for ConversionError {
        fn from(value: &'static str) -> Self {
            Self(value)
        }
    }
}

#[doc = "`Attribute`"]
#[derive(Deserialize, Serialize, Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[serde(rename_all = "lowercase")]
pub enum Attribute {
    Piscine,
    Exam,
    Silent,
    Event,
    Closed,
}

// Macro to implement Display, FromStr and TryFrom for simple enums
macro_rules! impl_enum_conversions {
    ($enum_type:ty, $(($variant:ident, $str:expr)),+ $(,)?) => {
        impl core::fmt::Display for $enum_type {
            fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                match self {
                    $(Self::$variant => write!(f, $str),)+
                }
            }
        }

        impl core::str::FromStr for $enum_type {
            type Err = error::ConversionError;
            fn from_str(value: &str) -> Result<Self, error::ConversionError> {
                match value {
                    $($str => Ok(Self::$variant),)+
                    _ => Err("invalid value".into()),
                }
            }
        }

        impl TryFrom<&str> for $enum_type {
            type Error = error::ConversionError;
            fn try_from(value: &str) -> Result<Self, error::ConversionError> {
                value.parse()
            }
        }

        impl TryFrom<&ClusterString> for $enum_type {
            type Error = error::ConversionError;
            fn try_from(value: &ClusterString) -> Result<Self, error::ConversionError> {
                value.as_str().parse()
            }
        }

        impl TryFrom<ClusterString> for $enum_type {
            type Error = error::ConversionError;
            fn try_from(value: ClusterString) -> Result<Self, error::ConversionError> {
                value.as_str().parse()
            }
        }
    };
}

impl_enum_conversions!(
    Attribute,
    (Piscine, "piscine"),
    (Exam, "exam"),
    (Silent, "silent"),
    (Event, "event"),
    (Closed, "closed"),
);

#[doc = "`Kind`"]
#[derive(Deserialize, Serialize, Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Mac,
    Lenovo,
    Dell,
    Flex,
}

impl_enum_conversions!(
    Kind,
    (Mac, "mac"),
    (Lenovo, "lenovo"),
    (Dell, "dell"),
    (Flex, "flex"),
);

#[doc = "`Status`"]
#[derive(Deserialize, Serialize, Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Free,
    Taken,
    Reported,
    Broken,
}

impl Not for Status {
    type Output = Self;

    fn not(self) -> Self::Output {
        match self {
            Self::Free => Self::Taken,
            Self::Taken => Self::Free,
            Self::Reported => Self::Free,
            Self::Broken => Self::Free,
        }
    }
}

impl_enum_conversions!(
    Status,
    (Free, "free"),
    (Taken, "taken"),
    (Reported, "reported"),
    (Broken, "broken"),
);

/// Defines [`ClusterId`] from one table: every per-cluster list (`ALL`,
/// `index`, `key`, `label`, serde names, `Display`/`FromStr`) is generated from it.
macro_rules! cluster_ids {
    ($($variant:ident => $key:literal, $label:literal;)+) => {
        /// A cluster, or `Hidden` for none.
        #[derive(Deserialize, Serialize, Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
        pub enum ClusterId {
            #[serde(rename = "hidden")]
            Hidden,
            $(
                #[serde(rename = $key)]
                $variant,
            )+
        }

        impl ClusterId {
            /// Every real cluster (excludes [`ClusterId::Hidden`]), in table
            /// order. This is the storage order of [`crate::models::Layout`]:
            /// `ALL[i].index() == Some(i)`.
            pub const ALL: [Self; Self::COUNT] = [$(Self::$variant),+];

            /// Number of real clusters.
            pub const COUNT: usize = [$($key),+].len();

            /// The id as used in the API and JSON (`f0`, `f1b`, ...).
            pub const fn key(self) -> &'static str {
                match self {
                    Self::Hidden => "hidden",
                    $(Self::$variant => $key,)+
                }
            }

            /// Short label for the display (`F0`, `F1b`, ...; empty for `Hidden`).
            pub const fn label(self) -> &'static str {
                match self {
                    Self::Hidden => "",
                    $(Self::$variant => $label,)+
                }
            }
        }

        impl_enum_conversions!(ClusterId, (Hidden, "hidden"), $(($variant, $key)),+);
    };
}

// The clusters. Adding one: a line here, then a place in the renderer's
// `SIDEBAR` table (a cluster missing there has no bar).
cluster_ids! {
    F0 => "f0", "F0";
    F1 => "f1", "F1";
    F1b => "f1b", "F1b";
    F2 => "f2", "F2";
    F4 => "f4", "F4";
    F6 => "f6", "F6";
}

impl ClusterId {
    /// Position in [`Self::ALL`] (and in a `Layout`), `None` for `Hidden`.
    pub const fn index(self) -> Option<usize> {
        let mut i = 0;
        while i < Self::COUNT {
            if Self::ALL[i] as u8 == self as u8 {
                return Some(i);
            }
            i += 1;
        }
        None
    }
}

// Visualization helpers for Status
impl Status {
    /// Get the display color for this status
    pub const fn color(&self) -> embedded_graphics::pixelcolor::Rgb565 {
        use embedded_graphics::pixelcolor::Rgb565;

        match self {
            Self::Free => Rgb565::WHITE,
            Self::Taken => Rgb565::new(0, 20, 31), // Cyan-ish
            Self::Broken => Rgb565::new(31, 0, 0), // Red
            Self::Reported => Rgb565::new(31, 16, 0), // Orange
        }
    }
}

// Visualization helpers for Kind
impl Kind {
    /// Get the display color for this kind when the seat is taken
    pub const fn taken_color(&self) -> embedded_graphics::pixelcolor::Rgb565 {
        use embedded_graphics::pixelcolor::Rgb565;

        match self {
            Self::Mac => Rgb565::new(0, 0, 31),     // Blue
            Self::Flex => Rgb565::new(31, 31, 0),   // Yellow
            Self::Dell => Rgb565::new(0, 20, 31),   // Cyan-ish
            Self::Lenovo => Rgb565::new(20, 0, 31), // Purple-ish
        }
    }
}

pub type AttributeVec = heapless::Vec<Attribute, { crate::constants::MAX_ATTRIBUTES }>;
