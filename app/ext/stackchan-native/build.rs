//! Android links the C++ runtime Oboe needs: NSH's `libnsh.so` link line
//! has no C++ standard library, so a Rust app that pulls in Oboe's static
//! library must add it here. The runtime stays static in `libnsh.so`; the
//! APK carries no extra `libc++_shared.so`.

fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("android") {
        // `c++_static` leaves `__cxa_*` undefined; `c++abi` provides them.
        println!("cargo:rustc-link-lib=static:-bundle=c++_static");
        println!("cargo:rustc-link-lib=static:-bundle=c++abi");
    }
}
