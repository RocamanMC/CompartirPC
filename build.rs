use std::time::{SystemTime, UNIX_EPOCH};

fn main() {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    println!("cargo:rustc-env=COMPARTIRPC_BUILD_TS={ts}");
    println!("cargo:rerun-if-changed=src");
    println!("cargo:rerun-if-changed=assets/logo.ico");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/logo.ico");
        res.set("ProductName", "CompartirPC");
        res.set("FileDescription", "CompartirPC - KVM, Archivos y Segunda Pantalla");
        if let Err(e) = res.compile() {
            println!("cargo:warning=No se pudo incrustar logo.ico: {e}");
        }
    }
}
