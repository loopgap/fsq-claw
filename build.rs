fn main() {
    println!("cargo:rerun-if-changed=build.rs");

    if !matches!(
        std::env::var("CARGO_CFG_TARGET_OS").as_deref(),
        Ok("windows")
    ) || !matches!(
        std::env::var("CARGO_CFG_TARGET_ARCH").as_deref(),
        Ok("x86_64")
    ) {
        return;
    }

    let argument = match std::env::var("CARGO_CFG_TARGET_ENV").as_deref() {
        Ok("msvc") => "/STACK:2097152",
        Ok("gnu") => "-Wl,--stack,2097152",
        _ => return,
    };
    println!("cargo:rustc-link-arg-bin=claw={argument}");
}
