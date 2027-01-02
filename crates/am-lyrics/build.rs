use std::process::Command;

fn main() {
    // ICU4C exports versioned symbols on Linux, e.g. ubrk_open_78.
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=PKG_CONFIG_PATH");
    let version = Command::new("pkg-config")
        .args(["--modversion", "icu-uc"])
        .output()
        .expect("pkg-config is required to locate ICU");
    assert!(
        version.status.success(),
        "ICU development files (icu-uc) required"
    );
    let version = String::from_utf8(version.stdout).unwrap();
    let major = version
        .trim()
        .split('.')
        .next()
        .unwrap()
        .parse::<u32>()
        .unwrap();
    println!("cargo:rustc-env=ICU_MAJOR={major}");
}
