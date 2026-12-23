# Desktop Release CI: Official Apple & Windows Code Signing Design

Date: 2026-12-23
Branch / Worktree: `apple_windows_signing`
Status: Draft (pending review and approval)

## 1. Intent and Why

The desktop release pipeline (`.github/workflows/desktop-release.yml`) already signs and verifies Ed25519 update manifests (`latest*.yml.sig`), seals macOS bundles ad-hoc when unsigned, and publishes 23 atomic release assets across 6 platform/arch targets. However, official OS trust (macOS Gatekeeper/Notarization and Windows Authenticode/SmartScreen) cannot yet complete because:

1. **Windows signing only supports legacy PFX files (`WIN_CSC_CERT_B64`)**: Since June 1, 2023, the CA/Browser Forum prohibits issuing publicly trusted Windows code-signing certificates as exportable `.pfx` files (and all pre-cutoff 39-month PFX certificates expired by September 2026). Official Windows signing must use a compliant cloud/HSM service -- specifically **Microsoft Azure Artifact Signing**.
2. **Windows toolchain & ARM64 runner gaps**: `electron-builder` currently defaults to dual `["sha1", "sha256"]` signing and legacy `winCodeSign-2.6.0` (2019), and packages `win32-arm64` directly on `windows-11-arm` where Microsoft's x64 `Azure.CodeSigning.Dlib.dll` fails under emulation.
3. **macOS `.dmg` is neither notarized nor stapled**: `app-builder-lib@26.18.1` only notarizes and staples `AGI Stack.app`, then invokes `codesign` on `.dmg` without `--timestamp`, without `notarytool`, and without `stapler`. Downloaded `.dmg` files with `com.apple.quarantine` fail full Gatekeeper/offline validation, and `scripts/desktop-verify-os-signature.mjs` does not check `.dmg` notarization, stapling, or timestamping.
4. **Verification blind spots and timeout risk**:
   - Windows verification extracts `TimestampSubject` but never asserts it is non-empty.
   - Windows publisher matching uses raw `.includes(...)`, which diverges from `electron-updater@6.8.12`'s RFC 2253 `parseDn` / exact-CN matching (risking false CI failures on full DNs or runtime `ERR_UPDATER_INVALID_SIGNATURE` on partial strings).
   - `verifyPackagedMetadata` does not verify `publisherName` in `app-update.yml`, which `NsisUpdater` silently skips if absent.
   - `resources/elevate.exe` on Windows and `Contents/Resources/agistack-host` `-dvv` attributes on macOS are not checked.
   - Unsigned macOS `package` jobs already take ~36 minutes against `timeout-minutes: 45`, leaving insufficient margin for Apple notarization.

This design upgrades the desktop release CI to complete end-to-end official OS signing using **Apple Developer ID Application + App Store Connect API Key** and **Microsoft Azure Artifact Signing (OIDC + Client Secret dual-mode)** while preserving the strict dual-platform `os_signed` gate.

## 2. Goals, Non-Goals, and Anti-Goals

### Goals
- Complete official macOS signing, notarization, and stapling for `AGI Stack.app`, the distributable `.zip` (Squirrel.Mac), and `.dmg` using Developer ID `.p12` + App Store Connect API Key (`.p8`).
- Complete official Windows Authenticode signing for both `win32-x64` and `win32-arm64` via **Azure Artifact Signing** (`signtool.exe` + `Azure.CodeSigning.Dlib.dll`) across all packaged executables (`resources/agistack-host.exe`, `AGI Stack.exe`, `resources/elevate.exe`, NSIS uninstaller, and `AGI-Stack-Setup-*.exe`), with SHA-256 and RFC 3161 timestamping (`http://timestamp.acs.microsoft.com`).
- Support dual-mode Azure authentication: `EnvironmentCredential` when `AZURE_CLIENT_SECRET` is provided, and GitHub Actions OIDC (`azure/login@v3` with `id-token: write` and `allow-no-subscriptions: true`) when `AZURE_CLIENT_SECRET` is absent.
- Keep strict dual-platform OS signing gating (single `os_signed` boolean; mixed single-OS signing remains forbidden).
- Keep `win32-arm64` native ConPTY/vault tests and Rust compilation on `windows-11-arm`, while running `electron-builder --win --arm64` packaging and Azure signing natively on `windows-2025` (x64) without adding release wall-clock latency.
- Align CI verification strictly with real OS policies and `electron-updater@6.8.12` runtime behavior.
- Provide an operator runbook (`docs/desktop-signing.md`) detailing Azure Portal, Entra ID, Apple Developer, GitHub Secrets/Variables, and real-device acceptance checks.

