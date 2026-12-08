use std::{env, path::PathBuf, process::Command};

fn run(tool: &str, args: &[&str]) {
    let status = Command::new("xcrun").arg(tool).args(args).status().unwrap();
    assert!(status.success(), "{tool} failed");
}

fn main() {
    println!("cargo:rerun-if-changed=src/metal/scanout.m");
    if env::var("CARGO_CFG_TARGET_OS").unwrap() != "ios" {
        return;
    }
    // Linux CI type-checks the iOS Rust targets without an Apple SDK. The
    // native object is required at link time, which the Apple builds perform.
    if !env::var("HOST").unwrap().contains("apple-darwin") {
        return;
    }
    let target = env::var("TARGET").unwrap();
    let sim = target.ends_with("-sim") || target.starts_with("x86_64");
    let arch = if target.starts_with("aarch64") {
        "arm64"
    } else {
        "x86_64"
    };
    println!("cargo:rerun-if-env-changed=IPHONEOS_DEPLOYMENT_TARGET");
    let minimum = env::var("IPHONEOS_DEPLOYMENT_TARGET").unwrap_or_else(|_| "10.0".into());
    let triple = format!(
        "{arch}-apple-ios{minimum}{}",
        if sim { "-simulator" } else { "" }
    );
    let sdk = if sim { "iphonesimulator" } else { "iphoneos" };
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let obj = out.join("scanout.o");
    let lib = out.join("libobelisk_metal.a");
    let sdk_path = Command::new("xcrun")
        .args(["--sdk", sdk, "--show-sdk-path"])
        .output()
        .unwrap();
    assert!(sdk_path.status.success(), "missing {sdk} SDK");
    let sdk_path = String::from_utf8(sdk_path.stdout).unwrap();
    run(
        "clang",
        &[
            "-target",
            &triple,
            "-isysroot",
            sdk_path.trim(),
            "-fobjc-arc",
            "-fvisibility=hidden",
            "-Werror",
            "-O2",
            "-c",
            "src/metal/scanout.m",
            "-o",
            obj.to_str().unwrap(),
        ],
    );
    run("ar", &["rcs", lib.to_str().unwrap(), obj.to_str().unwrap()]);
    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-lib=static=obelisk_metal");
    println!("cargo:rustc-link-lib=framework=Foundation");
    println!("cargo:rustc-link-lib=framework=Metal");
}
