# Yukon

Suíte nativa e ultraleve de acesso remoto em Rust com streaming direto IP-para-IP, conectividade opcional via servidor de rendezvous e relay zero-copy, modo serviço gerenciado para laboratórios e Painel de Controle local embutido.

*[Read in English](README.md)*

## Destaques

- Criptografia ponta a ponta em Rust puro usando troca efêmera X25519, HKDF-SHA256 e AEAD ChaCha20-Poly1305 — autenticada por senha simples no host ou por chaves OpenSSH Ed25519 existentes (`~/.ssh`)
- Operação direta IP-para-IP em redes LAN e VPN sem necessidade de infraestrutura externa
- Servidor opcional de registro sem banco de dados e relay TCP zero-copy cego usando `DashMap` em memória
- Smart Connect testa endpoints diretos com timeout estrito de 400 ms antes de acionar fallback automático para relay
- Captura nativa de desktop em Linux Wayland (xdg-desktop-portal + PipeWire), Linux DRM/KMS sem pop-up (linear + DMA-BUF GPU-tiled via `dlopen`), Linux X11 (MIT-SHM + RandR) e Windows DXGI com seleção multi-monitor entre sistemas
- Captura de tela e codificação H.264 sob demanda que permanecem ociosas com zero uso de CPU quando não há viewers conectados
- Modo serviço gerenciado protegido por administrador (`systemd` no Linux e Windows Service via Win32 SCM) com bloqueio de entrada `--view-only` e hash SHA-256 com salt para senha admin (`--hash-password`)
- Painel Web de Controle embutido em Rust puro (`0.0.0.0:4096` por padrão) para troca de monitor ao vivo, alternância entre somente visualização e controle remoto, rotação de senha do viewer e desligamento autenticado
- Viewer nativo com `winit` e `softbuffer`, preservação de proporção com letterbox, entrada normalizada e interceptação local de atalhos
- Binários nativos otimizados e stripados com OpenH264 estático e zero dependências de OpenSSL, FFmpeg, Electron ou WebView

## Pré-requisitos

- **Toolchain Rust (1.85+)** — obrigatório para compilar a partir do código-fonte (`rustup`, `cargo`, `rustfmt`, `clippy`)
- **mingw-w64** *(opcional)* — necessário para cross-compilation Windows `x86_64-pc-windows-gnu` (`sudo apt install mingw-w64`)

## Instalação

### Compilar a partir do Código-Fonte

```bash
make build-linux
```

Isso gera três binários Linux release stripados em `target/release/`:

- `target/release/yukon-server`
- `target/release/yukon-host`
- `target/release/yukon-viewer`

Instale em `~/.local/bin` (padrão), defina `PREFIX` para um prefixo personalizado, ou instale em `/usr/local/bin` com `make install-system` (`sudo` apenas se necessário). A instalação para todo o sistema via pacotes Debian (`/usr/bin`) usa pacotes `.deb` individuais (`yukon-server`, `yukon-host`, `yukon-viewer`) instalados manualmente via `dpkg`:

```bash
make install
make uninstall
make install-system     # Instala os binários em /usr/local/bin (sudo apenas se necessário)
make uninstall-system   # Remove os binários de /usr/local/bin
make package            # Gera pacotes .deb em dist/
sudo dpkg -i dist/yukon-host_*_*.deb      # ou yukon-viewer / yukon-server
```

### Cross-Compilation para Windows

```bash
rustup target add x86_64-pc-windows-gnu
make build-windows
make package-windows
```

Isso compila `target/release/{yukon-server,yukon-host,yukon-viewer}.exe` e gera três arquivos `.zip` para Windows em `dist/windows/` (`yukon-host` inclui `install-service.ps1` e `host.conf.example`).

## Uso

### Modo Direto IP-para-IP

#### Início Rápido com Senha no Host (Sem Arquivos de Chave)

1. Salve as opções no `host.conf` (`~/.config/yukon/host.conf`, ou `/etc/yukon/host.conf` como `root`) e inicie o agente host com `--listen` (padrão `0.0.0.0:4095`, Painel Web `0.0.0.0:4096`). Chamar `yukon-host` sem argumentos mostra o `--help`; flags de configuração sem `--listen` gravam no `host.conf` e saem; com `--listen`, gravam e executam:

```bash
yukon-host --password "minha-senha-lan" # grava psk:<64-hex> no host.conf e sai
yukon-host --listen                     # inicia o host carregando o host.conf (padrão 0.0.0.0:4095)
```

Em desktops Wayland interativos (ex.: GNOME/KDE), o `yukon-host` abre `xdg-desktop-portal` + PipeWire estritamente sob demanda quando um viewer conecta e fecha a sessão do portal assim que o viewer desconecta — sem exibir indicador de compartilhamento no tray enquanto ocioso, e clicar no indicador para parar o compartilhamento desconecta o viewer ativo mantendo o `yukon-host` online para futuras conexões.

