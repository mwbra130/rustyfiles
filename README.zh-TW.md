<p align="center">
  <a href="README.md">English</a> ·
  <a href="README.zh-CN.md">简体中文</a> ·
  <b>繁體中文</b> ·
  <a href="README.ja.md">日本語</a> ·
  <a href="README.de.md">Deutsch</a> ·
  <a href="README.es.md">Español</a> ·
  <a href="README.fr.md">Français</a> ·
  <a href="README.ar.md">العربية</a> ·
  <a href="README.pt-BR.md">Português (Brasil)</a> ·
  <a href="README.ru.md">Русский</a> ·
  <a href="README.tr.md">Türkçe</a>
</p>

<p align="center"><sub>本文為譯文，以英文版 <a href="README.md">README</a> 為準。</sub></p>

<img alt="rustyfiles：適用於 Windows 與 macOS 的檔案管理員，永不凍結。以 Rust 撰寫。圖中是 rustyfiles 視窗顯示一個有 100,000 個檔案的資料夾，開啟時間為 105 毫秒" src="docs/readme/cover.png" width="100%">

<p align="center">
  <b>一個永不等待磁碟的檔案管理員。</b><br>
  分頁、雙窗格、像資料夾一樣開啟的壓縮檔，以及按下 <kbd>Space</kbd> 即可預覽。<br>
  以 Rust 從頭寫成，先支援 Windows，現在也支援 macOS。
</p>

<table align="center">
  <tr>
    <td align="center" width="25%"><h3>0.1 秒</h3>開啟一個有 100,000 個檔案的資料夾<br><sub>File Explorer：1.15 秒</sub></td>
    <td align="center" width="25%"><h3>17 倍</h3>複製 10,000 個小檔案的速度<br><sub>1.0 秒，File Explorer：17 秒</sub></td>
    <td align="center" width="25%"><h3>0.02 秒</h3>將 20,000 個檔案移到資源回收筒<br><sub>Windows 自己的引擎：2.3 秒</sub></td>
    <td align="center" width="25%"><h3>10 倍</h3>比官方 UnRAR 更快解開 RAR<br><sub>我們自己的引擎 rarchive</sub></td>
  </tr>
</table>

<p align="center">
  <a href="https://github.com/gelenmedya/rustyfiles/releases/latest"><img alt="最新版本" src="https://img.shields.io/github/v/release/gelenmedya/rustyfiles?label=download&labelColor=232326&color=ff6a1a"></a>
  <a href="https://github.com/gelenmedya/rustyfiles/releases"><img alt="下載次數" src="https://img.shields.io/endpoint?url=https%3A%2F%2Fraw.githubusercontent.com%2Fgelenmedya%2Frustyfiles%2Fbadges%2Fdownloads.json"></a>
  <img alt="Windows 11，x64 與 ARM64" src="https://img.shields.io/badge/Windows_11-x64_%7C_ARM64-3d3d44?labelColor=232326">
  <img alt="搭載 Apple 晶片或 Intel 的 macOS 26，測試版" src="https://img.shields.io/badge/macOS_26-Apple_silicon_and_Intel_(beta)-3d3d44?labelColor=232326">
  <a href="https://github.com/gelenmedya/rustyfiles/releases/latest"><img alt="每個版本都會在 VirusTotal 掃描：報告連結列在其發行說明結尾" src="https://img.shields.io/badge/VirusTotal-every_release_scanned-3d3d44?labelColor=232326"></a>
  <a href="LICENSE"><img alt="MIT 授權" src="https://img.shields.io/badge/license-MIT-3d3d44?labelColor=232326"></a>
</p>

<p align="center">
  <a href="https://github.com/gelenmedya/rustyfiles/releases/latest/download/rustyfiles-win-Setup.exe"><img alt="下載 Windows 版" src="https://img.shields.io/badge/Download_for_Windows-FF6A1A?style=for-the-badge&logo=windows11&logoColor=white"></a>
  <a href="https://github.com/gelenmedya/rustyfiles/releases/latest/download/rustyfiles-mac.dmg"><img alt="下載 macOS 版（測試版）" src="https://img.shields.io/badge/Download_for_macOS_(beta)-232326?style=for-the-badge&logo=apple&logoColor=white"></a>
  <a href="https://sourceforge.net/projects/rustyfiles/"><img alt="Download from SourceForge" src="https://img.shields.io/badge/SourceForge-232326?style=for-the-badge&logo=sourceforge&logoColor=white"></a>
  <br>
  <a href="https://rustyfiles.com"><img alt="網站" src="https://img.shields.io/badge/rustyfiles.com-232326?style=flat-square&logo=googlechrome&logoColor=white"></a>
  <a href="https://discord.gg/rustyfiles"><img alt="加入 Discord" src="https://img.shields.io/badge/Discord-5865F2?style=flat-square&logo=discord&logoColor=white"></a>
  <a href="https://github.com/sponsors/gelenmedya"><img alt="在 GitHub 上贊助" src="https://img.shields.io/badge/Sponsor-EA4AAA?style=flat-square&logo=githubsponsors&logoColor=white"></a>
  <a href="https://www.buymeacoffee.com/ozerguzel"><img alt="請我喝杯咖啡" src="https://img.shields.io/badge/Buy_me_a_coffee-FFDD00?style=flat-square&logo=buymeacoffee&logoColor=black"></a>
  <br>
  <sub>由一個人開發。如果 rustyfiles 成為你每天使用的檔案管理器，請考慮支持它。</sub>
</p>

