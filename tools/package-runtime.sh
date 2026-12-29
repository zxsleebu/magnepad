#!/usr/bin/env bash
# Collect just the three native binaries for packaging against a distribution's
# own shared libraries. ROOT_PREFIX optionally points at an unpacked Nix store.
set -euo pipefail
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
while IFS= read -r root; do
  [[ $root =~ ^/nix/store/[a-z0-9]{32}-[a-zA-Z0-9.+_-]+$ ]]
  dir=${ROOT_PREFIX:-}$root
  case ${root##*/} in
    *-niri-*) install -Dm755 "$dir/bin/niri" "$stage/bin/niri" ;;
    *-magnepad-model-*) install -Dm755 "$dir/lib/libmagnepad_model.so" "$stage/lib/libmagnepad_model.so" ;;
    *-magnepad-[0-9]*) install -Dm755 "$dir/bin/.magnepad-wrapped" "$stage/bin/magnepad" ;;
  esac
done < roots.txt
tar --owner=0 --group=0 --mtime=@1 -C "$stage" -cf - bin/niri bin/magnepad lib/libmagnepad_model.so \
  | zstd -T2 -12 -o magnepad-runtime-x86_64-linux.tar.zst
