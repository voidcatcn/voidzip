# VoidZip

[简体中文](../README.md) | [English](README.en.md) | [हिन्दी](README.hi.md) | **Español** | [العربية](README.ar.md) | [Français](README.fr.md) | [বাংলা](README.bn.md) | [Português (Brasil)](README.pt-BR.md) | [Русский](README.ru.md) | [اردو](README.ur.md)

VoidZip es una aplicación de compresión nativa creada con Rust y [Rune](https://github.com/anomalyco/rune). La interfaz, el motor de archivos y las tareas en segundo plano se ejecutan localmente; no se sube ningún archivo.

## Capacidades

| Formato | Examinar | Extraer | Crear | Backend |
| --- | --- | --- | --- | --- |
| ZIP | Sí | Sí | Sí | [`zip`](https://crates.io/crates/zip) |
| 7Z | Sí | Sí | Sí | [`sevenz-rust2`](https://crates.io/crates/sevenz-rust2) |
| RAR | Sí | Sí | No | [`unrar`](https://crates.io/crates/unrar) |
| VZ | Sí | Sí | Sí | Backend nativo VZ v2 (lee v1) |

RAR es de solo lectura porque `unrar` no ofrece API para crear archivos.

## Formato propio VZ v2

VZ es el contenedor propio de VoidZip. La especificación binaria completa está en [`docs/VZ_FORMAT.md`](VZ_FORMAT.md). El escritor actual genera VZ v2 y el lector mantiene compatibilidad con VZ v1.

- **Bloques multicódec:** con los bloques activados, los datos se dividen según `block_size_mib`. La selección automática usa **TOP4** por defecto (LZMA2, Brotli, LZMA, PPMd), con **TOP2** y **los 8 códecs** disponibles. Los candidatos se ejecutan en paralelo dentro del presupuesto de hilos y memoria y comparten el mejor tamaño actual; los codificadores en streaming se detienen al alcanzarlo o superarlo y LZMA2 multihilo recibe la misma señal de cancelación. Si nada reduce el tamaño, el bloque vuelve a Stored sin filtros.
- **Tabla de códecs de 3 bits:** cada bloque guarda un código de códec de 3 bits empaquetado LSB-first en `ceil(block_count * 3 / 8)` bytes. Los bloques Stored usan una bandera aparte y no consumen una ranura de códec.
- **Índice compacto VZ v2:** los registros usan varint. Los desplazamientos lógicos y almacenados de bloques se derivan de tamaños acumulados, los desplazamientos de entradas v2 se derivan del orden de archivos y las rutas usan prefijos respecto a la entrada anterior. El índice sin comprimir se comprime con Zstandard cuando resulta menor (niveles altos para índices pequeños) y registra el tipo de codificación y la longitud decodificada. Los registros v1 de 40 bytes y cabeceras de entrada de 32 bytes siguen siendo legibles.
- **Códec del archivo:** Zstd por defecto. También se registra en bloques de un solo códec y bloques Stored.
- **Tamaño de bloque automático:** la página Crear VZ incluye un botón Automático que ejecuta una búsqueda proxy paralela con LZMA2 sobre candidatos de 1/2/4/8/…/4096 MiB (nivel de cribado máximo 6, incluyendo la tabla real de 3 bits, registros e índice) y refina valores enteros de MiB cerca del óptimo inicial con un umbral de confianza del 0,1 %. La creación final usa el perfil elegido a pleno rendimiento.
- **Datos sólidos:** los archivos se ordenan primero por extensión y ruta (activado por defecto), se agrupan por `solid_data_size_mib` y, con bloques activos, se dividen según `block_size_mib`.
- **Control de recursos:** niveles de compresión 0-9, diccionario, hilos de CPU y presupuesto de memoria. Los trabajos de bloque y los candidatos comparten el mismo límite de concurrencia.
- **Parámetros por códec:** LZMA/LZMA2 admite `lc`/`lp`/`pb` y buscadores BT4/HC4 (BT4 activado por defecto); Zstd/Brotli permiten ajustar la ventana y PPMd el orden; DEFLATE sigue el nivel de compresión; LZ4 y Snappy usan perfiles rápidos integrados.
- **Filtros avanzados:** los bloques x86 prueban BCJ2 combinado y BCJ2 dividido en cuatro flujos (MAIN/CALL/JUMP/RC comprimidos por separado). Los bloques combinados v2 guardan `filtered_size`; las cargas v1 se recuperan con un límite de seguridad. ARM, ARM64, ARM Thumb, PowerPC, SPARC, IA-64 y RISC-V eligen su BCJ según ELF/PE/Mach-O; audio y vídeo prueban Delta. La cadena directa es Delta → BCJ/BCJ2 y se invierte al decodificar; el filtro solo se conserva si reduce el bloque almacenado.
- **Optimización del planificador:** tras ordenar por extensión, si el bloque es menor que el límite sólido y el grupo necesita división, los cambios importantes de extensión cierran bloques cuando alcanzan 1/8 del límite. Así se evita mezclar ejecutables, texto y medios sin romper grupos que caben en un bloque.
- **Ajustes persistentes:** Configuración incluye General, Menú contextual y Formato VZ. Los ajustes VZ se guardan por usuario como JSON (`%LOCALAPPDATA%\VoidZip\settings.json` en Windows); el idioma se guarda en `language.json` y se aplica a nueva creación, interfaz y «Comprimir al mínimo».
- **Lectura segura:** CRC de cabecera, índice y carga, más CRC32 almacenado y original por bloque; validación estricta de desplazamientos, tamaños, tabla de 3 bits, bits reservados, rutas, duplicados y colisiones de mayúsculas; la salida debe coincidir con la longitud declarada.

### Bibliotecas de compresión

Se priorizan implementaciones Rust de alto rendimiento; para Zstd, por madurez y rendimiento nativo, se usa la biblioteca C oficial ampliamente validada:

| Códec | Implementación |
| --- | --- |
| Zstd | `zstd` / `zstd-sys` (biblioteca C nativa con `zstdmt`) |
| LZMA / LZMA2 | `lzma-rust2` (Rust, BT4/HC4, LZMA2 multihilo) |
| DEFLATE | `flate2` + `zlib-rs` (backend Rust) |
| Brotli | `brotli` (Rust) |
| LZ4 | `lz4_flex` (Rust, codificación/decodificación segura por defecto) |
| Snappy | `snap` (Rust) |
| PPMd | `ppmd-rust` (Rust, `#![forbid(unsafe_code)]`) |
| CRC32 | `crc32fast` (Rust con aceleración SIMD) |

## Biblioteca oficial de Rust

La biblioteca oficial de Rust para VZ está en [`crates/voidzip-vz`](../crates/voidzip-vz/README.md), con paquete `voidzip-vz` y biblioteca `voidzip_vz`. La aplicación VoidZip, la CLI y el ejemplo de referencia dependen directamente de ella, manteniendo una única implementación y versión de VZ sincronizadas. Su API pública cubre creación, listado, extracción, verificación sin escritura, recomendación automática del tamaño de bloque y los módulos públicos `format` y `options`.

## Funciones generales

- Selector de archivos nativo para abrir ZIP / 7Z / RAR / VZ y elegir archivos o carpetas.
- Selección automática opcional para ZIP/7Z: prueba candidatos dentro del presupuesto de hilos y conserva el menor. En 7Z comparten el límite del mejor tamaño y se detienen antes. Por defecto usa DEFLATE / LZMA2 compatibles; el modo automático es más lento y algunos códecs ZIP pueden reducir la compatibilidad externa.
- Arrastrar y soltar: un único archivo compatible se abre directamente; otros archivos o carpetas pasan al flujo de creación.
- Compresión, extracción y cálculo automático del tamaño de bloque VZ en segundo plano sin bloquear la interfaz.
- Inspección de archivo con ruta, tamaño original, tamaño comprimido, ratio, cifrado y marca de contenedor nativo VZ.
- Extracción segura: validación de rutas en ZIP, unión segura del backend en 7Z, API de directorio base en RAR y validación propia de rutas y CRC en VZ.
- Persistencia atómica: las creaciones escriben un temporal en el directorio destino, ejecutan `flush` + `sync_all` y sustituyen el destino atómicamente; un fallo no daña el archivo existente.
- Verificación sin escritura: `voidzip test` decodifica y comprueba flujos y CRC sin crear un directorio temporal.
- Evitación automática de carpetas: crea `<nombre>` o `<nombre> (2)` si ya existe, sin sobrescribir.
- Nombres duplicados de nivel superior se deduplican, por ejemplo `same.txt` y `same (2).txt`.
- Interfaz en 10 idiomas (chino simplificado, inglés, hindi, español, árabe, francés, bengalí, portugués de Brasil, ruso y urdu), con espejo RTL para árabe y urdu, sistema visual gris frío/ámbar, navegación superior, inspector, escenas sin ventana y semántica de accesibilidad básica.
- Atajos: `Ctrl/⌘ + O` abre un archivo; `Ctrl/⌘ + N` abre la página Crear.

## Internacionalización (i18n)

- Los textos de interfaz, mensajes, ajustes y títulos de diálogos se cargan de catálogos locales. En **Configuración → General** se elige cualquiera de los 10 idiomas; el cambio se aplica al instante y se guarda en el `language.json` del usuario actual.
- Árabe y urdu activan el espejo RTL. Los nombres técnicos como ZIP, 7Z, VZ, LZMA2 y BCJ2 conservan su escritura estándar.
- Las traducciones están en `locales/*.json`. `src/i18n.rs` aporta el enum tipado, validación de marcadores y respaldo inglés/chino; no se usa ningún servicio de traducción en línea.
- Define `VOIDZIP_LANG=zh-CN|en|hi|es|ar|fr|bn|pt-BR|ru|ur` para forzar el idioma inicial en automatización y capturas.
- Este README está disponible en los 10 idiomas; el selector está al principio de cada documento.

## Ejecución

```powershell
cargo run
cargo build --release
```

## CLI

`voidzip.exe` también ofrece una CLI sin interfaz que comparte el mismo motor, la selección automática de bloque VZ y la compresión paralela.

```powershell
voidzip create -o backup.zip photos/
voidzip create -o backup.7z --auto-best photos/
voidzip create -o backup.vz --vz-preset top4 --auto-block-size photos/
voidzip create --format vz --auto-block-size photos/
voidzip create -o backup.vz --json photos/
voidzip list backup.vz --json
voidzip extract backup.vz -o restore/
voidzip test backup.vz
voidzip --help
voidzip create --help
```

- Códigos de salida: `0` éxito, `1` error de ejecución/archivo, `2` uso incorrecto; un pipe cerrado (`BrokenPipe`) termina normalmente.
- Opciones VZ: `--vz-preset top2|top4|full`, `--block-size <MiB>`, `--auto-block-size`, `--no-blocks`, `--solid-size`, `--dictionary`, `--level`, `--threads`, `--memory`, `--archive-codec`, `--no-filters`, `--no-extension-sort`, `--no-bt4`.
- La selección automática ZIP/7Z usa como máximo 4 / 2 trabajadores candidatos limitados por la CPU. «Comprimir al mínimo» ejecuta candidatos ZIP, 7Z y VZ en paralelo y copia atómicamente el menor.

### Menú contextual de Windows

El menú clásico de Windows 10 y el comando de Windows 11 comparten una extensión nativa `IExplorerCommand`. El script compila la aplicación y `voidzip_shell.dll`, y registra el menú y la clase COM en `HKEY_CURRENT_USER\Software\Classes`:

```powershell
powershell -ExecutionPolicy Bypass -File scripts/install-shell-menu.ps1
```

También puedes usar **Configuración → Menú contextual** para controlar el interruptor principal, los cuatro subcomandos, **Aplicar configuración** y **Abrir carpeta de la aplicación**. La sección **Formato VZ** gestiona todos los ajustes VZ sin editar el Registro ni JSON manualmente.

Tras activarlo, haz clic derecho sobre archivos o carpetas en el Explorador para ver el submenú **VoidZip**:

- **Abrir interfaz de compresión**: abre Crear con la selección precargada.
- **Comprimir en ZIP**: crea un ZIP estándar en la ubicación elegida.
- **Comprimir en 7Z**: crea un 7Z estándar en la ubicación elegida.
- **Comprimir al mínimo**: compara las selecciones automáticas ZIP, 7Z y VZ y conserva el archivo menor; VZ usa los ajustes guardados.

Los archivos generados añaden ` (2)` si ya existe un nombre igual, para no sobrescribir. La aplicación y los scripts escriben solo en el perfil del usuario actual, no modifican el Registro del sistema y no requieren permisos de administrador.

```powershell
powershell -ExecutionPolicy Bypass -File scripts/uninstall-shell-menu.ps1
```

Si el menú no aparece de inmediato, vuelve a abrir una ventana del Explorador. `voidzip.exe` y `voidzip_shell.dll` deben permanecer en la misma carpeta.

Rune está fijado al commit `ac6d27555f25efcffcc41497b37015dd3c9a1e0d`; las dependencias de la rama se bloquean con la misma revisión en `[patch.crates-io]` de `Cargo.toml`.

### Nota de enlace en Windows

En Windows, `unrar_sys 0.5.8` referencia API del Registro y Criptografía sin declarar `advapi32`. `build.rs` añade solo esa biblioteca del sistema y no modifica código de terceros.

## Verificación

```powershell
cargo test --all-targets
cargo clippy --all-targets -- -D warnings
cargo test --bin voidzip minimum_window_and_large_text_have_no_fixed_element_overflow
cargo test --bin voidzip all_languages_render_without_fixed_overflow_at_minimum_window
```

Cada cambio de interfaz debe superar la puerta de ventana mínima + escala de texto 125 %. Cubre estados vacío, archivo, crear, ZIP automático, VZ, carga, error, menú contextual y configuración de idioma, y comprueba las 10 lenguas para evitar desbordamientos de elementos fijos. La renderización sin ventana de Rune también verificó capturas `1180×780` y `960×640 + 125 %` de `create-vz` y `settings-vz`.

Cobertura de pruebas:

- Creación, listado y extracción de ZIP y 7Z.
- API unificada VZ, ida y vuelta de los 8 códecs, BCJ2/Delta y filtros combinados, tabla de 3 bits, agrupación sólida y orden por extensión, LZMA2 personalizado sin bloques, tamaño de bloque automático y rechazo de rutas maliciosas o datos dañados.
- Selección automática VZ TOP2/TOP4/Completo, cancelación compartida, puntos de control de 16 KiB y respaldo Stored.
- Listado y extracción con un archivo RAR real.
- Verificación sin escritura para todos los formatos, bloqueo de path traversal ZIP, conservación del destino al fallar, reemplazo atómico y limpieza de temporales.
- CLI, ayuda/versión, JSON, ida y vuelta ZIP/7Z/VZ, tamaño de bloque automático y códigos 0/1/2.
- Nombres superiores duplicados, evitación de carpetas y normalización de extensiones.
- Construcción de tareas del menú contextual, guardado de ajustes y JSON de VZ.

Renderización sin ventana de Rune:

```powershell
cargo run -- --snap artifacts/archive.png --scene archive
cargo run -- --snap artifacts/create.png --scene create
cargo run -- --snap artifacts/create-vz.png --scene create-vz
cargo run -- --snap artifacts/settings-vz.png --scene settings-vz
```

Escenas: `empty`, `archive`, `create`, `create-auto`, `create-vz`, `create-long`, `settings`, `settings-general`, `settings-off`, `settings-vz`, `busy`, `loading`, `error`.

El ejemplo de referencia VZ ejecuta primero el tamaño de bloque automático y luego crea y verifica el archivo:

```powershell
cargo run --release --example vz_bench -- <input> <output.vz> [threads] [top2|top4|full]
```

## Estructura

```text
src/
  archive.rs             # detección de formatos, API unificada, persistencia atómica y validación
  archive/parallel.rs    # grupo de trabajadores acotado compartido por ZIP/7Z
  archive/zip.rs         # backend ZIP
  archive/sevenz.rs      # backend 7Z
  archive/rar.rs         # backend RAR de solo lectura
  cli.rs                 # CLI y salida JSON
  app_settings.rs        # ajustes VZ e idioma por usuario
  i18n.rs                # enum de 10 idiomas, catálogos, marcadores y RTL
  shell_menu.rs          # registro/eliminación del menú contextual HKCU
  main.rs                # aplicación Rune, diálogos, tareas en segundo plano e interfaz
  lib.rs                 # biblioteca comprobable y punto de entrada CLI
crates/voidzip-vz/      # biblioteca oficial de Rust para VZ (usada por la app, CLI y ejemplos)
docs/VZ_FORMAT.md        # especificación binaria VZ v2 (lee v1)
locales/                 # nueve catálogos traducidos (chino simplificado es la fuente)
docs/README.*.md         # README en los otros nueve idiomas
windows/shell/           # extensión Rust IExplorerCommand independiente
scripts/                 # scripts de instalación/eliminación del menú
```

Principio de diseño: la interfaz depende solo de la API neutral `voidzip::archive`; los detalles de formato permanecen en sus módulos. Las opciones VZ, planificación, códecs, filtros y validación del contenedor se mantienen separados.

## Limitaciones conocidas

- No hay cuadro de contraseña; los archivos cifrados devuelven errores del backend.
- VZ v2 no incluye cifrado, volúmenes, registro de recuperación ni edición interna; el lector admite v1/v2, el escritor solo v2 y rechaza versiones, banderas y bits reservados desconocidos.
- No se ha implementado edición interna, extracción de una sola entrada ni porcentaje exacto de progreso.
- Los enlaces simbólicos se rechazan al crear y extraer para evitar escapes de ruta.
- La extracción rechaza colisiones que solo cambian mayúsculas/minúsculas en Windows/macOS.
- La pila de texto preliminar de Rune emite advertencias ICU de segmentación para textos CJK; las fuentes, RTL y el diseño mínimo en 10 idiomas están verificados y el aviso es del upstream.
