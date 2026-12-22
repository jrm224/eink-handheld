use std::process::Command;

fn main() {
    // Propagates the ESP-IDF linker args / cfgs computed by esp-idf-sys.
    embuild::espidf::sysenv::output();

    // Fallback time if the RTC lost power and the phone hasn't synced yet.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    println!("cargo:rustc-env=BUILD_UNIX_TIME={now}");

    // Short git commit SHA so the companion app can tell whether this build
    // already matches the latest GitHub Release (even after a USB flash).
    println!("cargo:rerun-if-changed=../../.git/HEAD");
    println!("cargo:rerun-if-changed=../../.git/refs/heads/main");
    let sha = Command::new("git")
        .args(["rev-parse", "--short=7", "HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    println!("cargo:rustc-env=BUILD_GIT_SHA={sha}");
}
