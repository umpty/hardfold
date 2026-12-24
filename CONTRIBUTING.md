# Contributing

This project follows the [umpty handbook](https://github.com/umpty/handbook). Read `process.md` there before the first change.

```sh
make check
```

runs the lint, tests and audit of CI. `make fmt` formats. A change is ready when `make check` passes.

## Requirements

- Rust through [rustup](https://rustup.rs); the toolchain is pinned in `rust-toolchain.toml`
- make
- `make setup` installs the remaining tools

## Deviations

- There is no Windows build. The safety of this tool rests on inodes, on exchanging two names in one step and on comparing permissions, and all three work differently there. The program does not compile on other platforms than Linux and macOS.
