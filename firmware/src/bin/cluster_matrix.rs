//! Production firmware for the cluster-matrix display
//!
//! Core 0: HUB75 display only (deterministic frame timing)
//! Core 1: WS2812 heartbeat + W6100 ethernet + network polling

#![no_std]
#![no_main]

use cluster_core::models::Cluster;
use cluster_core::types::ClusterId;
use cluster_core::visualization::ClusterRenderer;
use core::ptr::addr_of_mut;
use core::sync::atomic::{AtomicBool, Ordering};
use defmt::{Debug2Format, Display2Format, error, info, unwrap, warn};
use embassy_executor::{Executor, Spawner};
use embassy_futures::yield_now;
use embassy_net::StackResources;
use embassy_net::dns::DnsSocket;
use embassy_net::tcp::client::{TcpClient, TcpClientState};
use embassy_net_wiznet::chip::W6100;
use embassy_net_wiznet::{Device, Runner, State as WiznetState};
use embassy_rp::clocks::RoscRng;
use embassy_rp::gpio::{Input, Level, Output, Pull};
use embassy_rp::multicore::spawn_core1;
use embassy_rp::peripherals::*;
use embassy_rp::pio::Pio;
use embassy_rp::pio_programs::ws2812::{PioWs2812, PioWs2812Program};
use embassy_rp::spi::{Async, Config as SpiConfig, Spi};
use embassy_rp::{Peri, bind_interrupts, dma, pio};
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::{Channel, Receiver, Sender};
use embassy_sync::rwlock::RwLock;
use embassy_time::{Delay, Duration, Timer, block_for, with_timeout};
use embedded_hal_bus::spi::ExclusiveDevice;
use firmware::board::Display;
use firmware::{CORE1_STACK, EXECUTOR1, LAYOUT, LayoutLock, SELECTED_CLUSTER};
use static_cell::{ConstStaticCell, StaticCell};
use {defmt_rtt as _, panic_probe as _};

// The cluster UI is laid out for a fixed canvas; the panel's logical size must match it.
const _: () = assert!(
    hub75_driver::LOGICAL_WIDTH == cluster_core::visualization::DISPLAY_WIDTH as usize
        && hub75_driver::LOGICAL_HEIGHT == cluster_core::visualization::DISPLAY_HEIGHT as usize,
    "cluster_matrix needs a panel whose logical size matches the cluster UI canvas"
);

/// Base URL of the cluster API, set at build time, e.g.
/// `CLUSTER_API_URL=http://10.0.0.5:8080 cargo run --release --features board-devkit --bin cluster_matrix`.
/// Unset or empty: the firmware runs on the built-in sample layout and never polls.
const CLUSTER_API_URL: Option<&str> = match option_env!("CLUSTER_API_URL") {
    Some(url) if !url.is_empty() => Some(url),
    _ => None,
};

// The demo's fake seat changes would fight the server's data.
#[cfg(feature = "demo")]
const _: () = assert!(
    CLUSTER_API_URL.is_none(),
    "the `demo` feature is for boards without a server: unset CLUSTER_API_URL"
);

/// Time between two polling rounds (one request per cluster per round).
const POLL_INTERVAL_SECS: u64 = 30;

/// A socket that receives nothing for this long is closed.
const SOCKET_TIMEOUT: Duration = Duration::from_secs(10);

/// Upper bound on one cluster fetch (DNS + connect + response), so an unreachable
/// server fails the request instead of stalling the polling round.
const FETCH_TIMEOUT: Duration = Duration::from_secs(15);

/// `http://` prefix and no trailing `/` (paths are appended as `/cluster/{id}`).
const fn is_valid_api_url(url: &str) -> bool {
    let (url, prefix) = (url.as_bytes(), b"http://");
    if url.len() <= prefix.len() || url[url.len() - 1] == b'/' {
        return false;
    }
    let mut i = 0;
    while i < prefix.len() {
        if url[i] != prefix[i] {
            return false;
        }
        i += 1;
    }
    true
}

// TLS is not wired into the firmware: reject https:// (or a typo) at build time.
const _: () = if let Some(url) = CLUSTER_API_URL {
    assert!(
        is_valid_api_url(url),
        "CLUSTER_API_URL must look like http://host[:port][/path] with no trailing slash \
         (the firmware has no TLS)"
    );
};

bind_interrupts!(struct Irqs1 {
    PIO1_IRQ_0 => pio::InterruptHandler<PIO1>;
    DMA_IRQ_0 => dma::InterruptHandler<DMA_CH4>,
                 dma::InterruptHandler<DMA_CH5>,
                 dma::InterruptHandler<DMA_CH6>;
});

