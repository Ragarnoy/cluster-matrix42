//! DMA configuration for continuous Hub75 display refresh
//!
//! Two independent `data channel + control channel` pairs run the panel refresh
//! forever with zero CPU involvement:
//!
//! - CH0 (data): framebuffer -> `PIO0.txf(0)`, paced by `PIO0_TX0`, chains to CH1
//! - CH1 (control): copies `DisplayMemory::fb_ptr` into CH0's read address, chains to CH0
//! - CH2 (data): BCM delays -> `PIO0.txf(2)`, paced by `PIO0_TX2`, chains to CH3
//! - CH3 (control): copies `DisplayMemory::delay_ptr` into CH2's read address, chains to CH2
//!
//! `TRANS_COUNT` is a reload register, so every re-trigger restarts a full pass
//! without the CPU re-arming anything.
//!
//! CH1 is the one channel that is not `irq_quiet`: its completion marks the
//! moment CH0 starts a pass from whatever `fb_ptr` held, which is what
//! [`wait_for_scan_in`] waits for. The interrupt is routed to `DMA_IRQ_1` and
//! enabled only while a commit is waiting, so the refresh loop raises no
//! interrupts the rest of the time.

use crate::config::*;
use crate::memory::DisplayMemory;
use core::future::poll_fn;
use core::ops::Range;
use core::sync::atomic::{Ordering, compiler_fence};
use core::task::Poll;
use embassy_rp::Peri;
use embassy_rp::interrupt::typelevel::{DMA_IRQ_1, Handler, Interrupt};
use embassy_rp::pac::dma::regs::{ChTransCount, CtrlTrig};
use embassy_rp::pac::dma::vals::{DataSize, TreqSel};
use embassy_rp::peripherals::{DMA_CH0, DMA_CH1, DMA_CH2, DMA_CH3};
use embassy_sync::waitqueue::AtomicWaker;

/// Mask of the four channels owned by the Hub75 refresh loop.
const HUB75_CHANNELS_MASK: u32 = 0b1111;

/// CH1's bit in the DMA interrupt registers.
const CH1_MASK: u32 = 1 << 1;

/// DMA interrupt line used for CH1 (`INTE1`/`INTS1`, NVIC `DMA_IRQ_1`).
const IRQ_LINE: usize = 1;

static SWAP_WAKER: AtomicWaker = AtomicWaker::new();

/// Atomically set (`alias = 0x2000`) or clear (`alias = 0x3000`) bits of a
/// peripheral register through the RP2350 atomic register aliases, so the
/// interrupt handler and the waiting task never race on a read-modify-write.
fn reg_alias_write(reg: *mut u32, alias: usize, bits: u32) {
    // Safety: `reg` is a peripheral register; its set/clear aliases are
    // write-only views of the same register at fixed offsets.
    unsafe { core::ptr::write_volatile((reg as usize + alias) as *mut u32, bits) };
}

fn ch1_irq_enable(on: bool) {
    let inte = embassy_rp::pac::DMA.inte(IRQ_LINE).as_ptr();
    reg_alias_write(inte, if on { 0x2000 } else { 0x3000 }, CH1_MASK);
}

/// `DMA_IRQ_1` handler for the display. Bind it next to the PIO handler:
///
/// ```ignore
/// bind_interrupts!(struct Irqs {
///     PIO0_IRQ_0 => embassy_rp::pio::InterruptHandler<PIO0>;
///     DMA_IRQ_1 => hub75_driver::DmaInterruptHandler;
/// });
/// ```
///
/// The driver owns `DMA_IRQ_1`; don't route other channels to it.
pub struct DmaInterruptHandler {
    _private: (),
}

impl Handler<DMA_IRQ_1> for DmaInterruptHandler {
    unsafe fn on_interrupt() {
        let dma = embassy_rp::pac::DMA;
        if dma.ints(IRQ_LINE).read() & CH1_MASK != 0 {
            ch1_irq_enable(false);
            // Write-1-to-clear.
            dma.ints(IRQ_LINE).write_value(CH1_MASK);
            SWAP_WAKER.wake();
        }
    }
}

/// Wait until DMA CH0 is reading from inside `buffer`.
///
/// Returns at once if CH0 isn't enabled (the refresh loop hasn't started), so
/// callers stay safe before the driver runs.
pub(crate) async fn wait_for_scan_in(buffer: Range<u32>) {
    let dma = embassy_rp::pac::DMA;
    if !dma.ch(0).ctrl_trig().read().en() {
        return;
    }
    let scanning_new = || buffer.contains(&dma.ch(0).read_addr().read());

    poll_fn(|cx| {
        if scanning_new() {
            return Poll::Ready(());
        }
        SWAP_WAKER.register(cx.waker());
        // Drop a stale completion from an earlier pass (write-1-to-clear on the
        // raw status, which doesn't depend on the mask), arm, then re-check so
        // a swap that landed in between is not missed.
        dma.intr(0).write_value(CH1_MASK);
        ch1_irq_enable(true);
        if scanning_new() {
            ch1_irq_enable(false);
            return Poll::Ready(());
        }
        Poll::Pending
    })
    .await;
}

