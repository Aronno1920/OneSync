# OneSync 1.4: feature parity with Allway Sync 22.0.1

The features are those found in [01-allway-sync-analysis.md](01-allway-sync-analysis.md). How each one was checked is in [04-test-report.md](04-test-report.md).

**Class**

- **Essential:** needed to replace Allway Sync for folders on local, network and removable drives.
- **Advanced:** needed for demanding or unattended use.
- **Optional:** convenience.
- **Future:** needs something this version does not have, such as accounts at a cloud provider.

**Status**

- **Tested:** built, and covered by an automated or recorded test.
- **Built:** finished, but never tried in the situation it is meant for. Try it with unimportant files first.
- **No:** not included.

## Summary

| Class | Tested | Built | No |
|---|---|---|---|
| Essential | 31 | 1 | 0 |
| Advanced | 19 | 3 | 1 |
| Optional | 11 | 1 | 3 |
| Future | 0 | 0 | 4 |

The largest gap is cloud storage with a login of the provider, such as Google Drive, OneDrive and Dropbox. SFTP, WebDAV and S3 work since version 1.2.

## Window

| Feature | Class | Status | Note |
|---|---|---|---|
| Job list with status, groups | Essential | Tested | |
| Window always opens maximized; size and position when restored are remembered | Essential | Tested | |
| Layout for every window size | Essential | Tested | From 860 × 560 to 3840 × 2097 pixels |
| Small animated splash screen while the program starts | Optional | Tested | Requirement of the owner |
| Version and developer in *About OneSync*, in the properties of the files and in the list of programs in Windows | Optional | Tested | |
| Folder panels: path, browse, open, settings, amount to copy and delete | Essential | Tested | |
| Direction: all-way, or one-way from any folder, with *Propagate deletions* and *Propagate modifications* | Essential | Tested | |
| Result list: all, new, changed, deleted, unchanged, conflicts, excluded, overridden, failed | Essential | Tested | One continuous list instead of pages, tried with 100,000 entries |
| Change the direction per row or for a selection | Essential | Tested | |
| Questions that wait for a decision | Essential | Tested | |
| Find and sort | Essential | Tested | |
| Never synchronize this file, extension or folder | Essential | Tested | |
| Options window with all settings per application and per job | Essential | Tested | |
| Settings in frames with a title in the border, the same on every page | Essential | Tested | Based on Allway Sync, see section 7 of the [architecture document](02-architecture-and-roadmap.md) |
| Explanation for every setting, tooltips for menus and buttons | Essential | Tested | |
| Add, rename, duplicate and delete jobs; more than two folders | Essential | Tested | |
| Event log in the window and in an SQLite database | Essential | Tested | The database keeps every message. Allway Sync writes a text file with a maximum size |
| Notification area: close to it, messages | Essential | Tested | |
| Menu of the notification area icon | Optional | Built | The menu itself was never clicked in a test |
| Hot keys | Optional | Tested | Same as Allway Sync, except **Esc** for Stop, because Ctrl+C copies text |
| Export and import of settings, profile and single jobs | Optional | Tested | Not compatible with Allway Sync files |
| Entry in the Explorer context menu | Optional | Tested | |
| Usage statistics | Optional | Tested | |
| Light and dark appearance | Optional | Tested | Replaces skins, logo and toolbar settings |
| Several languages, chosen in the options without a restart | Essential | Tested | 45: the 44 of Allway Sync, and Bengali. The translations were not reviewed by native speakers. The installer speaks English, German and Spanish |
| Languages written from right to left | Optional | Tested | Arabic and Hebrew, with a mirrored window |
| Free edition and Pro activation without a connection | Optional | Tested | The free edition works for 10 days. That of Allway Sync is limited by the monthly volume |
| Check for updates | Optional | No | Nothing to update from |

## Synchronizing

| Feature | Class | Status | Note |
|---|---|---|---|
| Analysis that changes nothing, then synchronization | Essential | Tested | |
| Two or more folders per job | Essential | Tested | |
| Telling deleted files from new ones | Essential | Tested | |
| Conflicts: newest version proposed, the other one kept | Essential | Tested | |
| Inclusion and exclusion filters | Essential | Tested | Two tabs. All examples of the Allway Sync manual give the same result |
| Unusable filters are refused with the reason | Essential | Tested | |
| Filter conditions: size, time, attributes, kind of change | Advanced | Tested | |
| Copy filters from job to job | Optional | Tested | As a whole list, not single filters |
| Old versions: hidden folder, Recycle Bin, other folder, none | Essential | Tested | |
| Keep old versions for a number of days or synchronizations | Essential | Tested | |
| Reactions to warnings and errors, separately for manual and automatic runs | Essential | Tested | |
| Automatic retries | Essential | Tested | |
| Safe to interrupt at any moment | Essential | Tested | |
| Ignore a difference of exactly one hour | Advanced | Tested | |
| Copy file permissions | Advanced | Tested | |
| Path variables such as `<date>` and `%USERPROFILE%` | Advanced | Tested | |
| Locks for folders that several computers synchronize | Advanced | Tested | Simulated on one computer |
| Commands before, after and on error, with variables | Advanced | Tested | |
| Copy files that other programs have locked | Advanced | Tested | Needs administrator rights, as Windows makes shadow copies only for them. Otherwise such files are reported and copied next time |
| Detect renamed files | Optional | No | Allway Sync has no such feature either |

