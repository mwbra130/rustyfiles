<p align="center">
  <a href="README.md">English</a> ·
  <a href="README.zh-CN.md">简体中文</a> ·
  <a href="README.zh-TW.md">繁體中文</a> ·
  <a href="README.ja.md">日本語</a> ·
  <a href="README.de.md">Deutsch</a> ·
  <a href="README.es.md">Español</a> ·
  <a href="README.fr.md">Français</a> ·
  <a href="README.ar.md">العربية</a> ·
  <a href="README.pt-BR.md">Português (Brasil)</a> ·
  <a href="README.ru.md">Русский</a> ·
  <b>Türkçe</b>
</p>
<p align="center"><sub>Bu bir çeviridir; esas alınan metin İngilizce <a href="README.md">README</a>'dir.</sub></p>

<img alt="rustyfiles: Windows ve macOS için, asla donmayan bir dosya yöneticisi. Rust ile yazıldı. 100.000 dosyalık bir klasörde açılan bir rustyfiles penceresiyle çizildi, 105 ms'de açıldı" src="docs/readme/cover.png" width="100%">

<p align="center">
  <b>Diski asla beklemeyen bir dosya yöneticisi.</b><br>
  Sekmeler, çift bölme, klasör gibi açılan arşivler ve <kbd>Space</kbd> ile önizleme.<br>
  Sıfırdan Rust ile yazıldı; Windows için ve şimdi macOS için.
</p>

<table align="center">
  <tr>
    <td align="center" width="25%"><h3>0.1 s</h3>100.000 dosyalık bir klasörü açmak<br><sub>File Explorer: 1.15 s</sub></td>
    <td align="center" width="25%"><h3>17×</h3>10.000 küçük dosyayı kopyalamak, 17 kat daha hızlı<br><sub>1.0 s, File Explorer: 17 s</sub></td>
    <td align="center" width="25%"><h3>0.02 s</h3>20.000 dosyayı Geri Dönüşüm Kutusu'na göndermek<br><sub>Windows'un kendi motoru: 2.3 s</sub></td>
    <td align="center" width="25%"><h3>10×</h3>resmî UnRAR'dan daha hızlı RAR<br><sub>kendi motorumuz, rarchive</sub></td>
  </tr>
</table>

<p align="center">
  <a href="https://github.com/gelenmedya/rustyfiles/releases/latest"><img alt="Son sürüm" src="https://img.shields.io/github/v/release/gelenmedya/rustyfiles?label=download&labelColor=232326&color=ff6a1a"></a>
  <a href="https://github.com/gelenmedya/rustyfiles/releases"><img alt="İndirmeler" src="https://img.shields.io/endpoint?url=https%3A%2F%2Fraw.githubusercontent.com%2Fgelenmedya%2Frustyfiles%2Fbadges%2Fdownloads.json"></a>
  <img alt="Windows 11, x64 ve ARM64" src="https://img.shields.io/badge/Windows_11-x64_%7C_ARM64-3d3d44?labelColor=232326">
  <img alt="Apple silicon ve Intel üzerinde macOS 26, beta" src="https://img.shields.io/badge/macOS_26-Apple_silicon_and_Intel_(beta)-3d3d44?labelColor=232326">
  <a href="https://github.com/gelenmedya/rustyfiles/releases/latest"><img alt="Her sürüm VirusTotal'da taranır: raporlar sürüm notlarının sonunda bağlantılıdır" src="https://img.shields.io/badge/VirusTotal-every_release_scanned-3d3d44?labelColor=232326"></a>
  <a href="LICENSE"><img alt="MIT lisansı" src="https://img.shields.io/badge/license-MIT-3d3d44?labelColor=232326"></a>
</p>

<p align="center">
  <a href="https://github.com/gelenmedya/rustyfiles/releases/latest/download/rustyfiles-win-Setup.exe"><img alt="Windows için indir" src="https://img.shields.io/badge/Download_for_Windows-FF6A1A?style=for-the-badge&logo=windows11&logoColor=white"></a>
  <a href="https://github.com/gelenmedya/rustyfiles/releases/latest/download/rustyfiles-mac.dmg"><img alt="macOS için indir (beta)" src="https://img.shields.io/badge/Download_for_macOS_(beta)-232326?style=for-the-badge&logo=apple&logoColor=white"></a>
  <a href="https://sourceforge.net/projects/rustyfiles/"><img alt="Download from SourceForge" src="https://img.shields.io/badge/SourceForge-232326?style=for-the-badge&logo=sourceforge&logoColor=white"></a>
  <br>
  <a href="https://rustyfiles.com"><img alt="Web sitesi" src="https://img.shields.io/badge/rustyfiles.com-232326?style=flat-square&logo=googlechrome&logoColor=white"></a>
  <a href="https://discord.gg/rustyfiles"><img alt="Discord'a katıl" src="https://img.shields.io/badge/Discord-5865F2?style=flat-square&logo=discord&logoColor=white"></a>
  <a href="https://github.com/sponsors/gelenmedya"><img alt="GitHub'da sponsor olun" src="https://img.shields.io/badge/Sponsor-EA4AAA?style=flat-square&logo=githubsponsors&logoColor=white"></a>
  <a href="https://www.buymeacoffee.com/ozerguzel"><img alt="Bana kahve ısmarla" src="https://img.shields.io/badge/Buy_me_a_coffee-FFDD00?style=flat-square&logo=buymeacoffee&logoColor=black"></a>
  <br>
  <sub>Tek bir kişi geliştiriyor. rustyfiles her gün kullandığınız dosya yöneticisi olursa desteklemeyi düşünebilirsiniz.</sub>
</p>

> [!WARNING]
> **Microsoft Defender ve bazı başka antivirüs programları indirilen dosyayı truva atı olarak işaretleyebilir (örneğin
> "Trojan:Win32/Wacatac.B!ml"). Bu bir yanlış pozitif.** Makine öğrenmesine dayanan bu tahmin, kurulum programının (Velopack)
> uygulamanın yanına koyduğu küçük başlatıcıyla ilgili. 1.1.6'dan beri bu başlatıcı bizim kendimizinki: bu depodan derleniyor (`crates/rf-launcher`) ve kurulum programında, taşınabilir zip'te
> ve güncellenen her kopyada var. Her sürümü imzalamak için SignPath Foundation'dan kod imzalama sertifikası beklemeye devam ediyoruz.
> Dosyalar Microsoft'a bildirildi. Ayrıntılar ve gelişmeler [#1200](https://github.com/gelenmedya/rustyfiles/issues/1200) numaralı başlıkta. Defender ya da tarayıcınız indirilen dosyayı silerse [SourceForge yansısını](https://sourceforge.net/projects/rustyfiles/) deneyin: birkaç kişi aynı sürümün oradan uyarısız indiğini bildirdi.

