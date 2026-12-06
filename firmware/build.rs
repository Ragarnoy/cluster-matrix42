//! This build script copies the `memory.x` file from the crate root into
//! a directory where the linker can always find it at build time.
//! For many projects this is optional, as the linker always searches the
//! project root directory -- wherever `Cargo.toml` is. However, if you
//! are using a workspace or have a more complicated build setup, this
//! build script becomes required. Additionally, by requesting that
//! Cargo re-run the build script whenever `memory.x` is changed,
//! updating `memory.x` ensures a rebuild of the application with the
//! new memory settings.

use std::env;
use std::fs::File;
use std::io::Write;
use std::path::PathBuf;

fn main() {
    // Put `memory.x` in our output directory and ensure it's
    // on the linker search path.
    let out = &PathBuf::from(env::var_os("OUT_DIR").unwrap());
    #[allow(unused_mut)]
    let mut memory_x = include_str!("memory.x").to_string();
    #[cfg(feature = "plugins")]
    {
        memory_x = with_plugin_region(&memory_x);
    }
    File::create(out.join("memory.x"))
        .unwrap()
        .write_all(memory_x.as_bytes())
        .unwrap();
    println!("cargo:rustc-link-search={}", out.display());

    // By default, Cargo will re-run a build script whenever
    // any file in the project changes. By specifying `memory.x`
    // here, we ensure the build script is only re-run when
    // `memory.x` is changed.
    println!("cargo:rerun-if-changed=memory.x");

    println!("cargo:rustc-link-arg-bins=--nmagic");
    println!("cargo:rustc-link-arg-bins=-Tlink.x");
    println!("cargo:rustc-link-arg-bins=-Tdefmt.x");
}

#[cfg(feature = "plugins")]
/// With `plugins`: carve the plugin region out of the top of striped RAM and
/// put plugin-host's `.plugin` buffer there. Plugins are linked to run at
/// `PLUGIN_LOAD_ADDRESS`, so the buffer must sit exactly at that address.
fn with_plugin_region(memory_x: &str) -> String {
    use plugin_api::{PLUGIN_LOAD_ADDRESS, PLUGIN_MAX_SIZE};
    const RAM: &str = "RAM : ORIGIN = 0x20000000, LENGTH = 512K";
    const RAM_START: usize = 0x2000_0000;
    const RAM_END: usize = RAM_START + 512 * 1024;
    assert!(
        memory_x.contains(RAM),
        "memory.x: RAM line changed, update build.rs"
    );
    const _: () = assert!(
        PLUGIN_LOAD_ADDRESS + PLUGIN_MAX_SIZE == RAM_END,
        "the plugin region must be the top of RAM"
    );

    let ram = format!(
        "RAM : ORIGIN = {RAM_START:#010x}, LENGTH = {:#x}\n    \
         PLUGIN : ORIGIN = {PLUGIN_LOAD_ADDRESS:#010x}, LENGTH = {PLUGIN_MAX_SIZE:#x}",
        PLUGIN_LOAD_ADDRESS - RAM_START
    );
    let mut out = memory_x.replace(RAM, &ram);
    out.push_str(&format!(
        "
/* plugins: plugin-host's load buffer, at PLUGIN_LOAD_ADDRESS. */
SECTIONS {{
    .plugin (NOLOAD) : ALIGN(4) {{
        KEEP(*(.plugin .plugin.*));
    }} > PLUGIN
}} INSERT AFTER .uninit;
ASSERT(ADDR(.plugin) == {PLUGIN_LOAD_ADDRESS:#010x}, \"plugin buffer is not at PLUGIN_LOAD_ADDRESS\");
"
    ));
    out
}
