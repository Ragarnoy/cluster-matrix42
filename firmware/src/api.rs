//! Cluster API base URLs, set at build time and checked at compile time.
//!
//! ```sh
//! CLUSTER_API_URL=http://10.0.0.5:8080 cargo run --release --features board-devkit --bin cluster_matrix
//! ```
//!
//! Unset or empty means "no server": `cluster_matrix` runs on the sample
//! layout, `eth_test` skips its HTTP tests.

/// Base URL of the cluster API (`http://host[:port][/path]`, no trailing `/`).
/// Used by `cluster_matrix` (polling) and `eth_test` (HTTP tests).
pub const CLUSTER_API_URL: Option<&str> = non_empty(option_env!("CLUSTER_API_URL"));

/// HTTPS base URL for `eth_test`'s TLS test (`https://...`, needs the `tls`
/// feature). The production firmware has no TLS.
pub const CLUSTER_API_HTTPS_URL: Option<&str> = non_empty(option_env!("CLUSTER_API_HTTPS_URL"));

const fn non_empty(value: Option<&'static str>) -> Option<&'static str> {
    match value {
        Some(url) if !url.is_empty() => Some(url),
        _ => None,
    }
}

/// `scheme` prefix, something after it, no trailing `/` (paths are appended as
/// `/cluster/{id}`), no spaces or control characters, and short enough for
/// `cluster_net::client::ClientConfig`.
const fn is_valid_base_url(url: &str, scheme: &str) -> bool {
    let (url, prefix) = (url.as_bytes(), scheme.as_bytes());
    if url.len() <= prefix.len()
        || url.len() > cluster_net::MAX_BASE_URL_LENGTH
        || url[url.len() - 1] == b'/'
    {
        return false;
    }
    let mut i = 0;
    while i < url.len() {
        if (i < prefix.len() && url[i] != prefix[i]) || url[i] <= b' ' || url[i] == 0x7f {
            return false;
        }
        i += 1;
    }
    true
}

// Reject https:// (no TLS in the firmware) or a typo at build time.
const _: () = if let Some(url) = CLUSTER_API_URL {
    assert!(
        is_valid_base_url(url, "http://"),
        "CLUSTER_API_URL must look like http://host[:port][/path], with no trailing slash or \
         spaces and at most 128 bytes (the firmware has no TLS)"
    );
};

const _: () = if let Some(url) = CLUSTER_API_HTTPS_URL {
    assert!(
        is_valid_base_url(url, "https://"),
        "CLUSTER_API_HTTPS_URL must look like https://host[:port][/path], with no trailing slash \
         or spaces and at most 128 bytes"
    );
    assert!(
        cfg!(feature = "tls"),
        "CLUSTER_API_HTTPS_URL is only used by eth_test with --features tls"
    );
};