### Non-Goals
- Signing independent plugin `.agipkg` native MCP binaries (`plugin-programs.yml`: `agistack-browser-mcp`, `agistack-lsp-mcp`).
- Single-platform partial OS signing (explicitly rejected by user decision: keep strict dual-platform gate).
- Upgrading `electron-builder` to v27 (stay on pinned `^26.18.1`).
- Changing Linux AppImage distribution signing (remains Ed25519 manifest + `SHA256SUMS.txt`).
- Modifying runtime Electron security boundaries or adding OS keychain dependencies.

### Anti-Goals
- Silently falling back to unsigned or partially signed artifacts when any Apple or Azure signing credential is partially configured, or when `DESKTOP_REQUIRE_OS_SIGNING=true`.
- Depending on PowerShell Gallery (`Install-Module -Name TrustedSigning`) at build time.
- Post-packaging signing of NSIS installers that leaves embedded `.exe` files or the uninstaller unsigned.
- Printing, logging, or packaging raw certificates, `.p8` keys, passwords, client secrets, or OIDC tokens into artifacts or `builder-override.json`.

## 3. Constraints

- **Repository invariants (`AGENTS.md`)**: Zero emojis in code, docs, or commits; max 800 LoC per source file; no OS keychain dependencies in `apps/desktop`; `make check-arch` and `make test-desktop` must pass.
- **Builder schema compatibility**: `apps/desktop/electron-builder.yml` and generated `staged/builder-override.json` must validate cleanly against `app-builder-lib@26.18.1/scheme.json` (`apps/desktop/tests/packagingConfig.test.mjs`).
- **Release contract stability**: The `publish` job still expects the exact 23 canonical files across 6 platform/arch targets; unsigned `dry_run=true` runs (with zero Apple/Azure credentials configured) must continue to pass cleanly.
- **CI wait time**: Splitting `win32-arm64` build from packaging must not stall `linux-*`, `darwin-*`, or `win32-x64` jobs.

## 4. Approaches Considered

### Approach 1 (Selected): `signtool.exe + Azure.CodeSigning.Dlib.dll` Custom Signer + `win32-arm64` Build/Package Split + Explicit macOS `.dmg` Notarization
- Stay on `electron-builder@26.18.1` and wire `win.signtoolOptions.sign` to a repository module (`scripts/desktop-win-azure-sign.mjs`) that invokes Windows SDK `signtool.exe` (`toolsets.winCodeSign: "1.1.0"`) with `Microsoft.ArtifactSigning.Client` (`bin/x64/Azure.CodeSigning.Dlib.dll`) and generated `metadata.json`.
- Run `build-win-arm64-host` on `windows-11-arm` (tests + Rust build) and `package-win-arm64` on `windows-2025` (x64) sharing a local composite action with `win32-x64`.
- Sign, notarize, and staple macOS `.dmg` via a dedicated script (`scripts/desktop-mac-notarize-dmg.mjs`) after `electron-builder` finishes.
- **Why chosen**: Uses Microsoft's current standard Dlib path, avoids PSGallery flakiness, gives deterministic `ExcludeCredentials` control for both OIDC and Client Secret, keeps `electron-builder` signing all 5 Windows binary categories before NSIS/blockmap/SHA-512 generation, runs ARM64 signing natively on x64, and makes every signing/verification helper unit-testable under `node --test`.

### Approach 2 (Rejected): `app-builder-lib@26.18.1` Built-In `win.azureSignOptions`
- Delegates Windows signing to `WindowsSignAzureManager`, which runs `Install-Module -Name TrustedSigning` from PowerShell Gallery and invokes `Invoke-TrustedSigning`.
- **Why rejected**: Legacy PowerShell wrapper is superseded by `signtool.exe + Dlib`, introduces runtime PSGallery flakiness, lacks explicit `ExcludeCredentials` control for OIDC `azure/login`, and offers weak error diagnostics and retry control.

