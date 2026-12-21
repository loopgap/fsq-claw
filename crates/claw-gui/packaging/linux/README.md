# Linux desktop entry

## Install

```sh
# Application entry
install -Dm644 claw-gpui.desktop ~/.local/share/applications/claw-gpui.desktop
# Icon (128x128; other sizes can be added to the matching hicolor scale)
install -Dm644 icons/hicolor/128x128/apps/claw-gpui.png \
  ~/.local/share/icons/hicolor/128x128/apps/claw-gpui.png
update-desktop-database ~/.local/share/applications
```

The `Exec=` line assumes `claw-gpui` is on `PATH`; adjust it to an absolute
binary path if the binary is installed elsewhere.

## Fields

- `Terminal=false`: the launcher must not open a terminal alongside the GUI.
- `Icon=claw-gpui`: matches the installed hicolor icon name.
- `StartupWMClass=claw-gpui`: lets the window manager group the GPUI window
  with this launcher entry.

## Beta boundary

No AppStream metadata, menu packaging, or system-wide `.desktop` install is
produced in this beta slice.
