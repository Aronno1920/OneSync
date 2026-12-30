# OneSync 1.4.2: test report

**Result for version 1.4.0:** all 669 automated checks that were run passed on 29 December 2026. **The Windows service is new and has not run as a real service yet.** Its work was tested with `onesync-cli --daemon`, which does the same. This and everything else that could not be tried is listed under [Not tested](#not-tested).

New since version 1.3.3: jobs on the same disk take turns, *Check files*, `onesync-cli --copy`, locked files are copied from a shadow copy, and the Windows service. They are described in section 5 of the [architecture document](02-architecture-and-roadmap.md). The tests of older versions are under [Earlier versions](#earlier-versions).

## Version 1.4.2: another account on a file server

Tested on 30 December 2026 on the same laptop as version 1.4.1. All 316 engine tests that were run passed, those of the whole engine except for the crates of the window and of the activation keys.

- **The error** *Windows is already connected to ... with a different account* was reported with an administrative share of a server. It was reproduced with the shares of this computer (`\\127.0.0.1\C$`): a connection that nobody uses any more is enough.
- **New tests:** an unused connection is closed and the other account tried; nothing is closed while a file is open or a job is running with it; jobs with different accounts on one server take turns.
- **Not tested:** a complete synchronization with the account of another computer, because no second account was available, and a connection with a drive letter.

## Version 1.4.1: several jobs at the same time

Tested on 30 December 2026 on a laptop with Windows 11 Pro, whose screen is scaled to 125 %. **This was not a complete run:** by decision of the owner, only what concerns several jobs was tested to the end.

| Part | Checks | Failed | What is tested |
|---|---|---|---|
| Engine | 322 | 0 | All engine tests. 9 of them are new (`together.rs`): two jobs that start with changes, six jobs and a limit of five, a small job next to a large one, changes during a run, failing and stopping, the same folder, a restart, a job that breaks down |
| Texts | 6 | 0 | As below |
| Window: background | 19 | 0 | New: two jobs at work in the list, each with its own progress, stopping one of them there |
| Window: options | 41 | 12 | All 12 say *no border*, one on each page. The check expects a width of exactly 1px, which a screen that is scaled to 125 % probably does not give. The borders can be seen on the pictures. Not tried again without scaling |

- **Before the change,** the new test of two jobs failed as expected: *Waiting for "Job 1", which uses the same disk or server*.
- **Ended before it was complete:** the run of all tests had passed *Console program*, *Interruption*, *Window: review*, *questions* and *Windows* without failures until then, except for two steps of the console program that were left out: shadow copies need an administrator, and activation needs the key of the developer. *Filters*, *sizes*, *servers*, *activation*, *Languages*, *Life cycle*, *Automatic starts* and the large files were not run.
- **`a_run_by_hand_replaces_one_that_was_due`,** which failed once for version 1.3.3, was a real error: a comparison that had begun before a run by hand started the job once more afterwards, for nothing. Under the same load, it failed in 27 of 40 runs before the correction and in none of 40 since.
- **Two tests were too impatient** on a busy computer, also with version 1.4.0, and wait properly now: `a_plan_in_the_window_holds_back_the_background` and `stopping_a_large_copy_leaves_the_old_file`.
- The new texts were not checked by people who speak these languages.

## Environment

| | |
|---|---|
| Computer | Server with two Intel Xeon Silver 4208 processors (16 cores), 128 GB memory, RAID storage with NTFS. Its other programs were running at the same time |
| System | Windows Server 2022, used through Remote Desktop, WebView2 159 |
| Programs | Release builds of `OneSync.exe` and `onesync-cli.exe` |

No personal files are involved. The engine tests work in temporary folders, all others in `target\tests`. The window tests operate the real window of a copy of the program that has its own name and settings.

## Results

| Part | Checks | Failed | What is tested |
|---|---|---|---|
| Engine | 306 | 0 | Comparing, deciding, filters, old versions, settings, languages, locks, activation; every way of transferring files, checkpoints, servers; starting by itself; the queue, checking contents, shadow copies, two programs with the same settings; complete synchronizations of temporary folders and test servers |
| Texts | 6 | 0 | Every text that the program uses exists, and every setting has an explanation of its own |
| Console program | 56 | 0 | Options, exit codes, groups, names in other scripts, portable mode, damaged settings, two starts at once, offering a folder, the end of the free edition; `--check`, `--copy`, a locked file, a killed program and its shadow copy, `--service` without setting one up, two programs in the background |
| Interruption | 9 | 0 | Killing the program while it works, see below |
| Window: review | 28 | 0 | Creating a job, changing directions, conflicts, deletions, filters from the list, finding, selecting, *About OneSync* |
| Window: questions | 17 | 0 | Every way to answer, stop or discard a question |
| Window: options | 41 | 0 | Groups, titles and explanations on all 12 pages; saving, themes, groups of jobs, three folders, export and import, history |
| Window: Windows | 12 | 0 | Typed paths, start at logon, Explorer menu, Task Scheduler |
| Window: filters | 33 | 0 | The two tabs, checking rules and paths, the same result in the analysis and when synchronizing |
| Window: sizes | 41 | 0 | The layout in seven sizes from 860 × 560 to 3840 × 2097. *General* now scrolls on a large screen because of the Windows service, and was added to the pages that may |
| Window: servers | 16 | 0 | The settings for SFTP, WebDAV, S3 and OneSync on another computer; wrong access codes; a synchronization with an offered folder |
| Window: activation | 28 | 0 | The days of the free edition, their end, wrong and right activation keys |
| Window: background | 14 | 0 | New: the queue, a damaged file, a job that runs in the background, the state of the service |
| Life cycle | 24 | 0 | Closing to the notification area, exit, command line, second start, end of the free edition while the window is hidden. One step was left out, see below |
| Automatic starts | 15 | 0 | At program start, when files change, at intervals, at a set time, when idle |
| Finished files | 17 | 0 | The files in `dist` without installation: properties, synchronizing, checking, copying without a job; settings and history of version 1.3.3, also going back to that version |
| Installer | 6 | 0 | Read without running it: it contains the same files as `dist\OneSync`, the steps for the service and the right version |

OneSync is in use on this computer. Therefore *Finished files* and *Installer* are not the 53 checks of `tests\release.ps1`, which installs the program under its real name:

- **Finished files:** the programs ran with settings, key and WebView2 folder of their own, without showing a window.
- **Installer:** it was unpacked and compared, but not run.
- **Life cycle** ran without the step with the folder dialog of Windows, which would have appeared in front of other programs. Nothing in it has changed since version 1.3.3. A separate desktop is no way around that: WebView2 cannot draw a window there.

**The new functions**

- **Without administrator rights,** the tests of shadow copies, locks, service and background passed as well. Windows then refuses shadow copies at once, and locked files wait as before.
- **Shadow copies:** none was left after any of these runs, also not after killing the program.
- **Service and installer:** the steps for the service were also compiled into a small installer with a stand-in for `onesync-cli.exe`, which wrote down how it was called: installing, installing over it, uninstalling by a newer installer, updating, and uninstalling by Windows.
- **Messages with administrator rights:** the program that the window starts for the service is hidden, but its error message can be seen. This was tried on a separate desktop.
- **Linux and macOS:** engine and console program were compiled for both with `cargo check`.

To repeat the tests:

```powershell
powershell -ExecutionPolicy Bypass -File tests\run-all.ps1 -Full    # the table above, large files, and changing the language
powershell -ExecutionPolicy Bypass -File tests\languages.ps1 en     # every window in English
powershell -ExecutionPolicy Bypass -File tests\release.ps1          # the finished files in dist
```

With `-From <older installer>`, the last command also tests the update from that version. It does nothing while OneSync is installed.

**Servers.** For version 1.2.0, and not again since, the ignored engine test `real_servers` was run by hand against rclone 1.76 on the same computer, with SFTP, WebDAV and S3: files of all sizes return unchanged, and whole jobs work. SFTP was also tried with OpenSSH for Windows. The automated tests contain small servers of their own that can lose connections, damage data and change files at the wrong moment.

**Transfer engine.** Which way of copying is how fast, and what follows from it, is in [05-transfer-engine.md](05-transfer-engine.md).

## Earlier versions

**Version 1.3.3,** 29 December 2026: the window really opens maximized; size and time of a copy appear in the list as soon as it is there; the options are a fifth lower and can be moved by their title; the event log is an SQLite database instead of a text file, and the window shows 100 lines of it at first.

- Run with a build that contained these changes, without failures: all 248 engine tests, *Texts*, *Console program*, *Interruption*, all window tests except *Window: Windows*, *Life cycle*, *Automatic starts* and *100,000 files*. Not run: *Window: Windows*, *One file of 5 GB*, the walk through the windows, the installer and the window of the finished program.
- In the first of two complete runs of the engine tests, `a_run_by_hand_replaces_one_that_was_due` failed once, while other programs were being built. It did not fail again, neither in 180 runs with these changes nor in 180 without them.
- Copying 100,000 files took 29.4 s, `robocopy /MT:4` 32.0 s. The database then had 17.8 MB for 100,017 messages. It has no size limit.
- On a large screen, *Transfers* and *Synchronization rules* scroll since then, because the options are lower.

**Version 1.3.2,** 28 December 2026, differs from 1.3.1 only in the menu bar: the *Language* menu and the icon in front of the menus were removed by decision of the owner. The language is chosen in the options. Tested again without failures: all eight window tests (202 checks), 164 views in English, searched for words that are cut off or overlap, the texts, the 15 tests of the translations, and the finished files (53 checks) with an update from version 1.3.1.

**Version 1.3.1,** 28 December 2026, differs from 1.3.0 only in the installer, which now installs OneSync for all users in `C:\Program Files`, and in the version number. Therefore only the finished files were tested again: all 53 checks passed with an update from version 1.3.0, and again with one from 1.2.0. In an earlier run from 1.2.0, two checks of the size and position of the window failed, probably because somebody was using the computer; they passed when it was repeated.

**Version 1.3.0,** 28 December 2026: new appearance of all windows, 41 more languages, and the free edition with its Pro activation. All 556 automated checks that were run passed, and so did all 49 checks of the finished files, which include an update from version 1.2.0.

- The first run ended at *Interruption*. *Console program* before it had simulated the end of the free edition, and nothing had set the days back, so OneSync refused to run the job. That was corrected in `run-all.ps1`; the program stayed the same, and everything was run again.
- **Appearance:** the windows were also looked at in pictures of the real program: the main window in light and dark colors and mirrored in Arabic, the options, menus, messages, the activation and the smallest window. The contrast of all texts was calculated in the design before it was built in, with the same colors: at least 4.8 to 1.

## Automatic synchronization, 28 December 2026

*When files change*, *immediately* was reported as not working. The cause and the new design are described in section 5 of the [architecture document](02-architecture-and-roadmap.md). The correction is part of version 1.2.0. "Before" is version 1.1.0 or a build without the correction, "after" a release build with it.

| Situation | Before | After |
|---|---|---|
| New, changed, renamed and nested files after *Analyze* | Nothing happened | Copied after about 2 seconds |
| The source folder is replaced, or deleted and created again | Never watched again | Watched again, and compared |
| Changes while OneSync was not running | Not noticed | Copied after the start |
| A file of 8 MB that is written in pieces | An incomplete version was copied | Copied once, after it was closed |
| A file that another program has locked | Held up all other files for minutes | The others are copied at once |
| Another job has a server that is switched off | Held up all jobs | No effect |
| "1 minute", while a log file grows every 5 seconds | Nothing in 200 seconds | Started after 300 seconds, the limit for changes that never pause |
| The source folder does not exist | Nothing in the log | The log says what the job is waiting for |

| Also tried with the finished programs | Result |
|---|---|
| Files of 1 GB copied into the source, with `File.Copy` and with a slowed down `robocopy` | One synchronization each, contents equal, never visible in the destination before they were complete |
| 6,501 changes in 3 seconds | One synchronization, both folders equal |
| 30 new files while the job is running | One more synchronization after it, never two at the same time |
| A drive unplugged twice and plugged in again, also with another drive letter | Changes were copied after 0 to 8 seconds, including those made right after plugging in. Nothing was deleted while it was away |
| Window minimized, closed to the notification area, program started again | Every change copied after about a second (pause set to 1 second) |
| At rest | No measurable processor time in 20 seconds |

The drive was a virtual disk that was attached and detached, because no real one can be plugged into this server.

Automated tests: 25 in `crates/onesync-core/tests/automatic.rs`, 6 in `src/watch`, and *Automatic starts* with 15 checks. On the build without the correction, 7 of those 15 fail. One earlier test expected an unnecessary second synchronization after a missing folder had returned (`change_while_a_folder_is_missing`); it now expects one.

## Requirements of the owner

They are described in sections 7 to 10 of the [architecture document](02-architecture-and-roadmap.md). Names like `this_one` are engine tests, names in italics are parts of the table above.

| Requirement | Checked by |
|---|---|
| Every setting is in a group and has a title and an explanation | *Window: options* on all 12 pages, *Window: servers*, *Texts* also for folders and filter rules |
| Every group has a border on all sides and its title in the top border, aligned and equal on all pages | *Window: options* |
| What depends on a checkbox can only be changed while it is on | *Window: options* |
| Settings are kept between starts | `every_setting_survives_a_restart`, `settings_without_or_with_an_unknown_language` |
| Inclusion and exclusion filters are separate, and exclusion wins | `exclusion_wins_over_inclusion`, `the_explanation_is_what_happens`, `filters_are_applied_and_explained_in_every_step`, *Window: filters* |
| Rules that cannot work are refused with the reason | `mistakes_are_explained`, `unusable_filters_are_refused_unless_they_are_old`, *Window: filters* |
| Every text is translated, and the language changes without a restart | `every_translation_is_complete_and_has_the_same_values`, `everything_follows_the_choice_and_keeps_it` |
| Longer texts fit | Not tested in this version, see [Not tested](#not-tested) |
| The free edition works for 10 days, then jobs need an activation key | `ten_days_from_the_first_start`, `only_the_end_of_the_free_edition_keeps_jobs_from_running`, `a_key_activates_one_computer`, `the_general_key_is_recognized_in_every_spelling_and_no_other_one_is`, *Window: activation*, *Console program*, *Life cycle* |
| The window starts maximized and has the usual buttons. Restored or moved, it stays that way | `tests\opening.ps1` and `tests\release.ps1`, not repeated for this version, see [Not tested](#not-tested) |
| A small animated splash screen is shown until the window is ready | As above. `all_words_fit` measures its words in every language, at 100 to 300 % |
| bdSpark is named as the developer | *Finished files* (properties of the programs, list of programs in Windows), *Window: review* (About OneSync) |
| The layout fits every window size, without unnecessary scrolling | *Window: sizes* |
| Size and time of a copy are in the list as soon as it is there | `copies_have_their_size_and_time_in_the_list`, *Window: review* |
| The options leave a fifth of the height free and can be moved by their title | *Window: sizes*, *Window: options* |
| The event log keeps every message in an SQLite database, and the window shows 100 lines at first | `memory_is_limited_and_the_database_keeps_everything`, `messages_are_stored_soon_and_at_the_latest_at_the_end`, `two_programs_write_the_same_database`, `trouble_is_told_once_and_nothing_is_lost`, *Window: options*, *Console program*, *Life cycle* |

## Safety rules

The rules are described in section 4 of the architecture document.

| Rule | Tests |
|---|---|
| 1. Analysis changes nothing | `analysis_changes_nothing` |
| 2. A failed or stopped copy leaves the old file intact | `stopping_a_large_copy_leaves_the_old_file`, `a_locked_destination_keeps_its_version_and_leaves_no_debris`, *Interruption*, *5 GB* |
| 3. Both sides are checked again before each operation | `changes_after_analysis_are_respected` |
| 4. A copy is discarded if its source changes meanwhile | `a_file_that_changes_during_its_copy_is_not_used` |
| 5. A missing folder is an error, not a deletion | `a_missing_folder_is_never_a_mass_deletion` |
| 6. An unreadable folder protects its contents | `unreadable_folder_is_not_a_deletion`, `unreadable_folder_protects_its_contents` |
| 7. Only empty folders are removed | `a_folder_that_received_a_file_after_analysis_is_kept`, `retention_removes_only_expired_runs` |
| 8. A changed file wins over a deletion | `a_modified_file_beats_a_deletion`, `no_combination_loses_unsaved_data` |
| 9. An interrupted run continues correctly | *Interruption*, *5 GB* |
| 10. Without a Recycle Bin, deleted files are kept as old versions | `network_paths_work` |
| 11. Folders inside each other are refused | `overlapping_and_incomplete_jobs_are_refused`, `folders_inside_each_other_are_found_behind_links` |
| 12. Mass deletion needs a decision | `an_emptied_folder_stops_automatic_runs`, `an_emptied_root_is_reported` |
| 13. Copying never becomes a deletion | `choosing_a_copy_never_deletes`, *Window: review* |
| 14. Unfinished copies are recognized and removed | `unfinished_copies_of_an_earlier_run_are_removed`, *Interruption*, *5 GB* |
| 15. Old versions in another folder are complete or absent | `stopping_while_an_old_version_is_saved_elsewhere` |
| 16. Copies are stored and compared before they get their name | `short_interruptions_and_damage_are_repaired`, `storage_that_never_returns_what_was_written_is_an_error`, `damage_is_noticed`, `every_way_makes_the_same_copy` |
| 17. Only what is certain is continued | `only_parts_that_were_flushed_are_written_down`, `an_interrupted_transfer_continues`, `damaged_remains_are_replaced`, `remains_that_are_gone_are_not_missed`, `a_changed_original_is_transferred_from_the_beginning` |
| 18. Servers are who they claim to be, and connections are encrypted | `ssh_servers_have_to_prove_who_they_are`, `only_protected_addresses` |
| 19. An offered folder needs the access code and shows nothing else | `direct_transfer_stays_within_its_limits`, `hostile_names_are_refused`, *Console program*, *Window: servers* |
| 20. Checking changes nothing and leaves the decision to the user | `damage_that_size_and_time_do_not_show_is_found_and_repaired`, `a_check_without_a_window_needs_no_decisions`, *Window: background* |
| 21. From a shadow copy, only the version that was analyzed is taken, and nothing that is still being written | `a_locked_file_that_changes_after_the_analysis_is_left_alone`, `a_new_file_is_not_settled` |

## Killing the program

The program was killed 25 times at random moments while it copied, replaced and deleted about 4,600 files. After every kill, each file was read and compared with what it should contain.

- No file was ever half written, lost or duplicated.
- The previous version was always kept or still in place.
- About 5,000 unfinished copies were seen after the kills, because small files are stored in groups. The following starts removed all of them.

The same was done with a file of 5 GB that was just being replaced: the old version stayed in place, the next start completed the new one, and the unfinished copy was removed.

## Speed and memory

| 100,000 files in 1,000 folders, 286 MB | Version 1.1.0 | Version 1.2.0 | Version 1.3.0 | Memory in 1.3.0 |
|---|---|---|---|---|
| First analysis | 0.8 s | 0.9 s | 0.9 s | 104 MB |
| Copying everything | 54.9 s | 31.7 s | 31.7 s | 166 MB |
| Analysis when nothing changed | 1.3 s | 1.1 s | 1.1 s | 190 MB |
| For comparison: `robocopy /MT:4` copying everything | 25.6 s | 26.6 s | 23.5 s | 55 MB |

Since version 1.2.0, OneSync also reads back every copy and compares its checksum, which version 1.1.0 did only on request.

| One file of 5 GB | Version 1.2.0 | Version 1.3.0 | Memory in 1.3.0 |
|---|---|---|---|
| Copying and verifying | 52.9 s | 69.5 s | 73 MB |
| Replacing it after the program was killed halfway | 52.3 s | 45.9 s | 73 MB |
| For comparison: `robocopy` | 39.4 s | 47.7 s | 5 MB |

Times for large files depend on how busy the disk is with other programs, as those of `robocopy` show, and can only be compared within one run. With version 1.1.0, on a much less busy disk, they were 6.3 s, and 3.1 s for `robocopy`. A comparison under equal conditions is in the document on the transfer engine.

| Window with 101,020 rows | Version 1.2.0 | Version 1.3.0 |
|---|---|---|
| Analysis until the list is shown | 660 ms | 650 ms |
| Jumping to any place in the list | 57 to 67 ms | 21 to 66 ms |
| Sorting | 166 to 179 ms | 163 to 194 ms |
| Finding | 272 ms | 285 ms |
| Selecting everything | 66 ms | 65 ms |

## Defects found and fixed

**In version 1.3.3, still in it and fixed in 1.4.0**

| Defect | Found by |
|---|---|
| Jobs with SFTP, S3 or OneSync on another computer sent a large file completely after every change, instead of only the changed parts. The checksums of the parts were never stored. No data was at risk | Engine |
| If a folder was inside another one only behind a link or a short name, and did not exist yet, the job was not refused | Trying it with the finished program |
| Two texts in Uzbek with Cyrillic letters showed `https://` in Cyrillic | Reading the texts |

**While version 1.4.0 was made**

| Defect | Found by |
|---|---|
| After a killed program, Windows kept its shadow copy. OneSync now removes it at the next start | Console program |
| A file that a program keeps open was not copied again after a change, because Windows shows its old size and time in listings | Engine |
| The window missed the first messages from the background if there was no event log yet, and all of them after the log had moved to another folder | Engine |
| `--service install` asked for a password before it noticed that administrator rights are missing, and also for the account SYSTEM, which has none | Trying it without administrator rights |

**In version 1.3.0, still in it and fixed in 1.3.1**

| Defect | Found by |
|---|---|
| The installer put OneSync into `AppData\Local` for one user, instead of `Program Files` with icons for all users | User report |

**While version 1.3.0 was made**

| Defect | Found by |
|---|---|
| A stray "00" stood beside messages that need no answer | Looking at the pictures |

**In version 1.2.0, before it was finished**

| Defect | Found by |
|---|---|
| If the unfinished file of an interrupted transfer had disappeared, it was created anew, and the parts that had arrived before were missing in it without any message | Engine |
| *Test* and *Ask the server* in the settings of a folder ended with an error for SFTP and OneSync on another computer | Window: servers |
| Large files on local disks took about twice as long as with `robocopy /J` | Measuring |
| Reading from OpenSSH for Windows over a long distance was about five times slower than necessary | Measuring |
| After the program had been killed, a large local file was copied from the beginning | Measuring |
| Messages told other computers where the offered folder is on this one | Looking at the messages |
| `build-release.ps1` replaced the installer of an older version in `dist` with one left in the build folder | Comparing the files |

**In version 1.1.0, still in it and fixed since**

| Defect | Found by |
|---|---|
| *When files change* did nothing for 15 minutes after an analysis or a look at its results, and the log did not say so | User report |
| A source folder that was replaced, or deleted and created again, was never watched again | Trying it with the finished program |
| Changes made while OneSync was not running were not noticed | Trying it with the finished program |
| A file could be copied while a program was still writing it. The incomplete copy stayed until the next change | Trying it with the finished program |
| A locked file held up a job for minutes, and a server that did not answer held up all jobs | Trying it with the finished program |
| With a pause of minutes, a job never started if one file kept changing | Trying it with the finished program |
| After an error of the operating system's reports, a folder was no longer watched | Reading the code |
| Temporary and excluded files, and OneSync's own copies, led to unnecessary synchronizations | Reading the code |

**In version 1.1.0, before it was finished**

| Defect | Found by |
|---|---|
| The list drew all its rows instead of only the visible ones. An analysis of 100,000 files took ten times as long | 100,000 files |
| In a small window with several messages, the tabs above the list could not be reached | Languages |
| After two sessions in which the window stayed maximized, *Restore* no longer brought back its last size | Reading the code |
| The first message in the log window could appear twice | Looking at the screenshots |
| When the window appeared, its content was first drawn in a smaller size and then jumped | Looking at pictures of the start |

**In version 1.0.0, still in it and fixed in 1.1.0**

| Defect | Found by |
|---|---|
| An inclusion rule with the name of a folder, such as `Photos`, found only a folder at the top, and did not take the files in it along | Engine |
| An inclusion rule with a path and wildcards, such as `\Photos\*.jpg`, found nothing, because OneSync did not look into the folder | Engine |
| OneSync starts hidden at logon. If somebody opened it before it was ready, its window never came | Finished files, on a busy computer |
| A folder chosen in the Explorer menu while OneSync was still starting was ignored | Reading the code |
| `-setcur_job` was ignored unless OneSync was running already | Reading the code |

**In version 1.0.0, before it was finished**

| Defect | Found by |
|---|---|
| After a question had been answered, it stayed on the screen, and every further click failed with "This message cannot be answered that way" | User report |
| *When files change* did nothing as long as one of the folders did not exist, and missed changes made while a folder was away | Automatic starts |
| Changes in the first second after the start were missed | Engine, under load |
| A card put into a card reader would not have been noticed, because the drive letter exists without a card | Reading the code |
| When copying several files at once failed, the message said "Cancelled" instead of the reason | Engine |
| An unfinished copy stayed on the disk for a day after the program had been killed | 5 GB |
| An old version saved to another folder could be left half written under its final name | Reading the code |
| `OneSync.exe -s ... -e` always returned exit code 0, and unknown options were ignored | Life cycle |
| A job named twice on the command line ended the console program with an error | Console program |
| Scheduled tasks opened a black window | Window: Windows |
| Notifications did not appear unless OneSync was installed | Life cycle |
| Uninstalling left the entry in the Explorer menu behind | Reading the installer |
| A problem with a whole folder was reported twice | Engine |

## Not tested

- **A real Windows service.** Setting it up with and without a password, the dialog of Windows for the password, its start after a restart of the computer, and an update while it is running. What it does was tested with `onesync-cli --daemon`, and what the installer asks for with a stand-in.
- **Running the installer:** a new installation, updating an installed version 1.3.3, uninstalling, and the icons on the desktop and in the start menu, because OneSync is in use on this computer. That settings and history of version 1.3.3 are used as they are was tested without the installer. `tests\release.ps1` tests the rest on a computer without OneSync.
- **How the finished program opens its window:** splash screen, maximized, restored. Nothing in it has changed since version 1.3.3.
- **One file of 5 GB and 100,000 files** were not repeated for version 1.4.0. The times under [Speed and memory](#speed-and-memory) are those of older versions.
- **The translations** were not reviewed by native speakers. The tests only show that they are complete.
- **Other languages than English in the windows.** In version 1.4.0, only English was looked at. The script that looks for cut-off and overlapping texts was run in English only. Pictures of two windows in Arabic were looked at. Before the new appearance, these languages had never been checked in the windows either: Chinese (both), Polish, Portuguese (both), Romanian, Russian, Serbian, Slovak, Slovenian, Swedish, Thai, Turkish, Ukrainian, Uzbek (both) and Vietnamese. `tests\languages.ps1 <code>` checks one language, `-All` all of them.
- **Real removable drives and card readers,** and starting a job when one is connected. Unplugging and recognizing a drive by its serial number were tested with a virtual disk. OneSync keeps the watched folder open, so Windows may refuse to remove a drive safely until OneSync is closed.
- **Real networks and providers.** SFTP, WebDAV, S3 and the direct transfer between two computers with OneSync were only tried on one computer, partly over a simulated slow line. Real cloud providers, firewalls and lines that lose data are untested.
- **SSDs and hard disks separately,** and sharing data on ReFS. This computer has one RAID volume with NTFS.
- **Another computer:** network folders were tested through a share of the same computer, not with a different user name and password. The locks for folders that several computers synchronize were simulated on one computer.
- **Several screens, and scaling other than 100 %.** The layout was tested at 1280 × 657, which is what a screen of 1920 × 1080 leaves at 150 %. The splash screen was drawn at 150 and 200 % and looked at, but not shown by Windows at these sizes.
- **Animations in Windows.** They are switched off on this server, as is usual for Remote Desktop. The splash screen moves all the same. Its fading in and out, which needs them, was only tried in a small program of its own.
- **Other versions of Windows** than Windows Server 2022.
- **Installing without being an administrator.** The question of Windows for administrator rights was not seen, because the tests ran with these rights. An update when somebody else has to enter their password was not tried; a copy for one user then stays and has to be uninstalled by hand.
- **Tasks with a saved password** (*Run whether user is logged on or not*) during an update from version 1.3.0 or older. That such a task keeps working with the old console program was only tried with a task that Windows refused to change for another reason.
- **Linux and macOS:** the engine and the console program compile for both but have never run there. The desktop program was built for Windows only.
- **Logging on to Windows** with *Start OneSync at logon* turned on. Only the entry was checked, and that the hidden window is maximized when it is opened.
- **The menu of the icon** in the notification area.
- **Long-term use:** more than 100,000 files, or running for days.
