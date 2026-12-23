# Desktop Release CI: Official Apple & Windows Code Signing Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Complete official Apple (Developer ID `.p12` + App Store Connect API Key) and Windows (Microsoft Azure Artifact Signing, OIDC + Client Secret dual-mode) code signing, notarization, and strict verification across all 6 desktop release targets in `.github/workflows/desktop-release.yml`.

**Architecture:** Stay on `electron-builder@26.18.1` (`toolsets.winCodeSign: "1.1.0"`, SHA-256 only) and wire `win.signtoolOptions.sign` to a custom Node signer invoking `signtool.exe` with `Microsoft.ArtifactSigning.Client` `1.0.151` (`bin/x64/Azure.CodeSigning.Dlib.dll`). Split `win32-arm64` compilation/testing (`windows-11-arm`) from packaging/signing (`windows-2025` x64) via a shared repo-local composite action, add a dedicated post-builder macOS `.dmg` sign/notarize/staple script, bind secret-reading release jobs to GitHub Environment `desktop-release`, and tighten OS signature and `app-update.yml` verification to match `electron-updater@6.8.12` and Gatekeeper/Authenticode policies.

**Tech Stack:** Node.js (ESM, `node:test`), `electron-builder@26.18.1` (`app-builder-lib@26.18.1`), `electron-updater@6.8.12`, GitHub Actions (`azure/login@v3`, `actions/setup-dotnet@v4`), `Microsoft.ArtifactSigning.Client@1.0.151`, macOS `codesign`/`security`/`xcrun notarytool`/`xcrun stapler`/`spctl`, Windows `signtool.exe`/PowerShell `Get-AuthenticodeSignature`.

