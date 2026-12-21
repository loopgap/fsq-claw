# Windows shell integration

## Subsystem

The release `claw-gpui.exe` links the Windows GUI subsystem
(`windows_subsystem = "windows"` in `src/native/mod.rs`), so launching the
binary from Explorer or `Start-Process` does not keep a console window
alongside the GPUI main window. Debug builds keep the console for diagnostics;
`cargo test` runs inside its own terminal and is unaffected.

## Icon

`build.rs` generates a Windows resource file in `OUT_DIR` containing both the
icon (`src/native/icons/icon.ico`) and a `VERSIONINFO` table whose
`FileVersion`/`ProductVersion` strings and numeric fields come from the Cargo
package version. Verify with `dumpbin /headers target/release/claw-gpui.exe`:
the optional header shows subsystem `Windows GUI` (subsystem value 2), and
`(Get-Item target/release/claw-gpui.exe).VersionInfo` reports the package
version in `FileVersion` and `ProductVersion`.

## Beta boundary

No NSIS/MSI installer, code signing, or Start-menu shortcut is produced in
this beta slice; see the H-B0-1 release boundary.
