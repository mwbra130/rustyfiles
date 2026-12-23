<p align="center">
  <a href="README.md">English</a> ·
  <a href="README.zh-CN.md">简体中文</a> ·
  <a href="README.zh-TW.md">繁體中文</a> ·
  <a href="README.ja.md">日本語</a> ·
  <a href="README.de.md">Deutsch</a> ·
  <b>Español</b> ·
  <a href="README.fr.md">Français</a> ·
  <a href="README.ar.md">العربية</a> ·
  <a href="README.pt-BR.md">Português (Brasil)</a> ·
  <a href="README.ru.md">Русский</a> ·
  <a href="README.tr.md">Türkçe</a>
</p>

<p align="center"><sub>Esta es una traducción; la referencia es el <a href="README.md">README</a> en inglés.</sub></p>

<img alt="rustyfiles: un gestor de archivos para Windows y macOS que nunca se congela. Escrito en Rust. Dibujado como una ventana de rustyfiles sobre una carpeta de 100,000 archivos, abierta en 105 ms" src="docs/readme/cover.png" width="100%">

<p align="center">
  <b>Un gestor de archivos que nunca espera al disco.</b><br>
  Pestañas, doble panel, archivos que se abren como carpetas y una vista previa con <kbd>Space</kbd>.<br>
  Escrito desde cero en Rust, para Windows y ahora también para macOS.
</p>

<table align="center">
  <tr>
    <td align="center" width="25%"><h3>0.1 s</h3>para abrir una carpeta de 100,000 archivos<br><sub>Explorador de archivos: 1.15 s</sub></td>
    <td align="center" width="25%"><h3>17×</h3>más rápido copiando 10,000 archivos pequeños<br><sub>1.0 s, Explorador de archivos: 17 s</sub></td>
    <td align="center" width="25%"><h3>0.02 s</h3>para enviar 20,000 archivos a la Papelera de reciclaje<br><sub>El motor propio de Windows: 2.3 s</sub></td>
    <td align="center" width="25%"><h3>10×</h3>más rápido que el UnRAR oficial al leer RAR<br><sub>nuestro propio motor, rarchive</sub></td>
  </tr>
</table>

<p align="center">
  <a href="https://github.com/gelenmedya/rustyfiles/releases/latest"><img alt="Última versión" src="https://img.shields.io/github/v/release/gelenmedya/rustyfiles?label=download&labelColor=232326&color=ff6a1a"></a>
  <a href="https://github.com/gelenmedya/rustyfiles/releases"><img alt="Descargas" src="https://img.shields.io/endpoint?url=https%3A%2F%2Fraw.githubusercontent.com%2Fgelenmedya%2Frustyfiles%2Fbadges%2Fdownloads.json"></a>
  <img alt="Windows 11, x64 y ARM64" src="https://img.shields.io/badge/Windows_11-x64_%7C_ARM64-3d3d44?labelColor=232326">
  <img alt="macOS 26 en Apple silicon e Intel, beta" src="https://img.shields.io/badge/macOS_26-Apple_silicon_and_Intel_(beta)-3d3d44?labelColor=232326">
  <a href="https://github.com/gelenmedya/rustyfiles/releases/latest"><img alt="Cada versión se analiza en VirusTotal: los informes están enlazados al final de sus notas" src="https://img.shields.io/badge/VirusTotal-every_release_scanned-3d3d44?labelColor=232326"></a>
  <a href="LICENSE"><img alt="Licencia MIT" src="https://img.shields.io/badge/license-MIT-3d3d44?labelColor=232326"></a>
</p>

<p align="center">
  <a href="https://github.com/gelenmedya/rustyfiles/releases/latest/download/rustyfiles-win-Setup.exe"><img alt="Descargar para Windows" src="https://img.shields.io/badge/Download_for_Windows-FF6A1A?style=for-the-badge&logo=windows11&logoColor=white"></a>
  <a href="https://github.com/gelenmedya/rustyfiles/releases/latest/download/rustyfiles-mac.dmg"><img alt="Descargar para macOS (beta)" src="https://img.shields.io/badge/Download_for_macOS_(beta)-232326?style=for-the-badge&logo=apple&logoColor=white"></a>
  <a href="https://sourceforge.net/projects/rustyfiles/"><img alt="Download from SourceForge" src="https://img.shields.io/badge/SourceForge-232326?style=for-the-badge&logo=sourceforge&logoColor=white"></a>
  <br>
  <a href="https://rustyfiles.com"><img alt="Sitio web" src="https://img.shields.io/badge/rustyfiles.com-232326?style=flat-square&logo=googlechrome&logoColor=white"></a>
  <a href="https://discord.gg/rustyfiles"><img alt="Únete al Discord" src="https://img.shields.io/badge/Discord-5865F2?style=flat-square&logo=discord&logoColor=white"></a>
  <a href="https://github.com/sponsors/gelenmedya"><img alt="Patrocinar en GitHub" src="https://img.shields.io/badge/Sponsor-EA4AAA?style=flat-square&logo=githubsponsors&logoColor=white"></a>
  <a href="https://www.buymeacoffee.com/ozerguzel"><img alt="Invítame a un café" src="https://img.shields.io/badge/Buy_me_a_coffee-FFDD00?style=flat-square&logo=buymeacoffee&logoColor=black"></a>
  <br>
  <sub>Lo desarrolla una sola persona. Si rustyfiles se vuelve tu gestor de archivos de cada día, cualquier apoyo ayuda.</sub>
</p>