### Approach 3 (Rejected): Post-Build Signing via `azure/artifact-signing-action`
- Disables `electron-builder` Windows signing and runs Microsoft's GitHub Action on output `.exe` files afterward.
- **Why rejected**: Breaks NSIS packaging integrity -- `agistack-host.exe`, `AGI Stack.exe`, `elevate.exe`, and the embedded uninstaller must be signed before NSIS archiving, blockmap generation, and `latest*.yml` SHA-512 calculation.

## 5. Detailed Design

### 5.1 Credentials Contract (GitHub Environment `desktop-release` / Repository Secrets & Variables)

All secret- and variable-reading release jobs (`preflight`, `package`, `package-win-arm64`, and `publish`) bind to the GitHub Actions Environment **`desktop-release`**. This gives Azure OIDC a single stable GA-compatible subject (`repo:<owner>/<repo>:environment:desktop-release`) across all `desktop-v*` tags and `workflow_dispatch` runs, while allowing signing Secrets and Variables to be scoped cleanly inside the `desktop-release` Environment (or inherited from repository level when not overridden). `build-web` and `build-win-arm64-host` do not access release credentials and remain environment-less.

Legacy Windows PFX (`WIN_CSC_CERT_B64`, `WIN_CSC_KEY_PASSWORD`) and legacy Apple ID (`APPLE_ID`, `APPLE_APP_SPECIFIC_PASSWORD`, `APPLE_TEAM_ID`) paths are removed so both platforms have a single, auditable, modern signing path. *(Design call: remove legacy Apple ID and PFX paths to eliminate dead code and conflicting credential precedence; both platforms use their selected production credential types exclusively.)*

#### Apple Signing & Notarization (GitHub Secrets)
| Name | Kind | Required for `os_signed=true` | Purpose |
| --- | --- | --- | --- |
| `APPLE_CERT_B64` | Secret | Yes | Base64-encoded Developer ID Application `.p12` (recommended to include `Developer ID Certification Authority - G2` intermediate). |
| `APPLE_CERT_PASSWORD` | Secret | Yes | Password protecting the `.p12`. |
| `APPLE_API_KEY_B64` | Secret | One of `APPLE_API_KEY_B64` or `APPLE_API_KEY` | Base64-encoded App Store Connect API `.p8` private key (preferred). |
| `APPLE_API_KEY` | Secret | Fallback if `APPLE_API_KEY_B64` unset | Raw PEM content (`-----BEGIN PRIVATE KEY-----...`). Non-PEM values fail closed with an explicit error so pasted base64 is never treated as a file path. |
| `APPLE_API_KEY_ID` | Secret | Yes | App Store Connect API Key ID. |
| `APPLE_API_ISSUER` | Secret | Yes | App Store Connect API Issuer UUID. |

#### Windows Azure Artifact Signing (GitHub Secrets & Variables)
| Name | Kind | Required for `os_signed=true` | Purpose |
| --- | --- | --- | --- |
| `AZURE_TENANT_ID` | Secret | Yes | Microsoft Entra ID Tenant ID. |
| `AZURE_CLIENT_ID` | Secret | Yes | Entra ID App Registration Client ID with `Artifact Signing Certificate Profile Signer` role. |
| `AZURE_CLIENT_SECRET` | Secret | Optional | When set -> `client_secret` mode (`EnvironmentCredential`). When unset -> `oidc` mode (`azure/login@v3` with `id-token: write` + `allow-no-subscriptions: true`). |
| `AZURE_SUBSCRIPTION_ID` | Secret | Optional | Passed to `azure/login@v3` only if set; otherwise `allow-no-subscriptions: true` is used so least-privilege Signer-only RBAC works without subscription permissions. |
| `AZURE_ARTIFACT_SIGNING_ENDPOINT` | Variable | Yes | Regional Artifact Signing URI (validated as `https://<region>.codesigning.azure.net` with optional trailing slash). |
| `AZURE_ARTIFACT_SIGNING_ACCOUNT` | Variable | Yes | Azure Artifact Signing account name. |
| `AZURE_ARTIFACT_SIGNING_CERT_PROFILE` | Variable | Yes | Certificate profile name under the signing account. |
| `DESKTOP_WINDOWS_PUBLISHER_NAME` | Variable | Yes | Expected Authenticode subject(s) written into `app-update.yml` `publisherName` and enforced by CI + `electron-updater`. Mandatory because custom `signtoolOptions.sign` has no local PFX from which to extract a fallback CN. Supports single value or newline/`|`-delimited list for future certificate/subject rotation. |

