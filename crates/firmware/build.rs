fn main() {
    // Propagates the ESP-IDF linker args / cfgs computed by esp-idf-sys.
    embuild::espidf::sysenv::output();

    // Fallback time if the RTC lost power and the phone hasn't synced yet.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    println!("cargo:rustc-env=BUILD_UNIX_TIME={now}");
}
