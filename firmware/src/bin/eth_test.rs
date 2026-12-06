//! cluster-net test on RP2350 with WIZnet W6100 ethernet
//!
//! This example tests the cluster-net library on embedded hardware,
//! demonstrating HTTP (and optionally HTTPS) requests to fetch cluster data.
//!
//! Hardware configuration:
//! - WIZnet W6100 ethernet chip
//! - Pin mapping: MISO=16, MOSI=19, SCLK=18, CSn=17, RSTn=20, INTn=21

#![no_std]
#![no_main]

use cluster_core::types::ClusterId;
use cluster_net::CLUSTER_BUFFER_SIZE;
use cluster_net::client::{Client, ClientConfig};
use cluster_net::endpoints::Endpoints;
use defmt::*;
use embassy_executor::Spawner;
use embassy_futures::yield_now;
use embassy_net::dns::DnsSocket;
use embassy_net::tcp::client::{TcpClient, TcpClientState};
use embassy_net::{Stack, StackResources};
use embassy_net_wiznet::chip::W6100;
use embassy_net_wiznet::{Device, Runner, State};
use embassy_rp::clocks::RoscRng;
use embassy_rp::gpio::{Input, Level, Output, Pull};
use embassy_rp::peripherals::SPI0;
use embassy_rp::spi::{Async, Config as SpiConfig, Spi};
use embassy_rp::{bind_interrupts, dma};
use embassy_time::{Delay, Timer};
use embedded_hal_bus::spi::ExclusiveDevice;
#[cfg(feature = "tls")]
use firmware::api::CLUSTER_API_HTTPS_URL;
use firmware::api::CLUSTER_API_URL;
use static_cell::{ConstStaticCell, StaticCell};
use {defmt_rtt as _, panic_probe as _};

bind_interrupts!(struct Irqs {
    DMA_IRQ_0 => dma::InterruptHandler<embassy_rp::peripherals::DMA_CH0>,
                 dma::InterruptHandler<embassy_rp::peripherals::DMA_CH1>;
});

// Server URLs come from firmware::api (CLUSTER_API_URL, CLUSTER_API_HTTPS_URL),
// set at build time.
const TEST_INTERVAL_SECS: u64 = 30;

/// One cluster response (a full cluster fits, see `CLUSTER_BUFFER_SIZE`).
static CLUSTER_BUFFER: ConstStaticCell<[u8; CLUSTER_BUFFER_SIZE]> =
    ConstStaticCell::new([0; CLUSTER_BUFFER_SIZE]);

/// The `/layout` response. A layout of six full clusters is ~110 KB, more than
/// this test can spare; 32 KB holds the sample layout (one full cluster, the
/// others empty), which is what `tools/mock_cluster_server.py` serves.
const LAYOUT_BUFFER_SIZE: usize = 32 * 1024;
static LAYOUT_BUFFER: ConstStaticCell<[u8; LAYOUT_BUFFER_SIZE]> =
    ConstStaticCell::new([0; LAYOUT_BUFFER_SIZE]);

/// SPI device the W6100 sits on.
type W6100Spi = ExclusiveDevice<Spi<'static, SPI0, Async>, Output<'static>, Delay>;
type W6100Runner = Runner<'static, W6100, W6100Spi, Input<'static>, Output<'static>>;

#[embassy_executor::task]
async fn ethernet_task(runner: W6100Runner) -> ! {
    runner.run().await
}

#[embassy_executor::task]
async fn net_task(mut runner: embassy_net::Runner<'static, Device<'static>>) -> ! {
    runner.run().await
}

