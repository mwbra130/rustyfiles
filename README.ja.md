<p align="center">
  <b>日本語</b> ·
  <a href="README.zh-CN.md">简体中文</a> ·
  <a href="README.zh-TW.md">繁體中文</a> ·
  <a href="README.md">English</a> ·
  <a href="README.de.md">Deutsch</a> ·
  <a href="README.es.md">Español</a> ·
  <a href="README.fr.md">Français</a> ·
  <a href="README.ar.md">العربية</a> ·
  <a href="README.pt-BR.md">Português (Brasil)</a> ·
  <a href="README.ru.md">Русский</a> ·
  <a href="README.tr.md">Türkçe</a>
</p>

<p align="center"><sub>これは翻訳です。正確な内容は英語版の <a href="README.md">README</a> を参照してください。</sub></p>

<img alt="rustyfiles: Windows と macOS のためのファイルマネージャー。フリーズしない。Rust で書かれている。10万ファイルのフォルダーを開いた rustyfiles のウィンドウを描いたもので、105 ms で開いた" src="docs/readme/cover.png" width="100%">

<p align="center">
  <b>ディスクを待つことのないファイルマネージャー。</b><br>
  タブ、デュアルペイン、フォルダーのように開ける書庫、<kbd>Space</kbd> でのプレビュー。<br>
  Rust でゼロから書かれ、Windows、そして今では macOS のためのものです。
</p>

<table align="center">
  <tr>
    <td align="center" width="25%"><h3>0.1 s</h3>100,000 ファイルのフォルダーを開くまで<br><sub>File Explorer: 1.15 秒</sub></td>
    <td align="center" width="25%"><h3>17×</h3>10,000 個の小さいファイルのコピーが速い<br><sub>1.0 秒、File Explorer: 17 秒</sub></td>
    <td align="center" width="25%"><h3>0.02 s</h3>20,000 ファイルをごみ箱へ送るまで<br><sub>Windows のエンジン: 2.3 秒</sub></td>
    <td align="center" width="25%"><h3>10×</h3>公式の UnRAR より速い RAR<br><sub>自前のエンジン rarchive</sub></td>
  </tr>
</table>

<p align="center">
  <a href="https://github.com/gelenmedya/rustyfiles/releases/latest"><img alt="最新バージョン" src="https://img.shields.io/github/v/release/gelenmedya/rustyfiles?label=download&labelColor=232326&color=ff6a1a"></a>
  <a href="https://github.com/gelenmedya/rustyfiles/releases"><img alt="ダウンロード数" src="https://img.shields.io/endpoint?url=https%3A%2F%2Fraw.githubusercontent.com%2Fgelenmedya%2Frustyfiles%2Fbadges%2Fdownloads.json"></a>
  <img alt="Windows 11、x64 と ARM64" src="https://img.shields.io/badge/Windows_11-x64_%7C_ARM64-3d3d44?labelColor=232326">
  <img alt="macOS 26、Apple silicon と Intel、ベータ版" src="https://img.shields.io/badge/macOS_26-Apple_silicon_and_Intel_(beta)-3d3d44?labelColor=232326">
  <a href="https://github.com/gelenmedya/rustyfiles/releases/latest"><img alt="すべてのリリースは VirusTotal でスキャンされ、そのレポートはリリースノートの末尾にリンクされている" src="https://img.shields.io/badge/VirusTotal-every_release_scanned-3d3d44?labelColor=232326"></a>
  <a href="LICENSE"><img alt="MIT ライセンス" src="https://img.shields.io/badge/license-MIT-3d3d44?labelColor=232326"></a>
</p>

<p align="center">
  <a href="https://github.com/gelenmedya/rustyfiles/releases/latest/download/rustyfiles-win-Setup.exe"><img alt="Windows 版をダウンロード" src="https://img.shields.io/badge/Download_for_Windows-FF6A1A?style=for-the-badge&logo=windows11&logoColor=white"></a>
  <a href="https://github.com/gelenmedya/rustyfiles/releases/latest/download/rustyfiles-mac.dmg"><img alt="macOS 版（ベータ）をダウンロード" src="https://img.shields.io/badge/Download_for_macOS_(beta)-232326?style=for-the-badge&logo=apple&logoColor=white"></a>
  <a href="https://sourceforge.net/projects/rustyfiles/"><img alt="Download from SourceForge" src="https://img.shields.io/badge/SourceForge-232326?style=for-the-badge&logo=sourceforge&logoColor=white"></a>
  <br>
  <a href="https://rustyfiles.com"><img alt="ウェブサイト" src="https://img.shields.io/badge/rustyfiles.com-232326?style=flat-square&logo=googlechrome&logoColor=white"></a>
  <a href="https://discord.gg/rustyfiles"><img alt="Discord に参加" src="https://img.shields.io/badge/Discord-5865F2?style=flat-square&logo=discord&logoColor=white"></a>
  <a href="https://github.com/sponsors/gelenmedya"><img alt="GitHub でスポンサーになる" src="https://img.shields.io/badge/Sponsor-EA4AAA?style=flat-square&logo=githubsponsors&logoColor=white"></a>
  <a href="https://www.buymeacoffee.com/ozerguzel"><img alt="コーヒーをおごる" src="https://img.shields.io/badge/Buy_me_a_coffee-FFDD00?style=flat-square&logo=buymeacoffee&logoColor=black"></a>
  <br>
  <sub>一人で開発しています。rustyfiles が毎日使うファイルマネージャーになったら、ぜひ支援をご検討ください。</sub>
</p>

