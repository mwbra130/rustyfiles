<p align="center">
  <b>English</b> ·
  <a href="docs/readme/README.zh-CN.md">简体中文</a> ·
  <a href="docs/readme/README.zh-TW.md">繁體中文</a> ·
  <a href="docs/readme/README.ja.md">日本語</a> ·
  <a href="docs/readme/README.de.md">Deutsch</a> ·
  <a href="docs/readme/README.hi.md">हिंदी</a> ·
  <a href="docs/readme/README.ml.md">മലയാളം</a> ·
  <a href="docs/readme/README.gu.md">ગુજરાતી</a> ·
  <a href="docs/readme/README.es.md">Español</a> ·
  <a href="docs/readme/README.fr.md">Français</a> ·
  <a href="docs/readme/README.ar.md">العربية</a> ·
  <a href="docs/readme/README.fa.md">فارسی</a> ·
  <a href="docs/readme/README.pt-BR.md">Português (Brasil)</a> ·
  <a href="docs/readme/README.ru.md">Русский</a> ·
  <a href="docs/readme/README.tr.md">Türkçe</a> ·
  <a href="docs/readme/README.ko.md">한국어</a> ·
  <a href="docs/readme/README.it.md">Italiano</a> ·
  <a href="docs/readme/README.pl.md">Polski</a> ·
  <a href="docs/readme/README.uk.md">Українська</a> ·
  <a href="docs/readme/README.id.md">Bahasa Indonesia</a> ·
  <a href="docs/readme/README.vi.md">Tiếng Việt</a> ·
  <a href="docs/readme/README.nl.md">Nederlands</a> ·
  <a href="docs/readme/README.uz.md">Oʻzbekcha</a>
</p>

<img alt="rustyfiles: a file manager for Windows and macOS that never freezes. Written in Rust. Drawn as a rustyfiles window on a folder of 100,000 files, opened in 105 ms" src="docs/readme/cover.png" width="100%">

<p align="center">
  <b>A file manager that never waits on the disk.</b><br>
  Tabs, dual panes, archives that open like folders and a preview on <kbd>Space</kbd>.<br>
  Written from scratch in Rust, for Windows and now macOS.
</p>

<table align="center">
  <tr>
    <td align="center" width="25%"><h3>0.1 s</h3>to open a folder of 100,000 files<br><sub>File Explorer: 1.15 s</sub></td>
    <td align="center" width="25%"><h3>17×</h3>faster copying of 10,000 small files<br><sub>1.0 s, File Explorer: 17 s</sub></td>
    <td align="center" width="25%"><h3>0.02 s</h3>to send 20,000 files to the Recycle Bin<br><sub>Windows' own engine: 2.3 s</sub></td>
    <td align="center" width="25%"><h3>10×</h3>faster RAR than the official UnRAR<br><sub>our own engine, rarchive</sub></td>
  </tr>
</table>

<p align="center">
  <a href="https://github.com/gelenmedya/rustyfiles/releases/latest"><img alt="Latest version" src="https://img.shields.io/github/v/release/gelenmedya/rustyfiles?label=download&labelColor=232326&color=ff6a1a"></a>
  <a href="https://github.com/gelenmedya/rustyfiles/releases"><img alt="Downloads" src="https://img.shields.io/endpoint?url=https%3A%2F%2Fraw.githubusercontent.com%2Fgelenmedya%2Frustyfiles%2Fbadges%2Fdownloads.json"></a>
  <img alt="Windows 11, x64 and ARM64" src="https://img.shields.io/badge/Windows_11-x64_%7C_ARM64-3d3d44?labelColor=232326">
  <img alt="macOS 26 on Apple silicon and Intel, beta" src="https://img.shields.io/badge/macOS_26-Apple_silicon_and_Intel_(beta)-3d3d44?labelColor=232326">
  <img alt="Linux, x86-64 and ARM, beta" src="https://img.shields.io/badge/Linux-x86--64_%7C_ARM_(beta)-3d3d44?labelColor=232326">
  <a href="https://github.com/gelenmedya/rustyfiles/releases/latest"><img alt="Every release is scanned on VirusTotal: the reports are linked at the end of its notes" src="https://img.shields.io/badge/VirusTotal-every_release_scanned-3d3d44?labelColor=232326"></a>
  <a href="LICENSE"><img alt="MIT license" src="https://img.shields.io/badge/license-MIT-3d3d44?labelColor=232326"></a>
</p>

<p align="center">
  <a href="https://github.com/gelenmedya/rustyfiles/releases/latest/download/rustyfiles-win-Setup.exe"><img alt="Download for Windows" src="https://img.shields.io/badge/Download_for_Windows-FF6A1A?style=for-the-badge&logo=windows11&logoColor=white"></a>
  <a href="https://github.com/gelenmedya/rustyfiles/releases/latest/download/rustyfiles-mac.dmg"><img alt="Download for macOS (beta)" src="https://img.shields.io/badge/Download_for_macOS_(beta)-232326?style=for-the-badge&logo=apple&logoColor=white"></a>
  <a href="#linux-beta"><img alt="Linux (beta)" src="https://img.shields.io/badge/Linux_(beta)-232326?style=for-the-badge&logo=linux&logoColor=white"></a>
  <a href="https://sourceforge.net/projects/rustyfiles/"><img alt="Download from SourceForge" src="https://img.shields.io/badge/SourceForge-232326?style=for-the-badge&logo=sourceforge&logoColor=white"></a>
  <br>
  <a href="https://rustyfiles.com"><img alt="Website" src="https://img.shields.io/badge/rustyfiles.com-232326?style=flat-square&logo=googlechrome&logoColor=white"></a>
  <a href="https://discord.gg/rustyfiles"><img alt="Join the Discord" src="https://img.shields.io/badge/Discord-5865F2?style=flat-square&logo=discord&logoColor=white"></a>
  <a href="https://www.youtube.com/@rustyfilesapp"><img alt="Videos on YouTube" src="https://img.shields.io/badge/YouTube-FF0000?style=flat-square&logo=youtube&logoColor=white"></a>
  <a href="https://github.com/sponsors/gelenmedya"><img alt="Sponsor on GitHub" src="https://img.shields.io/badge/Sponsor-EA4AAA?style=flat-square&logo=githubsponsors&logoColor=white"></a>
  <a href="https://www.buymeacoffee.com/ozerguzel"><img alt="Buy me a coffee" src="https://img.shields.io/badge/Buy_me_a_coffee-FFDD00?style=flat-square&logo=buymeacoffee&logoColor=black"></a>
  <br>
  <sub>Made by one person. If rustyfiles becomes your everyday file manager, please consider supporting it.</sub>
