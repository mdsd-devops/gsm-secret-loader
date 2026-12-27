#!/usr/bin/env bash
set -euo pipefail

repository=${1:?expected OWNER/REPOSITORY}
tag=${2:?expected a release tag}
asset=${3:?expected a release asset name}
expected_sha256=${4:-}

if [[ ! "$repository" =~ ^[a-zA-Z0-9-]+/[a-zA-Z0-9._-]+$ ||
      ! "$tag" =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ||
      ! "$asset" =~ ^secret-loader(-rest)?-linux-(amd64|arm64)$ ]]; then
  echo "Expected a GitHub repository, a version tag such as v0.1.0, and a supported Linux asset." >&2
  exit 2
fi
if [[ -n "$expected_sha256" && ! "$expected_sha256" =~ ^[a-f0-9]{64}$ ]]; then
  echo "The pinned SHA-256 digest must be 64 lowercase hexadecimal characters." >&2
  exit 2
fi

destination="$(mktemp -d "${RUNNER_TEMP:?missing runner temporary directory}/secret-loader.XXXXXX")"
base="https://github.com/$repository/releases/download/$tag"
cd "$destination"

curl --disable --fail --silent --show-error --location --retry 3 --max-time 120 \
  --proto '=https' --proto-redir '=https' --output "$asset" "$base/$asset"
curl --disable --fail --silent --show-error --location --retry 3 --max-time 30 \
  --proto '=https' --proto-redir '=https' --output SHA256SUMS "$base/SHA256SUMS"

checksum="$(awk -v asset="$asset" '$2 == asset { print; count++ } END { if (count != 1) exit 1 }' SHA256SUMS)"
digest=${checksum%% *}
if [[ ! "$digest" =~ ^[a-f0-9]{64}$ ]]; then
  echo "The release manifest must provide a 64-character lowercase SHA-256 digest." >&2
  exit 1
fi
if [[ -n "$expected_sha256" && "$digest" != "$expected_sha256" ]]; then
  echo "The release checksum does not match the pinned SHA-256 digest." >&2
  exit 1
fi
printf '%s\n' "$checksum" | sha256sum -c -
install -m 0755 "$asset" secret-loader
{
  printf 'path=%s/secret-loader\n' "$destination"
  printf 'tag=%s\n' "$tag"
  printf 'asset=%s\n' "$asset"
  printf 'sha256=%s\n' "$digest"
} >> "${GITHUB_OUTPUT:?missing step output file}"
