use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let target = env::var("TARGET").unwrap();
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    // crates/plugin-host -> <workspace>/plugins/
    let plugins_dir = manifest_dir.join("../../plugins");
    let c_plugin_dir = plugins_dir.join("plugin-examples-c");
    let rust_plugin_dir = plugins_dir.join("plugin-examples-rust");

    // Auto-discover C plugins (any .c file in plugin-examples-c, excluding common/)
    let c_plugins = discover_c_plugins(&c_plugin_dir);
    // Auto-discover Rust plugins (any subdirectory with Cargo.toml in plugin-examples-rust)
    let rust_plugins = discover_rust_plugins(&rust_plugin_dir);

    // Track directories for rebuild on new plugin addition
    println!("cargo:rerun-if-changed={}", c_plugin_dir.display());
    println!("cargo:rerun-if-changed={}", rust_plugin_dir.display());

    // Track C source files and headers for rebuild
    let header_file = c_plugin_dir.join("common").join("plugin_api.h");
    println!("cargo:rerun-if-changed={}", header_file.display());
    println!(
        "cargo:rerun-if-changed={}",
        c_plugin_dir.join("common/plugin_helpers.h").display()
    );
    for plugin in &c_plugins {
        println!(
            "cargo:rerun-if-changed={}",
            c_plugin_dir.join(format!("{plugin}.c")).display()
        );
    }

    // Track Rust plugin source files for rebuild
    for plugin in &rust_plugins {
        println!(
            "cargo:rerun-if-changed={}",
            rust_plugin_dir.join(plugin).join("src/lib.rs").display()
        );
        println!(
            "cargo:rerun-if-changed={}",
            rust_plugin_dir.join(plugin).join("src/main.rs").display()
        );
        println!(
            "cargo:rerun-if-changed={}",
            rust_plugin_dir.join(plugin).join("Cargo.toml").display()
        );
    }

    if !target.contains("thumbv8m") {
        generate_empty_plugin_list(&out_dir);
        return;
    }

    let ld_script = write_linker_script(&out_dir);

    let mut successful_plugins = Vec::new();

    // Compile C plugins
    if Command::new("arm-none-eabi-gcc")
        .arg("--version")
        .output()
        .is_ok()
        && header_file.exists()
    {
        for plugin in &c_plugins {
            match compile_c_plugin(&c_plugin_dir, &out_dir, &ld_script, plugin) {
                Ok(()) => {
                    successful_plugins.push(plugin.clone());
                    println!("cargo:warning=Successfully compiled C plugin: {plugin}");
                }
                // A plugin that is there but doesn't build is an error, not
                // a warning: otherwise the firmware quietly ships without it.
                Err(e) => panic!("Failed to compile C plugin {plugin}: {e}"),
            }
        }
    } else {
        println!("cargo:warning=arm-none-eabi-gcc not found or header missing, skipping C plugins");
    }

    // Compile Rust plugins
    for plugin in &rust_plugins {
        match compile_rust_plugin(&rust_plugin_dir, &out_dir, &ld_script, plugin) {
            Ok(()) => {
                successful_plugins.push(plugin.clone());
                println!("cargo:warning=Successfully compiled Rust plugin: {plugin}");
            }
            Err(e) => panic!("Failed to compile Rust plugin {plugin}: {e}"),
        }
    }

    if successful_plugins.is_empty() {
        generate_empty_plugin_list(&out_dir);
    } else {
        generate_plugin_includes(&out_dir, &successful_plugins);
    }
}

/// Discover C plugins by scanning for .c files in the plugin directory
fn discover_c_plugins(c_plugin_dir: &Path) -> Vec<String> {
    let mut plugins = Vec::new();

    if let Ok(entries) = std::fs::read_dir(c_plugin_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file()
                && let Some(ext) = path.extension()
                && ext == "c"
                && let Some(stem) = path.file_stem()
            {
                plugins.push(stem.to_string_lossy().to_string());
            }
        }
    }

    plugins.sort();
    plugins
}

/// Discover Rust plugins by scanning for subdirectories with Cargo.toml
fn discover_rust_plugins(rust_plugin_dir: &Path) -> Vec<String> {
    let mut plugins = Vec::new();

    if let Ok(entries) = std::fs::read_dir(rust_plugin_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir()
                && path.join("Cargo.toml").exists()
                && let Some(name) = path.file_name()
            {
                plugins.push(name.to_string_lossy().to_string());
            }
        }
    }

    plugins.sort();
    plugins
}

