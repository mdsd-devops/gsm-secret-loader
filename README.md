# gsm-secret-loader

Start an existing Linux app with environment variables from Google Cloud
Secret Manager. Update the app's start command and keep secret values in
Secret Manager.

```mermaid
flowchart LR
    Release[GitHub Release] -->|binary| Runner[CI runner]
    Runner -->|deploys| Loader[secret-loader on the VM]
    Store[Secret Manager] -->|secret values at startup| Loader
    Loader -->|starts with env vars| App[App]
```

## Download in GitHub Actions

Add this step to your job.

```yaml
- uses: mdsd-devops/gsm-secret-loader@download-v1.0.0
  id: download
  with:
    version: v0.1.1
```

- `version` selects the binary release. `download-v1.0.0` pins the action code.
- `asset` defaults to `secret-loader-linux-amd64`. Pick a file for the **VM** from the table below.
- Optional `sha256` pins a digest from your trusted release approval record.
- Use `${{ steps.download.outputs.path }}` and `${{ steps.download.outputs.sha256 }}` in later steps in the same job.
- Use a Linux runner with Bash, curl, awk, and GNU coreutils. Allow HTTPS to `github.com` and `release-assets.githubusercontent.com`. Set `HTTPS_PROXY` and trust the proxy CA where needed.
- Import the action on GHES with GitHub Connect or a synced copy. The release download itself is public. [GHES setup](https://docs.github.com/en/enterprise-server@latest/admin/managing-github-actions-for-your-enterprise/managing-access-to-actions-from-githubcom/enabling-automatic-access-to-githubcom-actions-using-github-connect) · [Standalone workflow](examples/download-secret-loader.yml)

## Choose a binary

| Variant | x86-64 | ARM64 |
| --- | --- | --- |
| Go (gRPC) | `secret-loader-linux-amd64` | `secret-loader-linux-arm64` |
| Rust (REST over HTTPS) | `secret-loader-rest-linux-amd64` | `secret-loader-rest-linux-arm64` |

Use Rust if the VM's network requires HTTP/1.1. Download the binary and
`SHA256SUMS` from the same release. [GitHub releases](https://github.com/mdsd-devops/gsm-secret-loader/releases)

```bash
set -euo pipefail
binary=secret-loader-linux-amd64
checksum=$(awk -v binary="$binary" '$2 == binary { print; count++ } END { if (count != 1) exit 1 }' SHA256SUMS)
printf '%s\n' "$checksum" | sha256sum -c -
sudo install -m 0755 "$binary" /usr/local/bin/secret-loader
```

For SSH deployment, the Ansible example installs and activates a verified
release. [VM deployment guide](deploy/README.md)

## Start your app

- Enable Secret Manager and grant the service account `roles/secretmanager.secretAccessor` on each required secret. [Access control](https://cloud.google.com/secret-manager/docs/access-control)
- On Compute Engine, use an attached service account with the `cloud-platform` scope for Application Default Credentials (ADC). [ADC](https://cloud.google.com/docs/authentication/application-default-credentials)
- Give the VM access to `secretmanager.googleapis.com` and the endpoints used by its credentials. Set `HTTPS_PROXY` where required and use `NO_PROXY` for direct routes such as the metadata server.

Save this as `/etc/orders/secrets.yaml`. Each key under `secrets` is an
environment variable the app reads. Each value is a Secret Manager version
reference. Store the secret values in Secret Manager.

```yaml
timeout: 45s # optional
secrets:
  DB_PASSWORD: projects/my-project/secrets/db-password/versions/7
  API_TOKEN: projects/my-project/secrets/api-token/versions/3
```

Run this command on a VM with ADC.

```sh
secret-loader --config /etc/orders/secrets.yaml -- /opt/orders/server
```

If you use a service account JSON key, store it in a restricted file on the
VM and pass its path.

```sh
secret-loader \
  --config /etc/orders/secrets.yaml \
  --service-account-file /run/credentials/orders.service/gcp-key.json \
  -- /opt/orders/server
```

- Use `--secret NAME=REFERENCE` for a command-line mapping. The default loading timeout is 30 seconds.
- Pin secret versions and restart the app to pick up changes. Failed reads stop startup.
- The app and its child processes can read the injected values. Keep them out of logs. [Design and rotation](DESIGN.md) · [systemd example](deploy/README.md#start-with-systemd)

## Build from source

Go 1.27.5 or newer

```sh
go -C go test ./...
CGO_ENABLED=0 GOOS=linux GOARCH=amd64 go -C go build -trimpath -o ../bin/secret-loader .
```

Rust 1.93 or newer

```sh
cargo test --manifest-path rust/Cargo.toml --locked
docker build --platform linux/amd64 --output type=local,dest=rust/dist ./rust
```

Use `arm64` for ARM64 builds. Docker writes `rust/dist/secret-loader-rest`.
A new `vMAJOR.MINOR.PATCH` tag builds and publishes both variants.
[Release workflow](.github/workflows/release.yml)
