//! Gives the program its icon and version details in Explorer.
fn main() {
    println!("cargo:rerun-if-changed=packaging/app.res");
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        let res = std::path::Path::new(&std::env::var_os("CARGO_MANIFEST_DIR").unwrap())
            .join("packaging/app.res");
        println!("cargo:rustc-link-arg-examples={}", res.display());
    }
}