fn compile_c_plugin(
    src_dir: &Path,
    out_dir: &Path,
    ld_script: &Path,
    name: &str,
) -> Result<(), String> {
    let src_file = src_dir.join(format!("{name}.c"));

    if !src_file.exists() {
        return Err("Source file does not exist".to_string());
    }

    let obj_file = out_dir.join(format!("{name}.o"));
    let elf_file = out_dir.join(format!("{name}.elf"));
    let bin_file = out_dir.join(format!("{name}.bin"));

    let include_path = src_dir.join("common");

    let output = Command::new("arm-none-eabi-gcc")
        .args([
            "-mcpu=cortex-m33",
            "-mthumb",
            "-ffreestanding",
            "-nostdlib",
            "-O2",
            "-mfloat-abi=hard",
            "-I",
            include_path.to_str().unwrap(),
            "-c",
            src_file.to_str().unwrap(),
            "-o",
            obj_file.to_str().unwrap(),
        ])
        .output()
        .map_err(|e| format!("Failed to run gcc: {e}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        println!("cargo:warning=GCC compilation failed for {name}:");
        for line in stderr.lines() {
            println!("cargo:warning=  {line}");
        }
        return Err(format!(
            "Compilation failed with exit code: {:?}",
            output.status.code()
        ));
    }

    if !obj_file.exists() {
        return Err("Object file was not created".to_string());
    }

    // Link at PLUGIN_LOAD_ADDRESS (see write_linker_script)

    let output = Command::new("arm-none-eabi-ld")
        .args([
            "-T",
            ld_script.to_str().unwrap(),
            obj_file.to_str().unwrap(),
            "-o",
            elf_file.to_str().unwrap(),
        ])
        .output()
        .map_err(|e| format!("Failed to run ld: {e}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        println!("cargo:warning=Linker error: {stderr}");
        return Err("Linking failed".to_string());
    }

    // Convert to binary
    let output = Command::new("arm-none-eabi-objcopy")
        .args([
            "-O",
            "binary",
            elf_file.to_str().unwrap(),
            bin_file.to_str().unwrap(),
        ])
        .output()
        .map_err(|e| format!("objcopy failed: {e}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("objcopy failed: {stderr}"));
    }
    if let Ok(metadata) = std::fs::metadata(&bin_file) {
        println!("cargo:warning=Plugin {name} size: {} bytes", metadata.len());
    }

    Ok(())
}

fn compile_rust_plugin(
    rust_plugin_dir: &Path,
    out_dir: &Path,
    ld_script: &Path,
    name: &str,
) -> Result<(), String> {
    let plugin_dir = rust_plugin_dir.join(name);

    if !plugin_dir.exists() {
        return Err(format!(
            "Plugin directory not found: {}",
            plugin_dir.display()
        ));
    }

    // Build the plugin with cargo for the embedded target
    // Uses pre-installed target (rustup target add thumbv8m.main-none-eabihf)
    //
    // `--target-dir` is explicit on purpose: this build script inherits the outer
    // build's environment, and if CARGO_TARGET_DIR / CARGO_BUILD_TARGET_DIR is set
    // the nested cargo would use the outer target dir and block forever on the
    // build lock the outer cargo is holding.
    let target_dir = rust_plugin_dir.join("target");
    // Link at PLUGIN_LOAD_ADDRESS with the same script as the C plugins. The
    // encoded form overrides any RUSTFLAGS/config the outer build passes down.
    // The script's name carries a hash of its contents, so editing it changes
    // the flags and cargo relinks the plugin (it doesn't track the file).
    let rustflags = format!("-Clink-arg=-T{}", ld_script.display());
    let output = Command::new("cargo")
        .env("CARGO_ENCODED_RUSTFLAGS", rustflags)
        .args([
            "build",
            "--release",
            "--target",
            "thumbv8m.main-none-eabihf",
            "--manifest-path",
            plugin_dir.join("Cargo.toml").to_str().unwrap(),
            "--target-dir",
            target_dir.to_str().unwrap(),
        ])
        .output()
        .map_err(|e| format!("Failed to run cargo: {e}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        println!("cargo:warning=Cargo build failed for {name}:");
        for line in stderr.lines().take(20) {
            println!("cargo:warning=  {line}");
        }
        return Err("Cargo build failed".to_string());
    }

    // Find the built ELF file
    let elf_file = target_dir
        .join("thumbv8m.main-none-eabihf/release")
        .join(name);

    if !elf_file.exists() {
        return Err(format!("Built ELF not found at: {}", elf_file.display()));
    }

    // Convert ELF to binary
    let bin_file = out_dir.join(format!("{name}.bin"));

    let output = Command::new("arm-none-eabi-objcopy")
        .args([
            "-O",
            "binary",
            elf_file.to_str().unwrap(),
            bin_file.to_str().unwrap(),
        ])
        .output()
        .map_err(|e| format!("objcopy failed: {e}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("objcopy failed: {stderr}"));
    }

    if let Ok(metadata) = std::fs::metadata(&bin_file) {
        println!("cargo:warning=Plugin {name} size: {} bytes", metadata.len());
    }

    Ok(())
}

fn generate_empty_plugin_list(out_dir: &Path) {
    let code = r#"
        #[cfg(target_arch = "arm")]
        mod plugins {}

        pub const fn get_plugin_list() -> &'static [(&'static str, &'static [u8])] {
            &[]
        }
    "#;
    std::fs::write(out_dir.join("plugin_includes.rs"), code).unwrap();
}

fn generate_plugin_includes(out_dir: &Path, plugins: &[String]) {
    use core::fmt::Write;
    let out_dir_disp = out_dir.display();
    let mut code = String::from("mod plugins {\n");
    for plugin in plugins {
        let upper = plugin.to_uppercase().replace('-', "_");
        writeln!(
            code,
            "    pub(super) const {upper}_BYTES: &[u8] = include_bytes!(\"{out_dir_disp}/{plugin}.bin\");"
        )
        .unwrap();
    }
    code.push_str("}\n\n");
    code.push_str(
        "pub const fn get_plugin_list() -> &'static [(&'static str, &'static [u8])] {\n    &[\n",
    );
    for plugin in plugins {
        let upper = plugin.to_uppercase().replace('-', "_");
        writeln!(code, "        (\"{plugin}\", plugins::{upper}_BYTES),").unwrap();
    }
    code.push_str("    ]\n}\n");
    std::fs::write(out_dir.join("plugin_includes.rs"), code).unwrap();
}

/// The linker script for every plugin, C and Rust: the binary is linked to
/// run at `PLUGIN_LOAD_ADDRESS`, starts with the header, and must fit
/// (`.bss` included) in `PLUGIN_MAX_SIZE`.
/// Write the plugin linker script and return its path, named after a hash of
/// its contents (see `compile_rust_plugin`).
fn write_linker_script(out_dir: &Path) -> PathBuf {
    use plugin_api::{PLUGIN_LOAD_ADDRESS, PLUGIN_MAX_SIZE};
    use std::hash::{Hash, Hasher};
    let script = format!(
        r#"/* Generated by plugin-host's build.rs from plugin_api::PLUGIN_LOAD_ADDRESS. */
MEMORY {{
    PLUGIN : ORIGIN = {PLUGIN_LOAD_ADDRESS:#010x}, LENGTH = {PLUGIN_MAX_SIZE:#x}
}}

SECTIONS {{
    .plugin_header ORIGIN(PLUGIN) : {{ KEEP(*(.plugin_header)) }} > PLUGIN
    .text : {{ *(.text .text.*) }} > PLUGIN
    .rodata : ALIGN(4) {{ *(.rodata .rodata.*) }} > PLUGIN
    .data : ALIGN(4) {{ *(.data .data.*) *(.got .got.*) }} > PLUGIN
    /* Not in the binary: the host zeroes it. */
    .bss (NOLOAD) : ALIGN(4) {{ *(.bss .bss.*) *(COMMON) }} > PLUGIN

    /* panic = abort: no unwinding tables. */
    /DISCARD/ : {{ *(.ARM.exidx .ARM.exidx.*) *(.ARM.extab .ARM.extab.*) }}
}}

ASSERT(SIZEOF(.plugin_header) > 0, "plugin has no .plugin_header");
"#
    );
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    script.hash(&mut hasher);
    let path = out_dir.join(format!("plugin-{:016x}.ld", hasher.finish()));
    std::fs::write(&path, script).unwrap();
    path
}
