# Desktop Code Signing & Notarization Runbook

This runbook documents the production signing setup and verification workflow for
`.github/workflows/desktop-release.yml` and
`.github/actions/desktop-package-windows/action.yml`.

The release pipeline enforces a strict dual-platform gate:

- **Unsigned mode (`os_signed=false`)**: Allowed when **zero** Apple signing credentials and
  **zero** Azure Artifact Signing credentials are configured (and
  `DESKTOP_REQUIRE_OS_SIGNING` is not `true` on non-dry-run releases). macOS bundles are
  ad-hoc sealed (`identity: '-'`), Windows executables are unsigned, and Ed25519 update
  manifest signatures (`latest*.yml.sig`) remain active for metadata integrity only.
- **Official signed mode (`os_signed=true`)**: Active only when **both** Apple Developer ID +
  App Store Connect API Key credentials and Windows Azure Artifact Signing credentials are
  complete and valid. Partial or single-OS configurations fail closed in `preflight`.

Legacy Windows PFX (`WIN_CSC_CERT_B64`, `WIN_CSC_KEY_PASSWORD`) and legacy Apple ID
(`APPLE_ID`, `APPLE_APP_SPECIFIC_PASSWORD`, `APPLE_TEAM_ID`) signing paths are removed.

## 1. GitHub Environment `desktop-release`

All credential-reading jobs (`preflight`, `package`, `package-win-arm64`, and `publish`) bind
to the GitHub Actions Environment named `desktop-release`. Non-signing build jobs
(`build-web` and `build-win-arm64-host`) do not bind to the environment and never receive
signing credentials.

1. In GitHub, open **Settings -> Environments -> New environment** and create `desktop-release`.
2. Under **Deployment branches and tags**, select **Selected branches and tags** and add:
   - Tag pattern: `desktop-v*` (production tag releases)
   - Branch: `main` (manual `workflow_dispatch` runs, including `dry_run: true` validation)
3. Configure **Required reviewers** only if you want manual approval pauses before `preflight`,
   `package`, `package-win-arm64`, and `publish` execute.
4. Decide secret and variable scoping:
   - **Recommended (environment-scoped)**: Place all signing Secrets and Variables inside the
     `desktop-release` environment so only approved `desktop-v*` tags and `main` dispatches can
     read them.
   - **Repository-scoped fallback**: Environment jobs also inherit repository-level Secrets and
     Variables when not overridden inside `desktop-release`. Keep `DESKTOP_RELEASE_REPO` or
     `DESKTOP_REQUIRE_OS_SIGNING` at repository level only if shared across workflows; prefer
     environment scoping for signing keys and Entra ID credentials.

The environment binding gives GitHub Actions OIDC a single stable subject claim for Azure:

```text
repo:s1366560/agi-stack:environment:desktop-release
```

(If running from a fork or renamed repository, substitute the exact `<owner>/<repo>` slug.)

## 2. Azure Artifact Signing Setup (Windows `x64` & `arm64`)

Both `win32-x64` and `win32-arm64` are packaged and signed natively on `windows-2025` (x64)
via `.github/actions/desktop-package-windows/action.yml`. Native ARM64 Rust compilation and
ConPTY/vault tests stay on `windows-11-arm` (`build-win-arm64-host`).

Signing uses Windows SDK `signtool.exe` (`toolsets.winCodeSign: "1.1.0"`) plus Microsoft's
SHA-512-pinned `Microsoft.ArtifactSigning.Client` `1.0.151` (`bin/x64/Azure.CodeSigning.Dlib.dll`),
SHA-256 digest (`/fd SHA256`), and RFC 3161 timestamping (`http://timestamp.acs.microsoft.com`,
`/td SHA256`) via `scripts/desktop-win-azure-sign.mjs`.

### 2.1 Create Account, Identity Validation, and Certificate Profile

1. In the Azure Portal, create an **Artifact Signing** account (formerly Trusted Signing) in a
   supported region (for example `eastus`, `westus2`, or `westeurope`).
2. Record the regional **Endpoint URI** (must match
   `https://<region>.codesigning.azure.net`), e.g. `https://eus.codesigning.azure.net`, and the
   **Account Name**.
