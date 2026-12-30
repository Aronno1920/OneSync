# OneSync: architecture, specification and roadmap

Requirements come from [01-allway-sync-analysis.md](01-allway-sync-analysis.md). Status per feature is in [03-feature-parity.md](03-feature-parity.md).

These requirements of the owner are as mandatory as synchronization itself, and are part of every milestone that adds something visible:

| Requirement | Section |
|---|---|
| Every setting belongs to a named group and has a title and an explanation | [7](#7-settings) |
| Every group is a frame with its title in the border and looks the same on all pages | [7](#7-settings) |
| Inclusion and exclusion filters are separate tabs with a documented order of precedence | [8](#8-filters) |
| Every text can be translated, and the language can be changed while the program runs | [9](#9-languages) |
| The program always opens maximized, and its layout fits every window size | [10](#10-window) |
| A small animated splash screen is shown until the window is ready | [10](#10-window) |
| bdSpark is named as the developer | [10](#10-window) |

## 1. History

OneSync replaces an earlier prototype (a Rust engine with gRPC and a C# WinForms interface), which was removed on 2026-12-27. The prototype was not reused because every sync deadlocked, and behind the deadlock were defects that would have overwritten source files and corrupted copies.

## 2. Technology choices

| Concern | Choice | Why |
|---|---|---|
| Engine | Rust library `onesync-core`, no GUI dependency | Memory safety, testable on its own |
| GUI | Tauri 2 with WebView2 | Large virtualized tables, theming and dense forms are easy in HTML. Works over Remote Desktop, where OpenGL-based toolkits such as egui's default renderer often fail |
| Front end | Plain JavaScript modules, no npm packages | No build step and no third-party script supply chain |
| Splash screen | GDI+, a part of Windows, in a thread of its own | Appears after about a quarter of a second. A page in WebView2 would need about as long as the window that it announces |
| Concurrency | OS threads and channels | File I/O is blocking on Windows anyway; pause and cancel stay simple. Only connections to servers run on Tokio, behind the same blocking interface |
| Checksums | BLAKE3 | Cryptographic, and faster than any disk here, so it can run along with every copy |
| SFTP | `russh` | SSH in Rust, no program of the system needed |
| WebDAV and S3 | `ureq` with `rustls` | HTTPS with blocking calls, which fits the threads |
| Direct transfer between two computers with OneSync | QUIC with `quinn` | Encrypted, many requests over one connection. Included because it was [measurably faster](05-transfer-engine.md#sftp-and-onesyncs-own-transfer) than SFTP |
| Encryption for all of them | `aws-lc-rs` | One library instead of several, with hardware acceleration |
| State | SQLite (bundled) | Atomic per-file updates give crash recovery |
| Settings | One JSON file, replaced atomically | Readable, diffable, exportable |
| Credentials | Windows DPAPI | Tied to the Windows account, no key to manage |
| Languages | One JSON file per language in `locales`, built into the programs | Used by the engine, both programs and the interface alike; translating needs no programming |
| Plural forms | `intl_pluralrules`, and `Intl.PluralRules` in the interface | The same Unicode rules for every language |
| Change monitoring | `notify` (ReadDirectoryChangesW), and comparing with the records where reports can be missing | Standard, supports Linux and macOS too |

Alternatives rejected: egui and Iced (table and form work, and GPU needs over RDP); keeping WinForms with gRPC (two runtimes, two processes and a network port for a local app).

## 3. Structure

```
crates/onesync-core    engine library
  model       settings, jobs, filters, policies
  config      load, save, import, export
  i18n        languages and texts
  secret      credential protection
  activation  ID of the computer and activation keys of OneSync Pro
  edition     the ten days of the free edition
  vars        path variables and custom action variables
  filter      pattern matching and filter evaluation
  storage/    Storage trait and providers: local, SFTP, WebDAV, S3, OneSync on another computer
  transfer/   how contents get from one place to another, see 05-transfer-engine.md
    select      chooses the way for each file (no I/O)
    facts       what is known about disks, shares and this computer
    adaptive    number of files at the same time, by measuring
    parts       one file in parts, with a checksum for each
    checkpoint  continuing after an interruption
    sum         checksums that are remembered, and of what a storage really has
    limit       speed limit
    native/     functions of Windows and Unix
  direct/     direct transfer between two computers with OneSync: protocol and server
  scan        directory enumeration
  plan        change detection and decisions (pure logic)
  exec        safe file operations
  check       reads files that count as the same and compares their contents
  versioning  old versions and retention
  actions     commands before, after and on error
  locks       one synchronization per folder and per job at a time
  queue       which jobs run at the same time
  shadow      files that other programs have locked, from a shadow copy of their volume
  db          sync state and statistics
  log         event log in memory and in a database of its own
  session     one job's run: analyze, review, synchronize
  schedule    triggers by the clock and by events
  watch/      the trigger *When files change*
  background  one program starts the jobs, windows show and control what it does
  service     set up, start, stop, remove and be the Windows service
  engine      all jobs, event stream
  once        copies without a saved job, for the command line
  cli         command line syntax, shared by both programs
crates/onesync-app     desktop shell: splash screen, window, tray, Explorer menu, Task Scheduler
crates/onesync-cli     the same engine without a window
crates/onesync-bench   measures ways of transferring files, not delivered
crates/onesync-keys    makes activation keys, not delivered
ui/                    front end
locales/               all texts, one file per language
tests/                 tests of the finished programs, through their real windows and files
```

Dependencies point downward only. `plan` performs no I/O, so every decision can be tested in memory.

## 4. Data safety rules

These are requirements, each covered by a test. [04-test-report.md](04-test-report.md) names the test for every rule.

1. Analysis never modifies any folder.
2. A file is written to a temporary name in the destination folder, then renamed over the target. A failed or cancelled copy leaves the old file intact.
3. Source and destination are checked again immediately before each operation. If either changed since analysis, the item is skipped with an error.
4. If the source changes while it is being copied, the copy is discarded.
5. A root that was synchronized before and is now missing is an error, never a mass deletion.
6. A folder that cannot be read protects everything beneath it from deletion.
7. Folders are only removed when empty. There is no recursive delete outside the versions folder.
8. Modified on one side and deleted on the other: the modified file wins.
9. State is saved per file as soon as its operation succeeds, so an interrupted run resumes correctly.
10. If moving to the Recycle Bin is not possible, the file goes to the versions folder instead of being deleted.
11. Overlapping roots (one inside another) are rejected, also if they are reached through links or short names, or do not exist yet. The only exception is a one-way job without deletions for a single file at the top of its source, because one file cannot contain itself.
12. *Mass deletion* is an additional warning class: more than half of the known files would be deleted, or a root became empty. Default: Alert in manual mode, Stop in automatic mode.
13. "Copy from this folder" never becomes a deletion. If the chosen folder does not have the file, the choice is refused.
14. Temporary files carry the mark of the computer and job that wrote them. The next synchronization of that job removes its own leftovers at once, unless a transfer can be continued with them, and those of others only after a day, because another computer could still be writing them.
15. Old versions that go to a different folder get their final name only when they are complete. The original is removed or replaced after that.
16. A copy gets its final name only after its contents are really stored. With *Verify every copied file*, which is on for new jobs, it is read back before that and its BLAKE3 checksum is compared. Reading back goes past the file cache, because the cache would only show what was meant to be written.
17. An interrupted transfer is continued only if the original is the same version, and the unfinished file is still there and long enough. A checkpoint lists only parts that had reached the disk before. If anything is in doubt, the file is copied from the beginning.
18. Connections to servers are encrypted. `http://` is accepted only for this computer. An SSH server must show the key that the user has confirmed; a different one is an error, not a question.
19. A folder that is offered to other computers can only be used with the access code. Nothing outside it can be reached, not even through links, and with `--read-only` nothing can be changed.
20. Checking files never modifies any folder and never proposes a direction. When the contents differ, only the user decides which version is right.
21. From a shadow copy, a file is taken only if it is the version that was analyzed. A locked file that was created within the last hour is left alone, because it is probably still being written.

## 5. Change detection and decisions

The database holds, per job, root and path: kind, size, modification time and version tag, **as seen on that root** after the last sync. Each side is compared only with its own record, so clocks never need to agree and storage that cannot preserve times still works.

| Side state | Meaning |
|---|---|
| Unchanged | Present and same as the record |
| Modified | Present and different |
| New | Present, no record |
| Deleted | Record exists, item absent |
| Absent | No record, item absent |

**All-way**

| Situation | Decision |
|---|---|
| All sides equal | Nothing; record it |
| One version changed or new | Copy it to the others |
| Several different changes | Questionable; newest proposed. Nothing proposed if it is not at least 2 seconds newer than the others |
| Changed on one side, deleted on another | Questionable; changed version proposed |
| Only deletions, rest unchanged | Delete everywhere if *Propagate deletions*, otherwise nothing |
| File on one side, folder on another | Questionable; nothing proposed |

**One-way from source S**

| Situation | Decision |
|---|---|
| On S, missing on target | Copy |
| On S, target differs | Overwrite if *Propagate modifications*; warn if the target is newer |
| Deleted on S, target unchanged | Delete if *Propagate deletions* |
| Deleted on S, target modified | Questionable; nothing proposed |
| Never on S | Nothing |

First sync: files are equal if size matches and times are within 2 seconds. If a storage type cannot keep modification times, contents are compared instead.

**States of a job**

| State | Meaning | Followed by |
|---|---|---|
| Idle | No results | Analyzing |
| Queued | Another job uses the same folder, or as many jobs as possible are running | Analyzing or Synchronizing, as soon as it is the turn of this job |
| Analyzing | Folders are being compared | Analyzed if only the analysis was requested, Waiting if there are questions, otherwise Synchronizing |
| Analyzed | Results are ready for review | Synchronizing with exactly these results, or Analyzing again. Automatic runs always analyze again. Triggers by the clock wait for 15 minutes after the last look at the results |
| Waiting | Synchronization was requested and goes on by itself once every question is answered | Synchronizing |
| Synchronizing | Files are being copied and deleted | Finished, even if single files failed |
| Checking | The files that count as the same are being read | Analyzed, so that the user can look at what was found. Without a window Finished |
| Finished | Done, with a summary | Analyzing |
| Failed | An error ended the run | Analyzing |

*Stop* leads from every active state back to Idle.

**Several jobs**

Every job runs on threads of its own, with its own state, progress, messages and way to stop it. Jobs that have nothing to do with each other all run at the same time, also on the same disk (`queue.rs`). Before its first command and before it reads anything, a job tells what it needs. It has to wait only for one of these reasons:

- **The same folder:** another job uses the same folder, or one inside or above it, and one of the two changes something there. Otherwise each would take the half-finished work of the other for changes. Two jobs with the same source run at once, because both only read it. Jobs that share a folder keep the order in which they were started, so that a job can pass on what another one brings. Paths are compared after links, short names and drive letters are resolved; a server that is reached under two names counts as two.
- **The limit:** as many jobs are running as *Options > Transfers > Jobs at the same time* allows. *Automatic* means one per logical processor, but at least 4 and at most 16. As long as less than 256 MB of memory are free, no job is started next to another one.
- **Another account on the same file server:** Windows has only one account at a time for all shares of a server, and refuses a second one with error 1219.
- **The same disk,** only if *Jobs on the same disk take turns* is on. It is off by default. It helps with a single hard disk, which would keep jumping between the jobs. The same local disk counts, whatever the drive letter, or the same file server (SMB). Up to version 1.4.0 this was the default, so of two jobs that were started by changes, one always waited for the other.

**Logging on to a file server** (`connect_share` in `storage/local.rs`). Error 1219 also comes if nobody needs the other connection any more, for example one that was made in the Explorer or with the account that was entered before. OneSync then closes the connections to this server and logs on again. It closes nothing if one of them has a drive letter or open files, or if a running job uses it, and the message names the connection that is in the way. Windows does not refuse to close a connection with open files, not even without force, so the number of open files is looked at first. The computer name and the address of a server count as two servers for Windows, which makes two accounts possible.

A job gets everything that it needs at once, or it waits without holding anything. Therefore jobs cannot wait for each other in a circle. What else applies:

- **The same job never runs twice at once.** What changes during a run is collected by `watch`, and compared with the new records when the run has ended. Only a real difference leads to one more run, however many files have changed.
- **A job that does nothing** gives up its place and its disks: one that is paused, or waits for an answer, a retry or other computers while no file is being copied. When it goes on, it does not get in line again, so for a while there may be one more than the limit. Its folders remain its own, except during the questions before a synchronization, when nothing has been changed yet.
- **A job that fails,** even because of an error in the program, ends alone.
- **Shown** as *Waiting for its turn*, with the reason, also in the log. The time in line is not part of the duration in the history. The list shows progress and speed of all jobs that are running, and each can be stopped there.
- **What they still share:** the speed limit, which is meant for all together, and the database. Records are written in groups of some milliseconds, and everything about a job is read through a connection of its own.
- **One program only:** a scheduled task, a second OneSync, or a job started by hand while the service runs does not know about the jobs of the other program. The locks per job apply between them, and every file is compared with the analysis before it is changed, but they do not wait for the folders of each other.

**Checking files**

Comparing size and time does not notice when a disk damages a file, or when somebody changes it and sets the old time again. *Check files* (`Goal::Check`, `check.rs`) finds that.

- **What is read:** after an analysis, all files that count as the same in every folder, completely and past the file cache. OneSync on another computer calculates the checksums itself; other servers have to send the files. Excluded files, and those that are waiting to be copied, are not read.
- **Which side is damaged:** the database keeps the checksum of every file from the time when it was copied or last checked. A checksum counts only as long as the records that it belongs to are the same. Without one, the majority decides if there are three folders or more. Otherwise the report says that the contents differ and that nothing shows which version is right. A file that the disk cannot read any more counts as damaged; one that is locked, or on a server that does not answer, as not checked.
- **What happens then:** nothing by itself. The files are in the list under *Conflicts* without a direction, and the user chooses one after looking at the versions. An automatic repair would be wrong for programs that change files on purpose without a new time, such as encrypted containers, and could replace the last good version.
- **Repairing** never takes over parts of the damaged version, although a changed large file on a server is usually sent in parts. The checksums of its parts are forgotten as soon as damage is found.
- **When:** by hand from the *Job* menu, or with `onesync-cli --check` in a scheduled task. There is no trigger of its own yet. The exit code is 1 if something was found, and the custom action for errors runs.

**Copies without a job**

`onesync-cli --copy <from> <to>` copies everything in a folder, or one file, into another folder. It is a one-way job that exists only in memory (`once.rs`), so everything that protects saved jobs protects it too: temporary names, verification, old versions, and the queue.

- **Nothing is deleted** at the destination. Files that are different there are replaced, also if they are newer, as with other copy programs. The replaced version is kept as an old version, and the log names the newer ones.
- **The same command continues** what was interrupted, because the ID of the job is made from both paths. Unfinished parts of large files are used again.
- **No records:** files are always compared by size and time. A destination that has been deleted meanwhile is therefore simply made again, while a saved job reports it as missing. Afterwards nothing of the job is left except its entry in the history.
- **Settings:** those for transfers and the general commands apply. Failed files are tried again after 5 seconds, up to three times.
- Only for paths of this computer and its network. Folders on other servers need a saved job, because they need an account.

**Files in use**

If another program has locked a file, OneSync reads it from a shadow copy of its volume (`shadow.rs`), which shows everything as it was at one moment.

- **When:** as soon as the first locked file turns up. There is at most one shadow copy per volume and run, and a run without locked files makes none.
- **Rights:** Windows makes shadow copies only for administrators. OneSync does not ask for more rights than it was started with. Without them, the log says so once per run, and everything follows the settings under *Warnings and errors* as before.
- **It does not stay behind:** it belongs to the connection to the Volume Shadow Copy service (context `VSS_CTX_FILE_SHARE_BACKUP`) and disappears at the end of the run. If OneSync is killed, Windows keeps it until the computer starts again; that was tried. Therefore a file in the folder `locks` names every shadow copy before it exists, and the program keeps this file locked. The next start removes the shadow copies whose program is gone, and no others.
- **What the copy is worth:** the file is in the state that a power failure at that moment would have left. Databases and mail programs can deal with that. Other programs are not asked to prepare for it.
- **Later changes:** as long as a program keeps a file open, Windows shows its old size and time in listings. OneSync therefore remembers these files and asks for each of them at the next analysis. A file that was closed when it was last copied, and has been open ever since, is noticed only once it is closed.
- **Not when files change:** a run that was started by a change waits until the file is closed, as described below. Otherwise a large database would be copied again after every change. A job that should copy such files needs a set time or an interval as well.
- **Side effect:** Windows limits the space for shadow copies of a volume. If it is used up, Windows removes the oldest ones, which can be those of *Previous versions*. *Options > Transfers* switches shadow copies off.
- Not for files on network shares, and not for *Check files*, which reports locked files as not checked.

**When files change**

Implemented in `watch/`. Every job with this trigger has a guard with a thread of its own, so a server that does not answer holds up only its own job. The folders that exist are watched with everything in them, in one-way mode only the source.

1. **Collect.** The operating system reports paths. Reports about OneSync's own files are dropped.
2. **Wait.** The job goes on when nothing has changed for the chosen time: a short pause for *immediately* (2 seconds unless changed), otherwise the chosen minutes. If the changes never pause, it goes on after five times that time, but not before 30 seconds.
3. **Judge.** Each path is compared with its record of the last synchronization. Only a real difference counts. Temporary files that are gone again, excluded files, and reports caused by synchronizing itself do not start anything.
4. **Start.** The analysis sees everything that has happened until then. What changes during the run is collected for the next one. A job never runs twice at the same time.

| Situation | Reaction |
|---|---|
| The job has never been synchronized | Nothing until the first change. The run after it synchronizes everything |
| The results of an analysis are on the screen | Start. The analysis is made again |
| Somebody has changed directions in these results and not synchronized yet | Wait for up to 15 minutes, and say so in the log. Another analysis would discard these choices |
| Automatic synchronization is paused | Wait, and say so in the log |
| A program is still writing a file | The file is left out and follows when it is closed, or has not been written for a minute. Everything else is synchronized |
| A file is locked, or changes while it is copied | It is skipped, named in the log and tried again after 5 seconds, then in growing intervals up to an hour |
| Another folder has never been synchronized and does not exist | Start; synchronization creates it |
| Another folder was synchronized before and is missing, or the source is missing | Wait, and say so once in the log |
| The run fails because of a connection, a full disk or missing rights | Again after 5, 10 and 20 minutes |
| The watched folder was deleted, renamed or replaced | Noticed within 3 seconds (servers: 15), then watched again |

**When reports can be missing.** Windows drops them if too many come at once, and nobody receives any while a drive is unplugged, the computer sleeps or OneSync is not running. In all these cases, and also every hour (*Also look for unnoticed changes*), the folders are quietly compared with the records. This reads only folder listings and starts the job only if something is different. It is a safety net: the reports remain the way changes are noticed. Folders that cannot report changes at all (SFTP, WebDAV, S3, OneSync on another computer, paths that contain the date) depend on it, which the log says once.

**Why jobs did not start in version 1.1.0.** An automatic start was refused for 15 minutes after an analysis or any look at its results, so that the list would not change under somebody's eyes. This also applied to *When files change*. The refusal was not logged, and the job looked as if nothing had been noticed. Whoever set up a job, pressed *Analyze* and then changed a file to try it out was always in these 15 minutes. The other defects that were found on the way are listed in the [test report](04-test-report.md#defects-found-and-fixed).

**Work in the background**

The Windows service and `onesync-cli --daemon` do the same work (`background.rs`). Only one program at a time does it for one folder of settings; a second one ends with a message. Windows with the same settings leave all automatic starts to it, except those *When OneSync is closed*, and take over within a second when it ends.

The programs share only the folder of the settings:

| What | How | Why |
|---|---|---|
| Who works in the background; whether a window is open, pauses all jobs, or shows a plan that nobody has decided on yet | Locked files in the folder `locks` | The system releases them even if a program is killed |
| What the jobs are doing | Table `live`, written only when something changes, every half second at most | The window reads it once per second. It counts only while the lock is held |
| Stop, pause, resume, lend a shadow copy | Table `requests`, looked at every half second | |
| Log lines | Column `background` in the log | The window adds the lines of the other program to its own |
| Settings | `settings.json` is read again when it has changed | |

- **The window stays in charge:** it can stop and pause these jobs. If it is closed, paused jobs go on, because nobody could resume them otherwise. A plan under review holds back automatic starts there as it does in the window.
- **A job runs in one program at a time.** While it runs elsewhere, starting, changing or deleting it is refused.
- **Shadow copies:** the service has the rights of an administrator if its account is one, so it lends shadow copies to windows that were started without these rights. A window holds a lock as long as it needs one.

**Windows service**

`service.rs` sets it up with the functions of Windows, `onesync-cli --service run` is the service.

- **Account:** the one of the user, so that settings, passwords, activation and the access to other computers are the same. Windows wants its password for that. OneSync checks it, passes it on and does not store it. The account receives the right *Log on as a service* and keeps it when the service is removed, because other services may need it too.
- **Start:** automatic (delayed), so that logging on does not take longer. If it fails, Windows starts it again after 1, 5 and 30 minutes.
- **Rights:** only setting up and controlling it needs an administrator. The window starts `onesync-cli --service` for that and never runs with these rights itself.
- **One per computer.** Another copy of OneSync does not touch it, unless the program of the service is gone.
- **When the computer is idle:** the service looks at everybody who is logged on. If nobody is, the computer counts as idle. Windows does not tell when somebody last used the screen and keyboard of the computer itself, so whoever is logged on there counts as busy until the computer is locked.
- **Network drives:** drive letters of network drives exist only for people who are logged on, so OneSync uses the share that the letter stands for (`HKCU\Network`).
- **Installer:** stops the service before it replaces files and starts it afterwards. Uninstalling removes it, but not if the installer of a newer version uninstalls the old one first.

## 6. Storage design

SQLite tables:

| Table | Contents |
|---|---|
| `state(job, key, root, rel, folder, size, mtime, tag, version)` | One row per item and root. `key` is the path used for comparing, `rel` the real spelling. Roots with the same `version` hold the same contents |
| `roots(job, root, identity)` | The place that the records of a root belong to |
| `partial(job, root, key, temp, token, source, size, part, hashes)` | Checkpoints: which parts of an unfinished file have arrived |
| `parts(job, root, key, size, mtime, tag, part, hashes)` | Checksums of the parts of large files on servers, so that next time only changed parts are sent |
| `sums(job, key, version, part, hash)` | Checksum of a file when it was copied or last checked, for the rows of `state` with this version. `part` is 0 for one of the whole file, otherwise it is made of the checksums of parts of this size |
| `open_files(job, key, root)` | Files that were read from a shadow copy. The analysis asks for their size and time one by one |
| `runs(job, started, finished, automatic, success, summary, checked, ...)` | History and statistics. `checked` marks runs that only checked files; they do not count as synchronizations |
| `live(job, status)`, `requests(id, what, about, lock, answer)` | What the program in the background is doing, and what windows want from it. Empty when it has ended |

The event log has a database of its own, `onesync-log.db`, so that it never holds up the records: `log(id, time, level, text, background)` with one row per message and the time in Unix milliseconds. `background` marks what the program in the background has written. A thread of its own writes the messages in groups, 100 ms after the first one at the latest. If the database cannot be written, the window says so once, jobs go on, and the messages wait for the next attempt. By decision of the owner, there is no limit for its size and no text file. *Open event log* writes all messages into a temporary text file and opens that. `-lf` puts the database into another folder.

If a root points to a different place than its records, they are ignored, which turns the next run into a first sync without deletions. They are removed only when a synchronization starts, so correcting a mistyped path before that brings them back.

Settings live in `%APPDATA%\OneSync\settings.json`; a `--data-dir` switch or a `OneSyncData` folder next to the program (portable mode) overrides this.

## 7. Settings

The options have a list of pages on the left: six for the program, then six for the job that is selected above them. Every page has a title, a sentence about its purpose, and framed groups. The window takes four fifths of the height that the main window has for it, and people can move it by its title.

| Page | Groups |
|---|---|
| General | Language and localization; Application startup; Windows service; Program; Notifications for automatic jobs |
| User interface | Theme; List of results |
| Event log | Where messages go; Detail |
| Transfers | Speed limit; How files are copied; Several jobs; Locked files; Special cases |
| General actions | Commands; Variables |
| Jobs and groups | Order of jobs; Groups |
| Synchronization rules | Direction; What is passed on; Comparing; Copying |
| Automatic synchronization | When something happens (with the pause before an immediate start and the interval for unnoticed changes); At set times; Together with OneSync; Windows Task Scheduler |
| Filters | Rules, with a tab for the inclusion filter and one for the exclusion filter; Check a path; How the rules work together |
| Old versions | When a file is deleted; When a file is replaced by a newer version |
| Warnings and errors | Warnings; Errors; What the choices mean; Automatic retry; Several computers |
| Custom actions | Which commands apply; Commands; Variables |

The settings of a folder (Place, Removable drive, Server, Storage or Other computer; Network share, Account or Key of the server; Connection) and the conditions of a filter rule have windows of their own, which are built in the same way.

**Groups.** A group is a `<fieldset>` with its title as `<legend>`, so the title sits in the top border at the left. If a group holds several settings, a line below the title says what they have in common. One function (`group` in `ui/js/options.js`) and one set of rules in `ui/style.css` draw all of them. Frames are not nested. Within a group:

- A checkbox stands in front of its title. Other controls are to the right of it, or below if they need the width.
- Settings that depend on a checkbox are indented below it and grey while it is off.
- A few choices that need an explanation are radio buttons. Longer lists are dropdowns.

**Rules for every setting,** which `tests/window/3-options.mjs` checks on all pages:

- It is in a group. The title says what it does, and the explanation below it says what that means or when to use it. No two explanations are the same.
- All settings are built by the same function (`setting` in `ui/js/options.js`), which takes the key of the title and looks up the explanation under the same key with `.about`. Layout and spacing are therefore the same everywhere, and a setting without an explanation is noticed by `tests/texts.mjs`.
- Screen readers get the explanation together with the control.
- Where the choices of a list need an explanation too, it is on the same page.

## 8. Filters

A job has two lists, the inclusion filter and the exclusion filter. A rule consists of a pattern, the kind of item it applies to, and optional conditions (kind of change, time, size, attributes).

**Patterns.** `*` stands for any characters and `?` for one, both within one name. Upper and lower case do not matter.

| Pattern | Matches |
|---|---|
| `thumbs.db`, `node_modules` | This name in every folder |
| `*.tmp` | An extension |
| `\Projects\Old` | This path, counted from the top of the synchronized folder |
| `\Photos\*.jpg` | Files directly in one folder |

**Precedence.** One function, `FilterSet::decide` in `filter.rs`, applies these rules from the top down:

1. The service folder and unfinished copies of OneSync never take part.
2. A folder that an exclusion rule matches is left out with everything in it. Nothing below it is looked at. The exception is a rule for certain kinds of change only: the change is not known before comparing, so such a rule applies to the folder itself, not to its content.
3. An item that an exclusion rule matches is left out, even if inclusion rules match it.
4. Without inclusion rules, everything else takes part.
5. With inclusion rules, an item takes part if at least one of them matches it, or if a rule names a folder above it without `*` and `?` (for a name without a leading `\`, only if the rule has no conditions). Other folders are entered only to look for files that a rule could match inside; these folders themselves are not synchronized.

The order of the rules within a list has no influence.

**Same result everywhere.** Scanning uses the decision to skip folders; comparing uses it for every item, with everything known about it. What is left out appears in the list *Excluded* with the rule that is responsible, and never becomes part of the plan that synchronization carries out. *Check a path* in the options uses the same function without touching a file, and answers "it depends" when a rule asks for a size, time or attribute.

**Validation.** Rules that can never work are refused with the reason, in the options as well as when a job is saved: full paths with a drive, characters that no file name can contain, `.` and `..`, `**`, names that end with a dot or space, no kind of change, size limits for folders, and limits that contradict each other. Rules saved by earlier versions stay accepted, so that no job becomes unusable.

## 9. Languages

- **Texts are data.** `locales/<code>.json` holds all texts of one language under keys such as `general.language`. The program code contains keys only. 45 languages are included: the 44 of Allway Sync, and Bengali.
- **Regions.** A file such as `de-AT.json` or `en-GB.json` contains only what differs from `de.json` or `en.json`: another format for long numbers, or another spelling.
- **Two names.** `language.name` is the name in the language itself and appears in the options. `language.english` is the English name, by which the list in the options is sorted, in the order of Allway Sync. By decision of the owner, there is no *Language* menu.
- **Choice.** By decision of the owner, English is the default, whatever language Windows uses. The language that somebody chooses is saved and used from then on, also at the next start. *Same as Windows* is one of the choices. The setting is saved with the others and applies at once to windows, menus, notifications, the notification area, the Explorer menu, and the console program.
- **Translated when shown.** The engine passes texts as a key with values. Log lines in the window and entries of the history therefore change their language too. The database of the event log keeps the words of the time when they were written.
- **Fallback.** A text that a translation lacks appears in English. An unknown language becomes English, and a region without a file, such as `de-CH`, becomes the general language. Windows has other codes for some languages; `ALIASES` in `i18n.rs` assigns them, for example `zh-TW` to `zh-Hant`.
- **Right to left.** For Arabic and Hebrew, the window is mirrored. `style.css` uses the logical directions (`inline-start` instead of `left`), and the exceptions are at its end. The first folder stays on the left and the second one on the right, in the cards as well as in the list; otherwise the arrows and *Copy left to right* would be wrong. In these two files, every placeholder stands between the invisible characters U+2068 and U+2069, so that a path inside a sentence keeps its order.
- **Plural forms** are entries with one text per form (`one`, `few`, `other` and so on, as Unicode defines them for the language), chosen by the value `n`.
- **Longer texts.** Rows wrap and grow, and shortened names have a tooltip. The hidden language `qps-ploc` makes every text 40 % longer and puts marks around it. A test walks through all windows with it, in the usual and in the smallest window size, and reports texts that are cut off, overlap or do not come from `locales`.

**Adding a language:**

1. Copy `locales/en.json` to `locales/<code>.json`, for example `sq.json`, and translate the texts. Keep the keys and everything in `{ }`. `language.name` is the name of the language in that language, and `language.english` the English one.
2. Give entries with `one` and `other` the plural forms that the language needs.
3. Run `cargo test -p onesync-core --test language`. It names every entry that is missing, unknown or has different values.
4. Build. The language appears in the options by itself. `tests\languages.ps1 sq` then checks all windows for texts that do not fit. The same script with `-All` does so for every language.

`uz-Cyrl.json` was converted letter by letter from `uz-Latn.json`. A correction in one of them belongs in both.

Not covered: messages that Windows itself provides, such as the reason of a file error and the dialog for choosing a folder, which use the language of Windows; and the user guide, which is in English only. The installer speaks English, German and Spanish.

## 10. Window

- **Splash screen.** A card of 400 × 250 pixels in the middle of the screen shows the icon of the program with moving arrows, the name, the version and the developer, in the language of the program. It does not take the focus. It stays for two rounds of the arrows (1.8 seconds), or longer if loading takes longer, and leaves when the window is there. After ten seconds the window comes in any case, so that a problem with its page is not hidden.
- **Motion.** The arrows also move where animations are switched off in Windows, as is usual over Remote Desktop, because they show that something is happening. Only fading in and out is left out there.
- **No splash screen** appears when OneSync starts hidden, when it is running already, and when WebView2 is missing, because then there is a message to read.
- **Nothing gets lost during the start.** If OneSync is opened again, a folder is chosen in the Explorer menu or a job is named with `-setcur_job`, this takes effect as soon as the window is ready, even if it was going to stay hidden.
- **Always maximized.** The window opens maximized every time and leaves the taskbar free: when OneSync starts, when it is started again while it is running, and when it is opened from the notification area or from the Explorer menu. What it looked like before does not matter, and neither does the place that was saved. The first time, it opens on the screen with the mouse pointer, where the splash screen is too, and later on the screen that it is on.
- **Only `window.rs` decides about that,** and it asks Windows, not Tauri. A hidden window that is supposed to be maximized is not maximized yet, but Tauri already says so. Up to version 1.3.2, OneSync relied on that answer and left the rest to chance. Now it gives the command itself, checks that the window really covers the free part of its screen, and tries again if not. For the same reason, `tauri.conf.json` contains neither size nor position nor state of the window.
- **Complete from the first moment.** The page gets its final size while OneSync is still starting. If the window has to change before it can be seen, Windows holds it back until that is done (`DWMWA_CLOAK`), so nothing jumps or flashes.
- **After that, the window belongs to the user.** Restored, moved or resized, it stays that way until it is opened again. The title bar is that of Windows, with the buttons to minimize, to maximize or restore, and to close.
- **Size when restored.** If the user has changed the size or position, both are kept for the next session, in `%APPDATA%\app.onesync.desktop\.window-state.json`. They only matter when the window is restored. It then always is completely on its screen, whatever the file contains. Without a usable place, it gets three quarters of the screen.
- **Layout.** The list of files gets all the space that the other parts leave, and draws only the rows that are visible. The smallest window is 860 × 560 pixels. There, buttons lose their words before paths lose their space. Lists and long pages scroll; the window as a whole does not.
- **Options** grow up to 1160 × 1040 pixels, so that most pages fit without scrolling.
- **Appearance.** `ui/tokens.css` defines every color, font size, corner and shadow and the usual distances and heights, once for light and once for dark colors. `ui/style.css` uses them and contains no colors of its own, apart from small pictures such as the arrow of a list. *Like Windows* is resolved in `applyTheme` in `ui/js/main.js`.
- **Every color has one job,** and follows from the program icon: deep teal is OneSync itself (main button, selection, list of jobs); amber is a decision that the user has to make, and nothing else; green arrives, blue has changed, red goes away or has failed. A sign or a word always says the same as the color. All combinations of text and background have a contrast of at least 4.5 to 1.
- **Icons** are drawn in one style on a grid of 20 × 20 in `ui/js/util.js`. Fonts are those of Windows. Nothing is loaded from anywhere else.
- **Developer.** *About OneSync*, the splash screen and the properties of both programs take the name from `authors` in `Cargo.toml`. The installer and the list of programs in Windows take it from `tauri.conf.json` and `installer-hooks.nsh`.
- **Installation** for all users in `Program Files`, with icons on the desktop and in the start menu (`installMode` in `tauri.installer.json`). Jobs, settings and activation stay with each Windows user. Up to version 1.3.0, OneSync was installed for one user in `AppData\Local`. `installer-hooks.nsh` replaces such a copy: it ends the old program, removes its files, icons and entry in Windows, and directs *Start at logon*, the Explorer menu and the tasks in Task Scheduler to the new place. A task that Windows changes only with the password of the user keeps the old `onesync-cli.exe`, and a copy with a `OneSyncData` folder is left alone.

`tests/opening.ps1` checks the splash screen and every way to open the window with a copy of the program, also while OneSync is in use on the computer. `tests/release.ps1` does the same with the finished program, and checks the name of the developer. `tests/window/10-sizes.mjs` checks the layout from 860 × 560 to 3840 × 2097. A test in `splash.rs` measures whether the words on the splash screen fit in every language and at every scaling.

### Free edition and Pro activation

Without an activation key, OneSync works for ten days from its first start on a computer (`edition.rs`).

- **Afterwards, no job starts any more:** by hand, automatically, with `onesync-cli` (exit code 2) or for other computers with `--serve`. `Engine::start` refuses it, so no way around the window helps. What is running at that moment may finish, except that `--serve` ends within a minute; interrupted transfers go on later.
- **Everything else works:** the window, jobs, settings, export, history and old versions. No file is touched or locked.
- **People are told:** the days left are at the end of the menu bar. When they are over, the window for the activation opens by itself, and instead of a job. If the window is hidden, a notification appears, and the event log says so in any case.
- **Counting:** the first start and the latest moment seen are kept in `free-edition.txt` in the folder of the settings and in the registry (`HKCU\Software\bdSpark\OneSync free edition`). The earlier start counts, so deleting one of them or setting the clock back changes nothing. A record that was edited or comes from another computer does not count. Whoever deletes both begins again; without a server, this cannot be prevented. Both places belong to the Windows user, so each user of a computer has ten days.
- **Wrong clock:** if the clock was once far in the future, the days are used up. An activation key helps then.
- **Tests:** the test copy counts in an entry of its own (`ONESYNC_TEST_COPY` while building). `onesync-keys --free-edition <days> <folder>` pretends an earlier start.

*Help > Pro activation* works without any connection. It shows the Computer Hardware ID and checks an activation key.

- **Computer Hardware ID:** 16 digits, made with a one-way function from the number that the manufacturer stored in the computer (SMBIOS). It stays the same when Windows is installed again. If the manufacturer stored only a placeholder, the number that Windows gave itself during its installation is used instead.
- **Activation key:** a signature (Ed25519) over the ID, 104 characters in 13 groups. It is valid for one computer, for all users of it, and without a time limit. Uppercase and lowercase, spaces, dashes and line breaks do not matter.
- **The program contains only the public key** (`PUBLIC_KEY` in `activation.rs`), which cannot make activation keys. The private key is needed for that.
- **General activation key:** one short key, chosen by the owner, is valid on every computer. The sources and the program contain only its fingerprint (`GENERAL_KEY` in `activation.rs`), so it cannot be read there. It must not be written into the sources, the tests or this documentation. It cannot be withdrawn from versions already delivered: whoever knows it can activate them. A new version can contain another one, or none; then computers activated with the old one need a new key.
- **Storage:** `activation.txt` in the folder of the settings. The key is checked every time, so a copied file does not activate another computer. It is not part of exported settings.
- **What Pro changes:** the ten days no longer matter, and *About OneSync* says "OneSync Pro". There is no other difference.
- **Where to get a license:** the window asks people to send the ID to the developer. It has no link, by decision of the owner.

Whoever changes the program itself can remove the check, as with every check that works off-line.

## 11. Non-functional requirements

- 100,000 files analyzed in seconds on local disk; the results table stays responsive.
- Memory proportional to the number of items, never to file size. All buffers of a transfer together use at most an eighth of the free memory.
- Speed is measured, not assumed: rules for choosing a way of copying need a measurement, or [05-transfer-engine.md](05-transfer-engine.md) says that there is none.
- No telemetry. Network access only to storage the user configures.
- The engine and the console program do not depend on Windows; Windows-only features are isolated behind `cfg(windows)`. Both compile for Linux and macOS, but have only been run on Windows.

## 12. Milestones

| # | Milestone | Exit criterion | Status |
|---|---|---|---|
| 1 | Model, filters, planner, local storage, executor, state | Safety rules pass as tests | Done |
| 2 | Sessions, policies, retries, versioning, custom actions, logging | End-to-end tests on temporary folders | Done |
| 3 | Desktop GUI | All workflows driven through the real window | Done |
| 4 | Automation, tray, command line, Task Scheduler | Trigger tests | Done |
| 5 | Settings in groups with explanations, two filter tabs with checking, languages | Every page and window checked in every language; tests for texts, saved settings and filters | Done |
| 6 | Maximized window with a layout for every size, splash screen, settings in frames | Start and splash screen tried with the installed program; layout checked in seven sizes; every group on every page checked | Done |
| 7 | Transfer engine; remote storage: SFTP, WebDAV, S3-compatible, OneSync on another computer | Same sync suite against live test servers; a measurement for every choice | Done, FTP left out because it is usually not encrypted |
| 8 | Packaging and user guide | Installer built and tried, also over an older version | Done |
| 9 | New appearance: one set of colors, sizes and icons for all windows | All window tests pass unchanged; pictures of the real window looked at in light, dark and Arabic; contrast measured | Done |
| 10 | Several jobs at the same time, except where they use the same folder. Up to version 1.4.0, jobs on the same disk took turns, which is now an option | Tests for order, limit, folders, stop, pause, questions, failures and a restart; two jobs on one disk measured with and without taking turns | Done |
| 11 | Checking the contents of files that are already synchronized | A changed byte with unchanged size and time is found, on the right side, and nothing is modified | Done |
| 12 | One-off copies: `onesync-cli --copy A B` | Tried with the finished program, also interrupted and continued; the list of jobs stays as it was | Done |
| 13 | Copying files that are in use, from a shadow copy | A file that another program has locked arrives complete; no shadow copy is left behind | Done |
| 14 | Windows service | Jobs run after a restart without anybody logged on; the window shows what the service does | Built; a real service and a restart have not been tried |
| Later | OAuth providers, Azure, MTP, per-file encryption, user guide and installer in all languages | | Open |

### Plan for milestones 10 to 14

Decided on 2026-12-29, to be built in this order. Every one of them ends with tests, texts in all languages and updated documents before the next one begins.

**10. Queue.** Described in section 5 under *Several jobs*.

**11. Checking contents.** Described in section 5 under *Checking files*.

**12. One-off copies.** Described in section 5 under *Copies without a job*.

**13. Files in use.** Described in section 5 under *Files in use*.

**14. Windows service.** Described in section 5 under *Work in the background* and *Windows service*.

## 13. Risks

| Risk | Mitigation |
|---|---|
| Data loss from a wrong decision | Pure planner with exhaustive tests; the rules in section 4 |
| OAuth providers need registered app credentials | Cannot be created by the build; deferred until the owner registers them |
| Case-only name differences between systems | Keys are folded when any root is case-insensitive; collisions are reported and skipped |
| Translations sound odd or are misleading | No translation was reviewed by a native speaker. Corrections only need the JSON file |
| The private key for activation keys gets lost or known | It is outside the source folder. The owner keeps a copy in a safe place. A new pair of keys needs a new version of OneSync and new activation keys for everybody |
| The general activation key gets known | Give it only to people you trust, and customers a key for their own computer. Another general key needs a new version of OneSync |
| Unsigned installer triggers SmartScreen | Code-signing certificate required from the owner |
