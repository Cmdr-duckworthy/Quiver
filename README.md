# Quiver

A fast file explorer for Windows, written in Rust.

Quiver opens folders right away, finds files across your drives as you type, and still gives you the right-click menu you already know from Explorer: scan with Microsoft Defender, 7-Zip, Open with, Send to and everything else you have installed.

## Features

- **Instant search** across every drive, or just the folder you are in.
- **Tabs**, a clickable address bar, and keyboard shortcuts for almost everything.
- **Explorer's own right-click menu**, Properties window, and copy, move and delete dialogs, including the Recycle Bin.
- **Hidden and system files shown by default**, faded so you can tell them apart. File extensions are always visible.
- **Live updates**: folders refresh when something changes on disk.
- Light and dark themes that follow Windows.

## Download

Grab `Quiver.exe` from the [latest release](https://github.com/S1xinch/Quiver/releases/latest) and run it. There's nothing to install.

Windows SmartScreen may warn you the first time, because the app isn't code-signed. Click **More info**, then **Run anyway**.

## Search

Quiver builds an index of your drives when it starts.

- **Run as administrator** and it reads the NTFS file table directly, which indexes a whole drive in seconds.
- **Run normally** and it scans folders in the background instead. Search filters the current folder until the scan finishes.

Use **Here** to search the current folder and everything under it, or **All** to search every drive.

## Shortcuts

| Keys | Action |
| --- | --- |
| Ctrl+F | Search |
| Ctrl+L | Type a path |
| Ctrl+T / Ctrl+W | New tab / close tab |
| Ctrl+Tab | Next tab |
| Alt+Left / Alt+Right | Back / forward |
| Backspace or Alt+Up | Up one folder |
| F2 | Rename |
| Delete / Shift+Delete | Recycle / delete permanently |
| Ctrl+C / Ctrl+X / Ctrl+V | Copy / cut / paste (works with Explorer too) |
| Ctrl+Shift+N | New folder |
| Ctrl+H | Show or hide hidden files |
| F5 | Refresh |

Middle-click a folder to open it in a new tab.

## Build from source

You need [Rust](https://rustup.rs).

```
cargo build --release
```

The app ends up in `target\release\quiver.exe`.

To publish a release, bump `version` in `Cargo.toml` and push to `main`. GitHub Actions builds `Quiver.exe`, tags the commit and attaches the exe to a new release. Pushes that keep the same version only build and test.

## Settings

Quiver saves its settings in your AppData folder under `Quiver`. To remove it completely, delete `Quiver.exe` and that folder.

## License

MIT
