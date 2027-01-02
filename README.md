# File Explorer in Rust

A file explorer for 64-bit Windows, written in Rust with [egui](https://github.com/emilk/egui). This is a personal project and is not affiliated with Microsoft.

The interface is available in English, Korean, Japanese, Simplified Chinese and Spanish.

## Download

1. Get `rust-file-explorer-…-x64.zip` from [Releases](https://github.com/kairyu1207/file-explorer-rust-based/releases/latest).
2. Extract it and run `rust-explorer.exe`. There is nothing to install.
3. Choose your language the first time it starts. You can change it later under **Language** in the toolbar.

The exe is not code-signed, so Windows may show a "Windows protected your PC" warning the first time. If you trust the file, choose **More info → Run anyway**. Otherwise, build it yourself as described below.

Tested only on Windows 11.

## Features

- **Tabs**: `Ctrl+T` to open, `Ctrl+W` to close, `Ctrl+Tab` to switch
- **Views**: change with `Ctrl+wheel` or `Ctrl+Shift+1` to `8`. Pictures and videos show thumbnails.
- **Whole-PC search**: find files by name on every local drive
- **Downloads by date**: the Downloads folder is split into Today, Yesterday, Last week and so on, newest first.
- **Preview and edit**: select a text or code file to open it beside the list, and save with `Ctrl+S`. Files over 1 MB show only their beginning and are read-only.
- **Markdown**: `.md` files are shown formatted, with a button to switch to the text for editing. Images are not shown.
- **Drag and drop**: move or copy files to other programs, folders and tabs
- **Archive extraction**: shows the extraction menu of your installed archive program, such as Bandizip or 7-Zip, when you right-click an archive

## Updates

Once a day, when it starts, the app asks GitHub for the latest release number and shows a button in the toolbar if there is a newer version. The button opens the download page; nothing is downloaded or installed automatically. GitHub sees the request like any visit to its website, including your IP address, and the app sends nothing about you or your files. It never connects on the very first start, and you can turn this off under **View → Check for updates daily**.

To update, replace the old files with the new ones. If this is your default explorer, also run `set-default.cmd` again.

## Use it as the default explorer

Run `set-default.cmd` to open folders, drives and `Win+E` with this explorer. It copies the exe to `%LOCALAPPDATA%\Programs\rust-explorer`, affects only the current user and needs no administrator rights. Run `undo-default.cmd` to go back.

"Show in folder" in other programs and the file open and save dialogs still use Windows.

## Uninstall

1. Close every window of the app.
2. Run `uninstall.cmd`. It restores the Windows default explorer and deletes `%LOCALAPPDATA%\Programs\rust-explorer` and `%APPDATA%\rust-explorer`.
3. Delete the extracted folder.

Do not just delete the files if this is your default explorer: folders would stop opening when you double-click them.

Your own files are not affected.

## Known limits

- It cannot show the Recycle Bin, Control Panel or the contents of archives.
- Opening an unresponsive network folder freezes the window for a while.
- Archive programs that register only with the new Windows 11 context menu do not show extraction items.

## Build

You need [Rust](https://rustup.rs) and the Visual Studio C++ build tools.

```powershell
cargo build --release
```

The exe is written to `target\release\explorer.exe`. `release.ps1` builds the release zip.

## License

[MIT](LICENSE). Licenses of the libraries are in `THIRD-PARTY-LICENSES.txt` in the release zip.
