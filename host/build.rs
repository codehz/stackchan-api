fn main() {
    println!("cargo:rerun-if-changed=src/vpx_wrap.c");
    let mut build = cc::Build::new();
    build.file("src/vpx_wrap.c");
    if let Ok(lib) = pkg_config::Config::new().probe("vpx") {
        for path in lib.include_paths {
            build.include(path);
        }
    }
    build.compile("vpx_wrap");
    println!("cargo:rustc-link-lib=vpx");
}