**Spec:** [2026-12-23-desktop-apple-windows-signing-design.md](file:///Users/tiejunsun/.gemini/antigravity/worktrees/agi-demos/apple_windows_signing/docs/superpowers/specs/2026-12-23-desktop-apple-windows-signing-design.md)

## Global Constraints

- Zero emojis in code, docs, or commit messages (`make check-arch` enforces `zero-emojis`).
- Every source file must stay at or under 800 lines (`make check-arch` enforces `max-file-loc-800`).
- Zero OS keychain dependencies in `apps/desktop` (`apps/desktop/tests/packagingConfig.test.mjs`).
- Keep `electron-builder` pinned at `^26.18.1` and `electron-updater` pinned at `^6.8.12`; `apps/desktop/electron-builder.yml` and all generated `staged/builder-override.json` variants must validate cleanly against `app-builder-lib@26.18.1/scheme.json`.
- Strict dual-platform OS signing gate: single `os_signed` boolean (`apple !== win` remains forbidden on both real and dry-run runs).
- Release publish job still stages and verifies the exact 23 canonical files across all 6 platform/arch targets; unsigned `dry_run=true` with zero Apple/Azure credentials must continue to pass.
- Never log, echo, pass as CLI arguments, or persist raw secrets (`.p12`, `.p8`, passwords, `AZURE_CLIENT_SECRET`, OIDC tokens) into artifacts or config files.
- Commit messages must use Conventional Commit syntax (e.g. `feat(desktop): ...`, `ci(desktop): ...`).

## Review Focus

- **Windows DN/CN publisher matching edge cases:** A certificate subject with quoted commas and intermediate RDNs (e.g. `CN="Acme, Inc.", O="Acme, Inc.", L=Seattle, S=Washington, C=US`) must match full/partial DN `"CN=\"Acme, Inc.\", O=\"Acme, Inc.\", C=US"` and exact CN `"Acme, Inc."`, while rejecting partial substring `"Acme"` (preventing runtime `ERR_UPDATER_INVALID_SIGNATURE`), and supporting multi-publisher rotation lists. (Pinned in Task 5)
- **Missing Windows RFC 3161 timestamp or missing `app-update.yml` `publisherName`:** A `Status: Valid` Authenticode signature with empty `TimeStamperCertificate` must fail CI verification, and a signed Windows `app-update.yml` lacking `publisherName` must fail `verifyPackagedMetadata`. (Pinned in Tasks 4 & 5)
- **Azure Artifact Signing credential isolation, endpoint validation, and retry boundaries:** Non-Azure or non-HTTPS endpoints must fail closed; `metadata.json` must exclude `EnvironmentCredential` in `oidc` mode and exclude `AzureCliCredential` in `client_secret` mode; `401`/`403` auth errors must fail fast without retrying while `429`/`503`/timestamp/file-lock errors retry up to 3 times. (Pinned in Task 2)
- **macOS `.dmg` notarization failure cleanup & Gatekeeper/agistack-host verification:** When `notarytool` rejects a `.dmg`, the script must still fetch `notarytool log <id>`, restore the prior user keychain search list, and delete the ephemeral keychain; OS verification must fail if `.dmg` lacks `Timestamp`, `stapler validate`, or `spctl --type open` acceptance, or if embedded `agistack-host` lacks Developer ID / Hardened Runtime / Timestamp. (Pinned in Tasks 3 & 5)
- **Fail-closed `preflight` credential matrix:** Any partial Apple or Azure secret/variable set (including raw base64 mistakenly pasted into `APPLE_API_KEY` without `-----BEGIN`, or Azure creds without `DESKTOP_WINDOWS_PUBLISHER_NAME`) must fail `preflight` before any macOS/Windows runners start. (Pinned in Tasks 6 & 7)

## File Structure

- Modify `apps/desktop/electron-builder.yml` — pin `toolsets.winCodeSign: "1.1.0"` and `win.signtoolOptions.signingHashAlgorithms: ["sha256"]`.
- Modify `apps/desktop/tests/packagingConfig.test.mjs` — assert new Windows toolset and SHA-256 signing configuration under `app-builder-lib` schema validation.
- Create `scripts/desktop-win-azure-sign.mjs` — Azure Artifact Signing custom `electron-builder` signer (`sign` + default export), endpoint/metadata builder, pinned `Microsoft.ArtifactSigning.Client@1.0.151` SHA-512 verifier, `signtool.exe` resolver & bounded retry wrapper, and CLI (`write-metadata`, `verify-nupkg`).
- Create `scripts/desktop-win-azure-sign.test.mjs` — unit tests for Task 2.
- Create `scripts/desktop-mac-notarize-dmg.mjs` — isolated ephemeral keychain manager, `codesign --force --timestamp`, `xcrun notarytool submit --wait` (+ failure log diagnostics), `xcrun stapler staple` with retry, and CLI.
- Create `scripts/desktop-mac-notarize-dmg.test.mjs` — unit tests for Task 3.
- Modify `scripts/desktop-stage-resources.mjs` — add `parseWindowsPublisherNames`, require non-empty publisher names on signed Windows, emit Azure custom signer override, set `dmg: { sign: false }` for macOS, parse YAML sequence `publisherName` in `app-update.yml`, and enforce it in `verifyPackagedMetadata`.
- Modify `scripts/desktop-stage-resources.test.mjs` — unit tests for Task 4.
- Create `scripts/lib/rfc2253-dn.mjs` — RFC 2253 `parseDn` (aligned 1:1 with `builder-util-runtime`'s `rfc2253Parser.ts`) and `matchesWindowsPublisherNames` (aligned 1:1 with `electron-updater@6.8.12`).
- Modify `scripts/desktop-verify-os-signature.mjs` — enforce macOS `agistack-host -dvv` and `.dmg` (`Timestamp` + `stapler validate` + `spctl --type open`), enforce Windows `TimestampSubject`, `resources/elevate.exe`, and `matchesWindowsPublisherNames` (multi-publisher, required on signed builds), and update blocker constants.
- Modify `scripts/desktop-verify-os-signature.test.mjs` — unit tests for Task 5.
- Modify `scripts/desktop-update-manifest.mjs` — add pure fail-closed `evaluateSigningCredentials` helper + CLI subcommand `check-signing-creds`, and update Apple/Windows blocker copy and fallback env detection.
- Modify `scripts/desktop-update-manifest.test.mjs` — unit tests for Task 6.
- Create `.github/actions/desktop-package-windows/action.yml` — shared composite action for `win32-x64` and `win32-arm64` packaging/signing/verification on `windows-2025`.
- Modify `.github/workflows/desktop-release.yml` — bind `environment: desktop-release`, wire fail-closed `check-signing-creds`, add `build-win-arm64-host` (`windows-11-arm`) and `package-win-arm64` (`windows-2025`), invoke composite action for Windows, add macOS `.dmg` sign/notarize/staple step, raise `package` timeout to `75` minutes.
- Modify `Makefile` — add new desktop signing test files to `test-desktop`.
- Create `docs/desktop-signing.md` — operator setup and verification runbook.

---

### Task 1: Electron Builder Windows Toolset and SHA-256 Signing Config

**Files:**
- Modify: `apps/desktop/electron-builder.yml:22-65`
- Test: `apps/desktop/tests/packagingConfig.test.mjs:75-125`

**Interfaces:**
- Consumes: `app-builder-lib@26.18.1` `validateConfiguration` (already loaded in `apps/desktop/tests/packagingConfig.test.mjs`).
- Produces: Base `apps/desktop/electron-builder.yml` with `toolsets.winCodeSign: "1.1.0"` and `win.signtoolOptions.signingHashAlgorithms: ["sha256"]` inherited by `staged/builder-override.json` in Task 4.

- [ ] **Step 1: Ensure workspace JS dependencies are installed (needed to run `packagingConfig.test.mjs`)**

Run: `ELECTRON_SKIP_BINARY_DOWNLOAD=1 pnpm install --frozen-lockfile`
Expected: Exits 0 and installs `node_modules` in the worktree.

- [ ] **Step 2: Write the failing assertions in `apps/desktop/tests/packagingConfig.test.mjs`**

Add assertions inside the `apps/desktop/electron-builder.yml validates against electron-builder schema` test right after `assert.equal(config.toolsets?.appimage, '1.0.3')` and after `assert.ok(hasTarget(config.win?.target, 'nsis'), ...)`:

```js
  assert.equal(config.toolsets?.winCodeSign, '1.1.0');
  assert.deepEqual(config.win?.signtoolOptions?.signingHashAlgorithms, ['sha256']);
```

- [ ] **Step 3: Run the packaging config test to verify it fails**

Run: `pnpm --filter @agistack/desktop test`
Expected: FAIL on `assert.equal(config.toolsets?.winCodeSign, '1.1.0')` (actual `undefined`).

- [ ] **Step 4: Update `apps/desktop/electron-builder.yml`**

Under `toolsets:` add `winCodeSign: "1.1.0"` (with a comment noting Windows SDK 10.0.26100.0 bundle).
Under `win:` add:

```yaml
  signtoolOptions:
    signingHashAlgorithms:
      - sha256
```

- [ ] **Step 5: Run tests to verify schema validation passes**

Run: `pnpm --filter @agistack/desktop test`
Expected: PASS (all desktop unit tests including `validateConfiguration` against `app-builder-lib/scheme.json`).

- [ ] **Step 6: Commit**

```bash
git add apps/desktop/electron-builder.yml apps/desktop/tests/packagingConfig.test.mjs
git commit -m "chore(desktop): pin winCodeSign 1.1.0 toolset and SHA-256 signing algorithm"
```

---

### Task 2: Windows Azure Artifact Signing Helper & Custom `electron-builder` Signer

**Files:**
- Create: `scripts/desktop-win-azure-sign.mjs`
- Test: `scripts/desktop-win-azure-sign.test.mjs`

**Interfaces:**
- Consumes: `app-builder-lib@26.18.1` `CustomWindowsSign` callback signature `(configuration, packager) => Promise<void>` where `configuration.path` is the target PE path, `configuration.name` / `configuration.site` are optional metadata strings, and `packager.signingManager.value` exposes `getToolPath(true) -> Promise<{ path: string }>`.
- Produces:
  - Constants:
    - `AZURE_ARTIFACT_SIGNING_CLIENT = Object.freeze({ packageId: 'Microsoft.ArtifactSigning.Client', version: '1.0.151', nupkgUrl: 'https://api.nuget.org/v3-flatcontainer/microsoft.artifactsigning.client/1.0.151/microsoft.artifactsigning.client.1.0.151.nupkg', sha512Base64: 'BvPApD/Bxbzj2uf8qBYJ0wPoZYvAySHfrsIMZ2JkMQXy7NdTbQ81Gs71A0n/tOYOIWk3xpKY3YVZ1VtH0jcZhQ==', dlibRelativePath: 'bin/x64/Azure.CodeSigning.Dlib.dll' })`
    - `DEFAULT_AZURE_TIMESTAMP_URL = 'http://timestamp.acs.microsoft.com'`
  - Exported functions:
    - `validateAzureEndpoint(rawEndpoint: string): string` (returns normalized endpoint without trailing slash; throws unless matching `^https://[a-z0-9-]+\.codesigning\.azure\.net/?$` case-insensitively)
    - `buildAzureMetadata({ endpoint, accountName, certProfileName, authMode }): { Endpoint, CodeSigningAccountName, CertificateProfileName, ExcludeCredentials }` (`authMode` strictly `'oidc'` or `'client_secret'`; excludes all providers except `EnvironmentCredential` in `'client_secret'` mode, and excludes all providers except `AzureCliCredential` and `WorkloadIdentityCredential` in `'oidc'` mode)
    - `writeAzureMetadataFile(outPath, opts): string` (writes mode `0o600` JSON file, returns resolved path)
    - `verifyNugetPackageSha512(filePath, expectedSha512Base64 = AZURE_ARTIFACT_SIGNING_CLIENT.sha512Base64): { ok: true, sha512Base64: string, bytes: number }`
    - `buildAzureSignToolArgs({ filePath, dlibPath, metadataPath, timestampUrl, name, site }): string[]`
    - `resolveSignToolPath({ env, packager, existsSyncFn, findInKitsFn }): Promise<string>`
    - `isTransientSigningError(message: string): boolean` (false for 401/403/auth/RBAC/invalid profile; true for 429/500/502/503/504/timeout/timestamp unreachable/being used by another process/ECONNRESET)
    - `redactAzureSecrets(text: string, env?: NodeJS.ProcessEnv): string`
    - `signFileWithAzure({ filePath, dlibPath, metadataPath, signtoolPath, timestampUrl, name, site, maxAttempts, backoffMs, execFn, sleepFn, env }): Promise<{ attempts: number }>`
    - `sign(configuration, packager): Promise<void>` and `export default sign` (reads `AGISTACK_AZURE_DLIB_PATH`, `AGISTACK_AZURE_METADATA_PATH`, optional `AGISTACK_AZURE_TIMESTAMP_URL`, resolves `signtoolPath`, calls `signFileWithAzure`)
  - CLI subcommands:
    - `node scripts/desktop-win-azure-sign.mjs write-metadata --out <path> --endpoint <url> --account <name> --cert-profile <name> --auth-mode <oidc|client_secret>`
    - `node scripts/desktop-win-azure-sign.mjs verify-nupkg --file <path> [--expected-sha512 <b64>]`
    - `node scripts/desktop-win-azure-sign.mjs print-client-spec` (prints `AZURE_ARTIFACT_SIGNING_CLIENT` JSON so CI does not duplicate pinned version/URL/hash)

- [ ] **Step 1: Write the failing unit tests in `scripts/desktop-win-azure-sign.test.mjs`**

Cover:
1. `validateAzureEndpoint`: accepts `https://eus.codesigning.azure.net` and `https://wus2.codesigning.azure.net/` (normalizing trailing slash); rejects `http://eus.codesigning.azure.net`, `https://evil.example.com`, `https://eus.codesigning.azure.net/path`, empty string.
2. `buildAzureMetadata` (Review Focus #3):
   - `authMode: 'client_secret'` includes `'AzureCliCredential'` and `'WorkloadIdentityCredential'` in `ExcludeCredentials`, and does NOT exclude `'EnvironmentCredential'`.
   - `authMode: 'oidc'` includes `'EnvironmentCredential'` in `ExcludeCredentials`, and does NOT exclude `'AzureCliCredential'` or `'WorkloadIdentityCredential'`.
   - Invalid `authMode`, empty `accountName`, or empty `certProfileName` throws.
3. `buildAzureSignToolArgs`: verifies exact flags `['sign', '/v', '/debug', '/fd', 'SHA256', '/tr', 'http://timestamp.acs.microsoft.com', '/td', 'SHA256', '/dlib', dlibPath, '/dmdf', metadataPath, '/d', 'AGI Stack', '/du', 'https://github.com/s1366560/agi-stack', filePath]` and omits `/d` / `/du` when absent.
4. `resolveSignToolPath`: checks precedence (`SIGNTOOL_PATH` -> `packager.signingManager.value.getToolPath(true)` -> Windows Kits fallback -> throws if none found).
5. `signFileWithAzure` (Review Focus #3):
   - Retries transient errors (`HTTP 429 Too Many Requests`, `The specified timestamp server either could not be reached`, `being used by another process`) up to 3 attempts and succeeds on attempt 3.
   - Fails immediately on attempt 1 (no retry) on `403 Forbidden`, `401 Unauthorized`, or `CertificateProfileNotFound`.
   - Redacts `AZURE_CLIENT_SECRET` value from thrown error messages.
6. `verifyNugetPackageSha512`: passes when buffer SHA-512 base64 matches and throws on digest mismatch.
7. CLI subcommands (`print-client-spec`, `write-metadata`, `verify-nupkg`) via `execFileSync`.

- [ ] **Step 2: Run test to verify it fails**

Run: `node --test scripts/desktop-win-azure-sign.test.mjs`
Expected: FAIL with module not found (`scripts/desktop-win-azure-sign.mjs`).

- [ ] **Step 3: Implement `scripts/desktop-win-azure-sign.mjs`**

Implement all exported constants, pure functions, `sign`/`default` hook, and CLI subcommands matching the Interfaces block above. Keep the file concise (~220-260 lines, zero emojis). Ensure `sign()` uses `spawnSync` or `execFile` cleanly without shell interpolation (so paths with spaces like `AGI Stack.exe` never require shell quoting).

- [ ] **Step 4: Run tests to verify they pass**

Run: `node --test scripts/desktop-win-azure-sign.test.mjs`
Expected: PASS (all tests green).

- [ ] **Step 5: Commit**

```bash
git add scripts/desktop-win-azure-sign.mjs scripts/desktop-win-azure-sign.test.mjs
git commit -m "feat(desktop): add Azure Artifact Signing signtool Dlib custom signer"
```

---

### Task 3: macOS `.dmg` Sign, Notarize, and Staple Script

**Files:**
- Create: `scripts/desktop-mac-notarize-dmg.mjs`
- Test: `scripts/desktop-mac-notarize-dmg.test.mjs`

**Interfaces:**
- Consumes: macOS `security`, `codesign`, `xcrun notarytool`, `xcrun stapler` (injected via `execFn` for unit testing).
- Produces:
  - Exported functions:
    - `parseKeychainList(stdout: string): string[]` (extracts trimmed unquoted paths from `security list-keychains -d user`)
    - `parseDeveloperIdIdentityHash(findIdentityOutput: string): string` (finds `Developer ID Application:` entries; returns the 40-hex SHA-1 hash if exactly 1 unique hash matches; throws if 0 or >1 distinct hashes)
    - `parseNotarySubmitJson(rawOutput: string): { id: string | null, status: string | null }`
    - `signNotarizeAndStapleDmg({ dmgPath, p12Path, p12Password, apiKeyPath, apiKeyId, apiIssuer, tempDir, stapleAttempts, stapleBackoffMs, execFn, sleepFn }): Promise<{ ok: true, dmgPath: string, identityHash: string, submissionId: string, stapleAttempts: number }>`
  - CLI entrypoint:
    - `node scripts/desktop-mac-notarize-dmg.mjs --dmg <path> --p12 <path> --api-key <path> --api-key-id <id> --api-issuer <uuid>`
    - Reads `--p12-password-env` (default `APPLE_CERT_PASSWORD`) from `process.env` so the `.p12` password is never passed on the command line.

- [ ] **Step 1: Write the failing unit tests in `scripts/desktop-mac-notarize-dmg.test.mjs`**

Cover:
1. `parseKeychainList`: parses quoted macOS `security list-keychains -d user` output cleanly.
2. `parseDeveloperIdIdentityHash`: returns 40-char hex hash for a single `Developer ID Application:` identity (ignoring `Apple Development:` / `Developer ID Installer:` and deduplicating identical hashes); throws on 0 matches or 2 distinct `Developer ID Application:` hashes.
3. Happy path of `signNotarizeAndStapleDmg`:
   - Creates ephemeral keychain with CSPRNG password, unlocks it, sets settings, prepends it to `list-keychains -d user`, imports `.p12` with `-T /usr/bin/codesign`, runs `set-key-partition-list -S apple-tool:,apple:`, resolves identity hash.
   - Runs `codesign --force --timestamp --sign <hash> --keychain <keychain> <dmgPath>`.
   - Runs `xcrun notarytool submit <dmgPath> --key <p8> --key-id <id> --issuer <uuid> --wait --output-format json`.
   - Runs `xcrun stapler staple <dmgPath>` (test retry when attempt 1 returns exit 65 CloudKit propagation error and attempt 2 returns exit 0).
   - Restores original `list-keychains -d user` and runs `security delete-keychain` in `finally`.
4. Failure cleanup & diagnostics (Review Focus #4):
   - When `notarytool submit` returns `{ id: "sub-123", status: "Invalid" }`, verifies `xcrun notarytool log sub-123 ...` is fetched and included in the thrown error, AND verifies the prior user keychain list is restored and `security delete-keychain` is still executed in `finally`.
   - When `codesign` fails, verifies ephemeral keychain is still restored/deleted in `finally`.
   - Never leaks `p12Password` or keychain password in thrown error messages.
5. CLI validation: missing required flags or missing env password exits 1 with clear stderr.

- [ ] **Step 2: Run test to verify it fails**

Run: `node --test scripts/desktop-mac-notarize-dmg.test.mjs`
Expected: FAIL with module not found (`scripts/desktop-mac-notarize-dmg.mjs`).

- [ ] **Step 3: Implement `scripts/desktop-mac-notarize-dmg.mjs`**

Implement all exported functions and the CLI entrypoint (~220-260 lines, zero emojis). Always use `spawnSync` without a shell, write the ephemeral keychain under `tempDir || os.tmpdir()`, and wrap cleanup in `try / finally` so keychain restoration and deletion run even if any step throws.

- [ ] **Step 4: Run tests to verify they pass**

Run: `node --test scripts/desktop-mac-notarize-dmg.test.mjs`
Expected: PASS (all tests green).

- [ ] **Step 5: Commit**

```bash
git add scripts/desktop-mac-notarize-dmg.mjs scripts/desktop-mac-notarize-dmg.test.mjs
git commit -m "feat(desktop): add macOS DMG codesign, notarytool, and stapler script"
```

---

### Task 4: Desktop Resource Staging & Packaged Metadata Verification Updates

**Files:**
- Modify: `scripts/desktop-stage-resources.mjs:100-371`
- Test: `scripts/desktop-stage-resources.test.mjs:75-529`

**Interfaces:**
- Consumes: `scripts/desktop-win-azure-sign.mjs` path (`../../scripts/desktop-win-azure-sign.mjs` relative to `apps/desktop`).
- Produces:
  - `parseWindowsPublisherNames(raw: string | string[] | undefined): string[]` (splits strings on `\r?\n` or `|`, trims, drops blanks, deduplicates preserving order; also exported for Task 5 & Task 6).
  - Updated `buildElectronBuilderOverride({ releaseRepo, platform, arch, osSigned, windowsPublisherName })`:
    - For `platform === 'darwin'`: sets `override.dmg = { sign: false }` for BOTH `osSigned: true` and `osSigned: false` (since Task 3 signs/notarizes/staples `.dmg` post-build); keeps `override.forceCodeSigning = true` and `override.mac = { strictVerify: true }` when `osSigned === true`.
    - For `platform === 'win32' && osSigned === true`: throws if `parseWindowsPublisherNames(windowsPublisherName)` is empty; sets `override.forceCodeSigning = true` and `override.win = { signtoolOptions: { publisherName: publishers, signingHashAlgorithms: ['sha256'], sign: '../../scripts/desktop-win-azure-sign.mjs' } }`.
  - Updated `verifyPackagedMetadata({ unpackedResourcesDir, expectedRepo, expectedChannel, expectedOsSigned, platform, expectedWinPublishers })`:
    - Parses both top-level YAML scalars and top-level YAML sequences (specifically `publisherName:` list items) from `app-update.yml`.
    - When `platform === 'win32' && expectedOsSigned === true` (or whenever `expectedWinPublishers` is non-empty): requires `expectedWinPublishers` to be non-empty and asserts `appUpdate.publisherName` equals the exact expected array (same elements in order).
    - CLI `verify-packaged` adds optional `--platform` and `--win-publisher` flags.

- [ ] **Step 1: Update `scripts/desktop-stage-resources.test.mjs` with failing tests for the new behavior**

Update existing assertions and add tests covering:
1. `parseWindowsPublisherNames`: parses single value, newline-separated, `|`-separated, trims whitespace, deduplicates, returns `[]` for blank/undefined.
2. `buildElectronBuilderOverride`:
   - Signed Windows (`x64` and `arm64`) emits `win: { signtoolOptions: { publisherName: [...], signingHashAlgorithms: ['sha256'], sign: '../../scripts/desktop-win-azure-sign.mjs' } }` and `forceCodeSigning: true`.
   - Signed Windows with empty/missing `windowsPublisherName` throws fail-closed error.
   - Signed Windows with multi-publisher input (`"CN=Old Corp, O=Old Corp, C=US\nCN=New Corp, O=New Corp, C=US"`) preserves both entries in order.
   - Signed macOS emits `dmg: { sign: false }` (and `mac: { strictVerify: true }`, `forceCodeSigning: true`).
   - Schema validation test (`validateConfiguration` against `app-builder-lib/scheme.json`) verifies merged `electron-builder.yml` + override passes for all 6 matrix entries including `win.signtoolOptions.sign` and `toolsets.winCodeSign === '1.1.0'`.
3. `verifyPackagedMetadata` (Review Focus #2):
   - Signed Windows (`platform: 'win32', expectedOsSigned: true`) passes when `app-update.yml` has matching `publisherName:` YAML list (single and multi-entry, including quoted DNs with commas).
   - Fails closed when signed Windows `app-update.yml` omits `publisherName`, has mismatched `publisherName`, or `expectedWinPublishers` is omitted.
   - CLI `verify-packaged --platform win32 --os-signed true --win-publisher ...` passes on valid `app-update.yml` and exits 1 when `publisherName` is missing.

- [ ] **Step 2: Run test to verify it fails**

Run: `node --test scripts/desktop-stage-resources.test.mjs`
Expected: FAIL on missing `parseWindowsPublisherNames`, `dmg.sign`, `win.signtoolOptions.sign`, and `publisherName` checks.

- [ ] **Step 3: Implement updates in `scripts/desktop-stage-resources.mjs`**

Add `parseWindowsPublisherNames`, update `buildElectronBuilderOverride`, extend `parseSimpleYamlScalars` (or rename internally to `parseAppUpdateYaml` supporting top-level `key:` followed by indented `- scalar` sequence items with single/double quote unescaping), update `verifyPackagedMetadata`, and wire `--platform` / `--win-publisher` in `runCli`.

- [ ] **Step 4: Run tests to verify they pass**

Run: `node --test scripts/desktop-stage-resources.test.mjs`
Expected: PASS (all tests green, including schema validation against installed `app-builder-lib@26.18.1`).

- [ ] **Step 5: Commit**

```bash
git add scripts/desktop-stage-resources.mjs scripts/desktop-stage-resources.test.mjs
git commit -m "feat(desktop): wire Azure signer override, multi-publisher support, and app-update.yml publisher check"
```

---

### Task 5: OS Artifact Verification Hardening & RFC 2253 DN Matching

**Files:**
- Create: `scripts/lib/rfc2253-dn.mjs`
- Modify: `scripts/desktop-verify-os-signature.mjs:1-570`
- Test: `scripts/desktop-verify-os-signature.test.mjs:1-327`

**Interfaces:**
- Consumes: `parseWindowsPublisherNames` from `scripts/desktop-stage-resources.mjs`.
- Produces:
  - `scripts/lib/rfc2253-dn.mjs`:
    - `parseDn(seq: string): Map<string, string>` (exact parity with `builder-util-runtime@9.7.1`'s `rfc2253Parser.ts`: handles quoted commas, `\"` / `\XX` UTF-8 hex escapes, `,`/`;`/`+` separators, unquoted whitespace trimming).
    - `matchesWindowsPublisherNames(subject: string, publisherNames: string[]): { matched: boolean, matchedEntry: string | null, subjectCn: string | null }` (exact parity with `electron-updater@6.8.12`'s `windowsExecutableCodeSignatureVerifier.js`: for each entry, if `parseDn(entry).size > 0`, every `(k, v)` in `parseDn(entry)` must equal `subjectDn.get(k)`; else `entry === subjectDn.get('CN')`).
  - Updated `scripts/desktop-verify-os-signature.mjs`:
    - Updated `MACOS_OS_SIGNING_BLOCKERS` (Developer ID `.p12` + App Store Connect API Key) and `WINDOWS_OS_SIGNING_BLOCKERS` (Azure Artifact Signing Secrets/Variables + `DESKTOP_WINDOWS_PUBLISHER_NAME`).
    - `verifyMacOsArtifacts`:
      - Also inspects embedded `Contents/Resources/agistack-host` via `codesign -dvv` (`hostCodesign` on target report): enforces `Developer ID Application:`, `hasHardenedRuntime`, and non-empty `timestamp` when `osSigned=true`; enforces `adhoc` when `osSigned=false`.
      - For `.dmg` when `osSigned=true` or `requireOsTrust=true`: enforces `codesign --verify --verbose=2`, `codesign -dvv` (`Developer ID Application:` + non-empty `timestamp` `!== 'none'`), `xcrun stapler validate <dmg>`, and `spctl --assess --type open --context context:primary-signature --verbose=4 <dmg>`.
      - Adds `dmgGatekeeperAccepted` and `dmgNotarizedStapled` to `osSecurityPolicy` (both required for `policyReady` when `dmgPath` is provided) and renders them in `formatMarkdownSummary`.
    - `verifyWindowsArtifacts({ exePath, hostPath, elevatePath, installerPath, osSigned, requireOsTrust, windowsPublisherName, execFn })`:
      - Verifies optional `elevatePath` (`elevate-exe`) PE header + Authenticode alongside `desktop-exe`, `host-exe`, `nsis-installer`.
      - When `osSigned=true` or `requireOsTrust=true`:
        - Fails closed if `parseWindowsPublisherNames(windowsPublisherName)` is empty.
        - Fails closed if `authenticode.timestampSubject` is null/empty.
        - Enforces `matchesWindowsPublisherNames(authenticode.subject, expectedPublishers).matched === true`.
      - CLI accepts `--elevate-path` and `--win-publisher` (supporting multi-publisher string or repeatable `--win-publisher`).

- [ ] **Step 1: Update `scripts/desktop-verify-os-signature.test.mjs` with failing tests**

Cover:
1. `parseDn` & `matchesWindowsPublisherNames` (Review Focus #1):
   - Subject `CN="Acme, Inc.", O="Acme, Inc.", L=Seattle, S=Washington, C=US` matches full/partial DN `'CN="Acme, Inc.", O="Acme, Inc.", C=US'` and exact CN `'Acme, Inc.'`.
   - Partial substring `'Acme'` MUST NOT match.
   - Multi-publisher rotation list (`"CN=Old Corp, O=Old Corp, C=US|CN=Acme, Inc., O=Acme, Inc., C=US"`) matches when second entry matches.
   - Escaped UTF-8 hex bytes (e.g. `\C3\BC`) decode accurately.
2. Windows verification (Review Focus #1 & #2):
   - Verifies `elevate-exe` (`--elevate-path`) alongside `desktop-exe`, `host-exe`, `nsis-installer`.
   - Fails closed when `TimestampSubject` is empty/missing on `osSigned=true`.
   - Fails closed when `windowsPublisherName` is empty on `osSigned=true`.
   - Fails closed when `Subject` does not match via `matchesWindowsPublisherNames`.
3. macOS verification (Review Focus #4):
   - Fails closed if embedded `Contents/Resources/agistack-host` is missing Hardened Runtime (`runtime` flag), `Developer ID Application:`, or `Timestamp` when `osSigned=true`.
   - Fails closed if `.dmg` lacks `Timestamp`, fails `xcrun stapler validate`, or fails `spctl --assess --type open --context context:primary-signature`.
   - Passes when `.app`, `agistack-host`, extracted `.zip`, and `.dmg` all satisfy `codesign`, `Timestamp`, `spctl`, and `stapler validate`; checks `dmgGatekeeperAccepted`, `dmgNotarizedStapled`, and `formatMarkdownSummary`.
4. Updated blocker constants reference App Store Connect API Key and Azure Artifact Signing (no `WIN_CSC_CERT_B64` or `APPLE_ID`).

- [ ] **Step 2: Run test to verify it fails**

Run: `node --test scripts/desktop-verify-os-signature.test.mjs`
Expected: FAIL with missing `scripts/lib/rfc2253-dn.mjs` and failing new assertions.

- [ ] **Step 3: Implement `scripts/lib/rfc2253-dn.mjs` and update `scripts/desktop-verify-os-signature.mjs`**

Implement `scripts/lib/rfc2253-dn.mjs` (~110 lines) with `parseDn` and `matchesWindowsPublisherNames`. Update `scripts/desktop-verify-os-signature.mjs` (~650 lines, well below 800-LoC cap) per Interfaces above. Keep zero emojis.

- [ ] **Step 4: Run tests to verify they pass**

Run: `node --test scripts/desktop-verify-os-signature.test.mjs`
Expected: PASS (all tests green).

- [ ] **Step 5: Commit**

```bash
git add scripts/lib/rfc2253-dn.mjs scripts/desktop-verify-os-signature.mjs scripts/desktop-verify-os-signature.test.mjs
git commit -m "feat(desktop): harden macOS DMG/host and Windows timestamp/DN OS signature verification"
```

---

### Task 6: Release Gate & Fail-Closed Signing Credential Evaluation

**Files:**
- Modify: `scripts/desktop-update-manifest.mjs:270-412`
- Test: `scripts/desktop-update-manifest.test.mjs:440-530`

**Interfaces:**
- Consumes:
  - `validateAzureEndpoint` from `scripts/desktop-win-azure-sign.mjs`
  - `parseWindowsPublisherNames` from `scripts/desktop-stage-resources.mjs`
- Produces:
  - `evaluateSigningCredentials({ appleCertPresent, appleCertPasswordPresent, appleApiKeyB64Present, appleApiKeyRawPresent, appleApiKeyRawIsPem, appleApiKeyIdPresent, appleApiIssuerPresent, azureTenantIdPresent, azureClientIdPresent, azureClientSecretPresent, azureSubscriptionIdPresent, azureEndpoint, azureAccount, azureCertProfile, windowsPublisherName }): { ok: boolean, hasAppleSigning: boolean, hasWindowsSigning: boolean, azureAuthMode: 'oidc' | 'client_secret' | 'none', errors: string[] }`
    - Enforces exact fail-closed Apple & Windows partial-config matrices from Spec Section 5.1 (never accepts raw secrets -- only presence booleans + non-secret config strings).
  - CLI subcommand: `node scripts/desktop-update-manifest.mjs check-signing-creds ...` (reads presence/config from flags or non-secret env vars, prints JSON, exits 1 on `ok === false`).
  - Updated `evaluateReleaseGates`: keeps strict `apple !== win` prohibition; updates `osTrust.blockers` copy to reference Apple Developer ID + App Store Connect API Key and Azure Artifact Signing (`AZURE_TENANT_ID`, `AZURE_CLIENT_ID`, `AZURE_ARTIFACT_SIGNING_ENDPOINT`, `AZURE_ARTIFACT_SIGNING_ACCOUNT`, `AZURE_ARTIFACT_SIGNING_CERT_PROFILE`, `DESKTOP_WINDOWS_PUBLISHER_NAME`, plus OIDC or `AZURE_CLIENT_SECRET`).

- [ ] **Step 1: Update `scripts/desktop-update-manifest.test.mjs` with failing tests**

Cover (Review Focus #5):
1. All-empty Apple + Azure -> `ok: true, hasAppleSigning: false, hasWindowsSigning: false, azureAuthMode: 'none'`.
2. Full Apple (API Key B64 or PEM `APPLE_API_KEY`) + Full Azure OIDC (`azureClientSecretPresent: false`) -> `ok: true, hasAppleSigning: true, hasWindowsSigning: true, azureAuthMode: 'oidc'`.
3. Full Apple + Full Azure Client Secret (`azureClientSecretPresent: true`) -> `ok: true, ..., azureAuthMode: 'client_secret'`.
4. Partial Apple (missing cert, missing password, missing issuer, only notarization creds without cert, or `appleApiKeyRawPresent: true` with `appleApiKeyRawIsPem: false` and no `B64`) -> `ok: false` with actionable error.
5. Partial Azure (missing `AZURE_TENANT_ID`, missing `DESKTOP_WINDOWS_PUBLISHER_NAME`, invalid `http://` or non-Azure endpoint, or only `AZURE_CLIENT_SECRET` set) -> `ok: false` with actionable error.
6. Update existing `evaluateReleaseGates` unsigned blocker assertions to match `APPLE_API_KEY_B64` / `AZURE_ARTIFACT_SIGNING_ENDPOINT` / `DESKTOP_WINDOWS_PUBLISHER_NAME` (removing `WIN_CSC_CERT_B64`).
7. CLI `check-signing-creds` subcommand smoke test.

- [ ] **Step 2: Run test to verify it fails**

Run: `node --test scripts/desktop-update-manifest.test.mjs`
Expected: FAIL on missing `evaluateSigningCredentials` and updated blocker assertions.

- [ ] **Step 3: Implement `evaluateSigningCredentials`, CLI `check-signing-creds`, and updated blockers in `scripts/desktop-update-manifest.mjs`**

Keep zero emojis and stay well under 800 LoC.

- [ ] **Step 4: Run tests to verify they pass**

Run: `node --test scripts/desktop-update-manifest.test.mjs`
Expected: PASS (all tests green).

- [ ] **Step 5: Commit**

```bash
git add scripts/desktop-update-manifest.mjs scripts/desktop-update-manifest.test.mjs
git commit -m "feat(desktop): add fail-closed Azure and Apple API key credential gate"
```

---

### Task 7: Composite Action, Release Workflow, Makefile, and Operator Runbook

**Files:**
- Create: `.github/actions/desktop-package-windows/action.yml`
- Modify: `.github/workflows/desktop-release.yml`
- Modify: `Makefile:116-119`
- Create: `docs/desktop-signing.md`

**Interfaces:**
- Consumes:
  - `scripts/desktop-update-manifest.mjs` (`check-signing-creds`, `check-release-gates`, `merge-mac`, `sign`, `verify`)
  - `scripts/desktop-stage-resources.mjs` (`stage`, `verify-packaged`)
  - `scripts/desktop-win-azure-sign.mjs` (`print-client-spec`, `verify-nupkg`, `write-metadata`, and custom `sign` hook)
  - `scripts/desktop-mac-notarize-dmg.mjs`
  - `scripts/desktop-verify-os-signature.mjs` (`verify` with `--elevate-path`, `--win-publisher`)
- Produces:
  - `.github/actions/desktop-package-windows/action.yml`: composite action taking inputs (`arch`, `channel`, `host_bin`, `version`, `release_repo`, `os_signed`, `azure_auth_mode`, `azure_tenant_id`, `azure_client_id`, `azure_client_secret`, `azure_subscription_id`, `azure_endpoint`, `azure_account`, `azure_cert_profile`, `win_publisher_name`) and performing:
    1. `pnpm install --frozen-lockfile`
    2. Stage resources (`scripts/desktop-stage-resources.mjs stage --platform win32 --arch ...`)
    3. When `os_signed == 'true'`:
       - `actions/setup-dotnet@v4` (`dotnet-version: '10.0.x'`)
       - Download `Microsoft.ArtifactSigning.Client` `1.0.151` `.nupkg` using `print-client-spec`, verify SHA-512 via `verify-nupkg`, extract to `$RUNNER_TEMP/artifact-signing-client`, assert `bin/x64/Azure.CodeSigning.Dlib.dll` exists
       - When `azure_auth_mode == 'oidc'`: `azure/login@v3` with `client-id`, `tenant-id`, `allow-no-subscriptions: true` (and `subscription-id` only if non-empty)
       - Write `$RUNNER_TEMP/azure-signing-metadata.json` via `scripts/desktop-win-azure-sign.mjs write-metadata`
    4. Build & package Electron app (`pnpm --filter @agistack/desktop build` + `electron-builder --win --<arch> --config staged/builder-override.json --publish never`), setting `CSC_IDENTITY_AUTO_DISCOVERY=false` when unsigned and exporting `AGISTACK_AZURE_DLIB_PATH` + `AGISTACK_AZURE_METADATA_PATH` (+ `AZURE_TENANT_ID`/`AZURE_CLIENT_ID`/`AZURE_CLIENT_SECRET` only in `client_secret` mode) when signed.
    5. Verify `app-update.yml` & `build-meta.json` (`verify-packaged --platform win32 --win-publisher ...`).
    6. Verify OS signatures (`desktop-verify-os-signature.mjs verify --platform win32 --exe-path ... --host-path ... --elevate-path ... --installer-path ... --win-publisher ...`).
    7. Collect canonical Windows artifacts (`AGI-Stack-Setup-${version}-${arch}.exe`, `.blockmap`, `latest.yml` or `latest-arm64.yml`) and upload `desktop-pkg-win32-${arch}`.
    8. `if: always()`: remove `$RUNNER_TEMP/azure-signing-metadata.json`, `$RUNNER_TEMP/artifact-signing-client`, `$RUNNER_TEMP/mas-client.nupkg`, and run `az logout` if `azure_auth_mode == 'oidc'`.
  - Updated `.github/workflows/desktop-release.yml`:
    - `preflight`: `environment: desktop-release`; runs `check-signing-creds` (passing only presence booleans + `APPLE_API_KEY_RAW_IS_PEM` + non-secret Azure variables) and `check-release-gates`; exports `azure_auth_mode` in addition to existing outputs.
    - `build-win-arm64-host`: `needs: preflight`, `runs-on: windows-11-arm`, `timeout-minutes: 35`; runs ConPTY (`agistack-harness terminal`) and `agistack-vault-auth` tests + builds `agistack-host.exe` for `aarch64-pc-windows-msvc` with `/Brepro` + uploads artifact `desktop-host-win32-arm64`.
    - `package`: `needs: [preflight, build-web]`, `environment: desktop-release`, `timeout-minutes: 75`, `permissions: { contents: read, id-token: write }`; 5 matrix entries (`linux-x64`, `linux-arm64`, `darwin-x64`, `darwin-arm64`, `win32-x64`):
      - `win32-x64` compiles/tests `agistack-host.exe` on `windows-2025` then delegates packaging/signing/verification/upload to `./.github/actions/desktop-package-windows`.
      - `darwin-*` runs `electron-builder` (`.app` signed + notarized + stapled, `.dmg` unsigned), then when `os_signed == 'true'` runs `Sign, notarize, and staple macOS DMG` (`scripts/desktop-mac-notarize-dmg.mjs`), then verifies `.app`/`.zip`/`.dmg` via `desktop-verify-os-signature.mjs`, then cleans up `$RUNNER_TEMP/apple-cert.p12` and `$RUNNER_TEMP/AuthKey.p8` with `if: always()`.
    - `package-win-arm64`: `needs: [preflight, build-web, build-win-arm64-host]`, `runs-on: windows-2025`, `environment: desktop-release`, `timeout-minutes: 45`, `permissions: { contents: read, id-token: write }`; downloads `desktop-web-dist` and `desktop-host-win32-arm64`, then delegates to `./.github/actions/desktop-package-windows`.
    - `publish`: `needs: [preflight, package, package-win-arm64]`, `environment: desktop-release`; unchanged 23-asset staging/Ed25519 signing/verification/publishing, updated summary/notes wording (mentions Apple `.dmg` notarization/stapling and Azure Artifact Signing).
  - Updated `Makefile`: `test-desktop` runs all 5 `scripts/desktop-*.test.mjs` test suites alongside `pnpm --filter @agistack/desktop test`.
  - Created `docs/desktop-signing.md`: complete operator setup runbook (zero emojis).

- [ ] **Step 1: Create `.github/actions/desktop-package-windows/action.yml`**

Implement the composite action cleanly using `shell: bash` and `shell: pwsh` as appropriate (avoiding any raw secret echo, passing `AZURE_CLIENT_SECRET` only in `client_secret` mode, invoking `azure/login@v3` with `allow-no-subscriptions: true` and only passing `subscription-id` when `inputs.azure_subscription_id != ''`, verifying SHA-512 of `Microsoft.ArtifactSigning.Client@1.0.151`, running `verify-packaged`, `desktop-verify-os-signature.mjs` with `--elevate-path`, and cleaning up in `if: always()`).

- [ ] **Step 2: Update `.github/workflows/desktop-release.yml`**

Apply the topology, `environment: desktop-release`, `preflight` `check-signing-creds` wiring, `build-win-arm64-host`, `package` (`timeout-minutes: 75`, 5 matrix targets, macOS `.dmg` notarization step, Windows composite action call), `package-win-arm64`, and `publish` `needs` update.

- [ ] **Step 3: Update `Makefile` `test-desktop` target**

Update line 117 of `Makefile`:

```makefile
test-desktop:
	pnpm --filter @agistack/desktop test && node --test scripts/desktop-update-manifest.test.mjs scripts/desktop-stage-resources.test.mjs scripts/desktop-verify-os-signature.test.mjs scripts/desktop-win-azure-sign.test.mjs scripts/desktop-mac-notarize-dmg.test.mjs
```

- [ ] **Step 4: Write `docs/desktop-signing.md`**

Cover:
1. GitHub Environment `desktop-release` setup (deployment tag/branch policies `desktop-v*` and `main`; environment vs repository Secret/Variable scoping).
2. Azure Artifact Signing setup (Account, Identity Validation, Public Trust Certificate Profile, Entra ID App Registration, `Artifact Signing Certificate Profile Signer` RBAC role, GA OIDC Federated Credential matching `repo:s1366560/agi-stack:environment:desktop-release`, optional `AZURE_CLIENT_SECRET` fallback).
3. Apple Developer ID Application `.p12` export (including `Developer ID Certification Authority - G2` intermediate) and App Store Connect API Key (`.p8` -> `APPLE_API_KEY_B64`, `APPLE_API_KEY_ID`, `APPLE_API_ISSUER`).
4. Complete GitHub Secrets & Variables reference table and `DESKTOP_WINDOWS_PUBLISHER_NAME` format rules (exact CN or DN matching `Get-AuthenticodeSignature`, multi-value rotation format).
5. Verification runbook (`workflow_dispatch` with `dry_run: true`, macOS `xattr -w com.apple.quarantine` + `spctl` + `stapler`, Windows SmartScreen + `Get-AuthenticodeSignature` + auto-update check, flipping `DESKTOP_REQUIRE_OS_SIGNING=true`).

- [ ] **Step 5: Validate YAML syntax, architectural constraints, and full desktop test suite**

Run:
```bash
node -e '
  const fs = require("node:fs");
  const { createRequire } = require("node:module");
  const req = createRequire("./apps/desktop/package.json");
  const builderReq = createRequire(req.resolve("electron-builder"));
  const ablReq = createRequire(builderReq.resolve("app-builder-lib"));
  const yaml = ablReq("js-yaml");
  for (const p of [".github/workflows/desktop-release.yml", ".github/actions/desktop-package-windows/action.yml", "apps/desktop/electron-builder.yml"]) {
    const doc = yaml.load(fs.readFileSync(p, "utf8"));
    if (!doc || typeof doc !== "object") throw new Error("Invalid YAML: " + p);
    console.log("YAML OK:", p);
  }
' && make check-arch && make test-desktop
```
Expected: All 3 YAML files parse cleanly, `make check-arch` PASS (0 emojis, all files <= 800 LoC), and `make test-desktop` PASS (100% green across desktop shell tests and all 5 desktop release/signing script test suites).

- [ ] **Step 6: Commit**

```bash
git add .github/actions/desktop-package-windows/action.yml .github/workflows/desktop-release.yml Makefile docs/desktop-signing.md
git commit -m "ci(desktop): integrate Azure Artifact Signing, macOS DMG notarization, and ARM64 x64 signing split"
```
