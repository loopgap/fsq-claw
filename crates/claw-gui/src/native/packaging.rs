//! Static packaging checks for the desktop shell templates.
//!
//! These tests read the packaged Info.plist / `.desktop` templates at compile
//! time. The Windows PE subsystem is verified against the release binary on
//! the build host during release verification (`dumpbin /headers`), not in
//! this unit suite, so a stale or absent release artifact cannot make the
//! suite fail.

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    fn packaging_root() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("packaging")
    }

    /// Read the first `<string>` value following a plist `<key>`.
    fn plist_string(text: &str, key: &str) -> Option<String> {
        let key_tag = format!("<key>{key}</key>");
        let at = text.find(&key_tag)?;
        let after = &text[at + key_tag.len()..];
        let open = after.find("<string>")? + "<string>".len();
        let close = after[open..].find("</string>")?;
        Some(after[open..open + close].to_string())
    }

    #[test]
    fn macos_bundle_declares_required_plist_fields() {
        let plist = packaging_root().join("macos").join("Info.plist");
        let text = fs::read_to_string(plist).expect("Info.plist is packaged");
        for key in [
            "CFBundleIdentifier",
            "CFBundleName",
            "CFBundleExecutable",
            "CFBundleIconFile",
            "NSHighResolutionCapable",
            "LSMinimumSystemVersion",
        ] {
            assert!(text.contains(key), "Info.plist missing {key}");
        }
        assert!(text.contains("com.claw-kernel.gui"));
    }

    #[test]
    fn macos_bundle_icon_resource_exists() {
        let plist = packaging_root().join("macos").join("Info.plist");
        let text = fs::read_to_string(&plist).expect("Info.plist is packaged");
        let icon_name =
            plist_string(&text, "CFBundleIconFile").expect("CFBundleIconFile has a value");
        let icon_path = packaging_root().join("macos").join(&icon_name);
        assert!(
            icon_path.is_file(),
            "Info.plist references an icon that does not exist: {icon_name}"
        );

        let bytes = fs::read(&icon_path).expect("read the packaged icon");
        assert_eq!(&bytes[0..4], b"icns", "icon is not an ICNS container");
        let declared = u32::from_be_bytes(bytes[4..8].try_into().expect("length field"));
        assert_eq!(
            declared as usize,
            bytes.len(),
            "ICNS declared length does not match the file"
        );
        let png_signature = b"\x89PNG\r\n\x1a\n";
        assert!(
            bytes.windows(8).any(|window| window == png_signature),
            "ICNS carries no embedded PNG payload"
        );
    }

    #[test]
    fn linux_desktop_declares_required_launch_fields() {
        let desktop = packaging_root().join("linux").join("claw-gpui.desktop");
        let text = fs::read_to_string(desktop).expect("desktop file is packaged");
        assert!(text.contains("Terminal=false"));
        assert!(text.contains("Icon=claw-gpui"));
        assert!(text.contains("StartupWMClass=claw-gpui"));
        assert!(text.contains("Exec="));
        assert!(text.contains("Name=FSQ Claw"));
        assert!(text.contains("Comment="));
    }
}
