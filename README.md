# gsm-secret-loader

Start an existing application with environment variables fetched from Google
Cloud Secret Manager. The application must already read those variables.
The launcher never writes a dotenv file.

```sh
secret-loader \
  --secret DB_PASSWORD=projects/my-project/secrets/db-password/versions/7 \
  --secret API_TOKEN=projects/my-project/secrets/api-token/versions/3 \
  -- /opt/orders/server --port 8080
```

Only put **references** on the command line. Use the names the application
already expects. The launcher replaces itself with the application, so the
supervisor tracks the same PID and receives the application's exit status.

Both implementations accept the same YAML file for secret references.
In a shared file, use Go-style durations such as `45s` or `1m30s`.

```yaml
# /etc/orders/secrets.yaml
timeout: 45s
secrets:
  DB_PASSWORD: projects/my-project/secrets/db-password/versions/7
  API_TOKEN: projects/my-project/secrets/api-token/versions/3
```

```sh
secret-loader --config /etc/orders/secrets.yaml -- /opt/orders/server --port 8080
```

## Install

Choose the transport and architecture for the VM.

| Transport | x86-64 asset | ARM64 asset |
| --- | --- | --- |
| Go with gRPC | `secret-loader-linux-amd64` | `secret-loader-linux-arm64` |
| Rust with REST over HTTPS | `secret-loader-rest-linux-amd64` | `secret-loader-rest-linux-arm64` |

Use the REST binary when the VM's network path requires HTTP/1.1.
Both binaries use TLS to reach `secretmanager.googleapis.com`.

