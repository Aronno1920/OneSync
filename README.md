# OneSync

OneSync keeps two or more folders the same: local folders, network folders and removable drives. It shows what it would do before it changes anything, asks when something is unclear, and keeps old versions of replaced and deleted files. Its interface is available in English, German, Spanish and Bengali. It works like Allway Sync, but is an independent program written from scratch. OneSync is developed by bdSpark.

**Not included yet:** FTP, SFTP, WebDAV and cloud storage. The full list is in [docs/03-feature-parity.md](docs/03-feature-parity.md).

## Run it

You need 64-bit Windows 10, 11 or Server 2016 or later, with the *Microsoft Edge WebView2 Runtime*. Most computers already have it; the installer adds it if it is missing. So far, OneSync has only been tried on Windows Server 2022.

| | How | Where it goes |
|---|---|---|
| **Without installation** | Start `dist\OneSync\OneSync.exe`. The folder can be copied anywhere, but its files must stay together. | Nowhere else |
| **Installed** | Run `dist\OneSync_1.1.0_x64-setup.exe`. No administrator rights needed. | `%LOCALAPPDATA%\OneSync`, for the current user |

The files are not digitally signed, so Windows may show a warning on other computers: choose *More info*, then *Run anyway*.

Press **F1** in the program for the [user guide](docs/user-guide.html). Jobs and settings are stored in `%APPDATA%\OneSync`, or in a folder named `OneSyncData` next to the program if you create one.

**If Allway Sync works on the same folders:** do not run both at the same time, and add an exclusion filter for `_ONESYNC` in Allway Sync. OneSync ignores the `_SYNCAPP` folder by itself.

For scripts there is `onesync-cli.exe`:

```
onesync-cli --help
onesync-cli -s "My job"
```

## Build it

```powershell
powershell -ExecutionPolicy Bypass -File scripts\build-release.ps1
```

This builds the program and the installer into `dist`. The first build takes five to seven minutes.

All tools are in `.toolchain`, and nothing is installed on the computer. To work in a console, load them for that window only with `. .\scripts\env.ps1`. If you delete `.toolchain` to save space (2.8 GB), set it up again before the next build:

1. Run `. .\scripts\env.ps1`, so that everything goes into `.toolchain`.
2. Download [rustup-init.exe](https://rustup.rs) for Windows x64 and run `.\rustup-init.exe -y --no-modify-path --default-host x86_64-pc-windows-gnu`.
3. Download GCC for Win64 (UCRT, POSIX threads, SEH) from [winlibs.com](https://winlibs.com) and unpack it so that `.toolchain\mingw\mingw64\bin\gcc.exe` exists.
4. In `.toolchain\mingw\mingw64\x86_64-w64-mingw32\lib`, rename `default-manifest.o` to `default-manifest.o.off`. Otherwise the program gets two manifests.
5. Run `cargo install tauri-cli --locked`.

Version 1.1.0 was built with Rust 1.101.0, GCC 16.2.0 and tauri-cli 2.13.1. The Microsoft C++ tools should work instead of GCC, but have not been tried.

## Translate it

All texts are in `locales`, one file for each language. To correct a translation, edit its file and build again. To add a language, copy `en.json` to a file named after the language, such as `fr.json`, and translate it; it then appears in the options by itself. The details and the test that finds missing texts are in section 9 of the [architecture document](docs/02-architecture-and-roadmap.md). The German, Spanish and Bengali texts have not been reviewed by native speakers yet.

## Test it

```powershell
cargo test --workspace                                              # engine only, 40 seconds
powershell -ExecutionPolicy Bypass -File tests\run-all.ps1 -Full    # everything, about 20 minutes
powershell -ExecutionPolicy Bypass -File tests\release.ps1          # the finished files in dist, 1 minute
```

The second command also needs [Node.js](https://nodejs.org) 22 or later and 20 GB of free space. It operates the real window, kills the program in the middle of its work, and tests scheduled tasks, a file of 5 GB and 100,000 files. It uses its own copy of the program. The third command installs and uninstalls the finished program, unless OneSync is already in use on the computer. Its window appears several times, so do not use the computer meanwhile, but keep Remote Desktop connected: some checks need a screen. With `-From` and the installer of an older version, it tests the update as well. All of them work in temporary folders or in `target\tests`. Results of the last run: [docs/04-test-report.md](docs/04-test-report.md).

## Folders

| Folder | Contents |
|---|---|
| `crates/onesync-core` | The engine: comparing, deciding, copying, history. No user interface |
| `crates/onesync-app` | The desktop program |
| `crates/onesync-cli` | The program for scripts |
| `ui` | The interface: plain HTML, CSS and JavaScript, built into the program |
| `locales` | All texts of the program, one file for each language |
| `tests` | Tests of the finished programs |
| `docs` | [Analysis of Allway Sync](docs/01-allway-sync-analysis.md), [architecture and roadmap](docs/02-architecture-and-roadmap.md), [feature parity](docs/03-feature-parity.md), [test report](docs/04-test-report.md), user guide |
| `scripts` | Build scripts |
| `dist`, `target`, `.toolchain` | Finished files, temporary build files, build tools |