#[embassy_executor::main]
async fn main(spawner: Spawner) {
    let p = embassy_rp::init(firmware::board::rp_config());

    // Boot with sample data; network polling will overwrite later
    let layout = cluster_core::sample::sample_layout().unwrap_or_else(|_| {
        panic!("Failed to create sample cluster layout");
    });
    info!(
        "Sample cluster layout created, size: {}",
        size_of_val(&layout)
    );

    let layout = &*LAYOUT.init(RwLock::new(layout));
    let selected_cluster = &*SELECTED_CLUSTER.init(Channel::new());
    let rx = selected_cluster.receiver();
    let tx = selected_cluster.sender();

    // Core 1: WS2812 + ethernet + network polling
    spawn_core1(
        p.CORE1,
        unsafe { &mut *addr_of_mut!(CORE1_STACK) },
        move || {
            info!("Core 1 alive");

            // W6100 needs a clean reset before SPI will work
            info!("  W6100 reset...");
            let mut w6100_reset = Output::new(p.PIN_29, Level::Low);
            // Hold RST low for 10ms
            block_for(Duration::from_millis(10));
            w6100_reset.set_high();
            // Wait 50ms for W6100 to initialize after reset
            block_for(Duration::from_millis(50));
            info!("  W6100 reset done");

            // SPI + W6100 init
            let mut spi_cfg = SpiConfig::default();
            spi_cfg.frequency = 1_000_000; // Start slow for debugging
            info!("  SPI init...");
            let spi = Spi::new(
                p.SPI0, p.PIN_34, p.PIN_35, p.PIN_36, p.DMA_CH5, p.DMA_CH6, Irqs1, spi_cfg,
            );
            let cs = Output::new(p.PIN_33, Level::High);
            let w6100_int = Input::new(p.PIN_28, Pull::Up);
            let spi_dev = ExclusiveDevice::new(spi, cs, Delay).unwrap();
            info!("  SPI ready");

            let executor1 = EXECUTOR1.init(Executor::new());
            executor1.run(|spawner| {
                #[cfg(feature = "demo")]
                spawner.spawn(unwrap!(demo_seat_task(layout)));
                spawner.spawn(unwrap!(ws2812_task(p.PIO1, p.DMA_CH4, p.PIN_39, tx)));
                spawner.spawn(unwrap!(ethernet_init_task(
                    spawner,
                    spi_dev,
                    w6100_int,
                    w6100_reset,
                    layout
                )));
            });
        },
    );

    // Core 0: HUB75 display only
    let display = firmware::hub75_display!(p);
    spawner.spawn(unwrap!(display_task(display, layout, rx)));
}

// ---------------------------------------------------------------------------
// Display (Core 0 only)
// ---------------------------------------------------------------------------

#[embassy_executor::task]
async fn display_task(
    mut display: Display,
    layout: &'static LayoutLock,
    receiver: Receiver<'static, CriticalSectionRawMutex, ClusterId, 8>,
) {
    info!("Starting Hub75 LED matrix");

    info!("Hub75 driver initialized");

    let mut frame_counter: u32 = 0;
    let mut skipped_frames: u32 = 0;
    let mut last_time = embassy_time::Instant::now();
    let mut renderer = ClusterRenderer::new();

    loop {
        let current_time = embassy_time::Instant::now();
        let micros = current_time.duration_since(last_time).as_micros();
        let fps = 1_000_000u64.checked_div(micros).unwrap_or(0);
        last_time = current_time;

        if frame_counter.is_multiple_of(60) {
            info!("FPS: {}, skipped (layout busy): {}", fps, skipped_frames);
            skipped_frames = 0;
            if let Ok(cluster_id) = receiver.try_receive() {
                info!("Selected cluster: {:?}", Debug2Format(&cluster_id));
                renderer.set_selected_cluster(cluster_id);
            }
        }

        let anim_start = embassy_time::Instant::now();

        // Hold the read guard only while drawing: commit() can wait up to a full
        // scan and must not keep the network task from storing new data.
        let drawn = match layout.try_read() {
            Ok(layout) => {
                if renderer
                    .render_frame(&mut display, &layout, frame_counter)
                    .is_err()
                {
                    info!("Failed to draw cluster frame");
                    display.draw_test_pattern();
                }
                true
            }
            // A writer is storing a cluster (a short copy): keep showing the
            // previous frame and try again.
            Err(_) => false,
        };

        if drawn {
            let anim_time = anim_start.elapsed();

            let commit_start = embassy_time::Instant::now();
            display.commit().await;
            let commit_time = commit_start.elapsed();

            if frame_counter.is_multiple_of(60) {
                info!(
                    "Draw: {}us, Commit: {}us",
                    anim_time.as_micros(),
                    commit_time.as_micros()
                );
            }
        } else {
            skipped_frames = skipped_frames.wrapping_add(1);
        }

        frame_counter = frame_counter.wrapping_add(1);
        yield_now().await;
    }
}