</p>

<table align="center">
  <tr>
    <td align="center" width="33%"><a href="https://youtu.be/u8-pM4Z0uuM"><img alt="Watch on YouTube: rustyfiles: a file manager that never freezes" src="https://i.ytimg.com/vi/u8-pM4Z0uuM/hq720.jpg" width="100%"></a><br><sub>▶ rustyfiles: a file manager that never freezes</sub></td>
    <td align="center" width="33%"><a href="https://youtu.be/s_hrGTgY_U8"><img alt="Watch on YouTube: hyperglass: real glass refraction on Windows 11" src="https://i.ytimg.com/vi/s_hrGTgY_U8/hq720.jpg" width="100%"></a><br><sub>▶ hyperglass: real glass refraction on Windows 11</sub></td>
    <td align="center" width="33%"><a href="https://youtu.be/p0FouRZhftk"><img alt="Watch on YouTube: the dock, ferry, hypertask and more: the rustyfiles tools" src="https://i.ytimg.com/vi/p0FouRZhftk/hq720.jpg" width="100%"></a><br><sub>▶ the dock, ferry, hypertask and more: the rustyfiles tools</sub></td>
  </tr>
</table>

> [!WARNING]
> **Microsoft Defender and some other antivirus programs may flag the download as a trojan (for example "Trojan:Win32/Wacatac.B!ml" or "Trojan:Win32/Malgent").
> This is a false positive.** It is a machine-learning guess about the small launcher that the installer (Velopack) puts next to the
> app. Since 1.1.6 that launcher is our own, built from this repository (`crates/rf-launcher`), in the installer, the portable zip and
> every updated copy. We are still waiting for a code-signing certificate from SignPath Foundation to sign every release. The files have
> been reported to Microsoft. Details and updates are in [#1200](https://github.com/gelenmedya/rustyfiles/issues/1200) and [#3698](https://github.com/gelenmedya/rustyfiles/issues/3698). If Defender or your browser removes the download, try the [SourceForge mirror](https://sourceforge.net/projects/rustyfiles/): several people report that the same release downloads there without the warning.

> [!IMPORTANT]
> **Get rustyfiles only from this repository's [Releases](https://github.com/gelenmedya/rustyfiles/releases), from
> [rustyfiles.com](https://rustyfiles.com) (which links here), from its [Scoop bucket](https://github.com/gelenmedya/scoop-rustyfiles) or from its [SourceForge mirror](https://sourceforge.net/projects/rustyfiles/).**
> Installed copies update themselves from Releases. Sites such as rustyfiles.org and copies of this repository under other accounts
> are not mine, and the download rustyfiles.org offered was not our file. Nobody from rustyfiles will ask you to paste a command into
> PowerShell or the Run box to install or fix it: a comment or message that does is malware. GitHub shows each release file's SHA-256
> next to it, and every release's notes end with its VirusTotal scans.
> There is no rustyfiles group or channel on Telegram: one that offers a "beta" there is not ours. Outside GitHub, find us on [Discord](https://discord.gg/rustyfiles), [X](https://x.com/rustyfilesapp), [Reddit](https://www.reddit.com/r/rustyfilesapp/) and [YouTube](https://www.youtube.com/@rustyfilesapp).

<p align="center">
  <a href="https://trendshift.io/repositories/346358?utm_source=trendshift-badge&amp;utm_medium=badge&amp;utm_campaign=badge-trendshift-346358"><img alt="rustyfiles on Trendshift: repository of the day" src="https://trendshift.io/api/badge/trendshift/repositories/346358/daily" width="250" height="55"></a>
  <a href="https://trendshift.io/repositories/346358?utm_source=trendshift-badge&amp;utm_medium=badge&amp;utm_campaign=badge-trendshift-346358"><img alt="rustyfiles on Trendshift: Rust repository of the day" src="https://trendshift.io/api/badge/trendshift/repositories/346358/daily?language=Rust" width="250" height="55"></a>
</p>

<table>
  <tr>
    <td width="33%" valign="top">
      <b>Never waits on the disk</b><br>
      Listing, icons, thumbnails, the context menu and every copy run off the window's thread.
      A slow network share or a folder of 100,000 files can't freeze it.
    </td>
    <td width="33%" valign="top">
      <b>Explorer's work, done faster</b><br>
      Tabs, dual panes, archives as folders, a name index for instant search, bulk rename, undo,
      and its own copy engine: 17 times faster than File Explorer on small files.
    </td>
    <td width="33%" valign="top">
      <b>Free and yours</b><br>
      No account, no ads, nothing sent anywhere. MIT licensed, every line here to read.
      Updates install quietly in the background.
    </td>
  </tr>
</table>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/readme/projects-dark.png">
  <img alt="rustyfiles showing a Projects folder in details view, with tabs, a breadcrumb bar and pinned folders in the sidebar; the window is glass over the desktop's wallpaper" src="docs/readme/projects-light.png" width="100%">
</picture>

<sub>Windows, with the HyperGlass backdrop, GPU only (Settings › Appearance › Glass and transparency). The default is Mica, as in Explorer.</sub>

## How fast

<img alt="Opening folders: rustyfiles against File Explorer, Files, Arke and Sigma" src="docs/readme/compare-speed.png" width="100%">

A folder of 100,000 files opens in 101 ms while rustyfiles runs in the background (Settings › rustyfiles and Windows), and in 237 ms from a
cold start of the app; File Explorer takes 1.15 s. rustyfiles was the fastest of every file manager we measured, Arke included,
on every folder, both from a cold start and while running in the background. The numbers come from the speed test built into
the app, Settings › System › Diagnostics, so you can check them on your own PC.

<details>
<summary><b>Every measurement, and how it was taken</b></summary>

#### Opening a folder

Time from starting the app to the folder's list standing still, in a new window. Median of three runs after a warm-up; the folder
and the programs are already in Windows' file cache for every app. "In the background": the app's process was already running, as
rustyfiles, Arke and Files keep it by default (rustyfiles: Settings › rustyfiles and Windows › Keep running in the background when the window is closed). "From scratch":
no process of the app was running.

| Folder | rustyfiles, in the background | rustyfiles, from scratch | File Explorer | [Files](https://files.community) (in the background) | [Arke](https://github.com/Koimsurai/Arke), in the background | Arke, from scratch | [Explorer++](https://explorerplusplus.com) | [Double Commander](https://doublecmd.sourceforge.io) |
|---|--:|--:|--:|--:|--:|--:|--:|--:|
| Empty folder | **52 ms** | 180 ms | 972 ms | 700 ms | 74 ms | 291 ms | 494 ms | 544 ms |
| 1,000 files | **52 ms** | 195 ms | 1,147 ms | 1,489 ms | 78 ms | 300 ms | 824 ms | 590 ms |
| 10,000 files | **55 ms** | 216 ms | 1,088 ms | 1,707 ms | 84 ms | 313 ms | 1,986 ms | 589 ms |
| 100,000 files | **101 ms** | 237 ms | 1,148 ms | 3,962 ms | 111 ms | 362 ms | 14,913 ms | 1,395 ms |
| 2,000 pictures | **49 ms** | 191 ms | 1,152 ms | 1,401 ms | 51 ms | 302 ms | 839 ms | 548 ms |
| Memory with 100,000 files listed | 52 MB | 63 MB | 87 MB | 278 MB | 73 MB | 66 MB | 226 MB | 140 MB |

[Sigma File Manager](https://github.com/aleksey-hoffman/sigma-file-manager) starts in 346 ms; it can't be told which folder to open,
so it has no row of its own. Measured on one machine (Ryzen 7 9800X3D, 32 GB, NVMe SSD, Windows 11): rustyfiles 1.1.5, Files 4.3 and
Arke 0.12 on 2026-12-08; File Explorer (except the empty folder), Explorer++ and Double Commander on 2026-12-02. Memory is the private working set of the window's
own process (Task Manager's figure); for apps with several processes it counts only that one.

#### A 100,000-file folder that keeps changing

The folder open, one file selected, then about 1,000 files renamed per second in the background
for 5 seconds:

| | |
|---|--:|
| Launch to a listed folder (100,001 files) | 315 ms |
| The list follows the changes | every ~750 ms |
| Re-reading the folder (background thread) | ~70 ms |
| Work on the UI thread per update | 7–8 ms |
| Selection and cursor | stay on the selected file |

Frame times while the same folder is scrolled down and back up for 7.7 s, the selection (and so the
preview pane) moving every half second, about 680 files a second renamed in the background, on a
200 Hz display:

| | median | p95 | p99 | worst |
|---|--:|--:|--:|--:|
| Frame cost on the UI thread | 2.1 ms | 4.6 ms | 7.9 ms | 16.8 ms |
| Time between frames | 3.3 ms | 5.3 ms | 9.9 ms | 17.3 ms |

2,182 frames in 7.7 s; one gap longer than a 60 Hz frame. Measure it yourself with
`RUSTYFILES_TRACE_LIVE=1` and `RUST_LOG=warn,rf_app=info`, and log frames with
`GPUI_FRAME_LOG=frames.tsv`.

#### New tab in an open window

| Folder | Time to a settled list |
|---|--:|
| 1,000 files | ~48 ms |
| 10,000 files | ~46 ms |
| 100,000 files | ~129 ms |

Each extra tab costs about 3 MB of memory (1 tab: ~32 MB, 25 tabs: ~103 MB).

#### Search by file name

rustyfiles keeps a name index of the local drives and answers searches from it. Searching every
subfolder of a user folder with 3.6 million files and folders for "rapor", timed until the results
on screen stopped changing:

| | Time |
|---|--:|
| rustyfiles 0.4 | **0.38 s** |
| File Explorer | 1.8 s (its fastest of 4 runs; the others took 11–32 s) |

The index stores each different name once: a drive with 4.8 million entries but 490 thousand
different names takes 61 MB. A folder watcher keeps it current while rustyfiles runs; between runs,
NTFS's change journal (read without administrator rights) says which folders changed, so a start
lists only those again: 0.2 s for C: here, where a walk takes 30 s. App data, caches,
`node_modules` and `.git` are left out (each can be let in, under Settings › Search › Search in folders); a search
started inside one walks the disk:

| `*.dll` under `C:\Windows` (342,492 items, 116,851 folders, cache warm) | Time |
|---|--:|
| rustyfiles | **7.8 s** |
| `dir /s /b` | 53 s |
| PowerShell `Get-ChildItem -Recurse` | 105 s |

It searches on six background-priority threads, so the rest of the machine stays responsive, and
doesn't follow junctions, which is why it finds 454 fewer duplicates.

#### Preview with Space (DirectLook)

| File | Content ready, from the key press |
|---|--:|
| JPEG, 3840 × 2160 | 24–86 ms |
| Source code, syntax-highlighted | 23–44 ms |
| 7z archive (contents listed) | 19–31 ms |
| MP3 (tags, lyrics) | 27–32 ms |
| H.264 video, 1080p | first frame in 146–185 ms |

#### Archives

Reading RAR with [rarchive](https://github.com/gelenmedya/rarchive), our own engine, against the
official UnRAR (decode and check every CRC, archives in the file cache):

| Archive | UnRAR | rarchive |
|---|--:|--:|
| 1.3 GB, 32 MB dictionary, 195 files | 2.79 s | **0.28 s** (10×) |
| 400 MB solid | 0.95 s | **0.21 s** (4.5×) |
| 400 MB, 520 files | 1.03 s | **0.063 s** (16×) |

#### Copying

<img alt="Copying: rustyfiles against File Explorer, robocopy, FastCopy and TeraCopy" src="docs/readme/copy-speed.png" width="100%">

From one NVMe SSD to another (C: to E:), each tool until it says it is done, median of three:

| | rustyfiles | File Explorer / Files (Windows' engine) | robocopy | FastCopy 5.12 | TeraCopy |
|---|--:|--:|--:|--:|--:|
| 10,000 small files (40 MB) | **1.0 s** | 17.0 s | 3.0 s | 5.1 s | 5.3 s |
| 150 photos and clips (3.3 GB) | **0.70 s** | 1.32 s | 1.11 s | 0.98 s | 3.02 s |
| One 4.3 GB file | 1.53 s | 1.92 s | 1.73 s | **1.35 s** | 3.41 s |
| 10,000 small files to a DRAM-less SSD (exFAT) | 3.9 s | 44.9 s | **3.6 s** | 32.5 s | 17.4 s |

On a spinning disk (also in a USB enclosure) rustyfiles copies one file at a time, as File Explorer does.

#### Deleting and extracting

| | rustyfiles | Windows' engine (File Explorer) |
|---|--:|--:|
| 20,000 files (2.48 GB) to the Recycle Bin | **0.02 s** | 2.3 s |
| Extracting a ZIP of 10,000 files | **3.2 s** | 26.2 s |

The Recycle Bin race is [Arke's own](https://github.com/Koimsurai/Arke/blob/main/docs/benchmarks.md): 20 folders of 1,000 files,
timed from the Delete key until the folder is gone. Arke 0.12 took 22 ms on the same files (median of three; rustyfiles 19 ms).

The copy engine handles name conflicts itself
(replace, skip or keep both), pauses and resumes, can verify every copy byte by byte and can cap its
speed. `rustyfiles copy <items> --to <folder>` runs it from a terminal. The copy test script is
`crates/rf-win/examples/copybench.rs`.

On Windows, `rustyfiles copy` lets Windows handle folders with links by default (`--junctions shell`).
Use `--junctions skip` to leave out directory junctions and list their paths, or `--junctions fail` to stop
before copying if there is one. `--junctions keep` needs a new or empty destination. It creates junctions
to the **original targets**, even when they are inside the source folder. Editing files through either
junction changes the same files. For these three options, choose items with distinct names and a separate
destination. Use paths without linked parent folders. Other kinds of links stop the copy.

All numbers: one machine (Ryzen 7 9800X3D, 32 GB, NVMe SSD, Windows 11), November and December 2026.

</details>

## What it does

- **Browsing.** Tabs you can drag out into a window, saved sessions, dual pane, Details, grid, list,
  column and Photos views, grouping, a preview pane, colour tags, the Shelf, network shares, FTP and SFTP.
- **Files.** Undo and redo, bulk rename, folder sizes on demand, disk usage with a treemap, the full
  Explorer context menu, drag and drop with every other app.
- **Archives.** ZIP, 7z, RAR, tar and ISO open like folders; ZIP, 7z and tar can be edited inside.
- **Cloud.** With the hyperdrive add-on, Google Drive, OneDrive, Dropbox and the other services rclone
  knows open as places in the sidebar and in tabs, and their copies show in the Status Center.
- **Convert.** Right-click › Convert turns pictures, sound, video, documents, tables and archives into
  other formats.
- **Search.** A name index of your drives, and quick search (<kbd>Alt</kbd>+<kbd>Space</kbd>) for
  apps, files, bookmarks and Windows' settings.
- **Windows.** Optionally the default file manager, including <kbd>Win</kbd>+<kbd>E</kbd> and other
  apps' Open and Save dialogs. The Dock, Start and the desktop, even in place of Explorer (that
  last way, the shell mode, is still experimental).
- **49 languages**, following the system's.

<details>
<summary><b>Every feature in detail</b></summary>

**Browsing.** Tabs you can drag to reorder or pull out into a new window; a tab can be pinned and
given a name. Save a window's tabs,
split panes included, as a named session and open it again later. A new tab opens Home or the folder
you are in (Settings › Tabs and windows). Dual pane. Details, grid, list and column views (the list can fill
column by column, as Explorer's does), a Photos view that lays pictures out at their own shapes
(<kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>6</kbd>), compact items like Explorer's compact view, grouping,
a preview pane, search, colour tags, the Shelf, libraries, network shares, FTP and SFTP (a server's
folders open in a tab). Details can be sorted by several columns: <kbd>Shift</kbd>+click a second
heading. Thumbnails are kept on disk, so a folder opens faster the second time (Settings › System › Performance).
A Git status column. Folder sizes on demand: click "Calculate size"; they are remembered across restarts and can
show size on disk. "Show disk usage" on a folder or drive lists what takes the space, biggest first,
next to a treemap you can click through, and finds files with the same content so the extra copies
can go to the Recycle Bin, keeping one of each. Virtual folders such as Libraries and Gallery open in
rustyfiles, and devices Windows lists under This PC (phones over USB or Phone Link) appear under
Devices on the Home page. Cloud folders Windows knows (OneDrive, Proton Drive, Dropbox, MEGA and
others) are in the sidebar.

**Files.** Undo and redo for renames, copies, moves, deleting to the Recycle Bin and folder
flattening. Bulk rename. Duplicate, copy or move to the other pane, and paste copied text or a
picture as a new file. Compare the two panes' folders (<kbd>Shift</kbd>+<kbd>F2</kbd>): what the other
folder lacks, has newer, older or of another size is marked, "Select what's different" selects what to
copy, and "Compare the panes' contents too" reads the files that still look the same. Times two seconds
apart count as the same (FAT keeps them to two seconds), but a FAT or exFAT drive can store local time:
files copied there before a daylight saving change can then show as an hour newer or older. The full Explorer context menu with Send to, drag and drop with Explorer, the
desktop, browsers and Outlook, and drop targets on tabs, pinned folders, folders and programs. Send
files to your other computers with [Ferry](#ferry), and download with [HyperDownload](#hyperdownload).

**Archives.** ZIP, 7z, RAR, the tar family and ISO open like folders, password-protected ZIP, 7z
and RAR included. Add, delete and rename inside ZIP, 7z and tar. Create ZIP, 7z and tar.zst on every
core. Reading is done by [rarchive](https://github.com/gelenmedya/rarchive), our own pure-Rust
engine (also [on crates.io](https://crates.io/crates/rarchive)): it decodes a 1.3 GB WinRAR archive
ten times faster than UnRAR.

**Convert.** Right-click › Convert writes pictures (JPEG, PNG, WebP, AVIF, GIF, ICO, JPEG XL, SVG
and camera RAW in), sound (MP3, AAC, FLAC, WAV, AIFF, OGG, Opus in), video (MP4, sound only, an
animated GIF, a frame as a picture), documents (Markdown, HTML and text to PDF and DOCX; DOCX,
ODT and EPUB to PDF, text, Markdown and HTML; pictures into one PDF, PDF pages to pictures), tables (CSV, TSV, XLSX, ODS, JSON, HTML, Markdown) and archives
(into ZIP, 7z or tar.zst) as other formats, next to the originals. The code is ours; for AAC and video
it uses Windows' own encoders. A middle click on a file opens a ring of the formats it can become;
<kbd>Shift</kbd>+click asks for the format's options (quality, bitrate and so on) and can keep them
as the defaults. `rustyfiles convert <files> --to <format>` does the same from a terminal.

**Windows.** Optionally the default file manager: folders, <kbd>Win</kbd>+<kbd>E</kbd>, This PC
and the Recycle Bin open in rustyfiles. Optionally, other apps' Open, Save and Select folder dialogs
open in rustyfiles too (Settings › rustyfiles and Windows), and a pin button there keeps a start folder for each
app. Pictures and videos opened in Photos or another Store app come with their folder, so its
Previous and Next work. Explorer's `/select,` and `shell:` paths work. Mica, dark mode and the
system accent colour. When a game or a render saturates the GPU, drawing moves to the CPU and back
again without a flicker. Settings has thirteen categories, and Quick setup on Home lists what gets the
most out of rustyfiles, each one click away. Screen readers read the file list, the tabs, the sidebar,
the toolbar and the Open and Save window.

**Commands in the address bar.** As in Explorer: press <kbd>Ctrl</kbd>+<kbd>L</kbd>, type `cmd`,
`powershell`, `wt` or `code .` and press <kbd>Enter</kbd>. The text is first taken as a place (a
path, a drive, `%VAR%`, `shell:`); a folder or file of that name in the open folder always wins.
Only when there is no such place is the first word looked up as a program, the way the Run box does,
and started in the open folder. Nothing is started from a completion, and no administrator rights are
asked for. A switch under Settings › Appearance › Toolbar and address bar turns it off.

**Organizing.** Rules for a folder: conditions on name, extension, kind, size and age, and one action
(move, move into a folder built from a template, rename, or the Recycle Bin). A run by hand shows
every step in a preview and moves nothing before Apply, and a run can be undone. Nothing is deleted
for good and nothing is overwritten. Rules that run by themselves are off by default.

**Search.** Quick search (<kbd>Alt</kbd>+<kbd>Space</kbd>) finds apps, files and folders, browser
bookmarks and Windows' settings pages. What you open often comes first, and what you chose for the
same letters before is the first row.

**Languages.** 49 of them, following the system's display language (or pick one in Settings ›
System). The interface is written in Turkish and English; the other languages started from the Files
community's wording and are machine-translated from there on. Right-to-left names and text read right
to left (thanks to @ialhabbal); in Arabic, Hebrew and Persian the windows are mirrored too, all but
the Dock's islands, and you can choose the side yourself. Corrections are welcome:
each language is one JSON file in `crates/rf-app/locales/`.

</details>

<img alt="rustyfiles showing a folder of Windows' wallpapers in grid view, one of them selected and shown in the preview pane on the right, on the HyperGlass backdrop" src="docs/readme/grid.png" width="100%">

## DirectLook

Select a file and press <kbd>Space</kbd>: video and audio with their own player, images, text and
code, the contents of archives, and a details card for everything else. Arrow keys move through the
folder while it stays open; select two files and press <kbd>Space</kbd> to compare them. Text can be
selected and copied. It runs as its own program, so a heavy video never weighs on the file
manager, and if you turn it on it works in Explorer and on the desktop too (Settings › Previews).

## Ferry

Send files and folders to rustyfiles on your other computers on the same network, the way AirDrop
does: right-click › **Send with Ferry**. Off until you turn it on in Settings › Add-ons › Ferry.

<img alt="Settings › Ferry with two nearby devices, a paired Windows PC with its measured speed and a MacBook with an estimated one; a Windows notification asks whether to accept files from the MacBook, and the status bar shows a transfer at 61 percent" src="docs/readme/ferry.png" width="100%">

<sub>A drawing of Settings › Ferry with invented devices, in the app's own words and layout.</sub>

<details>
<summary><b>How Ferry works</b></summary>

- Encrypted end to end (QUIC with TLS 1.3), straight from device to device: no server, no account,
  nothing leaves your network.
- Pair your devices the way you pair Bluetooth: both show the same six-digit code. A paired device's
  files can arrive without asking; anything else is asked first, in a notification.
- You choose who can see your computer: no one, your paired devices (the default), or everyone for
  ten minutes. While Settings › Ferry is open everyone can see it, so a new device can find it.
- A transfer that breaks off goes on from where it stopped, and every file is checked before it takes
  its name. Received files are marked as downloaded, so SmartScreen asks before a program among them
  runs.
- Each device shows an estimated speed, and **Test speed** measures it both ways in a few seconds.
- The macOS app speaks the same protocol, written down in [docs/nearby-protocol.md](docs/nearby-protocol.md).
  Windows Firewall may ask about Ferry: allow it for private networks.

</details>

## HyperDownload

rustyfiles' own download manager, an add-on: Settings › Add-ons › HyperDownload › **Install**. One
file over many connections at once, paused and resumed where it stopped, torrents and magnet links,
a Downloads page, and videos that play in DirectLook before they have finished. It is a separate
program ([source](https://github.com/gelenmedya/hyperdownload), MIT), downloaded only when you click
Install, checked against its SHA-256 first, and removable at any time.

## Add-ons

Settings › Add-ons has more, installed the same way. Made by us (MIT):

- **hyperdrive**: cloud folders through rclone, Google Drive, OneDrive, Dropbox and the rest
  ([source](https://github.com/gelenmedya/hyperdrive)).
- **hypersnip**: screen snips you mark up before you copy them (arrows, shapes, text, numbers, blur,
  spotlight, crop) and short GIFs ([source](https://github.com/gelenmedya/hypersnip)).
- **HyperTask**: a task manager whose window never hangs, which the Dock can open instead of
  Windows' Task Manager ([source](https://github.com/gelenmedya/hypertask)).
- **RustyEQ**: a tone control for all of Windows, with bass, treble, width and a parametric curve
  ([source](https://github.com/gelenmedya/rustyeq)).
- **inalterm**: a GPU terminal for Windows, experimental ([source](https://github.com/gelenmedya/inalterm)).

Add-ons from the community are listed beside them, each marked Community, with its source. The page
is a store: a list whose rows open for details, with a Themes part that installs a colour theme and
applies it.

## On Windows: HyperGlass (GPU only), the Dock and the desktop

Off by default, each with its own switch. The Dock and the desktop are no longer experimental; the shell
mode, below, still is. Please report what you find. In three of the four ways to run rustyfiles (Settings › rustyfiles and Windows ›
How rustyfiles runs) Explorer keeps running underneath and nothing of Windows is removed or replaced on disk. The
fourth, rustyfiles as the Windows shell (experimental), starts no Explorer at sign-in; a small guard gives Explorer
back if something goes wrong, and uninstalling puts everything back.

<img alt="A desktop with the rustyfiles Dock at the bottom (three islands: Start and search, the pinned and running apps, the tray and the clock), the Dock's Start panel open on the left with pinned apps and recent files, HyperSearch in the middle with the apps found for adobe, and the control centre on the right with Wi-Fi, Bluetooth, Ethernet, the song playing, volume and brightness" src="docs/readme/shell.png" width="100%">

<sub>Start, HyperSearch and the control centre, put together from three screenshots of the same desktop (they don't open all at once).</sub>

<details>
<summary><b>What each part does</b></summary>

- **HyperGlass** (Settings › Appearance › Glass and transparency) is a fifth backdrop: the window's background is glass that
  bends and frosts what is behind it. GPU only: with the CPU renderer, or on a graphics card without
  Direct3D 11, Acrylic is used in its place.
- **The Dock** (Settings › Dock and desktop, one switch) puts three glass islands at the bottom of each
  monitor (or on another edge, if you like) in place of Windows' taskbar: a Start panel and search of
  its own, the running and pinned apps with window previews, the tray icons, a control
  centre and a notification panel. While it is on, a tap of the Windows key opens the Dock's Start and
  <kbd>Alt</kbd>+<kbd>Tab</kbd> opens its switcher.
  Switch the Dock off and Windows' own are back.
- **The desktop** drawn by rustyfiles comes with the Dock: your wallpaper and icons, with an option
  for rounded corners.
- **Dock style** (Settings › Dock and desktop › Dock look): separate islands or one bar, and the apps can sit right beside
  Start and search.
- **HyperIsland** (Settings › Dock and desktop › Apps, off by default): a capsule rises above the middle island to
  show what just changed: the volume, the brightness, the song that started (with a seek bar), a
  headset, the charger, the keyboard language, a USB drive that is safe to remove, and long copies,
  moves and downloads with their progress.
- **Emoji panel and clipboard history.** <kbd>Win</kbd>+<kbd>.</kbd> opens our own panel of emoji,
  kaomoji and symbols, with a search in your language, in your theme and window material. In shell
  mode <kbd>Win</kbd>+<kbd>V</kbd> shows the clipboard history, with a small picture of each copied
  image. Turn them on in Settings › Keyboard and mouse › Shortcuts everywhere.
- **As the shell.** Without Explorer, <kbd>Win</kbd>+<kbd>R</kbd>, <kbd>Win</kbd>+<kbd>I</kbd> and
  <kbd>Win</kbd>+<kbd>Space</kbd> work, Windows Settings opens, and a screen snip is taken with
  <kbd>Win</kbd>+<kbd>Shift</kbd>+<kbd>S</kbd>, the control centre's button or `rustyfiles --snip`; its
  notice can copy the text of the picture, read by Windows' own OCR.
- **HyperMouse** (off by default): the pointer's motion blurs, and the pointer grows
  when you shake the mouse. The motion blur was inspired by an idea from [zox](https://github.com/Tcpzox).
- **Brightness for every monitor.** Windows has a slider only for a laptop's own screen; the Dock's
  control centre has one for each monitor. External monitors are set over DDC/CI, which almost every
  desktop monitor of the last fifteen years speaks over DisplayPort, HDMI and DVI. If a monitor has
  no slider, check that DDC/CI is on in its own menu; some docks, KVM switches and adapters don't
  pass it through.

</details>

## macOS (beta)

The same file manager, drawn natively with AppKit and Liquid Glass over the same Rust core: tabs,
dual pane, every view, Quick Look on <kbd>Space</kbd>, archives as folders, bulk rename, disk usage,
the Shelf, colour tags, Git status, Connect to Server, Ferry and the same 49 languages. The Dock, the
desktop, HyperSearch and DirectLook stay on Windows for now, and HyperDownload's Mac build follows in
its own release. Apple silicon and Intel Macs with macOS 26 (Tahoe). It updates itself like the Windows app.

## Linux (beta)

The file manager on Linux, from the same code: tabs, dual pane, the views, archives as folders,
DirectLook on <kbd>Space</kbd>, search and Freedesktop icon themes, on Wayland and X11. Packages for
x86-64 and ARM come with every release: a .deb (Debian, Ubuntu), an .rpm (Fedora, openSUSE) and an
AppImage for the rest, on the [Releases](https://github.com/gelenmedya/rustyfiles/releases) page. The
Dock, the desktop and the other shell parts are Windows only. Known so far: on some Intel graphics the
text shows as white squares ([#4156](https://github.com/gelenmedya/rustyfiles/issues/4156)). Reports
are welcome in the #linux-beta channel on [Discord](https://discord.gg/rustyfiles) or as an issue.

## Install

> **Only download rustyfiles from this repository's Releases, [rustyfiles.com](https://rustyfiles.com), Scoop, Homebrew or [SourceForge](https://sourceforge.net/projects/rustyfiles/).** rustyfiles.org and other look-alike sites are not ours: rustyfiles.org serves a copy with a hidden cryptocurrency miner ([#1204](https://github.com/gelenmedya/rustyfiles/issues/1204)).

**Windows.** [Download rustyfiles-win-Setup.exe](https://github.com/gelenmedya/rustyfiles/releases/latest/download/rustyfiles-win-Setup.exe)
(about 50 MB) and open it. If Windows says "Windows protected your PC", click **More info**, then
**Run anyway**: the installer isn't code-signed yet, and every release is scanned on
[VirusTotal](https://www.virustotal.com) (the reports are linked at the end of its release notes).
rustyfiles opens by itself and is in your Start menu. No administrator password; updates install
quietly in the background.

**macOS (beta).** [Download rustyfiles-mac.dmg](https://github.com/gelenmedya/rustyfiles/releases/latest/download/rustyfiles-mac.dmg),
open it and drag rustyfiles to Applications. It is signed and notarized by Apple, so it opens like any
other Mac app.
Or with [Homebrew](https://brew.sh), from its own [tap](https://github.com/gelenmedya/homebrew-rustyfiles):

```
brew install --cask gelenmedya/rustyfiles/rustyfiles
```

<details>
<summary><b>Scoop, portable, ARM64, default file manager, uninstalling</b></summary>

**With [Scoop](https://scoop.sh):**

```powershell
scoop bucket add rustyfiles https://github.com/gelenmedya/scoop-rustyfiles
scoop install rustyfiles/rustyfiles
```

Run `scoop update rustyfiles` to update. This copy leaves updates to Scoop.

**Portable or ARM64:** a portable zip and an ARM64 installer (`rustyfiles-win-arm64-Setup.exe`) are
on the [Releases](https://github.com/gelenmedya/rustyfiles/releases) page. Windows 11 is recommended; rustyfiles
also runs on Windows 10, where it is tested less and a few Windows 11 looks (such as Mica) fall back to a plain one.
Linux packages (.deb, .rpm and AppImage, for x86-64 and ARM) are on the same page: see [Linux (beta)](#linux-beta).

**Folders and <kbd>Win</kbd>+<kbd>E</kbd> in rustyfiles:** turn on Settings › rustyfiles and Windows ›
**Open folders, Win+E and File Explorer in rustyfiles**. You can turn it off any time.

**Uninstall** like any app, from Windows Settings › Apps. Everything rustyfiles changed goes back to
File Explorer.

**Open/Save dialogs in other apps fail or crash** after rustyfiles' files were removed without an
uninstall (a virus scanner, a broken update)? Starting rustyfiles again fixes it. If it no longer
starts, this PowerShell command gives every app Windows' own dialog back:

```powershell
Remove-Item -Recurse "HKCU:\Software\Classes\CLSID\{DC1C5A9C-E88A-4dde-A5A1-60F82A20AEF7}", "HKCU:\Software\Classes\CLSID\{C0B4E2F3-BA21-4773-8DBA-335EC946EB8B}"
```

**No folder opens any more** ("Windows cannot access the specified device, path, or file") after a
virus scanner removed rustyfiles' files? The entry that sends folders to rustyfiles is still there and
points at a program that is gone. Open PowerShell (Win+R, `powershell`) and give folders back to File
Explorer:

```powershell
Remove-Item -Recurse "HKCU:\Software\Classes\Folder\shell\open", "HKCU:\Software\Classes\Folder\shell\explore", "HKCU:\Software\Classes\rustyfiles.Archive" -ErrorAction SilentlyContinue
if ((Get-ItemProperty "HKCU:\Software\Classes\Directory\shell\open\command" -ErrorAction SilentlyContinue)."(default)" -like "*rustyfiles*") {
    Remove-Item -Recurse "HKCU:\Software\Classes\Directory\shell\open"
    reg delete "HKCU\Software\Classes\Directory\shell" /ve /f
}
```

</details>

<details>
<summary><b>Build from source</b></summary>

You need [Rust](https://rustup.rs) 1.100 or newer and the Visual Studio Build Tools with the
"Desktop development with C++" workload (one dependency, zstd, compiles C code).

```powershell
git clone https://github.com/gelenmedya/rustyfiles
cd rustyfiles
.\scripts\install.ps1            # builds, then installs for your user
.\scripts\install.ps1 -Default   # also makes it the default file manager
.\scripts\install.ps1 -Uninstall
```

`cargo run --release -p rf-app --bin rustyfiles` starts it without installing. The macOS app lives in `macos/` and
`crates/rf-mac`, outside the Windows workspace.

</details>

**Questions or ideas?** Come say hi on [Discord](https://discord.gg/rustyfiles), or visit
[rustyfiles.com](https://rustyfiles.com).

## Under the hood

<details>
<summary><b>Keyboard</b></summary>

| Keys | Action |
|---|---|
| <kbd>Ctrl</kbd>+<kbd>T</kbd> / <kbd>Ctrl</kbd>+<kbd>W</kbd> / <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>T</kbd> | New tab, close tab, reopen closed tab |
| <kbd>Ctrl</kbd>+<kbd>L</kbd> or <kbd>Alt</kbd>+<kbd>D</kbd> | Address bar |
| <kbd>Ctrl</kbd>+<kbd>F</kbd> | Search (<kbd>Enter</kbd> searches subfolders too) |
| <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>P</kbd> or <kbd>F1</kbd> | Command palette |
| <kbd>Ctrl</kbd>+<kbd>P</kbd> / <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>A</kbd> | Find a folder you visited, find a tab |
| <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>1</kbd> … <kbd>6</kbd> | Details, grid, columns, cards, list, Photos |
| <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>D</kbd>, <kbd>F6</kbd> | Dual pane, switch pane |
| <kbd>Shift</kbd>+<kbd>F5</kbd> / <kbd>Shift</kbd>+<kbd>F6</kbd> | Copy, move to the other pane |
| <kbd>Shift</kbd>+<kbd>F2</kbd> | Compare the two panes |
| <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>D</kbd> | Duplicate |
| <kbd>Alt</kbd>+<kbd>P</kbd>, <kbd>Ctrl</kbd>+<kbd>B</kbd> | Preview pane, sidebar |
| <kbd>Space</kbd> | DirectLook |
| <kbd>F2</kbd> | Rename (bulk rename with several items selected) |
| <kbd>Ctrl</kbd>+<kbd>Z</kbd> / <kbd>Ctrl</kbd>+<kbd>Y</kbd> | Undo, redo |
| <kbd>Ctrl</kbd>+<kbd>H</kbd> | Show hidden items |

Every shortcut can be changed in Settings › Keyboard and mouse: click a command, then press the new keys.

</details>

<details>
<summary><b>Project layout</b></summary>

| Crate | What it holds |
|---|---|
| `crates/rf-app` | The Windows interface, and its two programs: `rustyfiles` and `directlook` (`src/look/`) |
| `crates/rf-win` | Windows and shell integration, the file operation engine |
| `crates/rf-core` | The model shared by both platforms: locations, history, entries, formats |
| `crates/rf-archive` | Archive operations: browse, extract, create, edit |
| `crates/rf-nearby` | Ferry, shared with the macOS app |
| `crates/rf-convert` | The converter's core: what turns into what, and the writing |
| `crates/rf-launcher` | The small `rustyfiles.exe` the installer puts next to the app |
| `crates/rf-linux` | The Linux port, work in progress |
| `crates/rf-player` | DirectLook's video and audio player |
| `crates/rustdecoder` | Our own video engine, work in progress: MP4/MOV and MKV/WebM; H.264, HEVC, VP9 and AV1 decoded on the graphics card through D3D11 Video, bit-exact with ffmpeg / dav1d in its tests; ProRes and DNxHR on the CPU; audio and A/V sync ([design](docs/design/rustdecoder.md)) |
| `macos/`, `crates/rf-mac` | The macOS app (AppKit) and its bridge to the Rust core |

The Windows interface is built with [GPUI](https://gpui.rs), the framework behind the Zed editor. It
is used through our own fork; what the fork adds is in its FORK.md:
[gelenmedya/rf-gpui](https://github.com/gelenmedya/rf-gpui).

</details>

<details>
<summary><b>Environment variables</b></summary>

| Variable | Effect |
|---|---|
| `RUSTYFILES_RENDERER` = `gpu`, `cpu` or `auto` | Force where the window is drawn |
| `RUSTYFILES_CONFIG_DIR` = folder | Keep settings in another folder (portable use) |
| `RUSTYFILES_MULTI_INSTANCE=1` | Allow several copies at once (tests) |
| `GPUI_FRAME_LOG` = file | Log frame times to that file |
| `RUSTYFILES_LOOK_TRACE=1` | Log DirectLook's timings to stderr |
| `RUSTYFILES_MUTE=1` | DirectLook plays without sound (tests) |

Settings are stored in `%APPDATA%\rustyfiles\settings.toml`, DirectLook's in `directlook.toml` next
to it.

</details>

<details>
<summary><b>How it is made</b></summary>

rustyfiles is written with AI coding tools, and that is no secret. One developer decides what gets
built and how it should behave, tries each change on a real PC (two monitors, everyday work) and
turns down what doesn't hold up. The AI writes much of the code; it doesn't decide what ships.

What keeps that honest:

- **Tests.** More than 4,000 automated tests run before every change is pushed.
- **Measurements.** The speed numbers come from a test built into the app (Settings › System › Diagnostics),
  so anyone can check them on their own machine.
- **Reports.** Bugs come from the people who use it. Each issue gets an answer, the fix is made in
  the open, and the person who reported it is asked to try it before it is closed.
- **The code.** All of it is here under the MIT license, to read and to judge.

Why Rust: a file manager has to stay fast with 100,000 files in a folder and must never lose anyone's
data. Rust gives speed without a garbage collector and rules out whole classes of crashes before they
ship. rustyfiles is a new app written from scratch, not a rewrite of Explorer; it runs next to
Explorer and changes nothing of Windows on disk.

</details>

## Status

rustyfiles is young, and its author uses it every day in place of Explorer. The macOS app is a first
beta on the same core, and a Linux port is growing on main. Bug reports and pull requests are welcome.

## In the press

- [Windows File Explorer can't keep up with this snappy, open-source file manager, and it even replaces the taskbar](https://www.xda-developers.com/this-snappy-open-source-file-manager-even-fixes-the-windows-taskbar/), XDA Developers, December 2026
- [Windows File Explorer feels boring after switching to this free, open-source file manager](https://www.howtogeek.com/windows-file-explorer-boring-switching-to-free-open-source-file-manager/), How-To Geek, December 2026
- [RustyFiles for Windows 11: File Explorer Alternative Adds Dual Panes, Fast Previews and Malware Warnings](https://windowsforum.com/news/rustyfiles-for-windows-11-file-explorer-alternative-adds-dual-panes-fast-previews-and-malware-warnings.456774/), WindowsForum, December 2026
- [Explorateur de Windows : 3 alternatives open source à découvrir](https://www.it-connect.fr/3-alternatives-explorateur-fichiers-windows/), IT-Connect, December 2026

## Listed on

- [AlternativeTo](https://alternativeto.net/software/rustyfiles/about/), as an alternative to File Explorer
- [TechSpot Downloads](https://www.techspot.com/downloads/7958-rustyfiles.html)
- [Awesome GPUI](https://github.com/zed-industries/awesome-gpui#productivity), in the Productivity section
- [Awesome Rust](https://github.com/rust-unofficial/awesome-rust#file-manager), in the File manager section
- [Scoop](https://scoop.sh), from its own bucket (see [Install](#install))
- [Homebrew](https://brew.sh), from its own tap (see [Install](#install))

## Contributors

More than a hundred people have sent code to rustyfiles. The ones who have done the most so far: [oakawol](https://github.com/oakawol), [denfry](https://github.com/denfry), [ElectroUndead](https://github.com/ElectroUndead), [pham-noah](https://github.com/pham-noah), [MSedgeMC](https://github.com/MSedgeMC), [NKrN2](https://github.com/NKrN2), [jokwa135](https://github.com/jokwa135), [ericplane](https://github.com/ericplane), [EgeKayseri](https://github.com/EgeKayseri), [RightFS](https://github.com/RightFS), [Ruchir317](https://github.com/Ruchir317), [JosueMeserom](https://github.com/JosueMeserom).

They found and reported security problems privately, so they could be fixed before anyone else knew: [Ruchir317](https://github.com/Ruchir317), [ericplane](https://github.com/ericplane), [nqt-mnm](https://github.com/nqt-mnm), [Liam-G](https://github.com/Liam-G), [AlvistCruise](https://github.com/AlvistCruise), [pmrochen](https://github.com/pmrochen).

Everyone who opened an issue, tested a beta or answered someone on Discord is part of this too. The full list is on [GitHub](https://github.com/gelenmedya/rustyfiles/graphs/contributors).

## Supporters

rustyfiles is free and stays free. These people support its work on [GitHub Sponsors](https://github.com/sponsors/gelenmedya) and [Buy Me a Coffee](https://buymeacoffee.com/ozerguzel). Thank you!

- [mul0095](https://github.com/mul0095)
- [nqt-mnm](https://github.com/nqt-mnm)
- Rayzurbock

## Thanks

rustyfiles stands on other people's work, and borrowed a lot of ideas along the way.

[Files](https://github.com/files-community/Files) showed what a modern file manager for Windows can
be. Its feature set was our checklist, its settings and layout shaped ours, and its approach to
replacing Explorer as the default file manager guided ours. Thank you to the Files community.

[GPUI](https://gpui.rs), the UI framework of the [Zed](https://github.com/zed-industries/zed) editor,
draws every pixel of rustyfiles on Windows on the GPU and makes a window this fast possible. Thank you
to the Zed team for building it and sharing it, and to [Longbridge](https://github.com/longbridge)
for the components we used in earlier versions.

DirectLook follows the idea of macOS Quick Look, and [QuickLook](https://github.com/QL-Win/QuickLook)
by Paddy Xu, which brought it to Windows first. rarchive learned the RAR format from the UnRAR source
by Alexander Roshal.

Built with [windows-rs](https://github.com/microsoft/windows-rs), [Velopack](https://velopack.io)
(install and updates), [Lucide](https://lucide.dev) icons, [zip](https://github.com/zip-rs/zip2),
[sevenz-rust2](https://github.com/hasenbanck/sevenz-rust), [tar](https://github.com/alexcrichton/tar-rs),
[notify](https://github.com/notify-rs/notify) and many more crates. The pictures use
[Bricolage Grotesque](https://github.com/ateliertriay/bricolage) by Atelier Triay,
[Instrument Sans](https://fonts.google.com/specimen/Instrument+Sans) and
[Doto](https://fonts.google.com/specimen/Doto). The built-in interface font Inal Sans is
[Cal Sans UI](https://github.com/calcom/sans-ui) by Mark Davis, renamed and hinted (SIL OFL 1.1, in
`crates/rf-app/assets/fonts`).

## Code signing policy

Free code signing provided by [SignPath.io](https://about.signpath.io), certificate by [SignPath Foundation](https://signpath.org).

Only files built from this repository by its GitHub Actions release workflow are signed, and every release is approved by hand before it
is signed. Programs that come from other projects and ship alongside rustyfiles are not signed by us.

- Committers and reviewers: [gelenmedya](https://github.com/gelenmedya). Pull requests from other contributors are reviewed by them
  before they are merged.
- Approvers: [gelenmedya](https://github.com/gelenmedya).

Privacy: rustyfiles has no telemetry. This program will not transfer any information to other networked systems unless specifically
requested by the user or the person installing or operating it. The connections it can make, and how to turn each off, are listed in
the [privacy policy](PRIVACY.md).

## License

MIT, see [LICENSE](LICENSE). The GPUI fork keeps Zed's Apache-2.0 license in its own repository.