> [!WARNING]
> **Microsoft Defender などのウイルス対策ソフトが、ダウンロードしたファイルをトロイの木馬（例: "Trojan:Win32/Wacatac.B!ml"）として検出することがあります。これは誤検知です。**
> 機械学習による推定で、インストーラー（Velopack）がアプリの横に置く小さなランチャーが対象です。1.1.6 以降、このランチャーはこのリポジトリからビルドした独自のもの（`crates/rf-launcher`）で、インストーラー、ポータブル zip、更新済みのすべてのコピーに入っています。
> すべてのリリースに署名するため、SignPath Foundation のコード署名証明書を引き続き待っています。ファイルは Microsoft に報告済みです。詳細と最新情報は [#1200](https://github.com/gelenmedya/rustyfiles/issues/1200) をご覧ください。 Defender やブラウザーがダウンロードを削除する場合は、[SourceForge のミラー](https://sourceforge.net/projects/rustyfiles/)をお試しください。同じリリースがそちらでは警告なしでダウンロードできたという報告が複数あります。

> [!IMPORTANT]
> **rustyfiles は、このリポジトリの [Releases](https://github.com/gelenmedya/rustyfiles/releases)、[rustyfiles.com](https://rustyfiles.com)（ここにリンクしています）、[Scoop バケット](https://github.com/gelenmedya/scoop-rustyfiles)、または [SourceForge のミラー](https://sourceforge.net/projects/rustyfiles/) からだけ入手してください。**
> インストール済みのものは Releases から自動で更新されます。rustyfiles.org などのサイトや、別のアカウントにあるこのリポジトリのコピーは私のものではなく、rustyfiles.org が提供したダウンロードは私たちのファイルではありませんでした。rustyfiles の誰も、インストールや修正のためにコマンドを PowerShell や「ファイル名を指定して実行」に貼り付けるよう求めることはありません。そうするコメントやメッセージはマルウェアです。GitHub は各リリースファイルの SHA-256 をファイルの横に表示し、すべてのリリースのノートは VirusTotal のスキャン結果で終わります。

<p align="center">
  <a href="https://trendshift.io/repositories/346358?utm_source=trendshift-badge&amp;utm_medium=badge&amp;utm_campaign=badge-trendshift-346358"><img alt="rustyfiles on Trendshift: repository of the day" src="https://trendshift.io/api/badge/trendshift/repositories/346358/daily" width="250" height="55"></a>
  <a href="https://trendshift.io/repositories/346358?utm_source=trendshift-badge&amp;utm_medium=badge&amp;utm_campaign=badge-trendshift-346358"><img alt="rustyfiles on Trendshift: Rust repository of the day" src="https://trendshift.io/api/badge/trendshift/repositories/346358/daily?language=Rust" width="250" height="55"></a>
</p>

<table>
  <tr>
    <td width="33%" valign="top">
      <b>ディスクを待たない</b><br>
      一覧表示、アイコン、サムネイル、コンテキストメニュー、そしてすべてのコピーは、ウィンドウのスレッドから離れて動きます。
      遅いネットワーク共有や10万ファイルのフォルダーでも、固まることはありません。
    </td>
    <td width="33%" valign="top">
      <b>Explorer の仕事を、より速く</b><br>
      タブ、デュアルペイン、書庫のフォルダー化、即時検索のための名前インデックス、一括名前変更、元に戻す操作、
      そして独自のコピーエンジン。小さいファイルでは17倍速い。
    </td>
    <td width="33%" valign="top">
      <b>無料で、あなたのもの</b><br>
      アカウント不要、広告なし、どこにも送信しない。MIT ライセンスで、ここにあるすべての行を読めます。
      更新はバックグラウンドで静かにインストールされます。
    </td>
  </tr>
</table>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/readme/projects-dark.png">
  <img alt="Projects フォルダーを詳細表示で開いた rustyfiles。タブ、パンくずバー、サイドバーに固定されたフォルダーがあり、ウィンドウはデスクトップの壁紙の上のガラスになっている" src="docs/readme/projects-light.png" width="100%">
</picture>

<sub>Windows、HyperGlass 背景付き（GPU 専用、設定 › 外観）。既定は Explorer と同じ Mica です。</sub>

## 速さ

<img alt="フォルダーを開く速さ: rustyfiles と File Explorer、Files、Arke、Sigma の比較" src="docs/readme/compare-speed.png" width="100%">

100,000 ファイルのフォルダーは、rustyfiles がバックグラウンドで動いていれば（設定 › 詳細設定）101 ms、アプリのコールドスタートからでも 237 ms で開きます。
File Explorer は 1.15 秒かかります。rustyfiles は、計測したすべてのファイルマネージャーの中で最速でした。Arke も含め、すべてのフォルダーで、コールドスタートからでもバックグラウンドで動いていても。数値はアプリに組み込まれた速度テスト（設定 › 速度テスト）から取ったもので、お使いの PC でも確かめられます。

<details>
<summary><b>すべての測定値と、その取り方</b></summary>

#### フォルダーを開く

アプリを起動してから、新しいウィンドウでフォルダーの一覧が動かなくなるまでの時間。ウォームアップの後の3回の中央値で、どのアプリでも、フォルダーとプログラムはすでに Windows のファイルキャッシュに入っている状態です。「バックグラウンド」: アプリのプロセスがすでに動いていた状態で、rustyfiles、Arke、Files は初期設定でプロセスを残します（rustyfiles: 設定 › 詳細設定 › ウィンドウを閉じてもバックグラウンドで実行を続ける）。「新規起動」: そのアプリのプロセスが1つも動いていない状態。

| フォルダー | rustyfiles（バックグラウンド） | rustyfiles（新規起動） | File Explorer | [Files](https://files.community)（バックグラウンド） | [Arke](https://github.com/Koimsurai/Arke)（バックグラウンド） | Arke（新規起動） | [Explorer++](https://explorerplusplus.com) | [Double Commander](https://doublecmd.sourceforge.io) |
|---|--:|--:|--:|--:|--:|--:|--:|--:|
| 空のフォルダー | **52 ms** | 180 ms | 972 ms | 700 ms | 74 ms | 291 ms | 494 ms | 544 ms |
| 1,000 ファイル | **52 ms** | 195 ms | 1,147 ms | 1,489 ms | 78 ms | 300 ms | 824 ms | 590 ms |
| 10,000 ファイル | **55 ms** | 216 ms | 1,088 ms | 1,707 ms | 84 ms | 313 ms | 1,986 ms | 589 ms |
| 100,000 ファイル | **101 ms** | 237 ms | 1,148 ms | 3,962 ms | 111 ms | 362 ms | 14,913 ms | 1,395 ms |
| 2,000 枚の写真 | **49 ms** | 191 ms | 1,152 ms | 1,401 ms | 51 ms | 302 ms | 839 ms | 548 ms |
| 100,000 ファイルを一覧した後のメモリ | 52 MB | 63 MB | 87 MB | 278 MB | 73 MB | 66 MB | 226 MB | 140 MB |

[Sigma File Manager](https://github.com/aleksey-hoffman/sigma-file-manager) は 346 ms で起動します。開くフォルダーを指定できないため、専用の行はありません。1台のマシン（Ryzen 7 9800X3D、32 GB、NVMe SSD、Windows 11）で計測。rustyfiles 1.1.5、Files 4.3、Arke 0.12 は 2026-12-08 に、File Explorer（空のフォルダーを除く）、Explorer++ と Double Commander は 2026-12-02 に計測しました。メモリはウィンドウ自身のプロセスのプライベートワーキングセット（タスクマネージャーの数値）で、複数のプロセスを持つアプリでは、そのプロセスだけを数えています。

#### 変化し続ける10万ファイルのフォルダー

フォルダーを開き、1ファイルを選択し、5秒間バックグラウンドで毎秒約1,000ファイルの名前を変更した状態:

| | |
|---|--:|
| 起動から一覧表示まで（100,001 ファイル） | 315 ms |
| 一覧は変更に追随する | 約750 msごと |
| フォルダーの再読み込み（バックグラウンドスレッド） | 約70 ms |
| 更新ごとの UI スレッドの作業 | 7〜8 ms |
| 選択とカーソル | 選択したファイルに留まる |

同じフォルダーを7.7秒間スクロールして戻したときのフレーム時間。選択（とそのプレビューペイン）は半秒ごとに移動し、バックグラウンドで毎秒約680ファイルの名前が変わる。200 Hz のディスプレイでの計測:

| | 中央値 | p95 | p99 | 最悪 |
|---|--:|--:|--:|--:|
| UI スレッドでのフレームコスト | 2.1 ms | 4.6 ms | 7.9 ms | 16.8 ms |
| フレーム間の時間 | 3.3 ms | 5.3 ms | 9.9 ms | 17.3 ms |

7.7秒で 2,182 フレーム。60 Hz の1フレームより長い間隔が1回ありました。`RUSTYFILES_TRACE_LIVE=1` と `RUST_LOG=warn,rf_app=info` で自分で測定でき、`GPUI_FRAME_LOG=frames.tsv` でフレームを記録できます。

#### 開いているウィンドウで新しいタブ

| フォルダー | 一覧が落ち着くまでの時間 |
|---|--:|
| 1,000 ファイル | 約48 ms |
| 10,000 ファイル | 約46 ms |
| 100,000 ファイル | 約129 ms |

タブが1つ増えるごとに約3 MB のメモリを使います（1タブ: 約32 MB、25タブ: 約103 MB）。

#### ファイル名で検索

rustyfiles はローカルドライブの名前インデックスを保持し、検索はそれで答えます。ユーザーフォルダーのすべてのサブフォルダーを、3.6 million のファイルとフォルダーを対象に「rapor」で検索し、画面上の結果が変わらなくなるまで計測:

| | 時間 |
|---|--:|
| rustyfiles 0.4 | **0.38 s** |
| File Explorer | 1.8 s（4回中の最速。ほかは 11〜32 秒） |

インデックスは異なる名前をそれぞれ1回だけ保存します。4.8 million のエントリーがあっても、異なる名前が 490 thousand しかないドライブは 61 MB です。rustyfiles の実行中はフォルダー監視がインデックスを最新に保ちます。実行の合間は、NTFS の変更ジャーナル（管理者権限なしで読み取る）が変更されたフォルダーを教えてくれるので、起動時にはそれらだけを再度一覧します。ここでは C: で 0.2 秒、歩き回ると 30 秒。アプリデータ、キャッシュ、`node_modules`、`.git` は除外されます。その中で始めた検索はディスクを歩き回ります:

| `C:\Windows` 以下の `*.dll`（342,492 項目、116,851 フォルダー、キャッシュ温まった状態） | 時間 |
|---|--:|
| rustyfiles | **7.8 s** |
| `dir /s /b` | 53 s |
| PowerShell `Get-ChildItem -Recurse` | 105 s |

6つのバックグラウンド優先スレッドで検索するので、マシンの残りは反応を保ちます。また、ジャンクションは辿らないため、454 件少ない重複を見つけます。

#### スペースキーでのプレビュー（DirectLook）

| ファイル | キーを押してから内容が準備できるまで |
|---|--:|
| JPEG、3840 × 2160 | 24〜86 ms |
| 構文ハイライト付きのソースコード | 23〜44 ms |
| 7z 書庫（中身を一覧） | 19〜31 ms |
| MP3（タグ、歌詞） | 27〜32 ms |
| H.264 動画、1080p | 最初のフレームまで 146〜185 ms |

#### 書庫

自前のエンジン [rarchive](https://github.com/gelenmedya/rarchive) で RAR を読み、公式の UnRAR と比較しました（すべてのデータをデコードし、すべての CRC を確認。書庫はファイルキャッシュ内）:

| 書庫 | UnRAR | rarchive |
|---|--:|--:|
| 1.3 GB、32 MB 辞書、195 ファイル | 2.79 s | **0.28 s**（10×） |
| 400 MB ソリッド | 0.95 s | **0.21 s**（4.5×） |
| 400 MB、520 ファイル | 1.03 s | **0.063 s**（16×） |

#### コピー

<img alt="コピーの速さ: rustyfiles と File Explorer、robocopy、FastCopy、TeraCopy の比較" src="docs/readme/copy-speed.png" width="100%">

1つの NVMe SSD からもう1つへ（C: から E:）。各ツールが完了を表示するまでの時間の、3回の中央値:

|  | rustyfiles | File Explorer / Files（Windows のエンジン） | robocopy /MT:16 | FastCopy 5.12 | TeraCopy |
|---|--:|--:|--:|--:|--:|
| 小さいファイル 10,000 個（40 MB） | **1.0 s** | 17.0 s | **1.0 s** | 5.1 s | 5.3 s |
| 写真とクリップ 150 個（3.3 GB） | **0.70 s** | 1.32 s | 0.82 s | 0.98 s | 3.02 s |
| 4.3 GB のファイル1つ | 1.53 s | 1.92 s | 1.66 s | **1.35 s** | 3.41 s |
| 小さいファイル 10,000 個を DRAM なしの SSD へ（exFAT） | 3.9 s | 44.9 s | **2.0 s** | 32.5 s | 17.4 s |

回転式ディスク（USB ケース入りも含む）では、rustyfiles は File Explorer と同じように1度に1ファイルずつコピーします。

#### 削除と展開

|  | rustyfiles | Windows のエンジン（File Explorer） |
|---|--:|--:|
| 20,000 ファイル（2.48 GB）をごみ箱へ | **0.02 s** | 2.3 s |
| 10,000 ファイルの ZIP を展開 | **3.2 s** | 26.2 s |

ごみ箱の競争は [Arke 自身のテスト](https://github.com/Koimsurai/Arke/blob/main/docs/benchmarks.md) です: 1,000 ファイルのフォルダー 20 個を、Delete キーを押してからフォルダーが消えるまで計測。同じファイルで Arke 0.12 は 22 ms でした（3回の中央値。rustyfiles は 19 ms）。

コピーエンジンは、名前の衝突を自分で処理し（置き換え、スキップ、両方残す）、一時停止と再開ができ、すべてのコピーをバイト単位で検証でき、速度に上限を設けられます。コピーのテストスクリプトは `crates/rf-win/examples/copybench.rs` です。

すべての数値: 1台のマシン（Ryzen 7 9800X3D、32 GB、NVMe SSD、Windows 11）、2026年11月と12月。

</details>

## 主な機能

- **ブラウズ。** タブはドラッグして別のウィンドウに出せます。保存したセッション、デュアルペイン、詳細、グリッド、一覧、列、フォトの表示、グループ化、プレビューペイン、色タグ、Shelf、ネットワーク共有、FTP と SFTP。
- **ファイル。** 元に戻す・やり直し、一括名前変更、フォルダーサイズのオンデマンド計算、ツリーマップ付きのディスク使用量、Explorer のコンテキストメニュー全体、他のすべてのアプリとのドラッグ＆ドロップ。
- **書庫。** ZIP、7z、RAR、tar、ISO をフォルダーのように開けます。ZIP、7z、tar は中身を編集できます。
- **変換。** 右クリック › 変換で、画像、音声、動画、ドキュメント、表、書庫を別の形式にします。
- **検索。** ドライブの名前インデックスと、アプリ、ファイル、ブックマーク、Windows の設定を探すクイック検索（<kbd>Alt</kbd>+<kbd>Space</kbd>）。
- **Windows。** 任意で既定のファイルマネージャーに。<kbd>Win</kbd>+<kbd>E</kbd> や他のアプリの「開く」「保存」ダイアログも含む。実験的: Dock、スタート、デスクトップ（Explorer の代わりにも）。
- **49 言語**。システムの言語に従います。

<details>
<summary><b>すべての機能を詳しく</b></summary>

**ブラウズ。** タブはドラッグして並べ替えたり、新しいウィンドウに出したりできます。タブは固定でき、名前を付けられます。ウィンドウのタブを、分割ペインを含めて名前付きのセッションとして保存し、後で開き直せます。新しいタブはホームか、今いるフォルダーで開きます（設定 › 全般）。デュアルペイン。詳細、グリッド、一覧、列の表示（一覧は Explorer と同じく列ごとに埋められます）、画像をそれぞれの縦横比で並べるフォト表示（<kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>6</kbd>）、Explorer のコンパクト表示のようなコンパクト項目、グループ化、プレビューペイン、検索、色タグ、Shelf、ライブラリ、ネットワーク共有、FTP と SFTP（サーバーのフォルダーをタブで開けます）。詳細表示は複数の列で並べ替えられます（2つ目の見出しを <kbd>Shift</kbd>+クリック）。サムネイルはディスクに保存されるので、フォルダーは2回目から速く開きます（設定 › ファイル）。Git の状態の列。フォルダーサイズはオンデマンド: 「サイズを計算」をクリックすると、再起動後も覚えており、ディスク上のサイズを表示できます。フォルダーまたはドライブの「ディスク使用量を表示」は、場所を取っているものを大きい順に一覧し、クリックして辿れるツリーマップと並べて表示し、中身が同じファイルを見つけて、余分なコピーを1つずつ残してごみ箱に送れます。ライブラリやギャラリーなどの仮想フォルダーは rustyfiles で開き、Windows が「この PC」に一覧するデバイス（USB 接続の電話や Phone Link）はホーム画面の「デバイス」に現れます。Windows が認識するクラウドフォルダー（OneDrive、Proton Drive、Dropbox、MEGA など）はサイドバーにあります。

**ファイル。** 名前の変更、コピー、移動、ごみ箱への削除、フォルダーの平坦化について、元に戻すとやり直しができます。一括名前変更。もう一方のペインへの複製、コピー、移動。コピーしたテキストや画像を新しいファイルとして貼り付け。Send to を含む Explorer のコンテキストメニュー全体、Explorer、デスクトップ、ブラウザー、Outlook とのドラッグ＆ドロップ、そしてタブ、固定したフォルダー、フォルダー、プログラムへのドロップ先。ファイルを他のコンピューターに送るには [Ferry](#ferry) を、ダウンロードには [HyperDownload](#hyperdownload) を使います。

**書庫。** ZIP、7z、RAR、tar 系、ISO をフォルダーのように開きます。パスワード付きの ZIP、7z、RAR も含みます。ZIP、7z、tar の中では追加、削除、名前変更ができます。ZIP、7z、tar.zst の作成はどのコアでも可能です。読み取りは自前の純 Rust エンジン [rarchive](https://github.com/gelenmedya/rarchive)（[crates.io にも](https://crates.io/crates/rarchive)）で行い、1.3 GB の WinRAR 書庫を UnRAR の10倍速くデコードします。

**変換。** 右クリック › 変換は、画像（JPEG、PNG、WebP、AVIF、GIF、ICO、JPEG XL、SVG、入力にはカメラの RAW も）、音声（MP3、AAC、FLAC、WAV、AIFF、OGG、入力には Opus も）、動画（MP4、音声のみ、アニメーション GIF、1コマを画像に）、ドキュメント（Markdown、HTML、テキストから PDF と DOCX へ、画像を1つの PDF に、PDF のページを画像に）、表（CSV、TSV、XLSX、ODS、JSON、HTML、Markdown）、書庫（ZIP、7z、tar.zst へ）を、元のファイルの隣に別の形式で書き出します。コードは自前で、AAC と動画には Windows 自身のエンコーダーを使います。ファイルを中クリックすると、変換できる形式のリングが開きます。<kbd>Shift</kbd>+クリックで形式のオプション（品質、ビットレートなど）を尋ね、既定として保持することもできます。`rustyfiles convert <ファイル> --to <形式>` でターミナルからも同じことができます。

**Windows。** 任意で既定のファイルマネージャーに: フォルダー、<kbd>Win</kbd>+<kbd>E</kbd>、この PC、ごみ箱が rustyfiles で開きます。任意で、他のアプリの「開く」「保存」「フォルダーの選択」ダイアログも rustyfiles で開けます（設定 › 詳細設定）。そこにあるピンのボタンで、アプリごとに開始フォルダーを保持できます。フォトや他の Store アプリで開いた写真や動画は、そのフォルダーと一緒に来るので、前へ・次へが機能します。Explorer の `/select,` と `shell:` のパスも動きます。Mica、ダークモード、システムのアクセントカラー。ゲームやレンダリングが GPU を使い切ると、描画は CPU に移り、ちらつきなく戻ります。設定は12のカテゴリーに分かれ、ホームのクイックセットアップは rustyfiles を最も活かす項目をワンクリックで並べます。スクリーンリーダーは、ファイル一覧、タブ、サイドバー、ツールバー、「開く」「保存」ウィンドウを読み上げます。

**アドレスバーのコマンド。** Explorer と同じく、<kbd>Ctrl</kbd>+<kbd>L</kbd> を押し、`cmd`、`powershell`、`wt`、`code .` と入力して <kbd>Enter</kbd> を押します。その文字列は最初に場所（パス、ドライブ、`%VAR%`、`shell:`）として解釈されます。開いているフォルダーにその名前のフォルダーやファイルがあれば、そちらが常に優先されます。そのような場所がない場合にだけ、最初の語を名前を指定して実行のように、プログラムとして探し、開いているフォルダーで起動します。補完からは何も起動せず、管理者権限も求めません。設定 › ファイルとフォルダー › 動作のスイッチで無効にできます。

**整理。** フォルダー用のルール: 名前、拡張子、種類、サイズ、経過時間の条件と、1つの動作（移動、テンプレートから作ったフォルダーへの移動、名前の変更、ごみ箱）。手動の実行はすべての手順をプレビューに示し、「適用」まで何も動かしません。実行は元に戻せます。完全に削除されるものも、上書きされるものもありません。自動で動くルールは既定でオフです。

**検索。** クイック検索（<kbd>Alt</kbd>+<kbd>Space</kbd>）は、アプリ、ファイルとフォルダー、ブラウザーのブックマーク、Windows の設定ページを見つけます。よく開くものが先に来て、同じ文字で前に選んだものが最初の行になります。

**言語。** 49 の言語があり、システムの表示言語に従います（または設定 › 全般で選択）。インターフェースは日本語と英語で書かれています。ほかの言語は Files コミュニティの表現から始まり、そこから機械翻訳されています。右から左に読む名前とテキストは右から左に表示されます（@ialhabbal のおかげ）。インターフェース自体はまだ左右反転していません。修正は歓迎します。各言語は `crates/rf-app/locales/` にある1つの JSON ファイルです。

</details>

<img alt="rustyfiles で Windows の壁紙のフォルダーをグリッド表示し、そのうち1枚を選択して右のプレビューペインに表示している。HyperGlass の背景上" src="docs/readme/grid.png" width="100%">

## DirectLook

ファイルを選択して <kbd>Space</kbd> を押すと、動画と音声は専用のプレイヤーで、画像、テキストとコード、書庫の中身、そしてそれ以外のものは詳細カードで表示されます。フォルダーを開いたままで矢印キーを使えば、フォルダー内を移動できます。2つのファイルを選んで <kbd>Space</kbd> を押すと比較できます。テキストは選択してコピーできます。独立したプログラムとして動くので、重い動画がファイルマネージャーを重くすることはありません。有効にすると、Explorer やデスクトップでも動きます（設定 › DirectLook）。

## Ferry

同じネットワーク上の他のコンピューターにあるrustyfilesへ、ファイルとフォルダーを送れます。AirDrop のように: 右クリック › **Ferry で送る**。設定 › Ferry で有効にするまでオフです。

<img alt="設定 › Ferry。近くの2台のデバイス、測定済みの速度が出ているペア済みの Windows PC と、推定速度の MacBook。Windows の通知が MacBook からのファイルを受け入れるか尋ねており、ステータスバーには 61 パーセントの転送が表示されている" src="docs/readme/ferry.png" width="100%">

<sub>設定 › Ferry の図。架空のデバイスを使い、アプリ自身の言葉とレイアウトで描いたもの。</sub>

<details>
<summary><b>Ferry の仕組み</b></summary>

- エンドツーエンドで暗号化（TLS 1.3 付き QUIC）され、デバイスからデバイスへ直接届きます。サーバーもアカウントもなく、ネットワークの外には何も出ません。
- デバイスは Bluetooth のペアリングと同じ方法で組みます。両方が同じ6桁のコードを表示します。ペア済みのデバイスのファイルは確認なしで届きますが、それ以外は通知で先に確認されます。
- 自分のコンピューターを誰に見せるかを選べます: 誰にも見せない、ペア済みのデバイスだけ（既定）、または10分間だけ全員に。設定 › Ferry を開いている間は全員に見えるので、新しいデバイスが見つけられます。
- 途中で切れた転送は、止まったところから続きます。各ファイルは名前を確定する前に検証されます。受け取ったファイルには、ダウンロード済みの印が付くので、その中のプログラムを実行する前に SmartScreen が確認します。
- 各デバイスは推定速度を表示し、**速度をテスト** を押すと、両方向を数秒で測ります。
- macOS 版アプリは同じプロトコルを話します。その仕様は [docs/nearby-protocol.md](docs/nearby-protocol.md) に書かれています。Windows ファイアウォールが Ferry について尋ねることがあります。プライベートネットワークで許可してください。

</details>

## HyperDownload

rustyfiles 独自のダウンロードマネージャーで、アドオンです。設定 › アドオン › HyperDownload › **インストール**。1つのファイルを複数の接続で同時に取得し、止まったところで一時停止と再開ができ、トレントとマグネットリンクに対応し、ダウンロードのページがあり、完了する前から動画を DirectLook で再生できます。独立したプログラムです（[ソース](https://github.com/gelenmedya/hyperdownload)、MIT）。インストールをクリックしたときだけダウンロードされ、まず SHA-256 で確認され、いつでも削除できます。

## アドオン

設定 › アドオンには、同じ方法でインストールできる自作のアドオンがあと2つあります（MIT）。ウィンドウが固まらないタスクマネージャー **HyperTask**（[ソース](https://github.com/gelenmedya/hypertask)）は、Dock から Windows のタスクマネージャーの代わりに開けます。もう1つは Windows 用の GPU ターミナル **inalterm**（実験的、[ソース](https://github.com/gelenmedya/inalterm)）です。このページはストアです。行を開くと詳細が表示される一覧で、各アドオンには rustyfiles か Community の印が付き、カラーテーマをインストールして適用するテーマの部分もあります。

## Windows: HyperGlass（GPU 専用）と実験的な Dock・デスクトップ

既定ではオフで、まだ初期段階です。2台のモニターを持つ1台の PC で作って試しました。粗いところがあるかもしれません。見つけたことを報告してください。rustyfiles の4つの動かし方（設定 › 全般 › rustyfiles の動かし方）のうち3つでは、Explorer は下で動き続け、Windows のものはディスク上で削除も置き換えもされません。4つ目の Windows シェルとしての rustyfiles は、サインイン時に Explorer を起動しません。問題が起きたときは小さな番人が Explorer を戻し、アンインストールすればすべて元に戻ります。

<img alt="rustyfiles の Dock が下部にあるデスクトップ（3つのアイランド: スタートと検索、固定と実行中のアプリ、トレイと時計）。左には Dock のスタートパネルが開き、固定したアプリと最近のファイルが表示されている。中央には adobe で見つかったアプリを表示する HyperSearch。右にはコントロールセンターがあり、Wi-Fi、Bluetooth、イーサネット、再生中の曲、音量と明るさがある" src="docs/readme/shell.png" width="100%">

<sub>スタート、HyperSearch、コントロールセンター。同じデスクトップの3枚のスクリーンショットをまとめたもので、すべてが同時に開くわけではありません。</sub>

<details>
<summary><b>各部分の役割</b></summary>

- **HyperGlass**（設定 › 外観）は5つ目の背景です。ウィンドウの背景がガラスになり、その後ろにあるものを曲げてすりガラスにします。
- **Dock**（設定 › Dock、1つのスイッチ）は、Windows のタスクバーの代わりに、各モニターの下部に3つのガラスのアイランドを置きます。独自のスタートパネルと検索、ウィンドウのプレビュー付きの実行中と固定のアプリ、トレイのアイコン、コントロールセンター、通知パネルです。オンの間は、Windows キーを1回押すと Dock のスタートが開き、<kbd>Alt</kbd>+<kbd>Tab</kbd> で Dock の切り替えが開きます。Dock をオフにすると Windows のものが戻ります。
- **rustyfiles が描くデスクトップ**は Dock と一緒に来ます。壁紙とアイコンがあり、角を丸くするオプションがあります。
- **Dock のスタイル**（設定 › Dock）: 別々の島か1本のバーか。アプリをスタートと検索のすぐ隣に置くこともできます。
- **HyperIsland**（設定 › Dock › HyperIsland、既定ではオフ）: 真ん中の島が上へ伸びて、いま変わったことを見せます。音量、明るさ、始まった曲、ヘッドセット、充電器、キーボードの言語、安全に取り外せる USB ドライブです。
- **シェルとして。** Explorer がなくても <kbd>Win</kbd>+<kbd>R</kbd>、<kbd>Win</kbd>+<kbd>I</kbd>、<kbd>Win</kbd>+<kbd>Space</kbd> が動き、Windows の設定が開き、スクリーンショットは <kbd>Win</kbd>+<kbd>Shift</kbd>+<kbd>S</kbd>、コントロールセンターのボタン、または `rustyfiles --snip` で撮れます。その通知は、Windows 自身の OCR で読み取った画像内の文字をコピーできます。
- **HyperMouse**（既定ではオフ）: ポインターの動きがぼやけ、マウスを振るとポインターが大きくなります。
- **すべてのモニターの明るさ。** Windows は、ノートPCの画面にしかスライダーを持っていません。Dock のコントロールセンターは、モニターごとにスライダーを持ちます。外部モニターは DDC/CI で設定します。過去15年のほとんどのデスクトップモニターは、DisplayPort、HDMI、DVI 上でこれを話します。モニターにスライダーがない場合は、そのモニター自身のメニューで DDC/CI がオンかを確認してください。一部のドックや KVM スイッチ、アダプターはこれを通しません。

</details>

## macOS（ベータ版）

同じファイルマネージャーを、同じ Rust のコアの上に AppKit と Liquid Glass でネイティブに描いたものです。タブ、デュアルペイン、すべての表示、<kbd>Space</kbd> での Quick Look、フォルダーのように開ける書庫、一括名前変更、ディスク使用量、Shelf、色タグ、Git の状態、サーバーへの接続、Ferry、そして同じ49言語。Dock、デスクトップ、HyperSearch、DirectLook は当面 Windows にあります。HyperDownload の Mac 版は、独自のリリースで後から続きます。Apple silicon と Intel の Mac、macOS 26（Tahoe）。Windows 版と同じように自分で更新されます。

## インストール

> **rustyfiles は、このリポジトリの Releases、[rustyfiles.com](https://rustyfiles.com)、Scoop、[SourceForge](https://sourceforge.net/projects/rustyfiles/) からのみダウンロードしてください。** rustyfiles.org などの似たサイトは私たちのものではありません。rustyfiles.org は隠れた暗号資産マイナー入りのコピーを配布しています（[#1204](https://github.com/gelenmedya/rustyfiles/issues/1204)）。

**Windows。** [rustyfiles-win-Setup.exe をダウンロード](https://github.com/gelenmedya/rustyfiles/releases/latest/download/rustyfiles-win-Setup.exe)（約 50 MB）して開きます。Windows に「Windows によって PC が保護されました」と表示されたら、**詳細情報** をクリックしてから **実行** をクリックしてください。インストーラーはまだコード署名されておらず、すべてのリリースは [VirusTotal](https://www.virustotal.com) でスキャンされています（レポートはリリースノートの末尾にリンクされています）。rustyfiles は自動で開き、スタートメニューに入ります。管理者パスワードは不要で、更新はバックグラウンドで静かにインストールされます。

**macOS（ベータ版）。** [rustyfiles-mac.dmg をダウンロード](https://github.com/gelenmedya/rustyfiles/releases/latest/download/rustyfiles-mac.dmg)して開き、rustyfiles を「アプリケーション」にドラッグします。Apple による署名と公証があるので、ほかの Mac アプリと同じように開きます。

<details>
<summary><b>Scoop、ポータブル、ARM64、既定のファイルマネージャー、アンインストール</b></summary>

**[Scoop](https://scoop.sh) を使う場合:**

```powershell
scoop bucket add rustyfiles https://github.com/gelenmedya/scoop-rustyfiles
scoop install rustyfiles/rustyfiles
```

**ポータブル版または ARM64 版:** ポータブルの zip と ARM64 版インストーラー（`rustyfiles-win-arm64-Setup.exe`）が [Releases](https://github.com/gelenmedya/rustyfiles/releases) ページにあります。Windows 11 を推奨します。Windows 10 でも動作しますが、テストは少なめで、Mica など Windows 11 の一部の見た目は無地になります。1.3.2 から、実験的な Linux パッケージ（.deb、.rpm、AppImage、x86-64 と ARM 向け）も同じページにあります。

**rustyfiles でフォルダーと <kbd>Win</kbd>+<kbd>E</kbd>:** 設定 › 詳細設定 › 既定のファイルマネージャーとして設定 をオンにします。いつでもオフにできます。

**アンインストール**は、Windows の設定 › アプリから、ほかのアプリと同じように行います。rustyfiles が変更したものはすべて File Explorer に戻ります。

**アンインストールせずに rustyfiles のファイルが削除された後（ウイルス対策ソフト、壊れた更新）、他のアプリの「開く・保存」ダイアログが失敗する、またはクラッシュする?** rustyfiles を再度起動すると直ります。それでも起動しない場合は、次の PowerShell コマンドで、すべてのアプリに Windows 標準のダイアログが戻ります:

```powershell
Remove-Item -Recurse "HKCU:\Software\Classes\CLSID\{DC1C5A9C-E88A-4dde-A5A1-60F82A20AEF7}", "HKCU:\Software\Classes\CLSID\{C0B4E2F3-BA21-4773-8DBA-335EC946EB8B}"
```

</details>

<details>
<summary><b>ソースからのビルド</b></summary>

[Rust](https://rustup.rs) 1.95 以降と、「C++ によるデスクトップ開発」ワークロードの付いた Visual Studio Build Tools が必要です（依存関係の zstd が C のコードをコンパイルします）。

```powershell
git clone https://github.com/gelenmedya/rustyfiles
cd rustyfiles
.\scripts\install.ps1            # ビルドしてから、あなたのユーザー用にインストール
.\scripts\install.ps1 -Default   # 既定のファイルマネージャーにもする
.\scripts\install.ps1 -Uninstall
```

`cargo run --release -p rf-app --bin rustyfiles` は、インストールせずに起動します。macOS アプリは `macos/` と `crates/rf-mac` にあり、Windows のワークスペースの外にあります。

</details>

**質問やアイデアはありますか?** [Discord](https://discord.gg/rustyfiles) で声をかけてください。または [rustyfiles.com](https://rustyfiles.com) をご覧ください。

## 内部構造

<details>
<summary><b>キーボード</b></summary>

| キー | 動作 |
|---|---|
| <kbd>Ctrl</kbd>+<kbd>T</kbd> / <kbd>Ctrl</kbd>+<kbd>W</kbd> / <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>T</kbd> | 新しいタブ、タブを閉じる、閉じたタブを開き直す |
| <kbd>Ctrl</kbd>+<kbd>L</kbd> または <kbd>Alt</kbd>+<kbd>D</kbd> | アドレスバー |
| <kbd>Ctrl</kbd>+<kbd>F</kbd> | 検索（<kbd>Enter</kbd> でサブフォルダーも検索） |
| <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>P</kbd> または <kbd>F1</kbd> | コマンドパレット |
| <kbd>Ctrl</kbd>+<kbd>P</kbd> / <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>A</kbd> | 開いたことのあるフォルダーを探す、タブを探す |
| <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>1</kbd> … <kbd>6</kbd> | 詳細、グリッド、列、カード、一覧、フォト |
| <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>D</kbd>、<kbd>F6</kbd> | デュアルペイン、ペインの切り替え |
| <kbd>Shift</kbd>+<kbd>F5</kbd> / <kbd>Shift</kbd>+<kbd>F6</kbd> | もう一方のペインへコピー、移動 |
| <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>D</kbd> | 複製 |
| <kbd>Alt</kbd>+<kbd>P</kbd>、<kbd>Ctrl</kbd>+<kbd>B</kbd> | プレビューペイン、サイドバー |
| <kbd>Space</kbd> | DirectLook |
| <kbd>F2</kbd> | 名前の変更（複数選択時は一括名前変更） |
| <kbd>Ctrl</kbd>+<kbd>Z</kbd> / <kbd>Ctrl</kbd>+<kbd>Y</kbd> | 元に戻す、やり直し |
| <kbd>Ctrl</kbd>+<kbd>H</kbd> | 隠し項目を表示 |

どのショートカットも、設定 › 操作 で変更できます。コマンドをクリックしてから、新しいキーを押してください。

</details>

<details>
<summary><b>プロジェクトの構成</b></summary>

| クレート | 内容 |
|---|---|
| `crates/rf-app` | Windows のインターフェースと、その2つのプログラム `rustyfiles` と `directlook`（`src/look/`） |
| `crates/rf-win` | Windows とシェルの統合、ファイル操作エンジン |
| `crates/rf-core` | 両プラットフォームで共有するモデル: 場所、履歴、エントリー、形式 |
| `crates/rf-archive` | 書庫の操作: 閲覧、展開、作成、編集 |
| `crates/rf-nearby` | Ferry。macOS アプリと共有 |
| `crates/rf-convert` | 変換機能の中核: 何が何になるか、そして書き出し |
| `crates/rf-launcher` | インストーラーがアプリの隣に置く小さな `rustyfiles.exe` |
| `crates/rf-linux` | Linux 版。進行中 |
| `crates/rf-player` | DirectLook の動画と音声のプレイヤー |
| `crates/rustdecoder` | 自前の動画エンジン、作業中: MP4/MOV と MKV/WebM。H.264、HEVC、VP9、AV1 は D3D11 Video を通してグラフィックスカードでデコードし、そのテストでは ffmpeg / dav1d とビット単位で一致。ProRes と DNxHR は CPU で。音声と A/V の同期（[設計](docs/design/rustdecoder.md)） |
| `macos/`、`crates/rf-mac` | macOS アプリ（AppKit）と Rust コアへのブリッジ |

Windows のインターフェースは [GPUI](https://gpui.rs) で作られています。Zed エディターを支えるフレームワークです。その Windows 層は、GPU/CPU の切り替えを加えたフォークです:
[gelenmedya/gpui-pre-windows](https://github.com/gelenmedya/gpui-pre-windows)。

</details>

<details>
<summary><b>環境変数</b></summary>

| 変数 | 効果 |
|---|---|
| `RUSTYFILES_RENDERER` = `gpu`、`cpu` または `auto` | ウィンドウを描く場所を強制する |
| `RUSTYFILES_CONFIG_DIR` = フォルダー | 設定を別のフォルダーに保存する（ポータブル利用） |
| `RUSTYFILES_MULTI_INSTANCE=1` | 同時に複数起動することを許可する（テスト用） |
| `RUSTYFILES_FRAME_LOG=1` | フレーム時間を記録する |
| `RUSTYFILES_LOOK_TRACE=1` | DirectLook の時間を stderr に記録する |
| `RUSTYFILES_MUTE=1` | DirectLook を無音で再生する（テスト用） |

設定は `%APPDATA%\rustyfiles\settings.toml` に保存され、DirectLook の設定はその隣の `directlook.toml` にあります。

</details>

<details>
<summary><b>作り方</b></summary>

rustyfiles は AI のコーディングツールで書かれています。それは秘密ではありません。1人の開発者が、何を作るか、どう振る舞うべきかを決め、各変更を実際の PC（2台のモニター、普段の仕事）で試し、うまくいかないものは取り下げます。コードの多くは AI が書きますが、何を出荷するかは AI が決めるわけではありません。

それを誠実に保つもの:

- **テスト。** すべての変更をプッシュする前に、4,000 を超える自動テストが走ります。
- **計測。** 速度の数値は、アプリに組み込まれたテスト（設定 › 速度テスト）から取ったもので、誰でも自分のマシンで確かめられます。
- **報告。** バグは、それを使う人たちから届きます。各 issue には返信があり、修正は公開された場で行われ、報告者は閉じる前に試すよう頼まれます。
- **コード。** そのすべてが MIT ライセンスの下でここにあり、読んで判断できます。

なぜ Rust か: ファイルマネージャーは、1つのフォルダーに10万ファイルがあっても速く、誰のデータも決して失ってはいけません。Rust はガベージコレクタなしで速さをもたらし、出荷の前に、クラッシュの種類を丸ごと排除します。rustyfiles は Explorer の書き直しではなく、ゼロから書かれた新しいアプリです。Explorer の横で動き、ディスク上の Windows には何も変更しません。

</details>

## 現状

rustyfiles はまだ若く、作者は Explorer の代わりに毎日使っています。macOS 版は同じコア上の最初のベータで、Linux 版は main で育っています。バグ報告とプルリクエストを歓迎します。

## メディア掲載

- [Windows File Explorer feels boring after switching to this free, open-source file manager](https://www.howtogeek.com/windows-file-explorer-boring-switching-to-free-open-source-file-manager/), How-To Geek, 2026年12月
- [RustyFiles for Windows 11: File Explorer Alternative Adds Dual Panes, Fast Previews and Malware Warnings](https://windowsforum.com/news/rustyfiles-for-windows-11-file-explorer-alternative-adds-dual-panes-fast-previews-and-malware-warnings.456774/), WindowsForum, 2026年12月

## 掲載先

- [AlternativeTo](https://alternativeto.net/software/rustyfiles/about/)（File Explorer の代替として）
- [Awesome GPUI](https://github.com/zed-industries/awesome-gpui#productivity)（Productivity の項目）
- [Awesome Rust](https://github.com/rust-unofficial/awesome-rust#file-manager)（File manager の項目）
- [Scoop](https://scoop.sh)（独自のバケットから。[インストール](#インストール)を参照）

## コントリビューター

rustyfiles には 100 人以上がコードを送ってくれました。これまでに特に多く貢献してくれた方々：[oakawol](https://github.com/oakawol), [denfry](https://github.com/denfry), [ElectroUndead](https://github.com/ElectroUndead), [pham-noah](https://github.com/pham-noah), [MSedgeMC](https://github.com/MSedgeMC), [NKrN2](https://github.com/NKrN2), [jokwa135](https://github.com/jokwa135), [ericplane](https://github.com/ericplane), [EgeKayseri](https://github.com/EgeKayseri), [RightFS](https://github.com/RightFS), [Ruchir317](https://github.com/Ruchir317), [JosueMeserom](https://github.com/JosueMeserom)。

セキュリティ上の問題を見つけて非公開で報告し、ほかの誰かに知られる前に修正できるようにしてくれた方々：[Ruchir317](https://github.com/Ruchir317), [ericplane](https://github.com/ericplane), [nqt-mnm](https://github.com/nqt-mnm), [Liam-G](https://github.com/Liam-G), [AlvistCruise](https://github.com/AlvistCruise), [pmrochen](https://github.com/pmrochen)。

Issue を立ててくれた方、ベータを試してくれた方、Discord で誰かに答えてくれた方も皆その一員です。全員の一覧は [GitHub](https://github.com/gelenmedya/rustyfiles/graphs/contributors) にあります。

## サポーター

rustyfiles は無料で、これからも無料です。次の方々が [GitHub Sponsors](https://github.com/sponsors/gelenmedya) と [Buy Me a Coffee](https://buymeacoffee.com/ozerguzel) で開発を支えてくれています。ありがとうございます！

- [mul0095](https://github.com/mul0095)
- [nqt-mnm](https://github.com/nqt-mnm)

## 謝辞

rustyfiles は他の人々の仕事の上に立ち、その途中で多くのアイデアを借りました。

[Files](https://github.com/files-community/Files) は、Windows の現代的なファイルマネージャーがどのようなものになり得るかを示しました。その機能一覧は私たちのチェックリストであり、その設定と配置は私たちのものを形作り、Explorer を既定のファイルマネージャーとして置き換えるという方針は、私たちの方向を導きました。Files コミュニティに感謝します。

[GPUI](https://gpui.rs)、[Zed](https://github.com/zed-industries/zed) エディターの UI フレームワークは、Windows 上で rustyfiles のすべてのピクセルを GPU で描き、このような速さのウィンドウを可能にしています。それを作って共有してくれた Zed チームに、そして以前のバージョンで使用したコンポーネントを作ってくれた [Longbridge](https://github.com/longbridge) に感謝します。

DirectLook は macOS の Quick Look の考え方に従い、Windows にそれをまず持ち込んだ Paddy Xu の [QuickLook](https://github.com/QL-Win/QuickLook) に従っています。rarchive は、Alexander Roshal による UnRAR のソースから RAR 形式を学びました。

[windows-rs](https://github.com/microsoft/windows-rs)、[Velopack](https://velopack.io)（インストールと更新）、[Lucide](https://lucide.dev) アイコン、[zip](https://github.com/zip-rs/zip2)、[sevenz-rust2](https://github.com/hasenbanck/sevenz-rust)、[tar](https://github.com/alexcrichton/tar-rs)、[notify](https://github.com/notify-rs/notify) などの多くのクレートで作られています。画像には、Atelier Triay による [Bricolage Grotesque](https://github.com/ateliertriay/bricolage)、[Instrument Sans](https://fonts.google.com/specimen/Instrument+Sans)、[Doto](https://fonts.google.com/specimen/Doto) を使っています。

## ライセンス

MIT。[LICENSE](LICENSE) を参照してください。GPUI フォークは、Zed の Apache-2.0 ライセンスを独自のリポジトリで保持しています。
