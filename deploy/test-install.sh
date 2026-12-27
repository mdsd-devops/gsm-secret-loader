#!/usr/bin/env bash
set -euo pipefail

work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
root="$work/secret-loader"
export ANSIBLE_REMOTE_TEMP="$work/ansible"
export ANSIBLE_STDOUT_CALLBACK=default
digest=$(sha256sum bin/secret-loader | cut -d' ' -f1)
case "$(uname -m)" in
  x86_64) arch=amd64 ;;
  aarch64) arch=arm64 ;;
  *) echo "Unsupported rehearsal architecture" >&2; exit 1 ;;
esac
play=(ansible-playbook -i 'localhost,' -c local deploy/install.yml -e "install_root=$root" -e "target_arch=$arch")

"${play[@]}" --check -e "expected_sha256=$digest"
test ! -e "$root"

blocked_root="$work/blocked"
mkdir -p "$blocked_root/current"
if "${play[@]}" --check -e "install_root=$blocked_root" -e "expected_sha256=$digest" > "$work/blocked.log" 2>&1; then
  echo "Preflight accepted a directory at the current release path" >&2
  exit 1
fi
grep -Fq 'The current release path must be missing or a symbolic link.' "$work/blocked.log"
test -d "$blocked_root/current"
test ! -e "$blocked_root/releases"

"${play[@]}" -e "expected_sha256=$digest"
test "$(readlink "$root/current")" = "$root/releases/$digest"
cmp bin/secret-loader "$root/current/secret-loader"

"${play[@]}" -e "expected_sha256=$digest" | tee "$work/repeat.log"
grep -Eq 'changed=0([[:space:]]|$)' "$work/repeat.log"

if "${play[@]}" -e "expected_sha256=wrong" > "$work/mismatch.log" 2>&1; then
  echo "An unexpected binary was accepted" >&2
  exit 1
fi
grep -Fq 'source.stat.checksum == expected_sha256' "$work/mismatch.log"
test "$(readlink "$root/current")" = "$root/releases/$digest"