#### Global Release Variables (Unchanged / Enforced)
| Name | Kind | Default | Purpose |
| --- | --- | --- | --- |
| `DESKTOP_REQUIRE_OS_SIGNING` | Variable | `false` | When `true`, non-dry-run releases fail closed unless `os_signed=true`. |
| `DESKTOP_RELEASE_REPO` | Variable | `s1366560/agi-stack-releases` | Target GitHub Releases repository. |

#### Fail-Closed `preflight` Credential Validation
- **Apple group** (`APPLE_CERT_B64`, `APPLE_CERT_PASSWORD`, `APPLE_API_KEY_B64`/`APPLE_API_KEY`, `APPLE_API_KEY_ID`, `APPLE_API_ISSUER`):
  - If all are empty -> `HAS_APPLE_SIGNING=false`.
  - If ANY is non-empty -> ALL 5 logical fields MUST be present and non-empty (and if `APPLE_API_KEY` is used without `APPLE_API_KEY_B64`, it must contain `-----BEGIN`), otherwise `preflight` exits non-zero immediately.
- **Windows group** (`AZURE_TENANT_ID`, `AZURE_CLIENT_ID`, `AZURE_CLIENT_SECRET`, `AZURE_SUBSCRIPTION_ID`, `AZURE_ARTIFACT_SIGNING_ENDPOINT`, `AZURE_ARTIFACT_SIGNING_ACCOUNT`, `AZURE_ARTIFACT_SIGNING_CERT_PROFILE`, `DESKTOP_WINDOWS_PUBLISHER_NAME`):
  - If all are empty -> `HAS_WINDOWS_SIGNING=false`, `AZURE_AUTH_MODE=none`.
  - If ANY is non-empty -> all 6 required fields (`AZURE_TENANT_ID`, `AZURE_CLIENT_ID`, `AZURE_ARTIFACT_SIGNING_ENDPOINT`, `AZURE_ARTIFACT_SIGNING_ACCOUNT`, `AZURE_ARTIFACT_SIGNING_CERT_PROFILE`, `DESKTOP_WINDOWS_PUBLISHER_NAME`) MUST be present and valid (`ENDPOINT` matches `^https://[a-z0-9-]+\.codesigning\.azure\.net/?$`), otherwise `preflight` exits non-zero immediately.
  - `AZURE_AUTH_MODE` resolves to `client_secret` if `AZURE_CLIENT_SECRET` is non-empty, else `oidc`.
- **Dual-platform gate (`scripts/desktop-update-manifest.mjs`)**:
  - Preserves `if (apple !== win) errors.push(...)` so mixed OS signing remains forbidden.
  - `os_signed` is `true` iff both `HAS_APPLE_SIGNING=true` and `HAS_WINDOWS_SIGNING=true`.
  - `preflight` exports outputs: `version`, `channel`, `dry_run`, `os_signed`, `release_repo`, `azure_auth_mode`.

### 5.2 Workflow Topology (`.github/workflows/desktop-release.yml`)

```text
preflight (ubuntu-latest, env: desktop-release)
  ├── build-web (ubuntu-latest)
  │     └── package (5 targets: linux-x64, linux-arm64, darwin-x64, darwin-arm64, win32-x64; env: desktop-release; timeout 75m)
  └── build-win-arm64-host (windows-11-arm: ConPTY + vault tests + cargo build aarch64-pc-windows-msvc)
        └── package-win-arm64 (windows-2025 x64; env: desktop-release; needs [preflight, build-web, build-win-arm64-host]; timeout 45m)
              └── publish (ubuntu-latest, env: desktop-release; needs [preflight, package, package-win-arm64])
```

