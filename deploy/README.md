# Deploy secret-loader to a Linux VM

Use the optional Ansible playbook to install a verified launcher on a
single Linux VM. The playbook checks the target architecture and binary
digest, then updates a `current` symlink. Configure the application
separately using the [usage guide](../README.md).

## Install a release binary

Copy `deploy/install.yml` and `deploy/requirements.txt` into your project
if you run the installer from a project repository.

1. Download the Go or Rust binary for the VM from a pinned GitHub release
   and verify it with that release's `SHA256SUMS`. In CI, use the verified
   binary path from your download step.
2. On the Ansible controller, use Python 3.13 or later. Install the
   dependencies with `python3 -m pip install -r deploy/requirements.txt`
   in a virtual environment. The controller needs SSH access to the VM. Use an existing
   deployment identity and provision the VM's independently verified host
   key in the controller's `known_hosts`.
3. On the VM, provision an installation directory writable by the SSH user,
   such as `/opt/secret-loader`. The playbook can also create that directory
   if the user can write to its parent. The VM needs Python 3.9 or later
   and an SSH account with a writable Ansible temporary directory.
4. Save your local inputs in `install-vars.json`. Use the digest from the
   verified release manifest. Use `arm64` for an ARM64 VM.

   ```json
   {
     "binary": "/path/to/the/verified/secret-loader-linux-amd64",
     "expected_sha256": "<digest from SHA256SUMS>",
     "target_arch": "amd64",
     "install_root": "/opt/secret-loader"
   }
   ```

5. Run preflight using your hostname and SSH user. The `current` path
   must be absent or a symlink.

   ```sh
   ansible-playbook -i 'vm.example.com,' -u deploy \
     --ssh-common-args='-o BatchMode=yes -o StrictHostKeyChecking=yes' \
     deploy/install.yml --extra-vars @install-vars.json --check
   ```

6. After preflight succeeds, run the same command with `--check` removed.
   Use `/opt/secret-loader/current/secret-loader` in the application's start
   command when using the default install path. Use the corresponding
   `current/secret-loader` path for a custom directory. The SSH user can
   replace that binary, so grant deploy access to identities you trust to
   update the application.

Each release lives under `releases/<sha256>/secret-loader`. The installer
verifies the copy and runs `--help` before activating it. Identical releases
can be installed repeatedly. For rollback, point `current` to a previously
verified release and restart the application through its supervisor.

## Start with systemd

Copy the app's original command and arguments after `--` in a service
drop-in. For a VM using a Google service account JSON key, provision an
encrypted credential named `gcp-key.json`. systemd exposes its decrypted
file in the unit's credentials directory (`%d`).

```ini
[Service]
LoadCredentialEncrypted=gcp-key.json:/etc/credstore.encrypted/gcp-key.json
ExecStart=
ExecStart=/usr/local/bin/secret-loader \
    --service-account-file %d/gcp-key.json \
    --config /etc/orders/secrets.yaml \
    -- /opt/orders/server --port 8080
Restart=on-failure
RestartSec=15s
LimitCORE=0
```

- If you used the Ansible installer, point `ExecStart` at `/opt/secret-loader/current/secret-loader` or your custom install path.
- For ADC, omit `LoadCredentialEncrypted=` and `--service-account-file`.
- Keep the YAML root-owned and readable by the service user, for example mode `0640` with the service group.
- Remove old secret-bearing `Environment=` and `EnvironmentFile=` settings and deployed dotenv files. Reload systemd, restart the service, and check readiness.

## Rehearse on a Linux controller

Install the same Ansible dependencies and run from the secret-loader source checkout.
The rehearsal uses a native Linux binary, a local connection, and a
temporary installation directory.

```sh
mkdir -p bin
CGO_ENABLED=0 go -C go build -trimpath -o ../bin/secret-loader .
bash deploy/test-install.sh
```

## Deploy a published version from GitHub.com Actions

Copy the workflow into your project's `.github/workflows/` and copy
`deploy/download-release.sh`, `deploy/install.yml`, and
`deploy/requirements.txt` into its `deploy/` directory. Take all four files
from the same Git revision.

The [Deploy staging VM workflow](../examples/deploy-vm.yml)
downloads a binary and `SHA256SUMS` from a pinned GitHub Release, then
checks the digest before authenticating to the VM. The dedicated Linux
runner needs outbound HTTPS to `github.com` and
`release-assets.githubusercontent.com`,
plus DNS and SSH access to the VM. It can run on a VM, bare metal, or a
container platform. Set `VM_RUNNER` to its dedicated runner label as a
repository variable. The job skips dispatch until the label is configured.

Use the official public release repository or set the repository variable
`SECRET_LOADER_RELEASE_REPOSITORY` to the `OWNER/REPOSITORY` of a trusted
public mirror with the same release asset names.

Provision Bash 4.4 or later, Python 3.13 or later, OpenSSH, `sha256sum` and
curl, plus the Ansible version pinned in `deploy/requirements.txt`, on that runner.
Put the preinstalled `ansible-playbook` and `python3` on the runner's PATH.

Set up a GitHub environment named `vm-stg` with a deployment branch rule
for your repository's default branch. The example connects directly over
SSH on port 22. For a host that uses a jump server or custom port, use the
playbook with your project's SSH configuration.

| GitHub environment variable | Value |
| --- | --- |
| `VM_HOST` | One staging DNS name or IPv4 address |
| `VM_KNOWN_HOSTS` | An independently verified OpenSSH known_hosts entry for the VM |
| `VM_SSH_USER` | An unprivileged deployment account on the VM |
| `VM_INSTALL_ROOT` | Optional install directory. Defaults to `/opt/secret-loader` |
| `VM_ASSET` | Release binary for the VM architecture and transport. Defaults to `secret-loader-linux-amd64` |
| `VM_SSH_KEY_VERSION` | Numeric Secret Manager version for the SSH private key, such as `projects/PROJECT/secrets/SSH_KEY/versions/1` |
| `GCP_IDENTITY_PROVIDER` | Google Workload Identity provider for GitHub Actions |
| `GCP_SERVICE_ACCOUNT` | Deployment service account with access to the SSH key secret |

Authorize the matching SSH public key for `VM_SSH_USER`. The workflow uses
GitHub OIDC to fetch the deployment key on the runner, then connects using
SSH with host-key checking. The VM's application identity is configured
separately.

For GitHub.com, configure a Google Workload Identity provider for the
GitHub Actions issuer `https://token.actions.githubusercontent.com`.
Restrict provider admission to your repository, default branch, and
`vm-stg` environment. Grant the admitted workflow
`roles/iam.workloadIdentityUser` on the deployment service account. Grant
that account `roles/secretmanager.secretAccessor` on the SSH key secret.
Allow the runner to reach `sts.googleapis.com`, `iamcredentials.googleapis.com`
and `secretmanager.googleapis.com` over HTTPS. Use the runner's proxy environment
if required by the network.
[Google Cloud setup for GitHub Actions](https://cloud.google.com/iam/docs/workload-identity-federation-with-deployment-pipelines)

Open **Actions → Deploy staging VM → Run workflow** on the default branch. Leave
**Install** unchecked for the first run and enter a published tag such as
`v0.1.1`. The successful preflight summary lists the verified tag, asset,
and SHA-256 digest. To activate those same bytes, dispatch again with the
same tag and asset, copy the summary digest into `release_sha256`, and
check **Install**. The workflow verifies that digest before fetching SSH
credentials. Repeat the process with an earlier tag to roll back. You can
also supply an independently verified digest during preflight.
