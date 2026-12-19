# VoidZip

[简体中文](../README.md) | [English](README.en.md) | [हिन्दी](README.hi.md) | [Español](README.es.md) | [العربية](README.ar.md) | [Français](README.fr.md) | [বাংলা](README.bn.md) | **Português (Brasil)** | [Русский](README.ru.md) | [اردو](README.ur.md)

VoidZip é um aplicativo de compressão nativo feito em Rust e [Rune](https://github.com/anomalyco/rune). A interface, o mecanismo de arquivos e as tarefas em segundo plano rodam localmente; nenhum arquivo é enviado.

## Recursos

| Formato | Navegar | Extrair | Criar | Backend |
| --- | --- | --- | --- | --- |
| ZIP | Sim | Sim | Sim | [`zip`](https://crates.io/crates/zip) |
| 7Z | Sim | Sim | Sim | [`sevenz-rust2`](https://crates.io/crates/sevenz-rust2) |
| RAR | Sim | Sim | Não | [`unrar`](https://crates.io/crates/unrar) |
| VZ | Sim | Sim | Sim | Backend nativo VZ v2 (lê v1) |

RAR é somente leitura porque `unrar` não oferece API de criação.

## Formato próprio VZ v2

VZ é o contêiner próprio do VoidZip. A especificação binária completa está em [`docs/VZ_FORMAT.md`](VZ_FORMAT.md). O gravador atual gera VZ v2 e o leitor mantém compatibilidade com VZ v1.

- **Blocos multicodec:** com blocos ativados, os dados são divididos por `block_size_mib`. A seleção automática usa **TOP4** por padrão (LZMA2, Brotli, LZMA, PPMd), com **TOP2** e **os 8 codecs** disponíveis. Os candidatos rodam em paralelo dentro do limite de threads/memória e compartilham o melhor tamanho atual; codificadores em streaming param ao alcançar ou superar o limite e o LZMA2 multithread recebe o mesmo sinal de cancelamento. Se nada ficar menor, o bloco volta para Stored sem filtros.
- **Tabela de codecs de 3 bits:** cada bloco tem um código de 3 bits empacotado LSB-first em `ceil(block_count * 3 / 8)` bytes. Blocos Stored usam uma flag separada e não consomem uma vaga de codec.
- **Índice compacto VZ v2:** os registros usam varint. Os deslocamentos lógicos e armazenados dos blocos são derivados dos tamanhos acumulados, os deslocamentos das entradas v2 vêm da ordem dos arquivos e os caminhos usam prefixo da entrada anterior. O índice bruto é comprimido com Zstandard quando fica menor (níveis altos para índices pequenos), registrando o tipo de codificação e o tamanho decodificado. Registros v1 de 40 bytes e cabeçalhos de entrada de 32 bytes continuam legíveis.
- **Codec do arquivo:** Zstd por padrão. Também é registrado em blocos de codec único e blocos Stored.
- **Tamanho de bloco automático:** a página Criar VZ tem um botão Automático que executa uma busca proxy paralela em LZMA2 por candidatos de 1/2/4/8/…/4096 MiB (nível de triagem até 6, incluindo a tabela real de 3 bits, registros e índice) e refina valores inteiros de MiB perto do ótimo inicial com limite de confiança de 0,1 %. A criação final usa o perfil escolhido em potência máxima.
- **Dados sólidos:** os arquivos são ordenados por extensão e caminho (ativado por padrão), agrupados por `solid_data_size_mib` e, com blocos ativos, divididos por `block_size_mib`.
- **Controle de recursos:** níveis de compressão 0-9, dicionário, threads de CPU e orçamento de memória. Tarefas de bloco e candidatos compartilham o mesmo limite de concorrência.
- **Parâmetros por codec:** LZMA/LZMA2 expõe `lc`/`lp`/`pb` e localizadores BT4/HC4 (BT4 ativado por padrão); janelas Zstd/Brotli e ordem PPMd são configuráveis; DEFLATE segue o nível; LZ4/Snappy usam perfis rápidos internos.
- **Filtros avançados:** blocos x86 testam BCJ2 combinado e BCJ2 dividido em quatro fluxos (MAIN/CALL/JUMP/RC comprimidos separadamente). Blocos combinados v2 registram `filtered_size`; cargas v1 são recuperadas com limite de segurança. ARM, ARM64, ARM Thumb, PowerPC, SPARC, IA-64 e RISC-V escolhem seu BCJ por ELF/PE/Mach-O; áudio e vídeo testam Delta. A cadeia direta é Delta → BCJ/BCJ2, invertida na decodificação; um filtro só é mantido se reduzir o bloco armazenado.
- **Otimização do planejador:** após ordenar por extensão, se o bloco for menor que o limite sólido e o grupo precisar ser dividido, as mudanças relevantes de extensão fecham o bloco ao atingir 1/8 do limite. Isso evita misturar executáveis, texto e mídia sem quebrar grupos que cabem em um bloco.
- **Configurações persistentes:** Configurações tem Geral, Menu de contexto e Formato VZ. As configurações VZ ficam por usuário em JSON (`%LOCALAPPDATA%\VoidZip\settings.json` no Windows); o idioma fica em `language.json` e vale para criação, interface e «Comprimir para o menor tamanho».
- **Leitura segura:** CRC de cabeçalho/índice/carga e CRC32 armazenado e original por bloco; validação estrita de deslocamentos, tamanhos, tabela de 3 bits, bits reservados, caminhos, duplicatas e colisões de maiúsculas; a saída deve coincidir com o tamanho declarado.

### Bibliotecas de compressão

Implementações Rust de alto desempenho têm prioridade; para Zstd, pela maturidade e desempenho nativo, é usada a biblioteca C oficial amplamente validada:

| Codec | Implementação |
| --- | --- |
| Zstd | `zstd` / `zstd-sys` (biblioteca C nativa com `zstdmt`) |
| LZMA / LZMA2 | `lzma-rust2` (Rust, BT4/HC4, LZMA2 multithread) |
| DEFLATE | `flate2` + `zlib-rs` (backend Rust) |
| Brotli | `brotli` (Rust) |
| LZ4 | `lz4_flex` (Rust, codificação/decodificação segura por padrão) |
| Snappy | `snap` (Rust) |
| PPMd | `ppmd-rust` (Rust, `#![forbid(unsafe_code)]`) |
| CRC32 | `crc32fast` (Rust com aceleração SIMD) |

## Biblioteca oficial em Rust

A biblioteca oficial em Rust para VZ fica em [`crates/voidzip-vz`](../crates/voidzip-vz/README.md), com pacote `voidzip-vz` e biblioteca `voidzip_vz`. O aplicativo VoidZip, a CLI e o exemplo de benchmark dependem dela diretamente, mantendo uma única implementação e versão de VZ sincronizadas. Sua API pública cobre criação, listagem, extração, verificação sem gravação, recomendação automática de tamanho de bloco e os módulos públicos `format` e `options`.

## Recursos gerais

- Seletor nativo para abrir ZIP / 7Z / RAR / VZ e escolher arquivos ou pastas.
- Seleção automática opcional para ZIP/7Z: testa candidatos dentro do limite de threads e mantém o menor. No 7Z, os candidatos compartilham o melhor tamanho e param antes. Por padrão usa DEFLATE / LZMA2 compatíveis; o modo automático é mais lento e codecs ZIP extremos podem reduzir a compatibilidade externa.
- Arrastar e soltar: um único arquivo compatível abre direto; outros arquivos ou pastas entram no fluxo de criação.
- Compressão, extração e cálculo automático de bloco VZ em segundo plano sem bloquear a interface.
- Inspeção com caminho, tamanho original, tamanho comprimido, taxa, criptografia e marca de contêiner nativo VZ.
- Extração segura: validação de caminhos no ZIP, junção segura do backend no 7Z, API de diretório-base no RAR e validação própria de caminhos e CRC no VZ.
- Persistência atômica: a criação grava um temporário na pasta de destino, chama `flush` + `sync_all` e substitui o destino atomicamente; falhas não danificam o arquivo existente.
- Verificação sem gravação: `voidzip test` decodifica e valida fluxos e CRC sem criar pasta temporária.
- Evitação automática de pastas: cria `<nome>` ou `<nome> (2)` quando já existe, sem sobrescrever.
- Nomes duplicados no nível superior são deduplicados, por exemplo `same.txt` e `same (2).txt`.
- Interface em 10 idiomas (chinês simplificado, inglês, hindi, espanhol, árabe, francês, bengali, português do Brasil, russo e urdu), com espelhamento RTL para árabe e urdu, sistema visual cinza frio/âmbar, navegação superior, inspetor, cenas sem janela e semântica básica de acessibilidade.
- Atalhos: `Ctrl/⌘ + O` abre um arquivo; `Ctrl/⌘ + N` abre a página Criar.

## Internacionalização (i18n)

- Textos da interface, mensagens, configurações e títulos de diálogo vêm de catálogos locais. Escolha um dos 10 idiomas em **Configurações → Geral**; a mudança é aplicada na hora e salva no `language.json` do usuário atual.
- Árabe e urdu ativam o espelhamento RTL. Nomes técnicos como ZIP, 7Z, VZ, LZMA2 e BCJ2 mantêm a grafia padrão.
- As traduções ficam em `locales/*.json`. `src/i18n.rs` fornece o enum tipado, validação de marcadores e fallback inglês/chinês; nenhum serviço de tradução online é usado.
- Defina `VOIDZIP_LANG=zh-CN|en|hi|es|ar|fr|bn|pt-BR|ru|ur` para forçar o idioma inicial em automações e capturas.
- Este README está disponível nos 10 idiomas; o seletor fica no topo de cada documento.

## Execução

```powershell
cargo run
cargo build --release
```

## CLI

`voidzip.exe` também oferece uma CLI sem interface que compartilha o mesmo mecanismo, a seleção automática de bloco VZ e a compressão paralela.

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

- Códigos de saída: `0` sucesso, `1` erro de execução/arquivo, `2` uso inválido; pipe fechado (`BrokenPipe`) termina normalmente.
- Opções VZ: `--vz-preset top2|top4|full`, `--block-size <MiB>`, `--auto-block-size`, `--no-blocks`, `--solid-size`, `--dictionary`, `--level`, `--threads`, `--memory`, `--archive-codec`, `--no-filters`, `--no-extension-sort`, `--no-bt4`.
- A seleção automática ZIP/7Z usa no máximo 4 / 2 workers candidatos limitados pela CPU. «Comprimir para o menor tamanho» executa ZIP, 7Z e VZ em paralelo e copia atomicamente o menor.

### Menu de contexto do Windows

O menu clássico do Windows 10 e o comando do Explorador do Windows 11 compartilham uma extensão nativa `IExplorerCommand`. O script compila o aplicativo e `voidzip_shell.dll`, depois registra o menu e a classe COM em `HKEY_CURRENT_USER\Software\Classes`:

```powershell
powershell -ExecutionPolicy Bypass -File scripts/install-shell-menu.ps1
```

Também use **Configurações → Menu de contexto** para controlar a chave principal, as quatro subopções, **Aplicar configurações** e **Abrir pasta do aplicativo**. A seção **Formato VZ** gerencia todas as opções VZ sem editar o Registro ou JSON à mão.

Depois de ativar, clique com o botão direito em arquivos/pastas no Explorador para ver o submenu **VoidZip**:

- **Abrir interface de compressão**: abre Criar com a seleção preenchida.
- **Comprimir em ZIP**: cria um ZIP padrão no local selecionado.
- **Comprimir em 7Z**: cria um 7Z padrão no local selecionado.
- **Comprimir para o menor tamanho**: compara as seleções ZIP, 7Z e VZ e mantém o menor arquivo; VZ usa as configurações salvas.

Os arquivos gerados recebem ` (2)` quando já existe o mesmo nome, sem sobrescrever. O aplicativo e os scripts escrevem somente no perfil do usuário atual, não alteram o Registro do sistema e não exigem privilégios de administrador.

```powershell
powershell -ExecutionPolicy Bypass -File scripts/uninstall-shell-menu.ps1
```

Se o menu não aparecer imediatamente, reabra uma janela do Explorador. `voidzip.exe` e `voidzip_shell.dll` devem ficar na mesma pasta.

Rune está fixado no commit `ac6d27555f25efcffcc41497b37015dd3c9a1e0d`; as dependências correspondentes são travadas pela mesma revisão em `[patch.crates-io]` do `Cargo.toml`.

### Nota de vinculação no Windows

No Windows, `unrar_sys 0.5.8` referencia APIs do Registro e de Criptografia sem declarar `advapi32`. `build.rs` adiciona apenas essa biblioteca do sistema e não modifica código de terceiros.

## Verificação

```powershell
cargo test --all-targets
cargo clippy --all-targets -- -D warnings
cargo test --bin voidzip minimum_window_and_large_text_have_no_fixed_element_overflow
cargo test --bin voidzip all_languages_render_without_fixed_overflow_at_minimum_window
```

Toda alteração de interface precisa passar pelo limite de janela mínima + escala de texto 125 %. A cobertura inclui estados vazio, arquivo, criar, ZIP automático, VZ, carregamento, erro, menu de contexto e configurações de idioma, verificando os 10 idiomas contra overflow de elementos fixos. A renderização sem janela do Rune também verificou capturas `1180×780` e `960×640 + 125%` de `create-vz` e `settings-vz`.

Cobertura de testes:

- Criação, listagem e extração ZIP/7Z.
- API VZ unificada, ida e volta dos 8 codecs, BCJ2/Delta e filtros combinados, tabela de 3 bits, agrupamento sólido e ordenação por extensão, LZMA2 personalizado sem blocos, tamanho de bloco automático e rejeição de caminhos/dados inválidos.
- Seleção automática VZ TOP2/TOP4/Completo, cancelamento compartilhado, checkpoints de 16 KiB e fallback Stored.
- Listagem e extração com um arquivo RAR real.
- Verificação sem gravação em todos os formatos, bloqueio de path traversal ZIP, preservação do destino em falha, substituição atômica e limpeza de temporários.
- CLI, ajuda/versão, JSON, ida e volta ZIP/7Z/VZ, tamanho automático de bloco e códigos 0/1/2.
- Nomes superiores duplicados, evitação de pastas e normalização de extensões.
- Construção de tarefas do menu de contexto, salvamento de configurações e JSON VZ.

Renderização sem janela do Rune:

```powershell
cargo run -- --snap artifacts/archive.png --scene archive
cargo run -- --snap artifacts/create.png --scene create
cargo run -- --snap artifacts/create-vz.png --scene create-vz
cargo run -- --snap artifacts/settings-vz.png --scene settings-vz
```

Cenas: `empty`, `archive`, `create`, `create-auto`, `create-vz`, `create-long`, `settings`, `settings-general`, `settings-off`, `settings-vz`, `busy`, `loading`, `error`.

O exemplo de benchmark VZ executa primeiro o tamanho automático de bloco e depois cria e valida o arquivo:

```powershell
cargo run --release --example vz_bench -- <input> <output.vz> [threads] [top2|top4|full]
```

## Estrutura

```text
src/
  archive.rs             # detecção de formatos, API unificada, persistência atômica, integridade
  archive/parallel.rs    # pool limitado de workers compartilhado por ZIP/7Z
  archive/zip.rs         # backend ZIP
  archive/sevenz.rs      # backend 7Z
  archive/rar.rs         # backend RAR somente leitura
  cli.rs                 # CLI e saída JSON
  app_settings.rs        # configurações VZ e idioma por usuário
  i18n.rs                # enum de 10 idiomas, catálogos, marcadores e RTL
  shell_menu.rs          # registro/remoção do menu de contexto HKCU
  main.rs                # aplicativo Rune, diálogos, tarefas em segundo plano e interface
  lib.rs                 # biblioteca testável e entrada CLI
crates/voidzip-vz/      # biblioteca oficial em Rust para VZ (usada pelo app, CLI e exemplos)
docs/VZ_FORMAT.md        # especificação binária VZ v2 (lê v1)
locales/                 # nove catálogos traduzidos (chinês simplificado é a fonte)
docs/README.*.md         # README nos outros nove idiomas
windows/shell/           # extensão Rust IExplorerCommand independente
scripts/                 # scripts de instalação/remoção do menu
```

Princípio: a interface depende apenas da API neutra `voidzip::archive`; detalhes de formato ficam em seus módulos. Opções VZ, planejamento, codecs, filtros e validação do contêiner são separados.

## Limitações conhecidas

- A caixa de senha não foi implementada; arquivos criptografados retornam erros do backend.
- VZ v2 não inclui criptografia, volumes, registros de recuperação nem edição interna; o leitor aceita v1/v2, o gravador emite v2 e rejeita versões, flags e bits reservados desconhecidos.
- Edição interna, extração de entrada única e porcentagem exata não foram implementados.
- Links simbólicos são rejeitados ao criar e extrair para evitar escapes de caminho.
- A extração rejeita colisões apenas de maiúsculas/minúsculas no Windows/macOS.
- A pilha de texto pré-lançamento do Rune gera avisos ICU de segmentação para CJK; glifos, RTL e o layout mínimo em 10 idiomas estão verificados e o aviso é do upstream.