Download the chosen binary and `SHA256SUMS` from the same release. Set
`binary` to the downloaded filename. The example uses Go on x86-64.
Both binaries install as `/usr/local/bin/secret-loader`.
[GitHub releases](https://github.com/mdsd-devops/gsm-secret-loader/releases)

```bash
set -euo pipefail
binary=secret-loader-linux-amd64
checksum="$(awk -v binary="$binary" '$2 == binary { print; count++ } END { if (count != 1) exit 1 }' SHA256SUMS)"
printf '%s\n' "$checksum" | sha256sum -c -
sudo install -m 0755 "$binary" /usr/local/bin/secret-loader
```

### Download in GitHub Actions

Copy the example to `.github/workflows/download-secret-loader.yml` in your
project, set `RELEASE_TAG` to a published version, and choose the asset for
**the VM** from the table above. On GitHub Enterprise Server, use a Linux
self-hosted runner with Bash, curl and GNU coreutils. Adjust `runs-on` to match
your runner labels. On GitHub.com, use `ubuntu-24.04` if a hosted runner can
reach the destinations needed by your job.
[Example download workflow](examples/download-secret-loader.yml)

Allow outbound HTTPS from the runner to `github.com` and
`release-assets.githubusercontent.com`. For a proxied runner, set
`HTTPS_PROXY` in the runner service environment and configure its CA trust
store for any TLS inspection.

Public release downloads require no GitHub token, App key, or GitHub Connect
for this download step. The workflow checks the binary against the release's
`SHA256SUMS`. To pin an independent digest, set `RELEASE_SHA256` to the
digest recorded when you approved the release. Later steps in the same job can use
`${{ steps.download.outputs.path }}` for the verified file path and
`${{ steps.download.outputs.sha256 }}` for its release checksum.

To deploy over SSH, copy the optional Ansible installer into your project.
It accepts either release binary on Linux x86-64 and ARM64. Configure the
service to launch `/opt/secret-loader/current/secret-loader` when using
the installer with its default path. The full example VM workflow targets
GitHub.com with Google Workload Identity Federation for its SSH key.
On GHES, use the download step with your project's deployment and credential
flow.
[VM deployment guide](deploy/README.md) · [VM workflow](examples/deploy-vm.yml)

## Build from source

### Go launcher

Use Go 1.27.5 or newer and run from the repository root. Set `arch=arm64`
to build for ARM64.

```sh
arch=amd64
go -C go test ./...
CGO_ENABLED=0 GOOS=linux GOARCH="$arch" go -C go build -trimpath -o "../bin/secret-loader-linux-$arch" .
```

### Rust launcher

The Rust REST launcher requires Rust 1.93 or newer. The Docker build runs
the tests and exports a static binary for the selected Linux architecture.
Set `arch=arm64` to build for ARM64.

```sh
arch=amd64
docker build --platform "linux/$arch" --output type=local,dest=rust/dist ./rust
```

The Docker build writes `rust/dist/secret-loader-rest`. To run the Rust tests
locally, use `cargo test --manifest-path rust/Cargo.toml --locked`.

## Publish a release

From the commit on `main` you want to release, push an annotated version tag.

```sh
git tag -a v0.1.0 -m "Release v0.1.0"
git push origin v0.1.0
```

The release workflow tests and publishes both implementations for Linux
x86-64 and ARM64 with one `SHA256SUMS` file and generated notes. Use a new
`vMAJOR.MINOR.PATCH` tag for each release.
[Release workflow](.github/workflows/release.yml)

## Configure a VM

Enable the Secret Manager API and create the required secret versions.
Grant a dedicated service account the Secret Manager Secret Accessor role
(`roles/secretmanager.secretAccessor`) on each required secret.
[Secret Manager access control](https://cloud.google.com/secret-manager/docs/access-control)

The VM needs trusted CA certificates and HTTPS access to Secret Manager
and the endpoints used by its credential source. A service account key
typically uses `oauth2.googleapis.com`. Set `HTTPS_PROXY` in the service
environment if required, and use `NO_PROXY` for destinations that use a
direct route, such as an accessible metadata server. Use the VM's trusted
CA store if the path performs TLS inspection. Private routing must resolve
and reach the same Google API endpoints. The VM itself only needs access to
GitHub.com if it downloads the binary directly.

### Compute Engine with an attached service account

Attach the service account to the VM with the
[`cloud-platform` access scope](https://cloud.google.com/secret-manager/docs/access-secret-version).
Use the command at the top of this page. The Google client uses
[Application Default Credentials (ADC)](https://cloud.google.com/docs/authentication/application-default-credentials).
Keep other ADC sources off the VM so the attached identity is selected.
This works without Workload Identity Federation (WIF) or a key file.

### VM without an attached identity or WIF

If your organization permits service account keys, provision a trusted Google
service account JSON key through your VM's credential management system.
Pass only the path to the launcher.

```sh
secret-loader \
  --service-account-file /run/credentials/orders.service/gcp-key.json \
  --secret DB_PASSWORD=projects/my-project/secrets/db-password/versions/7 \
  -- /opt/orders/server --port 8080
```

`--service-account-file` selects the launcher's credentials before ADC.
The file must be a service account key. If it cannot be used, startup fails
without trying another identity. The launcher leaves any existing
`GOOGLE_APPLICATION_CREDENTIALS` setting for the application unchanged.
If the VM already uses WIF or another ADC source, omit the flag.

**The key is a long-lived credential.** Keep it out of Git, images, dotenv
files and command arguments. Restrict read access to the service user and root.
The application runs as that user and can also read the file. Rotate the key
separately from the secrets it unlocks.

### systemd example

For an existing service running as an unprivileged user, copy its original
command and arguments after `--`. On systems that support
[`LoadCredentialEncrypted=`](https://systemd.io/CREDENTIALS/), provision
the encrypted credential with the name `gcp-key.json`. systemd makes the
decrypted file available in the unit's credentials directory (`%d`).

```ini
[Service]
LoadCredentialEncrypted=gcp-key.json:/etc/credstore.encrypted/gcp-key.json
ExecStart=
ExecStart=/usr/local/bin/secret-loader \
    --service-account-file %d/gcp-key.json \
    --secret DB_PASSWORD=projects/my-project/secrets/db-password/versions/7 \
    --secret API_TOKEN=projects/my-project/secrets/api-token/versions/3 \
    -- /opt/orders/server --port 8080
Restart=on-failure
RestartSec=15s
LimitCORE=0
```

For an attached service account or WIF, remove both the
`LoadCredentialEncrypted=` and `--service-account-file` lines.
For a YAML configuration, replace the `--secret` lines with
`--config /etc/orders/secrets.yaml`. Keep the configuration root-owned and
readable by the service user, for example mode `0640` with the service group.
Remove old secret-bearing `Environment=` and `EnvironmentFile=` settings and
deployed dotenv files. Preserve unrelated settings the app requires. Reload
systemd, restart the service and check readiness without printing the environment.

## Behavior

- Repeat `--secret` once per variable. Use a global Secret Manager resource
  name with a project ID or number and a positive version number or `latest`.
  Pin versions for predictable rollbacks. Restart to pick up changes.
- All mappings are required. Each name must be unique and match
  `[A-Za-z_][A-Za-z0-9_]*`. Mapped values override inherited ones. Existing
  values never serve as a fallback. Other environment entries pass through.
- The launcher preserves whitespace and newlines. Empty values, NUL bytes,
  missing or incorrect CRC32C checksums, and read errors prevent startup.
- `--config FILE` reads a single YAML document with a `secrets` map and an
  optional `timeout`. It combines with `--secret` and rejects duplicate
  environment names across both sources, unknown fields, anchors, aliases,
  merge keys and files over 1 MiB.
- `--timeout 30s` sets the shared loading timeout (default 30 seconds).
  An explicit flag overrides the YAML timeout. Everything after `--` goes
  directly to the application. If a child shell needs to expand an injected
  variable, quote its command so the parent shell leaves the expansion to it.

| Launcher exit | Meaning |
| --- | --- |
| 1 | Client initialization, secret access or payload validation failed |
| 2 | Invalid arguments |
| 126 | Command cannot be executed |
| 127 | Command not found |

**Runtime exposure matters.** Child processes inherit the secrets. Debug
endpoints, environment logging, dumps and privileged inspection can expose
them. Confirm that your policy permits runtime environment variables.
See the [design and rollout plan](DESIGN.md) for tradeoffs and rotation.

## Development

Run the Go development commands in `go/`.

```sh
go build -o ../bin/secret-loader .
go mod tidy -diff
go mod verify
gofmt -l .
go test ./...
go vet ./...
golangci-lint run ./...
go run golang.org/x/vuln/cmd/govulncheck@v1.11.0 ./...
```

CI checks pull requests and pushes to `main` using the Go version declared in
`go/go.mod`. Use golangci-lint v2.14.0 with the repository configuration, which
enables revive and gosec alongside the standard linters.

Go tests exercise secret loading against an in-memory gRPC service. Rust tests
cover YAML, timeout handling, and an HTTP/1.1 REST request to a local server.
Both suites use synthetic data and run without Google Cloud credentials.
