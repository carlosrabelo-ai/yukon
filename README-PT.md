# Yukon

Suíte nativa e ultraleve de acesso remoto em Rust com suporte a conexão direta por IP e servidor de registro/relay.

## Destaques

- Criptografia ponta a ponta em Rust puro usando Ed25519, X25519 e ChaCha20-Poly1305
- Conexão direta IP-para-IP com suporte opcional a servidor de rendezvous e relay zero-copy
- Binários nativos ultraleves sem OpenSSL nem FFmpeg externo

## Instalação

### Compilar a partir do Código-Fonte

```bash
cargo build --manifest-path yukon/Cargo.toml --release
```

## Licença

Este projeto é licenciado sob a Licença MIT — veja [LICENSE](LICENSE) para detalhes.
