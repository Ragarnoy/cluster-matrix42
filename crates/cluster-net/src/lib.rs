#![no_std]
#![doc = "cluster-net: REST API client library for cluster-matrix"]
#![doc = ""]
#![doc = "A no_std library for making HTTP requests to a cluster server."]
#![doc = "Provides read-only access to cluster data via REST API."]
#![doc = ""]
#![doc = "# API contract"]
#![doc = ""]
#![doc = "- `GET {base}/cluster/{id}` returns one `cluster_core::models::Cluster` as JSON,"]
#![doc = "  where `id` is one of `f0`, `f1`, `f1b`, `f2`, `f4`, `f6`. This is what the"]
#![doc = "  firmware polls."]
#![doc = "- `GET {base}/layout` returns a whole `Layout` (all clusters). Its response and the"]
#![doc = "  parsed value (~40 KB) are too large for the firmware; it's for hosts and tests."]
#![doc = ""]
#![doc = "Send compact JSON (no indentation): a full 270-seat cluster is then ~18 KB and"]
#![doc = "fits [`CLUSTER_BUFFER_SIZE`]."]

#[cfg(feature = "std")]
extern crate std;

pub mod client;
pub mod endpoints;
mod error;

#[cfg(feature = "tls")]
pub mod tls;

// Re-export commonly used types
pub use client::Client;
pub use error::{Error, Result};

#[cfg(feature = "tls")]
pub use tls::{create_tls_config, create_tls_config_with_psk};

/// Response buffer size for one `GET /cluster/{id}` (headers + body).
///
/// A compact-JSON seat is ~63 bytes, so a full cluster (`MAX_SEATS_PER_CLUSTER`
/// = 270 seats) plus message, zones and headers is ~18 KB. 24 KB leaves margin.
pub const CLUSTER_BUFFER_SIZE: usize = 24 * 1024;

/// Longest base URL a default [`client::ClientConfig`] holds; longer ones fail
/// with [`Error::InvalidUrl`].
pub const MAX_BASE_URL_LENGTH: usize = 128;

/// Maximum URL length (base URL plus request path)
const MAX_URL_LENGTH: usize = 256;

/// Maximum number of headers in a request
pub const MAX_HEADERS: usize = 8;
