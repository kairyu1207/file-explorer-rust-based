# File Explorer in Rust

A file explorer for 64-bit Windows, written in Rust with [egui](https://github.com/emilk/egui). This is a personal project and is not affiliated with Microsoft.

The interface is available in English, Korean, Japanese, Simplified Chinese and Spanish.

## Download

1. Get `rust-explorer-setup.exe` from [Releases](https://github.com/kairyu1207/file-explorer-rust-based/releases/latest) and run it.
2. Choose your language and follow the steps. It installs for the current user only and needs no administrator rights.
3. Start **Rust File Explorer** from the Start menu. You can change the language later under **Language** in the toolbar.

The installer is not code-signed, so Windows may show a "Windows protected your PC" warning. If you trust the file, choose **More info → Run anyway**. Otherwise, build it yourself as described below.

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

Once a day, when it starts, the app asks GitHub for the latest release number and shows a button in the toolbar if there is a newer version. Nothing is downloaded until you click the button. It then downloads the new installer from GitHub, compares it with the SHA-256 published there, closes the window, installs the new version and opens your tabs again. If the download fails, the button opens the download page instead.

GitHub sees these requests like any visit to its website, including your IP address, and the app sends nothing about you or your files. It never connects on the very first start, and you can turn the check off under **View → Check for updates daily**.

Versions before 0.6.0 only open the download page. Run the installer from there: it replaces a version that was set as the default explorer. Delete the folder you extracted the old version to.

## Use it as the default explorer

Select **Open folders, drives and Win+E with this program** in the installer. To change this later, run the installer again and select or clear it.

"Show in folder" in other programs and the file open and save dialogs still use Windows.

## Uninstall

Close every window of the app, then uninstall **Rust File Explorer** under **Settings → Apps → Installed apps**. This also restores the Windows default explorer and deletes the settings of the app.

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

The exe is written to `target\release\explorer.exe`. `release.ps1` builds the installer and needs [Inno Setup 6](https://jrsoftware.org/isinfo.php).

## License

[MIT](LICENSE). Licenses of the libraries are in `THIRD-PARTY-LICENSES.txt` in the installation folder.
