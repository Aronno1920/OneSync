# Transfer engine: design and measurements

OneSync decides for every file how to copy it. This document describes the ways it can choose from, the rules for choosing, what protects the data, and the measurements behind the rules. It also says where there is no measurement.

The code is in `crates/onesync-core/src/transfer`. It knows nothing about jobs or windows. A new kind of storage implements the trait `Storage`; parts, checkpoints and verification then work with it as far as it supports them.

## How a file is copied

1. **Staging.** The contents go to a temporary name in the destination folder. The old version stays untouched.
2. **Settling.** OneSync waits until the copy is really on the disk. If *Verify every copied file* is on, it is read back, past the file cache, and its BLAKE3 checksum is compared with that of the original. Small files settle in groups, because waiting for the disk once per group costs much less than once per file.
3. **Publishing.** The copy replaces the old version in one step.

If the original changes meanwhile, the copy is discarded. If anything fails, the old version is still there. The rules are in section 4 of the [architecture document](02-architecture-and-roadmap.md).

## Which way is chosen

| Situation | Way |
|---|---|
| Both on the same volume, which can share data between files (ReFS on Windows, Btrfs or XFS on Linux), from 64 KB | The copy shares the data of the original. Nothing is read or written |
| Local or network folder, up to 1 MB | In one piece, several files at the same time |
| Local disks, from 32 MB | 2 parts of 32 MB at the same time (SSD 4, removable drive 1), past the file cache |
| Local disks, 1 to 32 MB | Parts of 4 MB, one after the other, through the file cache |
| To or from a network share | 4 parts of 4 MB at the same time. Windows adds SMB 3 and Multichannel by itself |
| Within one file server | Copy function of the system: the server copies without sending the data over the network |
| SFTP | Parts over up to 4 connections. OpenSSH on Windows accepts only one writer per file |
| S3 | Multipart upload with 8 MB or more per part, 8 at the same time; downloads in parts too |
| WebDAV | From beginning to end for uploads, in parts for downloads if the server supports ranges |
| OneSync on another computer | Parts of 4 MB, 8 at the same time over 4 connections |

**Number of small files at the same time.** The first guess depends on the disks (2 for hard disks, 8 for SSDs and shares, 4 if Windows does not say). While copying, OneSync measures whether more or fewer are faster and adjusts the number, up to 32 for SSDs and shares, 16 for unknown disks and 8 for hard disks. Pauses, stops and the speed limit do not count.

**Limits.** All buffers together use at most an eighth of the free memory. With one processor, no more than four files are copied at the same time.

**Own choice.** *Options > Transfers* overrides the way, the number of files and parts, their size and the use of the file cache. The log level *Everything* names the way that was chosen.

## Interruptions

- **Short ones** within a file: a failed request is repeated up to 6 times, with pauses that grow from 0.2 to 10 seconds. What lasts longer follows the settings of the job under *Warnings and errors*.
- **Long ones,** including crashes: from 16 MB on, a checkpoint is written every 5 seconds. It lists the parts that have reached the disk, with their checksums. The next run checks that the original is the same version and that the unfinished file is still there, and sends only what is missing.
- **Changed large files:** for SFTP, S3 and OneSync on another computer, the checksums of all parts are remembered. If the server can take over parts of the old version, only the changed ones are sent. Up to version 1.3.3 this did not work in jobs: the checksums were never stored, so the whole file was sent. For network shares this is left out: Windows would have to read the old file over the network, and a benefit could not be measured here.

## Measurements

**Conditions.** Windows Server 2022, two Xeon Silver 4208, 128 GB of memory, one RAID volume with NTFS. Windows does not tell which kind of disk it is. Source and destination are on the same volume, and other programs were moving about 100 MB/s all the time, so the ranges are wide. Every value is the median of a whole job including analysis, from start until the data is on the disk. The ways take turns, and the original is read from the disk, not from the cache. "Verified" means that the copy was read back.

To repeat it: `cargo run --release -p onesync-bench -- <from> <to>`.

### One large file on local disks

2 GB, 5 rounds:

| Way | Seconds | Range | Processor time | Memory |
|---|---|---|---|---|
| **OneSync, automatic** | **13.0** | 12.7–15.8 | 1.5 s | 73 MB |
| `robocopy /J` | 13.3 | 12.7–18.4 | 0.6 s | 5 MB |
| `robocopy` | 21.7 | 19.1–22.4 | 0.6 s | 5 MB |
| **OneSync, automatic, verified** | **25.4** | 21.8–25.9 | 2.7 s | 73 MB |
| Copy function of Windows, then verified | 58.7 | 45.7–68.4 | 5.2 s | 11 MB |

