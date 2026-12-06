//! Updated example showing how to use the new PIO-based Hub75 driver

#![no_std]
#![no_main]

use core::ptr::addr_of_mut;
use defmt::{info, unwrap};
use embassy_executor::{Executor, Spawner};
use embassy_rp::gpio;
use embassy_rp::multicore::spawn_core1;
use embassy_time::{Duration, Timer};
use firmware::board::Display;
use firmware::{CORE1_STACK, EXECUTOR1};
use graphics_common::animations;
use {defmt_rtt as _, panic_probe as _};

#[embassy_executor::main]
async fn main(spawner: Spawner) {
    let mut clk_config = embassy_rp::clocks::ClockConfig::rosc();
    clk_config.core_voltage = embassy_rp::clocks::CoreVoltage::V1_20;
    let p = embassy_rp::init(embassy_rp::config::Config::new(clk_config));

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

    // Core 0 handles the Hub75 matrix (PIO + DMA)
    let display = firmware::hub75_display!(p);
    spawner.spawn(unwrap!(matrix_task(display)));
}

#[embassy_executor::task]
async fn matrix_task(mut display: Display) {
    info!("Hub75 driver initialized - display running continuously with zero CPU overhead");

    // Animation frame counter and time tracking
    let mut frame_counter: u32 = 0;
    let mut last_time = embassy_time::Instant::now();

    // Main animation loop - no need to call update(), display runs automatically!
    loop {
        let current_time = embassy_time::Instant::now();
        let elapsed = current_time.duration_since(last_time);
        let micros = elapsed.as_micros();
        let fps = 1_000_000u64.checked_div(micros).unwrap_or(0);
        last_time = current_time;

        if frame_counter.is_multiple_of(60) {
            info!("Animation FPS: {}", fps);
        }

        // Measure animation frame drawing time
        // Brightness test: ramp 255 -> 16 -> 255 over 512 frames. set_brightness
        // rescales the OE timing, so it applies without redrawing.
        let phase = (frame_counter % 512) as u16;
        let level = if phase < 256 {
            255 - phase
        } else {
            phase - 256
        };
        let brightness = level.max(16) as u8;
        display.set_brightness(brightness);
        if frame_counter.is_multiple_of(60) {
            info!("Brightness: {}", brightness);
        }

        let anim_start = embassy_time::Instant::now();

        // animations::quadrant::draw_animation_frame(&mut display, frame_counter).unwrap();
        // animations::stars::draw_animation_frame(&mut display, frame_counter).unwrap();

        // animations::arrow::draw_animation_frame(&mut display, frame_counter).unwrap();
        animations::fortytwo::draw_animation_frame(&mut display, frame_counter).unwrap();
        // display.draw_test_pattern();

        let anim_time = anim_start.elapsed();

        // Commit the buffer - this makes it visible on the display.
        // Waits (async) until the DMA read pointer enters the new buffer (up to one scan).
        let commit_start = embassy_time::Instant::now();
        display.commit().await;
        let commit_time = commit_start.elapsed();

        if frame_counter.is_multiple_of(60) {
            info!(
                "Animation draw time: {}us, Buffer commit time: {}us",
                anim_time.as_micros(),
                commit_time.as_micros()
            );
        }

        // Control animation frame rate (optional - you can go as fast as you want)
        // Timer::after(Duration::from_millis(16)).await; // ~60 FPS animation

        // Increment frame counter
        frame_counter = frame_counter.wrapping_add(1);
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