2. Conecte diretamente a partir do viewer (solicita a senha no terminal sem exibir os caracteres, ou aceita `--password` / `YUKON_PASSWORD`):

```bash
yukon-viewer --ip 192.168.1.50:4095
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

### Modo Gerenciado / Sala de Aula e Painel de Controle Local

Para máquinas sem supervisão, laboratórios e salas de aula onde usuários comuns não devem encerrar o `yukon-host` nem fechar diálogos de compartilhamento do Wayland, execute o `yukon-host` como serviço do sistema com `--managed` e o Painel de Controle embutido (`0.0.0.0:4096` por padrão, ou `--control-listen 127.0.0.1:4096` / `off`).

#### 1. Gerar o Hash com Salt da Senha de Administrador

```bash
yukon-host --hash-password
# Admin password: ********
# sha256:<salt-32-hex>:<digest-64-hex>
```

#### 2. Instalar como Serviço `systemd` no Linux (DRM/KMS Sem Pop-up no Wayland/X11)

Quando executado como `root`, `--capture auto` seleciona automaticamente a captura Linux DRM/KMS sem pop-up (`/dev/dri/card*`) e injeção de entrada via `/dev/uinput` — funcionando tanto em Wayland quanto em X11, sem diálogo nem ícone de compartilhamento:

```bash
make build-linux && make package
sudo dpkg -i dist/yukon-host_*_*.deb
sudo install -d -m 0700 /etc/yukon
sudo install -m 0600 packaging/linux/host.conf.example /etc/yukon/host.conf
# Edite /etc/yukon/host.conf com a senha de viewer e o hash admin_password
sudo install -m 0644 packaging/linux/yukon-host.service /etc/systemd/system/yukon-host.service
sudo systemctl daemon-reload
sudo systemctl enable --now yukon-host.service
```

#### 3. Instalar como Serviço do Windows (`--service`)

Execute em um prompt PowerShell elevado como Administrador:

```powershell
Copy-Item .\yukon-host.exe "C:\Program Files\Yukon\yukon-host.exe"
.\packaging\windows\install-service.ps1 -BinaryPath "C:\Program Files\Yukon\yukon-host.exe"
# Edite C:\ProgramData\Yukon\host.conf com suas senhas e reinicie o serviço:
Restart-Service YukonHost
```

#### 4. Usar o Painel Web de Controle Local Embutido

Abra `http://<ip-do-host>:4096` (ou `http://127.0.0.1:4096`) em qualquer navegador (funciona 100% offline, sem recursos externos):

- Acompanhe o status ao vivo (endereço de escuta, viewers ativos, backend de captura, resolução atual e modo).
- Desbloqueie os controles administrativos com a senha de administrador (emite cookie de sessão `HttpOnly; SameSite=Strict`; tentativas incorretas sofrem atraso de 500 ms).
- Troque o monitor ativo ao vivo (`0`, `1`, ... ou `all` no X11) sem desconectar viewers.
- Alterne em tempo real entre **Somente visualização (View-Only)** e **Permitir controle de teclado e mouse**, rotacione a senha de viewer ou pare o serviço com segurança. Fechar a aba do navegador nunca encerra o `yukon-host`.

Automação por CLI/script também é suportada pelo cabeçalho `X-Yukon-Admin-Password`:

