use std::path::{Path, PathBuf};

const MBEDTLS: &str = "../../switch/mbedtls/mbedtls-4.1.2";

fn sources(dir: &Path) -> Vec<PathBuf> {
    let files = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path());
    files.filter(|p| p.extension().is_some_and(|e| e == "c")).collect()
}

fn mbedtls_settings(build: &mut cc::Build) {
    let crypto = format!("{MBEDTLS}/tf-psa-crypto");
    build
        .std("c11")
        .include("../../switch/mbedtls")
        .include(format!("{MBEDTLS}/include"))
        .include(format!("{crypto}/include"))
        .include(format!("{crypto}/drivers/builtin/include"))
        .define("MBEDTLS_CONFIG_FILE", "\"nxb_tls_config.h\"")
        .define("TF_PSA_CRYPTO_CONFIG_FILE", "\"nxb_crypto_config.h\"");
}

fn main() {
    assert!(Path::new(MBEDTLS).exists(), "mbedTLS is missing; get it by running: sh switch/mbedtls/fetch.sh");
    let common = "../../switch/common";
    let tls = "../../switch/tls";
    let reader = "../../switch/savereader/source";
    let writer = "../../switch/savewriter/source";
    for path in [common, tls, reader, writer, "../../switch/mbedtls", "src/shim.c"] {
        println!("cargo::rerun-if-changed={path}");
    }

    let mut ours = cc::Build::new();
    mbedtls_settings(&mut ours);
    ours.include(format!("{common}/include"))
        .include(tls)
        .include(reader)
        .include(writer)
        .define("NXB_RESTORE", None)
        .file(format!("{common}/source/nxb_path.c"))
        .file(format!("{common}/source/nxb_server.c"))
        // Contains the reader too.
        .file(format!("{writer}/writer.c"))
        .file(format!("{tls}/nxb_tls.c"))
        .file("src/shim.c")
        .warnings_into_errors(true)
        .compile("nxb_console");

    let crypto = Path::new(MBEDTLS).join("tf-psa-crypto");
    let mut theirs = cc::Build::new();
    mbedtls_settings(&mut theirs);
    theirs.warnings(false).files(sources(&Path::new(MBEDTLS).join("library")));
    for dir in ["core", "dispatch", "extras", "platform", "utilities", "drivers/builtin/src"] {
        theirs.include(crypto.join(dir)).files(sources(&crypto.join(dir)));
    }
    theirs.compile("nxb_mbedtls");
    if std::env::var("CARGO_CFG_WINDOWS").is_ok() {
        println!("cargo::rustc-link-lib=bcrypt");
    }
}