- OneSync is as fast as `robocopy /J`; the difference is smaller than the variation. It uses more memory and processor time, and has the checksums of the original in return.
- Verification doubles the time, because the same disk has to read everything once more.
- **What decides is the size of a single request,** not the number of threads. Past the file cache, with 2 GB and one reader and one writer: 1 MB per request took 53 s, 4 MB 33 s, 16 MB 14 to 16 s, 32 MB 14 s, 64 MB 13 s. While its parts were still divided into requests of 4 MB, this engine needed 25 to 35 s.
- Going past the file cache was faster for large files with every program. For small ones it was not tried, because Windows would have to wait for the disk after each file.

### Many small files on local disks

10,000 files with 138 MB, 3 rounds:

| Way | Seconds | Range |
|---|---|---|
| **OneSync, automatic** | **2.9** | 2.9–6.7 |
| OneSync, automatic, verified | 3.3 | 3.3–3.7 |
| `robocopy /MT:8` | 4.0 | 4.0–4.4 |
| `robocopy /MT:32` | 4.7 | 4.3–5.0 |

An earlier series with fixed numbers of files at the same time (5 rounds): 32 files 3.2 s, 16 files 3.2 s, automatic 3.3 s, 8 files 3.6 s, 4 files 4.3 s, 2 files 7.2 s, 1 file 11.4 s. OneSync 1.1 copied four files at a time and needed 1.5 to 2.2 times as long as `robocopy /MT:4`.

### Network share

A share of the same computer (SMB 3.1.1, `\\localhost`), so without a real network. 3 rounds:

| 1 GB in one file | Seconds | Range | | 5,000 files, 69 MB | Seconds | Range |
|---|---|---|---|---|---|---|
| **OneSync, automatic** | **7.1** | 5.0–8.1 | | `robocopy /MT:32` | 16.6 | 15.2–18.0 |
| Copy function of Windows | 7.1 | 6.8–8.2 | | **OneSync, automatic** | **17.4** | 16.7–20.6 |
| `robocopy` | 7.3 | 7.2–8.5 | | `robocopy /MT:8` | 18.0 | 16.4–18.5 |
| OneSync, verified | 7.6 | 7.6–8.5 | | OneSync, verified | 21.2 | 18.1–22.3 |

None of these differences is larger than the variation.

### SFTP and OneSync's own transfer

A protocol of one's own is only justified by a measurable benefit. Both were compared on one computer, over a simulated line with a certain delay and bandwidth. SFTP used the OpenSSH server of Windows. 1,000 small files have 14 MB. Seconds, median of 3 rounds:

| Line | What | SFTP | OneSync | SFTP, verified | OneSync, verified |
|---|---|---|---|---|---|
| No delay, no limit | Small files to the server | 1.6 | 1.0 | 1.7 | 1.0 |
| No delay, no limit | 256 MB to the server | 3.2 | 2.0 | 5.1 | 2.6 |
| No delay, no limit | Small files from the server | 2.0 | 1.0 | 1.9 | 1.0 |
| No delay, no limit | 256 MB from the server | 1.6 | 2.0 | 1.8 | 2.2 |
| 20 ms there and back, 1000 Mbit/s | Small files to the server | 6.6 | 2.8 | 11.1 | 2.9 |
| 20 ms there and back, 1000 Mbit/s | 256 MB to the server | 6.9 | 2.9 | 10.7 | 4.9 |
| 20 ms there and back, 1000 Mbit/s | Small files from the server | 6.5 | 3.5 | 6.5 | 3.5 |
| 20 ms there and back, 1000 Mbit/s | 256 MB from the server | 3.4 | 2.8 | 3.6 | 3.1 |
| 20 ms, 100 Mbit/s | Small files to the server | 6.9 | 3.1 | 11.5 | 3.1 |
| 20 ms, 100 Mbit/s | 128 MB to the server | 13.2 | 11.5 | 24.9 | 12.5 |
| 20 ms, 100 Mbit/s | Small files from the server | 6.6 | 3.7 | 6.6 | 3.8 |
| 20 ms, 100 Mbit/s | 128 MB from the server | 11.9 | 11.5 | 12.0 | 11.7 |
| 100 ms, 100 Mbit/s | Small files to the server | 27.1 | 9.4 | 48.1 | 9.4 |
| 100 ms, 100 Mbit/s | 128 MB to the server | 18.9 | 14.0 | 33.6 | 17.3 |
| 100 ms, 100 Mbit/s | Small files from the server | 20.6 | 9.7 | 20.5 | 9.7 |
| 100 ms, 100 Mbit/s | 128 MB from the server | 14.1 | 13.6 | 14.2 | 13.7 |