```bash
curl -s http://127.0.0.1:4096/api/status
curl -s -X POST http://127.0.0.1:4096/api/config \
  -H "X-Yukon-Admin-Password: sua-senha-admin" \
  -H "Content-Type: application/json" \
  -d '{"selected_monitor":"1","allow_input":false}'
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

### Arquivo de Configuração (`--config <caminho>`)

O `yukon-host` carrega automaticamente `~/.config/yukon/host.conf` (ou `/etc/yukon/host.conf` como `root`, ou `%ProgramData%\Yukon\host.conf` no Windows) se existir, ou um `--config <caminho>` explícito. Flags de configuração (`--password`, `--view-only`, `--fps`, `--bitrate`, etc.) são gravadas no `host.conf`: sem `--listen` apenas gravam e saem; com `--listen [ip:port]` gravam e executam o host. Consulte `packaging/linux/host.conf.example` e `packaging/windows/host.conf.example`:

```ini
listen = 0.0.0.0:4095
password = psk:<64-hex>
admin_password = sha256:<salt>:<digest>
control_listen = 0.0.0.0:4096
managed = true
view_only = true
capture = auto
monitor = 0
fps = 30
bitrate = 2000000
```

### Autenticação e Opções de Captura

- **Senha no Host** — configurada via `--password <segredo>` (gravada automaticamente criptografada como `psk:<64-hex>` no `host.conf`), `password = psk:<64-hex>` no `host.conf` ou variável `YUKON_PASSWORD`. Quando nenhuma senha ou chave é informada no modo interativo, uma senha efêmera `xxxx-xxxx` é gerada automaticamente na inicialização (`--managed` exige autenticação explícita). A senha nunca trafega em texto puro pela rede e tentativas inválidas sofrem atraso de 500 ms no host.
- **Chaves OpenSSH Ed25519 (`~/.ssh`)** — passe `--ssh-auth` (usa `~/.ssh/authorized_keys`) ou `--authorized-keys <arquivo>` no `yukon-host`. Linhas padrão `ssh-ed25519` (entradas não-Ed25519 como `ssh-rsa` são ignoradas sem erro) e chaves legadas em hex de 64 caracteres são suportadas com recarregamento automático a cada conexão. No `yukon-viewer`, `~/.ssh/id_ed25519` é detectada automaticamente (ou passe `-i <caminho>`), incluindo chaves protegidas por passphrase.
- **Senha de Administrador** — configurada via `--admin-password` (gravada automaticamente como hash `sha256:<salt>:<digest>` no `host.conf`), `admin_password` no `host.conf` ou `YUKON_ADMIN_PASSWORD`. Protege os endpoints mutáveis do Painel de Controle (`POST /api/config`, `POST /api/shutdown`) com verificação em tempo constante e atraso de 500 ms em falhas.
- **Seleção de Captura e Monitor** — `--capture auto|drm|wayland|x11` e `--monitor <índice|all>` escolhem o backend de captura e o monitor alvo; `--view-only` inicia com mouse e teclado remotos bloqueados mantendo o vídeo ativo.
- **Allowlist de Hosts no Rendezvous** — `yukon-server --auth-hosts <arquivo>` aceita chaves públicas `ssh-ed25519` e hex de 64 caracteres; o `yukon-host` só gera `host.key`/`host.pub` (permissão `0600` no Unix) quando `--server` ou `--key-dir` é utilizado.

## Estrutura do Projeto

```text
yukon/
├── Cargo.toml            # Manifesto do workspace
├── Makefile              # Makefile do componente delegando para ../.make/*.sh
├── crates/yukon-proto/   # Framing binário compartilhado, payloads e criptografia E2E em Rust puro
├── crates/yukon-server/  # Registro em memória DashMap e binário de relay TCP zero-copy
├── crates/yukon-host/    # Captura DRM/Wayland/X11/DXGI, codificador, entrada, Painel de Controle e serviço SCM
└── crates/yukon-viewer/  # Interface nativa winit + softbuffer, decodificador OpenH264 e Smart Connect
.cargo/config.toml        # Direciona a saída de build do Cargo para target/ na raiz
target/                   # Saída de build (target/debug/, target/release/, ignorado no git)
packaging/                # Unidade systemd Linux, instalador PowerShell Windows Service e exemplos host.conf
.make/                    # Scripts de build, testes, qualidade, instalação, pacote .deb, cross-compilation e smoke test
docs/                     # Guias técnicos (docs/protocol.md, docs/architecture.md)
Makefile                  # Orquestrador de tarefas na raiz
```

Consulte [Protocolo e Criptografia](docs/protocol.md) e [Arquitetura do Sistema](docs/architecture.md) para detalhes do formato binário e do design interno.

## Desenvolvimento

```bash
make setup            # Baixa as dependências dos crates
make build            # Compila os binários Linux (debug) em target/debug/
make build-linux      # Compila os binários Linux (release) em target/release/
make build-windows    # Faz cross-compilation Windows (release) em target/release/
make check            # Faz verificação de tipos com cargo check
make test             # Executa testes unitários e de integração do workspace
make fmt              # Formata o código do workspace com rustfmt
make lint             # Executa clippy com -D warnings
make quality          # Executa rustfmt, clippy (-D warnings), testes e auditorias de dependências
make install          # Instala os binários Linux em ~/.local/bin (requer make build-linux prévio)
make uninstall        # Remove os binários Linux de ~/.local/bin
make install-system   # Instala os binários Linux em /usr/local/bin (requer make build-linux prévio)
make uninstall-system # Remove os binários Linux de /usr/local/bin
make package          # Gera pacotes .deb Linux em dist/ (requer make build-linux prévio)
make package-windows  # Gera pacotes .zip Windows em dist/windows/ (requer make build-windows prévio)
make smoke            # Executa teste smoke ponta a ponta nos binários release Linux
make clean            # Remove target/ e dist/
```

## Licença

Este projeto é licenciado sob a Licença MIT — veja [LICENSE](LICENSE) para detalhes.
