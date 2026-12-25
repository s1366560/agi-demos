# Desktop Code Signing & Notarization Runbook

This runbook documents the production signing setup and verification workflow for
`.github/workflows/desktop-release.yml`.

The release pipeline uses a **per-platform** signing model:

- **macOS (`darwin-x64`, `darwin-arm64`)**: Supports official **Apple Developer ID
  Application** code signing and **App Store Connect API Key** notarization + stapling for
  both `AGI Stack.app` (including embedded `agistack-host` and `agistack-plugin-host`) and
  the `.dmg` installer.
  - When all 5 Apple credentials are configured (`apple_signed=true`), macOS builds write
    `osSigned: true` in `build-meta.json`, enabling full Squirrel.Mac differential
    auto-updates (`capability: 'auto'`) and passing Gatekeeper (`spctl`).
  - When zero Apple credentials are configured (`apple_signed=false`, allowed when
    `DESKTOP_REQUIRE_OS_SIGNING` is not `true` or during `dry_run`), macOS bundles use ad-hoc
    sealing (`identity: '-'`, `capability: 'notify-only'`).
  - Any partial or malformed Apple credential set fails closed in `preflight`.
- **Windows (`win32-x64`, `win32-arm64`)**: Builds unsigned NSIS installers (`windows_signed=false`,
  `osSigned: false` in `build-meta.json`, no `publisherName` pin in `app-update.yml`).
  - First-time download triggers the standard Windows SmartScreen prompt.
  - Once installed, Windows clients run in full `auto` differential update mode (`.exe.blockmap`
    + `latest.yml` / `latest-arm64.yml` verified via Ed25519 detached `.sig` and SHA-512,
    per-user NSIS install with no UAC prompt).
  - Because unsigned builds omit `publisherName`, any future transition to officially signed
    Windows installers (for example SignPath Foundation or Certum) upgrades existing unsigned
    installations smoothly via auto-update.
- **Linux (`linux-x64`, `linux-arm64`)**: Distributes AppImage packages verified via Ed25519
  detached `.sig` manifests and `SHA256SUMS.txt`.

Legacy Apple ID (`APPLE_ID`, `APPLE_APP_SPECIFIC_PASSWORD`, `APPLE_TEAM_ID`) and legacy
Windows PFX (`WIN_CSC_CERT_B64`, `WIN_CSC_KEY_PASSWORD`) paths are not used.

## 1. GitHub Environment `desktop-release`

All credential-reading jobs (`preflight`, `package`, and `publish`) bind to the GitHub
Actions Environment named `desktop-release`. The non-signing `build-web` job does not bind to
the environment and never receives signing credentials. Inside the `package` matrix, Apple
signing secrets are mapped into step environments only on `darwin` runners so Linux and
Windows runners never receive Apple secrets.

1. In GitHub, open **Settings -> Environments -> New environment** and create `desktop-release`.
2. Under **Deployment branches and tags**, select **Selected branches and tags** and add:
   - Tag pattern: `desktop-v*` (production tag releases)
   - Branch: `main` (manual `workflow_dispatch` runs, including `dry_run: true` validation)
3. Configure **Required reviewers** only if you want manual approval pauses before `preflight`,
   `package`, and `publish` execute.
4. Decide secret and variable scoping:
   - **Recommended (environment-scoped)**: Place Apple signing Secrets inside the
     `desktop-release` environment so only approved `desktop-v*` tags and `main` dispatches can
     read them.
   - **Repository-scoped fallback**: Environment jobs also inherit repository-level Secrets and
     Variables when not overridden inside `desktop-release`.

## 2. Apple Developer ID & App Store Connect Setup (macOS `x64` & `arm64`)

`electron-builder` signs, notarizes, and staples `AGI Stack.app` (including embedded
`Contents/Resources/agistack-host` and `Contents/Resources/agistack-plugin-host` with
Hardened Runtime and `--timestamp`), then builds the Squirrel.Mac `.zip` (with
`.zip.blockmap`) and an unsigned `.dmg`. Immediately afterward,
`scripts/desktop-mac-notarize-dmg.mjs` signs the `.dmg` with `--force --timestamp` using an
ephemeral keychain, submits it via `xcrun notarytool submit --wait`, and runs
`xcrun stapler staple`.

### 2.1 Export Developer ID Application `.p12` (with G2 Intermediate)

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

### 2.2 Create App Store Connect API Key (`.p8`)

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

## 3. GitHub Secrets & Variables Reference

Configure these under **Settings -> Environments -> `desktop-release`** (or repository level
where appropriate).