- **Small files:** OneSync's own transfer is 1.6 to 2.9 times as fast. With verification it is up to 5 times as fast, because the other computer compares the checksums itself, while a copy on an SFTP server has to be sent back.
- **Large files:** with a delay, it is up to 2.4 times as fast on a line with 1000 Mbit/s. With 100 Mbit/s and 20 ms, the line itself is the limit and the difference is small; with 100 ms, OneSync is faster to the server (14.0 against 18.9 s). Without any delay, SFTP is faster from the server (1.6 against 2.0 s).
- The simulated line never loses anything for SFTP, but drops packets of OneSync's own transfer when they would have to wait too long. A real line with losses was not available.
- The measurement also found a trap: OpenSSH for Windows answers read requests of 128 KB or more about five times as slowly as short ones if the way is long. OneSync therefore asks for at most 64 KB at a time, and for many of them at once.

### Two jobs on the same disk

Two jobs that are started together, once taking turns (the default up to version 1.4.0) and once at the same time (the default since then). Source and destination of both are on the RAID volume described above, 5 and 7 rounds:

| What | | All finished after | Range | First job finished after | Memory |
|---|---|---|---|---|---|
| One file of 1 GB each | Taking turns | 14.1 s | 13.4–15.0 | 7.2 s | 74 MB |
| | At the same time | 13.3 s | 12.6–14.6 | 13.2 s | 138 MB |
| 5,000 small files each | Taking turns | 4.6 s | 4.0–6.2 | 2.5 s | 29 MB |
| | At the same time | 3.6 s | 3.3–3.9 | 3.1 s | 35 MB |

- **Taking turns does not save time here.** For large files there is no clear difference, and small files take 28 % more time (35 % in an earlier series). A RAID volume can do several things at once.
- What it does bring: the first job is finished after about half the time with large files, and after about four fifths with small ones. The jobs do not take memory at the same time.
- It is no longer the default, because a job that is started by changes should not have to wait for a long one that has nothing to do with it. *Options > Transfers* switches it on, for example for a single hard disk, which has to move its heads between two jobs. That could not be measured.

### Checking files

Both folders are on the same volume and both are read completely, 5 rounds: one file of 2 GB took 18.2 s (17.5–18.5), which is 225 MB/s for both folders together. 10,000 small files with 138 MB took 2.4 s (2.3–2.9).

Remembering the checksum of every copy costs no measurable time: copying 10,000 small files took 5.2 s (3.9–7.0) with it and 5.3 s (4.1–8.1) without, 12 rounds each.

### Continuing after an interruption

2 GB on local disks, killed halfway, 5 rounds: finished after 8.7 to 11.0 s instead of 11.8 to 12.7 s for the whole file. Between 1.2 and 1.5 GB were written again: the missing half, and what had been written since the last checkpoint.

## Not measured

- **SSD and hard disk separately.** This computer has one volume of an unknown kind. The numbers for SSDs, hard disks and removable drives follow from general experience: a hard disk loses time when it has to jump between files, so it gets fewer at a time. The number of small files corrects itself by measuring.
- **Two jobs on a single hard disk or SSD,** and two jobs on the same file server. That they should take turns there follows from general experience only.
- **Shadow copies for locked files.** Making one took 2 to 3 seconds in single test runs. It was not measured in rounds, because every shadow copy holds back writing on its volume for a moment, and other programs work on this server. A run makes at most one per volume, and only if a file is locked.
- **Checking files on servers.** How long it takes depends on the line, except with OneSync on the other computer, which reads its files itself.
- **Real networks,** local and remote, SMB Multichannel over several network cards, and real S3 or WebDAV providers. rclone took their place on the same computer.
- **Sharing data on ReFS.** There is no such volume here. If it fails, OneSync copies normally.
- **Linux and macOS.** The engine compiles for both but has never run there.

## Not included

- **FTP,** because it usually sends passwords and files without encryption.
- **Azure Blob, Google Drive, OneDrive and Dropbox.** The last three need a registration of the program at the provider.