3. Under **Identity validations**, create and complete **Public Trust** validation for your
   organization or individual publisher identity. Wait until status is **Completed**.
4. Under **Certificate profiles -> Create**, create a **Public Trust** certificate profile bound
   to the validated identity. Record the exact **Certificate Profile Name**.
5. Copy the exact certificate **Subject** DN issued by the profile (you can also confirm it
   after your first signed dry-run using `Get-AuthenticodeSignature`).

### 2.2 Create Entra ID App Registration and Grant Signer RBAC

1. Open **Microsoft Entra ID -> App registrations -> New registration**.
   - Name: `agi-stack-desktop-signer` (or organization standard).
   - Supported account types: **Single tenant**.
   - No redirect URI is required.
2. Record:
   - **Directory (tenant) ID** -> `AZURE_TENANT_ID`
   - **Application (client) ID** -> `AZURE_CLIENT_ID`
3. Open your **Artifact Signing Account** (or the specific **Certificate Profile** for tighter
   scope) -> **Access control (IAM) -> Add role assignment**:
   - Role: **`Artifact Signing Certificate Profile Signer`**
   - Assign access to: **User, group, or service principal**
   - Member: `agi-stack-desktop-signer`
   - Do **not** grant broad Contributor/Owner roles on the subscription.

### 2.3 Configure Authentication Mode (OIDC Preferred vs Client Secret Fallback)

The pipeline selects auth mode automatically in `preflight`:

- **`oidc` mode (preferred, secretless)**: Active whenever `AZURE_CLIENT_SECRET` is unset.
  1. In **Entra ID -> App registrations -> `agi-stack-desktop-signer` -> Certificates & secrets
     -> Federated credentials -> Add credential**:
     - Federated credential scenario: **GitHub Actions deploying Azure resources**
     - Organization: `s1366560`
     - Repository: `agi-stack`
     - Entity type: **Environment**
     - GitHub environment name: `desktop-release`
     - Verify the generated Subject identifier matches:
       `repo:s1366560/agi-stack:environment:desktop-release`
     - Audience: `api://AzureADTokenExchange`
  2. The workflow runs `azure/login@v3` with `allow-no-subscriptions: true` (passing
     `subscription-id` only if `AZURE_SUBSCRIPTION_ID` is configured), writes
     `ExcludeCredentials` permitting only `AzureCliCredential` and
     `WorkloadIdentityCredential`, and unsets `AZURE_CLIENT_SECRET` before running
     `electron-builder`.
  3. Both `package` and `package-win-arm64` declare `permissions: { contents: read, id-token: write }`.
- **`client_secret` mode (optional fallback)**: Active whenever `AZURE_CLIENT_SECRET` is set.
  1. Create a client secret under **Certificates & secrets -> Client secrets** and store its
     Value in `AZURE_CLIENT_SECRET`.
  2. The workflow skips `azure/login@v3`, writes `ExcludeCredentials` permitting only
     `EnvironmentCredential`, and passes `AZURE_TENANT_ID`, `AZURE_CLIENT_ID`, and
     `AZURE_CLIENT_SECRET` strictly to the `electron-builder` packaging step.
  3. Track the secret expiration date and rotate before expiry.

## 3. Apple Developer ID & App Store Connect Setup (macOS `x64` & `arm64`)

`electron-builder` signs, notarizes, and staples `AGI Stack.app` (including embedded
`Contents/Resources/agistack-host` with Hardened Runtime and `--timestamp`), then builds the
Squirrel.Mac `.zip` and an unsigned `.dmg`. Immediately afterward,
`scripts/desktop-mac-notarize-dmg.mjs` signs the `.dmg` with `--force --timestamp` using an
ephemeral keychain, submits it via `xcrun notarytool submit --wait`, and runs
`xcrun stapler staple`.

### 3.1 Export Developer ID Application `.p12` (with G2 Intermediate)

