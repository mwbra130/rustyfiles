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
  <a href="README.tr.md">Türkçe</a> ·
  <a href="README.hi.md">हिन्दी</a> ·
  <a href="README.ml.md">മലയാളം</a> ·
  <b>ગુજરાતી</b>
</p>

<p align="center"><sub>આ એક અનુવાદ છે; અંગ્રેજીમાં રહેલ <a href="README.md">README</a> તેનો મુખ્ય સંદર્ભ છે.</sub></p>

<img alt="rustyfiles: Windows અને macOS માટે એક ફાઇલ મેનેજર જે ક્યારેય હેંગ થતું નથી. Rust માં લખાયેલ. 105 ms માં ખુલેલા 100,000 ફાઇલોના ફોલ્ડર પર rustyfiles વિન્ડો તરીકે દર્શાવેલ છે" src="docs/readme/cover.png" width="100%">

<p align="center">
  <b>એક ફાઇલ મેનેજર જે ક્યારેય ડિસ્કની રાહ જોતું નથી.</b><br>
  ટૅબ્સ, ડબલ પેનલ, ફોલ્ડરની જેમ ખુલતી આર્કાઇવ ફાઇલો અને <kbd>Space</kbd> સાથે પ્રિવ્યૂ.<br>
  Windows અને હવે macOS માટે પણ Rust માં શરૂઆતથી લખાયેલ.
</p>

<table align="center">
  <tr>
    <td align="center" width="25%"><h3>0.1 s</h3>100,000 ફાઇલોનું ફોલ્ડર ખોલવા માટે<br><sub>ફાઇલ એક્સપ્લોરર: 1.15 s</sub></td>
    <td align="center" width="25%"><h3>17×</h3>10,000 નાની ફાઇલો કૉપિ કરવામાં વધુ ઝડપી<br><sub>1.0 s, ફાઇલ એક્સપ્લોરર: 17 s</sub></td>
    <td align="center" width="25%"><h3>0.02 s</h3>20,000 ફાઇલો રિસાયકલ બિનમાં મોકલવા માટે<br><sub>Windows નું પોતાનું એન્જિન: 2.3 s</sub></td>
    <td align="center" width="25%"><h3>10×</h3>RAR વાંચવામાં સત્તાવાર UnRAR કરતાં વધુ ઝડપી<br><sub>અમારું પોતાનું એન્જિન, rarchive</sub></td>
  </tr>
</table>

<p align="center">
  <a href="https://github.com/gelenmedya/rustyfiles/releases/latest"><img alt="નવીનતમ સંસ્કરણ" src="https://img.shields.io/github/v/release/gelenmedya/rustyfiles?label=download&labelColor=232326&color=ff6a1a"></a>
  <a href="https://github.com/gelenmedya/rustyfiles/releases"><img alt="ડાઉનલોડ્સ" src="https://img.shields.io/endpoint?url=https%3A%2F%2Fraw.githubusercontent.com%2Fgelenmedya%2Frustyfiles%2Fbadges%2Fdownloads.json"></a>
  <img alt="Windows 11, x64 અને ARM64" src="https://img.shields.io/badge/Windows_11-x64_%7C_ARM64-3d3d44?labelColor=232326">
  <img alt="Apple silicon અને Intel પર macOS 26, બીટા" src="https://img.shields.io/badge/macOS_26-Apple_silicon_and_Intel_(beta)-3d3d44?labelColor=232326">
  <a href="https://github.com/gelenmedya/rustyfiles/releases/latest"><img alt="દરેક સંસ્કરણ VirusTotal પર સ્કેન કરવામાં આવે છે: રિપોર્ટ્સ રિલીઝ નોટ્સના અંતે લિંક કરેલા છે" src="https://img.shields.io/badge/VirusTotal-every_release_scanned-3d3d44?labelColor=232326"></a>
  <a href="LICENSE"><img alt="MIT લાઇસન્સ" src="https://img.shields.io/badge/license-MIT-3d3d44?labelColor=232326"></a>
</p>

<p align="center">
  <a href="https://github.com/gelenmedya/rustyfiles/releases/latest/download/rustyfiles-win-Setup.exe"><img alt="Windows માટે ડાઉનલોડ કરો" src="https://img.shields.io/badge/Download_for_Windows-FF6A1A?style=for-the-badge&logo=windows11&logoColor=white"></a>
  <a href="https://github.com/gelenmedya/rustyfiles/releases/latest/download/rustyfiles-mac.dmg"><img alt="macOS માટે ડાઉનલોડ કરો (બીટા)" src="https://img.shields.io/badge/Download_for_macOS_(beta)-232326?style=for-the-badge&logo=apple&logoColor=white"></a>
  <br>
  <a href="https://rustyfiles.com"><img alt="વેબસાઇટ" src="https://img.shields.io/badge/rustyfiles.com-232326?style=flat-square&logo=googlechrome&logoColor=white"></a>
  <a href="https://discord.gg/K2banZ36zJ"><img alt="Discord માં જોડાઓ" src="https://img.shields.io/badge/Discord-5865F2?style=flat-square&logo=discord&logoColor=white"></a>
  <a href="https://github.com/sponsors/gelenmedya"><img alt="GitHub પર સ્પોન્સર કરો" src="https://img.shields.io/badge/Sponsor-EA4AAA?style=flat-square&logo=githubsponsors&logoColor=white"></a>
  <a href="https://www.buymeacoffee.com/ozerguzel"><img alt="મને કોફી પીવડાવો" src="https://img.shields.io/badge/Buy_me_a_coffee-FFDD00?style=flat-square&logo=buymeacoffee&logoColor=black"></a>
  <br>
  <sub>આ એક જ વ્યક્તિ દ્વારા વિકસાવવામાં આવે છે. જો rustyfiles તમારું રોજિંદું ફાઇલ મેનેજર બની જાય, તો કોઈપણ સહયોગ મદદરૂપ થશે.</sub>
</p>

