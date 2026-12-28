# NX Bridge

Seamless integration between Nintendo Switch and Windows with a virtual drive, wireless file transfer, and safe save data management.

> **NX Bridge is in early development. There is no release to install yet.**

NX Bridge は開発初期段階です。利用できるリリースはまだありません。

## Documentation

- [Getting started: installing, updating and removing](docs/getting-started.md) ([日本語](docs/getting-started.md#はじめに))
- [Save data: what can be backed up, and how it is protected](docs/save-data.md) ([日本語](docs/save-data.md#セーブデータ))

## Building from source

### Switch system module

Requires Docker and Git Bash.

```
sh switch/mbedtls/fetch.sh
docker run --rm -v "${PWD}:/work" -w /work/switch/sysmodule devkitpro/devkita64@sha256:1fc388c3a0d34bd2045a6dadcb1020e069d5f876a187fd705de14b4440c00282 make
```

The output is `switch/sysmodule/nx-bridge.nsp`.

### Windows components

Requires Windows 11, a current stable Rust toolchain with the Visual Studio C++ build tools, and Git Bash.

```
sh switch/mbedtls/fetch.sh
cargo test --manifest-path windows/Cargo.toml
```

Tests that create a real drive need [WinFsp](https://github.com/winfsp/winfsp) and run only when you add `-- --include-ignored`.

## License

NX Bridge is available under the [MIT License](LICENSE).

The virtual drive uses [WinFsp - Windows File System Proxy, Copyright (C) Bill Zissimopoulos](https://github.com/winfsp/winfsp).

NX Bridge is not affiliated with or endorsed by Nintendo.
