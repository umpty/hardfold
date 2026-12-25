<img src=".github/logo.svg" width="72" height="72" alt="">

# hardfold

Finds duplicate files in directory trees and safely replaces them by hard links.

## Install and update

```sh
curl -fsSL https://raw.githubusercontent.com/umpty/install/main/install.sh | sh -s -- hardfold
```

Run the same command again to update. With Homebrew: `brew install umpty/tap/hardfold` and `brew upgrade`.

## Usage

```sh
hardfold find Pictures
```

```
3 files of 2.3 MiB, 4.7 MiB reclaimable
  Pictures/2019/beach.jpg
  Pictures/backup/beach.jpg
  Pictures/phone/IMG_2041.jpg
```

Nothing is changed. To see what linking would do, and then do it:

```sh
hardfold link --dry-run Pictures
hardfold link Pictures
```

`link` asks before it starts. In a script, `--yes` answers. More examples:

```sh
hardfold find --min-size 1M --exclude .git --exclude '*.tmp' .
hardfold find --json /srv/backup
hardfold link --yes --quiet /srv/backup
```

`hardfold help find` and `hardfold help link` describe every option and the JSON output. `hardfold completions <shell>` prints a completion script and `hardfold man` the manual page.

### What makes linking safe

- Both files are compared byte by byte immediately before they are linked.
- The new link and the duplicate exchange names in one step, so the name exists at every moment. The replaced file is then checked once more, and put back if it changed.
- Files with another owner, permissions, flags, access control list or extended attributes are left alone, and the output says so:

  ```
  left alone Pictures/backup/hill.jpg with other permissions than Pictures/2019/hill.jpg
  ```

- A file that has a name outside the paths you give is never cut loose from it.
- Symbolic links are not followed, other file systems are not entered, and empty files are left out.

### What to know about hard links

- Linked files are one file with several names. A program that changes the file in place changes it under each name. Most editors write a new file instead, which ends the link.
- They share one modification time, that of the oldest copy. `--same-time` links only files that agree on it.
- A program that has a file open for writing while it is replaced goes on writing to the replaced one. Do not link files that are in use, such as databases and logs.
- A file that is saved in the very instant it is replaced can show its old content for a few milliseconds, before the new one is put back.
- It needs a file system that has hard links and can exchange two names in one step: APFS, ext4, XFS, Btrfs, F2FS and tmpfs do. On any other it says so and changes nothing.
- After `kill -9` or a power failure, a file whose name starts with `.hardfold-` can remain. The next `hardfold link` removes it when its content is where it belongs, and otherwise tells you which file it belongs to.

### Speed

100,000 files of 2.2 GB in total, most of them in the cache, on an Apple M4 Max. Median of ten runs or more in turns, on macOS while the machine was busy with other work:

| | Linux | macOS | Memory on macOS |
|---|---|---|---|
| hardfold find | 0.44 s | 3.6 s | 89 MB |
| fclones 0.35 | 1.7 s | 3.2 s | 74 MB |
| jdupes 1.31, one run | | 11.8 s | 19 MB |

For a few large files that are in the cache, fclones is about four times faster, because hardfold uses a cryptographic hash. On a disk with moving parts use `--threads 1`.

## Development

```sh
make check
```

See [CONTRIBUTING.md](CONTRIBUTING.md). `cargo bench` measures the budgets in [docs/brief.md](docs/brief.md).

## License

[MIT](LICENSE)
