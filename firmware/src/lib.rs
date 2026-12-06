#![no_std]

pub mod api;
pub mod board;

use cluster_core::models::Layout;
use cluster_core::types::ClusterId;
use embassy_executor::Executor;
use embassy_rp::multicore::Stack;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::Channel;
use embassy_sync::rwlock::RwLock;
use hub75_driver::DisplayMemory;
use static_cell::StaticCell;

pub type LayoutLock = RwLock<CriticalSectionRawMutex, Layout>;

// Multicore setup
pub static mut CORE1_STACK: Stack<32768> = Stack::new();
pub static EXECUTOR1: StaticCell<Executor> = StaticCell::new();
pub static DISPLAY_MEMORY: StaticCell<DisplayMemory> = StaticCell::new();
pub static LAYOUT: StaticCell<LayoutLock> = StaticCell::new();
pub static SELECTED_CLUSTER: StaticCell<Channel<CriticalSectionRawMutex, ClusterId, 8>> =
    StaticCell::new();
