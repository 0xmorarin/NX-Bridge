//! Gives the programs their icon.

fn main() {
    println!("cargo::rerun-if-changed=../icon/nx-bridge.ico");
    if std::env::var("CARGO_CFG_WINDOWS").is_ok() {
        winresource::WindowsResource::new().set_icon("../icon/nx-bridge.ico").compile().unwrap();
    }
}
