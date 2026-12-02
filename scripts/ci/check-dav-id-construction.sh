#!/usr/bin/env bash
# Fail if provider-caldav builds a DAV id any way but from a `DavHref`.
#
# Every id the CalDAV and CardDAV adapter hands out is one canonical href
# (`docs/design/canonical-dav-hrefs.md`). The public id types are plain string newtypes, so nothing
# in their types says a string is canonical; inside the crate the only way to make one is a
# wrapper in `dav_ids.rs`, built from a `DavHref`. This script is the second net: it refuses the
# public constructors anywhere else in the crate's sources, so a new site that spells an id by
# hand fails here rather than in a host's store.
#
#     scripts/ci/check-dav-id-construction.sh
#
# Exempt:
#   - `dav_ids.rs`, the one file that builds ids (the wrappers, and the scope key of an id that
#     does not read);
#   - test files (`*_tests.rs`, `test_support.rs`) and everything from a file's first
#     `#[cfg(test)]` on, where a test writes the id it expects;
#   - a line that ends in `// dav-id: exempt <reason>` (a reason is required), for a literal that is
#     not an engine id (the fuzz entry point's fixed names).
#
# "From the first `#[cfg(test)]`" means one that is followed, past any further attributes, by a
# `mod`: a test module. A `#[cfg(test)]` on a function or an item does not end the scan.
set -euo pipefail

# Every way to make an id type or a provider key from something that is not a DavHref: `try_from`
# and `new` on each id type, `ProviderKey` itself, `.try_into()` (which can be any of them), and
# `From<&str>` style `.into()` is not offered by these types.
IDS='EventId|ContactId|CalendarId|AddressBookId|DavCollectionId|SharedAccountId'
PATTERN="($IDS)::(try_from|new\\b|from_str)|ProviderKey::(new|try_from|from_str)|\\.try_into\\(\\)"
fail=0

while IFS= read -r file; do
  case "$file" in
    */dav_ids.rs | */test_support.rs | *_tests.rs) continue ;;
  esac
  # Everything before the first `#[cfg(test)]`, numbered; `lib.rs` declares its test modules
  # among its other modules, so it is read whole.
  cut='/^#\[cfg\(test\)\]/ { pend = 1; next } pend && /^#\[/ { next } pend && /^(pub(\([a-z]+\))? )?mod / { exit } { pend = 0 }'
  case "$file" in */lib.rs) cut='' ;; esac
  hits=$(awk "$cut"' { printf "%d:%s\n", NR, $0 }' "$file" |
    grep -E "$PATTERN" | grep -Ev '// dav-id: exempt .+$' || true)
  if [ -n "$hits" ]; then
    while IFS= read -r hit; do
      printf '  %s:%s\n' "$file" "$hit"
    done <<<"$hits"
    fail=1
  fi
done < <(git ls-files 'crates/provider-caldav/src/*.rs')

if [ "$fail" -ne 0 ]; then
  echo "ERROR: a DAV id is built by hand in the line(s) above." >&2
  echo "Build it from a DavHref through a wrapper in provider-caldav/src/dav_ids.rs" >&2
  echo "(docs/design/canonical-dav-hrefs.md)." >&2
  exit 1
fi

echo "OK: every DAV id in provider-caldav is built from a DavHref."
