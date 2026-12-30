fn main() {
    // Read by `option_env!` in src/wifi_log.rs.
    for name in ["WIFI_SSID", "WIFI_PASS", "LOG_ADDR"] {
        println!("cargo:rerun-if-env-changed={name}");
    }
    embuild::espidf::sysenv::output();
}