/// Ownership of DMA channels 0-3 for the lifetime of the refresh loop.
///
/// Dropping this stops all four channels before the claims are released.
pub struct Hub75DmaChannels<'d> {
    _fb_channel: Peri<'d, DMA_CH0>,
    _fb_loop_channel: Peri<'d, DMA_CH1>,
    _oe_channel: Peri<'d, DMA_CH2>,
    _oe_loop_channel: Peri<'d, DMA_CH3>,
}

impl<'d> Hub75DmaChannels<'d> {
    /// Program and start the chained DMA refresh loop.
    ///
    /// Start sequence, as read from the register semantics (ignored triggers on
    /// a disabled or busy channel are per the datasheet, not observed on a probe):
    /// 1. CTRL is written through `al1_ctrl()`, which does not trigger. CH0 gets
    ///    `EN = 1` but is not started; CH1/CH2/CH3 get `EN = 0`.
    /// 2. CH1 and CH3 are enabled via `ctrl_trig().modify()`, which *is* a trigger:
    ///    - CH1 copies `fb_ptr` into CH0's read address, then chains to CH0. CH0 is
    ///      already enabled, so this chain trigger starts the framebuffer loop.
    ///    - CH3 copies `delay_ptr` into CH2's read address, then chains to CH2. CH2 is
    ///      still disabled, so that trigger is ignored.
    /// 3. CH0 is "enabled" again via `ctrl_trig().modify()`; it is already busy, so
    ///    the trigger has no effect. CH2 is enabled and triggered, which starts the
    ///    delay loop.
    ///
    /// # Safety
    ///
    /// `memory` must not move and must outlive the returned value: the hardware
    /// keeps reading `fb0`/`fb1`, `delays`, `fb_ptr` and `delay_ptr` until this is
    /// dropped. `memory.fb_ptr` and `memory.delay_ptr` must already point at the
    /// framebuffer and the delay table.
    pub(crate) unsafe fn new(
        dma_channels: (
            Peri<'d, DMA_CH0>,
            Peri<'d, DMA_CH1>,
            Peri<'d, DMA_CH2>,
            Peri<'d, DMA_CH3>,
        ),
        memory: &DisplayMemory,
    ) -> Self {
        let dma = embassy_rp::pac::DMA;
        let pio0 = embassy_rp::pac::PIO0;

        let data_fifo_addr = pio0.txf(0).as_ptr() as u32; // TX FIFO for SM0
        let oe_fifo_addr = pio0.txf(2).as_ptr() as u32; // TX FIFO for SM2

        // Channel 0: framebuffer -> data SM
        let mut ch0_ctrl = CtrlTrig(0);
        ch0_ctrl.set_incr_read(true);
        ch0_ctrl.set_incr_write(false);
        ch0_ctrl.set_data_size(DataSize::SIZE_WORD);
        ch0_ctrl.set_treq_sel(TreqSel::from_bits(dma_dreq::DATA_SM));
        ch0_ctrl.set_chain_to(1);
        ch0_ctrl.set_irq_quiet(true);
        ch0_ctrl.set_en(true); // Enabled but not triggered: CH1's first chain starts it
        dma.ch(0).al1_ctrl().write_value(ch0_ctrl.0);

        dma.ch(0).read_addr().write_value(memory.fb_ptr as u32);
        dma.ch(0)
            .trans_count()
            .write_value(ChTransCount((FRAME_SIZE / 4) as u32));
        dma.ch(0).write_addr().write_value(data_fifo_addr);

        // Channel 1: reload CH0's read address from fb_ptr
        let mut ch1_ctrl = CtrlTrig(0);
        ch1_ctrl.set_incr_read(false);
        ch1_ctrl.set_incr_write(false);
        ch1_ctrl.set_data_size(DataSize::SIZE_WORD);
        ch1_ctrl.set_treq_sel(TreqSel::PERMANENT);
        ch1_ctrl.set_chain_to(0);
        // Not quiet: completion is the swap signal (masked unless a commit waits).
        ch1_ctrl.set_irq_quiet(false);
        ch1_ctrl.set_en(false);
        dma.ch(1).al1_ctrl().write_value(ch1_ctrl.0);

        dma.ch(1)
            .read_addr()
            .write_value(&raw const memory.fb_ptr as u32);
        dma.ch(1)
            .write_addr()
            .write_value(dma.ch(0).read_addr().as_ptr() as u32);
        dma.ch(1).trans_count().write_value(ChTransCount(1));

        // Channel 2: BCM delays -> OE SM
        let mut ch2_ctrl = CtrlTrig(0);
        ch2_ctrl.set_incr_read(true);
        ch2_ctrl.set_incr_write(false);
        ch2_ctrl.set_data_size(DataSize::SIZE_WORD);
        ch2_ctrl.set_treq_sel(TreqSel::from_bits(dma_dreq::OE_SM));
        ch2_ctrl.set_chain_to(3);
        ch2_ctrl.set_irq_quiet(true);
        ch2_ctrl.set_en(false);
        dma.ch(2).al1_ctrl().write_value(ch2_ctrl.0);

        dma.ch(2).read_addr().write_value(memory.delay_ptr as u32);
        dma.ch(2).write_addr().write_value(oe_fifo_addr);
        dma.ch(2)
            .trans_count()
            .write_value(ChTransCount(COLOR_BITS as u32));

        // Channel 3: reload CH2's read address from delay_ptr
        let mut ch3_ctrl = CtrlTrig(0);
        ch3_ctrl.set_incr_read(false);
        ch3_ctrl.set_incr_write(false);
        ch3_ctrl.set_data_size(DataSize::SIZE_WORD);
        ch3_ctrl.set_treq_sel(TreqSel::PERMANENT);
        ch3_ctrl.set_chain_to(2);
        ch3_ctrl.set_irq_quiet(true);
        ch3_ctrl.set_en(false);
        dma.ch(3).al1_ctrl().write_value(ch3_ctrl.0);

        dma.ch(3)
            .read_addr()
            .write_value(&raw const memory.delay_ptr as u32);
        dma.ch(3)
            .write_addr()
            .write_value(dma.ch(2).read_addr().as_ptr() as u32);
        dma.ch(3).trans_count().write_value(ChTransCount(1));

        // CH1's interrupt stays masked until a commit waits for it.
        ch1_irq_enable(false);
        dma.intr(0).write_value(CH1_MASK);
        DMA_IRQ_1::unpend();
        // Safety: `DmaInterruptHandler` is bound to DMA_IRQ_1 (enforced by the
        // `Binding` bound on `Hub75::new`) and only touches CH1's bits.
        unsafe { DMA_IRQ_1::enable() };

        // Order the caller's stores to `fb_ptr`/`delay_ptr` (and the framebuffer)
        // before the triggers below hand them to the DMA engine.
        compiler_fence(Ordering::Release);

        // Start: see the sequence described in the doc comment above.
        dma.ch(1).ctrl_trig().modify(|w| w.set_en(true));
        dma.ch(3).ctrl_trig().modify(|w| w.set_en(true));

        dma.ch(0).ctrl_trig().modify(|w| w.set_en(true));
        dma.ch(2).ctrl_trig().modify(|w| w.set_en(true));

        let (fb_channel, fb_loop_channel, oe_channel, oe_loop_channel) = dma_channels;
        Self {
            _fb_channel: fb_channel,
            _fb_loop_channel: fb_loop_channel,
            _oe_channel: oe_channel,
            _oe_loop_channel: oe_loop_channel,
        }
    }
}

