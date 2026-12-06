# cluster-matrix

Firmware and tooling for a HUB75 RGB LED matrix that shows live seat occupancy of computer
clusters. It runs on an RP2350B with [Embassy](https://embassy.dev), fetches cluster data over
Ethernet (WIZnet W6100), and renders it with
[embedded-graphics](https://github.com/embedded-graphics/embedded-graphics). The same rendering
code runs in a desktop simulator.

```
┌──────────────── RP2350B ─────────────────┐
│ Core 0                  Core 1           │
│  display_task           ws2812_task      │
│   ClusterRenderer        ethernet tasks  │──SPI──▶ W6100 ──▶ cluster API (JSON)
│   └▶ Hub75 (draw buf)    network_poll    │
│        │ commit()          │ write lock  │
│        ▼                   ▼             │
│   DisplayMemory ◀── RwLock<Layout> ──────│
│        │ DMA CH0-3 (no CPU)              │
│        ▼                                 │
│   PIO0: data / row / OE state machines ──│──▶ HUB75 panel
└──────────────────────────────────────────┘
```

## Hardware

- **MCU:** RP2350B (`rp235xb`, the 48-GPIO package; the W6100 SPI pins and the WS2812 are above
  GPIO29). `cluster_matrix` and `basic_panel` clock from ROSC (`ClockConfig::rosc()`), a
  deliberate choice for the current boards. `plugin_test` uses the default clock config.
- **Panel:** HUB75, one of 128x128 (GBR order, driven as a 256x64 scan chain), 64x64 (GBR) or
  64x32 (RGB, Waveshare).
- **Ethernet:** WIZnet W6100 over SPI.
- **Status LED:** one WS2812.

### Pin map (`firmware`)

| Signal | GPIO | Notes |
|---|---|---|
| R1 G1 B1 | 0 1 2 | top half |
| R2 G2 B2 | 3 4 5 | bottom half |
| A B C D E | 6 7 8 9 10 | row address |
| CLK / LAT | 11 / 12 | swapped (12 / 11) with the `board-devkit` feature |
| OE | 13 | active low |
| W6100 CS / SCK / MOSI / MISO | 33 / 34 / 35 / 36 | SPI0 |
| W6100 INT / RST | 28 / 29 | |
| WS2812 | 39 | PIO1 |

The devkit PCB also rotates the address lines and swaps G/B through its level shifter.
`board-devkit` selects the devkit wiring in `firmware/src/board.rs`, which the driver applies when
it encodes each pixel.

`eth_test` uses its own W6100 wiring: MISO 16, CS 17, SCK 18, MOSI 19, RST 20, INT 21.

## Repository layout

```
crates/
  hub75-driver/     PIO + chained-DMA HUB75 driver (embassy-rp, no_std)
  cluster-core/     data model (Layout, Cluster, Seat), layout macros, ClusterRenderer
  cluster-net/      no_std REST client (reqwless) for the cluster API
  graphics-common/  standalone animations (stars, 42 logo, arrows, quadrants)
  plugin-api/       C ABI shared by plugins and hosts (cbindgen generates the C header)
  plugin-host/      embedded plugin loader; build.rs compiles the example plugins
firmware/           RP2350 binaries (see below)
simulator/          embedded-graphics SDL simulator, plus a plugin host for desktop
plugins/            example plugins, not workspace members
  plugin-examples-c/     C plugins (+ plugin_api.h, generated from plugin-api by cbindgen)
  plugin-examples-rust/  Rust plugins (a separate workspace)
tools/              mock_cluster_server.py: stand-in for the cluster API
```

### Firmware binaries

| Binary | What it does |
|---|---|
| `cluster_matrix` | Production firmware: cluster view on core 0, Ethernet + polling + WS2812 on core 1 (needs `panel-128`) |
| `basic_panel` | Panel bring-up with `graphics-common` animations |
| `plugin_test` | Loads a plugin from flash into RAM and runs it on the panel (needs `panel-128` and `plugins`) |
| `eth_test` | W6100 + `cluster-net` test: DHCP, then HTTP (and HTTPS with `tls`) requests. Own wiring, see above |
| `w6100_probe` | W6100 SPI bring-up probe (on branch `wip/w6100-probe`) |

## Building

### Prerequisites

- Rust stable with the `thumbv8m.main-none-eabihf` target (the root `rust-toolchain.toml` adds it)
- [`probe-rs`](https://probe.rs) to flash and view `defmt` logs
- `arm-none-eabi-gcc`, `-ld` and `-objcopy` to build the C plugins. Without them `plugin-host`
  skips the C plugins with a warning.
- SDL2 development libraries for the simulator (`libsdl2-dev` on Debian/Ubuntu)

### Panel selection (cargo features)

Select exactly one panel or board when building `firmware`:

| Feature | Panel | Driver size | Wiring (`firmware::board`) |
|---|---|---|---|
| `panel-128` | 128x128, GBR | `size_128x128` | `wiring::Gbr` |
| `board-devkit` | 128x128 on the devkit PCB | `size_128x128` | `board::Devkit` |
| `panel-64` | 64x64, GBR | `size_64x64` | `wiring::Gbr` |
| `panel-waveshare-64x32` | 64x32, RGB | `size_64x32` | `wiring::Rgb` |

`hub75-driver` refuses to compile without exactly one `size_*` feature. The chip (`rp235xa` /
`rp235xb`) is also the application's choice. Every
binary links the driver, so `eth_test` needs a panel feature too even though it doesn't use one.

Optional extras:

| Feature | Effect |
|---|---|
| `plugins` | Builds `plugin-host` and the example plugins; required by `plugin_test` |
| `tls` | `cluster-net` TLS; enables the HTTPS test in `eth_test` |
| `demo` | `cluster_matrix` flips a sample seat's status every 50 s, to show activity without a server. Refused at build time with `CLUSTER_API_URL` |

### Flash and run

Run from `firmware/`. Its `.cargo/config.toml` sets the target and the `probe-rs` runner.

```sh
cd firmware
cargo run --release --features board-devkit         --bin cluster_matrix
cargo run --release --features panel-128            --bin basic_panel
cargo run --release --features board-devkit,plugins --bin plugin_test
cargo run --release --features panel-128            --bin eth_test
```

Logs come over RTT via `defmt`. `DEFMT_LOG=debug` is the default; override it in the shell
(e.g. `DEFMT_LOG=trace cargo run ...`).

With `plugins`, the build also compiles the example plugins: `crates/plugin-host/build.rs` runs
`arm-none-eabi-gcc` on the C plugins and a nested `cargo build` of `plugins/plugin-examples-rust`
into that workspace's own `target/`. Without `plugins`, none of that runs.

### Cluster API

`cluster_matrix` polls the API only if `CLUSTER_API_URL` is set when it is **built**:

```sh
CLUSTER_API_URL=http://192.168.1.10:8080 cargo run --release --features board-devkit --bin cluster_matrix
```

If it's unset or empty, the firmware shows the built-in sample layout and logs that polling is
disabled. The URL must be `http://host[:port][/path]` with no trailing slash. Anything else
fails to compile; in particular `https://`, because the firmware has no TLS.

`eth_test` reads the same variable for its HTTP tests and skips them (DHCP only) when it is
unset. Its HTTPS test needs `--features tls` and `CLUSTER_API_HTTPS_URL=https://...`. Both
URLs are defined and checked in `firmware/src/api.rs`.

The contract (`cluster-net`):

| Request | Response |
|---|---|
| `GET {base}/cluster/{id}`, `id` in `f0 f1 f1b f2 f4 f6` | one `Cluster` as **compact** JSON |
| `GET {base}/layout` | every cluster; for hosts and tests, too large for the firmware |

Every 30 s the firmware requests each cluster in turn. A cluster that fails keeps its previous
data. Each request is limited to 15 s overall, and sockets close after 10 s without data, so an
unreachable server fails fast instead of stalling the round. One response (headers and body)
must fit in 24 KB (`cluster_net::CLUSTER_BUFFER_SIZE`). A full 270-seat cluster in compact JSON
is at most about 17 KB; pretty-printed JSON would not fit.

`tools/mock_cluster_server.py` serves this contract from `simulator/assets/layout.json`, using only
the Python standard library:

```sh
python3 tools/mock_cluster_server.py --port 8080 --shuffle --fill f0
```

`--shuffle` randomizes seat statuses on every request, so you can see updates arrive. `--fill f0`
pads F0 from its 261 sample seats to the 270-seat maximum to test the worst-case response size.

### Simulator

```sh
cargo run -p simulator --example cluster_sim   # cluster view
cargo run -p simulator --example stars         # graphics-common animations
cargo run -p simulator --example forty_two
cargo run -p simulator --example plugin_sim --features plugin
```

`plugin_sim` controls: arrow keys = D-pad, Z/X = A/B, Enter = Start, Backspace = Select,
Tab = next plugin, Esc = quit.

### Tests and CI

```sh
cargo test -p cluster-core
cargo test -p graphics-common --features std
cargo test -p cluster-net
cargo test -p simulator
```

`.github/workflows/minimal-ci.yml` runs on pushes to `master` and on pull requests. It runs
`fmt`, `cargo hack check` and `clippy -D warnings` on host and embedded crates, release builds,
and the tests above.

## How it works

### Display driver (`hub75-driver`)

- **PIO0** runs three state machines: pixel data shift-out, row addressing and latching, and the
  output-enable pulse width.
- **Binary code modulation:** each row is sent as 8 bit planes. The OE state machine holds plane
  *n* on for `2^n x BCM_BRIGHTNESS` cycles (scaled by the brightness), which gives 8 bits per
  channel with a gamma LUT.
- **Chained DMA, no CPU:** CH0 streams the framebuffer into the data SM. When it finishes, it
  chains to CH1, which copies the current `fb_ptr` into CH0's read address and chains back. CH2
  and CH3 do the same with the BCM delay table. The panel refreshes forever without the CPU.
- **Double buffering:** draw into the back buffer, then `commit().await` swaps `fb_ptr`. It
  waits, without blocking the executor, until DMA has moved onto the new buffer (CH1's completion
  interrupt on `DMA_IRQ_1`), then clears the old one for the next frame. That takes up to one scan.
- **Brightness:** `set_brightness` rescales the BCM on-times, so it takes effect immediately
  without redrawing.
- **Coordinates:** drawing uses logical coordinates (`LOGICAL_WIDTH` x `LOGICAL_HEIGHT`, 128x128
  on the big panel). The driver maps them onto the physical scan chain (`DISPLAY_WIDTH` x
  `DISPLAY_HEIGHT`, 256x64).

`CLAUDE.md` documents the DMA control-channel pattern in detail, including which register
writes trigger and why the start order matters. Read it before changing `dma.rs`.

### Application (`firmware/src/bin/cluster_matrix.rs`)

- **Core 0** runs only `display_task`. Each frame it reads the shared `Layout`, renders the
  selected cluster with `ClusterRenderer`, and commits.
- **Core 1** resets and initializes the W6100, brings up `embassy-net` with DHCP, and polls the
  cluster API every 30 s (see Cluster API). It stores each cluster in the shared
  `RwLock<Layout>` under a short write lock. The WS2812 task blinks a heartbeat and cycles the
  selected cluster every 5 s. With the `demo` feature, `demo_seat_task` also flips a sample
  seat's status every 50 s.
- If the W6100 fails to initialize (missing or faulty chip), core 1 logs the error and runs
  without network: the display keeps showing the boot data, and the WS2812 heartbeat blinks red
  instead of green.
- At boot, `cluster_core::sample::sample_layout()` provides a sample layout until the network has
  data. The simulator renders the same layout, and `simulator/assets/layout.json` is generated from
  it (a `cluster-core` test fails if the two drift; regenerate with
  `UPDATE_SAMPLE_JSON=1 cargo test -p cluster-core sample`).

### Data model (`cluster-core`)

`ClusterId` is the one list of clusters (`f0`, `f1`, `f1b`, `f2`, `f4`, `f6`): its `ALL`,
`index()`, `key()` (the API/JSON id) and `label()`. `Layout` stores one `Cluster` per id
(`layout.cluster(id)`, `layout.iter()`) and serializes as `{"f0": ..., "f1": ...}`; the
renderer's sidebar (`SIDEBAR` in `renderer.rs`) places each id on its building floor. Each
`Cluster` has seats (id, kind, status, x/y), zones, attributes and a message of the day.

The collections are fixed-capacity `heapless` types on every target, simulator and tests
included (270 seats per cluster, 4 zones, 3 attributes, 8-character seat ids, 4-character
cluster names, 128-character message; see `constants.rs`). Macros (`seat!`, `seats!`, `zone!`,
`cluster!`, `empty_cluster!`, `layout!`, `extend_seats!`) build layouts in code and panic,
naming the limit, if one is exceeded.

### Plugins

Plugins are binaries that start with a `PluginHeader` (magic, API version, entry points). They
draw into a 128x128 RGB565 framebuffer through a C ABI. On hardware, every plugin (C or Rust)
is linked to run at `plugin_api::PLUGIN_LOAD_ADDRESS` (0x20070000, the top 64 KB of RAM), and
`plugin-host` copies it there from flash, zeroes the rest of the region (its `.bss`) and calls
it in place: no relocation, so globals, pointer tables and Rust statics work. The plugin
linker script (`crates/plugin-host/build.rs`) and, with the `plugins` feature, the firmware's
RAM region (`firmware/build.rs`) are both generated from that constant. On desktop,
`simulator` loads the same plugins as shared libraries. `plugin_test` runs one on the panel:
`PLUGIN=<name>` at build time (default `bouncing_ball`). See `plugins/README.md` for how to
write one in C or Rust.

## Known limitations

These are work in progress, not settled design:

- **No real cluster API server yet.** The firmware has only been exercised against
  `tools/mock_cluster_server.py`.
- **The firmware has no TLS.** `cluster-net`'s `tls` feature compiles, and its helpers now take a
  caller-supplied RNG seed, but certificate verification isn't available (only no-verify or PSK)
  and it's untested against a real server.
- **The cluster UI and plugins are 128x128 only.** `cluster_matrix` and `plugin_test` require
  `panel-128` (`board-devkit` includes it). With `panel-64`/`panel-waveshare-64x32` only
  `basic_panel` and `eth_test` build, and the `graphics-common` animations are drawn for 128x128
  and get cropped.
