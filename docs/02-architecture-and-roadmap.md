# OneSync: architecture, specification and roadmap

Requirements come from [01-allway-sync-analysis.md](01-allway-sync-analysis.md). Status per feature is in [03-feature-parity.md](03-feature-parity.md).

These requirements of the owner are as mandatory as synchronization itself, and are part of every milestone that adds something visible:

| Requirement | Section |
|---|---|
| Every setting belongs to a named group and has a title and an explanation | [7](#7-settings) |
| Every group is a frame with its title in the border and looks the same on all pages | [7](#7-settings) |
| Inclusion and exclusion filters are separate tabs with a documented order of precedence | [8](#8-filters) |
| Every text can be translated, and the language can be changed while the program runs | [9](#9-languages) |
| The program starts maximized, and its layout fits every window size | [10](#10-window) |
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
  vars        path variables and custom action variables
  filter      pattern matching and filter evaluation
  storage/    Storage trait and providers: local, SFTP, WebDAV, S3, OneSync on another computer
  transfer/   how contents get from one place to another, see 05-transfer-engine.md
    select      chooses the way for each file (no I/O)
    facts       what is known about disks, shares and this computer
    adaptive    number of files at the same time, by measuring
    parts       one file in parts, with a checksum for each
    checkpoint  continuing after an interruption
    limit       speed limit
    native/     functions of Windows and Unix
  direct/     direct transfer between two computers with OneSync: protocol and server
  scan        directory enumeration
  plan        change detection and decisions (pure logic)
  exec        safe file operations
  versioning  old versions and retention
  actions     commands before, after and on error
  locks       one synchronization per folder and per job at a time
  db          sync state and statistics
  log         event log in memory and as a file
  session     one job's run: analyze, review, synchronize
  schedule    triggers by the clock and by events
  watch/      the trigger *When files change*
  engine      all jobs, event stream
  cli         command line syntax, shared by both programs
crates/onesync-app     desktop shell: splash screen, window, tray, Explorer menu, Task Scheduler
crates/onesync-cli     the same engine without a window
crates/onesync-bench   measures ways of transferring files, not delivered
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
11. Overlapping roots (one inside another) are rejected.
12. *Mass deletion* is an additional warning class: more than half of the known files would be deleted, or a root became empty. Default: Alert in manual mode, Stop in automatic mode.
13. "Copy from this folder" never becomes a deletion. If the chosen folder does not have the file, the choice is refused.
14. Temporary files carry the mark of the computer and job that wrote them. The next synchronization of that job removes its own leftovers at once, unless a transfer can be continued with them, and those of others only after a day, because another computer could still be writing them.
15. Old versions that go to a different folder get their final name only when they are complete. The original is removed or replaced after that.
16. A copy gets its final name only after its contents are really stored. With *Verify every copied file*, which is on for new jobs, it is read back before that and its BLAKE3 checksum is compared. Reading back goes past the file cache, because the cache would only show what was meant to be written.
17. An interrupted transfer is continued only if the original is the same version, and the unfinished file is still there and long enough. A checkpoint lists only parts that had reached the disk before. If anything is in doubt, the file is copied from the beginning.
18. Connections to servers are encrypted. `http://` is accepted only for this computer. An SSH server must show the key that the user has confirmed; a different one is an error, not a question.
19. A folder that is offered to other computers can only be used with the access code. Nothing outside it can be reached, not even through links, and with `--read-only` nothing can be changed.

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
| Analyzing | Folders are being compared | Analyzed if only the analysis was requested, Waiting if there are questions, otherwise Synchronizing |
| Analyzed | Results are ready for review | Synchronizing with exactly these results, or Analyzing again. Automatic runs always analyze again. Triggers by the clock wait for 15 minutes after the last look at the results |
| Waiting | Synchronization was requested and goes on by itself once every question is answered | Synchronizing |
| Synchronizing | Files are being copied and deleted | Finished, even if single files failed |
| Finished | Done, with a summary | Analyzing |
| Failed | An error ended the run | Analyzing |

*Stop* leads from every active state back to Idle.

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

## 6. Storage design

SQLite tables:

| Table | Contents |
|---|---|
| `state(job, key, root, rel, folder, size, mtime, tag, version)` | One row per item and root. `key` is the path used for comparing, `rel` the real spelling. Roots with the same `version` hold the same contents |
| `roots(job, root, identity)` | The place that the records of a root belong to |
| `partial(job, root, key, temp, token, source, size, part, hashes)` | Checkpoints: which parts of an unfinished file have arrived |
| `parts(job, root, key, size, mtime, tag, part, hashes)` | Checksums of the parts of large files on servers, so that next time only changed parts are sent |
| `runs(job, started, finished, automatic, success, summary, ...)` | History and statistics |

If a root points to a different place than its records, they are ignored, which turns the next run into a first sync without deletions. They are removed only when a synchronization starts, so correcting a mistyped path before that brings them back.

Settings live in `%APPDATA%\OneSync\settings.json`; a `--data-dir` switch or a `OneSyncData` folder next to the program (portable mode) overrides this.

## 7. Settings

The options have a list of pages on the left: six for the program, then six for the job that is selected above them. Every page has a title, a sentence about its purpose, and framed groups.

| Page | Groups |
|---|---|
| General | Language and localization; Application startup; Program; Notifications for automatic jobs |
| User interface | Theme; List of results |
| Event log | Where messages go; Detail |
| Transfers | Speed limit; How files are copied; Special cases |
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

- **Texts are data.** `locales/<code>.json` holds all texts of one language under keys such as `general.language`. The program code contains keys only. English, German, Spanish and Bengali are included.
- **Choice.** *Same as Windows* is the default. The setting is saved with the others and applies at once to windows, menus, notifications, the notification area, the Explorer menu, and the console program.
- **Translated when shown.** The engine passes texts as a key with values. Log lines in the window and entries of the history therefore change their language too. The log file keeps the words of the time when it was written.
- **Fallback.** A text that a translation lacks appears in English. An unknown language becomes English, and a regional one such as `de-AT` becomes the general one.
- **Plural forms** are entries with one text per form (`one`, `few`, `other` and so on, as Unicode defines them for the language), chosen by the value `n`.
- **Longer texts.** Rows wrap and grow, and shortened names have a tooltip. The hidden language `qps-ploc` makes every text 40 % longer and puts marks around it. A test walks through all windows with it, in the usual and in the smallest window size, and reports texts that are cut off, overlap or do not come from `locales`.

**Adding a language:**

1. Copy `locales/en.json` to `locales/<code>.json`, for example `fr.json`, and translate the texts. Keep the keys and everything in `{ }`. `language.name` is the name of the language in that language.
2. Give entries with `one` and `other` the plural forms that the language needs.
3. Run `cargo test -p onesync-core --test language`. It names every entry that is missing, unknown or has different values.
4. Build. The language appears in the options by itself. `tests\languages.ps1 fr` then checks all windows for texts that do not fit.

Not covered: languages written from right to left, which would need a mirrored layout; messages that Windows itself provides, such as the reason of a file error and the dialog for choosing a folder, which use the language of Windows; and the user guide, which is in English only. The installer speaks English, German and Spanish.

## 10. Window

- **Splash screen.** A card of 400 × 250 pixels in the middle of the screen shows the icon of the program with moving arrows, the name, the version and the developer, in the language of the program. It does not take the focus. It stays for two rounds of the arrows (1.8 seconds), or longer if loading takes longer, and leaves when the window is there. After ten seconds the window comes in any case, so that a problem with its page is not hidden.
- **Motion.** The arrows also move where animations are switched off in Windows, as is usual over Remote Desktop, because they show that something is happening. Only fading in and out is left out there.
- **No splash screen** appears when OneSync starts hidden, when it is running already, and when WebView2 is missing, because then there is a message to read.
- **Nothing gets lost during the start.** If OneSync is opened again, a folder is chosen in the Explorer menu or a job is named with `-setcur_job`, this takes effect as soon as the window is ready, even if it was going to stay hidden.
- **Start.** The window opens maximized every time and leaves the taskbar free. If OneSync starts hidden, as at logon, this happens when the window is opened for the first time. The page has its final size and color before the window is shown, so nothing jumps or flashes.
- **After that, the window belongs to the user.** Restored, moved or resized, it stays that way until OneSync ends, also after it was minimized or hidden. The title bar is that of Windows, with the buttons to minimize, to maximize or restore, and to close.
- **Size when restored.** The last size and position are kept for the next session. If that place is no longer on a screen, Windows moves the window to one.
- **Layout.** The list of files gets all the space that the other parts leave, and draws only the rows that are visible. The smallest window is 860 × 560 pixels. There, buttons lose their words before paths lose their space. Lists and long pages scroll; the window as a whole does not.
- **Options** grow up to 1120 × 900 pixels, so that most pages fit without scrolling.
- **Developer.** *About OneSync*, the splash screen and the properties of both programs take the name from `authors` in `Cargo.toml`. The installer and the list of programs in Windows take it from `tauri.conf.json` and `installer-hooks.nsh`.

`tests/release.ps1` checks the splash screen, the start, the time after it and the name of the developer with the finished program, `tests/window/10-sizes.mjs` the layout from 860 × 560 to 3840 × 2097. A test in `splash.rs` measures whether the words on the splash screen fit in every language and at every scaling.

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
| Later | OAuth providers, Azure, MTP, Windows service, locked files, per-file encryption, more languages, user guide in other languages | | Open |

## 13. Risks

| Risk | Mitigation |
|---|---|
| Data loss from a wrong decision | Pure planner with exhaustive tests; the rules in section 4 |
| OAuth providers need registered app credentials | Cannot be created by the build; deferred until the owner registers them |
| Case-only name differences between systems | Keys are folded when any root is case-insensitive; collisions are reported and skipped |
| Translations sound odd or are misleading | German, Spanish and Bengali were not reviewed by native speakers. Corrections only need the JSON file |
| Unsigned installer triggers SmartScreen | Code-signing certificate required from the owner |
