fn main() -> Result<(), Box<dyn std::error::Error>> {
    // GPUI loads icon group 1. Compile the Windows resource table for the
    // native binary; the icon group id must not collide with other hosts.
    println!("cargo:rerun-if-changed=src/native/icons/icon.ico");
    #[cfg(feature = "native")]
    if std::env::var("CARGO_CFG_TARGET_OS")? == "windows" {
        embed_resource::compile_for("src/native/icon.rc", ["claw-gpui"], embed_resource::NONE)
            .manifest_required()?;
    }
    Ok(())
}
