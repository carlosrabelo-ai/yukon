# Yukon

Ultra-lightweight native Rust remote desktop suite with direct IP and rendezvous/relay connectivity.

## Highlights

- Pure-Rust end-to-end encryption using Ed25519, X25519, and ChaCha20-Poly1305
- Direct IP-to-IP streaming plus optional rendezvous and zero-copy relay fallback
- Ultra-lightweight native binaries with zero OpenSSL or external FFmpeg dependencies

## Installation

### Build from Source

```bash
cargo build --manifest-path yukon/Cargo.toml --release
```

## License

This project is licensed under the MIT License — see [LICENSE](LICENSE) for details.
