#![forbid(unsafe_code)]

use std::env;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=CC");
    println!("cargo:rerun-if-env-changed=DEVELOPER_DIR");
    println!("cargo:rerun-if-env-changed=SDKROOT");
    println!("cargo:rerun-if-env-changed=PATH");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }

    // Objective-C @available in transcribe-cpp Metal objects references
    // ___isPlatformVersionAtLeast from Apple's clang runtime, which Rust's
    // -nodefaultlibs release LTO link omits.
    if let Some(darwin_lib_dir) = find_darwin_clang_rt_dir() {
        println!(
            "cargo:rustc-link-search=native={}",
            darwin_lib_dir.display()
        );
        println!("cargo:rustc-link-lib=static=clang_rt.osx");
    }
}

fn find_darwin_clang_rt_dir() -> Option<PathBuf> {
    let primary = env::var_os("CC")
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| OsString::from("clang"));

    if let Some(dir) = darwin_clang_rt_dir(&primary) {
        return Some(dir);
    }

    let fallback = OsStr::new("/usr/bin/clang");
    if primary.as_os_str() != fallback {
        return darwin_clang_rt_dir(fallback);
    }

    None
}

fn darwin_clang_rt_dir(compiler: &OsStr) -> Option<PathBuf> {
    let output = Command::new(compiler)
        .arg("--print-resource-dir")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let resource_dir = String::from_utf8(output.stdout).ok()?;
    let resource_dir = resource_dir.trim();
    if resource_dir.is_empty() {
        return None;
    }
    let darwin_lib_dir = Path::new(resource_dir).join("lib").join("darwin");
    darwin_lib_dir
        .join("libclang_rt.osx.a")
        .is_file()
        .then_some(darwin_lib_dir)
}
