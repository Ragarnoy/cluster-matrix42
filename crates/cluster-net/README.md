# cluster-net

A `no_std` async HTTP client for the cluster API, built on `reqwless` and
`embedded-nal-async`. Responses are parsed with `serde-json-core` straight into
`cluster-core`'s fixed-capacity types.

The API contract, the build-time `CLUSTER_API_URL` and the mock server are described in the
main README (Cluster API section).

## Usage

```rust
use cluster_core::types::ClusterId;
use cluster_net::client::{Client, ClientConfig};
use cluster_net::endpoints::Endpoints;
use cluster_net::{CLUSTER_BUFFER_SIZE, Result};

async fn occupancy<T, D>(tcp: &T, dns: &D, buffer: &mut [u8; CLUSTER_BUFFER_SIZE]) -> Result<u8>
where
    T: embedded_nal_async::TcpConnect,
    D: embedded_nal_async::Dns,
{
    // Base URL without a trailing slash; paths are appended as /cluster/{id}.
    let config = ClientConfig::new("http://192.168.1.10:8080")?;
    let mut client = Client::new(config, tcp, dns);

    let cluster = Endpoints::get_cluster(&mut client, ClusterId::F0, buffer).await?;
    Ok(cluster.get_stats().occupancy_percentage())
}
```

- **Buffers:** one compact-JSON cluster (270 seats max) fits `CLUSTER_BUFFER_SIZE` (24 KB).
  `Endpoints::get_layout` fetches every cluster at once: up to ~110 KB of JSON, parsed into a
  `Layout` of ~40 KB on the RP2350 (~67 KB on a 64-bit host). It's meant for hosts and tests, not
  the firmware.
- **Timeouts:** the client has none of its own. Bound each request with the socket timeout and
  `embassy_time::with_timeout`, as `cluster_matrix` does.
- **Errors:** every call returns `cluster_net::Result`; `Error` distinguishes connection, HTTP
  status, parse/deserialization, buffer size, timeout and URL errors.

## TLS (`tls` feature)

`Client::new_with_tls` takes an `embedded-tls` configuration from
`cluster_net::tls::create_tls_config` (no certificate verification) or
`create_tls_config_with_psk` (pre-shared key). Both need a caller-supplied RNG seed and two
`TLS_BUFFER_SIZE` (16 KB) buffers. Certificate verification is not available, and TLS has not
been tested against a real server; the production firmware uses plain HTTP.

## Features

- `std`: serde's `std` support, for host use and tests.
- `defmt`: defmt logging (also enables `reqwless/defmt`).
- `tls`: HTTPS through `embedded-tls`.
