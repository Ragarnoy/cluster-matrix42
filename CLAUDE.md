# cluster-matrix

Rust workspace for a HUB75 LED matrix cluster on the RP2350 (embassy-rp). The HUB75 driver is RP2350-only.

Crates (`crates/`): `cluster-core`, `cluster-net`, `graphics-common`, `hub75-driver`, `plugin-api`,
`plugin-host`. Binaries live in `firmware/src/bin/` (`cluster_matrix`, `basic_panel`, `plugin_test`,
`eth_test`). Firmware features: one of `panel-128`, `panel-64`, `panel-waveshare-64x32`,
`board-devkit` (= `panel-128` + the devkit wiring); optional `plugins` (plugin-host and the
example plugin build), `tls`, and `demo` (`cluster_matrix` flips sample seats; refused with
`CLUSTER_API_URL`). Everything board-specific (clock config, color order, devkit remap, CLK/LAT
pins, interrupt bindings) is in `firmware/src/board.rs`; the driver only knows panel sizes and
takes a `wiring::Wiring` type.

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
- `irq_quiet = true` on CH0, CH2 and CH3. CH1 is the exception: its completion (the moment CH0
  restarts from `fb_ptr`) is what `commit().await` waits for. It is routed to `DMA_IRQ_1`
  (`INTE1`), the driver owns that line (`DmaInterruptHandler`, bound by the app), and the bit is
  enabled only while a commit waits, through the RP2350 atomic set/clear register aliases so the
  handler and the task never race. The rest of the time the loop raises no interrupts.
- Startup order (`Hub75DmaChannels::new` in `dma.rs`, the only DMA setup): CH0 is written with
  `EN = 1` through `al1_ctrl` (enabled, not triggered); CH1-3 with `EN = 0`. Then CH1/CH3 are
  enabled via `ctrl_trig().modify()`, which *is* a trigger. CH1's chain starts the already-enabled
  CH0, while CH3's chain hits the still-disabled CH2 and is ignored. Finally CH0 is re-enabled
  (no effect, already busy) and CH2 is enabled and triggered. The "ignored" behaviour of disabled
  and busy channels comes from the datasheet, not from a probe trace.
- `Hub75DmaChannels` has a `Drop` that clears `EN` on all four (via `al1_ctrl`, so chain triggers
  are ignored; the intended RP2350-E5 mitigation) and then aborts them together. Compile-tested only:
  the firmware never drops the driver.
- `fb_ptr` is published with a `compiler_fence(Release)` + volatile write
  (`DisplayMemory::publish`), and a fence precedes the start triggers in `Hub75DmaChannels::new`.
- Brightness rewrites the BCM delay table (volatile writes) that CH2/CH3 re-read every scan, so
  it applies to the current frame without redrawing; at 255 it equals the old fixed table.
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
`logical_to_physical` in `lib.rs` is the only place that maps between them. There is no raw
buffer access any more; `set_pixel` also applies gamma and the board's `Wiring`.

Content sizes are fixed by design: the cluster UI canvas
(`cluster_core::visualization::DISPLAY_WIDTH/HEIGHT`) and the plugin framebuffer
(`plugin_api::DISPLAY_WIDTH/HEIGHT`, part of the C ABI) are both 128x128. `cluster_matrix` and
`plugin_test` therefore require `panel-128` (`plugin_test` also `plugins`) and have a
compile-time assert that the panel's logical size matches.

## Plugins: fixed load address

Plugins are not position-independent. Every plugin, C or Rust, is linked to run at
`plugin_api::PLUGIN_LOAD_ADDRESS` (0x20070000, top 64 KB of RAM; `PLUGIN_MAX_SIZE` including
`.bss`), and `plugin-host` copies it there and calls it in place without relocating anything.
Two generated linker inputs depend on that constant: `crates/plugin-host/build.rs` writes the
plugin linker script (C via `arm-none-eabi-ld -T`, Rust via `CARGO_ENCODED_RUSTFLAGS` on the
nested cargo), and `firmware/build.rs`, only with `plugins`, shrinks `RAM` in `memory.x` and
places the `.plugin` buffer at that address. `load_plugin` checks the buffer address, so a
drift fails loudly. Changing the binary format means bumping `PLUGIN_API_VERSION`.

