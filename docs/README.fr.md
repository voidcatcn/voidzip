# VoidZip

[简体中文](../README.md) | [English](README.en.md) | [हिन्दी](README.hi.md) | [Español](README.es.md) | [العربية](README.ar.md) | **Français** | [বাংলা](README.bn.md) | [Português (Brasil)](README.pt-BR.md) | [Русский](README.ru.md) | [اردو](README.ur.md)

VoidZip est une application de compression native construite avec Rust et [Rune](https://github.com/anomalyco/rune). L'interface, le moteur d'archives et les tâches d'arrière-plan restent entièrement locaux ; aucun fichier n'est envoyé.

## Capacités

| Format | Parcourir | Extraire | Créer | Backend |
| --- | --- | --- | --- | --- |
| ZIP | Oui | Oui | Oui | [`zip`](https://crates.io/crates/zip) |
| 7Z | Oui | Oui | Oui | [`sevenz-rust2`](https://crates.io/crates/sevenz-rust2) |
| RAR | Oui | Oui | Non | [`unrar`](https://crates.io/crates/unrar) |
| VZ | Oui | Oui | Oui | Backend natif VZ v2 (lit v1) |

RAR est en lecture seule car `unrar` ne fournit pas d'API de création.

## Format propriétaire VZ v2

VZ est le conteneur propriétaire de VoidZip. La spécification binaire complète se trouve dans [`docs/VZ_FORMAT.md`](VZ_FORMAT.md). L'écriture produit VZ v2 et la lecture reste compatible avec VZ v1.

- **Blocs multi-codecs :** avec les blocs activés, les données sont découpées selon `block_size_mib`. La sélection automatique utilise **TOP4** par défaut (LZMA2, Brotli, LZMA, PPMd), avec **TOP2** et **les 8 codecs** disponibles. Les candidats s'exécutent en parallèle dans le budget de threads/mémoire et partagent la meilleure taille courante ; les encodeurs en flux s'arrêtent dès qu'ils l'atteignent ou la dépassent, et LZMA2 multithread reçoit le même signal d'annulation. Si rien ne réduit la taille, le bloc revient à Stored sans filtre.
- **Table de codecs sur 3 bits :** chaque bloc contient un code de codec sur 3 bits, empaqueté LSB-first dans `ceil(block_count * 3 / 8)` octets. Les blocs Stored utilisent un indicateur distinct et ne consomment pas d'emplacement de codec.
- **Index compact VZ v2 :** les enregistrements utilisent varint. Les décalages logiques/stockés des blocs sont dérivés des tailles cumulées, les décalages des entrées v2 suivent l'ordre des fichiers et les chemins utilisent le préfixe de l'entrée précédente. L'index brut est compressé en Zstandard lorsqu'il devient plus petit (niveaux élevés pour les petits index), avec type d'encodage et longueur décodée enregistrés. Les anciens blocs v1 de 40 octets et en-têtes d'entrées de 32 octets restent lisibles.
- **Codec d'archive :** Zstd par défaut. Il est aussi enregistré pour les blocs à codec unique et les blocs Stored.
- **Taille de bloc automatique :** la page Créer VZ propose un bouton Auto (libellé accessible « Taille de bloc auto »). Il lance une recherche proxy parallèle en LZMA2 sur des candidats 1/2/4/8/…/4096 MiB (niveau de filtrage plafonné à 6, incluant la vraie table 3 bits, les enregistrements et l'index), puis affine les valeurs entières de MiB autour de l'optimum initial avec un seuil de confiance de 0,1 %. La création finale utilise le préréglage choisi à pleine puissance.
- **Données solides :** les fichiers peuvent d'abord être triés par extension et chemin (activé par défaut), puis regroupés par `solid_data_size_mib` ; avec les blocs activés, les groupes solides sont découpés par `block_size_mib`.
- **Contrôle des ressources :** niveaux de compression 0-9, taille du dictionnaire, threads CPU et budget mémoire. Les tâches de blocs et les candidats partagent la même limite de concurrence ; le nombre de workers dépend des threads et de la mémoire.
- **Paramètres par codec :** LZMA/LZMA2 expose `lc`/`lp`/`pb` et les chercheurs BT4/HC4 (BT4 activé par défaut) ; les fenêtres Zstd/Brotli et l'ordre PPMd sont réglables ; DEFLATE suit le niveau de compression ; LZ4/Snappy utilisent leurs profils rapides intégrés.
- **Filtres avancés :** les blocs x86 essaient BCJ2 fusionné et BCJ2 divisé en quatre flux (MAIN/CALL/JUMP/RC compressés séparément). Les blocs fusionnés v2 enregistrent `filtered_size` ; les charges v1 sont récupérées dans une limite de sécurité. ARM, ARM64, ARM Thumb, PowerPC, SPARC, IA-64 et RISC-V choisissent leur BCJ via ELF/PE/Mach-O ; l'audio et la vidéo essaient Delta. La chaîne directe est Delta → BCJ/BCJ2, inversée au décodage ; un filtre n'est retenu que s'il réduit le bloc stocké.
- **Optimisation du planificateur :** après tri par extension, si la taille de bloc est inférieure à la limite solide et que le groupe doit vraiment être divisé, les changements majeurs d'extension ferment un bloc dès qu'il atteint 1/8 de sa limite. Cela limite le mélange exécutables/texte/médias sans casser les groupes tenant dans un bloc.
- **Réglages persistants :** Paramètres contient Général, Menu contextuel et Format VZ. Les réglages VZ sont enregistrés par utilisateur en JSON (`%LOCALAPPDATA%\VoidZip\settings.json` sous Windows) ; la langue est stockée dans `language.json` et s'applique à la création, à l'interface et à « Compresser au plus petit ».
- **Lecture sûre :** CRC de l'en-tête, de l'index et de la charge, plus CRC32 stocké et original par bloc ; validation stricte des décalages, tailles, table sur 3 bits, bits réservés, chemins, doublons et collisions de casse ; la longueur produite doit correspondre à la déclaration.

### Choix des bibliothèques de compression

Les implémentations Rust performantes sont privilégiées ; pour Zstd, dont la maturité et la performance native sont critiques, VoidZip utilise la bibliothèque C officielle largement éprouvée :

| Codec | Implémentation |
| --- | --- |
| Zstd | `zstd` / `zstd-sys` (bibliothèque C native avec `zstdmt`) |
| LZMA / LZMA2 | `lzma-rust2` (Rust, BT4/HC4, LZMA2 multithread) |
| DEFLATE | `flate2` + `zlib-rs` (backend Rust) |
| Brotli | `brotli` (Rust) |
| LZ4 | `lz4_flex` (Rust, encodage/décodage sûr par défaut) |
| Snappy | `snap` (Rust) |
| PPMd | `ppmd-rust` (Rust, `#![forbid(unsafe_code)]`) |
| CRC32 | `crc32fast` (Rust avec accélération SIMD) |

## Bibliothèque Rust officielle

La bibliothèque Rust officielle pour VZ se trouve dans [`crates/voidzip-vz`](../crates/voidzip-vz/README.md), avec le paquet `voidzip-vz` et la bibliothèque `voidzip_vz`. L'application VoidZip, la CLI et l'exemple de benchmark en dépendent directement, ce qui maintient une seule implémentation et version VZ synchronisées. Son API publique couvre la création, le listage, l'extraction, la vérification sans écriture, la recommandation automatique de taille de bloc, ainsi que les modules publics `format` et `options`.

## Fonctionnalités générales

- Sélecteur de fichiers natif pour ouvrir ZIP / 7Z / RAR / VZ et choisir fichiers ou dossiers.
- Sélection automatique optionnelle pour ZIP/7Z : test des candidats dans le budget de threads et conservation du plus petit. En 7Z, les candidats partagent la meilleure taille courante et s'arrêtent plus tôt. Par défaut, DEFLATE / LZMA2 compatibles sont utilisés ; le mode automatique est plus lent et certains codecs ZIP peuvent réduire la compatibilité tierce.
- Glisser-déposer : une archive compatible unique s'ouvre directement ; les autres fichiers ou dossiers entrent dans le flux de création.
- Compression, extraction et calcul automatique de taille de bloc VZ en arrière-plan sans bloquer l'interface.
- Inspection d'archive : chemin, taille originale, taille compressée, taux, chiffrement et marqueur de conteneur natif VZ.
- Extraction sûre : validation de chemins pour ZIP, jonction sûre du backend pour 7Z, API de répertoire de base pour RAR et contrôles de chemins/CRC propres à VZ.
- Persistance atomique : la création écrit un fichier temporaire dans le dossier cible, appelle `flush` + `sync_all`, puis remplace la cible atomiquement ; un échec n'endommage pas l'archive existante.
- Vérification sans écriture : `voidzip test` décode et vérifie flux et CRC sans créer de dossier temporaire.
- Évitement automatique des dossiers : crée `<nom>` ou `<nom> (2)` s'il existe, sans écrasement silencieux.
- Les noms d'entrée de premier niveau en double sont dédupliqués, par exemple `same.txt` et `same (2).txt`.
- Interface en 10 langues (chinois simplifié, anglais, hindi, espagnol, arabe, français, bengali, portugais du Brésil, russe et ourdou), avec miroir RTL pour l'arabe et l'ourdou, système visuel gris froid/ambre, navigation supérieure, inspecteur, scènes sans fenêtre et sémantique d'accessibilité de base.
- Raccourcis : `Ctrl/⌘ + O` ouvre une archive ; `Ctrl/⌘ + N` ouvre la page Créer.

## Internationalisation (i18n)

- Les textes d'interface, messages, réglages et titres de dialogues viennent de catalogues locaux. Choisissez l'une des 10 langues dans **Paramètres → Général** ; le changement s'applique immédiatement et est enregistré dans le `language.json` de l'utilisateur actuel.
- L'arabe et l'ourdou activent le miroir RTL. Les noms techniques comme ZIP, 7Z, VZ, LZMA2 et BCJ2 conservent leur orthographe standard.
- Les traductions sont dans `locales/*.json`. `src/i18n.rs` fournit l'énumération typée, la validation des marqueurs et les replis anglais/chinois ; aucun service de traduction en ligne n'est utilisé.
- Définissez `VOIDZIP_LANG=zh-CN|en|hi|es|ar|fr|bn|pt-BR|ru|ur` pour forcer la langue initiale lors des automatisations et captures.
- Ce README existe dans les 10 langues ; le sélecteur se trouve en haut de chaque document.

## Exécution

```powershell
cargo run
cargo build --release
```

## CLI

`voidzip.exe` fournit aussi une CLI sans interface partageant le moteur d'archives, le choix automatique de taille de bloc VZ et la compression parallèle.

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

- Codes de sortie : `0` succès, `1` erreur d'exécution/archive, `2` usage invalide ; un tube fermé (`BrokenPipe`) termine normalement.
- Options VZ : `--vz-preset top2|top4|full`, `--block-size <MiB>`, `--auto-block-size`, `--no-blocks`, `--solid-size`, `--dictionary`, `--level`, `--threads`, `--memory`, `--archive-codec`, `--no-filters`, `--no-extension-sort`, `--no-bt4`.
- La sélection automatique ZIP/7Z utilise au plus 4 / 2 workers candidats limités par le CPU. « Compresser au plus petit » exécute les candidats ZIP, 7Z et VZ en parallèle et copie atomiquement le plus petit.

### Menu contextuel Windows

Le menu classique Windows 10 et la commande Explorateur Windows 11 partagent une extension native `IExplorerCommand`. Le script compile l'application et `voidzip_shell.dll`, puis inscrit le menu et la classe COM dans `HKEY_CURRENT_USER\Software\Classes` :

```powershell
powershell -ExecutionPolicy Bypass -File scripts/install-shell-menu.ps1
```

Vous pouvez aussi ouvrir **Paramètres → Menu contextuel** pour gérer l'interrupteur principal, les quatre sous-commandes, **Appliquer les paramètres** et **Ouvrir le dossier de l'application**. La section **Format VZ** gère tous les réglages VZ sans éditer le Registre ni le JSON.

Après activation, faites un clic droit sur des fichiers/dossiers dans l'Explorateur pour afficher le sous-menu **VoidZip** :

- **Ouvrir l'interface de compression** : ouvre Créer avec la sélection préremplie.
- **Compresser en ZIP** : crée un ZIP standard dans l'emplacement choisi.
- **Compresser en 7Z** : crée un 7Z standard dans l'emplacement choisi.
- **Compresser au plus petit** : compare les sélections ZIP, 7Z et VZ et conserve le plus petit ; VZ utilise les réglages enregistrés.

Les archives générées ajoutent ` (2)` si un nom identique existe déjà, sans écraser l'existant. L'application et les scripts n'écrivent que dans le profil utilisateur courant, ne modifient pas le Registre système et n'exigent aucun droit administrateur.

```powershell
powershell -ExecutionPolicy Bypass -File scripts/uninstall-shell-menu.ps1
```

Si le menu n'apparaît pas immédiatement, rouvrez une fenêtre de l'Explorateur. `voidzip.exe` et `voidzip_shell.dll` doivent rester dans le même dossier.

Rune est épinglé au commit `ac6d27555f25efcffcc41497b37015dd3c9a1e0d` ; les dépendances correspondantes sont verrouillées par la même révision dans `[patch.crates-io]` de `Cargo.toml`.

### Note de liaison Windows

Sous Windows, `unrar_sys 0.5.8` référence des API du Registre et de Cryptographie sans déclarer `advapi32`. `build.rs` ajoute uniquement cette bibliothèque système sans modifier le code tiers.

## Vérification

```powershell
cargo test --all-targets
cargo clippy --all-targets -- -D warnings
cargo test --bin voidzip minimum_window_and_large_text_have_no_fixed_element_overflow
cargo test --bin voidzip all_languages_render_without_fixed_overflow_at_minimum_window
```

Chaque modification d'interface doit passer le seuil fenêtre minimale + échelle de texte 125 %. La couverture inclut les états vide, archive, créer, ZIP auto, VZ, chargement, erreur, menu contextuel et réglages de langue, et vérifie les 10 langues sans débordement d'éléments fixes. Le rendu headless Rune a aussi validé les captures `1180×780` et `960×640 + 125 %` de `create-vz` et `settings-vz`.

Couverture des tests :

- Création, listage et extraction ZIP/7Z.
- API VZ unifiée, aller-retour des 8 codecs, BCJ2/Delta et filtres combinés, table 3 bits, regroupement solide et tri par extension, LZMA2 personnalisé sans blocs, taille de bloc automatique et rejet des chemins/données corrompues.
- Sélection automatique VZ TOP2/TOP4/Complet, annulation partagée, points de contrôle 16 KiB et repli Stored.
- Listage et extraction avec un vrai fichier RAR.
- Vérification sans écriture pour tous les formats, blocage path traversal ZIP, conservation de la cible en cas d'échec, remplacement atomique et nettoyage des temporaires.
- CLI, aide/version, JSON, aller-retour ZIP/7Z/VZ, taille de bloc automatique et codes 0/1/2.
- Doublons de premier niveau, évitement des dossiers et normalisation des extensions.
- Construction des tâches du menu contextuel, sauvegarde des paramètres et JSON VZ.

Rendu headless Rune :

```powershell
cargo run -- --snap artifacts/archive.png --scene archive
cargo run -- --snap artifacts/create.png --scene create
cargo run -- --snap artifacts/create-vz.png --scene create-vz
cargo run -- --snap artifacts/settings-vz.png --scene settings-vz
```

Scènes : `empty`, `archive`, `create`, `create-auto`, `create-vz`, `create-long`, `settings`, `settings-general`, `settings-off`, `settings-vz`, `busy`, `loading`, `error`.

L'exemple de référence VZ exécute d'abord le choix automatique de taille de bloc, puis crée et vérifie l'archive :

```powershell
cargo run --release --example vz_bench -- <input> <output.vz> [threads] [top2|top4|full]
```

## Structure

```text
src/
  archive.rs             # détection de formats, API unifiée, persistance atomique, intégrité
  archive/parallel.rs    # pool de workers borné partagé par ZIP/7Z
  archive/zip.rs         # backend ZIP
  archive/sevenz.rs      # backend 7Z
  archive/rar.rs         # backend RAR en lecture seule
  cli.rs                 # CLI et sortie JSON
  app_settings.rs        # réglages VZ et langue par utilisateur
  i18n.rs                # énumération 10 langues, catalogues, marqueurs et RTL
  shell_menu.rs          # enregistrement/suppression du menu contextuel HKCU
  main.rs                # application Rune, dialogues, tâches et interface
  lib.rs                 # bibliothèque testable et point d'entrée CLI
crates/voidzip-vz/      # bibliothèque Rust officielle VZ (partagée par l'application, la CLI et les exemples)
docs/VZ_FORMAT.md        # spécification binaire VZ v2 (lit v1)
locales/                 # neuf catalogues traduits (le chinois simplifié est la source)
docs/README.*.md         # README dans les neuf autres langues
windows/shell/           # extension Rust IExplorerCommand autonome
scripts/                 # scripts d'installation/suppression du menu
```

Principe : l'interface ne dépend que de l'API neutre `voidzip::archive` ; les détails de format restent dans leurs modules. Options VZ, planification, codecs, filtres et validation du conteneur sont séparés.

## Limites connues

- Aucune boîte de mot de passe ; les archives chiffrées renvoient une erreur du backend.
- VZ v2 n'inclut ni chiffrement, ni volumes, ni enregistrements de récupération, ni édition interne ; le lecteur accepte v1/v2, l'écriture émet v2 et rejette versions, indicateurs et bits réservés inconnus.
- Édition interne, extraction d'une seule entrée et pourcentage exact non implémentés.
- Les liens symboliques sont refusés à la création et à l'extraction pour éviter les évasions de chemin.
- L'extraction refuse les collisions de casse uniquement sous Windows/macOS.
- La pile de texte préliminaire de Rune émet des avertissements ICU de segmentation pour le CJK ; les glyphes, le RTL et la mise en page minimale en 10 langues sont vérifiés, l'avertissement venant de l'amont.
