# OneSync 1.1.0: test report

**Result:** all 395 automated checks passed on 27 December 2026, and so did the 48 checks of the finished files in `dist`, which include an update from version 1.0.0. Some situations could not be tested here, above all a real removable drive and a second computer. They are listed under [Not tested](#not-tested).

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
| Engine | 111 | 0 | Comparing, deciding, filters, old versions, settings, languages, locks; complete synchronizations of temporary folders; the words on the splash screen |
| Texts | 6 | 0 | Every text that the program uses exists, and every setting has an explanation of its own |
| Console program | 21 | 0 | Options, exit codes, groups, names in other scripts, portable mode, damaged settings, two starts at once |
| Interruption | 9 | 0 | Killing the program while it works, see below |
| Window: review | 24 | 0 | Creating a job, changing directions, conflicts, deletions, filters from the list, finding, selecting, *About OneSync* |
| Window: questions | 17 | 0 | Every way to answer, stop or discard a question |
| Window: options | 34 | 0 | Groups, titles and explanations on all 11 pages; saving, themes, groups of jobs, three folders, export and import, history |
| Window: Windows | 12 | 0 | Typed paths, start at logon, Explorer menu, Task Scheduler |
| Window: filters | 33 | 0 | The two tabs, checking rules and paths, the same result in the analysis and when synchronizing |
| Window: sizes | 27 | 0 | The layout in seven sizes from 860 × 560 to 3840 × 2097 |
| Languages | 47 | 0 | Changing and keeping the language; 138 views each in German, Spanish, Bengali and a test language with longer texts, searched for words that are cut off, overlap or are not translated |
| Life cycle | 23 | 0 | Closing to the notification area, exit, command line, second start, folder dialog |
| Automatic starts | 6 | 0 | At program start, when files change, at intervals, at a set time, when idle |
| One file of 5 GB | 9 | 0 | Copying, killing and continuing |
| 100,000 files | 16 | 0 | Time, memory and the list in the window |
| Finished files | 48 | 0 | Properties, splash screen and maximized window; both programs with and without installation, the installer, an update from version 1.0.0, uninstalling |

*Languages* was run again after the others. The first time, one of its scripts had asked the page for something before it was loaded. That was corrected in the script; the program stayed the same.

To repeat them:

```powershell
powershell -ExecutionPolicy Bypass -File tests\run-all.ps1 -Full    # the table above
powershell -ExecutionPolicy Bypass -File tests\release.ps1          # the finished files in dist
```

With `-From <older installer>`, the second command also tests the update from that version.

## Requirements of the owner

They are described in sections 7 to 10 of the [architecture document](02-architecture-and-roadmap.md). Names like `this_one` are engine tests, names in italics are parts of the table above.

| Requirement | Checked by |
|---|---|
| Every setting is in a group and has a title and an explanation | *Window: options* on all 11 pages, *Texts* also for folders and filter rules |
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

## Killing the program

The program was killed 25 times at random moments while it copied, replaced and deleted about 4,600 files. After every kill, each file was read and compared with what it should contain.

- No file was ever half written, lost or duplicated.
- The previous version was always kept or still in place.
- 58 unfinished copies were seen after the kills. The following starts removed all of them.

The same was done with a file of 5 GB that was just being replaced: the old version stayed in place, the next start completed the new one, and the unfinished copy was removed.

## Speed and memory

| 100,000 files in 1,000 folders, 286 MB | Time | Memory |
|---|---|---|
| First analysis | 0.8 s | 102 MB |
| Copying everything | 54.9 s | 144 MB |
| Analysis when nothing changed | 1.3 s | 187 MB |
| For comparison: `robocopy /MT:4` copying everything | 25.6 s | 55 MB |

With many small files, OneSync takes 2.1 times as long as robocopy. It writes every copy under a temporary name, checks it, renames it and records it, so that it can be interrupted at any moment.

| One file of 5 GB | Time | Memory |
|---|---|---|
| Copying | 6.3 s | 8 MB |
| For comparison: `robocopy` | 3.1 s | 5 MB |

| Window with 101,020 rows | Time |
|---|---|
| Analysis until the list is shown | 763 ms |
| Jumping to any place in the list | 55 to 63 ms |
| Sorting | 164 to 165 ms |
| Finding | 270 ms |
| Selecting everything | 60 ms |

## Defects found and fixed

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
- **Removable drives and card readers,** and starting a job when one is connected. Recognizing a drive by its serial number was tested with a fixed disk.
- **Another computer:** network folders were tested through a share of the same computer, not with a different user name and password. The locks for folders that several computers synchronize were simulated on one computer.
- **Several screens, and scaling other than 100 %.** The layout was tested at 1280 × 657, which is what a screen of 1920 × 1080 leaves at 150 %. The splash screen was drawn at 150 and 200 % and looked at, but not shown by Windows at these sizes.
- **Animations in Windows.** They are switched off on this server, as is usual for Remote Desktop. The splash screen moves all the same. Its fading in and out, which needs them, was only tried in a small program of its own.
- **Other versions of Windows** than Windows Server 2022.
- **Linux and macOS:** the engine and the console program compile for Linux but have never run there. The desktop program was built for Windows only.
- **Logging on to Windows** with *Start OneSync at logon* turned on. Only the entry was checked, and that the hidden window is maximized when it is opened.
- **The menu of the icon** in the notification area.
- **Long-term use:** more than 100,000 files, or running for days.
