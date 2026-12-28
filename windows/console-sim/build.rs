fn main() {
    let common = "../../switch/common";
    println!("cargo::rerun-if-changed={common}");
    println!("cargo::rerun-if-changed=src/shim.c");
    cc::Build::new()
        .std("c11")
        .include(format!("{common}/include"))
        .file(format!("{common}/source/nxb_path.c"))
        .file(format!("{common}/source/nxb_server.c"))
        .file("src/shim.c")
        .warnings_into_errors(true)
        .compile("nxb_console");
}
