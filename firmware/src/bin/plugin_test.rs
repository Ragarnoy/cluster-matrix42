//! Load one of the example plugins (C or Rust) from flash and run it on the
//! panel. Pick it at build time with `PLUGIN=<name>` (default `bouncing_ball`);
//! the log lists the available ones.

#![no_std]
#![no_main]

use core::ptr::addr_of_mut;
use defmt::{info, unwrap, warn};
use embassy_executor::{Executor, Spawner};
use embassy_rp::gpio;
use embassy_rp::multicore::spawn_core1;
use embassy_time::{Duration, Timer};
use embedded_graphics_core::pixelcolor::{Rgb565, raw::RawU16};
use firmware::board::Display;
use firmware::{CORE1_STACK, EXECUTOR1};
use hub75_driver::{LOGICAL_HEIGHT, LOGICAL_WIDTH};
use plugin_host::PluginRuntime;
use {defmt_rtt as _, panic_probe as _};

// Plugins draw into a fixed-size framebuffer (part of the C ABI); the panel must match it.
/// The plugin to run: `PLUGIN=<name>` at build time.
const PLUGIN: &str = match option_env!("PLUGIN") {
    Some(name) if !name.is_empty() => name,
    _ => "bouncing_ball",
};

const _: () = assert!(
    LOGICAL_WIDTH == plugin_api::DISPLAY_WIDTH && LOGICAL_HEIGHT == plugin_api::DISPLAY_HEIGHT,
    "plugin_test needs a panel whose logical size matches plugin_api::DISPLAY_WIDTH/HEIGHT"
);

#[embassy_executor::main]
async fn main(spawner: Spawner) {
    let p = embassy_rp::init(firmware::board::rp_config());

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

    // Core 0 handles the Hub75 matrix with plugins
    let display = firmware::hub75_display!(p);
    spawner.spawn(unwrap!(matrix_task(display)));
}

#[embassy_executor::task]
async fn matrix_task(mut display: Display) {
    info!("Starting Hub75 LED matrix with plugin system");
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

    if plugin_list.is_empty() {
        warn!("No plugins available!");
        loop {
            Timer::after(Duration::from_secs(1)).await;
        }
    }

    let plugin_to_load = plugin_list
        .iter()
        .find(|(name, _)| *name == PLUGIN)
        .unwrap_or_else(|| {
            warn!("Plugin {} not found, loading the first one", PLUGIN);
            &plugin_list[0]
        });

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
        let fps = 1_000_000u64.checked_div(micros).unwrap_or(0);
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
        display.commit().await;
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
/// wiring (color order, devkit remap) and gamma all apply. Every pixel is written, so
/// the draw buffer needs no clearing first.
fn copy_framebuffer_to_display(plugin_fb: &plugin_api::FrameBuffer, display: &mut Display) {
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
