use std::{env, path::PathBuf};

fn main() {
    let manifest = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let target = env::var("TARGET").unwrap();

    if target.starts_with("riscv64") {
        let linker = manifest.join("src/linker-qemu.ld");
        println!("cargo:rerun-if-changed={}", linker.display());
        println!("cargo:rustc-link-arg=-T{}", linker.display());
    } else if target.starts_with("loongarch64") {
        let linker = manifest.join("src/arch/loongarch64/linker.ld");
        println!("cargo:rerun-if-changed={}", linker.display());
        println!("cargo:rustc-link-arg=-T{}", linker.display());
    }

    if env::var_os("CARGO_FEATURE_OSCOMP_RUNNER").is_some() {
        let runner_path = format!("../user/target/{target}/release/oscomp_runner");
        let runner = manifest.join(runner_path);
        println!("cargo:rerun-if-changed={}", runner.display());
        println!("cargo:rustc-env=OSCOMP_RUNNER_ELF={}", runner.display());
    }
}
