# Yukon

Suíte nativa e ultraleve de acesso remoto em Rust com streaming direto IP-para-IP e conectividade opcional via servidor de rendezvous e relay zero-copy.

*[Read in English](README.md)*

## Destaques

- Criptografia ponta a ponta em Rust puro usando chaves de identidade Ed25519, troca efêmera X25519, HKDF-SHA256 e AEAD ChaCha20-Poly1305
- Operação direta IP-para-IP em redes LAN e VPN sem necessidade de infraestrutura externa
- Servidor opcional de registro sem banco de dados e relay TCP zero-copy cego usando `DashMap` em memória
- Smart Connect testa endpoints diretos com timeout estrito de 400 ms antes de acionar fallback automático para relay
- Captura de tela e codificação H.264 sob demanda que permanecem ociosas com zero uso de CPU quando não há viewers conectados
- Viewer nativo com `winit` e `softbuffer`, preservação de proporção com letterbox, entrada normalizada e interceptação local de atalhos
- Binários nativos otimizados e stripados com OpenH264 estático e zero dependências de OpenSSL, FFmpeg, Electron ou WebView

## Pré-requisitos

- **Toolchain Rust (1.85+)** — obrigatório para compilar a partir do código-fonte (`rustup`, `cargo`, `rustfmt`, `clippy`)
- **musl-tools** *(opcional)* — necessário para cross-compilation `x86_64-unknown-linux-musl` (`sudo apt install musl-tools`)
- **mingw-w64** *(opcional)* — necessário para cross-compilation `x86_64-pc-windows-gnu` (`sudo apt install mingw-w64`)

## Instalação

### Compilar a partir do Código-Fonte

```bash
cargo build --manifest-path yukon/Cargo.toml --release --workspace
```

Ou usando o `Makefile` na raiz:

```bash
make release
```

Isso gera três binários release stripados em `yukon/target/release/`:

- `rendezvous-server`
- `remote-host`
- `remote-viewer`

### Cross-Compilation

Linux estático (`musl`):

```bash
rustup target add x86_64-unknown-linux-musl
cargo build --manifest-path yukon/Cargo.toml --release --target x86_64-unknown-linux-musl --workspace
# Ou pelo alvo auxiliar (passe ex. "-p rendezvous-server" para .make/cross.sh musl se libs X11 estáticas não estiverem disponíveis):
make build-musl
```

Windows (`MinGW-w64`):

```bash
rustup target add x86_64-pc-windows-gnu
cargo build --manifest-path yukon/Cargo.toml --release --target x86_64-pc-windows-gnu --workspace
# Ou pelo alvo auxiliar:
make build-windows
```

## Uso

### Modo Direto IP-para-IP

1. Gere o par de chaves do viewer na primeira execução (ou inicie `remote-viewer` uma vez para exibir sua chave pública) e adicione o conteúdo de `viewer.pub` ao arquivo `authorized_keys` do host.
2. Inicie o agente host na máquina de destino:

```bash
remote-host --listen 0.0.0.0:21118 --fps 30 --bitrate 2000000
```

3. Conecte diretamente a partir do viewer:

```bash
remote-viewer --ip 192.168.1.50:21118
```

### Rendezvous e Relay Zero-Copy

1. Inicie o servidor rendezvous em uma máquina acessível (opcionalmente restringindo quais hosts podem se registrar com `--auth-hosts`):

```bash
rendezvous-server --bind 0.0.0.0:21116
# Com allowlist Ed25519 de hosts:
rendezvous-server --bind 0.0.0.0:21116 --auth-hosts /etc/yukon/auth_hosts
```

2. Execute o `remote-host` em modo dual para atender viewers diretos em LAN/VPN enquanto permanece registrado no servidor rendezvous (com backoff exponencial automático de 1 s–30 s):

```bash
remote-host --listen 0.0.0.0:21118 --server 203.0.113.10:21116 --id office-pc
```

3. Liste os hosts online registrados no servidor rendezvous:

```bash
remote-viewer --server 203.0.113.10:21116 --list
```

4. Conecte usando Smart Connect (tenta TCP direto por 400 ms e faz fallback automático para o relay zero-copy):

```bash
remote-viewer --server 203.0.113.10:21116 --id office-pc
```

### Atalhos Locais do Viewer

Estes atalhos são interceptados localmente pelo `remote-viewer` e nunca são encaminhados ao host remoto:

- `Ctrl + Alt + Shift + Q` — encerra a sessão e fecha a janela com segurança
- `Ctrl + Alt + Shift + F` — alterna o modo tela cheia sem bordas

## Configuração

O Yukon utiliza arquivos de chave Ed25519 armazenados no diretório informado em `--key-dir` (padrão: diretório atual `.`):

- `host.key` / `host.pub` — gerados automaticamente na primeira execução do `remote-host` (chave privada salva com permissão `0600` no Unix)
- `viewer.key` / `viewer.pub` — gerados automaticamente na primeira execução do `remote-viewer` (chave privada salva com permissão `0600` no Unix)
- `authorized_keys` — uma chave pública Ed25519 em hexadecimal (64 caracteres) por linha (linhas em branco e comentários `#` são ignorados); lido pelo `remote-host` (`--authorized-keys <file>`) e opcionalmente pelo `rendezvous-server` (`--auth-hosts <file>`)

A autenticação do host opera em modo fail-closed: se `authorized_keys` estiver ausente ou vazio, o `remote-host` rejeita qualquer tentativa de conexão.

## Estrutura do Projeto

```text
yukon/
├── crates/proto/              # Framing binário compartilhado, payloads e criptografia E2E em Rust puro
├── crates/rendezvous-server/  # Registro em memória DashMap e binário de relay TCP zero-copy
├── crates/remote-host/        # Captura de tela, codificador H.264, injeção de entrada e agente host
└── crates/remote-viewer/      # Interface nativa winit + softbuffer, decodificador OpenH264 e Smart Connect
.make/                         # Scripts de build, testes, qualidade, cross-compilation e smoke test
docs/                          # Guias técnicos (docs/protocol.md, docs/architecture.md)
Makefile                       # Orquestrador de tarefas na raiz
```

Consulte [Protocolo e Criptografia](docs/protocol.md) e [Arquitetura do Sistema](docs/architecture.md) para detalhes do formato binário e do design interno.

## Desenvolvimento

```bash
make build           # Compila o workspace (debug)
make release         # Compila binários release otimizados e stripados
make test            # Executa testes unitários e de integração do workspace
make quality         # Executa rustfmt, clippy (-D warnings), testes e auditorias de dependências
make smoke           # Executa teste smoke ponta a ponta nos binários release
make build-musl      # Faz cross-compilation release para x86_64-unknown-linux-musl
make build-windows   # Faz cross-compilation release para x86_64-pc-windows-gnu
make clean           # Remove artefatos de compilação
```

## Licença

Este projeto é licenciado sob a Licença MIT — veja [LICENSE](LICENSE) para detalhes.