1. Enroll in the **Apple Developer Program** with Account Holder or Admin access.
2. In **Apple Developer -> Certificates, Identifiers & Profiles -> Certificates**:
   - Create a **Developer ID Application** certificate (not "Apple Development" or "Mac App
     Distribution").
   - Download and install the certificate into macOS **Keychain Access** alongside its private
     key.
3. Ensure the **Developer ID Certification Authority - G2** intermediate certificate is
   installed in Keychain Access (download from Apple PKI if missing) so offline and clean-runner
   chain validation succeeds.
4. Select the **Developer ID Application** certificate (and its private key) plus the
   **Developer ID Certification Authority - G2** intermediate if exporting a chain, choose
   **File -> Export Items...**, select **Personal Information Exchange (.p12)**, and set a
   strong password.
   - Verify the exported `.p12` contains the private key and only one `Developer ID Application`
     signing identity (`scripts/desktop-mac-notarize-dmg.mjs` fails if 0 or >1 identities match).
5. Base64-encode the `.p12` without line wraps:

   ```bash
   # macOS
   base64 -i developer-id-application.p12 | tr -d '\n' > apple-cert.b64
   # Linux
   base64 -w0 developer-id-application.p12 > apple-cert.b64
   ```

6. Store the contents of `apple-cert.b64` in `APPLE_CERT_B64` and the export password in
   `APPLE_CERT_PASSWORD`. Delete local temporary `.p12` and `.b64` files once uploaded.

### 3.2 Create App Store Connect API Key (`.p8`)

1. Open **App Store Connect -> Users and Access -> Integrations -> App Store Connect API ->
   Team Keys**.
2. Click **Generate API Key** (name e.g. `AGI Stack Desktop Notarization`, access role:
   **Developer** is sufficient for notarization).
3. Record:
   - **Issuer ID** (UUID at top of page) -> `APPLE_API_ISSUER`
   - **Key ID** -> `APPLE_API_KEY_ID`
4. Download the one-time `AuthKey_<KEY_ID>.p8` file and base64-encode it:

   ```bash
   # macOS
   base64 -i AuthKey_<KEY_ID>.p8 | tr -d '\n' > apple-api-key.b64
   # Linux
   base64 -w0 AuthKey_<KEY_ID>.p8 > apple-api-key.b64
   ```

5. Store the encoded string in `APPLE_API_KEY_B64` (preferred). Alternatively, raw PEM content
   beginning with `-----BEGIN PRIVATE KEY-----` may be stored in `APPLE_API_KEY`; non-PEM values
   in `APPLE_API_KEY` fail closed in `preflight`.

## 4. GitHub Secrets & Variables Reference

Configure these under **Settings -> Environments -> `desktop-release`** (or repository level
where appropriate).

| Name | Kind | Required for `os_signed=true` | Notes |
| --- | --- | --- | --- |
| `APPLE_CERT_B64` | Secret | Yes | Base64-encoded Developer ID Application `.p12` (recommended with G2 intermediate). |
| `APPLE_CERT_PASSWORD` | Secret | Yes | Password protecting `APPLE_CERT_B64`. Passed via env var, never on CLI. |
| `APPLE_API_KEY_B64` | Secret | One of `_B64` or raw PEM | Preferred: base64-encoded App Store Connect `.p8` private key. |
| `APPLE_API_KEY` | Secret | Fallback if `_B64` unset | Raw multi-line PEM (`-----BEGIN PRIVATE KEY-----...`). Non-PEM fails closed. |
| `APPLE_API_KEY_ID` | Secret | Yes | App Store Connect API Key ID. |
| `APPLE_API_ISSUER` | Secret | Yes | App Store Connect API Issuer UUID. |
| `AZURE_TENANT_ID` | Secret | Yes | Microsoft Entra ID Tenant ID. |
| `AZURE_CLIENT_ID` | Secret | Yes | Entra ID App Registration Client ID with Signer RBAC role. |
| `AZURE_CLIENT_SECRET` | Secret | Optional | Unset = `oidc` mode (`azure/login@v3`). Set = `client_secret` mode (`EnvironmentCredential`). |
| `AZURE_SUBSCRIPTION_ID` | Secret | Optional | Passed to `azure/login@v3` only when non-empty; omitted otherwise with `allow-no-subscriptions: true`. |
| `AZURE_ARTIFACT_SIGNING_ENDPOINT` | Variable | Yes | Regional URI matching `^https://[a-z0-9-]+\.codesigning\.azure\.net/?$`. |
| `AZURE_ARTIFACT_SIGNING_ACCOUNT` | Variable | Yes | Azure Artifact Signing account name. |
| `AZURE_ARTIFACT_SIGNING_CERT_PROFILE` | Variable | Yes | Certificate profile name inside the signing account. |
| `DESKTOP_WINDOWS_PUBLISHER_NAME` | Variable | Yes | Expected Authenticode subject CN or DN(s). Mandatory when `os_signed=true`. See rules below. |
| `DESKTOP_UPDATE_SIGNING_KEY_B64` | Secret | Required for real release | Base64 PKCS#8 Ed25519 private key matching `apps/desktop/update-trusted-keys.json`. |
| `DESKTOP_RELEASE_REPO_TOKEN` | Secret | Required for real release | Token with write access to `DESKTOP_RELEASE_REPO`. |
| `DESKTOP_RELEASE_REPO` | Variable | Default `s1366560/agi-stack-releases` | Target GitHub Releases repository (`owner/repo`). |
| `DESKTOP_REQUIRE_OS_SIGNING` | Variable | Default `false` | Flip to `true` after first verified signed release so non-dry-run releases fail closed unless `os_signed=true`. |

### 4.1 `DESKTOP_WINDOWS_PUBLISHER_NAME` Format Rules

`DESKTOP_WINDOWS_PUBLISHER_NAME` is written directly into `app-update.yml` (`publisherName`)
and verified identically by CI (`scripts/desktop-verify-os-signature.mjs`) and runtime
`electron-updater@6.8.12` using RFC 2253 DN parsing (`scripts/lib/rfc2253-dn.mjs`).

- **Bare Common Name (exact match)**: Match `CN` exactly, case-sensitive. Do not use partial
  substrings.
  ```text
  Example Technologies Inc.
  ```
- **Full or partial Distinguished Name (recommended for strongest binding)**: Every `KEY=VALUE`
  attribute in the entry must equal the corresponding attribute parsed from
  `(Get-AuthenticodeSignature <file>).SignerCertificate.Subject`. Quote values containing commas
  per RFC 2253.
  ```text
  CN=Example Technologies Inc., O=Example Technologies Inc., L=San Francisco, S=California, C=US
  ```
- **Multi-value rotation format**: Separate multiple allowed subjects with newlines or `|`
  (trimmed and deduplicated in order by `parseWindowsPublisherNames`). Include both old and new
  subjects during a certificate/identity migration, ship one release so installed clients accept
  the new subject, then remove the old entry in a subsequent release.
  ```text
  CN=Example Technologies Inc., O=Example Technologies Inc., C=US|CN=Example Corp, O=Example Corp, C=US
  ```

## 5. End-to-End Verification Runbook

### 5.1 Run a Signed Dry-Run Dispatch

1. Trigger **Actions -> Desktop Release -> Run workflow** on `main` (leave `dry_run: true`,
   `channel: auto`, `release_version` blank to use `apps/desktop/package.json`).
2. Confirm job topology and statuses:
   - `preflight` outputs `os_signed=true` and expected `azure_auth_mode` (`oidc` or
     `client_secret`).
   - `build-win-arm64-host` passes ConPTY and vault tests on `windows-11-arm` and uploads
     `desktop-host-win32-arm64`.
   - `package` completes all 5 targets (`linux-x64`, `linux-arm64`, `darwin-x64`,
     `darwin-arm64`, `win32-x64`), including `Sign, notarize, and staple macOS DMG` on both
     macOS targets.
   - `package-win-arm64` packages and signs on `windows-2025` (x64) and passes
     `verify-packaged` and `desktop-verify-os-signature`.
   - `publish` verifies all 23 staged release files, Ed25519 `.sig` envelopes, and
     `SHA256SUMS.txt`, and reports `Normal OS Security Policy: ready`.
3. Download the dry-run summary/artifacts or test installers from a pre-release tag before
   enforcing `DESKTOP_REQUIRE_OS_SIGNING=true`.

### 5.2 Real-Machine macOS Acceptance Check (Quarantine + Gatekeeper + Stapler)

Download the signed `.dmg` (and/or `.zip`) onto a clean macOS 14+ machine (test both Apple
Silicon `arm64` and Intel `x64` if available):

```bash
DMG="AGI-Stack-<version>-mac-arm64.dmg"
# Simulate browser download quarantine attribute (never strip quarantine to bypass checks).
xattr -w com.apple.quarantine "0081;$(printf '%x' $(date +%s));Safari;" "$DMG"

# Verify code signature, Developer ID authority, timestamp, staple ticket, and Gatekeeper policy.
codesign --verify --verbose=2 "$DMG"
codesign -dvv "$DMG"
xcrun stapler validate "$DMG"
spctl --assess --type open --context context:primary-signature --verbose=4 "$DMG"

# Mount and inspect AGI Stack.app and embedded agistack-host.
hdiutil attach "$DMG" -nobrowse
APP="/Volumes/AGI Stack/AGI Stack.app"
codesign --verify --deep --strict --verbose=2 "$APP"
codesign -dvv "$APP/Contents/Resources/agistack-host"
xcrun stapler validate "$APP"
spctl --assess --type execute --verbose=4 "$APP"
hdiutil detach "/Volumes/AGI Stack"
```

Confirm:
- Every `spctl` command prints `accepted` with `source=Notarized Developer ID`.
- Both `codesign -dvv` outputs show `Authority=Developer ID Application:...` and a non-`none`
  `Timestamp=...`.
- Both `xcrun stapler validate` commands report `The validate action worked!`.
- Double-clicking the quarantined `.dmg`, dragging `AGI Stack.app` to `/Applications`, and
  launching completes without Gatekeeper warnings or "unidentified developer" dialogs.

### 5.3 Real-Machine Windows Acceptance Check (SmartScreen + Authenticode + Auto-Update)

On clean Windows 11 x64 and Windows 11 ARM64 machines (with SmartScreen enabled):

```powershell
$files = @(
  "$env:USERPROFILE\Downloads\AGI-Stack-Setup-<version>-x64.exe",
  "$env:LOCALAPPDATA\Programs\AGI Stack\AGI Stack.exe",
  "$env:LOCALAPPDATA\Programs\AGI Stack\resources\agistack-host.exe",
  "$env:LOCALAPPDATA\Programs\AGI Stack\resources\elevate.exe"
)
foreach ($f in $files) {
  $sig = Get-AuthenticodeSignature -LiteralPath $f
  [pscustomobject]@{
    Path = $f
    Status = $sig.Status
    Subject = $sig.SignerCertificate.Subject
    TimeStamper = $sig.TimeStamperCertificate.Subject
    Thumbprint = $sig.SignerCertificate.Thumbprint
  }
}

# Verify SHA-256 file digest and full certificate chain with Windows SDK signtool.exe
# (or File Explorer -> Properties -> Digital Signatures -> Details).
foreach ($f in $files) {
  signtool.exe verify /pa /all /v "$f"
}
```

Confirm:
- Every file reports `Status = Valid`, non-empty `TimeStamper`, non-empty `Thumbprint`, and
  `Subject` matching `DESKTOP_WINDOWS_PUBLISHER_NAME` exactly per RFC 2253 rules.
- `signtool.exe verify /pa /all /v` succeeds and reports a `sha256` file digest for each file.
- Running the downloaded installer shows your verified publisher name in Windows SmartScreen /
  UAC prompts (note: new Azure Artifact Signing certificates build SmartScreen reputation over
  time, though Publisher identity appears immediately instead of "Unknown publisher").
- Installing version N and checking for updates to version N+1 succeeds with zero
  `ERR_UPDATER_INVALID_SIGNATURE` errors, verifying `app-update.yml` `publisherName` and the
  detached Ed25519 manifest signature end to end.

### 5.4 Lock In Required OS Signing

Once both macOS and Windows acceptance checks pass:

1. In **Settings -> Environments -> `desktop-release` -> Environment variables** (or repository
   variables), set `DESKTOP_REQUIRE_OS_SIGNING` to `true`.
2. Verify all future `desktop-v*` tag releases fail closed if any Apple or Azure signing
   credential is removed, expired, or misconfigured.
