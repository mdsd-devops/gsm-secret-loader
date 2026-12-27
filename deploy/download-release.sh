#!/usr/bin/env bash
set -euo pipefail

repository=${1:?expected OWNER/REPOSITORY}
tag=${2:?expected a release tag}
asset=${3:?expected a release asset name}

if [[ ! "$repository" =~ ^[a-zA-Z0-9-]+/[a-zA-Z0-9._-]+$ ||
      ! "$tag" =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ||
      ! "$asset" =~ ^secret-loader(-rest)?-linux-(amd64|arm64)$ ]]; then
  echo "Expected a GitHub repository, a version tag such as v0.1.0, and a supported Linux asset." >&2
  exit 2
fi

destination="$(mktemp -d "${RUNNER_TEMP:?missing runner temporary directory}/secret-loader.XXXXXX")"
base="https://github.com/$repository/releases/download/$tag"
cd "$destination"

curl --fail --silent --show-error --location --retry 3 --max-time 60 \
  --proto '=https' --proto-redir '=https' --output "$asset" "$base/$asset"
curl --fail --silent --show-error --location --retry 3 --max-time 60 \
  --proto '=https' --proto-redir '=https' --output SHA256SUMS "$base/SHA256SUMS"

checksum="$(awk -v asset="$asset" '$2 == asset { print; count++ } END { if (count != 1) exit 1 }' SHA256SUMS)"
printf '%s\n' "$checksum" | sha256sum -c -
install -m 0755 "$asset" secret-loader
{
  printf 'path=%s/secret-loader\n' "$destination"
  printf 'sha256=%s\n' "${checksum%% *}"
} >> "${GITHUB_OUTPUT:?missing step output file}"
