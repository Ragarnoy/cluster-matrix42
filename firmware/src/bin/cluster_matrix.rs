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
use defmt::{Debug2Format, Display2Format, info, unwrap, warn};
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
use firmware::{
    CORE1_STACK, DISPLAY_MEMORY, DmaChannels, EXECUTOR1, Hub75Pins, LAYOUT, LayoutLock,
    SELECTED_CLUSTER, helpers,
};
use hub75_driver::{DisplayMemory, Hub75};
use static_cell::{ConstStaticCell, StaticCell};
use {defmt_rtt as _, panic_probe as _};

// The cluster UI is laid out for a fixed canvas; the panel's logical size must match it.
const _: () = assert!(
    hub75_driver::LOGICAL_WIDTH == cluster_core::visualization::display::DISPLAY_WIDTH as usize
        && hub75_driver::LOGICAL_HEIGHT
            == cluster_core::visualization::display::DISPLAY_HEIGHT as usize,
    "cluster_matrix needs a panel whose logical size matches the cluster UI canvas"
);

/// Base URL of the cluster API, set at build time, e.g.
/// `CLUSTER_API_URL=http://10.0.0.5:8080 cargo run --release --features devkit --bin cluster_matrix`.
/// Unset or empty: the firmware runs on the built-in sample layout and never polls.
const CLUSTER_API_URL: Option<&str> = match option_env!("CLUSTER_API_URL") {
    Some(url) if !url.is_empty() => Some(url),
    _ => None,
};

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
    let mut clk_config = embassy_rp::clocks::ClockConfig::rosc();
    clk_config.core_voltage = embassy_rp::clocks::CoreVoltage::V1_20;
    let p = embassy_rp::init(embassy_rp::config::Config::new(clk_config));

    // Boot with sample data; network polling will overwrite later
    let layout = helpers::create_sample_layout().unwrap_or_else(|_| {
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
                spawner.spawn(unwrap!(ws2812_task(
                    p.PIO1, p.DMA_CH4, p.PIN_39, layout, tx
                )));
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
    let pins = Hub75Pins::for_board(
        p.PIN_0, p.PIN_1, p.PIN_2, p.PIN_3, p.PIN_4, p.PIN_5, p.PIN_6, p.PIN_7, p.PIN_8, p.PIN_9,
        p.PIN_10, p.PIN_11, p.PIN_12, p.PIN_13,
    );

    let dma_channels = DmaChannels {
        dma_ch0: p.DMA_CH0,
        dma_ch1: p.DMA_CH1,
        dma_ch2: p.DMA_CH2,
        dma_ch3: p.DMA_CH3,
    };

    spawner.spawn(unwrap!(display_task(
        p.PIO0,
        dma_channels,
        pins,
        layout,
        rx
    )));
}

// ---------------------------------------------------------------------------
// Display (Core 0 only)
// ---------------------------------------------------------------------------

#[embassy_executor::task]
async fn display_task(
    pio: Peri<'static, PIO0>,
    dma_channels: DmaChannels,
    pins: Hub75Pins,
    layout: &'static LayoutLock,
    receiver: Receiver<'static, CriticalSectionRawMutex, ClusterId, 8>,
) {
    info!("Starting Hub75 LED matrix");

    let mut display = Hub75::new(
        pio,
        (
            dma_channels.dma_ch0,
            dma_channels.dma_ch1,
            dma_channels.dma_ch2,
            dma_channels.dma_ch3,
        ),
        DISPLAY_MEMORY.init(DisplayMemory::new()),
        pins.r1_pin,
        pins.g1_pin,
        pins.b1_pin,
        pins.r2_pin,
        pins.g2_pin,
        pins.b2_pin,
        pins.clk_pin,
        pins.a_pin,
        pins.b_pin,
        pins.c_pin,
        pins.d_pin,
        pins.e_pin,
        pins.lat_pin,
        pins.oe_pin,
    );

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
            display.commit();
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

    let (device, runner) =
        embassy_net_wiznet::new(mac_addr, state, spi_dev, w6100_int, w6100_reset)
            .await
            .unwrap();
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
// WS2812 heartbeat (Core 1)
// ---------------------------------------------------------------------------

#[embassy_executor::task]
async fn ws2812_task(
    pio1: Peri<'static, PIO1>,
    dma_ch: Peri<'static, DMA_CH4>,
    ws_pin: Peri<'static, PIN_39>,
    layout: &'static LayoutLock,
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

        for _ in 0..5 {
            ws.write(&[smart_leds::RGB8 { r: 0, g: 32, b: 0 }]).await;
            Timer::after(Duration::from_millis(500)).await;
            ws.write(&[smart_leds::RGB8 { r: 0, g: 0, b: 0 }]).await;
            Timer::after(Duration::from_millis(500)).await;
        }

        if counter % 10 == 1 {
            let mut lock = layout.write().await;
            let seat_number = counter % lock.f0.seats.len();
            if let Some(status) = lock.f0.seats.get_mut(seat_number) {
                info!("Core 1 - Changing status of seat {}", seat_number);
                status.status = !status.status;
            } else {
                warn!("Seat {} not found in f0 cluster", seat_number);
            }
        }
    }
}
