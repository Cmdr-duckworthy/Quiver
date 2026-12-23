# Quiver

A fast file explorer for Windows, written in Rust.

Quiver opens folders right away, finds files across your drives as you type, and still gives you the right-click menu you already know from Explorer: scan with Microsoft Defender, 7-Zip, Open with, Send to and everything else you have installed.

## Features

- **Instant search** across every drive or just the current folder, with filters for documents, pictures, videos, music, archives, apps and code.
- **Thumbnails and a preview pane** with file details and a quick look inside text files.
- **Storage tools**: clear temp files, caches, crash dumps and the Recycle Bin, and see which folders take up the most space.
- **Tabs**, a clickable address bar, and keyboard shortcuts for almost everything.
- **Explorer's own right-click menu**, Properties window, and copy, move and delete dialogs, including the Recycle Bin.
- **Drag and drop** to and from Explorer and other apps.
- **Hidden and system files shown by default**, faded so you can tell them apart. File extensions are always visible.
- **Updates itself** when a new version is out.

## Install

Download `QuiverSetup.exe` from the [latest release](https://github.com/Cmdr-duckworthy/Quiver/releases/latest) and run it. It installs for your account only, so it doesn't need an admin prompt, and you can choose where it goes. It can also add **Open in Quiver** to the folder right-click menu.

Prefer not to install? `Quiver.exe` from the same release runs on its own.

Windows SmartScreen may warn you the first time, because the app isn't code-signed. Click **More info**, then **Run anyway**.

## Updates

Quiver checks GitHub for a new version when it starts and every few hours after that. When one is out, an **Update** button appears in the status bar. Click it and Quiver downloads the installer, checks it against the published checksum, installs it and restarts. You can turn the automatic check off, or check by hand, from the **...** menu.

## Search

Quiver builds an index of your drives when it starts, then keeps it current as files change.

- **Run as administrator** and it reads the NTFS file table directly, which indexes a whole drive in seconds.
- **Run normally** and it scans folders in the background instead. Search filters the current folder until the scan finishes.

Use **Here** to search the current folder and everything under it, or **All** to search every drive. Pick a type chip under the search box, or type `ext:pdf` or `*.psd`.

## Shortcuts

| Keys | Action |
| --- | --- |
| Ctrl+F | Search |
| Ctrl+L | Type a path |
| Ctrl+T / Ctrl+W | New tab / close tab |
| Ctrl+Tab | Next tab |
| Alt+Left / Alt+Right | Back / forward |
| Backspace or Alt+Up | Up one folder |
| Alt+P | Show or hide the preview pane |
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

The app ends up in `target\release\quiver.exe`. The installer script is in `installer\quiver.iss` and builds with [Inno Setup](https://jrsoftware.org/isinfo.php).

To publish a release, bump `version` in `Cargo.toml` and push to `main`. GitHub Actions builds the app and the installer, tags the commit and attaches both to a new release. Pushes that keep the same version only build and test.

## Uninstall

Remove Quiver from **Settings > Apps**. Settings are kept in your AppData folder under `Quiver`; delete that folder too if you want them gone.

## License

MIT