- **Environment & OIDC Subject**: Binding `preflight`, `package`, `package-win-arm64`, and `publish` to `environment: desktop-release` guarantees consistent Secret/Variable visibility across gate evaluation, signing, and publishing, and emits the stable OIDC subject `repo:s1366560/agi-stack:environment:desktop-release` for GA Entra ID Federated Identity Credentials. Pre-create the `desktop-release` environment in GitHub `Settings -> Environments` with deployment branch/tag rules matching `desktop-v*` tags and allowed dispatch branches (and without required reviewers unless manual approval pauses are desired).
- **Permissions**: Top-level remains `contents: read`. Jobs that may perform Azure OIDC login (`package` and `package-win-arm64`) declare job-level `permissions: { contents: read, id-token: write }`.
- **Zero drift between `win32-x64` and `win32-arm64`**: Extract Windows staging, Azure authentication, `Microsoft.ArtifactSigning.Client` download/verification, `electron-builder` packaging, `verify-packaged`, `desktop-verify-os-signature`, artifact collection, and credential cleanup into a repo-local composite action `.github/actions/desktop-package-windows/action.yml`. Both `package` (when `matrix.platform == 'win32'`) and `package-win-arm64` invoke this exact composite action.
- **Wall-clock impact**: `build-win-arm64-host` (~15m) + `package-win-arm64` (~5m) = ~20m in parallel with `darwin-x64` (~36m + notarization), adding zero wall-clock release latency.
- **macOS timeout**: `package` `timeout-minutes` is increased from `45` to `75` to absorb two `notarytool submit --wait` passes (`.app` + `.dmg`) during Apple service latency spikes.

### 5.3 Windows Azure Artifact Signing Implementation

#### Electron Builder Base & Override Configuration
- `apps/desktop/electron-builder.yml`:
  - Add `toolsets.winCodeSign: "1.1.0"` (downloads SHA-256-verified Windows SDK `10.0.26100.0` bundle containing native `x64/signtool.exe`, eliminating dependence on runner `%PATH%` or 2019 `winCodeSign-2.6.0`).
  - Add `win.signtoolOptions.signingHashAlgorithms: ["sha256"]` (disables legacy SHA-1 dual-signing).
- `scripts/desktop-stage-resources.mjs`:
  - Export `parseWindowsPublisherNames(raw)` splitting on `\r?\n` or `|`, trimming whitespace, filtering empty entries, and deduplicating while preserving order.
  - When `platform === 'win32' && osSigned === true`:
    - Fail closed if `parseWindowsPublisherNames(windowsPublisherName)` is empty.
    - Emit:
      ```json
      {
        "forceCodeSigning": true,
        "win": {
          "signtoolOptions": {
            "publisherName": ["<publisher1>", "..."],
            "signingHashAlgorithms": ["sha256"],
            "sign": "../../scripts/desktop-win-azure-sign.mjs"
          }
        }
      }
      ```
  - When `platform === 'win32' && osSigned === false`: omit `forceCodeSigning` and `win.signtoolOptions.sign` / `publisherName` (unchanged unsigned behavior).

#### Windows Signing Tooling Setup (inside `.github/actions/desktop-package-windows/action.yml`, only when `os_signed == 'true'`)
1. **Install .NET 10 Runtime (x64)**: `actions/setup-dotnet@v4` with `dotnet-version: '10.0.x'` (required by `Microsoft.ArtifactSigning.Client >= 1.0.147`).
2. **Azure Authentication**:
   - If `azure_auth_mode == 'oidc'`: run `azure/login@v3` with `client-id`, `tenant-id`, `allow-no-subscriptions: true` (and `subscription-id` if provided). Ensure `AZURE_CLIENT_SECRET` is unset.
   - If `azure_auth_mode == 'client_secret'`: export `AZURE_TENANT_ID`, `AZURE_CLIENT_ID`, `AZURE_CLIENT_SECRET` only to the packaging step (never printed or saved to disk).