impl Drop for Hub75DmaChannels<'_> {
    /// Stop the refresh loop before releasing the channel claims.
    ///
    /// The four channels re-trigger each other, so aborting one alone lets its
    /// partner restart it. `EN` is cleared on all of them first (through the
    /// non-triggering `al1_ctrl` alias), which makes chain triggers ignored and
    /// is the documented mitigation for RP2350 erratum E5 (abort of an enabled
    /// channel can leave it re-triggerable), then all four are aborted together.
    ///
    /// Not exercised on hardware: the firmware never drops the driver.
    fn drop(&mut self) {
        let dma = embassy_rp::pac::DMA;

        ch1_irq_enable(false);
        DMA_IRQ_1::disable();

        for ch in 0..4 {
            let mut ctrl = CtrlTrig(dma.ch(ch).al1_ctrl().read());
            ctrl.set_en(false);
            dma.ch(ch).al1_ctrl().write_value(ctrl.0);
        }

        dma.chan_abort()
            .write(|w| w.set_chan_abort(HUB75_CHANNELS_MASK as _));
        while dma.chan_abort().read().chan_abort() as u32 & HUB75_CHANNELS_MASK != 0 {}
        for ch in 0..4 {
            while dma.ch(ch).ctrl_trig().read().busy() {}
        }
    }
}
