# Starting legacy services with Secret Manager

## Decision

Use a short-lived launcher for Linux VM services that already accept
credentials through environment variables. Change the service's start command.
Keep secret values in Google Cloud Secret Manager and fetch them on each start.
Deployment configuration maps environment names to Secret Manager versions.
VMs without a managed identity can also specify a service account key path.

This satisfies the requirement to keep secret values out of deployed dotenv
files and source control. It assumes policy permits secrets in process memory
and the runtime environment. An application that insists on opening a file,
overrides the environment from a file, or logs its configuration needs separate
work before migration.

Google's [Secret Manager best practices](https://cloud.google.com/secret-manager/docs/best-practices)
recommend direct API access where possible. That lets an application limit
exposure to the components that need a credential and refresh it while running.
The launcher accepts wider exposure to preserve compatibility with existing
applications. Shell scripts that export secrets also introduce quoting, tracing
and newline handling risks. A service that writes an environment file would
leave another copy to protect and clean up.

## Implementations

| Launcher | Source | Secret Manager transport | Minimum build toolchain |
| --- | --- | --- | --- |
| Go | `go/` | gRPC over TLS | Go 1.27.5 |
| Rust | `rust/` | REST over HTTPS with HTTP/1.1 support | Rust 1.93 |

Use the Rust launcher on VM network paths that require HTTP/1.1. Both
implementations use the same flags, YAML schema, and installation command.
Use Go-style durations such as `45s` or `1m30s` in shared configurations.
Each release contains both builds for Linux x86-64 and ARM64 and one checksum
manifest. [Release filenames and installation](README.md#install)

## Startup contract

1. The supervisor starts the launcher as the application's Unix user. Each
   `--secret ENV=projects/PROJECT/secrets/ID/versions/VERSION` specifies one
   required value. A literal `--` separates launcher flags from the application
   and its arguments. Only global secrets are supported. Pin numerical versions
   for releases. The explicit `latest` alias is also accepted. For services with
   many secrets, `--config FILE` supplies the same mappings from a YAML file
   (`secrets:` map of names to references, optional `timeout:`). The file holds
   references only. It merges with any `--secret` flags under the same rules,
   and an explicit `--timeout` overrides the file.
2. Validate all mappings, reject duplicate environment names and resolve the
   executable using the original PATH before contacting Google. Use absolute
   executable paths in production. The command, mappings and inherited
   environment are trusted deployment inputs.
3. Create a Google Secret Manager client for the selected transport with
   the explicit service account key file or Application Default Credentials
   (ADC).
   Call `AccessSecretVersion` sequentially for each distinct
   reference. Reuse its value within this start, including for `latest`. Use
   one shared timeout (30 seconds by default) for client creation and reads,
   including client retries. Go enforces the deadline with a context. Rust
   uses Tokio and shuts down its runtime without waiting on background resolver
   work. Sequential reads keep startup request rates low. Size the timeout
   for the number of secrets.
4. Require a nonempty payload with a matching CRC32C checksum. Preserve all
   bytes including whitespace and trailing newlines. Reject NUL bytes, which
   Unix cannot represent in the environment. Replace any inherited values for
   mapped names in the app's environment. Leave unrelated entries alone.
5. Replace the launcher using Go's `syscall.Exec` or Rust's `CommandExt::exec`.
   The app takes over the same PID, working directory and standard streams.
   The supervisor sends signals directly to it and sees its exit status.
   No shell interprets the values and no parent shell environment is modified.

Any failed read, invalid payload or expired context prevents startup, even if a
value already exists in the environment. There is no persistent cache or
fallback. Diagnostics identify the affected variable and failure category.
Do not emit payloads, raw API errors or the application argument list.
Oversized arguments and environment blocks can cause the OS to reject exec.

## Identity and exposure

- With `--service-account-file PATH`, the launcher accepts a service account
  JSON key. The launcher trusts the operator to supply an authentic file.
  An invalid file or failed authentication stops startup without retrying
  with ADC. The launcher
  never sets `GOOGLE_APPLICATION_CREDENTIALS` or passes the flag to the app.
- Without the flag, the client uses ADC. An inherited
  `GOOGLE_APPLICATION_CREDENTIALS` path can point to a key or WIF configuration
  and is inherited by the app like any other environment setting.
- On Compute Engine attach a dedicated user-managed service account with the
  `cloud-platform` access scope. Grant `roles/secretmanager.secretAccessor`
  on only the required secrets. The launcher needs no listing or write access.
  Keep other ADC sources off the VM so they cannot take precedence. Where
  supported, [Workload Identity Federation](https://cloud.google.com/iam/docs/workload-identity-federation)
  lets external workloads use ADC without a long-lived private key.
- When neither option is available, a service account key requires a separate
  trusted delivery mechanism before Secret Manager can be accessed. Use this
  mode only where policy permits keys. Prefer an encrypted systemd credential
  or a restricted runtime mount. Never bundle the key in a deployment.
  The app shares the launcher's Unix identity and can read the same file.
  Rotate by delivering a new key, restarting and verifying the service, then
  disabling and deleting the old key. Follow Google's
  [key management guidance](https://cloud.google.com/iam/docs/best-practices-for-managing-service-account-keys).
- Treat the VM as a trust boundary. Other workloads able to use the same
  metadata identity can request the same secrets. Use separate VMs for
  workloads with different trust levels. Protect the unit, executable and
  mappings, including any `--config` file, against edits by the service user.
  Mapping a secret to a loader or interpreter control variable can change how
  the process executes.
- Secret references are visible in deployment metadata. Keep values out of
  command lines. The running app, its children, privileged users and some
  same-user processes can read its environment. Isolate Unix service users,
  restrict debugging and core dumps, protect swap, and keep environment dumps
  and verbose transport logging out of diagnostics. The launcher cannot
  prevent the application or host from persisting secrets.

## Rollout and rotation

1. Enable the API, provision the identity and check network access to Google
   APIs. Test on a staging VM with a disposable secret and the same service
   configuration. Verify readiness without printing the value. Check that an
   inaccessible version prevents the application from starting.
2. Migrate one instance first. Remove legacy file loading and secret-bearing
   deployment artifacts. Rotate any credentials previously committed or
   exposed. Removing a file does not remove it from history.
3. For rotation, create a new enabled version, update the reference and
   restart instances in batches. Keep the old credential valid until healthy.
   Roll back by restoring the previous reference and restarting. Disable the
   old version and retire the old credential after rollout. Disabling a version
   cannot remove a value already held by a running process.
4. Monitor startup failures and Secret Manager Data Access audit logs where
   enabled. Authentication or API outages block new starts. Use supervisor restart
   backoff and keep healthy instances running during an outage. Separate
   secrets have no atomic multi-read snapshot. Pin related versions together.
