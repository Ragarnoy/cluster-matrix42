//! HTTP client implementation

use crate::error::{Error, Result};
use embedded_nal_async::{Dns, TcpConnect};
use heapless::String;
use reqwless::client::HttpClient;
use reqwless::request::{Method, RequestBuilder};

#[cfg(feature = "tls")]
use reqwless::client::TlsConfig;

/// Configuration for the cluster API client
///
/// There is no timeout setting: `Client` is generic over `embedded-nal-async`
/// and has no clock. Bound requests in the caller (e.g. a socket timeout on
/// the TCP client plus `embassy_time::with_timeout` around the call).
#[derive(Debug, Clone)]
pub struct ClientConfig<const URL_LEN: usize = { crate::MAX_BASE_URL_LENGTH }> {
    /// Base URL of the cluster API server, without a trailing slash
    base_url: String<URL_LEN>,
}

impl<const URL_LEN: usize> ClientConfig<URL_LEN> {
    /// Create a new client configuration
    pub fn new(base_url: &str) -> Result<Self> {
        Ok(Self {
            base_url: String::try_from(base_url).map_err(|_| Error::InvalidUrl)?,
        })
    }
}

/// HTTP client for cluster API
pub struct Client<'a, T: TcpConnect, D: Dns> {
    config: ClientConfig,
    http_client: HttpClient<'a, T, D>,
}

impl<'a, T: TcpConnect, D: Dns> Client<'a, T, D> {
    /// Create a new HTTP client (without TLS)
    ///
    /// # Arguments
    /// * `config` - Client configuration
    /// * `tcp` - TCP connection implementation
    /// * `dns` - DNS resolver implementation
    pub fn new(config: ClientConfig, tcp: &'a T, dns: &'a D) -> Self {
        Self {
            config,
            http_client: HttpClient::new(tcp, dns),
        }
    }

    /// Create a new HTTPS client with TLS support
    ///
    /// # Arguments
    /// * `config` - Client configuration (should use "https://" URLs)
    /// * `tcp` - TCP connection implementation
    /// * `dns` - DNS resolver implementation
    /// * `tls_config` - TLS configuration from TlsConfigBuilder
    ///
    /// # Example
    /// ```no_run
    /// # #[cfg(feature = "tls")] {
    /// use cluster_net::client::{Client, ClientConfig};
    /// use cluster_net::tls::{create_tls_config, TLS_BUFFER_SIZE};
    /// # async fn example<T: embedded_nal_async::TcpConnect, D: embedded_nal_async::Dns>(
    /// #     tcp: &T, dns: &D
    /// # ) {
    /// let mut rx_buf = [0u8; TLS_BUFFER_SIZE];
    /// let mut tx_buf = [0u8; TLS_BUFFER_SIZE];
    /// let seed = 0x1234_5678_9abc_def0; // use a hardware RNG
    /// let tls = create_tls_config(seed, &mut rx_buf, &mut tx_buf);
    ///
    /// let config: ClientConfig<128> = ClientConfig::new("https://api.example.com").unwrap();
    /// let mut client: Client<'_, T, D> = Client::new_with_tls(config, tcp, dns, tls);
    /// # }
    /// # }
    /// ```
    #[cfg(feature = "tls")]
    pub fn new_with_tls(
        config: ClientConfig,
        tcp: &'a T,
        dns: &'a D,
        tls_config: TlsConfig<'a>,
    ) -> Self {
        Self {
            config,
            http_client: HttpClient::new_with_tls(tcp, dns, tls_config),
        }
    }

    /// Perform a GET request to the specified path
    ///
    /// # Arguments
    /// * `path` - The API path to request (e.g., "/cluster/f0")
    /// * `buffer` - Holds the response headers and the whole body
    ///
    /// # Returns
    /// The response body, borrowed from `buffer`. A response that doesn't fit
    /// fails with [`Error::BufferTooSmall`].
    pub async fn get<'buf>(&mut self, path: &str, buffer: &'buf mut [u8]) -> Result<&'buf [u8]> {
        // Construct full URL
        let mut url: String<{ crate::MAX_URL_LENGTH }> = String::new();
        url.push_str(self.config.base_url.as_str())
            .map_err(|_| Error::InvalidUrl)?;
        url.push_str(path).map_err(|_| Error::InvalidUrl)?;

        #[cfg(feature = "defmt")]
        defmt::debug!("GET {}", url.as_str());

        // Create request
        let request = self
            .http_client
            .request(Method::GET, url.as_str())
            .await
            .map_err(|_| Error::HttpError)?;

        // Add common headers
        let headers = [("Accept", "application/json")];
        let mut request_with_headers = request.headers(&headers);

        // Send request and get response
        let response = request_with_headers
            .send(buffer)
            .await
            .map_err(|e| map_reqwless_error(e, Error::ConnectionError))?;

        // Check status code
        let status = response.status;
        if !(200..300).contains(&(status.0)) {
            #[cfg(feature = "defmt")]
            defmt::error!("HTTP error: status {}", status.0);
            return Err(Error::InvalidStatus(status.0));
        }

        // Read response body
        let body = response
            .body()
            .read_to_end()
            .await
            .map_err(|e| map_reqwless_error(e, Error::HttpError))?;

        #[cfg(feature = "defmt")]
        defmt::debug!("Response: {} bytes", body.len());

        Ok(body)
    }

    /// Get the client configuration
    pub fn config(&self) -> &ClientConfig {
        &self.config
    }
}

/// Keep the one reqwless error callers can act on (a too-small buffer);
/// everything else collapses to `fallback`.
fn map_reqwless_error(e: reqwless::Error, fallback: Error) -> Error {
    match e {
        reqwless::Error::BufferTooSmall => Error::BufferTooSmall,
        _ => fallback,
    }
}
