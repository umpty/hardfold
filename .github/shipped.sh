#!/usr/bin/env bash
set -euo pipefail

if ! cargo metadata --locked --no-deps --format-version 1 | jq -e 'any(.packages[].targets[]; .kind | index("bin"))' > /dev/null; then
  exit 0
fi

targets=()
for target in {x86_64,aarch64}-{unknown-linux-gnu,unknown-linux-musl,apple-darwin,pc-windows-msvc}; do
  targets+=(--target "$target")
done
crates=$(cargo tree --workspace --locked --edges normal,no-proc-macro "${targets[@]}" --prefix none --format '{p}' |
  tr -d '\r' | awk 'NF { print $1 "@" substr($2, 2) }' | sort -u | jq -R . | jq -s .)
cargo metadata --locked --all-features --format-version 1 | jq -r --argjson crates "$crates" '
  .packages[]
  | select(.source and (.name + "@" + .version | IN($crates[])))
  | (.manifest_path | gsub("\\\\"; "/") | rtrimstr("/Cargo.toml")) as $directory
  | [
      .name,
      .version,
      .license // "see below",
      $directory + (if .license_file then "/" + .license_file else "" end),
      if .authors == [] then "" else "Copyright (c) " + (.authors | map(sub(" *<.*"; "")) | join(", ")) end
    ]
  | @tsv'

mkdir -p target
perl -0pe 's/<(style|script).*?<\/\1>//gs; s/<[^>]*>//g; s/&lt;/</g; s/&gt;/>/g; s/&quot;/"/g; s/&#39;/\x27/g; s/&amp;/&/g; s/[ \t\r]+\n/\n/g; s/\n{3,}/\n\n/g' \
  "$(rustc --print sysroot)/share/doc/rust/COPYRIGHT-library.html" > target/standard-library.txt
printf 'Rust standard library\t%s\tApache-2.0 OR MIT\ttarget/standard-library.txt\t\n' "$(rustc --version | awk '{ print $2 }')"
