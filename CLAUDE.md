# cluster-matrix

Rust workspace for a HUB75 LED matrix cluster on RP2040/RP2350 (embassy-rp).

Crates (`crates/`): `cluster-core`, `cluster-net`, `graphics-common`, `hub75-driver`, `plugin-api`,
`plugin-host`. Binaries live in `firmware/src/bin/` (`cluster_matrix`, `basic_panel`, `plugin_test`,
`eth_test`). Firmware features: one of `panel-128`, `panel-64`, `panel-waveshare-64x32`,
`board-devkit` (= `panel-128` + driver `devkit_remap`); optional `plugins` (plugin-host and the
example plugin build) and `tls`.

## hub75-driver: the DMA control-channel pattern

`crates/hub75-driver/src/dma.rs` is not a plain "start a DMA transfer" driver. It builds a
**self-perpetuating chained DMA loop with a control channel**, which runs the display refresh
forever with zero CPU involvement. Understand this before touching it.

Two independent pairs, each `data channel + control channel`:

- **CH0 (data)**: framebuffer → `PIO0.txf(0)`, `SIZE_WORD`, `treq = PIO0_TX0`, `chain_to = 1`
- **CH1 (control)**: reads the single `fb_ptr` variable → writes `ch(0).read_addr()`, `chain_to = 0`
- **CH2/CH3**: same shape for BCM delays → `PIO0.txf(2)`

How the loop closes: CH0 drains a frame → chains to CH1 → CH1 does one word transfer, copying
whatever pointer currently sits in `DisplayMemory::fb_ptr` into CH0's read address → CH1 chains
back to CH0, re-triggering it. `TRANS_COUNT` is a **RELOAD** register (the written value is
re-copied into the live counter on every trigger), which is what makes this self-sustaining
without the CPU ever re-arming anything.

Key details that are deliberate, not accidental:

- `al1_ctrl()` is used to program CTRL **without** triggering. `CTRL_TRIG` (and the last register
  of each alias group) is a trigger register — a plain `write` to it starts the channel. Do not
  "simplify" these into `ctrl_trig().write()`.
- `irq_quiet = true` everywhere: the display just runs, nothing needs waking.
- Startup order (`Hub75DmaChannels::new` in `dma.rs`, the only DMA setup): CH0 is written with
  `EN = 1` through `al1_ctrl` (enabled, not triggered); CH1-3 with `EN = 0`. Then CH1/CH3 are
  enabled via `ctrl_trig().modify()`, which *is* a trigger. CH1's chain starts the already-enabled
  CH0, while CH3's chain hits the still-disabled CH2 and is ignored. Finally CH0 is re-enabled
  (no effect, already busy) and CH2 is enabled and triggered. The "ignored" behaviour of disabled
  and busy channels comes from the datasheet, not from a probe trace.
- `Hub75DmaChannels` has a `Drop` that clears `EN` on all four (via `al1_ctrl`, so chain triggers
  are ignored; the intended RP2350-E5 mitigation) and then aborts them together. Compile-tested only:
  the firmware never drops the driver.
- `fb_ptr` is published with a `compiler_fence(Release)` + volatile write in `commit()`, and a
  fence precedes the start triggers in `Hub75DmaChannels::new`.
- **Single-slot indirection** (`incr_read = false` on one `fb_ptr` variable) is the right choice
  here because the flip is *CPU-paced* — the app decides at `commit()`, and a repeated frame is
  correct when nothing new was drawn.

### Contrast: the same pattern for UART RX (embassy-rp)

The identical construction works for a ring/buffer-swapped UART RX driver, with two changes,
because RX is *line-paced* rather than CPU-paced:

- Control channel walks a **pointer table** (`incr_read = true`, `ring_sel = 0`,
  `ring_size = log2(4 * NBUFS)`) instead of reading one slot, so the hardware cycles N buffers
  with no CPU in the loop. With single-slot indirection you drop bytes at high baud.
- `irq_quiet = false`, because the DMA completion IRQ is the only available wake source: the
  PL011 receive-timeout interrupt never fires once `RXDMAE` is set (the RX DREQ asserts on any
  non-empty FIFO, so DMA drains it before the 32-bit-period idle condition can hold).
- PIO can supply a real idle-line IRQ that the PL011 cannot. It cannot force an *early* buffer
  swap in hardware, though: that needs `CHAN_ABORT` + polling `busy`, and DMA can't poll. Sample
  `ch(D).write_addr()` on the idle IRQ instead and hand out the partial slice.

## Coordinates

`DISPLAY_WIDTH`/`DISPLAY_HEIGHT` are the *physical* scan chain the framebuffer is laid out for
(256x64 for a 128x128 panel). `LOGICAL_WIDTH`/`LOGICAL_HEIGHT` are what drawing code sees:
`Hub75::set_pixel`, `size()` and the `DrawTarget` impl all use logical coordinates, and
`logical_to_physical` in `lib.rs` is the only place that maps between them. Only code that writes
the raw buffer through `get_buffer_mut` works in physical coordinates; nothing in the repo does
today, so prefer `set_pixel` (it also applies color order, gamma and `devkit_remap`).

Content sizes are fixed by design: the cluster UI canvas
(`cluster_core::visualization::display::DISPLAY_WIDTH/HEIGHT`) and the plugin framebuffer
(`plugin_api::DISPLAY_WIDTH/HEIGHT`, part of the C ABI) are both 128x128. `cluster_matrix` and
`plugin_test` therefore require `panel-128` (`plugin_test` also `plugins`) and have a compile-time assert that the
panel's logical size matches.

## Known issues in hub75-driver (not yet fixed)

1. **`commit()` spins up to a full frame** (`memory.rs`). The busy-wait on `ch(0).read_addr()`
   landing in the new buffer is ~3 ms at 128x128 and blocks the executor. The reason for the wait
   is correct (see the doc comment); the wait itself should be async: set `irq_quiet = false` on
   CH1 and wake on the swap, or at least `yield_now()` in the loop.
2. **`DmaStatus` is near-dead** (`dma.rs`). Only constructed by `Hub75::get_dma_status`, and
   `is_healthy`'s transfer-count checks are almost always trivially true.