#[embassy_executor::main]
async fn main(spawner: Spawner) {
    info!("Starting cluster-net hardware test on RP2350 + W6100");

    let p = embassy_rp::init(firmware::board::rp_config());
    let mut rng = RoscRng;

    // W6100 SPI configuration
    info!("Configuring W6100 ethernet...");
    let mut spi_cfg = SpiConfig::default();
    spi_cfg.frequency = 50_000_000;

    // Pin mapping: MISO=16, MOSI=19, SCLK=18, CSn=17, RSTn=20, INTn=21
    let (miso, mosi, clk) = (p.PIN_16, p.PIN_19, p.PIN_18);
    let spi = Spi::new(p.SPI0, clk, mosi, miso, p.DMA_CH0, p.DMA_CH1, Irqs, spi_cfg);
    let cs = Output::new(p.PIN_17, Level::High);
    let w6100_int = Input::new(p.PIN_21, Pull::Up);
    let w6100_reset = Output::new(p.PIN_20, Level::High);

    let mac_addr = [0x02, 0x00, 0x00, 0x00, 0x00, 0x01];
    static STATE: StaticCell<State<8, 8>> = StaticCell::new();
    let state = STATE.init(State::<8, 8>::new());

    let spi_dev = ExclusiveDevice::new(spi, cs, Delay).unwrap();

    let (device, runner) =
        match embassy_net_wiznet::new(mac_addr, state, spi_dev, w6100_int, w6100_reset).await {
            Ok(driver) => driver,
            Err(e) => {
                error!(
                    "W6100 init failed: {}. Check the chip, its SPI wiring and power.",
                    Debug2Format(&e)
                );
                return;
            }
        };

    spawner.spawn(unwrap!(ethernet_task(runner)));

    // Generate random seed for network stack
    let seed = rng.next_u64();

    // Init network stack with DHCP
    info!("Initializing network stack...");
    static RESOURCES: StaticCell<StackResources<3>> = StaticCell::new();
    let (stack, runner) = embassy_net::new(
        device,
        embassy_net::Config::dhcpv4(Default::default()),
        RESOURCES.init(StackResources::new()),
        seed,
    );

    // Launch network task
    spawner.spawn(unwrap!(net_task(runner)));

    // Wait for network configuration
    info!("Waiting for DHCP...");
    let cfg = wait_for_config(stack).await;
    info!("Network configured!");
    info!("  IP address:  {:?}", cfg.address.address());
    info!("  Gateway:     {:?}", cfg.gateway);
    info!("  DNS servers: {:?}", cfg.dns_servers);

    // Wait a bit for network to stabilize
    Timer::after_secs(2).await;

    static TCP_STATE: StaticCell<TcpClientState<1, 4096, 4096>> = StaticCell::new();
    let tcp = TcpClient::new(stack, TCP_STATE.init(TcpClientState::new()));
    let dns = DnsSocket::new(stack);
    let buffer = CLUSTER_BUFFER.take();

    // HTTPS test: needs the `tls` feature and CLUSTER_API_HTTPS_URL.
    #[cfg(feature = "tls")]
    match CLUSTER_API_HTTPS_URL {
        Some(url) => {
            info!("Starting HTTPS tests against {}", url);
            test_https_client(&tcp, &dns, url, buffer).await;
        }
        None => warn!("CLUSTER_API_HTTPS_URL not set at build time: skipping the HTTPS test"),
    }

    let Some(url) = CLUSTER_API_URL else {
        warn!(
            "CLUSTER_API_URL not set at build time: skipping the HTTP tests \
             (e.g. CLUSTER_API_URL=http://<host>:8080 with tools/mock_cluster_server.py)"
        );
        info!("Network test done (DHCP only)");
        return;
    };

    info!("Starting HTTP tests against {}", url);
    test_http_client(&tcp, &dns, url, buffer).await;

    // Continuous polling loop
    info!(
        "Entering continuous polling mode (every {} seconds)",
        TEST_INTERVAL_SECS
    );
    loop {
        Timer::after_secs(TEST_INTERVAL_SECS).await;

        match poll_cluster_data(&tcp, &dns, url, buffer).await {
            Ok(()) => info!("Poll successful"),
            Err(e) => error!("Poll failed: {:?}", e),
        }
    }
}

/// Wait for network configuration from DHCP
async fn wait_for_config(stack: Stack<'static>) -> embassy_net::StaticConfigV4 {
    loop {
        if let Some(config) = stack.config_v4() {
            return config.clone();
        }
        yield_now().await;
    }
}