| Name | Kind | Required for `apple_signed=true` | Notes |
| --- | --- | --- | --- |
| `APPLE_CERT_B64` | Secret | Yes | Base64-encoded Developer ID Application `.p12` (recommended with G2 intermediate). |
| `APPLE_CERT_PASSWORD` | Secret | Yes | Password protecting `APPLE_CERT_B64`. Passed via env var, never on CLI. |
| `APPLE_API_KEY_B64` | Secret | One of `_B64` or raw PEM | Preferred: base64-encoded App Store Connect `.p8` private key. |
| `APPLE_API_KEY` | Secret | Fallback if `_B64` unset | Raw multi-line PEM (`-----BEGIN PRIVATE KEY-----...`). Non-PEM fails closed. |
| `APPLE_API_KEY_ID` | Secret | Yes | App Store Connect API Key ID. |
| `APPLE_API_ISSUER` | Secret | Yes | App Store Connect API Issuer UUID. |
| `DESKTOP_UPDATE_SIGNING_KEY_B64` | Secret | Required for real release | Base64 PKCS#8 Ed25519 private key matching `apps/desktop/update-trusted-keys.json`. |
| `DESKTOP_RELEASE_REPO_TOKEN` | Secret | Required for real release | Token with write access to `DESKTOP_RELEASE_REPO`. |
| `DESKTOP_RELEASE_REPO` | Variable | Default `s1366560/agi-stack-releases` | Target GitHub Releases repository (`owner/repo`). |
| `DESKTOP_REQUIRE_OS_SIGNING` | Variable | Default `false` | Flip to `true` after first verified signed release so non-dry-run releases fail closed unless `apple_signed=true`. |

## 4. End-to-End Verification Runbook

### 4.1 Run a Signed Dry-Run Dispatch

1. Trigger **Actions -> Desktop Release -> Run workflow** on `main` (leave `dry_run: true`,
   `channel: auto`, `release_version` blank to use `apps/desktop/package.json`).
2. Confirm job topology and statuses:
   - `preflight` outputs `apple_signed=true` and `windows_signed=false`.
   - `package` completes all 6 targets (`linux-x64`, `linux-arm64`, `darwin-x64`,
     `darwin-arm64`, `win32-x64`, `win32-arm64`), including `Sign, notarize, and staple macOS
     DMG`, `verify-packaged`, and `desktop-verify-os-signature`.
   - `publish` verifies all 25 staged release files (6 installers, 2 DMGs, 4 blockmaps,
     5 manifests, 5 manifest Ed25519 `.sig` files, `host-contracts.json`, `host-contracts.json.sig`,
     and `SHA256SUMS.txt`) and writes a summary showing `Apple OS Signed: true`,
     `Windows OS Signed: false`, and per-platform embedded Host binary SHA-256 receipts.

### 4.2 Real-Machine macOS Acceptance Check (Quarantine + Gatekeeper + Stapler)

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

