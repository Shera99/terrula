#!/usr/bin/env bash
# Builds release archives for macOS, Linux and Windows on a Mac, into dist/.
# Needs only rustup: Linux links with Rust's own linker, and the Windows import
# libraries come from the official rust-mingw component (checksum verified).
set -euo pipefail
cd "$(dirname "$0")/.."

mac=(aarch64-apple-darwin x86_64-apple-darwin)
linux=(x86_64-unknown-linux-musl aarch64-unknown-linux-musl)
windows=x86_64-pc-windows-gnu
version=$(cargo pkgid | sed 's/.*[#@]//')
cargo_home=${CARGO_HOME:-$HOME/.cargo}

rustup target add "${mac[@]}" "${linux[@]}" "$windows"

# Flags are joined with 0x1f because the project path may contain spaces.
# Remapping keeps the builder's home folder out of the published binaries.
flags() {
  local IFS=$'\x1f'
  printf '%s' "--remap-path-prefix=$cargo_home=/cargo${IFS}--remap-path-prefix=$PWD=/terrula${*:+$IFS$*}"
}

mingw_libs() {
  local rust name dir base
  rust=$(rustc --version | cut -d' ' -f2)
  name=rust-mingw-$rust-$windows
  dir=target/rust-mingw
  base=https://static.rust-lang.org/dist
  if [[ ! -d $dir/$name ]]; then
    mkdir -p "$dir"
    curl -sSfL -o "$dir/$name.tar.xz" "$base/$name.tar.xz"
    curl -sSfL -o "$dir/$name.tar.xz.sha256" "$base/$name.tar.xz.sha256"
    (cd "$dir" && shasum -a 256 -c "$name.tar.xz.sha256" >&2 && tar -xJf "$name.tar.xz")
  fi
  echo "$PWD/$dir/$name/rust-mingw/lib/rustlib/$windows/lib/self-contained"
}

export CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld
export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=rust-lld

targets=()
for t in "${mac[@]}" "${linux[@]}"; do targets+=(--target "$t"); done
CARGO_ENCODED_RUSTFLAGS=$(flags) cargo build --release --locked "${targets[@]}"

libs=$(mingw_libs)
CARGO_ENCODED_RUSTFLAGS=$(flags -Clinker-flavor=ld.lld -Clink-self-contained=yes "-Lnative=$libs") \
  cargo build --release --locked --target "$windows"

rm -rf dist
mkdir dist
for t in "${mac[@]}" "${linux[@]}" "$windows"; do
  name=terrula-$version-$t
  exe=terrula
  [[ $t == "$windows" ]] && exe=terrula.exe
  if strings -a "target/$t/release/$exe" | grep -qF "$HOME"; then
    echo "error: $t still contains the path $HOME" >&2
    exit 1
  fi
  mkdir "dist/$name"
  cp "target/$t/release/$exe" README.md LICENSE "dist/$name/"
  if [[ $t == "$windows" ]]; then
    (cd dist && zip -qrX "$name.zip" "$name")
  else
    # Numeric root owner: a tar header would otherwise carry the local user name.
    COPYFILE_DISABLE=1 tar --no-xattrs --uid 0 --gid 0 --uname '' --gname '' \
      -C dist -czf "dist/$name.tar.gz" "$name"
  fi
  rm -r "dist/$name"
done
(cd dist && shasum -a 256 -- *.tar.gz *.zip > SHA256SUMS)
ls -l dist