> [!IMPORTANT]
> **rustyfiles'ı yalnızca bu deponun [Releases](https://github.com/gelenmedya/rustyfiles/releases) sayfasından, [rustyfiles.com](https://rustyfiles.com) adresinden (oradan buraya bağlanır), [Scoop bucket](https://github.com/gelenmedya/scoop-rustyfiles) ya da [SourceForge yansısı](https://sourceforge.net/projects/rustyfiles/) üzerinden edinin.**
> Kurulu kopyalar kendilerini Releases'ten günceller. rustyfiles.org gibi siteler ve bu deponun başka hesaplardaki kopyaları bana ait değildir; rustyfiles.org'un sunduğu indirme de bizim dosyamız değildi. rustyfiles'tan hiç kimse sizden kurmak ya da düzeltmek için PowerShell'e ya da Çalıştır kutusuna bir komut yapıştırmanızı istemez: bunu isteyen bir yorum ya da mesaj kötü amaçlı yazılımdır. GitHub her sürüm dosyasının SHA-256 değerini yanında gösterir ve her sürümün notları VirusTotal taramalarıyla biter.

<p align="center">
  <a href="https://trendshift.io/repositories/346358?utm_source=trendshift-badge&amp;utm_medium=badge&amp;utm_campaign=badge-trendshift-346358"><img alt="rustyfiles on Trendshift: repository of the day" src="https://trendshift.io/api/badge/trendshift/repositories/346358/daily" width="250" height="55"></a>
  <a href="https://trendshift.io/repositories/346358?utm_source=trendshift-badge&amp;utm_medium=badge&amp;utm_campaign=badge-trendshift-346358"><img alt="rustyfiles on Trendshift: Rust repository of the day" src="https://trendshift.io/api/badge/trendshift/repositories/346358/daily?language=Rust" width="250" height="55"></a>
</p>

<table>
  <tr>
    <td width="33%" valign="top">
      <b>Diski asla beklemez</b><br>
      Listeleme, simgeler, küçük resimler, bağlam menüsü ve her kopyalama, pencerenin iş parçacığı dışında çalışır.
      Yavaş bir ağ paylaşımı ya da 100.000 dosyalık bir klasör onu donduramaz.
    </td>
    <td width="33%" valign="top">
      <b>Explorer'ın işi, daha hızlı yapılmış</b><br>
      Sekmeler, çift bölme, klasör olarak arşivler, anında arama için bir ad dizini, toplu yeniden adlandırma, geri alma
      ve kendi kopyalama motoru: küçük dosyalarda 17 kat daha hızlı.
    </td>
    <td width="33%" valign="top">
      <b>Ücretsiz ve sizin</b><br>
      Hesap yok, reklam yok, hiçbir yere bir şey gönderilmez. MIT lisanslı; her satırı okunabilir.
      Güncellemeler arka planda sessizce kurulur.
    </td>
  </tr>
</table>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/readme/projects-dark.png">
  <img alt="Ayrıntılar görünümünde bir Projects klasörünü gösteren rustyfiles; sekmeler, bir yol çubuğu ve kenar çubuğunda sabitlenmiş klasörler var; pencere masaüstü duvar kâğıdının üzerinde cam gibi" src="docs/readme/projects-light.png" width="100%">
</picture>

<sub>Windows, HyperGlass arka planıyla, yalnızca GPU (Ayarlar › Görünüm). Varsayılan, Explorer'da olduğu gibi Mica'dır.</sub>

## Ne kadar hızlı

<img alt="Klasör açma: rustyfiles, File Explorer, Files, Arke ve Sigma'ya karşı" src="docs/readme/compare-speed.png" width="100%">

100.000 dosyalık bir klasör, rustyfiles arka planda çalışırken (Ayarlar › Advanced) 101 ms'de, uygulama sıfırdan
başlatıldığında ise 237 ms'de açılır; File Explorer'da 1,15 sn sürer. Ölçtüğümüz her dosya yöneticisi arasında, Arke dahil, rustyfiles her klasörde, hem sıfırdan başlatmada hem arka planda çalışırken en hızlısıydı. Sayılar, uygulamaya yerleşik hız testinden gelir (Ayarlar › Speed test); böylece bunları kendi bilgisayarınızda kontrol edebilirsiniz.

<details>
<summary><b>Her ölçüm ve nasıl alındığı</b></summary>

#### Bir klasörü açmak

Uygulamanın başlatılmasından, klasörün listesinin yeni bir pencerede durağanlaşmasına kadar geçen süre. Bir ısındırma turundan sonra üç çalıştırmanın medyanı; klasör ve programlar her uygulama için zaten Windows'un dosya önbelleğindedir. "Arka planda": uygulamanın süreci zaten çalışıyordu; rustyfiles, Arke ve Files bunu varsayılan olarak açık tutar (rustyfiles: Ayarlar › Advanced › Pencere kapatılınca arka planda çalışmaya devam et). "Sıfırdan": uygulamanın hiçbir süreci çalışmıyordu.

