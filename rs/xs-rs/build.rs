fn main() {
    // Release builds use the project's pinned archives. Development and
    // interop builds can use the system libraries as before.
    println!("cargo:rerun-if-env-changed=XS_RS_STATIC_LIB_DIR");
    if let Ok(dir) = std::env::var("XS_RS_STATIC_LIB_DIR") {
        println!("cargo:rustc-link-search=native={dir}");
        println!("cargo:rustc-link-lib=static=xxhash");
        println!("cargo:rustc-link-lib=static=zstd");
    } else {
        println!("cargo:rustc-link-lib=dylib=xxhash");
        println!("cargo:rustc-link-lib=dylib=zstd");
    }
}
