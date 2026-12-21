use std::path::PathBuf;

/// Convert a Cargo semver value into the four numeric fields required by
/// VERSIONINFO. Prerelease/build suffixes stay in the string values.
fn numeric_version(version: &str) -> [u16; 4] {
    let mut parts = [0u16; 4];
    let core = version.split(['-', '+']).next().unwrap_or_default();
    for (slot, part) in parts.iter_mut().zip(core.split('.')) {
        *slot = part.parse().unwrap_or_default();
    }
    parts
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // GPUI loads icon group 1. Compile the Windows resource table for the
    // native binary; the icon group id must not collide with other hosts.
    println!("cargo:rerun-if-changed=src/native/icons/icon.ico");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=CARGO_PKG_VERSION");
    #[cfg(feature = "native")]
    if std::env::var("CARGO_CFG_TARGET_OS")? == "windows" {
        let version = std::env::var("CARGO_PKG_VERSION")?;
        let [major, minor, patch, build] = numeric_version(&version);
        let manifest =
            PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").ok_or("missing manifest dir")?);
        let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").ok_or("missing out dir")?);
        let icon = manifest
            .join("src")
            .join("native")
            .join("icons")
            .join("icon.ico");
        let icon_path = icon.to_string_lossy().replace('\\', "\\\\");
        let resource = format!(
            "1 ICON \"{icon_path}\"\n\n\
             1 VERSIONINFO\n\
             FILEVERSION {major},{minor},{patch},{build}\n\
             PRODUCTVERSION {major},{minor},{patch},{build}\n\
             FILEFLAGSMASK 0x3fL\n\
             FILEFLAGS 0x0L\n\
             FILEOS 0x00040004L\n\
             FILETYPE 0x1L\n\
             FILESUBTYPE 0x0L\n\
             BEGIN\n\
               BLOCK \"StringFileInfo\"\n\
               BEGIN\n\
                 BLOCK \"040904b0\"\n\
                 BEGIN\n\
                   VALUE \"CompanyName\", \"fsq-claw\"\n\
                   VALUE \"FileDescription\", \"FSQ Claw\"\n\
                   VALUE \"FileVersion\", \"{version}\"\n\
                   VALUE \"InternalName\", \"claw-gpui\"\n\
                   VALUE \"OriginalFilename\", \"claw-gpui.exe\"\n\
                   VALUE \"ProductName\", \"FSQ Claw\"\n\
                   VALUE \"ProductVersion\", \"{version}\"\n\
                 END\n\
               END\n\
               BLOCK \"VarFileInfo\"\n\
               BEGIN\n\
                 VALUE \"Translation\", 0x409, 1200\n\
               END\n\
             END\n"
        );
        let resource_path = out_dir.join("claw-gpui.rc");
        std::fs::write(&resource_path, resource)?;
        embed_resource::compile_for(resource_path, ["claw-gpui"], embed_resource::NONE)
            .manifest_required()?;
    }
    Ok(())
}
