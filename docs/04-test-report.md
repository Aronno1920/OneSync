# OneSync 1.2.0: test report

**Result:** all 535 automated checks passed on 28 December 2026, and so did 44 checks of the finished files in `dist`, which include an update from version 1.1.0. Two more of those need a screen and were skipped, because Remote Desktop was not connected: that the splash screen moves and that it is in front of other windows. Both passed with version 1.1.0, and that part has not changed. Some situations could not be tested here, above all real networks, separate SSDs and hard disks, a real removable drive and a second computer. They are listed under [Not tested](#not-tested).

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
| Engine | 219 | 0 | Comparing, deciding, filters, old versions, settings, languages, locks; every way of transferring files, checkpoints, servers; starting by itself; complete synchronizations of temporary folders and test servers |
| Texts | 6 | 0 | Every text that the program uses exists, and every setting has an explanation of its own |
| Console program | 26 | 0 | Options, exit codes, groups, names in other scripts, portable mode, damaged settings, two starts at once, offering a folder |
| Interruption | 9 | 0 | Killing the program while it works, see below |
| Window: review | 25 | 0 | Creating a job, changing directions, conflicts, deletions, filters from the list, finding, selecting, *About OneSync* |
| Window: questions | 17 | 0 | Every way to answer, stop or discard a question |
| Window: options | 35 | 0 | Groups, titles and explanations on all 12 pages; saving, themes, groups of jobs, three folders, export and import, history |
| Window: Windows | 12 | 0 | Typed paths, start at logon, Explorer menu, Task Scheduler |
| Window: filters | 33 | 0 | The two tabs, checking rules and paths, the same result in the analysis and when synchronizing |
| Window: sizes | 27 | 0 | The layout in seven sizes from 860 × 560 to 3840 × 2097 |
| Window: servers | 16 | 0 | The settings for SFTP, WebDAV, S3 and OneSync on another computer; wrong access codes; a synchronization with an offered folder |
| Languages | 47 | 0 | Changing and keeping the language; 150 views each in German, Spanish, Bengali and a test language with longer texts, searched for words that are cut off, overlap or are not translated |
| Life cycle | 23 | 0 | Closing to the notification area, exit, command line, second start, folder dialog |
| Automatic starts | 15 | 0 | At program start, when files change, at intervals, at a set time, when idle |
| One file of 5 GB | 9 | 0 | Copying, killing and continuing |
| 100,000 files | 16 | 0 | Time, memory and the list in the window |
| Finished files | 44, and 2 skipped | 0 | Properties, splash screen and maximized window; both programs with and without installation, the installer, an update from version 1.1.0, uninstalling |

*Languages* was run again after the others. The first time, the script took example addresses such as `server.example.com` in empty fields for texts that had been forgotten. That was corrected in the script; the program stayed the same.

To repeat them:

```powershell
powershell -ExecutionPolicy Bypass -File tests\run-all.ps1 -Full    # the table above
powershell -ExecutionPolicy Bypass -File tests\release.ps1          # the finished files in dist
```

With `-From <older installer>`, the second command also tests the update from that version.

**Servers.** The ignored engine test `real_servers` was run by hand against rclone 1.76 on the same computer, with SFTP, WebDAV and S3: files of all sizes return unchanged, and whole jobs work. SFTP was also tried with OpenSSH for Windows. The automated tests contain small servers of their own that can lose connections, damage data and change files at the wrong moment.

**Transfer engine.** Which way of copying is how fast, and what follows from it, is in [05-transfer-engine.md](05-transfer-engine.md).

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
| Every text is translated, and the language changes without a restart | `every_translation_is_complete_and_has_the_same_values`, `everything_follows_the_choice_and_keeps_it`, *Languages* |
| Longer texts fit | *Languages*, in the usual and in the smallest window |
| The window starts maximized and has the usual buttons. Restored or moved, it stays that way | *Finished files*, with the installed program |
| A small animated splash screen is shown until the window is ready | *Finished files*, with the installed program. `all_words_fit` measures its words in every language, at 100 to 300 % |
| bdSpark is named as the developer | *Finished files* (properties of the programs, list of programs in Windows), *Window: review* (About OneSync) |
| The layout fits every window size, without unnecessary scrolling | *Window: sizes* |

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
| 11. Folders inside each other are refused | `overlapping_and_incomplete_jobs_are_refused` |
| 12. Mass deletion needs a decision | `an_emptied_folder_stops_automatic_runs`, `an_emptied_root_is_reported` |
| 13. Copying never becomes a deletion | `choosing_a_copy_never_deletes`, *Window: review* |
| 14. Unfinished copies are recognized and removed | `unfinished_copies_of_an_earlier_run_are_removed`, *Interruption*, *5 GB* |
| 15. Old versions in another folder are complete or absent | `stopping_while_an_old_version_is_saved_elsewhere` |
| 16. Copies are stored and compared before they get their name | `short_interruptions_and_damage_are_repaired`, `storage_that_never_returns_what_was_written_is_an_error`, `damage_is_noticed`, `every_way_makes_the_same_copy` |
| 17. Only what is certain is continued | `only_parts_that_were_flushed_are_written_down`, `an_interrupted_transfer_continues`, `damaged_remains_are_replaced`, `remains_that_are_gone_are_not_missed`, `a_changed_original_is_transferred_from_the_beginning` |
| 18. Servers are who they claim to be, and connections are encrypted | `ssh_servers_have_to_prove_who_they_are`, `only_protected_addresses` |
| 19. An offered folder needs the access code and shows nothing else | `direct_transfer_stays_within_its_limits`, `hostile_names_are_refused`, *Console program*, *Window: servers* |

## Killing the program

The program was killed 25 times at random moments while it copied, replaced and deleted about 4,600 files. After every kill, each file was read and compared with what it should contain.

- No file was ever half written, lost or duplicated.
- The previous version was always kept or still in place.
- About 4,000 unfinished copies were seen after the kills, more than in version 1.1.0, because small files are now stored in groups. The following starts removed all of them.

The same was done with a file of 5 GB that was just being replaced: the old version stayed in place, the next start completed the new one, and the unfinished copy was removed.

## Speed and memory

| 100,000 files in 1,000 folders, 286 MB | Version 1.1.0 | Version 1.2.0 | Memory in 1.2.0 |
|---|---|---|---|
| First analysis | 0.8 s | 0.9 s | 104 MB |
| Copying everything | 54.9 s | 31.7 s | 167 MB |
| Analysis when nothing changed | 1.3 s | 1.1 s | 191 MB |
| For comparison: `robocopy /MT:4` copying everything | 25.6 s | 26.6 s | 55 MB |

Version 1.2.0 also reads back every copy and compares its checksum, which version 1.1.0 did only on request.

| One file of 5 GB in version 1.2.0 | Time | Memory |
|---|---|---|
| Copying and verifying | 52.9 s | 73 MB |
| Replacing it after the program was killed halfway | 52.3 s | 73 MB |
| For comparison: `robocopy` | 39.4 s | 5 MB |

The times for large files cannot be compared with those of version 1.1.0 (6.3 s and `robocopy` 3.1 s): the disk was much less busy then. A comparison under equal conditions is in the document on the transfer engine.
| Window with 101,020 rows | Time |
|---|---|
| Analysis until the list is shown | 660 ms |
| Jumping to any place in the list | 57 to 67 ms |
| Sorting | 166 to 179 ms |
| Finding | 272 ms |
| Selecting everything | 66 ms |

## Defects found and fixed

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

- **The translations** were not reviewed by native speakers of German, Spanish and Bengali. The tests only show that they are complete and fit into the windows.
- **Real removable drives and card readers,** and starting a job when one is connected. Unplugging and recognizing a drive by its serial number were tested with a virtual disk. OneSync keeps the watched folder open, so Windows may refuse to remove a drive safely until OneSync is closed.
- **Real networks and providers.** SFTP, WebDAV, S3 and the direct transfer between two computers with OneSync were only tried on one computer, partly over a simulated slow line. Real cloud providers, firewalls and lines that lose data are untested.
- **SSDs and hard disks separately,** and sharing data on ReFS. This computer has one RAID volume with NTFS.
- **Another computer:** network folders were tested through a share of the same computer, not with a different user name and password. The locks for folders that several computers synchronize were simulated on one computer.
- **Several screens, and scaling other than 100 %.** The layout was tested at 1280 × 657, which is what a screen of 1920 × 1080 leaves at 150 %. The splash screen was drawn at 150 and 200 % and looked at, but not shown by Windows at these sizes.
- **Animations in Windows.** They are switched off on this server, as is usual for Remote Desktop. The splash screen moves all the same. Its fading in and out, which needs them, was only tried in a small program of its own.
- **Other versions of Windows** than Windows Server 2022.
- **Linux and macOS:** the engine and the console program compile for both but have never run there. The desktop program was built for Windows only.
- **Logging on to Windows** with *Start OneSync at logon* turned on. Only the entry was checked, and that the hidden window is maximized when it is opened.
- **The menu of the icon** in the notification area.
- **Long-term use:** more than 100,000 files, or running for days.