/// Test HTTP client functionality
async fn test_http_client<T: embedded_nal_async::TcpConnect, D: embedded_nal_async::Dns>(
    tcp: &T,
    dns: &D,
    url: &str,
    buffer: &mut [u8],
) {
    info!("=== HTTP Client Test ===");

    // Create client configuration
    let config = match ClientConfig::new(url) {
        Ok(cfg) => cfg,
        Err(_) => {
            error!("Failed to create client config (URL too long?)");
            return;
        }
    };

    // Create HTTP client
    let mut client: Client<'_, _, _> = Client::new(config, tcp, dns);

    // Test 1: Fetch cluster F0
    info!("Test 1: Fetching cluster F0...");
    {
        match Endpoints::get_cluster(&mut client, ClusterId::F0, buffer).await {
            Ok(cluster) => {
                info!("Successfully fetched cluster F0");
                info!("  Name: {}", cluster.name.as_str());
                info!("  Seats: {}", cluster.seats.len());
                info!("  Zones: {}", cluster.zones.len());
                info!("  Occupancy: {}%", cluster.occupancy_percentage());

                let stats = cluster.get_stats();
                info!(
                    "  Stats: total={}, available={}, occupied={}, broken={}",
                    stats.total, stats.available, stats.occupied, stats.out_of_order
                );
            }
            Err(e) => {
                error!("Failed to fetch cluster: {:?}", e);
            }
        }
    }

    // Small delay between requests
    Timer::after_millis(500).await;

    // Test 2: Fetch complete layout
    info!("Test 2: Fetching complete layout...");
    match Endpoints::get_layout(&mut client, LAYOUT_BUFFER.take()).await {
        Ok(layout) => {
            info!("Successfully fetched layout");
            for (id, cluster) in layout.iter() {
                info!("  {} seats: {}", id.label(), cluster.seats.len());
            }
        }
        Err(e) => {
            error!("Failed to fetch layout: {:?}", e);
        }
    }

    info!("=== HTTP Test Complete ===");
}

/// Test HTTPS client functionality (only with TLS feature)
#[cfg(feature = "tls")]
async fn test_https_client<T: embedded_nal_async::TcpConnect, D: embedded_nal_async::Dns>(
    tcp: &T,
    dns: &D,
    url: &str,
    buffer: &mut [u8],
) {
    use cluster_net::tls::{TLS_BUFFER_SIZE, create_tls_config};

    info!("=== HTTPS Client Test ===");

    let mut rx_buffer = [0u8; TLS_BUFFER_SIZE];
    let mut tx_buffer = [0u8; TLS_BUFFER_SIZE];
    // ROSC jitter, not a CSPRNG: fine for this hardware test, but production
    // TLS should seed from the RP2350 TRNG.
    let seed = RoscRng.next_u64();
    let tls = create_tls_config(seed, &mut rx_buffer, &mut tx_buffer);

    let config = match ClientConfig::new(url) {
        Ok(cfg) => cfg,
        Err(_) => {
            error!("Failed to create HTTPS client config");
            return;
        }
    };

    let mut client: Client<'_, _, _> = Client::new_with_tls(config, tcp, dns, tls);

    info!("Test: Fetching cluster via HTTPS...");
    match Endpoints::get_cluster(&mut client, ClusterId::F0, buffer).await {
        Ok(cluster) => {
            info!("Successfully fetched cluster via HTTPS");
            info!("  Name: {}", cluster.name.as_str());
            info!("  Seats: {}", cluster.seats.len());
        }
        Err(e) => {
            error!("Failed to fetch via HTTPS: {:?}", e);
        }
    }

    info!("=== HTTPS Test Complete ===");
}

/// Poll cluster data periodically
async fn poll_cluster_data<T: embedded_nal_async::TcpConnect, D: embedded_nal_async::Dns>(
    tcp: &T,
    dns: &D,
    url: &str,
    buffer: &mut [u8],
) -> Result<(), ()> {
    let config = ClientConfig::new(url).map_err(|_| ())?;
    let mut client: Client<'_, _, _> = Client::new(config, tcp, dns);

    let cluster = Endpoints::poll_cluster(&mut client, ClusterId::F0, buffer)
        .await
        .map_err(|_| ())?;

    info!(
        "Cluster F0 update: {} seats, {}% occupied",
        cluster.seats.len(),
        cluster.occupancy_percentage()
    );

    Ok(())
}
