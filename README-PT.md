# Yukon

Suíte nativa e ultraleve de acesso remoto em Rust com streaming direto IP-para-IP e conectividade opcional via servidor de rendezvous e relay zero-copy.

*[Read in English](README.md)*

## Destaques

- Criptografia ponta a ponta em Rust puro usando troca efêmera X25519, HKDF-SHA256 e AEAD ChaCha20-Poly1305 — autenticada por senha simples no host ou por chaves OpenSSH Ed25519 existentes (`~/.ssh`)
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

- `yukon-server`
- `yukon-host`
- `yukon-viewer`

### Cross-Compilation

Linux estático (`musl`):

```bash
rustup target add x86_64-unknown-linux-musl
cargo build --manifest-path yukon/Cargo.toml --release --target x86_64-unknown-linux-musl --workspace
# Ou pelo alvo auxiliar (passe ex. "-p yukon-server" para .make/cross.sh musl se libs X11 estáticas não estiverem disponíveis):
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

#### Início Rápido com Senha no Host (Sem Arquivos de Chave)

1. Inicie o agente host na máquina de destino — sem flags de autenticação ele gera automaticamente uma senha temporária de sessão (`xxxx-xxxx`), ou você pode definir uma senha fixa via `--password`, `--password-file` ou `YUKON_PASSWORD`:

```bash
yukon-host --listen 0.0.0.0:21118 --fps 30 --bitrate 2000000
# Ou com uma senha fixa:
yukon-host --listen 0.0.0.0:21118 --password "minha-senha-lan"
```

2. Conecte diretamente a partir do viewer (solicita a senha no terminal sem exibir os caracteres, ou aceita `--password` / `YUKON_PASSWORD`):

```bash
yukon-viewer --ip 192.168.1.50:21118
```

#### Acesso Sem Senha com Chaves OpenSSH (`~/.ssh`)

1. Inicie o `yukon-host` com `--ssh-auth` para autorizar chaves Ed25519 de `~/.ssh/authorized_keys` (recarregado automaticamente a cada conexão; combine com `--password` para aceitar ambos):

```bash
yukon-host --listen 0.0.0.0:21118 --ssh-auth
```

2. Conecte de qualquer máquina cuja `~/.ssh/id_ed25519` (ou `-i <caminho>`) esteja listada no `authorized_keys` do host:

```bash
yukon-viewer --ip 192.168.1.50:21118
# Ou informando uma chave OpenSSH específica:
yukon-viewer --ip 192.168.1.50:21118 -i ~/.ssh/id_ed25519
```

### Rendezvous e Relay Zero-Copy

1. Inicie o servidor rendezvous em uma máquina acessível (opcionalmente restringindo quais hosts podem se registrar com `--auth-hosts`):

```bash
yukon-server --bind 0.0.0.0:21116
# Com allowlist Ed25519 de hosts:
yukon-server --bind 0.0.0.0:21116 --auth-hosts /etc/yukon/auth_hosts
```

2. Execute o `yukon-host` em modo dual para atender viewers diretos em LAN/VPN enquanto permanece registrado no servidor rendezvous (com backoff exponencial automático de 1 s–30 s):

```bash
yukon-host --listen 0.0.0.0:21118 --server 203.0.113.10:21116 --id office-pc
```

3. Liste os hosts online registrados no servidor rendezvous:

```bash
yukon-viewer --server 203.0.113.10:21116 --list
```

4. Conecte usando Smart Connect (tenta TCP direto por 400 ms e faz fallback automático para o relay zero-copy):

```bash
yukon-viewer --server 203.0.113.10:21116 --id office-pc
```

### Atalhos Locais do Viewer

Estes atalhos são interceptados localmente pelo `yukon-viewer` e nunca são encaminhados ao host remoto:

- `Ctrl + Alt + Shift + Q` — encerra a sessão e fecha a janela com segurança
- `Ctrl + Alt + Shift + F` — alterna o modo tela cheia sem bordas

## Configuração

O Yukon suporta dois métodos de autenticação ponta a ponta (isoladamente ou ao mesmo tempo):

- **Senha no Host** — configurada via `--password <segredo>`, `--password-file <caminho>` ou variável de ambiente `YUKON_PASSWORD`. Quando nenhuma flag de autenticação é informada no `yukon-host`, uma senha efêmera `xxxx-xxxx` é gerada automaticamente na inicialização (desative com `--no-random-password`). A senha nunca trafega em texto puro pela rede e tentativas inválidas sofrem atraso de 500 ms no host.
- **Chaves OpenSSH Ed25519 (`~/.ssh`)** — passe `--ssh-auth` (usa `~/.ssh/authorized_keys`) ou `--authorized-keys <arquivo>` no `yukon-host`. Linhas padrão `ssh-ed25519` (entradas não-Ed25519 como `ssh-rsa` são ignoradas sem erro) e chaves legadas em hex de 64 caracteres são suportadas, com recarregamento automático a cada conexão sem precisar reiniciar o host. No `yukon-viewer`, `~/.ssh/id_ed25519` é detectada automaticamente (ou passe `-i <caminho>`), incluindo chaves protegidas por passphrase.
- **Allowlist de Hosts no Rendezvous** — `yukon-server --auth-hosts <arquivo>` aceita chaves públicas `ssh-ed25519` e hex de 64 caracteres; o `yukon-host` só gera `host.key`/`host.pub` (permissão `0600` no Unix) quando `--server` ou `--key-dir` é utilizado.

## Estrutura do Projeto

```text
yukon/
├── crates/yukon-proto/   # Framing binário compartilhado, payloads e criptografia E2E em Rust puro
├── crates/yukon-server/  # Registro em memória DashMap e binário de relay TCP zero-copy
├── crates/yukon-host/    # Captura de tela, codificador H.264, injeção de entrada e agente host
└── crates/yukon-viewer/  # Interface nativa winit + softbuffer, decodificador OpenH264 e Smart Connect
.make/                    # Scripts de build, testes, qualidade, cross-compilation e smoke test
docs/                     # Guias técnicos (docs/protocol.md, docs/architecture.md)
Makefile                  # Orquestrador de tarefas na raiz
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