> [!WARNING]
> **Microsoft Defender 和部分其他防毒軟體可能會將下載的檔案判定為木馬（例如 "Trojan:Win32/Wacatac.B!ml"）。這是誤判。**
> 這是以機器學習做出的判斷，針對的是安裝程式（Velopack）放在應用程式旁的小型啟動器。自 1.1.6 起，這個啟動器就是我們自己的，由本儲存庫建置（`crates/rf-launcher`），放在安裝程式、可攜版 zip 與每個已更新的副本中。我們仍在等待 SignPath Foundation 的程式碼簽章憑證，以便為每個版本簽章。相關檔案已回報給 Microsoft。詳情與進度請見 [#1200](https://github.com/gelenmedya/rustyfiles/issues/1200)。如果 Defender 或瀏覽器刪除了下載的檔案，可以試試 [SourceForge 鏡像](https://sourceforge.net/projects/rustyfiles/)：有多位使用者回報，同一版本從那裡下載不會出現警告。

> [!IMPORTANT]
> **請只從本儲存庫的 [Releases](https://github.com/gelenmedya/rustyfiles/releases)、[rustyfiles.com](https://rustyfiles.com)（其中連結到此處）、其 [Scoop bucket](https://github.com/gelenmedya/scoop-rustyfiles) 或 [SourceForge 鏡像](https://sourceforge.net/projects/rustyfiles/) 取得 rustyfiles。**
> 已安裝的版本會從 Releases 自動更新。rustyfiles.org 等網站，以及在其他帳號下的本儲存庫副本，都不是我們的；rustyfiles.org 提供的下載檔也不是我們的檔案。rustyfiles 的任何人都不會要求你把指令貼到 PowerShell 或「執行」方塊來安裝或修復：任何留言或訊息如此要求，就是惡意軟體。GitHub 會在每個發行檔旁顯示其 SHA-256，而每個版本的發行說明結尾都附有其 VirusTotal 掃描結果。

<p align="center">
  <a href="https://trendshift.io/repositories/346358?utm_source=trendshift-badge&amp;utm_medium=badge&amp;utm_campaign=badge-trendshift-346358"><img alt="rustyfiles on Trendshift: repository of the day" src="https://trendshift.io/api/badge/trendshift/repositories/346358/daily" width="250" height="55"></a>
  <a href="https://trendshift.io/repositories/346358?utm_source=trendshift-badge&amp;utm_medium=badge&amp;utm_campaign=badge-trendshift-346358"><img alt="rustyfiles on Trendshift: Rust repository of the day" src="https://trendshift.io/api/badge/trendshift/repositories/346358/daily?language=Rust" width="250" height="55"></a>
</p>

<table>
  <tr>
    <td width="33%" valign="top">
      <b>永不等待磁碟</b><br>
      列出檔案、圖示、縮圖、右鍵選單，以及每一次複製，都在非視窗執行緒上進行。
      慢速的網路共用或一個有 100,000 個檔案的資料夾，都不會讓它凍結。
    </td>
    <td width="33%" valign="top">
      <b>Explorer 的工作，做得更快</b><br>
      分頁、雙窗格、把壓縮檔當資料夾、即時搜尋用的名稱索引、批次重新命名、復原，
      以及它自己的複製引擎：處理小檔案時快 17 倍。
    </td>
    <td width="33%" valign="top">
      <b>免費，而且屬於你</b><br>
      不需帳號、沒有廣告，也不會傳送任何東西到別處。採用 MIT 授權，這裡每一行程式碼都可以閱讀。
      更新會在背景安靜地安裝。
    </td>
  </tr>
</table>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/readme/projects-dark.png">
  <img alt="rustyfiles 以詳細資料檢視顯示 Projects 資料夾，有分頁、麵包屑列，側欄有釘選的資料夾；視窗是覆蓋在桌面桌布上的玻璃" src="docs/readme/projects-light.png" width="100%">
</picture>

<sub>Windows，使用 HyperGlass 背景（僅限 GPU，設定 › 外觀）。預設為 Mica，與 Explorer 相同。</sub>

## 速度有多快

<img alt="開啟資料夾：rustyfiles 與 File Explorer、Files、Arke 和 Sigma 的比較" src="docs/readme/compare-speed.png" width="100%">

開啟一個有 100,000 個檔案的資料夾，rustyfiles 在背景執行時（設定 › 進階）只需 101 毫秒，從應用程式冷啟動開始也只需 237 毫秒；File Explorer 則需要 1.15 秒。rustyfiles 是我們測量過的所有檔案管理器中最快的，包括 Arke 在內，每個資料夾都是如此，無論是冷啟動還是在背景執行。這些數字來自應用程式內建的速度測試，位於 設定 › 速度測試，你可以在自己的電腦上驗證。

<details>
<summary><b>每一項測量，以及測量方式</b></summary>

#### 開啟資料夾

從啟動應用程式到資料夾的清單停止變動的時間，在新視窗中測量。暖機後執行三次，取中位數；對每個應用程式來說，資料夾與程式都已在 Windows 的檔案快取中。「背景執行」：應用程式的程序已經在執行，rustyfiles、Arke 與 Files 預設都會讓程序常駐（rustyfiles：設定 › 進階 › 關閉視窗後在背景持續執行）。「從零啟動」：測試時該應用程式沒有任何程序在執行。

| 資料夾 | rustyfiles（背景執行） | rustyfiles（從零啟動） | File Explorer | [Files](https://files.community)（背景執行） | [Arke](https://github.com/Koimsurai/Arke)（背景執行） | Arke（從零啟動） | [Explorer++](https://explorerplusplus.com) | [Double Commander](https://doublecmd.sourceforge.io) |
|---|--:|--:|--:|--:|--:|--:|--:|--:|
| 空資料夾 | **52 毫秒** | 180 毫秒 | 972 毫秒 | 700 毫秒 | 74 毫秒 | 291 毫秒 | 494 毫秒 | 544 毫秒 |
| 1,000 個檔案 | **52 毫秒** | 195 毫秒 | 1,147 毫秒 | 1,489 毫秒 | 78 毫秒 | 300 毫秒 | 824 毫秒 | 590 毫秒 |
| 10,000 個檔案 | **55 毫秒** | 216 毫秒 | 1,088 毫秒 | 1,707 毫秒 | 84 毫秒 | 313 毫秒 | 1,986 毫秒 | 589 毫秒 |
| 100,000 個檔案 | **101 毫秒** | 237 毫秒 | 1,148 毫秒 | 3,962 毫秒 | 111 毫秒 | 362 毫秒 | 14,913 毫秒 | 1,395 毫秒 |
| 2,000 張圖片 | **49 毫秒** | 191 毫秒 | 1,152 毫秒 | 1,401 毫秒 | 51 毫秒 | 302 毫秒 | 839 毫秒 | 548 毫秒 |
| 列出 100,000 個檔案後的記憶體 | 52 MB | 63 MB | 87 MB | 278 MB | 73 MB | 66 MB | 226 MB | 140 MB |

[Sigma File Manager](https://github.com/aleksey-hoffman/sigma-file-manager) 的啟動時間為 346 毫秒；它無法指定要開啟哪個資料夾，因此沒有自己的一列。於一台電腦上測量（Ryzen 7 9800X3D、32 GB、NVMe SSD、Windows 11）：rustyfiles 1.1.5、Files 4.3 與 Arke 0.12 於 2026-12-08；File Explorer（空資料夾除外）、Explorer++ 與 Double Commander 於 2026-12-02。記憶體為視窗本身程序的私有工作集（工作管理員顯示的數值）；對於有多個程序的應用程式，只計算這一個程序。

#### 一個持續變動的 100,000 個檔案資料夾

開啟資料夾，選取一個檔案，然後在背景中每秒約重新命名 1,000 個檔案，持續 5 秒：

| | |
|---|--:|
| 啟動到列出資料夾（100,001 個檔案） | 315 毫秒 |
| 清單跟隨變動 | 約每 750 毫秒 |
| 重新讀取資料夾（背景執行緒） | 約 70 毫秒 |
| 每次更新在 UI 執行緒上的工作 | 7–8 毫秒 |
| 選取與游標 | 停留在已選取的檔案上 |

同一個資料夾捲動到底再捲回來，歷時 7.7 秒，選取項目（以及預覽窗格）每半秒移動一次，背景每秒約重新命名 680 個檔案，
在 200 Hz 的螢幕上的影格時間：

| | 中位數 | p95 | p99 | 最差 |
|---|--:|--:|--:|--:|
| UI 執行緒上的影格成本 | 2.1 毫秒 | 4.6 毫秒 | 7.9 毫秒 | 16.8 毫秒 |
| 影格之間的時間 | 3.3 毫秒 | 5.3 毫秒 | 9.9 毫秒 | 17.3 毫秒 |

7.7 秒內共 2,182 個影格；只有一次間隔長於 60 Hz 的一個影格。你可以用 `RUSTYFILES_TRACE_LIVE=1` 與 `RUST_LOG=warn,rf_app=info` 自行測量，
並用 `GPUI_FRAME_LOG=frames.tsv` 記錄影格。

#### 已開啟視窗中的新分頁

| 資料夾 | 清單穩定的時間 |
|---|--:|
| 1,000 個檔案 | 約 48 毫秒 |
| 10,000 個檔案 | 約 46 毫秒 |
| 100,000 個檔案 | 約 129 毫秒 |

每多開一個分頁，約需 3 MB 記憶體（1 個分頁：約 32 MB，25 個分頁：約 103 MB）。

#### 依檔名搜尋

rustyfiles 會保存本機磁碟的名稱索引，並從索引回答搜尋。在使用者資料夾的每個子資料夾中搜尋 "rapor"，
該資料夾含有 360 萬個檔案與資料夾，計時至螢幕上的結果不再變動為止：

| | 時間 |
|---|--:|
| rustyfiles 0.4 | **0.38 秒** |
| File Explorer | 1.8 秒（4 次中最快的一次；其餘花了 11–32 秒） |

索引中每個不同的名稱只儲存一次：一個有 480 萬筆項目、但只有 49 萬個不同名稱的磁碟，佔用 61 MB。rustyfiles 執行時，資料夾監看器會讓索引保持最新；
執行之間，NTFS 的變更日誌（以非系統管理員權限讀取）會指出哪些資料夾有變動，因此啟動時只會重新列出這些資料夾：在這裡 C: 磁碟耗時 0.2 秒，而完整走訪需要 30 秒。
應用程式資料、快取、`node_modules` 與 `.git` 不列入索引；若在其中開始搜尋，則會直接走訪磁碟：

| 在 `C:\Windows` 下的 `*.dll`（342,492 個項目，116,851 個資料夾，快取已預熱） | 時間 |
|---|--:|
| rustyfiles | **7.8 秒** |
| `dir /s /b` | 53 秒 |
| PowerShell `Get-ChildItem -Recurse` | 105 秒 |

它在六個背景優先權執行緒上搜尋，因此電腦其餘部分仍保持流暢，而且不會跟隨連接點（junction），這也是它少找到 454 個重複項目的原因。

#### 以 Space 預覽（DirectLook）

| 檔案 | 從按下按鍵到內容就緒 |
|---|--:|
| JPEG，3840 × 2160 | 24–86 毫秒 |
| 原始碼，語法上色 | 23–44 毫秒 |
| 7z 壓縮檔（列出內容） | 19–31 毫秒 |
| MP3（標籤、歌詞） | 27–32 毫秒 |
| H.264 影片，1080p | 第一個影格在 146–185 毫秒內 |

#### 壓縮檔

以 [rarchive](https://github.com/gelenmedya/rarchive) 讀取 RAR，這是我們自己的引擎，對比官方的 UnRAR（解碼並檢查每個 CRC，壓縮檔已在檔案快取中）：

| 壓縮檔 | UnRAR | rarchive |
|---|--:|--:|
| 1.3 GB，32 MB 字典，195 個檔案 | 2.79 秒 | **0.28 秒**（10×） |
| 400 MB 實心（solid） | 0.95 秒 | **0.21 秒**（4.5×） |
| 400 MB，520 個檔案 | 1.03 秒 | **0.063 秒**（16×） |

#### 複製

<img alt="複製：rustyfiles 與 File Explorer、robocopy、FastCopy 和 TeraCopy 的比較" src="docs/readme/copy-speed.png" width="100%">

從一顆 NVMe SSD 複製到另一顆（C: 到 E:），每個工具都計時到它顯示完成為止，取三次的中位數：

|  | rustyfiles | File Explorer / Files（Windows 的引擎） | robocopy /MT:16 | FastCopy 5.12 | TeraCopy |
|---|--:|--:|--:|--:|--:|
| 10,000 個小檔案（40 MB） | **1.0 秒** | 17.0 秒 | **1.0 秒** | 5.1 秒 | 5.3 秒 |
| 150 張照片與影片片段（3.3 GB） | **0.70 秒** | 1.32 秒 | 0.82 秒 | 0.98 秒 | 3.02 秒 |
| 一個 4.3 GB 的檔案 | 1.53 秒 | 1.92 秒 | 1.66 秒 | **1.35 秒** | 3.41 秒 |
| 10,000 個小檔案，複製到無 DRAM 的 SSD（exFAT） | 3.9 秒 | 44.9 秒 | **2.0 秒** | 32.5 秒 | 17.4 秒 |

在傳統硬碟上（包括 USB 外接盒中的），rustyfiles 與 File Explorer 一樣，一次只複製一個檔案。

#### 刪除與解壓縮

|  | rustyfiles | Windows 的引擎（File Explorer） |
|---|--:|--:|
| 將 20,000 個檔案（2.48 GB）移到資源回收筒 | **0.02 秒** | 2.3 秒 |
| 解壓縮一個有 10,000 個檔案的 ZIP | **3.2 秒** | 26.2 秒 |

回收筒競賽採用的是 [Arke 自己的測試](https://github.com/Koimsurai/Arke/blob/main/docs/benchmarks.md)：20 個各有 1,000 個檔案的資料夾，從按下 Delete 鍵開始計時，直到資料夾消失為止。Arke 0.12 處理同樣的檔案花了 22 毫秒（三次的中位數；rustyfiles 為 19 毫秒）。

複製引擎會自行處理名稱衝突（取代、略過或兩者都保留），可以暫停與繼續，能逐位元組驗證每一次複製，也能限制速度。複製測試腳本為 `crates/rf-win/examples/copybench.rs`。

所有數字：同一台電腦（Ryzen 7 9800X3D、32 GB、NVMe SSD、Windows 11），2026 年 11 月與 12 月。

</details>

## 功能概覽

- **瀏覽。** 分頁可拖曳到新視窗、可儲存工作階段、雙窗格、詳細資料、格狀、清單、欄位與相片檢視、分組、預覽窗格、色彩標籤、Shelf、網路共用、FTP 與 SFTP。
- **檔案。** 復原與重做、批次重新命名、按需計算資料夾大小、以樹狀圖顯示磁碟用量、完整的 Explorer 右鍵選單，以及與其他所有應用程式之間的拖放。
- **壓縮檔。** ZIP、7z、RAR、tar 與 ISO 都能像資料夾一樣開啟；ZIP、7z 與 tar 可直接在其中編輯。
- **轉換。** 右鍵 › 轉換可把圖片、音訊、影片、文件、表格與壓縮檔轉成其他格式。
- **搜尋。** 你的磁碟名稱索引，以及快速搜尋（<kbd>Alt</kbd>+<kbd>Space</kbd>），可搜尋應用程式、檔案、書籤與 Windows 設定。
- **Windows。** 可選擇設為預設檔案管理員，包括 <kbd>Win</kbd>+<kbd>E</kbd>，以及其他應用程式的開啟與儲存對話框。實驗功能：Dock、開始與桌面，甚至可取代 Explorer。
- **49 種語言**，跟隨系統語言。

<details>
<summary><b>每項功能的詳細說明</b></summary>

**瀏覽。** 分頁可拖曳重新排序，或拉出成為新視窗；分頁可以釘選，也可以命名。可將視窗的分頁（包括分割的窗格）儲存為具名工作階段，之後再開啟。新分頁會開啟首頁或你目前所在的資料夾（設定 › 一般）。雙窗格。詳細資料、格狀、清單與欄位檢視（清單可像 Explorer 一樣逐欄填滿）、依圖片本身比例排列的相片檢視（<kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>6</kbd>）、如 Explorer 精簡檢視般的精簡項目、分組、預覽窗格、搜尋、色彩標籤、Shelf、程式庫、網路共用、FTP 與 SFTP（伺服器的資料夾可在分頁中開啟）。詳細資料檢視可依多個欄位排序：以 <kbd>Shift</kbd>+點選第二個欄位標題。縮圖會存在磁碟上，因此資料夾第二次開啟更快（設定 › 檔案）。Git 狀態欄。按需計算資料夾大小：點選「計算大小」；結果會在重新啟動後保留，並可顯示磁碟上的大小。在資料夾或磁碟上按「顯示磁碟用量」，會依佔用空間由大到小列出，旁邊是可點擊逐層查看的樹狀圖，還能找出內容相同的檔案，把多餘的複本送進資源回收筒，每個檔案保留一份。
像「程式庫」與「相簿」這類虛擬資料夾會在 rustyfiles 中開啟；Windows 在「本機」下列出的裝置（透過 USB 連接的手機或 Phone Link）會出現在首頁的「裝置」下。Windows 認得的雲端資料夾（OneDrive、Proton Drive、Dropbox、MEGA 等）則位於側欄。

**檔案。** 重新命名、複製、移動、移到資源回收筒的刪除，以及資料夾扁平化，都可以復原與重做。批次重新命名。複製、移動到另一個窗格，或將複製的文字或圖片貼成新檔案。完整的 Explorer 右鍵選單（包括「傳送到」）；可與 Explorer、桌面、瀏覽器與 Outlook 進行拖放；分頁、釘選的資料夾、資料夾與程式都能作為放置目標。使用 [Ferry](#ferry) 將檔案傳送到你的其他電腦，並可用 [HyperDownload](#hyperdownload) 下載。

**壓縮檔。** ZIP、7z、RAR、tar 系列與 ISO 都能像資料夾一樣開啟，包括有密碼保護的 ZIP、7z 與 RAR。可在 ZIP、7z 與 tar 內新增、刪除與重新命名。在每個核心上都能建立 ZIP、7z 與 tar.zst。讀取由 [rarchive](https://github.com/gelenmedya/rarchive) 負責，這是我們自己的純 Rust 引擎（也[登載於 crates.io](https://crates.io/crates/rarchive)）：解碼一個 1.3 GB 的 WinRAR 壓縮檔，速度比 UnRAR 快十倍。

**轉換。** 右鍵 › 轉換可把圖片（JPEG、PNG、WebP、AVIF、GIF、ICO、JPEG XL、SVG，輸入也可以是相機 RAW）、音訊（MP3、AAC、FLAC、WAV、AIFF、OGG，輸入也可以是 Opus）、影片（MP4、僅音訊、動態 GIF、單一畫格存成圖片）、文件（Markdown、HTML 與文字轉 PDF 和 DOCX、多張圖片合成一個 PDF、PDF 頁面轉圖片）、表格（CSV、TSV、XLSX、ODS、JSON、HTML、Markdown）與壓縮檔（轉成 ZIP、7z 或 tar.zst）寫成其他格式，放在原檔旁邊。程式碼是我們自己的；AAC 與影片使用 Windows 內建的編碼器。在檔案上按滑鼠中鍵會開啟一圈它可以變成的格式；<kbd>Shift</kbd>+點選會詢問該格式的選項（品質、位元率等），並可存成預設值。`rustyfiles convert <檔案> --to <格式>` 可在終端機中做同樣的事。

**Windows。** 可選擇設為預設檔案管理員：資料夾、<kbd>Win</kbd>+<kbd>E</kbd>、本機與資源回收筒都會在 rustyfiles 中開啟。也可選擇讓其他應用程式的「開啟」、「儲存」與「選取資料夾」對話框同樣在 rustyfiles 中開啟（設定 › 進階），並且那裡的釘選按鈕可為每個應用程式保留一個起始資料夾。在「相片」或其他 Store 應用程式中開啟的圖片與影片會帶著所在的資料夾，因此其「上一張」與「下一張」可以運作。Explorer 的 `/select,` 與 `shell:` 路徑可以使用。Mica、深色模式與系統強調色。當遊戲或轉譯佔滿 GPU 時，繪圖會切換到 CPU 再切回，不會閃爍。設定分為十二個類別，首頁的快速設定把最能發揮 rustyfiles 功用的項目列出來，一鍵即可。螢幕閱讀器可讀出檔案清單、分頁、側欄、工具列，以及「開啟」與「儲存」視窗。

**位址列中的指令。** 與 Explorer 相同：按 <kbd>Ctrl</kbd>+<kbd>L</kbd>，輸入 `cmd`、`powershell`、`wt` 或 `code .`，然後按 <kbd>Enter</kbd>。文字會先被當作一個位置（路徑、磁碟機、`%VAR%`、`shell:`）；若目前資料夾中有同名的資料夾或檔案，則一律優先。只有在沒有這樣的位置時，才會像「執行」方塊一樣把第一個字當作程式查找，並在目前資料夾中啟動。不會從自動完成的項目啟動任何東西，也不會要求系統管理員權限。設定 › 檔案與資料夾 › 行為 中的開關可將其關閉。

**整理。** 針對資料夾的規則：依名稱、副檔名、類型、大小與時間設定條件，並執行一個動作（移動、移到依範本建立的資料夾、重新命名，或移到資源回收筒）。手動執行時會在預覽中顯示每個步驟，按下「套用」前不會移動任何東西，而且執行可以復原。永遠不會真正刪除任何東西，也不會覆寫任何東西。自動執行的規則預設為關閉。

**搜尋。** 快速搜尋（<kbd>Alt</kbd>+<kbd>Space</kbd>）可找到應用程式、檔案與資料夾、瀏覽器書籤，以及 Windows 的設定頁面。你常開啟的項目會排在前面，而你之前為相同字母所選的項目會成為第一列。

**語言。** 共 49 種，跟隨系統的顯示語言（或在 設定 › 一般 中挑選）。介面以土耳其語與英文撰寫；其他語言以 Files 社群的用語為起點，之後以機器翻譯為主。從右至左的名稱與文字會由右至左顯示（感謝 @ialhabbal）；介面本身尚未鏡像。歡迎提供更正：每種語言都是 `crates/rf-app/locales/` 中的一個 JSON 檔案。

</details>

<img alt="rustyfiles 以格狀檢視顯示一個 Windows 桌布資料夾，其中一張被選取，並在右側的預覽窗格中放大顯示，背景為 HyperGlass" src="docs/readme/grid.png" width="100%">

## DirectLook

選取一個檔案並按下 <kbd>Space</kbd>：影片與音訊有各自的播放器、圖片、文字與程式碼、壓縮檔的內容，以及其他一切的詳細資料卡。方向鍵可在資料夾保持開啟時逐一瀏覽；選取兩個檔案並按 <kbd>Space</kbd> 可以比較它們。文字可以選取並複製。
它以自己的程式執行，因此沉重的影片不會拖慢檔案管理員；若你開啟它，它也能在 Explorer 與桌面上運作（設定 › DirectLook）。

## Ferry

在同一網路中的其他電腦上，將檔案與資料夾傳送到 rustyfiles，方式類似 AirDrop：按右鍵 › **以 Ferry 傳送**。在 設定 › Ferry 中開啟之前，此功能為關閉狀態。

<img alt="設定 › Ferry，列出兩個附近的裝置：一台已配對的 Windows 電腦及其實測速度，以及一台估計速度的 MacBook；Windows 通知詢問是否接受來自 MacBook 的檔案，狀態列顯示一個傳輸進度為 61%" src="docs/readme/ferry.png" width="100%">

<sub>設定 › Ferry 的繪圖，裝置為虛構，應用程式的用語與版面為原樣。</sub>

<details>
<summary><b>Ferry 如何運作</b></summary>

- 端對端加密（QUIC 搭配 TLS 1.3），從裝置直接到裝置：沒有伺服器、沒有帳號，也沒有任何東西離開你的網路。
- 配對裝置的方式與配對藍牙相同：兩邊都顯示同一組六位數代碼。已配對裝置的檔案可以直接到達而不必詢問；其他一切都會先以通知詢問。
- 你可以決定誰能看到你的電腦：沒有人、你已配對的裝置（預設），或在十分鐘內所有人。開啟 設定 › Ferry 時，所有人都能看見它，讓新裝置能找到它。
- 中斷的傳輸會從停下的地方繼續，每個檔案在取得名稱前都會經過檢查。收到的檔案會被標記為已下載，因此 SmartScreen 會在其中的程式執行前詢問。
- 每個裝置都會顯示估計速度，而 **測試速度** 會在數秒內測量兩個方向的速度。
- macOS 應用程式使用相同的協定，文件記載於 [docs/nearby-protocol.md](docs/nearby-protocol.md)。Windows 防火牆可能會詢問 Ferry：請允許其在私人網路中使用。

</details>

## HyperDownload

rustyfiles 自己的下載管理員，是一個附加元件：設定 › 附加元件 › HyperDownload › **安裝**。可同時以多個連線下載一個檔案，中斷後能從停下的地方續傳，支援種子與磁力連結，
有「下載」頁面，並且影片在下載完成前就能在 DirectLook 中播放。它是一個獨立的程式（[原始碼](https://github.com/gelenmedya/hyperdownload)，MIT），只有在你按下安裝時才會下載，
下載前會先比對 SHA-256 檢查碼，並且可隨時移除。

## 附加元件

設定 › 附加元件裡還有兩個，安裝方式相同，都是我們自己做的（MIT）：**HyperTask**，視窗永不卡死的工作管理員（[原始碼](https://github.com/gelenmedya/hypertask)），Dock 可以用它取代 Windows 的工作管理員；以及 **inalterm**，Windows 上的 GPU 終端機（實驗功能，[原始碼](https://github.com/gelenmedya/inalterm)）。這一頁是一個商店：一個清單，點開每一列可以看到詳細資料，每個附加元件都標明是 rustyfiles 出品或社群出品，並有一個「主題」部分，可安裝色彩主題並套用。

## Windows：HyperGlass（僅限 GPU），以及實驗性的 Dock 與桌面

預設關閉，且仍處於早期階段：僅在一台配有雙螢幕的電腦上建置與測試。預期會有粗糙的地方，歡迎回報你的發現。在執行 rustyfiles 的四種方式中（設定 › 一般 › rustyfiles 如何執行），前三種裡 Explorer 仍在背後執行，Windows 的任何東西都不會在磁碟上被移除或取代。第四種，把 rustyfiles 當作 Windows 殼層，登入時不會啟動 Explorer；出問題時，一個小小的守護程式會把 Explorer 還給你，解除安裝後一切恢復原狀。

<img alt="一個桌面，底部有 rustyfiles Dock（三個島狀區塊：開始與搜尋、釘選與執行中的應用程式、系統匣與時鐘），左側開啟了 Dock 的開始面板，顯示釘選的應用程式與最近的檔案；中間是 HyperSearch，顯示搜尋 adobe 找到的應用程式；右側是控制中心，有 Wi-Fi、藍牙、乙太網路、正在播放的歌曲、音量與亮度" src="docs/readme/shell.png" width="100%">

<sub>開始、HyperSearch 與控制中心，由同一桌面的三張截圖拼成（它們不會同時開啟）。</sub>

<details>
<summary><b>每個部分的功能</b></summary>

- **HyperGlass**（設定 › 外觀）是第五種背景：視窗的背景是玻璃，會折射並使後方的內容起霧。
- **Dock**（設定 › Dock，一個開關）會在每個螢幕底部放置三個玻璃島狀區塊，取代 Windows 的工作列：各自的開始面板與搜尋、執行中與釘選的應用程式（附視窗預覽）、系統匣圖示、控制中心與通知面板。開啟時，輕按 Windows 鍵會開啟 Dock 的開始面板，<kbd>Alt</kbd>+<kbd>Tab</kbd> 則會開啟它的切換器。關閉 Dock 後，Windows 原本的就會回來。
- **桌面**由 rustyfiles 繪製，隨 Dock 一同提供：你的桌布與圖示，並可選擇圓角。
- **Dock 樣式**（設定 › Dock）：分開的島或一整條列，應用程式也可以緊鄰開始與搜尋擺放。
- **HyperIsland**（設定 › Dock › HyperIsland，預設關閉）：中間的島會向上長出，顯示剛剛發生的變化：音量、亮度、剛開始播放的歌曲、耳機、充電器、鍵盤語言，以及可安全移除的 USB 隨身碟。
- **作為殼層。** 沒有 Explorer 時，<kbd>Win</kbd>+<kbd>R</kbd>、<kbd>Win</kbd>+<kbd>I</kbd> 與 <kbd>Win</kbd>+<kbd>Space</kbd> 仍可使用，Windows 設定可以開啟，螢幕擷取可用 <kbd>Win</kbd>+<kbd>Shift</kbd>+<kbd>S</kbd>、控制中心的按鈕或 `rustyfiles --snip` 進行；它的通知可以複製圖片中的文字，由 Windows 內建的 OCR 辨識。
- **HyperMouse**（預設關閉）：指標移動時會產生模糊殘影，搖動滑鼠時指標會變大。
- **每個螢幕各自的亮度。** Windows 只有筆電自身螢幕的滑桿；Dock 的控制中心則為每個螢幕都提供一個。外接螢幕透過 DDC/CI 設定，過去十五年來幾乎所有桌上型螢幕都能透過 DisplayPort、HDMI 與 DVI 支援它。若某螢幕沒有滑桿，請在螢幕自己的選單中確認 DDC/CI 已開啟；有些擴充座、KVM 切換器與轉接器不會傳遞它。

</details>

## macOS（測試版）

同一個檔案管理員，以 AppKit 與 Liquid Glass 原生繪製，架構於同一個 Rust 核心之上：分頁、雙窗格、所有檢視、以 <kbd>Space</kbd> 使用 Quick Look、壓縮檔如資料夾、批次重新命名、磁碟用量、
Shelf、色彩標籤、Git 狀態、連線到伺服器、Ferry，以及相同的 49 種語言。Dock、桌面、HyperSearch 與 DirectLook 目前仍留在 Windows 上，而 HyperDownload 的 Mac 版本將在其自己的版本中推出。
支援 Apple 晶片與 Intel 晶片的 Mac，需要 macOS 26（Tahoe）。它會像 Windows 版一樣自行更新。

## 安裝

> **請只從本儲存庫的 Releases、[rustyfiles.com](https://rustyfiles.com)、winget、Scoop 或 [SourceForge](https://sourceforge.net/projects/rustyfiles/) 下載 rustyfiles。** rustyfiles.org 等相似網站與我們無關：rustyfiles.org 散布的是內含隱藏挖礦程式的副本（[#1204](https://github.com/gelenmedya/rustyfiles/issues/1204)）。

**Windows。** [下載 rustyfiles-win-Setup.exe](https://github.com/gelenmedya/rustyfiles/releases/latest/download/rustyfiles-win-Setup.exe)
（約 50 MB）並開啟。若 Windows 顯示「Windows 已保護你的電腦」，請按一下 **其他資訊**，再按 **仍要執行**：安裝程式尚未經過程式碼簽章，而每個版本都會在
[VirusTotal](https://www.virustotal.com) 掃描（報告連結列在其發行說明結尾）。
rustyfiles 會自動開啟，並出現在你的開始功能表中。不需要系統管理員密碼；更新會在背景安靜地安裝。

**macOS（測試版）。** [下載 rustyfiles-mac.dmg](https://github.com/gelenmedya/rustyfiles/releases/latest/download/rustyfiles-mac.dmg)，
開啟後將 rustyfiles 拖到「應用程式」。它已由 Apple 簽署並完成公證，因此與其他 Mac 應用程式一樣可以直接開啟。

<details>
<summary><b>Scoop、可攜式、ARM64、預設檔案管理員、解除安裝</b></summary>

**使用 [Scoop](https://scoop.sh)：**

```powershell
scoop bucket add rustyfiles https://github.com/gelenmedya/scoop-rustyfiles
scoop install rustyfiles/rustyfiles
```

**可攜式或 ARM64：** 可攜式 zip 與 ARM64 安裝程式（`rustyfiles-win-arm64-Setup.exe`）都位於 [Releases](https://github.com/gelenmedya/rustyfiles/releases) 頁面。
建議使用 Windows 11；rustyfiles 也能在 Windows 10 上執行，但在那裡測試較少，部分 Windows 11 效果（如 Mica）會顯示為純色。從 1.3.2 起，同一頁面也提供實驗性的 Linux 套件（.deb、.rpm 與 AppImage，支援 x86-64 與 ARM）。

**在 rustyfiles 中開啟資料夾與 <kbd>Win</kbd>+<kbd>E</kbd>：** 開啟 設定 › 進階 › 設為預設檔案管理員。你隨時都可以關閉它。

**解除安裝**：如同任何應用程式，從 Windows 設定 › 應用程式 進行。rustyfiles 所做的所有變更都會恢復為 File Explorer。

**其他應用程式的開啟／儲存對話框失敗或當機**，是否在 rustyfiles 的檔案被移除且未經解除安裝之後（例如病毒掃描程式或更新失敗）？再次啟動 rustyfiles 即可修復。若它已無法啟動，這段 PowerShell 指令會讓每個應用程式都恢復 Windows 自己的對話框：

```powershell
Remove-Item -Recurse "HKCU:\Software\Classes\CLSID\{DC1C5A9C-E88A-4dde-A5A1-60F82A20AEF7}", "HKCU:\Software\Classes\CLSID\{C0B4E2F3-BA21-4773-8DBA-335EC946EB8B}"
```

</details>

<details>
<summary><b>從原始碼建置</b></summary>

你需要 1.95 或更新版本的 [Rust](https://rustup.rs)，以及安裝了「使用 C++ 的桌面開發」工作負載的 Visual Studio Build Tools
（一個相依套件 zstd 會編譯 C 程式碼）。

```powershell
git clone https://github.com/gelenmedya/rustyfiles
cd rustyfiles
.\scripts\install.ps1            # 建置，然後為你的使用者安裝
.\scripts\install.ps1 -Default   # 同時設為預設檔案管理員
.\scripts\install.ps1 -Uninstall
```

`cargo run --release -p rf-app --bin rustyfiles` 可在不安裝的情況下啟動它。macOS 應用程式位於 `macos/` 與 `crates/rf-mac`，不在 Windows 工作區之中。

</details>

**有問題或點子？** 歡迎來 [Discord](https://discord.gg/rustyfiles) 打聲招呼，或造訪 [rustyfiles.com](https://rustyfiles.com)。

## 內部結構

<details>
<summary><b>鍵盤</b></summary>

| 按鍵 | 動作 |
|---|---|
| <kbd>Ctrl</kbd>+<kbd>T</kbd> / <kbd>Ctrl</kbd>+<kbd>W</kbd> / <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>T</kbd> | 新分頁、關閉分頁、重新開啟已關閉的分頁 |
| <kbd>Ctrl</kbd>+<kbd>L</kbd> 或 <kbd>Alt</kbd>+<kbd>D</kbd> | 位址列 |
| <kbd>Ctrl</kbd>+<kbd>F</kbd> | 搜尋（<kbd>Enter</kbd> 也會搜尋子資料夾） |
| <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>P</kbd> 或 <kbd>F1</kbd> | 命令選擇區 |
| <kbd>Ctrl</kbd>+<kbd>P</kbd> / <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>A</kbd> | 尋找你造訪過的資料夾，尋找分頁 |
| <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>1</kbd> … <kbd>6</kbd> | 詳細資料、格狀、欄位、卡片、清單、相片 |
| <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>D</kbd>、<kbd>F6</kbd> | 雙窗格，切換窗格 |
| <kbd>Shift</kbd>+<kbd>F5</kbd> / <kbd>Shift</kbd>+<kbd>F6</kbd> | 複製、移到另一個窗格 |
| <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>D</kbd> | 複製一份 |
| <kbd>Alt</kbd>+<kbd>P</kbd>、<kbd>Ctrl</kbd>+<kbd>B</kbd> | 預覽窗格，側欄 |
| <kbd>Space</kbd> | DirectLook |
| <kbd>F2</kbd> | 重新命名（選取多個項目時為批次重新命名） |
| <kbd>Ctrl</kbd>+<kbd>Z</kbd> / <kbd>Ctrl</kbd>+<kbd>Y</kbd> | 復原、重做 |
| <kbd>Ctrl</kbd>+<kbd>H</kbd> | 顯示隱藏項目 |

每個快速鍵都可以在 設定 › 動作 中更改：點選一個命令，然後按下新的按鍵。

</details>

<details>
<summary><b>專案結構</b></summary>

| 套件 | 內容 |
|---|---|
| `crates/rf-app` | Windows 介面，以及它的兩個程式：`rustyfiles` 與 `directlook`（`src/look/`） |
| `crates/rf-win` | Windows 與 Shell 整合，檔案操作引擎 |
| `crates/rf-core` | 兩個平台共用的模型：位置、歷史、項目、格式 |
| `crates/rf-archive` | 壓縮檔操作：瀏覽、解壓縮、建立、編輯 |
| `crates/rf-nearby` | Ferry，與 macOS 應用程式共用 |
| `crates/rf-convert` | 轉換器的核心：什麼能變成什麼，以及寫出 |
| `crates/rf-launcher` | 安裝程式放在應用程式旁的小型 `rustyfiles.exe` |
| `crates/rf-linux` | Linux 版，進行中 |
| `crates/rf-player` | DirectLook 的影片與音訊播放器 |
| `crates/rustdecoder` | 我們自己的影片引擎，仍在開發中：MP4/MOV 與 MKV/WebM；H.264、HEVC、VP9 與 AV1 透過 D3D11 Video 在顯示卡上解碼，在其測試中與 ffmpeg / dav1d 逐位元一致；ProRes 與 DNxHR 在 CPU 上處理；音訊與 A/V 同步（[設計](docs/design/rustdecoder.md)） |
| `macos/`、`crates/rf-mac` | macOS 應用程式（AppKit）及其與 Rust 核心的橋接 |

Windows 介面以 [GPUI](https://gpui.rs) 建構，這是 Zed 編輯器背後的框架。它的 Windows 層是一個分支，加入了 GPU／CPU 切換功能：
[gelenmedya/gpui-pre-windows](https://github.com/gelenmedya/gpui-pre-windows)。

</details>

<details>
<summary><b>環境變數</b></summary>

| 變數 | 效果 |
|---|---|
| `RUSTYFILES_RENDERER` = `gpu`、`cpu` 或 `auto` | 強制指定視窗在哪裡繪製 |
| `RUSTYFILES_CONFIG_DIR` = 資料夾 | 將設定保存在另一個資料夾（可攜式使用） |
| `RUSTYFILES_MULTI_INSTANCE=1` | 允許同時執行多個副本（測試用） |
| `RUSTYFILES_FRAME_LOG=1` | 記錄影格時間 |
| `RUSTYFILES_LOOK_TRACE=1` | 將 DirectLook 的計時記錄到 stderr |
| `RUSTYFILES_MUTE=1` | DirectLook 靜音播放（測試用） |

設定儲存於 `%APPDATA%\rustyfiles\settings.toml`，DirectLook 的設定則在其旁的 `directlook.toml` 中。

</details>

<details>
<summary><b>它是如何製作的</b></summary>

rustyfiles 是以 AI 程式設計工具撰寫的，這並不是秘密。一位開發者決定要建置什麼、它應該如何運作，在真實的電腦上（雙螢幕、日常工作）試用每一項變更，並淘汰站不住腳的部分。
AI 寫了大部分的程式碼；但決定什麼能出貨的，不是它。

確保這一點誠實的做法：

- **測試。** 每次變更推送之前，會執行超過 4,000 項自動化測試。
- **測量。** 速度數字來自應用程式內建的測試（設定 › 速度測試），因此任何人都能在自己的機器上驗證。
- **回報。** 錯誤來自使用它的人。每個議題都會得到回覆，修正會公開進行，而回報的人在結案前會被請求試用。
- **程式碼。** 全部都在這裡，依 MIT 授權，供你閱讀與評斷。

為何選擇 Rust：檔案管理員必須在資料夾有 100,000 個檔案時依然快速，而且絕不能遺失任何人的資料。Rust 在沒有垃圾回收器的情況下提供速度，並在出貨之前排除了整類的當機。
rustyfiles 是從頭撰寫的全新應用程式，而不是 Explorer 的重寫；它與 Explorer 並存，並且不會更動磁碟上的任何 Windows 內容。

</details>

## 狀態

rustyfiles 還很年輕，它的作者每天都用它取代 Explorer。macOS 應用程式是同一核心上的第一個測試版，Linux 版正在 main 上成長。歡迎回報錯誤與提交拉取請求。

## 媒體報導

- [Windows File Explorer feels boring after switching to this free, open-source file manager](https://www.howtogeek.com/windows-file-explorer-boring-switching-to-free-open-source-file-manager/), How-To Geek, 2026年12月
- [RustyFiles for Windows 11: File Explorer Alternative Adds Dual Panes, Fast Previews and Malware Warnings](https://windowsforum.com/news/rustyfiles-for-windows-11-file-explorer-alternative-adds-dual-panes-fast-previews-and-malware-warnings.456774/), WindowsForum, 2026年12月

## 收錄於

- [AlternativeTo](https://alternativeto.net/software/rustyfiles/about/)，作為 File Explorer 的替代品
- [Awesome GPUI](https://github.com/zed-industries/awesome-gpui#productivity)，列於 Productivity 類別
- [Awesome Rust](https://github.com/rust-unofficial/awesome-rust#file-manager)，列於 File manager 類別
- [Scoop](https://scoop.sh)，來自其自己的 bucket（見 [安裝](#安裝)）

## 貢獻者

已有一百多人為 rustyfiles 提交過程式碼。目前貢獻最多的是：[oakawol](https://github.com/oakawol), [denfry](https://github.com/denfry), [ElectroUndead](https://github.com/ElectroUndead), [pham-noah](https://github.com/pham-noah), [MSedgeMC](https://github.com/MSedgeMC), [NKrN2](https://github.com/NKrN2), [jokwa135](https://github.com/jokwa135), [ericplane](https://github.com/ericplane), [EgeKayseri](https://github.com/EgeKayseri), [RightFS](https://github.com/RightFS), [Ruchir317](https://github.com/Ruchir317), [JosueMeserom](https://github.com/JosueMeserom)。

發現安全問題並私下回報、讓問題在別人知道之前就獲得修復的人：[Ruchir317](https://github.com/Ruchir317), [ericplane](https://github.com/ericplane), [nqt-mnm](https://github.com/nqt-mnm), [Liam-G](https://github.com/Liam-G), [AlvistCruise](https://github.com/AlvistCruise), [pmrochen](https://github.com/pmrochen)。

每一位提出 issue、測試測試版或在 Discord 上幫助他人的人，也都是其中的一員。完整名單見 [GitHub](https://github.com/gelenmedya/rustyfiles/graphs/contributors)。

## 支持者

rustyfiles 免費，並將一直免費。以下使用者透過 [GitHub Sponsors](https://github.com/sponsors/gelenmedya) 與 [Buy Me a Coffee](https://buymeacoffee.com/ozerguzel) 支持它的開發。謝謝！

- [mul0095](https://github.com/mul0095)
- [nqt-mnm](https://github.com/nqt-mnm)

## 致謝

rustyfiles 建立在其他人的成果之上，一路上借鑑了許多想法。

[Files](https://github.com/files-community/Files) 展示了現代 Windows 檔案管理員可以是什麼樣子。它的功能清單是我們的核對表，它的設定與版面塑造了我們的，而它以 Files 取代 Explorer 作為預設檔案管理員的做法，也引導了我們。感謝 Files 社群。

[GPUI](https://gpui.rs)，即 [Zed](https://github.com/zed-industries/zed) 編輯器的 UI 框架，在 Windows 上以 GPU 繪製 rustyfiles 的每一個像素，並讓如此快速的視窗成為可能。感謝 Zed 團隊的建置與分享，也感謝 [Longbridge](https://github.com/longbridge) 提供我們在早期版本中使用的元件。

DirectLook 承襲 macOS Quick Look 的理念，而 [QuickLook](https://github.com/QL-Win/QuickLook)（由 Paddy Xu 製作）率先將它帶到 Windows。rarchive 的 RAR 格式是從 Alexander Roshal 的 UnRAR 原始碼中學來的。

以 [windows-rs](https://github.com/microsoft/windows-rs)、[Velopack](https://velopack.io)（安裝與更新）、[Lucide](https://lucide.dev) 圖示、[zip](https://github.com/zip-rs/zip2)、
[sevenz-rust2](https://github.com/hasenbanck/sevenz-rust)、[tar](https://github.com/alexcrichton/tar-rs)、
[notify](https://github.com/notify-rs/notify) 等眾多套件建構而成。圖片使用了 Atelier Triay 的
[Bricolage Grotesque](https://github.com/ateliertriay/bricolage)、
[Instrument Sans](https://fonts.google.com/specimen/Instrument+Sans) 與 [Doto](https://fonts.google.com/specimen/Doto)。

## 授權

MIT，見 [LICENSE](LICENSE)。GPUI 分支在其自己的儲存庫中保留 Zed 的 Apache-2.0 授權。
