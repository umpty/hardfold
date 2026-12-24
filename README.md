<img src=".github/logo.svg" width="72" height="72" alt="">

# hardfold

Finds duplicate files in directory trees and safely replaces them by hard links.

Not released yet.

## Install and update

Linux and macOS:

```sh
curl -fsSL https://raw.githubusercontent.com/umpty/install/main/install.sh | sh -s -- hardfold
```

Windows:

```powershell
& ([scriptblock]::Create((irm https://raw.githubusercontent.com/umpty/install/main/install.ps1))) -Name hardfold
```

Run the same command again to update. With Homebrew: `brew install umpty/tap/hardfold` and `brew upgrade`.

## Usage

```sh
hardfold
```

## Development

```sh
make check
```

See [CONTRIBUTING.md](CONTRIBUTING.md).

## License

[MIT](LICENSE)
