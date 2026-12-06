//! Test the C plugin loading system on real hardware
//! This binary loads the embedded plasma plugin and runs it on the LED matrix

#![no_std]
#![no_main]

use core::ptr::addr_of_mut;
use defmt::{info, unwrap, warn};
use embassy_executor::{Executor, Spawner};
use embassy_rp::multicore::spawn_core1;
use embassy_rp::peripherals::*;
use embassy_rp::{Peri, gpio};
use embassy_time::{Duration, Timer};
use embedded_graphics_core::pixelcolor::{Rgb565, raw::RawU16};
use firmware::{CORE1_STACK, DISPLAY_MEMORY, DmaChannels, EXECUTOR1, Hub75Pins};
use hub75_driver::{DisplayMemory, Hub75, LOGICAL_HEIGHT, LOGICAL_WIDTH};
use plugin_host::PluginRuntime;
use {defmt_rtt as _, panic_probe as _};

// Plugins draw into a fixed-size framebuffer (part of the C ABI); the panel must match it.
const _: () = assert!(
    LOGICAL_WIDTH == plugin_api::DISPLAY_WIDTH && LOGICAL_HEIGHT == plugin_api::DISPLAY_HEIGHT,
    "plugin_test needs a panel whose logical size matches plugin_api::DISPLAY_WIDTH/HEIGHT"
);

#[embassy_executor::main]
async fn main(spawner: Spawner) {
    let p = embassy_rp::init(Default::default());

    info!("Plugin Test Starting!");

    // Spawn Core 1 to handle led blinking
    let led = gpio::Output::new(p.PIN_25, gpio::Level::Low);
    spawn_core1(
        p.CORE1,
        unsafe { &mut *addr_of_mut!(CORE1_STACK) },
        move || {
            let executor1 = EXECUTOR1.init(Executor::new());
            executor1.run(|spawner| {
                spawner.spawn(unwrap!(core1_task(led)));
            });
        },
    );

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

    // Core 0 handles Hub75 matrix with plugins
    spawner.spawn(unwrap!(matrix_task(p.PIO0, dma_channels, pins)));
}

#[embassy_executor::task]
async fn matrix_task(pio: Peri<'static, PIO0>, dma_channels: DmaChannels, pins: Hub75Pins) {
    info!("Starting Hub75 LED matrix with plugin system");

    // Create the LED matrix driver with PIO + DMA
    let mut display = Hub75::new(
        pio,
        (
            dma_channels.dma_ch0,
            dma_channels.dma_ch1,
            dma_channels.dma_ch2,
            dma_channels.dma_ch3,
        ),
        DISPLAY_MEMORY.init(DisplayMemory::new()),
        // RGB data pins
        pins.r1_pin,
        pins.g1_pin,
        pins.b1_pin,
        pins.r2_pin,
        pins.g2_pin,
        pins.b2_pin,
        pins.clk_pin,
        // Address pins
        pins.a_pin,
        pins.b_pin,
        pins.c_pin,
        pins.d_pin,
        pins.e_pin,
        // Control pins
        pins.lat_pin,
        pins.oe_pin,
    );
    info!("Hub75 driver initialized");

    // Initialize the plugin runtime
    let runtime = PluginRuntime::init();
    info!("Plugin runtime initialized");

    // List available plugins
    let plugin_list = plugin_host::get_plugin_list();
    info!("Available plugins: {}", plugin_list.len());

    for (name, bytes) in plugin_list {
        info!("  - {} ({} bytes)", name, bytes.len());
    }

    // Find and load the quadrant plugin
    if plugin_list.is_empty() {
        warn!("No plugins available!");
        loop {
            Timer::after(Duration::from_secs(1)).await;
        }
    }

    // Look for the quadrant plugin
    let plugin_to_load = plugin_list
        .iter()
        .find(|(name, _)| *name == "bouncing_ball")
        .or_else(|| plugin_list.first()) // Fallback to first plugin if quadrant not found
        .unwrap();

    let (plugin_name, plugin_bytes) = plugin_to_load;
    info!("Loading plugin: {}", plugin_name);

    match runtime.load_plugin(plugin_bytes) {
        Ok(()) => {
            info!("Plugin loaded successfully!");
        }
        Err(e) => {
            warn!("Failed to load plugin: {:?}", e);
            loop {
                Timer::after(Duration::from_secs(1)).await;
            }
        }
    }

    // Animation frame counter and time tracking
    let mut frame_counter: u32 = 0;
    let mut last_time = embassy_time::Instant::now();

    info!("Starting plugin animation loop");
    info!("Display dimensions: {}x{}", LOGICAL_WIDTH, LOGICAL_HEIGHT);
    info!("Plugin framebuffer: 128x128");

    // Main animation loop - run the plugin!
    loop {
        let current_time = embassy_time::Instant::now();
        let elapsed = current_time.duration_since(last_time);
        let micros = elapsed.as_micros();
        let fps = if micros > 0 { 1_000_000 / micros } else { 0 };
        last_time = current_time;

        if frame_counter.is_multiple_of(60) {
            info!("Plugin FPS: {}", fps);
        }

        // Run the plugin's update function
        let update_start = embassy_time::Instant::now();
        runtime.update(0); // No input for now
        let update_time = update_start.elapsed();

        // Copy the plugin's framebuffer to the display
        // The plugin renders to a 128x128 buffer, we need to copy it to the display
        let copy_start = embassy_time::Instant::now();
        copy_framebuffer_to_display(runtime.framebuffer(), &mut display);
        let copy_time = copy_start.elapsed();

        // Commit the buffer to make it visible
        let commit_start = embassy_time::Instant::now();
        display.commit();
        let commit_time = commit_start.elapsed();

        if frame_counter.is_multiple_of(60) {
            info!(
                "Timing - Update: {}us, Copy: {}us, Commit: {}us",
                update_time.as_micros(),
                copy_time.as_micros(),
                commit_time.as_micros()
            );
        }

        // Increment frame counter
        frame_counter = frame_counter.wrapping_add(1);

        // Small delay to avoid busy-waiting
        Timer::after(Duration::from_millis(16)).await; // ~60 FPS
    }
}

/// Copy the plugin's RGB565 framebuffer into the display's draw buffer.
///
/// Goes through `Hub75::set_pixel`, so the driver's logical-to-physical mapping,
/// color order, gamma and `devkit_remap` all apply. Every pixel is written, so
/// the draw buffer needs no clearing first.
fn copy_framebuffer_to_display(plugin_fb: &plugin_api::FrameBuffer, display: &mut Hub75) {
    for (i, &raw) in plugin_fb.pixels.iter().enumerate() {
        let x = i % plugin_api::DISPLAY_WIDTH;
        let y = i / plugin_api::DISPLAY_WIDTH;
        display.set_pixel(x, y, Rgb565::from(RawU16::new(raw)));
    }
}

#[embassy_executor::task]
async fn core1_task(mut led: gpio::Output<'static>) {
    info!("Hello from core 1 - Starting LED blink");

    loop {
        led.set_high();
        Timer::after(Duration::from_secs(1)).await;
        led.set_low();
        Timer::after(Duration::from_secs(1)).await;
    }
}
