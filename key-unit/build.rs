fn main() {
    // Read by `option_env!` in src/dev_net.rs.
    for name in ["WIFI_SSID", "WIFI_PASS", "LOG_ADDR", "DEV_UPDATE_PUBKEY"] {
        println!("cargo:rerun-if-env-changed={name}");
    }
    // Set by ESP-IDF's configuration when Bluetooth is built in.
    println!("cargo::rustc-check-cfg=cfg(esp_idf_bt_enabled)");
    embuild::espidf::sysenv::output();
}