// ---------------------------------------------------------------------------
// Ethernet + network polling (Core 1)
// ---------------------------------------------------------------------------

/// SPI device the W6100 sits on.
type W6100Spi = ExclusiveDevice<Spi<'static, SPI0, Async>, Output<'static>, Delay>;
type W6100Runner = Runner<'static, W6100, W6100Spi, Input<'static>, Output<'static>>;

/// Set when the W6100 failed to initialise: the board runs without network
/// (sample data, or `demo`) and the heartbeat LED blinks red instead of green.
static NETWORK_DOWN: AtomicBool = AtomicBool::new(false);

#[embassy_executor::task]
async fn ethernet_task(runner: W6100Runner) -> ! {
    runner.run().await
}

#[embassy_executor::task]
async fn net_task(mut runner: embassy_net::Runner<'static, Device<'static>>) -> ! {
    runner.run().await
}

/// Async W6100 init — does the async handshake, spawns driver tasks
/// and the polling task, then exits. Kept small so the future fits.
#[embassy_executor::task]
async fn ethernet_init_task(
    spawner: Spawner,
    spi_dev: W6100Spi,
    w6100_int: Input<'static>,
    w6100_reset: Output<'static>,
    layout: &'static LayoutLock,
) {
    info!("Core 1 - W6100 init...");

    let mac_addr = [0x02, 0x00, 0x00, 0x00, 0x00, 0x01];
    static WIZNET_STATE: StaticCell<WiznetState<8, 8>> = StaticCell::new();
    let state = WIZNET_STATE.init(WiznetState::<8, 8>::new());

    // On failure the driver has consumed the SPI device, pins and state, so
    // there is no retry: run without network, the display is unaffected.
    let (device, runner) =
        match embassy_net_wiznet::new(mac_addr, state, spi_dev, w6100_int, w6100_reset).await {
            Ok(driver) => driver,
            Err(e) => {
                error!(
                    "W6100 init failed: {}. Running without network.",
                    Debug2Format(&e)
                );
                NETWORK_DOWN.store(true, Ordering::Relaxed);
                return;
            }
        };
    info!("  W6100 ready");

    spawner.spawn(unwrap!(ethernet_task(runner)));

    let mut rng = RoscRng;
    let seed = rng.next_u64();

    info!("Initializing network stack...");
    static RESOURCES: StaticCell<StackResources<3>> = StaticCell::new();
    let (stack, net_runner) = embassy_net::new(
        device,
        embassy_net::Config::dhcpv4(Default::default()),
        RESOURCES.init(StackResources::new()),
        seed,
    );

    spawner.spawn(unwrap!(net_task(net_runner)));
    spawner.spawn(unwrap!(network_poll_task(stack, layout)));
    // This task exits here — its future is freed.
}