> [!WARNING]
> **Microsoft Defender y otros antivirus pueden marcar la descarga como troyano (por ejemplo "Trojan:Win32/Wacatac.B!ml"). Es un falso
> positivo.** Es una estimación por aprendizaje automático sobre el pequeño lanzador que el instalador (Velopack) coloca junto a la
> aplicación. Desde la 1.1.6 ese lanzador es uno propio, compilado desde este repositorio (`crates/rf-launcher`), en el instalador, en el zip portátil y
> en cada copia actualizada. Seguimos esperando un certificado de firma de código de SignPath Foundation para firmar cada versión. Los archivos se han notificado a
> Microsoft. Detalles y novedades en [#1200](https://github.com/gelenmedya/rustyfiles/issues/1200). Si Defender o tu navegador eliminan la descarga, prueba el [espejo en SourceForge](https://sourceforge.net/projects/rustyfiles/): varias personas cuentan que la misma versión se descarga allí sin el aviso.

> [!IMPORTANT]
> **Obtén rustyfiles solo desde las [Releases](https://github.com/gelenmedya/rustyfiles/releases) de este repositorio, desde
> [rustyfiles.com](https://rustyfiles.com) (que enlaza aquí), desde su [bucket de Scoop](https://github.com/gelenmedya/scoop-rustyfiles) o desde su [réplica en SourceForge](https://sourceforge.net/projects/rustyfiles/).**
> Las copias instaladas se actualizan solas desde Releases. Sitios como rustyfiles.org y las copias de este repositorio en otras cuentas
> no son míos, y la descarga que ofrecía rustyfiles.org no era nuestro archivo. Nadie de rustyfiles te pedirá que pegues un comando en
> PowerShell ni en el cuadro Ejecutar para instalarlo o arreglarlo: un comentario o mensaje que lo haga es malware. GitHub muestra el SHA-256
> de cada archivo de la versión junto a él, y las notas de cada versión terminan con sus análisis de VirusTotal.

<p align="center">
  <a href="https://trendshift.io/repositories/346358?utm_source=trendshift-badge&amp;utm_medium=badge&amp;utm_campaign=badge-trendshift-346358"><img alt="rustyfiles on Trendshift: repository of the day" src="https://trendshift.io/api/badge/trendshift/repositories/346358/daily" width="250" height="55"></a>
  <a href="https://trendshift.io/repositories/346358?utm_source=trendshift-badge&amp;utm_medium=badge&amp;utm_campaign=badge-trendshift-346358"><img alt="rustyfiles on Trendshift: Rust repository of the day" src="https://trendshift.io/api/badge/trendshift/repositories/346358/daily?language=Rust" width="250" height="55"></a>
</p>

<table>
  <tr>
    <td width="33%" valign="top">
      <b>Nunca espera al disco</b><br>
      El listado, los iconos, las miniaturas, el menú contextual y cada copia se ejecutan fuera del hilo de la ventana.
      Un recurso compartido de red lento o una carpeta de 100,000 archivos no pueden congelarla.
    </td>
    <td width="33%" valign="top">
      <b>El trabajo del Explorador, hecho más rápido</b><br>
      Pestañas, doble panel, archivos comprimidos como carpetas, un índice de nombres para búsquedas instantáneas, renombrado masivo, deshacer,
      y su propio motor de copia: 17 veces más rápido con archivos pequeños.
    </td>
    <td width="33%" valign="top">
      <b>Gratuito y tuyo</b><br>
      Sin cuenta, sin anuncios, sin enviar nada a ningún sitio. Licencia MIT, y cada línea está aquí para leerla.
      Las actualizaciones se instalan en silencio en segundo plano.
    </td>
  </tr>
</table>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/readme/projects-dark.png">
  <img alt="rustyfiles mostrando una carpeta Proyectos en vista de detalles, con pestañas, una barra de ruta y carpetas fijadas en la barra lateral; la ventana es de cristal sobre el fondo de pantalla del escritorio" src="docs/readme/projects-light.png" width="100%">
</picture>

<sub>Windows, con el fondo HyperGlass, solo GPU (Configuración › Apariencia). El predeterminado es Mica, como en el Explorador.</sub>

## Velocidad

<img alt="Abrir carpetas: rustyfiles frente al Explorador de archivos, Files, Arke y Sigma" src="docs/readme/compare-speed.png" width="100%">

Una carpeta de 100,000 archivos se abre en 101 ms mientras rustyfiles se ejecuta en segundo plano (Configuración › Avanzado), y en 237 ms
desde un inicio en frío de la app; el Explorador de archivos tarda 1.15 s. rustyfiles fue el más rápido de todos los gestores de archivos que medimos, incluido Arke, en cada carpeta, tanto desde un inicio en frío como ejecutándose en segundo plano. Las cifras provienen de la prueba de velocidad integrada en la app, Configuración › Prueba de velocidad, para que puedas comprobarlas en tu propio PC.

<details>
<summary><b>Cada medición y cómo se tomó</b></summary>

#### Abrir una carpeta

Tiempo desde que se inicia la app hasta que la lista de la carpeta deja de moverse, en una ventana nueva. Mediana de tres ejecuciones tras un calentamiento; la carpeta y los programas ya están en la caché de archivos de Windows en todas las apps. «En segundo plano»: el proceso de la app ya estaba en ejecución, como lo mantienen por defecto rustyfiles, Arke y Files (rustyfiles: Configuración › Avanzado › Seguir ejecutándose en segundo plano al cerrar la ventana). «Desde cero»: no había ningún proceso de la app en ejecución.

| Carpeta | rustyfiles, en segundo plano | rustyfiles, desde cero | Explorador de archivos | [Files](https://files.community) (en segundo plano) | [Arke](https://github.com/Koimsurai/Arke), en segundo plano | Arke, desde cero | [Explorer++](https://explorerplusplus.com) | [Double Commander](https://doublecmd.sourceforge.io) |
|---|--:|--:|--:|--:|--:|--:|--:|--:|
| Carpeta vacía | **52 ms** | 180 ms | 972 ms | 700 ms | 74 ms | 291 ms | 494 ms | 544 ms |
| 1,000 archivos | **52 ms** | 195 ms | 1,147 ms | 1,489 ms | 78 ms | 300 ms | 824 ms | 590 ms |
| 10,000 archivos | **55 ms** | 216 ms | 1,088 ms | 1,707 ms | 84 ms | 313 ms | 1,986 ms | 589 ms |
| 100,000 archivos | **101 ms** | 237 ms | 1,148 ms | 3,962 ms | 111 ms | 362 ms | 14,913 ms | 1,395 ms |
| 2,000 imágenes | **49 ms** | 191 ms | 1,152 ms | 1,401 ms | 51 ms | 302 ms | 839 ms | 548 ms |
| Memoria tras listar 100,000 archivos | 52 MB | 63 MB | 87 MB | 278 MB | 73 MB | 66 MB | 226 MB | 140 MB |

[Sigma File Manager](https://github.com/aleksey-hoffman/sigma-file-manager) se inicia en 346 ms; no se le puede indicar qué carpeta abrir, así que no tiene una fila propia. Medido en un equipo (Ryzen 7 9800X3D, 32 GB, SSD NVMe, Windows 11): rustyfiles 1.1.5, Files 4.3 y Arke 0.12 el 2026-12-08; el Explorador de archivos (excepto la carpeta vacía), Explorer++ y Double Commander el 2026-12-02. La memoria es el conjunto de trabajo privado del proceso propio de la ventana (la cifra del Administrador de tareas); en las apps con varios procesos cuenta solo ese.

#### Una carpeta de 100,000 archivos que no deja de cambiar

La carpeta abierta, un archivo seleccionado y unos 1,000 archivos renombrados por segundo en segundo plano
durante 5 segundos:

| | |
|---|--:|
| Desde el inicio hasta una carpeta listada (100,001 archivos) | 315 ms |
| La lista sigue los cambios | cada ~750 ms |
| Releer la carpeta (hilo en segundo plano) | ~70 ms |
| Trabajo en el hilo de la interfaz por actualización | 7–8 ms |
| Selección y cursor | se mantienen en el archivo seleccionado |

Tiempos de fotograma mientras esa misma carpeta se desplaza hacia abajo y de vuelta arriba durante 7.7 s, con la selección
(y por tanto el panel de vista previa) moviéndose cada medio segundo, unos 680 archivos renombrados por segundo en segundo plano,
en una pantalla de 200 Hz:

| | mediana | p95 | p99 | peor |
|---|--:|--:|--:|--:|
| Coste por fotograma en el hilo de la interfaz | 2.1 ms | 4.6 ms | 7.9 ms | 16.8 ms |
| Tiempo entre fotogramas | 3.3 ms | 5.3 ms | 9.9 ms | 17.3 ms |

2,182 fotogramas en 7.7 s; un hueco más largo que un fotograma a 60 Hz. Mídelo tú mismo con
`RUSTYFILES_TRACE_LIVE=1` y `RUST_LOG=warn,rf_app=info`, y registra los fotogramas con
`GPUI_FRAME_LOG=frames.tsv`.

#### Nueva pestaña en una ventana abierta

| Carpeta | Tiempo hasta una lista estable |
|---|--:|
| 1,000 archivos | ~48 ms |
| 10,000 archivos | ~46 ms |
| 100,000 archivos | ~129 ms |

Cada pestaña adicional cuesta unos 3 MB de memoria (1 pestaña: ~32 MB, 25 pestañas: ~103 MB).

#### Buscar por nombre de archivo

rustyfiles mantiene un índice de nombres de las unidades locales y responde a las búsquedas desde él. Búsqueda de
«rapor» en todas las subcarpetas de una carpeta de usuario con 3.6 millones de archivos y carpetas, medida hasta que
los resultados en pantalla dejaron de cambiar:

| | Tiempo |
|---|--:|
| rustyfiles 0.4 | **0.38 s** |
| Explorador de archivos | 1.8 s (su más rápido de 4 ejecuciones; las demás tardaron 11–32 s) |

El índice guarda cada nombre distinto una sola vez: una unidad con 4.8 millones de entradas pero 490 mil nombres distintos
ocupa 61 MB. Un vigilante de carpetas lo mantiene al día mientras rustyfiles está abierto; entre ejecuciones, el diario de cambios
de NTFS (leído sin derechos de administrador) indica qué carpetas cambiaron, así que un inicio solo las vuelve a listar: 0.2 s para C: aquí,
donde un recorrido tarda 30 s. Quedan fuera los datos de aplicaciones, las cachés, `node_modules` y `.git`; una búsqueda
iniciada dentro de uno de ellos recorre el disco:

| `*.dll` en `C:\Windows` (342,492 elementos, 116,851 carpetas, con caché cargada) | Tiempo |
|---|--:|
| rustyfiles | **7.8 s** |
| `dir /s /b` | 53 s |
| PowerShell `Get-ChildItem -Recurse` | 105 s |

Busca en seis hilos de prioridad baja, así que el resto del equipo sigue respondiendo, y no sigue los puntos de unión
(junctions), por eso encuentra 454 duplicados menos.

#### Vista previa con Space (DirectLook)

| Archivo | Contenido listo, desde la pulsación de tecla |
|---|--:|
| JPEG, 3840 × 2160 | 24–86 ms |
| Código fuente, con resaltado de sintaxis | 23–44 ms |
| Archivo 7z (contenido listado) | 19–31 ms |
| MP3 (etiquetas, letras) | 27–32 ms |
| Vídeo H.264, 1080p | primer fotograma en 146–185 ms |

#### Archivos comprimidos

Lectura de RAR con [rarchive](https://github.com/gelenmedya/rarchive), nuestro propio motor, frente al UnRAR oficial
(decodificar y comprobar cada CRC, archivos en la caché del sistema):

| Archivo | UnRAR | rarchive |
|---|--:|--:|
| 1.3 GB, diccionario de 32 MB, 195 archivos | 2.79 s | **0.28 s** (10×) |
| 400 MB sólido | 0.95 s | **0.21 s** (4.5×) |
| 400 MB, 520 archivos | 1.03 s | **0.063 s** (16×) |

#### Copiar

<img alt="Copiar: rustyfiles frente al Explorador de archivos, robocopy, FastCopy y TeraCopy" src="docs/readme/copy-speed.png" width="100%">

De un SSD NVMe a otro (C: a E:), cada herramienta hasta que indica que ha terminado, mediana de tres ejecuciones:

|  | rustyfiles | Explorador de archivos / Files (motor de Windows) | robocopy /MT:16 | FastCopy 5.12 | TeraCopy |
|---|--:|--:|--:|--:|--:|
| 10,000 archivos pequeños (40 MB) | **1.0 s** | 17.0 s | **1.0 s** | 5.1 s | 5.3 s |
| 150 fotos y clips (3.3 GB) | **0.70 s** | 1.32 s | 0.82 s | 0.98 s | 3.02 s |
| Un archivo de 4.3 GB | 1.53 s | 1.92 s | 1.66 s | **1.35 s** | 3.41 s |
| 10,000 archivos pequeños a un SSD sin DRAM (exFAT) | 3.9 s | 44.9 s | **2.0 s** | 32.5 s | 17.4 s |

En un disco giratorio (también en una caja USB), rustyfiles copia un archivo a la vez, igual que el Explorador de archivos.

#### Eliminar y extraer

|  | rustyfiles | Motor de Windows (Explorador de archivos) |
|---|--:|--:|
| 20,000 archivos (2.48 GB) a la Papelera de reciclaje | **0.02 s** | 2.3 s |
| Extraer un ZIP de 10,000 archivos | **3.2 s** | 26.2 s |

La carrera de la Papelera de reciclaje es [la propia de Arke](https://github.com/Koimsurai/Arke/blob/main/docs/benchmarks.md): 20 carpetas de 1,000 archivos,
medida desde la tecla Suprimir hasta que la carpeta desaparece. Arke 0.12 tardó 22 ms con los mismos archivos (mediana de tres; rustyfiles, 19 ms).

El motor de copia gestiona los conflictos de nombre por sí mismo (reemplazar, omitir o conservar ambos), pausa y reanuda, puede verificar cada copia byte a byte y puede limitar su velocidad. El script de prueba de copia es `crates/rf-win/examples/copybench.rs`.

Todas las cifras: un equipo (Ryzen 7 9800X3D, 32 GB, SSD NVMe, Windows 11), noviembre y diciembre de 2026.

</details>

## Qué hace

- **Navegación.** Pestañas que puedes arrastrar fuera a una ventana nueva, sesiones guardadas, doble panel, vistas de detalles, cuadrícula, lista, columnas y Fotos, agrupación, panel de vista previa, etiquetas de color, el Shelf, recursos compartidos de red, FTP y SFTP.
- **Archivos.** Deshacer y rehacer, renombrado masivo, tamaños de carpeta bajo demanda, uso de disco con un mapa de árbol, el menú contextual completo del Explorador, y arrastrar y soltar con cualquier otra app.
- **Archivos comprimidos.** ZIP, 7z, RAR, tar e ISO se abren como carpetas; ZIP, 7z y tar se pueden editar por dentro.
- **Convertir.** Clic derecho › Convertir pasa imágenes, sonido, vídeo, documentos, tablas y archivos comprimidos a otros formatos.
- **Búsqueda.** Un índice de nombres de tus unidades, y búsqueda rápida (<kbd>Alt</kbd>+<kbd>Space</kbd>) para apps, archivos, marcadores y las configuraciones de Windows.
- **Windows.** Opcionalmente, el gestor de archivos predeterminado, incluidos <kbd>Win</kbd>+<kbd>E</kbd> y los cuadros Abrir y Guardar de otras apps. Experimental: el Dock, Inicio y el escritorio, incluso en lugar del Explorador.
- **49 idiomas**, siguiendo el del sistema.

<details>
<summary><b>Todas las funciones en detalle</b></summary>

**Navegación.** Pestañas que puedes arrastrar para reordenarlas o sacarlas a una ventana nueva; una pestaña se puede fijar y darle un nombre. Guarda las pestañas de una ventana,
incluidos los paneles divididos, como una sesión con nombre y ábrela de nuevo más tarde. Una pestaña nueva abre Inicio o la carpeta
en la que estás (Configuración › General). Doble panel. Vistas de detalles, cuadrícula, lista y columnas (la lista puede llenarse columna a columna, como en el Explorador), una vista Fotos que coloca las imágenes con sus propias proporciones (<kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>6</kbd>), elementos compactos como la vista compacta del Explorador, agrupación, panel de vista previa, búsqueda, etiquetas de color, el Shelf, bibliotecas, recursos compartidos de red, FTP y SFTP (las carpetas de un servidor se abren en una pestaña). Detalles se puede ordenar por varias columnas: <kbd>Shift</kbd>+clic en un segundo encabezado. Las miniaturas se guardan en disco, así que una carpeta se abre más rápido la segunda vez (Configuración › Archivos). Una columna de estado de Git.
Tamaños de carpeta bajo demanda: haz clic en «Calcular tamaño»; se recuerdan al reiniciar y pueden mostrar el tamaño en disco.
«Mostrar uso de disco» en una carpeta o unidad enumera lo que ocupa más espacio, del mayor al menor, junto a un mapa de árbol en el que puedes hacer clic para navegar, y busca archivos con el mismo contenido para que las copias sobrantes vayan a la Papelera, dejando una de cada. Las carpetas virtuales como Bibliotecas y Galería se abren en rustyfiles, y los
dispositivos que Windows lista en Este equipo (teléfonos por USB o Phone Link) aparecen en Dispositivos en la página de Inicio.
Las carpetas en la nube que Windows conoce (OneDrive, Proton Drive, Dropbox, MEGA y otras) están en la barra lateral.

**Archivos.** Deshacer y rehacer para renombrar, copiar, mover, eliminar a la Papelera de reciclaje y aplanar carpetas.
Renombrado masivo. Duplicar, copiar o mover al otro panel, y pegar texto copiado o una imagen como archivo nuevo. El menú
contextual completo del Explorador con Enviar a, arrastrar y soltar con el Explorador, el escritorio, los navegadores y Outlook,
y destinos para soltar en pestañas, carpetas fijadas, carpetas y programas. Envía archivos a tus otros equipos con [Ferry](#ferry)
y descarga con [HyperDownload](#hyperdownload).

**Archivos comprimidos.** ZIP, 7z, RAR, la familia tar e ISO se abren como carpetas, incluidos los ZIP, 7z y RAR protegidos
con contraseña. Añadir, eliminar y renombrar dentro de ZIP, 7z y tar. Crear ZIP, 7z y tar.zst en todos los núcleos. La lectura
la hace [rarchive](https://github.com/gelenmedya/rarchive), nuestro propio motor en Rust puro (también
[en crates.io](https://crates.io/crates/rarchive)): descomprime un archivo WinRAR de 1.3 GB diez veces más rápido que UnRAR.

**Convertir.** Clic derecho › Convertir escribe imágenes (JPEG, PNG, WebP, AVIF, GIF, ICO, JPEG XL, SVG y RAW de cámara como origen), sonido (MP3, AAC, FLAC, WAV, AIFF, OGG, Opus como origen), vídeo (MP4, solo sonido, un GIF animado, un fotograma como imagen), documentos (Markdown, HTML y texto a PDF y DOCX, imágenes en un solo PDF, páginas de PDF a imágenes), tablas (CSV, TSV, XLSX, ODS, JSON, HTML, Markdown) y archivos comprimidos (a ZIP, 7z o tar.zst) en otros formatos, junto a los originales. El código es nuestro; para AAC y vídeo usa los codificadores de Windows. Un clic central en un archivo abre un anillo con los formatos en que puede convertirse; <kbd>Shift</kbd>+clic pregunta las opciones del formato (calidad, tasa de bits y demás) y puede guardarlas como predeterminadas. `rustyfiles convert <archivos> --to <formato>` hace lo mismo desde un terminal.

**Windows.** Opcionalmente, el gestor de archivos predeterminado: las carpetas, <kbd>Win</kbd>+<kbd>E</kbd>, Este equipo y la
Papelera de reciclaje se abren en rustyfiles. Opcionalmente, los cuadros Abrir, Guardar y Seleccionar carpeta de otras apps
también se abren en rustyfiles (Configuración › Avanzado), y un botón de fijar allí guarda una carpeta de inicio para cada app.
Las imágenes y vídeos abiertos en Fotos u otra app de la Tienda llegan con su carpeta, así que sus botones Anterior y Siguiente
funcionan. Las rutas `/select,` y `shell:` del Explorador funcionan. Mica, el modo oscuro y el color de énfasis del sistema.
Cuando un juego o un render satura la GPU, el dibujo pasa a la CPU y vuelve sin parpadeos. Configuración tiene doce categorías, y la Configuración rápida en Inicio enumera lo que más saca de rustyfiles, a un clic de distancia. Los lectores de pantalla leen la lista de archivos, las pestañas, la barra lateral, la barra de herramientas y la ventana Abrir y Guardar.

**Comandos en la barra de direcciones.** Igual que en el Explorador: pulsa <kbd>Ctrl</kbd>+<kbd>L</kbd>, escribe `cmd`,
`powershell`, `wt` o `code .` y pulsa <kbd>Enter</kbd>. El texto se interpreta primero como un lugar (una ruta, una unidad,
`%VAR%`, `shell:`); una carpeta o archivo con ese nombre en la carpeta abierta siempre tiene prioridad. Solo cuando no existe
tal lugar, la primera palabra se busca como programa, igual que en el cuadro Ejecutar, y se inicia en la carpeta abierta.
No se inicia nada desde una autocompletación, y no se piden derechos de administrador. Un interruptor en Configuración › Archivos
y carpetas › Comportamiento lo desactiva.

**Organización.** Reglas para una carpeta: condiciones sobre el nombre, la extensión, el tipo, el tamaño y la antigüedad, y una
acción (mover, mover a una carpeta creada a partir de una plantilla, renombrar o la Papelera de reciclaje). Una ejecución manual
muestra cada paso en una vista previa y no mueve nada antes de Aplicar, y una ejecución se puede deshacer. No se elimina nada
de forma definitiva y no se sobrescribe nada. Las reglas que se ejecutan solas están desactivadas por defecto.

**Búsqueda.** La búsqueda rápida (<kbd>Alt</kbd>+<kbd>Space</kbd>) encuentra apps, archivos y carpetas, marcadores del navegador
y las páginas de configuración de Windows. Lo que abres con frecuencia aparece primero, y lo que elegiste antes para las mismas
letras es la primera fila.

**Idiomas.** Son 49, siguiendo el idioma de visualización del sistema (o elige uno en Configuración › General). La interfaz
está escrita en turco e inglés; los demás idiomas partieron de la redacción de la comunidad de Files y se traducen
a máquina a partir de ahí. Los nombres y textos de derecha a izquierda se leen de derecha a izquierda (gracias a @ialhabbal);
la interfaz en sí todavía no se refleja. Las correcciones son bienvenidas: cada idioma es un archivo JSON en
`crates/rf-app/locales/`.

</details>

<img alt="rustyfiles mostrando una carpeta con los fondos de escritorio de Windows en vista de cuadrícula, uno de ellos seleccionado y mostrado en el panel de vista previa de la derecha, sobre el fondo HyperGlass" src="docs/readme/grid.png" width="100%">

## DirectLook

Selecciona un archivo y pulsa <kbd>Space</kbd>: vídeo y audio con su propio reproductor, imágenes, texto y código, el contenido
de los archivos comprimidos, y una tarjeta de detalles para todo lo demás. Las teclas de flecha recorren la carpeta mientras sigue abierta; selecciona dos archivos y pulsa <kbd>Space</kbd> para compararlos. El texto se puede seleccionar y copiar. Se ejecuta como programa propio, así que un vídeo pesado nunca carga el gestor de archivos, y si lo activas
también funciona en el Explorador y en el escritorio (Configuración › DirectLook).

## Ferry

Envía archivos y carpetas a rustyfiles en tus otros equipos de la misma red, igual que AirDrop:
clic derecho › **Enviar con Ferry**. Desactivado hasta que lo actives en Configuración › Ferry.

<img alt="Configuración › Ferry con dos dispositivos cercanos, un PC con Windows emparejado con su velocidad medida y un MacBook con una velocidad estimada; una notificación de Windows pregunta si aceptar archivos del MacBook, y la barra de estado muestra una transferencia al 61 por ciento" src="docs/readme/ferry.png" width="100%">

<sub>Un dibujo de Configuración › Ferry con dispositivos inventados, con las palabras y la disposición de la propia app.</sub>

<details>
<summary><b>Cómo funciona Ferry</b></summary>

- Cifrado de extremo a extremo (QUIC con TLS 1.3), directamente de dispositivo a dispositivo: sin servidor, sin cuenta,
  nada sale de tu red.
- Empareja tus dispositivos como emparejas Bluetooth: ambos muestran el mismo código de seis dígitos. Los archivos de un
  dispositivo emparejado pueden llegar sin preguntar; cualquier otra cosa se pregunta primero, en una notificación.
- Tú eliges quién puede ver tu equipo: nadie, tus dispositivos emparejados (la opción predeterminada), o todos durante
  diez minutos. Mientras Configuración › Ferry está abierta, todos pueden verlo, para que un dispositivo nuevo pueda encontrarlo.
- Una transferencia interrumpida continúa desde donde se detuvo, y cada archivo se comprueba antes de tomar su nombre.
  Los archivos recibidos se marcan como descargados, así que SmartScreen pregunta antes de que se ejecute un programa entre ellos.
- Cada dispositivo muestra una velocidad estimada, y **Probar velocidad** la mide en ambos sentidos en unos pocos segundos.
- La app de macOS habla el mismo protocolo, descrito en [docs/nearby-protocol.md](docs/nearby-protocol.md).
  El Firewall de Windows puede preguntar por Ferry: permítelo para redes privadas.

</details>

## HyperDownload

El gestor de descargas propio de rustyfiles, un complemento: Configuración › Complementos › HyperDownload › **Instalar**. Un archivo
por muchas conexiones a la vez, pausado y reanudado donde se detuvo, torrents y enlaces magnet, una página de Descargas, y
vídeos que se reproducen en DirectLook antes de terminar de descargarse. Es un programa aparte ([código fuente](https://github.com/gelenmedya/hyperdownload), MIT),
que se descarga solo cuando haces clic en Instalar, se comprueba primero con su SHA-256 y se puede quitar en cualquier momento.

## Complementos

Configuración › Complementos tiene dos más, que se instalan igual y hacemos nosotros (MIT): **HyperTask**, un administrador de tareas cuya ventana nunca se cuelga ([código fuente](https://github.com/gelenmedya/hypertask)), que el Dock puede abrir en lugar del Administrador de tareas de Windows, e **inalterm**, un terminal con GPU para Windows (experimental, [código fuente](https://github.com/gelenmedya/inalterm)). La página es una tienda: una lista cuyas filas se abren para ver los detalles, cada complemento marcado como rustyfiles o Comunidad, con una parte de Temas que instala un tema de colores y lo aplica.

## En Windows: HyperGlass (solo GPU), y el Dock y el escritorio experimentales

Desactivado por defecto y en fase temprana: construido y probado en un equipo con dos monitores. Espera asperezas y, por favor,
cuéntanos lo que encuentres. En tres de las cuatro formas de ejecutar rustyfiles (Configuración › General › Cómo se ejecuta rustyfiles) el Explorador sigue ejecutándose por debajo y no se elimina ni se reemplaza nada de Windows en el disco. La cuarta, rustyfiles como shell de Windows, no inicia el Explorador al iniciar sesión; un pequeño guardián devuelve el Explorador si algo sale mal, y al desinstalar todo vuelve a su sitio.

<img alt="Un escritorio con el Dock de rustyfiles abajo (tres islas: Inicio y búsqueda, las apps fijadas y en ejecución, la bandeja y el reloj), el panel Inicio del Dock abierto a la izquierda con apps fijadas y archivos recientes, HyperSearch en el centro con las apps encontradas para adobe, y el centro de control a la derecha con Wi-Fi, Bluetooth, Ethernet, la canción que suena, volumen y brillo" src="docs/readme/shell.png" width="100%">

<sub>Inicio, HyperSearch y el centro de control, juntos a partir de tres capturas del mismo escritorio (no se abren todos a la vez).</sub>

<details>
<summary><b>Qué hace cada parte</b></summary>

- **HyperGlass** (Configuración › Apariencia) es un quinto fondo: el fondo de la ventana es cristal que dobla y esmerila
  lo que hay detrás.
- **El Dock** (Configuración › Dock, un solo interruptor) coloca tres islas de cristal en la parte inferior de cada monitor
  en lugar de la barra de tareas de Windows: un panel Inicio y búsqueda propios, las apps en ejecución y fijadas con vistas
  previas de ventanas, los iconos de la bandeja, un centro de control y un panel de notificaciones. Mientras está activo, pulsar
  la tecla de Windows abre el Inicio del Dock, y <kbd>Alt</kbd>+<kbd>Tab</kbd> abre su selector. Desactiva el Dock y vuelven los
  de Windows.
- **El escritorio** dibujado por rustyfiles llega con el Dock: tu fondo de pantalla e iconos, con una opción para las esquinas redondeadas.
- **Estilo del Dock** (Configuración › Dock): islas separadas o una sola barra, y las apps pueden ir justo al lado de Inicio y la búsqueda.
- **HyperIsland** (Configuración › Dock › HyperIsland, desactivado por defecto): la isla central crece hacia arriba para mostrar lo que acaba de cambiar: el volumen, el brillo, la canción que ha empezado, unos auriculares, el cargador, el idioma del teclado, una unidad USB que se puede quitar con seguridad.
- **Como shell.** Sin el Explorador funcionan <kbd>Win</kbd>+<kbd>R</kbd>, <kbd>Win</kbd>+<kbd>I</kbd> y <kbd>Win</kbd>+<kbd>Space</kbd>, se abre la Configuración de Windows, y una captura de pantalla se hace con <kbd>Win</kbd>+<kbd>Shift</kbd>+<kbd>S</kbd>, el botón del centro de control o `rustyfiles --snip`; su aviso puede copiar el texto de la imagen, leído por el OCR del propio Windows.
- **HyperMouse** (desactivado por defecto): el movimiento del puntero se difumina y el puntero crece cuando agitas el ratón.
- **Brillo para cada monitor.** Windows solo tiene un control deslizante para la pantalla propia de un portátil; el centro de control
  del Dock tiene uno para cada monitor. Los monitores externos se configuran por DDC/CI, que casi todos los monitores de escritorio
  de los últimos quince años hablan por DisplayPort, HDMI y DVI. Si un monitor no tiene control deslizante, comprueba que DDC/CI
  esté activado en su propio menú; algunas bases, conmutadores KVM y adaptadores no lo transmiten.

</details>

## macOS (beta)

El mismo gestor de archivos, dibujado de forma nativa con AppKit y Liquid Glass sobre el mismo núcleo en Rust: pestañas,
doble panel, todas las vistas, Quick Look con <kbd>Space</kbd>, archivos comprimidos como carpetas, renombrado masivo, uso de disco,
el Shelf, etiquetas de color, estado de Git, Conectar al servidor, Ferry y los mismos 49 idiomas. El Dock, el escritorio,
HyperSearch y DirectLook siguen en Windows por ahora, y la versión para Mac de HyperDownload llegará en su propia versión.
Apple silicon e Intel, con macOS 26 (Tahoe). Se actualiza sola, igual que la app de Windows.

## Instalación

> **Descarga rustyfiles solo desde las Releases de este repositorio, [rustyfiles.com](https://rustyfiles.com), Scoop o [SourceForge](https://sourceforge.net/projects/rustyfiles/).** rustyfiles.org y otros sitios parecidos no son nuestros: rustyfiles.org distribuye una copia con un minero de criptomonedas oculto ([#1204](https://github.com/gelenmedya/rustyfiles/issues/1204)).

**Windows.** [Descargar rustyfiles-win-Setup.exe](https://github.com/gelenmedya/rustyfiles/releases/latest/download/rustyfiles-win-Setup.exe)
(unos 50 MB) y ábrelo. Si Windows dice «Windows protegió su PC», haz clic en **Más información** y luego en
**Ejecutar de todas formas**: el instalador todavía no tiene firma de código, y cada versión se analiza en
[VirusTotal](https://www.virustotal.com) (los informes están enlazados al final de sus notas de versión).
rustyfiles se abre solo y aparece en tu menú Inicio. No hace falta contraseña de administrador; las actualizaciones
se instalan en silencio en segundo plano.

**macOS (beta).** [Descargar rustyfiles-mac.dmg](https://github.com/gelenmedya/rustyfiles/releases/latest/download/rustyfiles-mac.dmg),
ábrelo y arrastra rustyfiles a Aplicaciones. Apple lo ha firmado y notarizado, así que se abre como cualquier otra app de Mac.

<details>
<summary><b>Scoop, portátil, ARM64, gestor de archivos predeterminado, desinstalación</b></summary>

**Con [Scoop](https://scoop.sh):**

```powershell
scoop bucket add rustyfiles https://github.com/gelenmedya/scoop-rustyfiles
scoop install rustyfiles/rustyfiles
```

**Portátil o ARM64:** un zip portátil y un instalador ARM64 (`rustyfiles-win-arm64-Setup.exe`) están
en la página de [Versiones](https://github.com/gelenmedya/rustyfiles/releases). Se recomienda Windows 11;
rustyfiles también funciona en Windows 10, donde se prueba menos y algunos efectos de Windows 11 (como Mica) se ven lisos.
Desde 1.3.2 hay paquetes experimentales para Linux (.deb, .rpm y AppImage, para x86-64 y ARM) en la misma página.

**Carpetas y <kbd>Win</kbd>+<kbd>E</kbd> en rustyfiles:** activa Configuración › Avanzado › Establecer como
gestor de archivos predeterminado. Puedes desactivarlo en cualquier momento.

**Desinstala** como cualquier app, desde Configuración de Windows › Aplicaciones. Todo lo que rustyfiles cambió vuelve al
Explorador de archivos.

**¿Fallan o se cierran los cuadros Abrir/Guardar de otras apps** después de que se eliminaran los archivos de rustyfiles sin
desinstalar (un antivirus, una actualización rota)? Volver a iniciar rustyfiles lo arregla. Si ya no se inicia, este comando de
PowerShell devuelve a todas las apps el cuadro de diálogo propio de Windows:

```powershell
Remove-Item -Recurse "HKCU:\Software\Classes\CLSID\{DC1C5A9C-E88A-4dde-A5A1-60F82A20AEF7}", "HKCU:\Software\Classes\CLSID\{C0B4E2F3-BA21-4773-8DBA-335EC946EB8B}"
```

</details>

<details>
<summary><b>Compilar desde el código fuente</b></summary>

Necesitas [Rust](https://rustup.rs) 1.95 o posterior y las Build Tools de Visual Studio con la
carga de trabajo «Desarrollo para el escritorio con C++» (una dependencia, zstd, compila código C).

```powershell
git clone https://github.com/gelenmedya/rustyfiles
cd rustyfiles
.\scripts\install.ps1            # builds, then installs for your user
.\scripts\install.ps1 -Default   # also makes it the default file manager
.\scripts\install.ps1 -Uninstall
```

`cargo run --release -p rf-app --bin rustyfiles` la inicia sin instalarla. La app de macOS vive en `macos/` y
`crates/rf-mac`, fuera del espacio de trabajo de Windows.

</details>

**¿Preguntas o ideas?** Pásate a saludar en [Discord](https://discord.gg/rustyfiles), o visita
[rustyfiles.com](https://rustyfiles.com).

## Por dentro

<details>
<summary><b>Teclado</b></summary>

| Teclas | Acción |
|---|---|
| <kbd>Ctrl</kbd>+<kbd>T</kbd> / <kbd>Ctrl</kbd>+<kbd>W</kbd> / <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>T</kbd> | Pestaña nueva, cerrar pestaña, reabrir pestaña cerrada |
| <kbd>Ctrl</kbd>+<kbd>L</kbd> o <kbd>Alt</kbd>+<kbd>D</kbd> | Barra de direcciones |
| <kbd>Ctrl</kbd>+<kbd>F</kbd> | Buscar (<kbd>Enter</kbd> busca también en las subcarpetas) |
| <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>P</kbd> o <kbd>F1</kbd> | Paleta de comandos |
| <kbd>Ctrl</kbd>+<kbd>P</kbd> / <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>A</kbd> | Buscar una carpeta visitada, buscar una pestaña |
| <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>1</kbd> … <kbd>6</kbd> | Detalles, cuadrícula, columnas, tarjetas, lista, Fotos |
| <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>D</kbd>, <kbd>F6</kbd> | Doble panel, cambiar de panel |
| <kbd>Shift</kbd>+<kbd>F5</kbd> / <kbd>Shift</kbd>+<kbd>F6</kbd> | Copiar, mover al otro panel |
| <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>D</kbd> | Duplicar |
| <kbd>Alt</kbd>+<kbd>P</kbd>, <kbd>Ctrl</kbd>+<kbd>B</kbd> | Panel de vista previa, barra lateral |
| <kbd>Space</kbd> | DirectLook |
| <kbd>F2</kbd> | Renombrar (renombrado masivo con varios elementos seleccionados) |
| <kbd>Ctrl</kbd>+<kbd>Z</kbd> / <kbd>Ctrl</kbd>+<kbd>Y</kbd> | Deshacer, rehacer |
| <kbd>Ctrl</kbd>+<kbd>H</kbd> | Mostrar elementos ocultos |

Cada atajo se puede cambiar en Configuración › Acciones: haz clic en un comando y luego pulsa las nuevas teclas.

</details>

<details>
<summary><b>Estructura del proyecto</b></summary>

| Crate | Qué contiene |
|---|---|
| `crates/rf-app` | La interfaz de Windows, y sus dos programas: `rustyfiles` y `directlook` (`src/look/`) |
| `crates/rf-win` | Integración con Windows y con el shell, el motor de operaciones de archivos |
| `crates/rf-core` | El modelo compartido por ambas plataformas: ubicaciones, historial, entradas, formatos |
| `crates/rf-archive` | Operaciones de archivos comprimidos: explorar, extraer, crear, editar |
| `crates/rf-nearby` | Ferry, compartido con la app de macOS |
| `crates/rf-convert` | El núcleo del conversor: qué se convierte en qué, y la escritura |
| `crates/rf-launcher` | El pequeño `rustyfiles.exe` que el instalador deja junto a la app |
| `crates/rf-linux` | El port a Linux, en curso |
| `crates/rf-player` | El reproductor de vídeo y audio de DirectLook |
| `crates/rustdecoder` | Nuestro propio motor de vídeo, en curso: MP4/MOV y MKV/WebM; H.264, HEVC, VP9 y AV1 decodificados en la tarjeta gráfica mediante D3D11 Video, con resultados idénticos bit a bit a ffmpeg / dav1d en sus pruebas; ProRes y DNxHR en la CPU; audio y sincronía A/V ([diseño](docs/design/rustdecoder.md)) |
| `macos/`, `crates/rf-mac` | La app de macOS (AppKit) y su puente con el núcleo en Rust |

La interfaz de Windows está construida con [GPUI](https://gpui.rs), el framework detrás del editor Zed. Su
capa de Windows es una bifurcación que añade el cambio GPU/CPU:
[gelenmedya/gpui-pre-windows](https://github.com/gelenmedya/gpui-pre-windows).

</details>

<details>
<summary><b>Variables de entorno</b></summary>

| Variable | Efecto |
|---|---|
| `RUSTYFILES_RENDERER` = `gpu`, `cpu` o `auto` | Forzar dónde se dibuja la ventana |
| `RUSTYFILES_CONFIG_DIR` = carpeta | Guardar la configuración en otra carpeta (uso portátil) |
| `RUSTYFILES_MULTI_INSTANCE=1` | Permitir varias copias a la vez (pruebas) |
| `RUSTYFILES_FRAME_LOG=1` | Registrar los tiempos de fotograma |
| `RUSTYFILES_LOOK_TRACE=1` | Registrar los tiempos de DirectLook en stderr |
| `RUSTYFILES_MUTE=1` | DirectLook reproduce sin sonido (pruebas) |

La configuración se guarda en `%APPDATA%\rustyfiles\settings.toml`, y la de DirectLook en `directlook.toml`,
junto a él.

</details>

<details>
<summary><b>Cómo se hace</b></summary>

rustyfiles está escrito con herramientas de programación con IA, y no es ningún secreto. Una persona decide qué se construye
y cómo debe comportarse, prueba cada cambio en un PC real (dos monitores, trabajo diario) y descarta lo que no se sostiene.
La IA escribe gran parte del código; no decide qué se publica.

Lo que mantiene esto honesto:

- **Pruebas.** Más de 4,000 pruebas automatizadas se ejecutan antes de subir cada cambio.
- **Mediciones.** Las cifras de velocidad provienen de una prueba integrada en la app (Configuración › Prueba de velocidad),
  así que cualquiera puede comprobarlas en su propio equipo.
- **Informes.** Los errores llegan de quienes usan la app. Cada incidencia recibe una respuesta, la corrección se hace
  en público, y a quien la reportó se le pide que la pruebe antes de cerrarla.
- **El código.** Todo está aquí bajo la licencia MIT, para leerlo y juzgarlo.

Por qué Rust: un gestor de archivos tiene que seguir siendo rápido con 100,000 archivos en una carpeta y nunca puede perder
los datos de nadie. Rust da velocidad sin recolector de basura y descarta familias enteras de fallos antes de publicarse.
rustyfiles es una app nueva escrita desde cero, no una reescritura del Explorador; funciona junto al Explorador
y no cambia nada de Windows en el disco.

</details>

## Estado

rustyfiles es joven, y su autor lo usa cada día en lugar del Explorador. La app de macOS es una primera beta sobre el mismo
núcleo, y un port a Linux crece en main. Los informes de errores y las pull requests son bienvenidos.

## En la prensa

- [Windows File Explorer feels boring after switching to this free, open-source file manager](https://www.howtogeek.com/windows-file-explorer-boring-switching-to-free-open-source-file-manager/), How-To Geek, diciembre de 2026
- [RustyFiles for Windows 11: File Explorer Alternative Adds Dual Panes, Fast Previews and Malware Warnings](https://windowsforum.com/news/rustyfiles-for-windows-11-file-explorer-alternative-adds-dual-panes-fast-previews-and-malware-warnings.456774/), WindowsForum, diciembre de 2026

## Publicado en

- [AlternativeTo](https://alternativeto.net/software/rustyfiles/about/), como alternativa al Explorador de archivos
- [Awesome GPUI](https://github.com/zed-industries/awesome-gpui#productivity), en la sección Productivity
- [Awesome Rust](https://github.com/rust-unofficial/awesome-rust#file-manager), en la sección de gestores de archivos
- [Scoop](https://scoop.sh), desde su propio bucket (ver [Instalación](#instalación))

## Colaboradores

Más de cien personas han enviado código a rustyfiles. Quienes más han aportado hasta ahora: [oakawol](https://github.com/oakawol), [denfry](https://github.com/denfry), [ElectroUndead](https://github.com/ElectroUndead), [pham-noah](https://github.com/pham-noah), [MSedgeMC](https://github.com/MSedgeMC), [NKrN2](https://github.com/NKrN2), [jokwa135](https://github.com/jokwa135), [ericplane](https://github.com/ericplane), [EgeKayseri](https://github.com/EgeKayseri), [RightFS](https://github.com/RightFS), [Ruchir317](https://github.com/Ruchir317), [JosueMeserom](https://github.com/JosueMeserom).

Encontraron y notificaron en privado problemas de seguridad, para que se corrigieran antes de que nadie más lo supiera: [Ruchir317](https://github.com/Ruchir317), [ericplane](https://github.com/ericplane), [nqt-mnm](https://github.com/nqt-mnm), [Liam-G](https://github.com/Liam-G), [AlvistCruise](https://github.com/AlvistCruise), [pmrochen](https://github.com/pmrochen).

Todos los que abrieron un issue, probaron una beta o ayudaron a alguien en Discord también forman parte. La lista completa está en [GitHub](https://github.com/gelenmedya/rustyfiles/graphs/contributors).

## Patrocinadores

rustyfiles es gratuito y lo seguirá siendo. Estas personas apoyan su desarrollo en [GitHub Sponsors](https://github.com/sponsors/gelenmedya) y [Buy Me a Coffee](https://buymeacoffee.com/ozerguzel). ¡Gracias!

- [mul0095](https://github.com/mul0095)
- [nqt-mnm](https://github.com/nqt-mnm)

## Agradecimientos

rustyfiles se apoya en el trabajo de otras personas, y tomó prestadas muchas ideas en el camino.

[Files](https://github.com/files-community/Files) mostró cómo puede ser un gestor de archivos moderno para Windows. Su
conjunto de funciones fue nuestra lista de verificación, su configuración y su disposición dieron forma a las nuestras, y su
enfoque para reemplazar al Explorador como gestor de archivos predeterminado guio el nuestro. Gracias a la comunidad de Files.

[GPUI](https://gpui.rs), el framework de interfaz del editor [Zed](https://github.com/zed-industries/zed), dibuja cada píxel
de rustyfiles en Windows en la GPU y hace posible una ventana tan rápida. Gracias al equipo de Zed por crearlo y compartirlo,
y a [Longbridge](https://github.com/longbridge) por los componentes que usamos en versiones anteriores.

DirectLook sigue la idea de Quick Look de macOS, y [QuickLook](https://github.com/QL-Win/QuickLook) de Paddy Xu, que lo llevó
primero a Windows. rarchive aprendió el formato RAR del código fuente de UnRAR de Alexander Roshal.

Construido con [windows-rs](https://github.com/microsoft/windows-rs), [Velopack](https://velopack.io)
(instalación y actualizaciones), los iconos de [Lucide](https://lucide.dev), [zip](https://github.com/zip-rs/zip2),
[sevenz-rust2](https://github.com/hasenbanck/sevenz-rust), [tar](https://github.com/alexcrichton/tar-rs),
[notify](https://github.com/notify-rs/notify) y muchos otros crates. Las imágenes usan
[Bricolage Grotesque](https://github.com/ateliertriay/bricolage) de Atelier Triay,
[Instrument Sans](https://fonts.google.com/specimen/Instrument+Sans) y
[Doto](https://fonts.google.com/specimen/Doto).

## Licencia

MIT, ver [LICENSE](LICENSE). El fork de GPUI conserva la licencia Apache-2.0 de Zed en su propio repositorio.
