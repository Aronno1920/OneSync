# OneSync

OneSync keeps two or more folders the same: local folders, network folders, removable drives, and folders on servers with SFTP, WebDAV or S3 or on another computer with OneSync. It shows what it would do before it changes anything, asks when something is unclear, and keeps old versions of replaced and deleted files. Its interface is available in 45 languages. It works like Allway Sync, but is an independent program written from scratch. OneSync is developed by bdSpark.

**Not included:** FTP, and cloud storage that needs a login of the provider, such as Google Drive, OneDrive, Dropbox and Azure. The full list is in [docs/03-feature-parity.md](docs/03-feature-parity.md).

## Run it

You need 64-bit Windows 10, 11 or Server 2016 or later, with the *Microsoft Edge WebView2 Runtime*. Most computers already have it; the installer adds it if it is missing. So far, OneSync has only been tried on Windows Server 2022.

| | How | Where it goes |
|---|---|---|
| **Without installation** | Start `dist\OneSync\OneSync.exe`. The folder can be copied anywhere, but its files must stay together. | Nowhere else, except for one entry in the registry about the free edition |
| **Installed** | Run `dist\OneSync_1.4.2_x64-setup.exe`. Windows asks for administrator rights. | `C:\Program Files\OneSync`, for all users of the computer, with an icon on the desktop and in the start menu |

**Updating:** run the new installer; jobs and settings are kept. Up to version 1.3.0, OneSync was installed for one user only, in `%LOCALAPPDATA%\OneSync`. The installer replaces such a copy if it belongs to the user whose administrator rights are used. If somebody else's password had to be entered for that, uninstall the old copy in the Windows settings yourself.

The files are not digitally signed, so Windows may show a warning on other computers: choose *More info*, then *Run anyway*.

Press **F1** in the program for the [user guide](docs/user-guide.html). Jobs and settings are stored in `%APPDATA%\OneSync`, or in a folder named `OneSyncData` next to the program if you create one.

**If Allway Sync works on the same folders:** do not run both at the same time, and add an exclusion filter for `_ONESYNC` in Allway Sync. OneSync ignores the `_SYNCAPP` folder by itself.

For scripts there is `onesync-cli.exe`:

```
onesync-cli --help
onesync-cli -s "My job"
onesync-cli --check "My job"                 # looks for damaged files, without changing anything
onesync-cli --copy "D:\Folder" "E:\Folder"   # copies once, without a job
onesync-cli --service install                # runs the jobs without anybody logged on
onesync-cli --serve "D:\Folder"              # offers a folder to OneSync on other computers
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

Version 1.4.2 was built with Rust 1.101.0, GCC 16.2.0 and tauri-cli 2.13.1. The Microsoft C++ tools should work instead of GCC, but have not been tried.

## Translate it

All texts are in `locales`, one file for each language. To correct a translation, edit its file and build again. To add a language, copy `en.json` to a file named after the language, such as `sq.json` for Albanian, and translate it; it then appears in the options by itself. A new text belongs in all files except `en-GB.json` and `de-AT.json`, which contain only what differs from English and German. The details and the test that finds missing texts are in section 9 of the [architecture document](docs/02-architecture-and-roadmap.md).

No translation has been reviewed by a native speaker yet. Have a language checked before you advertise it.

## Free edition and Pro

Without an activation key, OneSync works for 10 days from its first start on a computer. After that, it no longer runs jobs, neither by hand nor automatically nor with `onesync-cli`. Jobs, settings and all files stay as they are, and with an activation key everything goes on.

Customers find their Computer Hardware ID under *Help > Pro activation* and send it to you. This makes the activation key for it:

```powershell
powershell -ExecutionPolicy Bypass -File scripts\activation-key.ps1 6E6B15BE9194EA41
```

With `--this-computer` instead of the ID, it makes one for the computer that it runs on. The private key for this is in `%APPDATA%\OneSync-keys\private-key.txt` on the computer of the developer, not in this folder. **Keep a copy of it in a safe place, and give it to nobody.** Without it, no more activation keys can be made for the versions already delivered. Anybody who has it can make them. The program that makes the keys is kept in the same folder, so this also works without `.toolchain` and `target`.

There is also one general activation key, which works on every computer without its ID. It is not written down here. Better give customers a key for their own computer: a general key that becomes known cannot be blocked in versions already delivered. The details are in section 10 of the [architecture document](docs/02-architecture-and-roadmap.md).

## Test it

```powershell
cargo test --workspace                                              # engine only, 5 minutes
powershell -ExecutionPolicy Bypass -File tests\run-all.ps1 -Full    # everything, about 30 minutes
powershell -ExecutionPolicy Bypass -File tests\opening.ps1          # how the window opens, 5 minutes with the build
powershell -ExecutionPolicy Bypass -File tests\release.ps1          # the finished files in dist, 2 minutes
```

The second command also needs [Node.js](https://nodejs.org) 22 or later and 20 GB of free space. It operates the real window, kills the program in the middle of its work, and tests scheduled tasks, a file of 5 GB and 100,000 files. It uses its own copy of the program, and so does the third, which checks that the window opens maximized, whatever happened before. The fourth command installs and uninstalls the finished program, unless OneSync is already in use on the computer. Run it as administrator. With `-From` and the installer of an older version, it tests the update as well. In the last two, the window appears many times, so do not use the computer meanwhile, but keep Remote Desktop connected: some checks need a screen. Apart from that installation, all of them work in temporary folders or in `target\tests`. Results of the last run: [docs/04-test-report.md](docs/04-test-report.md).

## Measure it

```powershell
cargo run --release -p onesync-bench -- D:\One E:\Two
```

This compares the ways of copying files between two places, on Windows also with `robocopy`: one large file, many small ones, and continuing after an interruption. `--help` lists the options. What was measured so far, and which rules follow from it, is in [docs/05-transfer-engine.md](docs/05-transfer-engine.md).

## Folders

| Folder | Contents |
|---|---|
| `crates/onesync-core` | The engine: comparing, deciding, copying, history. No user interface |
| `crates/onesync-app` | The desktop program |
| `crates/onesync-cli` | The program for scripts |
| `crates/onesync-bench` | Measures ways of copying files |
| `crates/onesync-keys` | Makes activation keys. For the developer only |
| `ui` | The interface: plain HTML, CSS and JavaScript, built into the program. All colors, sizes and distances are in `tokens.css` |
| `locales` | All texts of the program, one file for each language |
| `tests` | Tests of the finished programs |
| `docs` | [Analysis of Allway Sync](docs/01-allway-sync-analysis.md), [architecture and roadmap](docs/02-architecture-and-roadmap.md), [feature parity](docs/03-feature-parity.md), [test report](docs/04-test-report.md), [transfer engine and measurements](docs/05-transfer-engine.md), user guide |
| `scripts` | Build scripts |
| `dist`, `target`, `.toolchain` | Finished files, temporary build files, build tools |