/// Waits for DHCP, then polls the cluster API: one `GET /cluster/{id}` per
/// cluster, every `POLL_INTERVAL_SECS`.
#[embassy_executor::task]
async fn network_poll_task(stack: embassy_net::Stack<'static>, layout: &'static LayoutLock) {
    info!("Waiting for DHCP...");
    stack.wait_config_up().await;
    if let Some(config) = stack.config_v4() {
        info!("Network configured!");
        info!("  IP: {:?}", config.address.address());
        info!("  GW: {:?}", config.gateway);
    }

    let Some(base_url) = CLUSTER_API_URL else {
        warn!("CLUSTER_API_URL was not set at build time: network polling disabled");
        return;
    };

    Timer::after_secs(2).await;

    static TCP_STATE: StaticCell<TcpClientState<1, 4096, 4096>> = StaticCell::new();
    let mut tcp = TcpClient::new(stack, TCP_STATE.init(TcpClientState::new()));
    tcp.set_timeout(Some(SOCKET_TIMEOUT));
    let dns = DnsSocket::new(stack);

    // Headers + body of one cluster response. Const-initialised so the 24 KB
    // never passes through core 1's stack.
    static RESPONSE_BUFFER: ConstStaticCell<[u8; cluster_net::CLUSTER_BUFFER_SIZE]> =
        ConstStaticCell::new([0; cluster_net::CLUSTER_BUFFER_SIZE]);
    let buffer = RESPONSE_BUFFER.take();

    info!("Polling {} every {}s", base_url, POLL_INTERVAL_SECS);
    loop {
        let mut updated = 0;
        for id in ClusterId::ALL {
            let fetch = fetch_cluster(&tcp, &dns, base_url, id, buffer);
            let result = with_timeout(FETCH_TIMEOUT, fetch)
                .await
                .unwrap_or(Err(cluster_net::Error::Timeout));
            match result {
                Ok(cluster) => {
                    // The write guard is held only for this copy (~7 KB).
                    if let Some(slot) = layout.write().await.cluster_mut(id) {
                        *slot = cluster;
                        updated += 1;
                    }
                }
                // The cluster keeps its previous data.
                Err(e) => warn!("Fetching cluster {} failed: {}", Display2Format(&id), e),
            }
        }
        info!(
            "Poll: {}/{} clusters updated",
            updated,
            ClusterId::ALL.len()
        );
        Timer::after_secs(POLL_INTERVAL_SECS).await;
    }
}

async fn fetch_cluster<T: embedded_nal_async::TcpConnect, D: embedded_nal_async::Dns>(
    tcp: &T,
    dns: &D,
    base_url: &str,
    id: ClusterId,
    buffer: &mut [u8],
) -> Result<Cluster, cluster_net::Error> {
    use cluster_net::client::{Client, ClientConfig};
    use cluster_net::endpoints::Endpoints;

    let config: ClientConfig = ClientConfig::new(base_url)?;
    let mut client = Client::new(config, tcp, dns);
    Endpoints::get_cluster(&mut client, id, buffer).await
}

// ---------------------------------------------------------------------------
// Cluster rotation + WS2812 heartbeat (Core 1)
// ---------------------------------------------------------------------------

#[embassy_executor::task]
async fn ws2812_task(
    pio1: Peri<'static, PIO1>,
    dma_ch: Peri<'static, DMA_CH4>,
    ws_pin: Peri<'static, PIN_39>,
    sender: Sender<'static, CriticalSectionRawMutex, ClusterId, 8>,
) {
    info!("Core 1 - WS2812 heartbeat");

    let Pio {
        mut common, sm0, ..
    } = Pio::new(pio1, Irqs1);
    let program = PioWs2812Program::new(&mut common);
    let mut ws = PioWs2812::new(&mut common, sm0, dma_ch, Irqs1, ws_pin, &program);

    let mut counter = 0usize;
    loop {
        counter = counter.wrapping_add(1);

        let cluster_id = match counter % 7 {
            0 | 1 => ClusterId::F0,
            2 => ClusterId::F1,
            3 => ClusterId::F1b,
            4 => ClusterId::F2,
            5 => ClusterId::F4,
            _ => ClusterId::F6,
        };

        sender.send(cluster_id).await;

        // Green heartbeat, red when the network hardware failed.
        let on = if NETWORK_DOWN.load(Ordering::Relaxed) {
            smart_leds::RGB8 { r: 32, g: 0, b: 0 }
        } else {
            smart_leds::RGB8 { r: 0, g: 32, b: 0 }
        };
        for _ in 0..5 {
            ws.write(&[on]).await;
            Timer::after(Duration::from_millis(500)).await;
            ws.write(&[smart_leds::RGB8 { r: 0, g: 0, b: 0 }]).await;
            Timer::after(Duration::from_millis(500)).await;
        }
    }
}

/// Fake activity for a board without a server: flips one F0 seat's status
/// every 50 s (`demo` feature). Real data would be overwritten by it.
#[cfg(feature = "demo")]
#[embassy_executor::task]
async fn demo_seat_task(layout: &'static LayoutLock) {
    let mut counter = 1usize;
    loop {
        {
            let mut lock = layout.write().await;
            let f0 = lock
                .cluster_mut(ClusterId::F0)
                .expect("F0 is a real cluster");
            if f0.seats.is_empty() {
                warn!("Demo: F0 has no seats");
            } else {
                let seat_number = counter % f0.seats.len();
                info!("Demo: changing status of seat {}", seat_number);
                f0.seats[seat_number].status = !f0.seats[seat_number].status;
            }
        }
        counter = counter.wrapping_add(10);
        Timer::after(Duration::from_secs(50)).await;
    }
}