## Places

| Feature | Class | Status | Note |
|---|---|---|---|
| Local folders | Essential | Tested | Including long paths and names in any script |
| Network folders | Essential | Tested | Through a share of the same computer |
| Network folders with another user name and password | Advanced | Built | |
| Removable drives, recognized by serial number | Essential | Built | Tested with the serial number of a fixed disk; no removable drive was available |
| SFTP | Advanced | Tested | Password or key file. With OpenSSH and rclone on the same computer |
| FTP and FTPS | Advanced | No | Left out: FTP sends passwords and files without encryption. SFTP takes its place |
| WebDAV | Advanced | Tested | With rclone on the same computer. Only over HTTPS |
| Amazon S3 and compatible | Advanced | Tested | With rclone on the same computer, not with a real provider. Large files in parts, in both directions |
| Google Drive, OneDrive, Dropbox, Box | Future | No | Each needs a program registration at the provider, made by the owner of OneSync |
| Azure Blob, Google Cloud Storage | Future | No | |
| Phones and cameras (MTP) | Future | No | |
| Compressed or encrypted storage, single zip archive | Future | No | |
| Discontinued services: Amazon Cloud Drive, ActiveSync, Allway Cloud and others | Optional | No | |

## Automation

| Feature | Class | Status | Note |
|---|---|---|---|
| At intervals | Essential | Tested | |
| When files change | Advanced | Tested | Also what changed while OneSync was closed or a drive was away. Files that are still being written follow when they are complete |
| When a removable drive is connected | Advanced | Built | |
| When the computer is idle | Advanced | Tested | |
| When OneSync starts | Advanced | Tested | |
| When OneSync exits | Advanced | Tested | |
| At a set time: daily, weekly, monthly | Advanced | Tested | |
| Windows Task Scheduler | Advanced | Tested | Without a window |
| Start with Windows | Advanced | Tested | The entry was checked, without logging on again |
| Command line of Allway Sync | Advanced | Tested | |
| Second program without a window, for scripts | Advanced | Tested | |
| Windows service | Advanced | Built | Also shows its jobs in the window and lends it shadow copies. What it does was tested with `onesync-cli --daemon`, which works in the same way |
| Portable on a USB drive | Optional | Tested | On a local disk |

## Not in Allway Sync

| Feature | Status |
|---|---|
| Protection against mass deletion | Tested |
| Compare checksums after copying | Tested |
| Several files at the same time, with a number that OneSync finds by measuring | Tested |
| Large files in parts, continued after an interruption | Tested |
| Only changed parts of large files are sent to servers | Tested |
| Speed limit for all jobs together, also only at certain times | Tested |
| Independent jobs run at the same time, up to a limit that can be set; those that change the same folder wait for each other | Tested |
| Checking the contents of files that are already synchronized, and which side is damaged | Tested |
| Copying once from the command line, without a job | Tested |
| Encrypted direct transfer between two computers with OneSync | Tested on one computer |
| History of all runs | Tested |
| Filters described in words, and a check what happens to a certain path | Tested |
| The filter responsible for every excluded item | Tested |

## Deliberate differences

| Subject | Allway Sync | OneSync | Reason |
|---|---|---|---|
| Window at the start | As the user left it, if that option is on | Always maximized | Requirement of the owner |
| More than half of all files would be deleted, or a folder is suddenly empty | No special case known | Asks; automatic runs stop | An empty drive or share must not empty the others |
| Drive or folder missing, started by hand | Skip | Ask | The user is there and can connect it |
| "Folders differ by more than 50 %" | Always | From 10 files on | Pointless for a handful of files |
| Copy from a folder that does not have the file | Not documented | Refused, with a hint | Would otherwise be a hidden deletion |
| Old versions | Set by the user | Kept for 30 days unless changed | Safe without any setup |
| Folder name without `\` as an inclusion filter | Not documented | Found at any depth, with everything in it | The same as for exclusion filters |
| Several warnings of the same kind | One message each | One message for all | Fewer clicks |
| Service folder | `_SYNCAPP` | `_ONESYNC` | OneSync ignores both. Allway Sync does not know `_ONESYNC`: exclude it there if both programs work on the same folder |

Where the documentation of Allway Sync leaves its behaviour open, OneSync takes the more cautious reading. These cases are listed under *Uncertain behaviour* in the analysis.
