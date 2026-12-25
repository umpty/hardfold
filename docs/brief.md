# Brief

| Field | Value |
|---|---|
| Size | tool |
| Blueprint | [cli.md](https://github.com/umpty/handbook/blob/main/blueprints/cli.md) |
| Stack | rust |
| Owner | ssl |

## Problem

Disks fill with copies of the same file: backups of backups, photo exports, build trees, datasets. Hard links give the space back without removing a name, but making them safely is hard. The files must be equal at the moment of linking, not when they were scanned. A hard link has one owner, one mode and one date, so linking can silently change who may read a file. And a file must never be missing, not even for a moment, because other programs are using the tree.

## Users

People with a large directory tree on Linux or macOS who are at home in a terminal: administrators of file and backup servers, developers, people with large media collections. They know what a hard link is.

## Prior art

The tools that were used were built and run on the same two trees: a small one with awkward files (hard links, a read-only copy, an older copy with an extended attribute, an unreadable file, a name with a line break) and one of 4000 files in 4 groups, watched by a second process that looked up every name while the tool was linking.

| Tool | Used or read | Gets right | Gets wrong | We take |
|---|---|---|---|---|
| fclones 0.35 | Used | Fastest. Groups by size, then prefix, then whole content, on all cores. JSON and a dry run | Links what an earlier report says is equal, without reading the files again. Renames the duplicate away before it makes the link: 142 of 4000 names were seen missing. Changes date, mode and extended attributes without saying so | The order of the stages, all cores |
| jdupes 1.31 | Used | Compares byte by byte. Checks for a changed file. Skips read-only files | One core. Also renames away first: 67 of 4000 names seen missing. Changes date and extended attributes without saying so. Prints a line break in a name as is | The comparison of bytes |
| dupe-krill 1.5 | Used | Makes the link next to the duplicate and renames it into place: no name was seen missing | One core, 5 times slower than fclones here. Ignores small files without saying which. Changes metadata without saying so | The rename into place |
| hardlink (util-linux) | Read, its manual | Leaves files alone whose owner, mode, date or attributes differ | Linux only, one core, no JSON | Comparing attributes by default |
| rmlint 2.11 | Read, its manual | The best list of traps in its manual. Writes a script to review | The user runs a script later, on files that may have changed | The list of traps, as tests |

## What makes this one worth using

It is the safest way to turn duplicates into hard links, and on trees of many files it is faster than the fastest finder on Linux, and about as fast on macOS:

1. Every pair is compared byte by byte immediately before it is linked, and the replaced file is checked once more after it was swapped out and before it is removed. If it changed, it is put back.
2. The name of a file exists at every moment, also when the program is killed. The next run finds what a killed one left. It removes the file when its content is where it belongs, and otherwise says which file it belongs to.
3. Files whose owner, permissions, flags, access control list or extended attributes differ are left alone, and the output says so.

## Stack

Rust: it ships as one binary to people without a toolchain, reads a lot of data on all cores and has to start instantly ([stack.md](https://github.com/umpty/handbook/blob/main/stack.md), step 3). Go was ruled out because the system calls that matter here (exchange of two names, calls relative to an open directory) are outside its standard library, and Python because of speed.

## Scope

- `hardfold find <path>...` lists groups of files with equal content, as text or JSON.
- `hardfold link <path>...` replaces duplicates by hard links, with a dry run and a confirmation, and cleans up after a run that was killed.
- Filters: a minimum size and names to exclude.

## Non goals

- Deleting or moving duplicates, symbolic links, copy on write clones.
- Similar but not equal files, images or music.
- A cache of hashes between runs, a daemon, a graphical interface.
- Undoing links.
- Windows, see Deviations.

## Updates

One command installs and updates it on Linux and macOS, with the umpty installer or Homebrew. Nothing is stored between runs, so there is nothing to migrate.

## Budgets

On the reference machine, an Apple M4 Max with an internal disk. `cargo bench` runs the measurements.

| Budget | Target | Measured by |
|---|---|---|
| Start, 99th percentile of 200 runs of `--version` | under 50 ms | `benches/budgets.rs` |
| `find` on 100,000 files, warm cache | not slower than fclones on Linux, within a quarter of it on macOS | `benches/budgets.rs`, which also runs fclones when it is installed |
| Resident memory of `find` on 100,000 files | under 150 MB | `benches/budgets.rs` |

## Entry points

| Input | Defended against |
|---|---|
| Arguments | Parsed into types before anything is read. Sizes that overflow and more than 256 threads are refused |
| Directory entries | Symbolic links are never followed below a named path. Devices, pipes and sockets are never opened. A directory reached twice is read once. File systems other than the one of a named path are not entered |
| File names | Any bytes. Escaped in text for people, exact in JSON |
| File content | Read in blocks and never interpreted. Compared by a cryptographic hash, and byte by byte before linking |
| Files named like a temporary link | A run holds a lock on the directory while its temporary link is there, so a link of a running program is left alone, also when that runs in another container. The name says which files it was made for. It is removed only when the file it was made for, or the kept one, has the same bytes and attributes, checked once more right before. Anything else may be a newer version that somebody saved: it is reported and stays |
| A tree that others can change during the run | Every file is opened relative to its open directory and checked against the device, inode, size and times seen in the scan. A swapped file or directory is reported and left alone |
| Files kept in the cloud (macOS) | Not opened, because reading would download them |

Out of scope: network file systems, which may show an old state of a file. A folder that a virtual machine shares with its host, where neither sees the locks of the other: a run on one side can end the temporary link of a run on the other, which then reports a problem and loses nothing. The lower layers of a container image, where a file gets a new inode with its first link and is reported as changed. And a program that has a duplicate open for writing at the moment of the swap and writes to it later. Its writes go to the file that was replaced, as with every program that saves by renaming. The same holds for a program that writes through a memory mapping, which the file times show late. A program that changes a file and then sets its old modification time in the microseconds of the swap is not noticed. On macOS a file that was written seconds before a power cut can be lost with the cache of the drive, linked or not.

## Choices

- **A cryptographic hash.** Equal hashes have to mean equal files, also when someone made the files to deceive, because the output of `find` is used to decide what to delete. The price is that a few large files that are in the cache already take about four times as long as in fclones, which uses a faster hash without that property. On trees of many files the difference disappears in the time that opening them takes.
- **One thread per processor, and at most 8.** More threads slow each other down in the kernel: with 100,000 small files on Linux, 16 threads on 16 processors were ten times slower than 8. A plain loop over scoped threads is the one model of concurrency. A pool that steals work was tried: it nests one file inside another on the stack, and overflowed it.
- **A wait of up to 20 ms** before a file that was modified just now is compared, or 2 seconds where the file system stores whole seconds only. Without it a second change within the same clock step would not show.
- **No swap, no link.** Where a file system cannot exchange two names in one step, such as HFS+ and most network file systems, nothing is linked. Renaming over the duplicate works everywhere, but a version that is saved between the check and the rename would be lost. The answer of the system is not enough: on a folder that Docker Desktop shares with a container it reports an exchange and renames the one over the other. So a run first exchanges two names of its own in every directory, and looks at the result.
- **A file with a name outside the paths, or with one that cannot be replaced, is kept or left alone.** Replacing its other names frees nothing and parts them from that one.

## Deviations

- **No Windows build.** The checks this tool is built on (inode, exchange of two names, permissions as one comparable value) work differently there, and a safety claim that was never tested on a platform is not made.
- **`find` exits 0 when it finds duplicates.** It makes a list and does not judge, so finding something is not a failure.

## Done

- A tree with every awkward case from the prior art study is linked with no name missing at any moment and no attribute changed without a message.
- A file changed at any point during the run is never lost, shown by tests that change it at each step.
- Ctrl-C during linking leaves every file complete and no temporary file. After `kill -9` every file is complete, and the next run removes the temporary ones.
- `find` on 100,000 files meets its budget.
- Every option, exit code and JSON field is documented and tested.
