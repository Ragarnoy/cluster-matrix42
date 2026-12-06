//! REST API endpoints for cluster data

use crate::client::Client;
use crate::error::{Error, Result};
use cluster_core::models::{Cluster, Layout};
use cluster_core::types::ClusterId;
use embedded_nal_async::{Dns, TcpConnect};
use heapless::String;

/// API endpoints namespace
pub struct Endpoints;

impl Endpoints {
    /// Get cluster data by ID
    ///
    /// # Arguments
    /// * `client` - HTTP client instance
    /// * `cluster_id` - The cluster ID to fetch
    /// * `buffer` - Buffer for HTTP response
    ///
    /// # Example
    /// ```no_run
    /// # use cluster_net::endpoints::Endpoints;
    /// # use cluster_net::client::{Client, ClientConfig};
    /// # use cluster_core::types::ClusterId;
    /// # async fn example<T: embedded_nal_async::TcpConnect, D: embedded_nal_async::Dns>(client: &mut Client<'_, T, D>) {
    /// let mut buffer = [0u8; cluster_net::CLUSTER_BUFFER_SIZE];
    /// let cluster = Endpoints::get_cluster(client, ClusterId::F0, &mut buffer).await.unwrap();
    /// # }
    /// ```
    pub async fn get_cluster<'c, 'a, T: TcpConnect, D: Dns>(
        client: &'c mut Client<'a, T, D>,
        cluster_id: ClusterId,
        buffer: &mut [u8],
    ) -> Result<Cluster> {
        use core::fmt::Write;

        // Construct path
        let mut path: String<64> = String::new();
        path.push_str("/cluster/").map_err(|_| Error::InvalidUrl)?;
        write!(&mut path, "{}", cluster_id).map_err(|_| Error::InvalidUrl)?;

        // Make request
        let response_body = client.get(path.as_str(), buffer).await?;

        // Parse JSON response
        let cluster = parse::<Cluster>(response_body)?;

        #[cfg(feature = "defmt")]
        defmt::debug!(
            "Fetched cluster: {} with {} seats",
            cluster.name.as_str(),
            cluster.seats.len()
        );

        Ok(cluster)
    }

    /// Get complete layout with all clusters
    ///
    /// Prefer [`Self::get_cluster`] on embedded targets: the response for a full
    /// layout is several times [`crate::CLUSTER_BUFFER_SIZE`], and the returned
    /// `Layout` is ~40 KB on the stack.
    ///
    /// # Arguments
    /// * `client` - HTTP client instance
    /// * `buffer` - Buffer for HTTP response (should be large enough for the entire layout)
    ///
    /// # Example
    /// ```no_run
    /// # use cluster_net::endpoints::Endpoints;
    /// # use cluster_net::client::{Client, ClientConfig};
    /// # async fn example<T: embedded_nal_async::TcpConnect, D: embedded_nal_async::Dns>(client: &mut Client<'_, T, D>) {
    /// // Six full clusters are ~110 KB of JSON; size this for your data.
    /// let mut buffer = [0u8; 6 * cluster_net::CLUSTER_BUFFER_SIZE];
    /// let layout = Endpoints::get_layout(client, &mut buffer).await.unwrap();
    /// # }
    /// ```
    pub async fn get_layout<'c, 'a, T: TcpConnect, D: Dns>(
        client: &'c mut Client<'a, T, D>,
        buffer: &mut [u8],
    ) -> Result<Layout> {
        // Make request
        let response_body = client.get("/layout", buffer).await?;

        // Parse JSON response
        let layout = parse::<Layout>(response_body)?;

        #[cfg(feature = "defmt")]
        defmt::debug!("Fetched complete layout");

        Ok(layout)
    }

    /// Poll for cluster updates
    ///
    /// This endpoint can be called periodically to fetch updated cluster data.
    ///
    /// # Arguments
    /// * `client` - HTTP client instance
    /// * `cluster_id` - The cluster ID to poll
    /// * `buffer` - Buffer for HTTP response
    pub async fn poll_cluster<'c, 'a, T: TcpConnect, D: Dns>(
        client: &'c mut Client<'a, T, D>,
        cluster_id: ClusterId,
        buffer: &mut [u8],
    ) -> Result<Cluster> {
        // Reuse get_cluster for polling
        Self::get_cluster(client, cluster_id, buffer).await
    }
}

/// Parse a JSON response with the same deserializer everywhere, unescaping
/// strings: servers (and `tools/mock_cluster_server.py`, Python's default
/// `ensure_ascii`) send non-ASCII as `\uXXXX`, which plain `from_slice` would
/// keep as raw text. The scratch buffer holds one unescaped string at a time,
/// so it needs the longest one, the message.
fn parse<T: serde::de::DeserializeOwned>(json: &[u8]) -> Result<T> {
    let mut scratch = [0u8; cluster_core::constants::MAX_MESSAGE_LENGTH];
    serde_json_core::from_slice_escaped::<T>(json, &mut scratch)
        .map(|(value, _)| value)
        .map_err(|_| Error::DeserializationError)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_path_construction() {
        let mut path: String<64> = String::new();
        path.push_str("/cluster/").unwrap();
        path.push_str("f0").unwrap();
        assert_eq!(path.as_str(), "/cluster/f0");
    }

    /// The sample layout (generated from `cluster_core::sample`) must parse into
    /// the firmware's types with the same deserializer `get_layout` uses.
    #[test]
    fn test_parse_sample_layout() {
        let json = include_bytes!("../../../simulator/assets/layout.json");
        let layout = parse::<Layout>(json).unwrap();
        let f0 = layout.cluster(ClusterId::F0).unwrap();
        assert_eq!(f0.name.as_str(), "F0");
        assert_eq!(f0.seats.len(), 261);
        assert_eq!(f0.zones.len(), 3);
        assert!(layout.cluster(ClusterId::F1).unwrap().seats.is_empty());
    }

    /// A single cluster, as `get_cluster` receives it.
    #[test]
    fn test_parse_cluster() {
        let json = br#"{"message":"Hi","attributes":["silent"],"name":"F2",
            "seats":[{"id":"f2r1s1","kind":"mac","status":"free","x":1,"y":2}],"zones":[]}"#;
        let cluster = parse::<Cluster>(json).unwrap();
        assert_eq!(cluster.name.as_str(), "F2");
        assert_eq!(cluster.seats[0].id.as_str(), "f2r1s1");
        assert_eq!((cluster.seats[0].x, cluster.seats[0].y), (1, 2));
    }

    /// Escaped strings arrive unescaped: `\u00e0` is `à`, `\"` is `"`. A
    /// message at the length limit must fit even when its JSON is 3x longer.
    #[test]
    fn test_parse_escaped_strings() {
        let json = br#"{"message":"Bienvenue \u00e0 42 \"VIP\"","attributes":[],"name":"F0",
            "seats":[],"zones":[]}"#;
        let cluster = parse::<Cluster>(json).unwrap();
        assert_eq!(cluster.message.as_str(), "Bienvenue \u{e0} 42 \"VIP\"");

        // A message at the limit, every character escaped.
        let mut long: String<1024> = String::try_from(r#"{"message":""#).unwrap();
        for _ in 0..64 {
            long.push_str(r"\u00e9").unwrap(); // é, 2 bytes in UTF-8: 64 x 2 = 128
        }
        long.push_str(r#"","attributes":[],"name":"F0","seats":[],"zones":[]}"#)
            .unwrap();
        let cluster = parse::<Cluster>(long.as_bytes()).unwrap();
        assert_eq!(cluster.message.len(), 128);
    }
}
