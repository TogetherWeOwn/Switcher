use std::{env, fs, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=shim/switcher_shim.c");
    println!("cargo:rerun-if-env-changed=CC");

    let output = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("switcher-shim");
    let status = Command::new(env::var("CC").unwrap_or_else(|_| "cc".into()))
        .args([
            "-Oz",
            "-std=c11",
            "-ffreestanding",
            "-nostdlib",
            "-static",
            "-fno-stack-protector",
            "-fno-asynchronous-unwind-tables",
            "-fno-unwind-tables",
            "-fno-ident",
            "-fno-PIC",
            "-no-pie",
            "-ffunction-sections",
            "-fdata-sections",
            "-Wl,--gc-sections",
            "-Wl,--build-id=none",
            "-Wl,-z,max-page-size=4096",
            // Keep the ELF headers, code and constants in one page-aligned RX mapping.
            "-Wl,-z,noseparate-code",
            "-s",
            "shim/switcher_shim.c",
            "-o",
        ])
        .arg(&output)
        .spawn()
        .expect("cannot start the C compiler for switcher-shim")
        .wait()
        .unwrap();
    assert!(status.success(), "failed to build switcher-shim");

    // Never silently embed the build host's executable in a cross build.
    let machine = match env::var("CARGO_CFG_TARGET_ARCH").unwrap().as_str() {
        "x86_64" => 62,
        "aarch64" => 183,
        arch => panic!("unsupported switcher-shim architecture: {arch}"),
    };
    let elf = fs::read(output).unwrap();
    assert_eq!(
        elf.get(18..20),
        Some(&[machine, 0][..]),
        "set CC to a C compiler for the Cargo target"
    );
}
