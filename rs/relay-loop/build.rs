use std::path::PathBuf;

fn main() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let lib_dir = std::env::var("RELAY_LIB_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| manifest.join("../../build"));
    let lib_dir = lib_dir.canonicalize().unwrap_or(lib_dir);
    println!("cargo:rustc-link-search=native={}", lib_dir.display());
    println!("cargo:rustc-link-lib=static=mbproto");
    println!("cargo:rustc-link-lib=static=sec");
    println!("cargo:rustc-link-lib=static=util");
    println!("cargo:rustc-link-lib=dylib=ssl");
    println!("cargo:rustc-link-lib=dylib=crypto");
    println!("cargo:rustc-link-lib=dylib=pthread");
    println!("cargo:rerun-if-env-changed=RELAY_LIB_DIR");
    println!("cargo:rerun-if-changed=../../build/libmbproto.a");
    println!("cargo:rerun-if-changed=../../build/libsec.a");
    println!("cargo:rerun-if-changed=../../build/libutil.a");
}