3. **Fetch & Verify `Microsoft.ArtifactSigning.Client`**:
   - Pin version `1.0.151` from NuGet v3 flat container (`https://api.nuget.org/v3-flatcontainer/microsoft.artifactsigning.client/1.0.151/microsoft.artifactsigning.client.1.0.151.nupkg`), verify its pinned SHA-256 checksum, extract into `$RUNNER_TEMP/artifact-signing-client`, and assert `bin/x64/Azure.CodeSigning.Dlib.dll` exists. *(Design call: download and SHA-256-verify the NuGet `.nupkg` directly instead of calling `winget` or PSGallery to guarantee reproducible, tamper-evident CI runs.)*
4. **Generate Metadata File (`$RUNNER_TEMP/azure-signing-metadata.json`)**:
   - Written via helper CLI subcommand in `scripts/desktop-win-azure-sign.mjs`:
     - `Endpoint`: validated `AZURE_ARTIFACT_SIGNING_ENDPOINT`
     - `CodeSigningAccountName`: `AZURE_ARTIFACT_SIGNING_ACCOUNT`
     - `CertificateProfileName`: `AZURE_ARTIFACT_SIGNING_CERT_PROFILE`
     - `ExcludeCredentials`:
       - `client_secret` mode: exclude all providers except `EnvironmentCredential`.
       - `oidc` mode: exclude all providers except `AzureCliCredential` and `WorkloadIdentityCredential`.
   - Export `AGISTACK_AZURE_DLIB_PATH` and `AGISTACK_AZURE_METADATA_PATH`.
5. **Cleanup (`if: always()`)**: Delete `$RUNNER_TEMP/azure-signing-metadata.json` and `$RUNNER_TEMP/artifact-signing-client`, and run `az logout` if logged in via OIDC.

