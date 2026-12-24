#!/usr/bin/env bash
set -euo pipefail

output=$1
records=.github/notices
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
touch "$work/order"
status=0

texts() {
  if [ -f "$1" ]; then
    echo "$1"
  elif [ -d "$1" ]; then
    (cd "$1" && find . -maxdepth 2 -type f \( -ipath './licen[cs]e*' -o -ipath './copying*' -o -ipath './copyright*' \
      -o -ipath './notice*' -o -ipath './third*party*' \)) | LC_ALL=C sort | while IFS= read -r file; do
      echo "$1/${file#./}"
    done
  fi
}

bundled() {
  if [ -d "$1" ]; then
    (cd "$1" && find . -mindepth 2 \( -iname 'test*' -o -iname 'example*' -o -iname 'bench*' -o -iname 'contrib' -o -iname 'doc*' \
      -o -iname 'programs' -o -iname 'fuzz*' -o -name node_modules -o -name .git \) -prune -o \
      -type f \( -iname 'licen[cs]e*' -o -iname 'copying*' -o -iname '*.licen[cs]e' -o -iname '*.licen[cs]e.*' \) ! -name '*.go' ! -name '*.rs' ! -name '*.py' -print) | LC_ALL=C sort |
      while IFS= read -r file; do
        echo "$1/${file#./}"
      done
  fi
}

while IFS=$'\t' read -r name version license source copyright; do
  record="$records/${name//[^A-Za-z0-9._-]/-}.txt"
  : > "$work/text"
  found=$(texts "$source")
  if [ -f "$record" ]; then
    found=$record
  elif ! grep -qivE '/(notice|third)[^/]*$' <<< "$found" || [ -z "$found" ]; then
    standard=
    while IFS= read -r choice; do
      if [ -z "$standard" ] && [ -f "$records/$choice.txt" ] && { [ "$choice" = Apache-2.0 ] || [ -n "$copyright" ]; }; then
        standard="$records/$choice.txt"
      fi
    done <<< "${license// OR /$'\n'}"
    if [ -z "$standard" ]; then
      echo "no license text of $name $version ($license) was found. Read it at its source and put it in $record" >&2
      status=1
      continue
    fi
    if [ -n "$copyright" ]; then
      printf '%s\n\n' "$copyright" > "$work/text"
    fi
    found=$(printf '%s\n%s' "$standard" "$found")
  fi
  found=$(printf '%s\n%s' "$found" "$(bundled "$source" | grep -vxFf <(printf '%s\n' "$found") || true)")
  while IFS= read -r file; do
    if [ -n "$file" ]; then
      LC_ALL=C sed $'1s/^\xef\xbb\xbf//' "$file" | tr -d '\r' >> "$work/text"
      echo >> "$work/text"
    fi
  done <<< "$found"
  sum=$(git hash-object --stdin < "$work/text")
  if [ ! -f "$work/$sum.text" ]; then
    mv "$work/text" "$work/$sum.text"
    echo "$sum" >> "$work/order"
  fi
  version=${version#-}
  echo "$name${version:+ $version} ($license)" >> "$work/$sum.names"
done < <(tr -d '\r')

if [ "$status" != 0 ]; then
  exit "$status"
fi
{
  if [ -s "$work/order" ]; then
    echo "This program contains the software below, each part under its own license."
  else
    echo "This program contains no software of others."
  fi
  while IFS= read -r sum; do
    printf '\n%s\n' "================================================================================"
    LC_ALL=C sort -u "$work/$sum.names"
    printf '\n'
    cat "$work/$sum.text"
  done < "$work/order"
} > "$output"
