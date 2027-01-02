fn main() {
    // Read by `option_env!` in src/dev_net.rs.
    for name in ["WIFI_SSID", "WIFI_PASS", "LOG_ADDR", "DEV_UPDATE_PUBKEY"] {
        println!("cargo:rerun-if-env-changed={name}");
    }
    revision();
    // Set by ESP-IDF's configuration when Bluetooth is built in.
    println!("cargo::rustc-check-cfg=cfg(esp_idf_bt_enabled)");
    // Checked by src/psram.rs; each is set only if the option is.
    for option in [
        "spiram_use_caps_alloc",
        "spiram_use_malloc",
        "spiram_allow_bss_seg_external_memory",
        "nvs_allocate_cache_in_spiram",
        "mbedtls_internal_mem_alloc",
    ] {
        println!("cargo::rustc-check-cfg=cfg(esp_idf_{option})");
    }
    embuild::espidf::sysenv::output();
}

/// `GIT_REVISION` for the diagnostics screen: the commit built from, with `+`
/// if the sources differ from it.
fn revision() {
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git").args(args).output().ok()?;
        output
            .status
            .success()
            .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
    };
    let sources = ["src", "../key-unit-logic/src", "../bridge-core/src"];
    for path in sources {
        println!("cargo:rerun-if-changed={path}");
    }
    // Moves on with every commit and checkout, also in a worktree.
    if let Some(log) = git(&["rev-parse", "--git-path", "logs/HEAD"]) {
        println!("cargo:rerun-if-changed={log}");
    }
    let revision = git(&["rev-parse", "--short=8", "HEAD"]).map(|hash| {
        let mut args = vec!["status", "--porcelain", "--"];
        args.extend(sources);
        let dirty = git(&args).is_some_and(|changed| !changed.is_empty());
        format!("{hash}{}", if dirty { "+" } else { "" })
    });
    println!(
        "cargo:rustc-env=GIT_REVISION={}",
        revision.as_deref().unwrap_or("unknown")
    );
}
