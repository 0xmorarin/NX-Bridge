# NX Bridge

Seamless integration between Nintendo Switch and Windows with a virtual drive, wireless file transfer, and safe save data management.

> **NX Bridge is in early development. There is no release to install yet.**

NX Bridge は開発初期段階です。利用できるリリースはまだありません。

## Building from source

### Switch system module

Requires Docker.

```
docker run --rm -v "${PWD}:/work" -w /work/switch/sysmodule devkitpro/devkita64@sha256:1fc388c3a0d34bd2045a6dadcb1020e069d5f876a187fd705de14b4440c00282 make
```

The output is `switch/sysmodule/nx-bridge.nsp`.

### Windows components

Requires Windows 11 and a current stable Rust toolchain.

```
cargo test --manifest-path windows/Cargo.toml
```

## License

NX Bridge is available under the [MIT License](LICENSE).

NX Bridge is not affiliated with or endorsed by Nintendo.
