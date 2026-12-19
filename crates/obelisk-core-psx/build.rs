fn main() {
    // The full test suite embeds the external GTE vectors so mobile test
    // executables need no access to the host file system.
    println!("cargo:rerun-if-env-changed=OBELISK_GTE_VECTORS");
    println!("cargo:rustc-check-cfg=cfg(gte_vectors)");
    if std::env::var_os("OBELISK_GTE_VECTORS").is_some() {
        println!("cargo:rustc-cfg=gte_vectors");
    }
}
