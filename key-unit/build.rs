fn main() {
    // Read by `option_env!` in src/dev_net.rs.
    for name in ["WIFI_SSID", "WIFI_PASS", "LOG_ADDR", "DEV_UPDATE_PUBKEY"] {
        println!("cargo:rerun-if-env-changed={name}");
    }
    embuild::espidf::sysenv::output();
}