| Klasör | rustyfiles, arka planda | rustyfiles, sıfırdan | File Explorer | [Files](https://files.community) (arka planda) | [Arke](https://github.com/Koimsurai/Arke), arka planda | Arke, sıfırdan | [Explorer++](https://explorerplusplus.com) | [Double Commander](https://doublecmd.sourceforge.io) |
|---|--:|--:|--:|--:|--:|--:|--:|--:|
| Boş klasör | **52 ms** | 180 ms | 972 ms | 700 ms | 74 ms | 291 ms | 494 ms | 544 ms |
| 1,000 dosya | **52 ms** | 195 ms | 1,147 ms | 1,489 ms | 78 ms | 300 ms | 824 ms | 590 ms |
| 10,000 dosya | **55 ms** | 216 ms | 1,088 ms | 1,707 ms | 84 ms | 313 ms | 1,986 ms | 589 ms |
| 100,000 dosya | **101 ms** | 237 ms | 1,148 ms | 3,962 ms | 111 ms | 362 ms | 14,913 ms | 1,395 ms |
| 2,000 resim | **49 ms** | 191 ms | 1,152 ms | 1,401 ms | 51 ms | 302 ms | 839 ms | 548 ms |
| 100,000 dosya listelendikten sonraki bellek | 52 MB | 63 MB | 87 MB | 278 MB | 73 MB | 66 MB | 226 MB | 140 MB |

[Sigma File Manager](https://github.com/aleksey-hoffman/sigma-file-manager) 346 ms'de başlar; hangi klasörü açacağı söylenemediği için kendi satırı yoktur. Ryzen 7 9800X3D, 32 GB, NVMe SSD ve Windows 11 olan tek bir makinede ölçüldü: rustyfiles 1.1.5, Files 4.3 ve Arke 0.12 için 2026-12-08; File Explorer (boş klasör hariç), Explorer++ ve Double Commander için 2026-12-02 tarihinde. Bellek, pencerenin kendi sürecinin özel çalışma kümesidir (Görev Yöneticisi'nin gösterdiği rakam); birden çok süreci olan uygulamalarda yalnızca o süreç sayılır.

#### Değişmeye devam eden 100.000 dosyalık klasör

Klasör açık, bir dosya seçili; arka planda 5 saniye boyunca saniyede yaklaşık 1,000 dosya yeniden adlandırılıyor:

| | |
|---|--:|
| Başlatmadan listelenmiş klasöre (100,001 dosya) | 315 ms |
| Liste değişiklikleri izler | her ~750 ms'de bir |
| Klasörü yeniden okuma (arka plan iş parçacığı) | ~70 ms |
| Güncelleme başına arayüz iş parçacığındaki iş | 7–8 ms |
| Seçim ve imleç | seçili dosyada kalır |

Aynı klasör 7.7 s boyunca aşağı ve yukarı kaydırılırken kare süreleri; seçim (ve dolayısıyla önizleme bölmesi) her yarım
saniyede bir değişiyor, arka planda saniyede yaklaşık 680 dosya yeniden adlandırılıyor, 200 Hz ekranda:

| | medyan | p95 | p99 | en kötü |
|---|--:|--:|--:|--:|
| Arayüz iş parçacığında kare maliyeti | 2.1 ms | 4.6 ms | 7.9 ms | 16.8 ms |
| Kareler arasındaki süre | 3.3 ms | 5.3 ms | 9.9 ms | 17.3 ms |

7.7 s içinde 2,182 kare; 60 Hz karesinden uzun bir boşluk. Bunu kendiniz `RUSTYFILES_TRACE_LIVE=1` ve
`RUST_LOG=warn,rf_app=info` ile ölçün; kareleri `GPUI_FRAME_LOG=frames.tsv` ile günlüğe yazın.

#### Açık pencerede yeni sekme

| Klasör | Liste oturana kadar geçen süre |
|---|--:|
| 1,000 dosya | ~48 ms |
| 10,000 dosya | ~46 ms |
| 100,000 dosya | ~129 ms |

Her ek sekme yaklaşık 3 MB bellek harcar (1 sekme: ~32 MB, 25 sekme: ~103 MB).

#### Dosya adına göre arama

rustyfiles, yerel sürücülerin bir ad dizinini tutar ve aramaları ondan yanıtlar. 3.6 milyon dosya ve klasörü olan bir
kullanıcı klasörünün tüm alt klasörlerinde "rapor" aranarak ölçüldü; süre, sonuçlar ekranda değişmeyi bırakana kadar
ölçüldü:

| | Süre |
|---|--:|
| rustyfiles 0.4 | **0.38 s** |
| File Explorer | 1.8 s (dört çalıştırmanın en hızlısı; diğerleri 11–32 s sürdü) |

Ad dizini her farklı adı bir kez saklar: 4.8 milyon girdisi olan ama 490 bin farklı adı bulunan bir sürücü 61 MB tutar.
Bir klasör izleyici, rustyfiles çalışırken dizini güncel tutar; çalıştırmalar arasında NTFS'in değişiklik günlüğü
(yönetici hakları olmadan okunur) hangi klasörlerin değiştiğini söyler, böylece başlatmada yalnızca onlar yeniden
listelenir: burada C: için 0.2 s, oysa tam tarama 30 s sürer. Uygulama verileri, önbellekler, `node_modules` ve `.git`
dışarıda bırakılır; bunların içinde başlatılan bir arama diski tarar:

| `C:\Windows` altındaki `*.dll` (342,492 öğe, 116,851 klasör, önbellek ısınmış) | Süre |
|---|--:|
| rustyfiles | **7.8 s** |
| `dir /s /b` | 53 s |
| PowerShell `Get-ChildItem -Recurse` | 105 s |

Arama altı arka plan öncelikli iş parçacığında çalışır, böylece makinenin geri kalanı duyarlı kalır; bağlantı
noktalarını (junction) izlemez, bu yüzden 454 yinelenen daha az bulur.

#### Space ile önizleme (DirectLook)

| Dosya | Tuşa basıldıktan sonra içerik hazır |
|---|--:|
| JPEG, 3840 × 2160 | 24–86 ms |
| Kaynak kodu, sözdizimi renkli | 23–44 ms |
| 7z arşivi (içerik listelenir) | 19–31 ms |
| MP3 (etiketler, şarkı sözleri) | 27–32 ms |
| H.264 video, 1080p | ilk kare 146–185 ms'de |

#### Arşivler

RAR okuma: [rarchive](https://github.com/gelenmedya/rarchive), kendi motorumuz, resmi UnRAR'a karşı (her CRC'yi çöz ve
denetle, arşivler dosya önbelleğinde):

| Arşiv | UnRAR | rarchive |
|---|--:|--:|
| 1.3 GB, 32 MB sözlük, 195 dosya | 2.79 s | **0.28 s** (10×) |
| 400 MB solid | 0.95 s | **0.21 s** (4.5×) |
| 400 MB, 520 dosya | 1.03 s | **0.063 s** (16×) |

#### Kopyalama

<img alt="Kopyalama: rustyfiles, File Explorer, robocopy, FastCopy ve TeraCopy'ye karşı" src="docs/readme/copy-speed.png" width="100%">

Bir NVMe SSD'den diğerine (C:'den E:'ye), her araç bittiğini bildirene kadar, üç çalıştırmanın medyanı:

|  | rustyfiles | File Explorer / Files (Windows'un motoru) | robocopy /MT:16 | FastCopy 5.12 | TeraCopy |
|---|--:|--:|--:|--:|--:|
| 10,000 küçük dosya (40 MB) | **1.0 s** | 17.0 s | **1.0 s** | 5.1 s | 5.3 s |
| 150 fotoğraf ve klip (3.3 GB) | **0.70 s** | 1.32 s | 0.82 s | 0.98 s | 3.02 s |
| Tek bir 4.3 GB dosya | 1.53 s | 1.92 s | 1.66 s | **1.35 s** | 3.41 s |
| 10,000 küçük dosya, DRAM'siz bir SSD'ye (exFAT) | 3.9 s | 44.9 s | **2.0 s** | 32.5 s | 17.4 s |

Dönen bir diskte (USB kutu içinde de olsa) rustyfiles, File Explorer gibi her seferinde tek bir dosya kopyalar.

#### Silme ve çıkarma

|  | rustyfiles | Windows'un motoru (File Explorer) |
|---|--:|--:|
| 20,000 dosyanın (2.48 GB) Geri Dönüşüm Kutusu'na gönderilmesi | **0.02 s** | 2.3 s |
| 10,000 dosyalık bir ZIP'in çıkarılması | **3.2 s** | 26.2 s |

Geri Dönüşüm Kutusu yarışı [Arke'nin kendi testi](https://github.com/Koimsurai/Arke/blob/main/docs/benchmarks.md): her biri 1.000 dosyalık 20 klasör, Delete tuşuna basıldığından klasör yok olana kadar geçen süreyle ölçüldü. Arke 0.12 aynı dosyalarda 22 ms sürdü (üç çalıştırmanın medyanı; rustyfiles 19 ms).

Kopyalama motoru ad çakışmalarını kendisi yönetir (değiştir, atla ya da ikisini de tut), duraklatıp sürdürebilir, her kopyayı bayt bayt doğrulayabilir ve hızını sınırlayabilir. Kopya test betiği `crates/rf-win/examples/copybench.rs` dosyasıdır.

Tüm sayılar: tek bir makineden (Ryzen 7 9800X3D, 32 GB, NVMe SSD, Windows 11), Kasım ve Aralık 2026.

</details>

## Neler yapar

- **Gezinme.** Bir pencereye sürükleyerek ayırabileceğiniz sekmeler, kaydedilmiş oturumlar, çift bölme, Details, ızgara,
  liste, sütun ve Fotoğraflar görünümleri, gruplama, bir önizleme bölmesi, renk etiketleri, Shelf, ağ paylaşımları, FTP ve SFTP.
- **Dosyalar.** Geri al ve yinele, toplu yeniden adlandırma, istek üzerine klasör boyutları, ağaç haritalı (treemap) disk
  kullanımı, tam Explorer bağlam menüsü, diğer tüm uygulamalarla sürükle bırak.
- **Arşivler.** ZIP, 7z, RAR, tar ve ISO klasör gibi açılır; ZIP, 7z ve tar içinde düzenlenebilir.
- **Dönüştürme.** Sağ tık › Dönüştür; resimleri, sesi, videoyu, belgeleri, tabloları ve arşivleri başka biçimlere çevirir.
- **Arama.** Sürücülerinizin bir ad dizini ve uygulamalar, dosyalar, yer imleri ile Windows ayarları için hızlı arama
  (<kbd>Alt</kbd>+<kbd>Space</kbd>).
- **Windows.** İsteğe bağlı olarak varsayılan dosya yöneticisi; <kbd>Win</kbd>+<kbd>E</kbd> ve diğer uygulamaların
  Aç ve Kaydet pencereleri dahil. Deneysel: Dock, Başlat ve masaüstü, Explorer'ın yerine bile.
- **49 dil**, sistem diline göre.

<details>
<summary><b>Her özelliğin ayrıntısı</b></summary>

**Gezinme.** Sekmeleri yeniden sıralamak için sürükleyin ya da yeni bir pencereye çekip ayırın; bir sekme sabitlenebilir ve ad verilebilir. Bir pencerenin
sekmelerini, bölünmüş bölmeler dahil, adlandırılmış bir oturum olarak kaydedip sonra yeniden açın. Yeni bir sekme Ana
sayfayı ya da içinde bulunduğunuz klasörü açar (Ayarlar › General). Çift bölme. Ayrıntılar, ızgara, liste ve sütun görünümleri (liste, Explorer'ınki gibi sütun sütun dolabilir), resimleri kendi oranlarında dizen bir Fotoğraflar görünümü (<kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>6</kbd>), Explorer'ın kompakt görünümü gibi kompakt öğeler, gruplama, bir önizleme bölmesi, arama, renk etiketleri, Shelf, kitaplıklar, ağ paylaşımları, FTP ve SFTP (bir sunucunun klasörleri bir sekmede açılır). Ayrıntılar birden çok sütuna göre sıralanabilir: ikinci bir başlığa <kbd>Shift</kbd>+tık. Küçük resimler diskte saklanır; böylece bir klasör ikinci açılışta daha hızlı açılır (Ayarlar › Files). Bir Git durumu sütunu. İstek üzerine klasör boyutları: "Calculate size" düğmesine tıklayın; yeniden başlatmalar arasında hatırlanır ve
diskteki boyutu gösterebilir. Bir klasör ya da sürücüde "Show disk usage", en çok yer kaplayanı en başta listeler; yanında tıklayarak gezilebilen bir ağaç haritası vardır; ayrıca aynı içeriğe sahip dosyaları bulur, fazla kopyalar her birinden biri kalacak şekilde Geri Dönüşüm Kutusu'na gönderilebilir. Kitaplıklar ve Galeri gibi sanal klasörler rustyfiles'ta açılır; Windows'un
Bu Bilgisayar altında listelediği aygıtlar (USB üzerinden telefonlar ya da Phone Link) Başlangıç sayfasında Devices altında
görünür. Windows'un bildiği bulut klasörleri (OneDrive, Proton Drive, Dropbox, MEGA ve diğerleri) kenar çubuğundadır.

**Dosyalar.** Yeniden adlandırmalar, kopyalar, taşımalar, Geri Dönüşüm Kutusu'na silme ve klasör düzleştirme için geri al
ve yinele. Toplu yeniden adlandırma. Diğer bölmeye çoğaltın, kopyalayın ya da taşıyın; kopyalanan metni ya da resmi yeni
bir dosya olarak yapıştırın. Send to dahil tam Explorer bağlam menüsü; Explorer, masaüstü, tarayıcılar ve Outlook ile
sürükle bırak; sekmeler, sabitlenmiş klasörler, klasörler ve programlar üzerinde bırakma hedefleri. Dosyaları diğer
bilgisayarlarınıza [Ferry](#ferry) ile gönderin, [HyperDownload](#hyperdownload) ile indirin.

**Arşivler.** ZIP, 7z, RAR, tar ailesi ve ISO klasör gibi açılır; parola korumalı ZIP, 7z ve RAR dahil. ZIP, 7z ve tar
içinde ekleme, silme ve yeniden adlandırma yapılabilir. Her çekirdekte ZIP, 7z ve tar.zst oluşturulabilir. Okuma, kendi saf
Rust motorumuz [rarchive](https://github.com/gelenmedya/rarchive) ile yapılır (ayrıca
[crates.io üzerinde](https://crates.io/crates/rarchive)): 1.3 GB'lık bir WinRAR arşivini UnRAR'dan on kat hızlı çözer.

**Dönüştürme.** Sağ tık › Dönüştür, resimleri (JPEG, PNG, WebP, AVIF, GIF, ICO, JPEG XL, SVG ve kaynak olarak kamera RAW), sesi (MP3, AAC, FLAC, WAV, AIFF, OGG, kaynak olarak Opus), videoyu (MP4, yalnızca ses, hareketli GIF, bir kare resim olarak), belgeleri (Markdown, HTML ve metinden PDF ve DOCX'e, resimlerden tek bir PDF'ye, PDF sayfalarından resimlere), tabloları (CSV, TSV, XLSX, ODS, JSON, HTML, Markdown) ve arşivleri (ZIP, 7z ya da tar.zst'ye) asıllarının yanına başka biçimlerde yazar. Kod bizim; AAC ve video için Windows'un kendi kodlayıcılarını kullanır. Bir dosyaya orta tık, olabileceği biçimlerin halkasını açar; <kbd>Shift</kbd>+tık biçimin seçeneklerini (kalite, bit hızı vb.) sorar ve bunları varsayılan olarak tutabilir. `rustyfiles convert <dosyalar> --to <biçim>` aynısını terminalden yapar.

**Windows.** İsteğe bağlı olarak varsayılan dosya yöneticisi: klasörler, <kbd>Win</kbd>+<kbd>E</kbd>, Bu Bilgisayar ve
Geri Dönüşüm Kutusu rustyfiles'ta açılır. İsteğe bağlı olarak diğer uygulamaların Aç, Kaydet ve Klasör seç pencereleri de
rustyfiles'ta açılır (Ayarlar › Advanced); oradaki bir sabitleme düğmesi her uygulama için bir başlangıç klasörü tutar.
Photos ya da başka bir Store uygulamasında açılan resimler ve videolar kendi klasörleriyle gelir; böylece Önceki ve Sonraki
çalışır. Explorer'ın `/select,` ve `shell:` yolları çalışır. Mica, koyu mod ve sistem vurgu rengi. Bir oyun ya da render
GPU'yu doyurduğunda, çizim titreşim olmadan CPU'ya geçer ve geri döner. Ayarlar on iki kategoridir; Ana sayfadaki Hızlı kurulum, rustyfiles'tan en çok verim aldıran şeyleri tek tıkla listeler. Ekran okuyucular dosya listesini, sekmeleri, kenar çubuğunu, araç çubuğunu ve Aç ve Kaydet penceresini okur.

**Adres çubuğundaki komutlar.** Explorer'daki gibi: <kbd>Ctrl</kbd>+<kbd>L</kbd>'ye basın, `cmd`, `powershell`, `wt` ya da
`code .` yazın ve <kbd>Enter</kbd>'a basın. Metin önce bir yer olarak alınır (yol, sürücü, `%VAR%`, `shell:`); açık
klasördeki aynı adlı bir klasör ya da dosya her zaman önceliklidir. Yalnızca böyle bir yer yoksa ilk kelime Çalıştır
kutusundaki gibi bir program olarak aranır ve açık klasörde başlatılır. Bir tamamlamadan hiçbir şey başlatılmaz ve yönetici
hakları istenmez. Settings › Files and folders › Behaviors altındaki bir anahtar bunu kapatır.

**Düzenleme.** Bir klasör için kurallar: ad, uzantı, tür, boyut ve yaş üzerinde koşullar ve tek bir eylem (taşı, şablondan
oluşturulan bir klasöre taşı, yeniden adlandır ya da Geri Dönüşüm Kutusu). Elle çalıştırma her adımı bir önizlemede gösterir
ve Apply'a basılana kadar hiçbir şey taşımaz; bir çalıştırma geri alınabilir. Hiçbir şey kalıcı olarak silinmez ve hiçbirinin
üzerine yazılmaz. Kendiliğinden çalışan kurallar varsayılan olarak kapalıdır.

**Arama.** Hızlı arama (<kbd>Alt</kbd>+<kbd>Space</kbd>) uygulamaları, dosyaları ve klasörleri, tarayıcı yer imlerini ve
Windows'un ayar sayfalarını bulur. Sık açtıklarınız önce gelir; aynı harfler için daha önce seçtiğiniz, ilk satırdır.

**Diller.** Sistemin görüntüleme diline göre 49 dil (ya da Settings › General'dan birini seçin). Arayüz Türkçe ve
İngilizce yazılmıştır; diğer diller Files topluluğunun ifadelerinden başlamış ve oradan makine çevirisiyle üretilmiştir.
Sağdan sola yazılan adlar ve metinler sağdan sola okunur (teşekkürler @ialhabbal); arayüzün kendisi henüz aynalanmıyor.
Düzeltmeler memnuniyetle karşılanır: her dil `crates/rf-app/locales/` içinde tek bir JSON dosyasıdır.

</details>

<img alt="Windows duvar kâğıtlarından oluşan bir klasörü ızgara görünümünde gösteren rustyfiles; biri seçili ve sağdaki önizleme bölmesinde gösteriliyor; HyperGlass arka planında" src="docs/readme/grid.png" width="100%">

## DirectLook

Bir dosya seçip <kbd>Space</kbd>'e basın: kendi oynatıcısıyla video ve ses, resimler, metin ve kod, arşivlerin içeriği ve
diğer her şey için bir ayrıntı kartı. Klasör açıkken ok tuşlarıyla klasörde gezinilir; iki dosya seçip <kbd>Space</kbd>'e basarak karşılaştırabilirsiniz. Metin seçilip kopyalanabilir. Kendi programı olarak çalışır; böylece
ağır bir video dosya yöneticisini asla yavaşlatmaz; açarsanız Explorer'da ve masaüstünde de çalışır (Ayarlar › DirectLook).

## Ferry

AirDrop gibi, aynı ağdaki diğer bilgisayarlarınızdaki rustyfiles'a dosya ve klasör gönderin: sağ tık › **Send with Ferry**.
Ayarlar › Ferry'de açana kadar kapalıdır.

<img alt="Ayarlar › Ferry; ölçülmüş hızıyla eşleştirilmiş bir Windows PC ve tahmini hızıyla bir MacBook olan iki yakın cihaz; bir Windows bildirimi MacBook'tan dosya kabul edilip edilmeyeceğini soruyor, durum çubuğunda bir aktarım yüzde 61 gösteriyor" src="docs/readme/ferry.png" width="100%">

<sub>Uydurma cihazlarla, uygulamanın kendi sözleri ve düzeniyle Ayarlar › Ferry çizimi.</sub>

<details>
<summary><b>Ferry nasıl çalışır</b></summary>

- Uçtan uca şifreli (TLS 1.3 ile QUIC), doğrudan cihazdan cihaza: sunucu yok, hesap yok, ağınızdan hiçbir şey çıkmaz.
- Cihazlarınızı Bluetooth eşleştirir gibi eşleştirin: ikisi de aynı altı haneli kodu gösterir. Eşleşmiş bir cihazın dosyaları
  sormadan gelebilir; diğer her şey önce bir bildirimle sorulur.
- Bilgisayarınızı kimlerin görebileceğini siz seçersiniz: hiç kimse, eşleşmiş cihazlarınız (varsayılan) ya da on dakika boyunca
  herkes. Ayarlar › Ferry açıkken herkes onu görebilir; böylece yeni bir cihaz onu bulabilir.
- Yarıda kesilen bir aktarım kaldığı yerden devam eder ve her dosya adını almadan önce denetlenir. Alınan dosyalar indirilmiş
  olarak işaretlenir; böylece aralarındaki bir program çalışmadan önce SmartScreen sorar.
- Her cihaz tahmini bir hız gösterir; **Test speed** her iki yönde birkaç saniye içinde ölçer.
- macOS uygulaması aynı protokolü konuşur; [docs/nearby-protocol.md](docs/nearby-protocol.md) dosyasında yazılıdır.
  Windows Güvenlik Duvarı Ferry için sorabilir: özel ağlar için izin verin.

</details>

## HyperDownload

rustyfiles'ın kendi indirme yöneticisi, bir eklenti: Ayarlar › Add-ons › HyperDownload › **Install**. Tek bir dosyayı aynı
anda birçok bağlantıyla indirir, duraklatılıp kaldığı yerden sürdürülür, torrent ve magnet bağlantılarını, bir Downloads
sayfasını ve bitmeden DirectLook'ta oynayan videoları destekler. Ayrı bir programdır
([kaynak](https://github.com/gelenmedya/hyperdownload), MIT); yalnızca **Install**'a tıkladığınızda indirilir, önce
SHA-256 değeriyle denetlenir ve istediğiniz zaman kaldırılabilir.

## Eklentiler

Ayarlar › Add-ons içinde iki tane daha var; aynı şekilde kurulurlar ve bizim yaptığımızdır (MIT): penceresi hiç donmayan bir görev yöneticisi olan **HyperTask** ([kaynak](https://github.com/gelenmedya/hypertask)), Dock bunu Windows'un Görev Yöneticisi yerine açabilir, ve Windows için bir GPU terminali olan **inalterm** (deneysel, [kaynak](https://github.com/gelenmedya/inalterm)). Sayfa bir mağazadır: satırları ayrıntılar için açılan bir liste; her eklenti rustyfiles ya da Topluluk olarak işaretlidir, Temalar bölümü bir renk temasını kurar ve uygular.

## Windows'ta: HyperGlass (yalnızca GPU), deneysel Dock ve masaüstü

Varsayılan olarak kapalı ve erken aşamada: tek bir bilgisayarda, iki monitörle yapılıp denendi. Pürüzler bekleyin ve
bulduklarınızı bildirin. rustyfiles'ı çalıştırmanın dört yolundan üçünde (Ayarlar › General › How rustyfiles runs) Explorer arka planda çalışmaya devam eder ve diskte Windows'tan hiçbir şey kaldırılmaz ya da değiştirilmez. Dördüncüsü, rustyfiles'ın Windows kabuğu olması, oturum açılırken Explorer'ı başlatmaz; küçük bir bekçi bir şey ters giderse Explorer'ı geri verir ve kaldırınca her şey yerine döner.

<img alt="Altta rustyfiles Dock'u olan bir masaüstü (üç ada: Başlat ve arama, sabitlenmiş ve çalışan uygulamalar, tepsi ve saat); solda Dock'un Başlat panelinin açık olduğu, sabitlenmiş uygulamalar ve son dosyalarla; ortada adobe için bulunan uygulamaların olduğu HyperSearch; sağda Wi-Fi, Bluetooth, Ethernet, çalan şarkı, ses ve parlaklığın olduğu denetim merkezi" src="docs/readme/shell.png" width="100%">

<sub>Başlat, HyperSearch ve denetim merkezi; aynı masaüstünün üç ekran görüntüsünden bir araya getirildi (hepsi birden açılmazlar).</sub>

<details>
<summary><b>Her parça ne yapar</b></summary>

- **HyperGlass** (Ayarlar › Appearance) beşinci bir arka plandır: pencerenin arka planı, arkasındakini büken ve buzlandıran
  camdır.
- **Dock** (Ayarlar › Dock, tek anahtar) her monitörün altına, Windows'un görev çubuğu yerine üç cam ada koyar: kendi Başlat
  paneli ve aramasıyla, pencere önizlemeli çalışan ve sabitlenmiş uygulamalar, tepsi simgeleri, bir denetim merkezi ve bir
  bildirim paneli. Açıkken Windows tuşuna dokunmak Dock'un Başlat'ını açar, <kbd>Alt</kbd>+<kbd>Tab</kbd> ise geçiş aracını
  açar. Dock'u kapatırsanız Windows'unkiler geri gelir.
- **Masaüstü**, rustyfiles tarafından çizilir ve Dock ile gelir: duvar kâğıdınız ve simgeleriniz; köşeleri yuvarlama
  seçeneğiyle.
- **Dock stili** (Ayarlar › Dock): ayrı adalar ya da tek bir çubuk; uygulamalar Başlat ve aramanın hemen yanında durabilir.
- **HyperIsland** (Ayarlar › Dock › HyperIsland, varsayılan olarak kapalı): ortadaki ada yukarı doğru büyüyerek az önce değişeni gösterir: ses düzeyi, parlaklık, başlayan şarkı, bir kulaklık, şarj cihazı, klavye dili, güvenle çıkarılabilecek bir USB sürücü.
- **Kabuk olarak.** Explorer olmadan <kbd>Win</kbd>+<kbd>R</kbd>, <kbd>Win</kbd>+<kbd>I</kbd> ve <kbd>Win</kbd>+<kbd>Space</kbd> çalışır, Windows Ayarları açılır, ekran alıntısı <kbd>Win</kbd>+<kbd>Shift</kbd>+<kbd>S</kbd>, denetim merkezinin düğmesi ya da `rustyfiles --snip` ile alınır; bildirimi resimdeki metni, Windows'un kendi OCR'ıyla okuyarak kopyalayabilir.
- **HyperMouse** (varsayılan olarak kapalı): imlecin hareketi bulanıklaşır ve fareyi salladığınızda imleç büyür.
- **Her monitör için parlaklık.** Windows yalnızca dizüstü bilgisayarın kendi ekranında kaydırıcı sunar; Dock'un denetim
  merkezinde her monitör için bir tane vardır. Harici monitörler, son on beş yılın hemen hemen her masaüstü monitörünün
  DisplayPort, HDMI ve DVI üzerinden konuştuğu DDC/CI ile ayarlanır. Bir monitörde kaydırıcı yoksa, DDC/CI'nin monitörün kendi
  menüsünde açık olduğunu kontrol edin; bazı dock'lar, KVM anahtarları ve adaptörler bunu iletmez.

</details>

## macOS (beta sürüm)

Aynı dosya yöneticisi; Rust çekirdeği üzerinde AppKit ve Liquid Glass ile yerel olarak çizilmiş: sekmeler, çift bölme, her
görünüm, <kbd>Space</kbd> ile Quick Look, klasör gibi arşivler, toplu yeniden adlandırma, disk kullanımı, Shelf, renk
etiketleri, Git durumu, Connect to Server, Ferry ve aynı 49 dil. Dock, masaüstü, HyperSearch ve DirectLook şimdilik
Windows'ta kalır; HyperDownload'ın Mac sürümü kendi sürümünde gelir. Apple silicon ve Intel Mac'ler, macOS 26 (Tahoe). Windows uygulaması
gibi kendini günceller.

## Kurulum

> **rustyfiles'ı yalnızca bu deponun Releases sayfasından, [rustyfiles.com](https://rustyfiles.com) adresinden, Scoop ya da [SourceForge](https://sourceforge.net/projects/rustyfiles/) ile indirin.** rustyfiles.org ve benzeri siteler bizim değil: rustyfiles.org gizli bir kripto para madencisi içeren bir kopya dağıtıyor ([#1204](https://github.com/gelenmedya/rustyfiles/issues/1204)).

**Windows.** [rustyfiles-win-Setup.exe dosyasını indirin](https://github.com/gelenmedya/rustyfiles/releases/latest/download/rustyfiles-win-Setup.exe)
(yaklaşık 50 MB) ve açın. Windows, PC'nizi koruduğunu bildiren bir uyarı verirse **Ek bilgi**'ye, sonra **Yine de çalıştır**'a
tıklayın: kurulum programı henüz kod imzalı değil ve her sürüm [VirusTotal](https://www.virustotal.com) üzerinde taranır
(raporlar sürüm notlarının sonunda bağlantılıdır). rustyfiles kendiliğinden açılır ve Başlat menünüzde bulunur. Yönetici
parolası gerekmez; güncellemeler arka planda sessizce kurulur.

**macOS (beta).** [rustyfiles-mac.dmg dosyasını indirin](https://github.com/gelenmedya/rustyfiles/releases/latest/download/rustyfiles-mac.dmg),
açın ve rustyfiles'ı Applications'a sürükleyin. Apple tarafından imzalanmış ve notarize edilmiştir; bu yüzden diğer Mac
uygulamaları gibi açılır.

<details>
<summary><b>Scoop, taşınabilir sürüm, ARM64, varsayılan dosya yöneticisi, kaldırma</b></summary>

**[Scoop](https://scoop.sh) ile:**

```powershell
scoop bucket add rustyfiles https://github.com/gelenmedya/scoop-rustyfiles
scoop install rustyfiles/rustyfiles
```

**Taşınabilir veya ARM64:** taşınabilir bir zip ve bir ARM64 kurulum programı (`rustyfiles-win-arm64-Setup.exe`)
[Releases](https://github.com/gelenmedya/rustyfiles/releases) sayfasındadır. Windows 11 önerilir; rustyfiles Windows 10'da da çalışır, ama orada daha az denenir ve Mica gibi bazı Windows 11 görünümleri düz görünür.
1.3.2'den beri aynı sayfada deneysel Linux paketleri de var (.deb, .rpm ve AppImage; x86-64 ve ARM için).

**rustyfiles'ta klasörler ve <kbd>Win</kbd>+<kbd>E</kbd>:** Settings › Advanced › Set as default file manager seçeneğini
açın. İstediğiniz zaman kapatabilirsiniz.

**Kaldırma:** diğer uygulamalar gibi, Windows Ayarlar › Uygulamalar'dan. rustyfiles'ın değiştirdiği her şey File Explorer'a
geri döner.

rustyfiles'ın dosyaları kaldırma yapılmadan silindikten sonra (bir virüs tarayıcısı, bozuk bir güncelleme) **diğer
uygulamalarda Aç/Kaydet pencereleri başarısız oluyor ya da çöküyor** mu? rustyfiles'ı yeniden başlatmak bunu düzeltir.
Hâlâ başlamıyorsa, bu PowerShell komutu her uygulamaya Windows'un kendi pencerelerini geri verir:

```powershell
Remove-Item -Recurse "HKCU:\Software\Classes\CLSID\{DC1C5A9C-E88A-4dde-A5A1-60F82A20AEF7}", "HKCU:\Software\Classes\CLSID\{C0B4E2F3-BA21-4773-8DBA-335EC946EB8B}"
```

</details>

<details>
<summary><b>Kaynaktan derleme</b></summary>

Gereken şeyler: [Rust](https://rustup.rs) 1.95 veya daha yeni bir sürüm ve "Desktop development with C++" iş yükü içeren
Visual Studio Build Tools (bir bağımlılık, zstd, C kodu derler).

```powershell
git clone https://github.com/gelenmedya/rustyfiles
cd rustyfiles
.\scripts\install.ps1            # builds, then installs for your user
.\scripts\install.ps1 -Default   # also makes it the default file manager
.\scripts\install.ps1 -Uninstall
```

`cargo run --release -p rf-app --bin rustyfiles` yüklemeden başlatır. macOS uygulaması `macos/` ve `crates/rf-mac` içinde, Windows çalışma
alanının dışındadır.

</details>

**Soru ya da fikirleriniz mi var?** [Discord](https://discord.gg/rustyfiles) üzerinden selam verin ya da
[rustyfiles.com](https://rustyfiles.com) adresini ziyaret edin.

## Perde arkası

<details>
<summary><b>Klavye</b></summary>

| Tuşlar | Eylem |
|---|---|
| <kbd>Ctrl</kbd>+<kbd>T</kbd> / <kbd>Ctrl</kbd>+<kbd>W</kbd> / <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>T</kbd> | Yeni sekme, sekmeyi kapat, kapatılan sekmeyi yeniden aç |
| <kbd>Ctrl</kbd>+<kbd>L</kbd> veya <kbd>Alt</kbd>+<kbd>D</kbd> | Adres çubuğu |
| <kbd>Ctrl</kbd>+<kbd>F</kbd> | Ara (<kbd>Enter</kbd> alt klasörlerde de arar) |
| <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>P</kbd> veya <kbd>F1</kbd> | Komut paleti |
| <kbd>Ctrl</kbd>+<kbd>P</kbd> / <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>A</kbd> | Ziyaret ettiğiniz bir klasörü, bir sekmeyi bul |
| <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>1</kbd> … <kbd>6</kbd> | Ayrıntılar, ızgara, sütunlar, kartlar, liste, Fotoğraflar |
| <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>D</kbd>, <kbd>F6</kbd> | Çift bölme, bölme değiştir |
| <kbd>Shift</kbd>+<kbd>F5</kbd> / <kbd>Shift</kbd>+<kbd>F6</kbd> | Diğer bölmeye kopyala, taşı |
| <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>D</kbd> | Çoğalt |
| <kbd>Alt</kbd>+<kbd>P</kbd>, <kbd>Ctrl</kbd>+<kbd>B</kbd> | Önizleme bölmesi, kenar çubuğu |
| <kbd>Space</kbd> | DirectLook |
| <kbd>F2</kbd> | Yeniden adlandır (birden çok öğe seçiliyken toplu yeniden adlandırma) |
| <kbd>Ctrl</kbd>+<kbd>Z</kbd> / <kbd>Ctrl</kbd>+<kbd>Y</kbd> | Geri al, yinele |
| <kbd>Ctrl</kbd>+<kbd>H</kbd> | Gizli öğeleri göster |

Her kısayol Settings › Actions'da değiştirilebilir: bir komuta tıklayın, sonra yeni tuşlara basın.

</details>

<details>
<summary><b>Proje yapısı</b></summary>

| Crate | İçerdikleri |
|---|---|
| `crates/rf-app` | Windows arayüzü ve iki programı: `rustyfiles` ve `directlook` (`src/look/`) |
| `crates/rf-win` | Windows ve kabuk entegrasyonu, dosya işlemi motoru |
| `crates/rf-core` | İki platformun ortak modeli: konumlar, geçmiş, girdiler, biçimler |
| `crates/rf-archive` | Arşiv işlemleri: göz atma, çıkarma, oluşturma, düzenleme |
| `crates/rf-nearby` | Ferry; macOS uygulamasıyla ortak |
| `crates/rf-convert` | Dönüştürücünün çekirdeği: neyin neye döneceği ve yazma |
| `crates/rf-launcher` | Kurulum programının uygulamanın yanına koyduğu küçük `rustyfiles.exe` |
| `crates/rf-linux` | Linux portu, sürüyor |
| `crates/rf-player` | DirectLook'un video ve ses oynatıcısı |
| `crates/rustdecoder` | Kendi video motorumuz, üzerinde çalışılıyor: MP4/MOV ve MKV/WebM; H.264, HEVC, VP9 ve AV1, D3D11 Video üzerinden ekran kartında çözülür ve testlerinde ffmpeg / dav1d ile bit bit aynıdır; ProRes ve DNxHR CPU'da; ses ve A/V senkronu ([tasarım](docs/design/rustdecoder.md)) |
| `macos/`, `crates/rf-mac` | macOS uygulaması (AppKit) ve Rust çekirdeğine köprüsü |

Windows arayüzü, Zed editörünün altyapısı olan [GPUI](https://gpui.rs) ile yapıldı. Windows katmanı, GPU/CPU geçişini
ekleyen bir çatallamadır (fork): [gelenmedya/gpui-pre-windows](https://github.com/gelenmedya/gpui-pre-windows).

</details>

<details>
<summary><b>Ortam değişkenleri</b></summary>

| Değişken | Etkisi |
|---|---|
| `RUSTYFILES_RENDERER` = `gpu`, `cpu` veya `auto` | Pencerenin nerede çizileceğini zorla |
| `RUSTYFILES_CONFIG_DIR` = klasör | Ayarları başka bir klasörde tut (taşınabilir kullanım) |
| `RUSTYFILES_MULTI_INSTANCE=1` | Aynı anda birden çok kopyaya izin ver (testler) |
| `RUSTYFILES_FRAME_LOG=1` | Kare sürelerini günlüğe yaz |
| `RUSTYFILES_LOOK_TRACE=1` | DirectLook'un zamanlamalarını stderr'e yaz |
| `RUSTYFILES_MUTE=1` | DirectLook sessiz oynatır (testler) |

Ayarlar `%APPDATA%\rustyfiles\settings.toml` dosyasında, DirectLook'un ayarları yanındaki `directlook.toml` dosyasında
tutulur.

</details>

<details>
<summary><b>Nasıl yapıldı</b></summary>

rustyfiles yapay zekâ destekli kodlama araçlarıyla yazılmıştır; bu bir sır değil. Bir geliştirici neyin yapılacağına ve
nasıl davranacağına karar verir, her değişikliği gerçek bir bilgisayarda dener (iki monitör, günlük iş) ve tutmayanları
eler. Yapay zekâ kodun büyük kısmını yazar; ne gönderileceğine o karar vermez.

Bunu dürüst tutanlar:

- **Testler.** Her değişiklik gönderilmeden önce 4,000'den fazla otomatik test çalışır.
- **Ölçümler.** Hız sayıları uygulamaya yerleşik bir testten gelir (Ayarlar › Speed test); böylece herkes kendi makinesinde
  kontrol edebilir.
- **Raporlar.** Hatalar uygulamayı kullanan kişilerden gelir. Her soruna bir yanıt verilir, düzeltme açık olarak yapılır ve
  bildiren kişiden kapatılmadan önce denemesi istenir.
- **Kod.** Tamamı burada, MIT lisansı altında; okumak ve yargılamak için.

Neden Rust: bir dosya yöneticisi, bir klasörde 100,000 dosyayla hızlı kalmalı ve hiçbirinin verisini asla kaybetmemelidir.
Rust, çöp toplayıcı olmadan hız verir ve çökme sınıflarının bir bölümünü daha yayınlanmadan ortadan kaldırır. rustyfiles,
Explorer'ın yeniden yazımı değil, sıfırdan yazılmış yeni bir uygulamadır; Explorer'ın yanında çalışır ve diskte Windows'ta
hiçbir şeyi değiştirmez.

</details>

## Durum

rustyfiles genç bir uygulama ve yazarı onu her gün Explorer yerine kullanıyor. macOS uygulaması aynı çekirdek üzerinde ilk
beta sürümü; bir Linux portu main'de büyüyor. Hata raporları ve pull request'ler memnuniyetle karşılanır.

## Basında

- [Windows File Explorer feels boring after switching to this free, open-source file manager](https://www.howtogeek.com/windows-file-explorer-boring-switching-to-free-open-source-file-manager/), How-To Geek, Aralık 2026
- [RustyFiles for Windows 11: File Explorer Alternative Adds Dual Panes, Fast Previews and Malware Warnings](https://windowsforum.com/news/rustyfiles-for-windows-11-file-explorer-alternative-adds-dual-panes-fast-previews-and-malware-warnings.456774/), WindowsForum, Aralık 2026

## Listelendiği yerler

- [AlternativeTo](https://alternativeto.net/software/rustyfiles/about/), File Explorer'a alternatif olarak
- [Awesome GPUI](https://github.com/zed-industries/awesome-gpui#productivity), Productivity bölümünde
- [Awesome Rust](https://github.com/rust-unofficial/awesome-rust#file-manager), File manager bölümünde
- [Scoop](https://scoop.sh), kendi bucket'ından ([Kurulum](#kurulum) bölümüne bakın)

## Katkıda bulunanlar

rustyfiles'a yüzden fazla kişi kod gönderdi. Şimdiye kadar en çok katkıda bulunanlar: [oakawol](https://github.com/oakawol), [denfry](https://github.com/denfry), [ElectroUndead](https://github.com/ElectroUndead), [pham-noah](https://github.com/pham-noah), [MSedgeMC](https://github.com/MSedgeMC), [NKrN2](https://github.com/NKrN2), [jokwa135](https://github.com/jokwa135), [ericplane](https://github.com/ericplane), [EgeKayseri](https://github.com/EgeKayseri), [RightFS](https://github.com/RightFS), [Ruchir317](https://github.com/Ruchir317), [JosueMeserom](https://github.com/JosueMeserom).

Güvenlik açıklarını bulup gizlice bildirenler, böylece başkası fark etmeden düzeltilebildi: [Ruchir317](https://github.com/Ruchir317), [ericplane](https://github.com/ericplane), [nqt-mnm](https://github.com/nqt-mnm), [Liam-G](https://github.com/Liam-G), [AlvistCruise](https://github.com/AlvistCruise), [pmrochen](https://github.com/pmrochen).

Issue açan, beta deneyen ya da Discord'da birine cevap veren herkes de bunun bir parçası. Tam liste [GitHub'da](https://github.com/gelenmedya/rustyfiles/graphs/contributors).

## Destekçiler

rustyfiles ücretsiz ve ücretsiz kalacak. Bu kişiler gelişimini [GitHub Sponsors](https://github.com/sponsors/gelenmedya) ve [Buy Me a Coffee](https://buymeacoffee.com/ozerguzel) üzerinden destekliyor. Teşekkürler!

- [mul0095](https://github.com/mul0095)
- [nqt-mnm](https://github.com/nqt-mnm)

## Teşekkürler

rustyfiles başkalarının emeği üzerinde duruyor ve yol boyunca pek çok fikri ödünç aldı.

[Files](https://github.com/files-community/Files), Windows için modern bir dosya yöneticisinin nasıl olabileceğini gösterdi.
Özellik kümesi bizim kontrol listemizdi, ayarları ve düzeni bizimkini şekillendirdi, Explorer'ın yerine varsayılan dosya
yöneticisi olma yaklaşımı bizimkine yol gösterdi. Files topluluğuna teşekkürler.

[GPUI](https://gpui.rs), [Zed](https://github.com/zed-industries/zed) editörünün arayüz çatısı, rustyfiles'ın Windows'ta her
pikselini GPU üzerinde çizer ve bu kadar hızlı bir pencereyi mümkün kılar. Bunu inşa edip paylaştığı için Zed ekibine ve
önceki sürümlerde kullandığımız bileşenler için [Longbridge](https://github.com/longbridge)'e teşekkürler.

DirectLook, macOS Quick Look fikrini izler ve Windows'a ilk getiren [QuickLook](https://github.com/QL-Win/QuickLook) (Paddy
Xu). rarchive, RAR biçimini Alexander Roshal'ın UnRAR kaynağından öğrendi.

[windows-rs](https://github.com/microsoft/windows-rs), [Velopack](https://velopack.io) (kurulum ve güncellemeler),
[Lucide](https://lucide.dev) simgeleri, [zip](https://github.com/zip-rs/zip2),
[sevenz-rust2](https://github.com/hasenbanck/sevenz-rust), [tar](https://github.com/alexcrichton/tar-rs),
[notify](https://github.com/notify-rs/notify) ve daha birçok crate ile yapıldı. Resimlerde Atelier Triay'ın
[Bricolage Grotesque](https://github.com/ateliertriay/bricolage) yazı tipi, [Instrument Sans](https://fonts.google.com/specimen/Instrument+Sans)
ve [Doto](https://fonts.google.com/specimen/Doto) kullanılır.

## Lisans

MIT, bkz. [LICENSE](LICENSE). GPUI çatallamasında Zed'in Apache-2.0 lisansı kendi deposunda kalır.
