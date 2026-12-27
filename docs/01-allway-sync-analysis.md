# Allway Sync 22.0.1: product analysis

This is the reference that OneSync is specified against.

## Sources and confidence

| Ref | Source | Used for |
|---|---|---|
| M | Vendor manual `syncapp.chm` shipped with the installed copy (33 pages, 51 screenshots, dated 2021) | Workflows, filter semantics, CLI, service, algorithm description |
| S | English UI string table `en.xlf` shipped with the installed copy (1,144 strings, dated Dec 2022) | Every option, menu, status, error and storage type in the current version |
| W | Public web pages | Product status only |

The vendor website could not be read from this machine (TLS certificate error), so its online FAQ is not covered.
The installed copy was **not** driven interactively: it is running with live jobs on a production server.
Its program scripts, artwork and binaries were not read or reused. OneSync is an independent implementation based on documented behaviour.

Points that the sources leave open are listed under [Uncertain behaviour](#uncertain-behaviour).

**Product status (W):** 22.0.1 (31 Dec 2022) is the last release. The product was acquired by Siber Systems (GoodSync) and development has ended.

## 1. User interface

### 1.1 Main window (M, S)

- Menu bar, optional toolbar (hidden, small or large icons; customizable), optional logo banner.
- Jobs shown as a sidebar with groups (default group "All jobs") in the current version, and as tabs in the older skin. Each has a status icon.
- Folder panels: path box, folder type selector, *Configure*, *Browse*, open in Explorer, bytes to be copied in and deleted.
- A direction arrow between the panels opens the direction chooser: all-way, or one-way from a chosen source, with *Propagate deletions* and *Propagate modifications*.
- Results area with collections, footer with progress, transfer rate and time left, and a collapsible log window.
- *Analyze*, *Synchronize*, *Stop/Clear* and *Pause* controls.

### 1.2 Result collections (M, S)

| Collection | Contents |
|---|---|
| Important messages | Need a decision before synchronization can continue |
| Information messages | Items repeated by the error-handling settings |
| Questionable / Conflicts | Modified in more than one folder since the last sync |
| New, Changed, Deleted, Unchanged | By change since the last sync |
| Excluded | Removed by filters or by error handling |
| Overridden | Direction changed by the user |
| All | Everything |
| Results | Output of *Find* |

Each row shows name, size and time per folder with a direction control in the middle. Hovering turns the arrow into a switch: from left, from right, do nothing, delete everywhere.

- Selection: Ctrl+click, Shift+drag, select all, deselect all, invert. A selection is shared across collections.
- Group actions: do not sync, delete from all sides, sync from folder X.
- Context menu: never synchronize this file / this extension / this folder, go to file, sort, find.
- Sort by name, size, time or direction. Paged lists with configurable page size.

### 1.3 Menus (M, S)

- **File:** Analyze All, Synchronize All, Stop All, Pause All / Resume All, Analyze Group, Synchronize Group, Export and Import (application, profile, job), Minimize to notification area, Exit
- **Edit:** Cut, Copy, Paste, Select All, Deselect All, Invert, Apply to selected, Find
- **View:** Options, Show logo, Show log window, Show log file, Toolbar, Skin, Refresh
- **Job:** Analyze, Synchronize, Stop, Source folder, Old version archive, Propagate deletions, Propagate modifications, Advanced (add or remove sync folder), Rename, Properties, Add, Delete, Clone
- **Language**, and **Help:** topics, FAQ, version check, homepage, support, usage statistics, Pro activation, About

### 1.4 Hot keys (M)

Ctrl+O options, Ctrl+M minimize to tray, Ctrl+A analyze, Ctrl+S synchronize, Ctrl+C stop, Ctrl+N add job, Ctrl+D remove job, Ctrl+R rename, Ctrl+F find, F5 refresh, F1 help.

### 1.5 Options window (M, S)

A tree on the left, a page on the right, and OK / Cancel / Apply / Set Default.

- **Application:** language, update check, start in tray at logon, Explorer context menu, default browser
- **User interface:** skin, toolbar, success and failure notifications, show root folder in path, collapse path, memorize window position, items per page, logo
- **Event log:** show window, items in window, save to file, max size in MB, conciseness (verbose, brief, warnings and errors, errors only)
- **General custom actions:** before, after, on error
- **Default profile:** reorder jobs, manage groups
- **Per job:** synchronization rules, automatic synchronization, filters, file versioning policy, error handling, custom actions

Settings that belong together stand in a frame with its title in the border, some with a grey line below the title that says what they are for. A checkbox stands in front of its name with the explanation below it. A field that depends on a checkbox is grey while the checkbox is off.

OneSync keeps this division into settings of the program and settings of a job, and uses such frames on every page. Two things are arranged differently: language, start and notifications have groups of their own instead of being spread over *Application* and *User interface*, and the two kinds of filters are tabs of one page. The structure is described in section 7 of the [architecture document](02-architecture-and-roadmap.md).

### 1.6 Languages (S)

The installed copy comes with 44 string tables, one for each language. The language is chosen in the options or in the *Language* menu.

## 2. Synchronization

### 2.1 Algorithm (M)

- Two phases. *Analysis* changes nothing and produces an editable plan. *Synchronization* executes it.
- True n-way sync. A job can hold more than two folders.
- State from the last sync is stored in a database, so deletions can be told apart from new files.
- The newest version is derived from attributes, size and time together. When uncertain, the user is asked.
- Interrupted runs must not damage data.
- Diverged file contents are never merged.
- No rename detection is described anywhere; a rename appears as a delete plus a new file.

### 2.2 Modes and rules (M, S)

- All-way, or one-way from a source folder. In one-way mode *Propagate deletions* is off by default.
- One-way never deletes files that were never synchronized ("perform complete synchronization at least once").
- Warning when the one-way destination holds newer data.
- Ignore exactly one hour of time difference (daylight saving).
- Copy NTFS security attributes (optional).
- Copy locked files through Volume Shadow Copy (optional, local NTFS, elevated).

### 2.3 Path variables (M)

`<date>` `<time>` `<datetime>` `<day>` `<month>` `<year>`, environment variables such as `%WINDIR%`, and `<my documents>` `<my music>` `<my video>` `<my pictures>` `<desktop>` plus `<all ...>` variants.

Formats: date `2011-12-27`, time `11-41`, datetime `2011-12-27 11-41`.

### 2.4 Filters (M, S)

Included if the item matches at least one inclusion filter (or none exist) and no exclusion filter. Contents of a folder that is not synchronized are not considered.

- Patterns are relative to the root. A leading `\` anchors to the root; otherwise the pattern matches at any depth. `*` does not cross `\`.
- Applies to: files and folders, files only, folders only, files in subfolders.
- Advanced criteria: status (new, changed, deleted), attributes (read-only, archive, hidden, system, compressed, encrypted: any, set, unset), modified during last / after / before, size at least / not more than.
- Copy and paste of one filter or of a whole list between jobs.

The manual's table of matching and non-matching examples is used verbatim as OneSync's filter test cases.

### 2.5 Versioning (M, S)

Set separately for deleted and for modified files: remove permanently, Recycle Bin (local disks only), hidden `_SYNCAPP\Versioning` folder in the root, or a user-defined folder.
Retention: never delete, keep N synchronizations, keep N days.

### 2.6 Warnings and errors (M, S)

Each class has separate settings for manual and automatic mode. Defaults as shown in the manual:

| Class | Choices | Manual | Automatic |
|---|---|---|---|
| Questionable file | Stop, Alert, Ignore, Exclude | Alert | Ignore |
| File deletion | same | Ignore | Ignore |
| Substantial difference (over 50%) | same | Alert | Ignore |
| Other warnings | same | Alert | Ignore |
| Device not found | Stop, Alert, Skip, Auto Retry | Skip | Auto Retry |
| Network errors | same | Alert | Auto Retry |
| Access denied | same | Alert | Auto Retry |
| Other errors | same | Alert | Auto Retry |

Retry: 1, 2, 3, 5, 10, 50, 100 or unlimited attempts (default 3) with a delay (default 60 s).

Multi-client locks: off by default, check every 60 s, maximum 600 s.

### 2.7 Automation (M, S)

- Removable device connected
- Every period (1 minute to 1 month)
- File changes detected, with a quiet-time delay (immediately to 1 hour)
- Computer idle
- Application start, and before log off
- Windows Task Scheduler integration
- A Windows service with timer, drive and file events (N minutes/hours/days, daily, weekly, monthly)

Automatic jobs do not start while a manual session is in progress.

### 2.8 Custom actions (M, S)

Command lines before synchronization, after synchronization and on first error; general and per job.
Variables: `%ps%` profile, `%js%` job name, `%jn%` job ID, `%cts%` `%bts%` `%ets%` times, `%ipn%` `%icn%` items, `%bpn%` `%bcn%` `%mbpn%` `%mbcn%` `%gbpn%` `%gbcn%` volumes, `%ver%`, `%errs%`, and the directive `%wait%`.

### 2.9 Command line (M)

`-s [jobs]` synchronize, `-sg groups`, `-a [jobs]` analyze, `-setcur_job`, `-e` exit when done, `-es` exit only on success, `-m` minimized, `-lf` log folder, `-l` light mode, `-p` pause all, `-r` resume all. Jobs are named or given by ID, separated by commas.

## 3. Storage types (S)

Windows folder, network folder, removable drive (can bind to volume serial, size and label), single zip archive, FTP / FTPS (plain, implicit, explicit), SFTP (password or key), WebDAV, Amazon S3, S3-compatible, Azure Blob, Google Cloud Storage, Google Drive, OneDrive, Dropbox, Box, media devices (MTP/PTP).

Legacy or vendor-run: Amazon Cloud Drive, Allway Cloud, iKeepinCloud, MS ActiveSync, Sync Gateway.

Any folder can also store each file compressed, or compressed and encrypted (AES-256, or ZipCrypto for Explorer compatibility).

## 4. Other

- Usage statistics for 7 days, 30 days and since installation.
- Free edition limited by monthly volume; Pro removes the limit.
- Portable edition for USB drives.

## Uncertain behaviour

These are not settled by the sources. The OneSync choice is the more cautious reading.

| Question | OneSync behaviour |
|---|---|
| All-way with *Propagate deletions* off: is the deleted file restored? | Neither deleted nor restored; no action is planned |
| Are symbolic links and junctions followed? | Never followed; reported in the log and protected from deletion |
| Does `\My Pictures\Summer 2005` as an *inclusion* filter pull in the folder's contents? | Yes, the S text says "the entire content"; applies to anchored patterns without wildcards |
| Are alternate data streams copied? | Yes for local-to-local copies on Windows |
| What if a folder that was synchronized before is now missing? | Treated as "device not found", never as "everything was deleted" |