> [!WARNING]
> **Microsoft Defender અને કેટલાક અન્ય એન્ટીવાયરસ પ્રોગ્રામ ડાઉનલોડને ટ્રોજન તરીકે બતાવી શકે છે. આ ખોટી ચેતવણી (false positive) છે.** જો Defender અથવા તમારું બ્રાઉઝર ડાઉનલોડ કરેલી ફાઇલ દૂર કરે, તો [SourceForge મિરર](https://sourceforge.net/projects/rustyfiles/) અજમાવો: ઘણા લોકોએ જણાવ્યું છે કે એ જ રિલીઝ ત્યાંથી ચેતવણી વિના ડાઉનલોડ થાય છે. વિગતો: [#1200](https://github.com/gelenmedya/rustyfiles/issues/1200).

> [!IMPORTANT]
> **rustyfiles ફક્ત આ રિપોઝીટરીના [Releases](https://github.com/gelenmedya/rustyfiles/releases),
> [rustyfiles.com](https://rustyfiles.com) (જે અહીં લિંક કરે છે) અથવા તેના [Scoop બકેટ](https://github.com/gelenmedya/scoop-rustyfiles) પરથી જ મેળવો.**
> ઇન્સ્ટોલ કરેલી નકલો Releases માંથી આપમેળે અપડેટ થાય છે. rustyfiles.org જેવી સાઇટ્સ અને અન્ય એકાઉન્ટ્સ પર આ રિપોઝીટરીની નકલો
> મારી નથી, અને rustyfiles.org દ્વારા આપવામાં આવતું ડાઉનલોડ અમારી ફાઇલ નહોતી. rustyfiles તરફથી કોઈ પણ તમને તેને ઇન્સ્ટોલ કરવા અથવા
> ઠીક કરવા માટે PowerShell કે Run બોક્સમાં કોઈ કમાન્ડ પેસ્ટ કરવાનું કહેશે નહીં: આવું કરતી કોઈપણ કમેન્ટ કે સંદેશ માલવેર છે. GitHub
> દરેક રિલીઝ ફાઇલની બાજુમાં તેનો SHA-256 બતાવે છે, અને દરેક રિલીઝ નોટ્સના અંતે તેના VirusTotal વિશ્લેષણ આપવામાં આવ્યા છે.

<p align="center">
  <a href="https://trendshift.io/repositories/346358?utm_source=trendshift-badge&amp;utm_medium=badge&amp;utm_campaign=badge-trendshift-346358"><img alt="rustyfiles on Trendshift: repository of the day" src="https://trendshift.io/api/badge/trendshift/repositories/346358/daily" width="250" height="55"></a>
  <a href="https://trendshift.io/repositories/346358?utm_source=trendshift-badge&amp;utm_medium=badge&amp;utm_campaign=badge-trendshift-346358"><img alt="rustyfiles on Trendshift: Rust repository of the day" src="https://trendshift.io/api/badge/trendshift/repositories/346358/daily?language=Rust" width="250" height="55"></a>
</p>

<table>
  <tr>
    <td width="33%" valign="top">
      <b>ક્યારેય ડિસ્કની રાહ જોતું નથી</b><br>
      લિસ્ટિંગ, આઇકન્સ, થંબનેલ્સ, કોન્ટેક્સ્ટ મેનૂ અને દરેક કૉપિ વિન્ડો થ્રેડની બહાર ચાલે છે.
      ધીમો નેટવર્ક શેર કે 100,000 ફાઇલોનું ફોલ્ડર તેને સ્થગિત (freeze) કરી શકતું નથી.
    </td>
    <td width="33%" valign="top">
      <b>એક્સપ્લોરરનું કામ, વધુ ઝડપથી</b><br>
      ટૅબ્સ, ડબલ પેનલ, ફોલ્ડર જેવી કમ્પ્રેસ્ડ ફાઇલો, ત્વરિત શોધ માટે નેમ ઇન્ડેક્સ, બલ્ક રિનેમિંગ, અનડૂ (Undo),
      અને તેનું પોતાનું કૉપિ એન્જિન: નાની ફાઇલો સાથે 17 ગણું વધુ ઝડપી.
    </td>
    <td width="33%" valign="top">
      <b>મફત અને તમારું પોતાનું</b><br>
      કોઈ એકાઉન્ટ નહીં, કોઈ જાહેરાતો નહીં, ક્યાંય કોઈ ડેટા મોકલવામાં આવતો નથી. MIT લાઇસન્સ, અને દરેક લાઇન અહીં વાંચવા માટે ઉપલબ્ધ છે.
      અપડેટ્સ બેકગ્રાઉન્ડમાં શાંતિથી ઇન્સ્ટોલ થઈ જાય છે.
    </td>
  </tr>
</table>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/readme/projects-dark.png">
  <img alt="ટૅબ્સ, પાથ બાર અને સાઇડબારમાં પિન કરેલા ફોલ્ડર્સ સાથે ડિટેલ્સ વ્યૂમાં Projects ફોલ્ડર બતાવતું rustyfiles; ડેસ્કટોપ વૉલપેપર પર વિન્ડો કાચ જેવી દેખાય છે" src="docs/readme/projects-light.png" width="100%">
</picture>

<sub>HyperGlass બેકગ્રાઉન્ડ સાથે Windows, ફક્ત GPU (સેટિંગ્સ › દેખાવ). ડિફોલ્ટ રૂપે એક્સપ્લોરરની જેમ Mica હોય છે.</sub>

## ઝડપ (Speed)

<img alt="ફોલ્ડર્સ ખોલવા: ફાઇલ એક્સપ્લોરર, Files, Arke અને Sigma સામે rustyfiles" src="docs/readme/compare-speed.png" width="100%">

જ્યારે rustyfiles બેકગ્રાઉન્ડમાં ચાલી રહ્યું હોય (સેટિંગ્સ › એડવાન્સ્ડ), ત્યારે 100,000 ફાઇલોનું ફોલ્ડર 101 ms માં ખુલે છે, અને એપના કોલ્ડ સ્ટાર્ટથી 237 ms માં; ફાઇલ એક્સપ્લોરરને 1.15 s લાગે છે. કોલ્ડ સ્ટાર્ટથી હોય કે બેકગ્રાઉન્ડમાં ચાલતું હોય, Arke સહિત અમે માપેલા તમામ ફાઇલ મેનેજરોમાં rustyfiles દરેક ફોલ્ડરમાં સૌથી ઝડપી રહ્યું. આ આંકડા એપમાં સામેલ સ્પીડ ટેસ્ટ (સેટિંગ્સ › સ્પીડ ટેસ્ટ) માંથી લેવામાં આવ્યા છે, જેથી તમે તમારા પોતાના પીસી પર પણ તેની તપાસ કરી શકો.

<details>
<summary><b>દરેક માપન અને તે કેવી રીતે લેવામાં આવ્યું</b></summary>

#### ફોલ્ડર ખોલવું

નવી વિન્ડોમાં, એપ શરૂ થાય ત્યારથી લઈને ફોલ્ડરની યાદી સ્થિર થાય ત્યાં સુધીનો સમય. વોર્મ-અપ પછી ત્રણ રનનો મધ્યક (median); તમામ એપ્સમાં ફોલ્ડર અને પ્રોગ્રામ્સ પહેલેથી જ Windows ફાઇલ કેશમાં છે. «બેકગ્રાઉન્ડમાં»: એપની પ્રક્રિયા પહેલેથી જ ચાલી રહી હતી, જેમ rustyfiles, Arke અને Files ડિફોલ્ટ રૂપે રાખે છે (rustyfiles: સેટિંગ્સ › એડવાન્સ્ડ › વિન્ડો બંધ કરતી વખતે બેકગ્રાઉન્ડમાં ચાલુ રાખો). «શરૂઆતથી (કોલ્ડ સ્ટાર્ટ)»: એપની કોઈ પણ પ્રક્રિયા ચાલી રહી નહોતી.

| ફોલ્ડર | rustyfiles, બેકગ્રાઉન્ડમાં | rustyfiles, શરૂઆતથી | ફાઇલ એક્સપ્લોરર | [Files](https://files.community) (બેકગ્રાઉન્ડમાં) | [Arke](https://github.com/Koimsurai/Arke), બેકગ્રાઉન્ડમાં | Arke, શરૂઆતથી | [Explorer++](https://explorerplusplus.com) | [Double Commander](https://doublecmd.sourceforge.io) |
|---|--:|--:|--:|--:|--:|--:|--:|--:|
| ખાલી ફોલ્ડર | **52 ms** | 180 ms | 972 ms | 700 ms | 74 ms | 291 ms | 494 ms | 544 ms |
| 1,000 ફાઇલો | **52 ms** | 195 ms | 1,147 ms | 1,489 ms | 78 ms | 300 ms | 824 ms | 590 ms |
| 10,000 ફાઇલો | **55 ms** | 216 ms | 1,088 ms | 1,707 ms | 84 ms | 313 ms | 1,986 ms | 589 ms |
| 100,000 ફાઇલો | **101 ms** | 237 ms | 1,148 ms | 3,962 ms | 111 ms | 362 ms | 14,913 ms | 1,395 ms |
| 2,000 છબીઓ | **49 ms** | 191 ms | 1,152 ms | 1,401 ms | 51 ms | 302 ms | 839 ms | 548 ms |
| 100,000 ફાઇલોની યાદી બનાવ્યા પછી મેમરી | 52 MB | 63 MB | 87 MB | 278 MB | 73 MB | 66 MB | 226 MB | 140 MB |

[Sigma File Manager](https://github.com/aleksey-hoffman/sigma-file-manager) 346 ms માં શરૂ થાય છે; તેને કયું ફોલ્ડર ખોલવું તે જણાવી શકાતું નથી, તેથી તેની પોતાની હરોળ નથી. એક જ કમ્પ્યુટર (Ryzen 7 9800X3D, 32 GB, NVMe SSD, Windows 11) પર માપવામાં આવ્યું: rustyfiles 1.1.5, Files 4.3 અને Arke 0.12 ને 2026-12-08 ના રોજ; ફાઇલ એક્સપ્લોરર (ખાલી ફોલ્ડર સિવાય), Explorer++ અને Double Commander ને 2026-12-02 ના રોજ. મેમરી એ વિન્ડોની પોતાની પ્રક્રિયાનો ખાનગી વર્કિંગ સેટ (ટાસ્ક મેનેજરનો આંકડો) છે; બહુવિધ પ્રક્રિયાઓ ધરાવતી એપ્સમાં ફક્ત તેની જ ગણતરી થાય છે.

#### 100,000 ફાઇલોનું ફોલ્ડર જે સતત બદલાતું રહે છે

ફોલ્ડર ખુલ્લું હોય, એક ફાઇલ પસંદ કરેલી હોય અને બેકગ્રાઉન્ડમાં 5 સેકન્ડ સુધી પ્રતિ સેકન્ડ આશરે 1,000 ફાઇલોના નામ બદલવામાં આવી રહ્યા હોય:

| | |
|---|--:|
| સ્ટાર્ટઅપથી લઈને સૂચિબદ્ધ ફોલ્ડર સુધી (100,001 ફાઇલો) | 315 ms |
| યાદી ફેરફારોને અનુસરે છે | દર ~750 ms એ |
| ફોલ્ડર ફરીથી વાંચવું (બેકગ્રાઉન્ડ થ્રેડ) | ~70 ms |
| દરેક અપડેટ દીઠ ઇન્ટરફેસ થ્રેડ પર કાર્ય | 7–8 ms |
| પસંદગી અને કર્સર | પસંદ કરેલી ફાઇલ પર જ રહે છે |

200 Hz સ્ક્રીન પર, 7.7 સેકન્ડ દરમિયાન તે જ ફોલ્ડરને નીચે અને પાછું ઉપર સ્ક્રોલ કરતી વખતે ફ્રેમ સમય, જેમાં પસંદગી (અને તેથી પ્રિવ્યૂ પેનલ) દર અડધી સેકન્ડે બદલાતી રહે છે, અને બેકગ્રાઉન્ડમાં પ્રતિ સેકન્ડ આશરે 680 ફાઇલોના નામ બદલવામાં આવે છે:

| | મધ્યક (median) | p95 | p99 | સૌથી ખરાબ |
|---|--:|--:|--:|--:|
| ઇન્ટરફેસ થ્રેડ પર પ્રતિ ફ્રેમ ખર્ચ | 2.1 ms | 4.6 ms | 7.9 ms | 16.8 ms |
| ફ્રેમ્સ વચ્ચેનો સમય | 3.3 ms | 5.3 ms | 9.9 ms | 17.3 ms |

7.7 સેકન્ડમાં 2,182 ફ્રેમ્સ; 60 Hz પર એક ફ્રેમ કરતાં લાંબો માત્ર એક જ અંતરાલ. તેને જાતે `RUSTYFILES_TRACE_LIVE=1` અને `RUST_LOG=warn,rf_app=info` સાથે માપો, અને `GPUI_FRAME_LOG=frames.tsv` સાથે ફ્રેમ્સ રેકોર્ડ કરો.

#### ખુલ્લી વિન્ડોમાં નવી ટૅબ

| ફોલ્ડર | સ્થિર યાદી સુધીનો સમય |
|---|--:|
| 1,000 ફાઇલો | ~48 ms |
| 10,000 ફાઇલો | ~46 ms |
| 100,000 ફાઇલો | ~129 ms |

દરેક વધારાની ટૅબ આશરે 3 MB મેમરી લે છે (1 ટૅબ: ~32 MB, 25 ટૅબ્સ: ~103 MB).

#### ફાઇલના નામ દ્વારા શોધો

rustyfiles સ્થાનિક ડ્રાઇવના નામોનો એક ઇન્ડેક્સ જાળવી રાખે છે અને તેમાંથી શોધના જવાબો આપે છે. 3.6 મિલિયન ફાઇલો અને ફોલ્ડર્સ ધરાવતા યુઝર ફોલ્ડરના તમામ સબફોલ્ડર્સમાં «rapor» ની શોધ, સ્ક્રીન પર પરિણામો બદલાવાનું બંધ થાય ત્યાં સુધી માપવામાં આવી:

| | સમય |
|---|--:|
| rustyfiles 0.4 | **0.38 s** |
| ફાઇલ એક્સપ્લોરર | 1.8 s (4 રનમાંથી સૌથી ઝડપી; બાકીનાને 11–32 s લાગ્યા) |

ઇન્ડેક્સ દરેક અલગ નામને ફક્ત એક જ વાર સાચવે છે: 4.8 મિલિયન એન્ટ્રીઓ પરંતુ 490 હજાર અલગ-અલગ નામો ધરાવતી ડ્રાઇવ 61 MB જગ્યા રોકે છે. જ્યારે rustyfiles ખુલ્લું હોય ત્યારે એક ફોલ્ડર વોચર તેને અપડેટ રાખે છે; રન વચ્ચે, NTFS ચેન્જ જર્નલ (એડમિનિસ્ટ્રેટર અધિકારો વિના વાંચવામાં આવેલ) જણાવે છે કે કયા ફોલ્ડર્સ બદલાયા છે, તેથી સ્ટાર્ટઅપ ફક્ત તેમની જ ફરીથી યાદી બનાવે છે: અહીં C: માટે 0.2 s, જ્યાં સંપૂર્ણ સ્કેનમાં 30 s લાગે છે. એપ્લિકેશન ડેટા, કેશ, `node_modules` અને `.git` ને બાકાત રાખવામાં આવ્યા છે; આમાંના કોઈની અંદર શરૂ કરાયેલી શોધ ડિસ્કને સ્કેન કરે છે:

| `C:\Windows` માં `*.dll` (342,492 આઇટમ્સ, 116,851 ફોલ્ડર્સ, કેશ લોડ થયેલ) | સમય |
|---|--:|
| rustyfiles | **7.8 s** |
| `dir /s /b` | 53 s |
| PowerShell `Get-ChildItem -Recurse` | 105 s |

તે છ ઓછી-પ્રાથમિકતા ધરાવતા થ્રેડ્સ પર શોધે છે, તેથી બાકીનું કમ્પ્યુટર સરળતાથી ચાલતું રહે છે, અને તે જંક્શન પોઇન્ટ્સ (junctions) ને અનુસરતું નથી, તેથી તેને 454 ઓછા ડુપ્લિકેટ્સ મળે છે.

#### Space સાથે પ્રિવ્યૂ (DirectLook)

| ફાઇલ | કી દબાવવાથી લઈને સામગ્રી તૈયાર થવા સુધી |
|---|--:|
| JPEG, 3840 × 2160 | 24–86 ms |
| સોર્સ કોડ, સિન્ટેક્સ હાઇલાઇટિંગ સાથે | 23–44 ms |
| 7z આર્કાઇવ (સામગ્રી સૂચિબદ્ધ) | 19–31 ms |
| MP3 (ટૅગ્સ, લિરિક્સ) | 27–32 ms |
| H.264 વીડિયો, 1080p | 146–185 ms માં પ્રથમ ફ્રેમ |

#### કમ્પ્રેસ્ડ ફાઇલો (આર્કાઇવ્સ)

સત્તાવાર UnRAR ની સરખામણીમાં અમારા પોતાના એન્જિન [rarchive](https://github.com/gelenmedya/rarchive) સાથે RAR વાંચવું (દરેક CRC ને ડિકોડ અને તપાસવું, સિસ્ટમ કેશમાં ફાઇલો):

| ફાઇલ | UnRAR | rarchive |
|---|--:|--:|
| 1.3 GB, 32 MB ડિક્શનરી, 195 ફાઇલો | 2.79 s | **0.28 s** (10×) |
| 400 MB સોલિડ | 0.95 s | **0.21 s** (4.5×) |
| 400 MB, 520 ફાઇલો | 1.03 s | **0.063 s** (16×) |

#### કૉપિ કરવું

<img alt="કૉપિ કરવું: ફાઇલ એક્સપ્લોરર, robocopy, FastCopy અને TeraCopy સામે rustyfiles" src="docs/readme/copy-speed.png" width="100%">

એક NVMe SSD માંથી બીજામાં (C: થી E:), દરેક ટૂલ સમાપ્ત થયાનો સંકેત આપે ત્યાં સુધી, ત્રણ રનનો મધ્યક:

|  | rustyfiles | ફાઇલ એક્સપ્લોરર / Files (Windows એન્જિન) | robocopy /MT:16 | FastCopy 5.12 | TeraCopy |
|---|--:|--:|--:|--:|--:|
| 10,000 નાની ફાઇલો (40 MB) | **1.0 s** | 17.0 s | **1.0 s** | 5.1 s | 5.3 s |
| 150 ફોટા અને ક્લિપ્સ (3.3 GB) | **0.70 s** | 1.32 s | 0.82 s | 0.98 s | 3.02 s |
| 4.3 GB ની એક ફાઇલ | 1.53 s | 1.92 s | 1.66 s | **1.35 s** | 3.41 s |
| DRAM વગરના SSD (exFAT) પર 10,000 નાની ફાઇલો | 3.9 s | 44.9 s | **2.0 s** | 32.5 s | 17.4 s |

ફરતી ડિસ્ક (સ્પિનિંગ ડિસ્ક અથવા USB કેસ) પર, rustyfiles ફાઇલ એક્સપ્લોરરની જેમ જ એક સમયે એક ફાઇલ કૉપિ કરે છે.

#### કાઢી નાખવું (Delete) અને એક્સટ્રેક્ટ કરવું

|  | rustyfiles | Windows એન્જિન (ફાઇલ એક્સપ્લોરર) |
|---|--:|--:|
| રિસાયકલ બિનમાં 20,000 ફાઇલો (2.48 GB) | **0.02 s** | 2.3 s |
| 10,000 ફાઇલોવાળી ZIP એક્સટ્રેક્ટ કરવી | **3.2 s** | 26.2 s |

રિસાયકલ બિન પરીક્ષણ [Arke નું પોતાનું પરીક્ષણ](https://github.com/Koimsurai/Arke/blob/main/docs/benchmarks.md) છે: 1,000 ફાઇલોવાળા 20 ફોલ્ડર્સ, Delete કી દબાવવાથી લઈને ફોલ્ડર અદૃશ્ય થાય ત્યાં સુધી માપવામાં આવ્યું. તે જ ફાઇલો સાથે Arke 0.12 ને 22 ms લાગ્યા (ત્રણનો મધ્યક; rustyfiles ને 19 ms).

કૉપિ એન્જિન નામના ટકરાવને જાતે જ સંભાળે છે (બદલો, છોડી દો અથવા બંને રાખો), અટકાવે છે અને ફરીથી શરૂ કરે છે, દરેક કૉપિને બાઇટ-દર-બાઇટ ચકાસી શકે છે અને તેની ઝડપને મર્યાદિત કરી શકે છે. કૉપિ પરીક્ષણ સ્ક્રિપ્ટ `crates/rf-win/examples/copybench.rs` છે.

તમામ આંકડા: એક જ કમ્પ્યુટર (Ryzen 7 9800X3D, 32 GB, NVMe SSD, Windows 11), નવેમ્બર અને ડિસેમ્બર 2026.

</details>

## તે શું કરે છે

- **નેવિગેશન.** ટૅબ્સ જેને તમે ખેંચીને નવી વિન્ડોમાં લઈ જઈ શકો છો, સાચવેલા સેશન્સ, ડબલ પેનલ, વિગતો, ગ્રિડ, સૂચિ અને કૉલમ વ્યૂ, ગ્રુપિંગ, પ્રિવ્યૂ પેનલ, કલર ટૅગ્સ, Shelf, નેટવર્ક શેર્સ અને FTP.
- **ફાઇલો.** અનડૂ અને રીડૂ (Undo/Redo), એકસાથે અનેક નામ બદલવા, માંગ પર ફોલ્ડરનું કદ, ટ્રી મેપ સાથે ડિસ્ક વપરાશ, એક્સપ્લોરરનું સંપૂર્ણ કોન્ટેક્સ્ટ મેનૂ, અને અન્ય કોઈપણ એપ સાથે ડ્રેગ એન્ડ ડ્રોપ.
- **કમ્પ્રેસ્ડ ફાઇલો (આર્કાઇવ્સ).** ZIP, 7z, RAR, tar અને ISO ફોલ્ડર તરીકે ખુલે છે; ZIP, 7z અને tar ને અંદરથી સંપાદિત કરી શકાય છે.
- **શોધ.** તમારી ડ્રાઇવના નામોનો એક ઇન્ડેક્સ, અને એપ્સ, ફાઇલો, બુકમાર્ક્સ અને Windows સેટિંગ્સ માટે ઝડપી શોધ (<kbd>Alt</kbd>+<kbd>Space</kbd>).
- **Windows.** વૈકલ્પિક રીતે, ડિફોલ્ટ ફાઇલ મેનેજર, જેમાં <kbd>Win</kbd>+<kbd>E</kbd> અને અન્ય એપ્સના Open અને Save ડાયલોગ બોક્સ સામેલ છે.
- **49 ભાષાઓ**, સિસ્ટમની ભાષાને અનુસરીને.

<details>
<summary><b>તમામ સુવિધાઓ વિગતવાર</b></summary>

**નેવિગેશન.** ટૅબ્સ જેને તમે ફરીથી ગોઠવવા અથવા નવી વિન્ડોમાં લઈ જવા માટે ખેંચી શકો છો. વિભાજિત પેનલ્સ સહિત વિન્ડોની ટૅબ્સને નામ આપેલા સેશન તરીકે સાચવો અને પછીથી ફરીથી ખોલો. નવી ટૅબ હોમ અથવા તમે જે ફોલ્ડરમાં છો તે ખોલે છે (સેટિંગ્સ › સામાન્ય). ડબલ પેનલ. વિગતો, ગ્રિડ, સૂચિ અને કૉલમ વ્યૂ (એક્સપ્લોરરની જેમ સૂચિ કૉલમ દર કૉલમ ભરી શકાય છે), એક્સપ્લોરરના કોમ્પેક્ટ વ્યૂ જેવી કોમ્પેક્ટ આઇટમ્સ, ગ્રુપિંગ, પ્રિવ્યૂ પેનલ, શોધ, કલર ટૅગ્સ, Shelf, લાઇબ્રેરીઓ, નેટવર્ક શેર્સ અને FTP. એક Git સ્ટેટસ કૉલમ.
માંગ પર ફોલ્ડરનું કદ: «કદની ગણતરી કરો» પર ક્લિક કરો; રીસ્ટાર્ટ કરવા પર તેને યાદ રાખવામાં આવે છે અને ડિસ્ક પર કદ બતાવી શકાય છે.
કોઈ ફોલ્ડર અથવા ડ્રાઇવ પર «ડિસ્ક વપરાશ બતાવો» સૌથી મોટાથી સૌથી નાના ક્રમમાં સૌથી વધુ જગ્યા રોકતી વસ્તુઓની યાદી બનાવે છે, સાથે એક ટ્રી મેપ પણ બતાવે છે જેના પર ક્લિક કરીને તમે નેવિગેટ કરી શકો છો. Libraries અને Gallery જેવા વર્ચ્યુઅલ ફોલ્ડર્સ rustyfiles માં ખુલે છે, અને Windows દ્વારા This PC માં સૂચિબદ્ધ ઉપકરણો (USB ફોન અથવા Phone Link) હોમ પેજ પર ઉપકરણોમાં દેખાય છે.
Windows ને જાણતા ક્લાઉડ ફોલ્ડર્સ (OneDrive, Proton Drive, Dropbox, MEGA અને અન્ય) સાઇડબારમાં છે.

**ફાઇલો.** નામ બદલવા, કૉપિ કરવા, ખસેડવા, રિસાયકલ બિનમાં કાઢી નાખવા અને ફોલ્ડર્સને ફ્લેટન કરવા માટે અનડૂ અને રીડૂ.
એકસાથે અનેક નામ બદલવા. ડુપ્લિકેટ બનાવવું, બીજી પેનલમાં કૉપિ કરવું અથવા ખસેડવું, અને કૉપિ કરેલ ટેક્સ્ટ અથવા છબીને નવી ફાઇલ તરીકે પેસ્ટ કરવી. 'Send to' સાથે એક્સપ્લોરરનું સંપૂર્ણ કોન્ટેક્સ્ટ મેનૂ, એક્સપ્લોરર, ડેસ્કટોપ, બ્રાઉઝર્સ અને Outlook સાથે ડ્રેગ એન્ડ ડ્રોપ, અને ટૅબ્સ, પિન કરેલા ફોલ્ડર્સ, ફોલ્ડર્સ અને પ્રોગ્રામ્સ પર ડ્રોપ કરવાના લક્ષ્યો. [Ferry](#ferry) સાથે તમારા અન્ય કમ્પ્યુટર્સ પર ફાઇલો મોકલો અને [HyperDownload](#hyperdownload) સાથે ડાઉનલોડ કરો.

**કમ્પ્રેસ્ડ ફાઇલો.** પાસવર્ડથી સુરક્ષિત ZIP, 7z અને RAR સહિત ZIP, 7z, RAR, tar પરિવાર અને ISO ફોલ્ડર તરીકે ખુલે છે. ZIP, 7z અને tar ની અંદર ઉમેરવું, કાઢી નાખવું અને નામ બદલવું. તમામ કોર પર ZIP, 7z અને tar.zst બનાવવું. વાંચવાનું કામ શુદ્ધ Rust માં બનેલા અમારા પોતાના એન્જિન [rarchive](https://github.com/gelenmedya/rarchive) ([crates.io પર](https://crates.io/crates/rarchive) પણ ઉપલબ્ધ) દ્વારા કરવામાં આવે છે: તે 1.3 GB ની WinRAR ફાઇલને UnRAR કરતાં દસ ગણી વધુ ઝડપથી અનઝિપ કરે છે.

**Windows.** વૈકલ્પિક રીતે, ડિફોલ્ટ ફાઇલ મેનેજર: ફોલ્ડર્સ, <kbd>Win</kbd>+<kbd>E</kbd>, This PC અને રિસાયકલ બિન rustyfiles માં ખુલે છે. વૈકલ્પિક રીતે, અન્ય એપ્સના Open, Save અને Select folder ડાયલોગ બોક્સ પણ rustyfiles માં ખુલે છે (સેટિંગ્સ › એડવાન્સ્ડ), અને ત્યાં એક પિન બટન દરેક એપ માટે પ્રારંભિક ફોલ્ડર સાચવે છે.
Photos અથવા અન્ય કોઈ Store એપમાં ખોલવામાં આવેલી છબીઓ અને વીડિયો તેમના ફોલ્ડર સાથે આવે છે, તેથી તેમના પાછલું અને આગળનું બટન કામ કરે છે. એક્સપ્લોરરના `/select,` અને `shell:` પાથ કામ કરે છે. Mica, ડાર્ક મોડ અને સિસ્ટમનો એક્સેન્ટ રંગ.
જ્યારે કોઈ ગેમ અથવા રેન્ડર GPU ને સંપૂર્ણપણે વ્યસ્ત કરી દે છે, ત્યારે ડ્રોઇંગ CPU પર જતું રહે છે અને કોઈપણ ઝબકારા વગર પાછું આવે છે.

**એડ્રેસ બારમાં કમાન્ડ્સ.** બિલકુલ એક્સપ્લોરરની જેમ: <kbd>Ctrl</kbd>+<kbd>L</kbd> દબાવો, `cmd`,
`powershell`, `wt` અથવા `code .` લખો અને <kbd>Enter</kbd> દબાવો. ટેક્સ્ટને પહેલા એક સ્થાન (પાથ, ડ્રાઇવ,
`%VAR%`, `shell:`) તરીકે સમજવામાં આવે છે; ખુલ્લા ફોલ્ડરમાં તે નામના ફોલ્ડર અથવા ફાઇલને હંમેશા પ્રાથમિકતા મળે છે. ફક્ત ત્યારે જ જ્યારે આવું કોઈ સ્થાન અસ્તિત્વમાં ન હોય, પહેલા શબ્દને Run બોક્સની જેમ એક પ્રોગ્રામ તરીકે શોધવામાં આવે છે, અને તેને ખુલ્લા ફોલ્ડરમાં શરૂ કરવામાં આવે છે.
ઓટોકમ્પ્લીશનમાંથી કંઈ પણ શરૂ કરવામાં આવતું નથી, અને એડમિનિસ્ટ્રેટર અધિકારો માંગવામાં આવતા નથી. સેટિંગ્સ › ફાઇલો અને ફોલ્ડર્સ › વર્તન માં એક ટોગલ તેને બંધ કરે છે.

**સંસ્થા (Organization).** કોઈ ફોલ્ડર માટે નિયમો: નામ, એક્સટેન્શન, પ્રકાર, કદ અને ઉંમર પર શરતો, અને એક ક્રિયા (ખસેડો, ટેમ્પલેટમાંથી બનાવેલા ફોલ્ડરમાં લઈ જાઓ, નામ બદલો અથવા રિસાયકલ બિનમાં મોકલો). મેન્યુઅલ રન પ્રિવ્યૂમાં દરેક પગલું બતાવે છે અને 'લાગુ કરો' (Apply) પહેલાં કંઈ પણ હલાવતું નથી, અને એક રનને અનડૂ કરી શકાય છે. કંઈ પણ કાયમી ધોરણે કાઢી નાખવામાં આવતું નથી અને કંઈ પણ ઓવરરાઇટ થતું નથી. આપમેળે ચાલતા નિયમો ડિફોલ્ટ રૂપે બંધ હોય છે.

**શોધ.** ઝડપી શોધ (<kbd>Alt</kbd>+<kbd>Space</kbd>) એપ્સ, ફાઇલો અને ફોલ્ડર્સ, બ્રાઉઝર બુકમાર્ક્સ અને Windows સેટિંગ્સ પૃષ્ઠોને શોધે છે. જેને તમે વારંવાર ખોલો છો તે પહેલા દેખાય છે, અને તે જ અક્ષરો માટે તમે પહેલા જે પસંદ કર્યું હતું તે પહેલી હરોળમાં હોય છે.

**ભાષાઓ.** સિસ્ટમની ડિસ્પ્લે ભાષાને અનુસરીને 49 ભાષાઓ છે (અથવા સેટિંગ્સ › સામાન્ય માં કોઈ એક પસંદ કરો). ઇન્ટરફેસ તુર્કી અને અંગ્રેજીમાં લખાયેલું છે; અન્ય ભાષાઓ Files સમુદાયના અનુવાદથી શરૂ થઈ અને ત્યાંથી મશીન અનુવાદ કરવામાં આવી. જમણેથી ડાબે નામો અને ટેક્સ્ટ જમણેથી ડાબે વંચાય છે (@ialhabbal નો આભાર); ઇન્ટરફેસ પોતે હજુ સુધી પ્રતિબિંબિત (mirrored) નથી. સુધારાઓ આવકાર્ય છે: દરેક ભાષા `crates/rf-app/locales/` માં એક JSON ફાઇલ છે.

</details>

<img alt="ગ્રિડ વ્યૂમાં Windows ડેસ્કટોપ વૉલપેપર્સ સાથેનું ફોલ્ડર બતાવતું rustyfiles, તેમાંથી એક પસંદ કરેલ છે અને જમણી બાજુની પ્રિવ્યૂ પેનલમાં HyperGlass બેકગ્રાઉન્ડ પર બતાવવામાં આવ્યું છે" src="docs/readme/grid.png" width="100%">

## DirectLook

એક ફાઇલ પસંદ કરો અને <kbd>Space</kbd> દબાવો: પોતાના પ્લેયર સાથે વીડિયો અને ઑડિયો, છબીઓ, ટેક્સ્ટ અને કોડ, કમ્પ્રેસ્ડ ફાઇલોની સામગ્રી, અને બાકીની દરેક વસ્તુ માટે એક વિગત કાર્ડ. તે ખુલ્લું હોય ત્યારે એરો કી (arrow keys) ફોલ્ડરમાં નેવિગેટ કરે છે. તે એક અલગ પ્રોગ્રામ તરીકે ચાલે છે, તેથી કોઈ ભારે વીડિયો ક્યારેય ફાઇલ મેનેજર પર ભાર નાખતો નથી, અને જો તમે તેને સક્ષમ કરો છો તો તે એક્સપ્લોરર અને ડેસ્કટોપ પર પણ કામ કરે છે (સેટિંગ્સ › DirectLook).

## Ferry

AirDrop ની જેમ જ, એક જ નેટવર્ક પર તમારા અન્ય કમ્પ્યુટર્સ પર rustyfiles માં ફાઇલો અને ફોલ્ડર્સ મોકલો:
રાઇટ-ક્લિક › **Ferry સાથે મોકલો**. જ્યાં સુધી તમે તેને સેટિંગ્સ › Ferry માં સક્રિય ન કરો, ત્યાં સુધી તે બંધ રહે છે.

<img alt="નજીકના બે ઉપકરણો સાથે સેટિંગ્સ › Ferry, માપેલી ઝડપ સાથે પેર કરેલ Windows પીસી અને અંદાજિત ઝડપ સાથે MacBook; MacBook માંથી ફાઇલો સ્વીકારવી કે કેમ તે પૂછતી Windows સૂચના, અને સ્ટેટસ બાર 61 ટકા ટ્રાન્સફર બતાવે છે" src="docs/readme/ferry.png" width="100%">

<sub>કાલ્પનિક ઉપકરણો સાથે સેટિંગ્સ › Ferry નું એક ચિત્ર, જેમાં એપના પોતાના શબ્દો અને લેઆઉટનો ઉપયોગ કરવામાં આવ્યો છે.</sub>

<details>
<summary><b>Ferry કેવી રીતે કામ કરે છે</b></summary>

- એન્ડ-ટુ-એન્ડ એન્ક્રિપ્શન (TLS 1.3 સાથે QUIC), સીધું ઉપકરણથી ઉપકરણ સુધી: કોઈ સર્વર નહીં, કોઈ એકાઉન્ટ નહીં,
  તમારા નેટવર્કની બહાર કંઈ જ જતું નથી.
- તમારા ઉપકરણોને એવી જ રીતે પેર કરો જેવી રીતે તમે બ્લૂટૂથ પેર કરો છો: બંને એક જ છ અંકનો કોડ બતાવે છે. પેર કરેલા ઉપકરણમાંથી ફાઇલો પૂછ્યા વગર આવી શકે છે; અન્ય કોઈપણ ઉપકરણ માટે પહેલા સૂચનામાં પૂછવામાં આવે છે.
- તમે પસંદ કરો છો કે તમારા કમ્પ્યુટરને કોણ જોઈ શકે છે: કોઈ નહીં, તમારા પેર કરેલા ઉપકરણો (ડિફોલ્ટ વિકલ્પ), અથવા દસ મિનિટ માટે બધા. જ્યારે સેટિંગ્સ › Ferry ખુલ્લું હોય છે, ત્યારે દરેક જણ તેને જોઈ શકે છે, જેથી નવું ઉપકરણ તેને શોધી શકે.
- અવરોધાયેલ ટ્રાન્સફર જ્યાં અટક્યું હતું ત્યાંથી જ ચાલુ રહે છે, અને પોતાનું નામ લેતા પહેલા દરેક ફાઇલની તપાસ કરવામાં આવે છે. પ્રાપ્ત થયેલી ફાઇલોને ડાઉનલોડ કરેલ તરીકે ચિહ્નિત કરવામાં આવે છે, તેથી તેમાંથી કોઈ પ્રોગ્રામ ચાલે તે પહેલાં SmartScreen પૂછે છે.
- દરેક ઉપકરણ અંદાજિત ઝડપ બતાવે છે, અને **ઝડપ તપાસો** તેને થોડી જ સેકન્ડોમાં બંને દિશામાં માપે છે.
- macOS એપ આ જ પ્રોટોકોલનો ઉપયોગ કરે છે, જેનું વર્ણન [docs/nearby-protocol.md](docs/nearby-protocol.md) માં કરવામાં આવ્યું છે.
  Windows ફાયરવોલ Ferry વિશે પૂછી શકે છે: તેને ખાનગી નેટવર્ક માટે પરવાનગી આપો.

</details>

## HyperDownload

rustyfiles નું પોતાનું ડાઉનલોડ મેનેજર, એક ઍડ-ઑન: સેટિંગ્સ › ઍડ-ઑન્સ › HyperDownload › **ઇન્સ્ટોલ કરો**. એક જ સમયે અનેક કનેક્શન્સ દ્વારા એક ફાઇલ, જ્યાં અટક્યું હતું ત્યાંથી રોકવું અને ફરીથી શરૂ કરવું, ટોરેન્ટ્સ અને મેગ્નેટ લિંક્સ, એક ડાઉનલોડ પૃષ્ઠ, અને એવા વીડિયો જે ડાઉનલોડ પૂર્ણ થાય તે પહેલાં DirectLook માં ચાલવા લાગે છે. આ એક અલગ પ્રોગ્રામ છે ([સોર્સ કોડ](https://github.com/gelenmedya/hyperdownload), MIT), જે ફક્ત ત્યારે જ ડાઉનલોડ થાય છે જ્યારે તમે 'ઇન્સ્ટોલ કરો' પર ક્લિક કરો છો, પહેલા તેના SHA-256 થી તેની તપાસ કરવામાં આવે છે અને તેને કોઈપણ સમયે દૂર કરી શકાય છે.

## Windows પર: HyperGlass (ફક્ત GPU), અને પ્રાયોગિક Dock અને ડેસ્કટોપ

ડિફોલ્ટ રૂપે બંધ અને પ્રારંભિક તબક્કામાં: બે મોનિટરવાળા કમ્પ્યુટર પર નિર્મિત અને પરીક્ષણ કરાયેલ. થોડી ખામીઓની અપેક્ષા રાખો અને કૃપા કરીને અમને જણાવો કે તમને શું મળે છે. એક્સપ્લોરર નીચે ચાલતું રહે છે; ડિસ્ક પર Windows ની કોઈપણ વસ્તુને દૂર કરવામાં કે બદલવામાં આવતી નથી.

<img alt="નીચે rustyfiles Dock સાથેનું ડેસ્કટોપ (ત્રણ ટાપુઓ: સ્ટાર્ટ અને શોધ, પિન કરેલી અને ચાલતી એપ્સ, ટ્રે અને ઘડિયાળ), ડાબી બાજુએ પિન કરેલી એપ્સ અને તાજેતરની ફાઇલો સાથે ખુલ્લી Dock સ્ટાર્ટ પેનલ, મધ્યમાં adobe માટે મળેલી એપ્સ સાથે HyperSearch, અને જમણી બાજુએ Wi-Fi, Bluetooth, Ethernet, વાગતું ગીત, વોલ્યુમ અને બ્રાઇટનેસ સાથે કંટ્રોલ સેન્ટર" src="docs/readme/shell.png" width="100%">

<sub>એક જ ડેસ્કટોપના ત્રણ સ્ક્રીનશોટમાંથી એકસાથે જોડાયેલા સ્ટાર્ટ, HyperSearch અને કંટ્રોલ સેન્ટર (આ બધા એકસાથે ખુલતા નથી).</sub>

<details>
<summary><b>દરેક ભાગ શું કરે છે</b></summary>

- **HyperGlass** (સેટિંગ્સ › દેખાવ) એક પાંચમું બેકગ્રાઉન્ડ છે: વિન્ડોનું બેકગ્રાઉન્ડ કાચ જેવું છે જે પાછળની વસ્તુઓને વાળે છે અને ધૂંધળી (frosted) કરે છે.
- **Dock** (સેટિંગ્સ › Dock, એક સિંગલ ટોગલ) Windows ટાસ્કબારને બદલે દરેક મોનિટરના તળિયે ત્રણ કાચના ટાપુઓ મૂકે છે: એક પોતાનું સ્ટાર્ટ અને શોધ પેનલ, વિન્ડો પ્રિવ્યૂ સાથે ચાલતી અને પિન કરેલી એપ્સ, ટ્રે આઇકન્સ, એક કંટ્રોલ સેન્ટર અને એક સૂચના પેનલ. જ્યારે તે સક્રિય હોય છે, ત્યારે Windows કી દબાવવાથી Dock નું સ્ટાર્ટ ખુલે છે, અને <kbd>Alt</kbd>+<kbd>Tab</kbd> તેનું સ્વિચર ખોલે છે. Dock ને બંધ કરો અને Windows ના પોતાના વિકલ્પો પાછા આવી જશે.
- rustyfiles દ્વારા બનાવવામાં આવેલ **ડેસ્કટોપ** Dock ની સાથે આવે છે: ગોળ ખૂણાના વિકલ્પ સાથે તમારું વૉલપેપર અને આઇકન્સ.
- **દરેક મોનિટર માટે બ્રાઇટનેસ.** Windows માં ફક્ત લેપટોપની પોતાની સ્ક્રીન માટે એક સ્લાઇડર હોય છે; Dock ના કંટ્રોલ સેન્ટરમાં દરેક મોનિટર માટે એક સ્લાઇડર છે. બાહ્ય મોનિટર DDC/CI દ્વારા ગોઠવવામાં આવે છે, જેનો ઉપયોગ છેલ્લા પંદર વર્ષના લગભગ તમામ ડેસ્કટોપ મોનિટર DisplayPort, HDMI અને DVI પર કરે છે. જો કોઈ મોનિટરમાં સ્લાઇડર ન હોય, તો તપાસો કે તેના પોતાના મેનૂમાં DDC/CI સક્ષમ છે કે નહીં; કેટલાક ડોક, KVM સ્વિચ અને એડેપ્ટર તેને પાસ કરતા નથી.

</details>

## macOS (બીટા)

તે જ ફાઇલ મેનેજર, તે જ Rust કોરની ઉપર AppKit અને Liquid Glass સાથે મૂળ રૂપે તૈયાર કરાયેલ: ટૅબ્સ, ડબલ પેનલ, તમામ વ્યૂ, <kbd>Space</kbd> સાથે Quick Look, ફોલ્ડર તરીકે કમ્પ્રેસ્ડ ફાઇલો, એકસાથે અનેક નામ બદલવા, ડિસ્ક વપરાશ, Shelf, કલર ટૅગ્સ, Git સ્ટેટસ, સર્વર સાથે કનેક્ટ કરો, Ferry અને તે જ 49 ભાષાઓ. Dock, ડેસ્કટોપ, HyperSearch અને DirectLook હાલ પૂરતા Windows પર જ છે, અને HyperDownload નું Mac સંસ્કરણ તેના પોતાના અલગ રિલીઝમાં આવશે. macOS 26 (Tahoe) સાથે Apple silicon અને Intel. Windows એપની જેમ જ તે પણ આપમેળે અપડેટ થાય છે.

## ઇન્સ્ટોલેશન (Installation)

> **rustyfiles ને ફક્ત આ રિપોઝીટરીના Releases, [rustyfiles.com](https://rustyfiles.com) અથવા Scoop પરથી જ ડાઉનલોડ કરો.** rustyfiles.org અને આ પ્રકારની અન્ય સાઇટ્સ અમારી નથી: rustyfiles.org એક છુપાયેલા ક્રિપ્ટોકરન્સી માઇનર ([#1204](https://github.com/gelenmedya/rustyfiles/issues/1204)) સાથે એક નકલનું વિતરણ કરે છે.

**Windows.** [rustyfiles-win-Setup.exe ડાઉનલોડ કરો](https://github.com/gelenmedya/rustyfiles/releases/latest/download/rustyfiles-win-Setup.exe)
(આશરે 50 MB) અને તેને ખોલો. જો Windows કહે «Windows protected your PC», તો **વધુ માહિતી (More info)** પર ક્લિક કરો અને પછી **તેમ છતાં ચલાવો (Run anyway)** પર: ઇન્સ્ટોલર પાસે હજુ સુધી કોડ સહી નથી, અને દરેક સંસ્કરણને [VirusTotal](https://www.virustotal.com) પર સ્કેન કરવામાં આવે છે (રિપોર્ટ્સ તેના રિલીઝ નોટ્સના અંતે લિંક કરેલા છે). rustyfiles આપમેળે ખુલે છે અને તમારા સ્ટાર્ટ મેનૂમાં દેખાય છે. એડમિનિસ્ટ્રેટર પાસવર્ડની જરૂર નથી; અપડેટ્સ બેકગ્રાઉન્ડમાં શાંતિથી ઇન્સ્ટોલ થઈ જાય છે.

**macOS (બીટા).** [rustyfiles-mac.dmg ડાઉનલોડ કરો](https://github.com/gelenmedya/rustyfiles/releases/latest/download/rustyfiles-mac.dmg), તેને ખોલો અને rustyfiles ને Applications માં ખેંચો. Apple એ તેને સાઇન અને નોટરાઇઝ કર્યું છે, તેથી તે અન્ય કોઈપણ Mac એપની જેમ ખુલે છે.

<details>
<summary><b>Scoop, પોર્ટેબલ, ARM64, ડિફોલ્ટ ફાઇલ મેનેજર, અનઇન્સ્ટોલેશન</b></summary>

**[Scoop](https://scoop.sh) સાથે:**

```powershell
scoop bucket add rustyfiles https://github.com/gelenmedya/scoop-rustyfiles
scoop install rustyfiles/rustyfiles
```

**પોર્ટેબલ અથવા ARM64:** એક પોર્ટેબલ ઝિપ અને એક ARM64 ઇન્સ્ટોલર (`rustyfiles-win-arm64-Setup.exe`) [Releases](https://github.com/gelenmedya/rustyfiles/releases) પૃષ્ઠ પર ઉપલબ્ધ છે. Windows 11 ભલામણપાત્ર છે; rustyfiles Windows 10 પર પણ ચાલે છે, જ્યાં તેનું પરીક્ષણ ઓછું થાય છે અને Windows 11ના કેટલાક દેખાવ (જેમ કે Mica) સાદા દેખાય છે. 1.3.2 થી એ જ પૃષ્ઠ પર પ્રાયોગિક Linux પેકેજ (.deb, .rpm અને AppImage, x86-64 અને ARM માટે) છે.

**rustyfiles માં ફોલ્ડર્સ અને <kbd>Win</kbd>+<kbd>E</kbd>:** સેટિંગ્સ › એડવાન્સ્ડ › ડિફોલ્ટ ફાઇલ મેનેજર તરીકે સેટ કરો ને સક્ષમ કરો. તમે તેને કોઈપણ સમયે બંધ કરી શકો છો.

અન્ય કોઈપણ એપની જેમ Windows સેટિંગ્સ › એપ્સ માંથી **અનઇન્સ્ટોલ કરો**. rustyfiles દ્વારા બદલવામાં આવેલ બધું જ પાછું ફાઇલ એક્સપ્લોરર પર આવી જાય છે.

**શું અનઇન્સ્ટોલ કર્યા વિના rustyfiles ની ફાઇલો દૂર કર્યા પછી (એન્ટિવાયરસ, તૂટેલું અપડેટ) અન્ય એપ્સના Open/Save ડાયલોગ બોક્સ ક્રેશ કે બંધ થઈ રહ્યા છે?** rustyfiles ને ફરીથી શરૂ કરવાથી તે ઠીક થઈ જાય છે. જો તે હવે શરૂ થતું નથી, તો આ PowerShell કમાન્ડ તમામ એપ્સને Windows નું પોતાનું ડાયલોગ બોક્સ પાછું આપે છે:

```powershell
Remove-Item -Recurse "HKCU:\Software\Classes\CLSID\{DC1C5A9C-E88A-4dde-A5A1-60F82A20AEF7}", "HKCU:\Software\Classes\CLSID\{C0B4E2F3-BA21-4773-8DBA-335EC946EB8B}"
```

</details>

<details>
<summary><b>સોર્સ કોડમાંથી કમ્પાઇલ કરો</b></summary>

તમને [Rust](https://rustup.rs) 1.95 અથવા પછીના સંસ્કરણ અને «Desktop development with C++» વર્કલોડ સાથે Visual Studio Build Tools ની જરૂર છે (એક નિર્ભરતા, zstd, C કોડ કમ્પાઇલ કરે છે).

```powershell
git clone https://github.com/gelenmedya/rustyfiles
cd rustyfiles
.\scripts\install.ps1            # builds, then installs for your user
.\scripts\install.ps1 -Default   # also makes it the default file manager
.\scripts\install.ps1 -Uninstall
```

`cargo run --release -p rf-app --bin rustyfiles` તેને ઇન્સ્ટોલ કર્યા વિના શરૂ કરે છે. macOS એપ Windows વર્કસ્પેસની બહાર `macos/` અને `crates/rf-mac` માં સ્થિત છે.

</details>

**પ્રશ્નો અથવા વિચારો?** [Discord](https://discord.gg/K2banZ36zJ) પર નમસ્તે કહો, અથવા [rustyfiles.com](https://rustyfiles.com) ની મુલાકાત લો.

## અંદરની વાત (Under the hood)

<details>
<summary><b>કીબોર્ડ</b></summary>

| કી | ક્રિયા |
|---|---|
| <kbd>Ctrl</kbd>+<kbd>T</kbd> / <kbd>Ctrl</kbd>+<kbd>W</kbd> / <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>T</kbd> | નવી ટૅબ, ટૅબ બંધ કરો, બંધ કરેલી ટૅબ ફરીથી ખોલો |
| <kbd>Ctrl</kbd>+<kbd>L</kbd> અથવા <kbd>Alt</kbd>+<kbd>D</kbd> | એડ્રેસ બાર |
| <kbd>Ctrl</kbd>+<kbd>F</kbd> | શોધો (<kbd>Enter</kbd> સબફોલ્ડર્સમાં પણ શોધે છે) |
| <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>P</kbd> અથવા <kbd>F1</kbd> | કમાન્ડ પેલેટ |
| <kbd>Ctrl</kbd>+<kbd>P</kbd> / <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>A</kbd> | મુલાકાત લીધેલ ફોલ્ડર શોધો, ટૅબ શોધો |
| <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>1</kbd> … <kbd>5</kbd> | વિગતો, ગ્રિડ, કૉલમ્સ, કાર્ડ્સ, સૂચિ |
| <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>D</kbd>, <kbd>F6</kbd> | ડબલ પેનલ, પેનલ બદલો |
| <kbd>Shift</kbd>+<kbd>F5</kbd> / <kbd>Shift</kbd>+<kbd>F6</kbd> | બીજી પેનલમાં કૉપિ કરો, ખસેડો |
| <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>D</kbd> | ડુપ્લિકેટ |
| <kbd>Alt</kbd>+<kbd>P</kbd>, <kbd>Ctrl</kbd>+<kbd>B</kbd> | પ્રિવ્યૂ પેનલ, સાઇડબાર |
| <kbd>Space</kbd> | DirectLook |
| <kbd>F2</kbd> | નામ બદલો (અનેક આઇટમ્સ પસંદ કરેલી હોય ત્યારે એકસાથે નામ બદલવા) |
| <kbd>Ctrl</kbd>+<kbd>Z</kbd> / <kbd>Ctrl</kbd>+<kbd>Y</kbd> | અનડૂ, રીડૂ |
| <kbd>Ctrl</kbd>+<kbd>H</kbd> | છુપાયેલી આઇટમ્સ બતાવો |

દરેક શોર્ટકટને સેટિંગ્સ › ક્રિયાઓ માં બદલી શકાય છે: કોઈ કમાન્ડ પર ક્લિક કરો અને પછી નવી કી દબાવો.

</details>

<details>
<summary><b>પ્રોજેક્ટ માળખું</b></summary>

| Crate | તેમાં શું છે |
|---|---|
| `crates/rf-app` | Windows ઇન્ટરફેસ, અને તેના બે પ્રોગ્રામ્સ: `rustyfiles` અને `directlook` (`src/look/`) |
| `crates/rf-win` | Windows અને શેલ સાથે એકીકરણ, ફાઇલ કામગીરી એન્જિન |
| `crates/rf-core` | બંને પ્લેટફોર્મ દ્વારા વહેંચાયેલ મોડેલ: સ્થાનો, ઇતિહાસ, એન્ટ્રીઓ, ફોર્મેટ્સ |
| `crates/rf-archive` | કમ્પ્રેસ્ડ ફાઇલ કામગીરી: બ્રાઉઝ કરો, એક્સટ્રેક્ટ કરો, બનાવો, સંપાદિત કરો |
| `crates/rf-nearby` | Ferry, macOS એપ સાથે વહેંચાયેલ |
| `crates/rf-player` | DirectLook નો વીડિયો અને ઑડિયો પ્લેયર |
| `crates/rustdecoder` | અમારું પોતાનું વીડિયો એન્જિન, પ્રગતિ પર: MP4/MOV અને MKV/WebM; H.264, HEVC, VP9 અને AV1 ને D3D11 Video દ્વારા ગ્રાફિક્સ કાર્ડ પર ડિકોડ કરાયેલ, તેના પરીક્ષણોમાં ffmpeg / dav1d સાથે બિટ-દર-બિટ સમાન પરિણામો સાથે; CPU પર ProRes અને DNxHR; ઑડિયો અને A/V સિંક ([ડિઝાઇન](docs/design/rustdecoder.md)) |
| `macos/`, `crates/rf-mac` | macOS એપ (AppKit) અને Rust કોર સાથે તેનો બ્રિજ |

Windows ઇન્ટરફેસને [GPUI](https://gpui.rs) સાથે બનાવવામાં આવ્યું છે, જે Zed એડિટર પાછળનું ફ્રેમવર્ક છે. તેનું Windows સ્તર એક ફોર્ક છે જે GPU/CPU સ્વિચિંગ ઉમેરે છે:
[gelenmedya/gpui-pre-windows](https://github.com/gelenmedya/gpui-pre-windows).

</details>

<details>
<summary><b>એન્વાયર્નમેન્ટ વેરિયેબલ્સ</b></summary>

| વેરિયેબલ | અસર |
|---|---|
| `RUSTYFILES_RENDERER` = `gpu`, `cpu` અથવા `auto` | વિન્ડો ક્યાં દોરવી તે ફરજિયાત કરો |
| `RUSTYFILES_CONFIG_DIR` = ફોલ્ડર | રૂપરેખાંકનને અન્ય ફોલ્ડરમાં સાચવો (પોર્ટેબલ ઉપયોગ) |
| `RUSTYFILES_MULTI_INSTANCE=1` | એક જ સમયે અનેક નકલોની પરવાનગી આપો (પરીક્ષણ) |
| `RUSTYFILES_FRAME_LOG=1` | ફ્રેમ સમય રેકોર્ડ કરો |
| `RUSTYFILES_LOOK_TRACE=1` | stderr માં DirectLook સમય રેકોર્ડ કરો |
| `RUSTYFILES_MUTE=1` | DirectLook અવાજ વિના ચાલે છે (પરીક્ષણ) |

રૂપરેખાંકન `%APPDATA%\rustyfiles\settings.toml` માં સાચવવામાં આવે છે, અને DirectLook નું તેની બાજુમાં `directlook.toml` માં.

</details>

<details>
<summary><b>તે કેવી રીતે બનાવવામાં આવે છે</b></summary>

rustyfiles ને AI પ્રોગ્રામિંગ ટૂલ્સ સાથે લખવામાં આવ્યું છે, અને તે કોઈ રહસ્ય નથી. એક વ્યક્તિ નક્કી કરે છે કે શું બનાવવું અને તેણે કેવું વર્તન કરવું જોઈએ, વાસ્તવિક પીસી (બે મોનિટર, દૈનિક કાર્ય) પર દરેક ફેરફારનું પરીક્ષણ કરે છે અને જે ટકતું નથી તેને દૂર કરે છે. AI કોડનો મોટો હિસ્સો લખે છે; તે નક્કી કરતું નથી કે શું પ્રકાશિત કરવું.

જે તેને પ્રામાણિક રાખે છે:

- **પરીક્ષણો.** દરેક ફેરફાર અપલોડ કરતા પહેલા 4,000 થી વધુ સ્વચાલિત પરીક્ષણો ચલાવવામાં આવે છે.
- **માપન.** ઝડપના આંકડા એપમાં સામેલ પરીક્ષણ (સેટિંગ્સ › સ્પીડ ટેસ્ટ) માંથી આવે છે, જેથી કોઈપણ પોતાના કમ્પ્યુટર પર તેની તપાસ કરી શકે.
- **રિપોર્ટ્સ.** બગ્સ એવા લોકો તરફથી આવે છે જેઓ એપનો ઉપયોગ કરે છે. દરેક સમસ્યાનો જવાબ આપવામાં આવે છે, સુધારો જાહેરમાં કરવામાં આવે છે, અને તેને બંધ કરતા પહેલા રિપોર્ટ કરનારને તેનું પરીક્ષણ કરવા માટે કહેવામાં આવે છે.
- **કોડ.** વાંચવા અને ચકાસવા માટે બધું જ MIT લાઇસન્સ હેઠળ અહીં ઉપલબ્ધ છે.

Rust શા માટે: એક ફાઇલ મેનેજરને એક ફોલ્ડરમાં 100,000 ફાઇલો સાથે પણ ઝડપી રહેવું પડે છે અને ક્યારેય કોઈનો ડેટા ગુમાવવો જોઈએ નહીં. Rust ગાર્બેજ કલેક્ટર વિના ઝડપ આપે છે અને રિલીઝ થાય તે પહેલાં જ બગ્સના સમગ્ર પરિવારોને નકારી કાઢે છે. rustyfiles શરૂઆતથી લખાયેલી એક નવી એપ છે, એક્સપ્લોરરનું પુનઃલેખન નથી; તે એક્સપ્લોરરની સાથે ચાલે છે અને ડિસ્ક પર Windows ની કોઈપણ વસ્તુને બદલતી નથી.

</details>

## સ્થિતિ (Status)

rustyfiles નવું છે, અને તેના લેખક એક્સપ્લોરરને બદલે દરરોજ તેનો ઉપયોગ કરે છે. macOS એપ તે જ કોર પર એક પ્રારંભિક બીટા છે, અને Linux પછીથી આવશે. બગ રિપોર્ટ્સ અને પુલ રિક્વેસ્ટ્સ આવકાર્ય છે.

## અહીં પ્રદર્શિત (Featured on)

- [AlternativeTo](https://alternativeto.net/software/rustyfiles/about/), ફાઇલ એક્સપ્લોરરના વિકલ્પ તરીકે
- [Awesome GPUI](https://github.com/zed-industries/awesome-gpui#productivity), Productivity વિભાગમાં
- [Awesome Rust](https://github.com/rust-unofficial/awesome-rust#file-manager), ફાઇલ મેનેજર વિભાગમાં
- [Scoop](https://scoop.sh), તેના પોતાના બકેટમાંથી (જુઓ [ઇન્સ્ટોલેશન](#ઇન્સ્ટોલેશન-installation))

## પ્રાયોજકો (Sponsors)

rustyfiles મફત છે અને મફત જ રહેશે. આ લોકો [GitHub Sponsors](https://github.com/sponsors/gelenmedya) અને [Buy Me a Coffee](https://buymeacoffee.com/ozerguzel) પર તેના વિકાસને સમર્થન આપે છે. આભાર!

- [mul0095](https://github.com/mul0095)
- [nqt-mnm](https://github.com/nqt-mnm)

## આભાર (Acknowledgements)

rustyfiles અન્ય લોકોના કાર્ય પર આધારિત છે, અને તેણે રસ્તામાં ઘણા વિચારો ઉધાર લીધા છે.

[Files](https://github.com/files-community/Files) એ બતાવ્યું કે Windows માટે આધુનિક ફાઇલ મેનેજર કેવું હોઈ શકે છે. તેની સુવિધાઓનો સેટ અમારી ચેકલિસ્ટ હતી, તેના સેટિંગ્સ અને તેના લેઆઉટે અમારા સેટિંગ્સને આકાર આપ્યો, અને ડિફોલ્ટ ફાઇલ મેનેજર તરીકે એક્સપ્લોરરને બદલવાના તેના અભિગમે અમને માર્ગદર્શન આપ્યું. Files સમુદાયનો આભાર.

[GPUI](https://gpui.rs), [Zed](https://github.com/zed-industries/zed) એડિટરનું ઇન્ટરફેસ ફ્રેમવર્ક, GPU પર Windows માં rustyfiles ના દરેક પિક્સેલને દોરે છે અને આટલી ઝડપી વિન્ડો શક્ય બનાવે છે. તેને બનાવવા અને શેર કરવા બદલ Zed ટીમનો આભાર, અને અગાઉનાં સંસ્કરણોમાં અમે વાપરેલા ઘટકો માટે [Longbridge](https://github.com/longbridge) નો આભાર.

DirectLook macOS ના Quick Look અને Paddy Xu ના [QuickLook](https://github.com/QL-Win/QuickLook) ના વિચારને અનુસરે છે, જેઓ તેને સૌથી પહેલા Windows પર લાવ્યા હતા. rarchive એ Alexander Roshal ના UnRAR સોર્સ કોડમાંથી RAR ફોર્મેટ શીખ્યું.

[windows-rs](https://github.com/microsoft/windows-rs), [Velopack](https://velopack.io) (ઇન્સ્ટોલેશન અને અપડેટ્સ), [Lucide](https://lucide.dev) ના આઇકન્સ, [zip](https://github.com/zip-rs/zip2), [sevenz-rust2](https://github.com/hasenbanck/sevenz-rust), [tar](https://github.com/alexcrichton/tar-rs), [notify](https://github.com/notify-rs/notify) અને અન્ય ઘણા crates સાથે નિર્મિત. છબીઓમાં Atelier Triay ના [Bricolage Grotesque](https://github.com/ateliertriay/bricolage), [Instrument Sans](https://fonts.google.com/specimen/Instrument+Sans) અને [Doto](https://fonts.google.com/specimen/Doto) નો ઉપયોગ કરવામાં આવ્યો છે.

## લાઇસન્સ (License)

MIT, [LICENSE](LICENSE) જુઓ. GPUI ફોર્ક તેની પોતાની રિપોઝીટરીમાં Zed નું Apache-2.0 લાઇસન્સ જાળવી રાખે છે.