# Mount and inspect AGI Stack.app and embedded agistack-host / agistack-plugin-host.
hdiutil attach "$DMG" -nobrowse
APP="/Volumes/AGI Stack/AGI Stack.app"
codesign --verify --deep --strict --verbose=2 "$APP"
codesign -dvv "$APP/Contents/Resources/agistack-host"
codesign -dvv "$APP/Contents/Resources/agistack-plugin-host"
xcrun stapler validate "$APP"
spctl --assess --type execute --verbose=4 "$APP"
hdiutil detach "/Volumes/AGI Stack"
```

Confirm:
- Every `spctl` command prints `accepted` with `source=Notarized Developer ID`.
- All `codesign -dvv` outputs show `Authority=Developer ID Application:...` and a non-`none`
  `Timestamp=...`.
- Both `xcrun stapler validate` commands report `The validate action worked!`.
- Double-clicking the quarantined `.dmg`, dragging `AGI Stack.app` to `/Applications`, and
  launching completes without Gatekeeper warnings or "unidentified developer" dialogs.

### 4.3 Real-Machine Windows Acceptance Check (Install + Differential Auto-Update)

On Windows 11 x64 and/or Windows 11 ARM64:
1. Run `AGI-Stack-Setup-<version>-<arch>.exe` (accept the initial SmartScreen prompt via
   **More info -> Run anyway** for unsigned installers).
2. Confirm `AGI Stack.exe`, `resources/agistack-host.exe`, `resources/agistack-plugin-host.exe`,
   `Uninstall AGI Stack.exe`, `resources/build-meta.json` (`osSigned: false`), and
   `resources/app-update.yml` (no `publisherName`) are present in `%LOCALAPPDATA%\Programs\AGI Stack`.
3. Verify update checks report `capability: 'auto'`, validate `latest.yml.sig` /
   `latest-arm64.yml.sig`, and install version N+1 cleanly via `.exe.blockmap` differential
   download without UAC prompts.

### 4.4 Lock In Required Apple OS Signing

Once macOS acceptance checks pass:

1. In **Settings -> Environments -> `desktop-release` -> Environment variables** (or repository
   variables), set `DESKTOP_REQUIRE_OS_SIGNING` to `true`.
2. Verify all future `desktop-v*` tag releases fail closed if any Apple signing or notarization
   credential is removed, expired, or misconfigured.

## 5. Host Contracts Export & Minimal Version Sync (`0.3.0-beta.1` -> `0.3.0`)

Each of the 6 `package` matrix runners compiles `agistack-host` with
`AGISTACK_RELEASE_VERSION=<desktop-version>` (sourced from `apps/desktop/package.json` and
validated against the release tag/input in `preflight`) while keeping root `Cargo.toml`
`[workspace.package] version = "0.2.0"` and `Cargo.lock` untouched so `host_api = "0.2.0"`
remains compatible with all existing `^0.2.0` plugins and avoids unrelated plugin payload drift.

After packaging and OS code-signature verification, each runner executes its actual packaged
`agistack-host export-contracts --profile desktop --expected-version <version> --expected-os-arch <os-arch> --require-plugin-host`
binary in pure in-memory mode. The `publish` job merges all 6 platform exports into a single
canonical `host-contracts.json`, binds real-byte installer/blockmap/DMG SHA-256 and SHA-512
digests plus per-platform embedded `agistack-host` and `agistack-plugin-host` SHA-256 digests,
signs `host-contracts.json.sig` with `DESKTOP_UPDATE_SIGNING_KEY_B64`, records all 24 payloads in
`SHA256SUMS.txt` (25 total release assets), and enforces all release-readiness gates (beta cannot
unlock stable, missing platform / signature mismatch / unsupported platform / unknown contract /
same-version content drift all fail closed).

## 6. Packaged OS Permissions & Entitlements Inventory

This section records the exact OS permissions, entitlements, and Electron renderer permission
boundaries declared by packaged Desktop releases (`apps/desktop/electron-builder.yml`,
`apps/desktop/build/entitlements.mac.plist`, and `apps/desktop/electron/main.ts`). Any change
to OS entitlements, macOS TCC usage descriptions, installer privilege level, or code-signing /
notarization policy requires an explicit human security decision before editing packaging files
or release workflows.

### 6.1 macOS Entitlements & TCC Declarations

- **App Sandbox (`com.apple.security.app-sandbox`)**: Not declared. Packaged macOS releases
  distribute outside the Mac App Store under Developer ID Application + Hardened Runtime
  (`hardenedRuntime: true`, `minimumSystemVersion: "14.0"`).
- **Hardened Runtime code-signing entitlements** (`apps/desktop/build/entitlements.mac.plist`,
  applied via both `mac.entitlements` and `mac.entitlementsInherit` to `AGI Stack.app`,
  `Contents/Resources/agistack-host`, and `Contents/Resources/agistack-plugin-host`):
  - `com.apple.security.cs.allow-jit`: Required for Electron V8 JIT and embedded Wasmtime JIT.
  - `com.apple.security.cs.allow-unsigned-executable-memory`: Declared in the current packaged
    baseline; any removal or tightening requires real-machine macOS runtime verification and
    human security approval.
  - `com.apple.security.cs.disable-library-validation`: Declared in the current packaged
    baseline (used when loading unsigned/third-party native modules or plugins); any tightening
    requires human security approval.
- **App Sandbox network entitlements** (`apps/desktop/build/entitlements.mac.plist`):
  - `com.apple.security.network.client` and `com.apple.security.network.server`: Declared in the
    current baseline plist; they are no-op declarations while `com.apple.security.app-sandbox` is
    absent on Developer ID builds and remain unchanged pending human security review.
- **macOS TCC `Info.plist` usage descriptions (`mac.extendInfo`)**: None declared. Packaged
  `electron-builder.yml` intentionally omits `NSCameraUsageDescription`,
  `NSMicrophoneUsageDescription`, `NSScreenCaptureUsageDescription`, and
  `NSAppleEventsUsageDescription`. Local macOS CUA (`agistack-cua-helper`, compiled on demand
  via `make dev-desktop LOCAL_MARKET=1 CUA=1`) is a local development workflow only and is not
  bundled in packaged Desktop releases.

### 6.2 Electron Renderer & Desktop Shell Boundaries

- **Session permission handlers** (`apps/desktop/electron/main.ts`): Both
  `setPermissionCheckHandler` and `setPermissionRequestHandler` default-deny all web
  permissions (including OS notifications, camera, microphone, geolocation, and screen capture).
  The sole permitted permission is `clipboard-sanitized-write`, restricted strictly to the live
  `mainWindow` main frame on a trusted loopback host origin.
- **External file opening (`desktop:open-in-app`)**: Opens validated, non-executable files
  inside active authorized workspace roots using the OS default application only
  (`shell.openPath`). Selecting a specific external editor or application via non-empty
  `appName` is unsupported and fails closed (`false`) rather than silently falling back or
  spawning external binaries.
- **Local credentials**: Stored exclusively in `ApplicationCredentialVault` under the local app
  data directory; no OS keychain (`keyring` / Keychain / Secret Service) access is requested.

### 6.3 Windows & Linux Packaging Privileges

- **Windows (`win32-x64`, `win32-arm64`)**: Per-user NSIS installer (`perMachine: false`, no
  UAC elevation prompt) bundling `agistack-host.exe` and `agistack-plugin-host.exe`. Releases
  currently publish unsigned NSIS installers (`windows_signed=false`) with Ed25519 manifest
  signatures and SHA-512 payload verification.
- **Linux (`linux-x64`, `linux-arm64`)**: Unprivileged user-space AppImage built with
  `toolsets.appimage: "1.0.3"` (static-pie runtime requiring no `libfuse2` or elevated
  privileges), verified via Ed25519 detached `.sig` manifests and `SHA256SUMS.txt`.