#### Custom Signer Module (`scripts/desktop-win-azure-sign.mjs`)
- Exports `sign(configuration, packager)` (plus `export default sign`) matching `app-builder-lib@26.18.1` `CustomWindowsSign` contract (`WindowsSignToolManager.signFile`).
- Also exports pure testable helpers: `validateAzureEndpoint`, `buildAzureMetadata`, `buildAzureSignToolArgs`, `isTransientSigningError`, `signFileWithAzure`.
- Resolves `signtool.exe` in deterministic order:
  1. `process.env.SIGNTOOL_PATH` (if set and exists)
  2. `await (await packager.signingManager.value).getToolPath(true)` (uses `electron-builder`'s SHA-256-verified `winCodeSign: "1.1.0"` `x64/signtool.exe`)
  3. Windows Kits 10 x64 fallback (`C:\Program Files (x86)\Windows Kits\10\bin\*\x64\signtool.exe`, newest version first).
- Runs:
  `signtool.exe sign /v /debug /fd SHA256 /tr http://timestamp.acs.microsoft.com /td SHA256 /dlib <dlibPath> /dmdf <metadataPath> [/d <name>] [/du <site>] <targetPath>`
  (Note: timestamp server can be overridden via `AGISTACK_AZURE_TIMESTAMP_URL` for testing; default `http://timestamp.acs.microsoft.com`).
- Retries up to 3 attempts (backoff 5s, 15s) only on transient failures (HTTP `429`/`500`/`502`/`503`/`504`, `timeout`, `being used by another process`, timestamp server unreachable); fails fast on auth/RBAC/configuration errors (`401`, `403`, invalid profile/endpoint).
- Redacts secret-like patterns from error messages before throwing.

### 5.4 Apple Developer ID + App Store Connect API Key & `.dmg` Pipeline

- **`.app` signing & notarization**:
  - `desktop-release.yml` decodes `APPLE_CERT_B64` -> `$RUNNER_TEMP/apple-cert.p12` (`0600`) and `APPLE_API_KEY_B64` (or PEM `APPLE_API_KEY`) -> `$RUNNER_TEMP/AuthKey.p8` (`0600`).
  - `electron-builder` signs `AGI Stack.app` (including `Contents/Resources/agistack-host` with `hardenedRuntime: true`, `entitlements.mac.plist`, `--timestamp`), notarizes `AGI Stack.app` via `@electron/notarize` (`notarytool`), staples `AGI Stack.app`, and builds the `.zip` (preserving symlinks and stapled `Contents/CodeResources`) and `.dmg`.
  - `scripts/desktop-stage-resources.mjs` sets `override.dmg = { sign: false }` for both signed and unsigned macOS builds so `dmg-builder` never applies an unnotarized/timestamp-less signature.
- **`.dmg` signing, notarization, and stapling (`scripts/desktop-mac-notarize-dmg.mjs`)**:
  - Invoked in a dedicated workflow step (`Sign, notarize, and staple macOS DMG`, `if: matrix.platform == 'darwin' && needs.preflight.outputs.os_signed == 'true'`) after `electron-builder` and before `Verify OS artifact code signature and security policy`.
  - Uses an isolated ephemeral keychain in `$RUNNER_TEMP` (random 32-byte CSPRNG password), records the original `security list-keychains -d user` list, prepends the ephemeral keychain, imports `$RUNNER_TEMP/apple-cert.p12` with `-T /usr/bin/codesign`, runs `set-key-partition-list -S apple-tool:,apple:`, and discovers the `Developer ID Application:` identity hash inside that keychain (fails if 0 matches or multiple distinct hashes).
  - Executes:
    1. `codesign --force --timestamp --sign <hash> --keychain <keychain> <dmgPath>`
    2. `xcrun notarytool submit <dmgPath> --key <p8Path> --key-id <keyId> --issuer <issuer> --wait --output-format json`
       - Parses JSON output; if `status !== 'Accepted'` or exit code !== 0, fetches `xcrun notarytool log <id> --key ...` (best-effort) and fails with diagnostics.
    3. `xcrun stapler staple <dmgPath>` (up to 3 attempts, 5s/10s backoff for CloudKit ticket propagation).
  - Always restores the prior user keychain search list and deletes the ephemeral keychain in `finally`.
- **Credential cleanup (`if: always()`)**: Removes `$RUNNER_TEMP/apple-cert.p12`, `$RUNNER_TEMP/AuthKey.p8`, and any ephemeral keychain files.

### 5.5 Verification Hardening

#### `scripts/desktop-verify-os-signature.mjs`
1. **macOS embedded `agistack-host` (`inspectMacAppBundle`)**:
   - In addition to `codesign --verify --strict`, run `codesign -dvv` on `Contents/Resources/agistack-host` and parse with `parseCodesignDetails`.
   - When `osSigned=true`: enforce `signatureType === 'certificate'`, `Developer ID Application:` authority, `hasHardenedRuntime === true`, and non-empty `timestamp` (`!== 'none'`).
   - When `osSigned=false`: enforce `signatureType === 'adhoc'`.
2. **macOS `.dmg` (`verifyMacOsArtifacts`)**:
   - When `osSigned=true` or `requireOsTrust=true`:
     - `codesign --verify --verbose=2 <dmg>`
     - `codesign -dvv <dmg>`: enforce `Developer ID Application:` authority AND non-empty `timestamp` (`!== 'none'`).
     - `xcrun stapler validate <dmg>`: enforce exit code 0.
     - `spctl --assess --type open --context context:primary-signature --verbose=4 <dmg>`: enforce `accepted`.
   - Include `.dmg` gatekeeper and stapler status in `osSecurityPolicy` (`dmgGatekeeperAccepted`, `dmgNotarizedStapled`, both required for `policyReady`) and in `formatMarkdownSummary`.
3. **Windows Authenticode (`verifyWindowsArtifacts`)**:
   - Add `--elevate-path` (pointing to `resources/elevate.exe`) alongside `--exe-path`, `--host-path`, and `--installer-path`; verify PE header and Authenticode signature on all 4 files.
   - **Timestamp check**: When `osSigned=true` or `requireOsTrust=true`, assert `Boolean(authenticode.timestampSubject)` is true (fails closed if timestamp is missing).
   - **Publisher matching aligned 1:1 with `electron-updater@6.8.12`**:
     - Implement RFC 2253 `parseDn(seq)` matching `builder-util-runtime`'s `rfc2253Parser.ts` (including quoted values and escaped hex/chars).
     - Accept `--win-publisher` (supporting multiple publishers split on newline/`|` via the same parser as `desktop-stage-resources.mjs`, or repeatable `--win-publisher` flag).
     - When `osSigned=true` or `requireOsTrust=true`, require at least one expected publisher to match `SignerCertificate.Subject`:
       - If `parseDn(expected).size > 0`: every `(k, v)` in `parseDn(expected)` must equal `parseDn(subject).get(k)`.
       - Otherwise (bare CN): `expected === parseDn(subject).get('CN')`.
     - If `expectedPublishers` is empty when `osSigned=true`, fail closed (no unpinned signed Windows release).

#### `scripts/desktop-stage-resources.mjs` (`verifyPackagedMetadata`)
- Extend `app-update.yml` parser to capture top-level YAML sequence fields (specifically `publisherName:` followed by indented `- ...` items).
- Accept `--win-publisher` (optional on unsigned builds; required when `--platform win32 --os-signed true`).
- When verifying signed Windows `app-update.yml`, assert `appUpdate.publisherName` is a non-empty array matching the exact expected publisher list.

#### `scripts/desktop-update-manifest.mjs`
- Update `osTrust.blockers` strings and `check-release-gates` fallback env detection to reflect Apple Developer ID + App Store Connect API Key and Azure Artifact Signing secrets/variables (removing `WIN_CSC_*` and `APPLE_ID` references).

### 5.6 Documentation & Testing

- **Operator runbook (`docs/desktop-signing.md`)**:
  - Step-by-step setup for GitHub Environment `desktop-release` (creating the environment, deployment tag/branch rules, and environment vs. repository Secret/Variable scoping).
  - Step-by-step setup for Azure Artifact Signing (Artifact Signing Account, Identity Validation, Public Trust Certificate Profile, Entra ID App Registration, `Artifact Signing Certificate Profile Signer` RBAC, GA OIDC Federated Credential matching `repo:s1366560/agi-stack:environment:desktop-release` vs `AZURE_CLIENT_SECRET`).
  - Step-by-step setup for Apple Developer ID Application `.p12` (export with G2 intermediate chain) and App Store Connect API Key `.p8`.
  - Complete GitHub Secrets & Variables reference table, including `DESKTOP_WINDOWS_PUBLISHER_NAME` format rules (exact CN or full DN matching `Get-AuthenticodeSignature`).
  - `workflow_dispatch` `dry_run: true` verification procedure and real-machine Gatekeeper (`xattr -w com.apple.quarantine`) + Windows SmartScreen + auto-update acceptance checklist.
- **Automated tests (wired into `make test-desktop`)**:
  - `scripts/desktop-win-azure-sign.test.mjs`: endpoint validation, `metadata.json` `ExcludeCredentials` for `oidc` vs `client_secret`, `signtool.exe` argument construction, signtool resolution precedence, transient retry vs fast-fail on 401/403, secret redaction.
  - `scripts/desktop-mac-notarize-dmg.test.mjs`: ephemeral keychain create/restore/cleanup (including on error), identity resolution (0 / 1 / ambiguous), `codesign --force --timestamp`, `notarytool submit` JSON parsing & log fetch on failure, `stapler staple` retry.
  - Update `scripts/desktop-stage-resources.test.mjs`, `scripts/desktop-update-manifest.test.mjs`, `scripts/desktop-verify-os-signature.test.mjs`, and `apps/desktop/tests/packagingConfig.test.mjs` to cover all new config fields, schema validation against `app-builder-lib/scheme.json`, multi-publisher parsing, `parseDn` edge cases, Windows timestamp & `elevate.exe` checks, macOS `.dmg` stapler/`spctl`/timestamp & `agistack-host -dvv` checks, and updated blocker messages.

## 6. Left to the Builder

- Exact helper module factoring inside `scripts/` to keep every file comfortably under the 800-LoC cap enforced by `make check-arch`.
- Fetching and pinning the exact SHA-256 digest of `microsoft.artifactsigning.client.1.0.151.nupkg` during implementation (or making the version + SHA-256 constants easily updatable in one place).
- Exact workflow YAML syntax details (quoting, bash/pwsh shell boundaries, step IDs, and summary formatting) and test fixtures.
