# Releasing

[English](release.md) | [简体中文](release.zh-CN.md)

oneosx Print Agent release artifacts are built only by GitHub Actions (`.github/workflows/release.yml`); locally built files are not accepted. This document explains how to cut a release, how to verify downloaded files, and how to configure code signing for macOS and Windows.

## Release artifacts

| File | Build runner | Notes |
| --- | --- | --- |
| `oneosx-print-agent-<version>-windows-x64.exe` | `windows-latest` | Windows 10 / 11 x64, single exe, statically linked C runtime |
| `oneosx-print-agent-<version>-windows-arm64.exe` | `windows-11-arm` | Windows 11 ARM64, single exe |
| `oneosx-print-agent-<version>-macos-universal.dmg` | `macos-latest` | Universal disk image (Apple silicon and Intel), macOS 11 and later; open it and drag the `.app` into Applications |
| `oneosx-print-agent-<version>-linux-x64.AppImage` | `ubuntu-22.04` | Single file with WebKitGTK bundled; requires glibc 2.35 or later |
| `oneosx-print-agent-<version>-linux-arm64.AppImage` | `ubuntu-22.04-arm` | Same, ARM64 |
| `oneosx-print-server-<version>-linux-x64.tar.gz` | `ubuntu-22.04` | Headless server: binary, systemd service files, installation instructions ([server.md](server.md)), license |
| `oneosx-print-server-<version>-linux-arm64.tar.gz` | `ubuntu-22.04-arm` | Same, ARM64 (Raspberry Pi 4 / 5 and other 64-bit systems) |
| `SHA256SUMS` | | SHA-256 of all files above |

Every file has GitHub build provenance (SLSA build provenance), proving it was built by this workflow from a commit in this repository.

Linux build runners are pinned to Ubuntu 22.04 so the binaries run on older distributions (glibc 2.35: Ubuntu 22.04, Debian 12, Raspberry Pi OS Bookworm, Fedora 36 and later). Do not change this to `ubuntu-latest`.

## Cutting a release

1. Change `workspace.package.version` in the root `Cargo.toml` ([Semantic Versioning](https://semver.org/)) and merge to `main`.
2. Dry run: GitHub repository page → **Actions** → **Release** → **Run workflow**, branch `main`. The dry run builds all files, signs, computes checksums, and generates build provenance, but does not publish. When it finishes, download the files from **Artifacts** at the bottom of the run page and verify them as described in "Verifying downloaded files" below.
3. Tag and push. The tag must be `v` followed by the version from step 1:

   ```bash
   git tag v0.2.0
   git push origin v0.2.0
   ```

4. When the workflow finishes, the version appears on the repository's **Releases** page with all files and `SHA256SUMS`.

If the tag and version do not match, the workflow fails at its first step and builds nothing.

### Stable and pre-release versions

A release is stable only if all of the following hold; otherwise it is published as a pre-release, and the release notes state which part is unsigned:

- Both Windows exes are signed (Windows signing below is configured);
- The macOS `.app` and `.dmg` are signed and notarized by Apple (macOS signing below is configured);
- The version does not contain `-` (versions such as `0.2.0-beta.1` are always pre-releases).

Linux has no unified platform signing mechanism; AppImages and server binaries are verified with checksums and build provenance.

### Workflow jobs

| Job | What it does |
| --- | --- |
| Version | Reads the version; when triggered by a tag, checks that tag and version match |
| Windows x64 / arm64 | Builds the exe on a runner for each architecture |
| Sign Windows | If Windows signing is configured, signs both exes and verifies the signatures; otherwise passes them through unchanged |
| macOS universal | Builds the universal `.app` and drag-to-install DMG; if macOS signing is configured, signs, notarizes, and staples both `.app` and `.dmg`; otherwise ad-hoc signs; verifies both architectures, signatures, the Applications link in the DMG, and its contents |
| Linux x64 / arm64 | Builds the AppImage and server binary, packages the server tar.gz |
| Checksums, provenance, release | Generates `SHA256SUMS` and build provenance; when triggered by a tag, creates the GitHub Release |

If signing is only partially configured (for example, one secret is missing), the corresponding job fails and lists what is missing; it never silently produces an unsigned release.

## Verifying downloaded files

Checksums (put the files and `SHA256SUMS` in the same directory):

```bash
sha256sum -c SHA256SUMS --ignore-missing          # Linux
shasum -a 256 -c SHA256SUMS --ignore-missing      # macOS
```

```powershell
Get-FileHash -Algorithm SHA256 .\oneosx-print-agent-0.2.0-windows-x64.exe   # Windows: compare with the value in SHA256SUMS
```

Build provenance (requires the [GitHub CLI](https://cli.github.com/)):

```bash
gh attestation verify oneosx-print-agent-0.2.0-linux-x64.AppImage --repo oneosx/oneosx-print-agent
```

Signatures:

```bash
# macOS
codesign --verify --verbose=2 oneosx-print-agent-0.2.0-macos-universal.dmg
spctl --assess --type open --context context:primary-signature --verbose=4 oneosx-print-agent-0.2.0-macos-universal.dmg
xcrun stapler validate oneosx-print-agent-0.2.0-macos-universal.dmg

# After opening the DMG and dragging out or opening the .app inside
codesign --verify --deep --strict --verbose=2 "oneosx Print Agent.app"
spctl --assess --type execute --verbose=4 "oneosx Print Agent.app"   # Shows source=Notarized Developer ID when notarized
```

```powershell
# Windows
Get-AuthenticodeSignature .\oneosx-print-agent-0.2.0-windows-x64.exe   # Status should be Valid
```

## Signing configuration

Signing certificates and passwords live in the GitHub **Environment** named `release`, readable only by jobs in the release workflow that need them.

### Step 1: Create the `release` environment

1. Repository page → **Settings** → **Environments** → **New environment**, enter `release`, and click **Configure environment**.
2. Under **Deployment branches and tags**, select **Selected branches and tags**, click **Add deployment branch or tag rule**, and add two rules:
   - Ref type **Tag**, value `v*` (official releases);
   - Ref type **Branch**, value `main` (so dry runs from `main` can also sign).
3. Optional: check **Required reviewers** and add yourself; every future use of signing then requires approval on the Actions page.

All secrets and variables below go under **Environment secrets** / **Environment variables** on this environment page, not at the repository level. You can also use the GitHub CLI:

```bash
gh secret set NAME --env release --repo oneosx/oneosx-print-agent      # paste the value when prompted
gh variable set NAME --env release --repo oneosx/oneosx-print-agent --body "value"
```

### macOS: Developer ID signing and notarization

Without signing and notarization, macOS blocks `.dmg` files and the `.app` inside them after download from the internet, and users must allow them manually in System Settings. With the 6 secrets below configured, the workflow signs with a Developer ID certificate, submits the build to Apple for notarization, and staples the notarization ticket into the `.app` and `.dmg`; users can open the DMG, drag the app into Applications, and open it.

You need: a Mac, and an Apple account with two-factor authentication enabled.

1. **Join the Apple Developer Program.** Enroll at [developer.apple.com/programs/enroll](https://developer.apple.com/programs/enroll/) with your Apple account; the annual fee is US$99 (CN¥688 in mainland China). Enrolling as a company requires the company's D-U-N-S Number; if you do not have one, the enrollment page guides you through a free application, usually taking a few business days. Enrolling as an individual shows your personal name on the certificate. You can continue only after approval.
2. **Generate a certificate request on the Mac.** Open Keychain Access → menu bar Keychain Access → Certificate Assistant → Request a Certificate From a Certificate Authority…. Enter your email and name, select "Saved to disk", and you get a `.certSigningRequest` file.
3. **Request a Developer ID certificate.** Open [Certificates, Identifiers & Profiles](https://developer.apple.com/account/resources/certificates/list), click **+**, and select **Developer ID Application** (not Developer ID Installer, and not Apple Distribution). Set Profile Type to **G2 Sub-CA**, upload the file from step 2, download the resulting `.cer` file, and double-click it; it installs into the login keychain in Keychain Access. Only the team's Account Holder can request this certificate.
4. **Export the .p12.** In Keychain Access, select login on the left and My Certificates at the top, find `Developer ID Application: Your Name (XXXXXXXXXX)`, and expand it to see the private key beneath. Right-click the row → Export…, choose Personal Information Exchange (.p12), and set a password.
5. **Convert the .p12 to text.** In Terminal, run (replace the filename with yours):

   ```bash
   base64 -i ~/Desktop/DeveloperID.p12 | pbcopy
   ```

   The clipboard contents are `APPLE_CERTIFICATE`. The password from step 4 is `APPLE_CERTIFICATE_PASSWORD`.
6. **Find the signing identity.** In Terminal, run `security find-identity -v -p codesigning` and copy the whole quoted string, e.g. `Developer ID Application: Example Co., Ltd. (AB12CD34EF)`. This is `APPLE_SIGNING_IDENTITY`. The 10 characters in parentheses are `APPLE_TEAM_ID` (also visible under Membership details at [developer.apple.com/account](https://developer.apple.com/account)).
7. **Generate an app-specific password.** Sign in at [account.apple.com](https://account.apple.com/) → Sign-In and Security → App-Specific Passwords → create a new one named `oneosx notarization`. The resulting `xxxx-xxxx-xxxx-xxxx` is `APPLE_PASSWORD`; your Apple account email is `APPLE_ID`. Do not use your Apple account password itself.
8. **Add them to the `release` environment's Environment secrets:**

   | Name | Value |
   | --- | --- |
   | `APPLE_CERTIFICATE` | Base64 text from step 5 |
   | `APPLE_CERTIFICATE_PASSWORD` | The .p12 password set in step 4 |
   | `APPLE_SIGNING_IDENTITY` | The whole string from step 6 |
   | `APPLE_TEAM_ID` | The 10-character Team ID from step 6 |
   | `APPLE_ID` | Apple account email |
   | `APPLE_PASSWORD` | App-specific password from step 7 |

9. **Dry run.** Run once manually as in step 2 of "Cutting a release"; the macOS job log should show `Notarizing` and `stapling` (both `.app` and `.dmg` are notarized and stapled), and the "Verify and package" step passes.
10. **Clean up.** Delete the `.p12` on the desktop and the clipboard contents. The certificate and private key remain in your Mac's keychain and can be exported again.

Notes:

- Developer ID certificates are valid for 5 years; renew before expiry by repeating steps 2–8. Previously signed, timestamped releases are unaffected by certificate expiry.
- Notarization usually takes a few minutes, occasionally longer. If Apple rejects it, the log contains a submission ID; on a Mac you can inspect the reason with `xcrun notarytool log <id> --apple-id … --team-id … --password …`.
- If the `.p12` or app-specific password leaks: revoke the certificate on the Certificates page (Revoke), delete the app-specific password at account.apple.com, and regenerate them following the steps above.

### Windows: Code signing

Unsigned exes trigger Windows SmartScreen's "Windows protected your PC" prompt after download, and the file properties show no publisher. With signing, the verified publisher name is shown. Signing does not immediately eliminate SmartScreen prompts: a new certificate needs time and a certain number of downloads to build reputation; afterwards, signing each version with the same publisher carries that reputation forward. EV certificates no longer skip this step either, so there is no need to pay extra for one.

Optional signing methods:

| Method | Cost (reference) | Who can use it | Workflow |
| --- | --- | --- | --- |
| A. Azure Artifact Signing (formerly Trusted Signing) | US$9.99/month | Companies in the US, Canada, EU, UK, Australia, New Zealand, Japan, South Korea, Singapore, Switzerland, Norway, Israel; individuals only in the US and Canada | Built in; works once configured |
| B. Certificate authority OV code signing certificate + cloud signing service | From several hundred US dollars per year | Companies in any region (including mainland China) | Requires replacing the signing step with the CA-provided step |

For the regions and entities eligible for Artifact Signing, see [Microsoft's documentation](https://learn.microsoft.com/azure/artifact-signing/quickstart). Companies registered in mainland China are not currently on the list; use method B.

#### Option A: Azure Artifact Signing

You need: a paid Azure subscription (free trial subscriptions do not work) and materials proving the company's identity. The steps below use the [Azure portal](https://portal.azure.com/); you can also use the `az` CLI as described in Microsoft's docs.

1. **Register the service.** In the portal, open Subscriptions → your subscription → Resource providers, search for `Microsoft.CodeSigning`, click Register, and wait until the status is Registered.
2. **Create a signing account.** Search for **Artifact Signing** (called Trusted Signing in the older UI) at the top of the portal → create an account: select the subscription, create a resource group, enter an account name (3–24 alphanumeric characters, globally unique, must not start with `one`, e.g. `chaosprint`), select a region, and choose the **Basic** pricing tier. After creation, note the **Account URI** on the account's Overview page, e.g. `https://eus.codesigning.azure.net/`; it corresponds to the region.
3. **Identity verification.** In the signing account, open **Identity validations** → **New identity** → **Public** → select **Organization**, fill in the company information and upload documents (issued within the last 12 months) as instructed. If the button is greyed out, first assign yourself the **Artifact Signing Identity Verifier** role under Access control (IAM) in the account. Review usually takes 1–30 business days; continue once the status is **Completed**.
4. **Create a certificate profile.** In the signing account, open **Certificate profiles** → **Create** → **Public Trust** (not Public Trust Test), name it e.g. `oneosxrelease`, select the identity validation approved in step 3, and create it.
5. **Create an identity for the workflow.** Search for **Microsoft Entra ID** in the portal → App registrations → New registration, name it `oneosx-release-signing`, leave the rest at defaults, and register. On the Overview page, note the **Application (client) ID** and **Directory (tenant) ID**. Then open Certificates & secrets → Client secrets → New client secret, choose 24 months validity, and copy the generated **value** (shown only once).
6. **Authorize it to sign.** Go back to the certificate profile from step 4 → Access control (IAM) → Add role assignment → select the **Artifact Signing Certificate Profile Signer** role (called Trusted Signing Certificate Profile Signer in the older UI) → select the `oneosx-release-signing` app from step 5 → save. Grant only this role and only on this certificate profile.
7. **Add them to the `release` environment.**

   Environment secrets:

   | Name | Value |
   | --- | --- |
   | `AZURE_TENANT_ID` | Directory (tenant) ID from step 5 |
   | `AZURE_CLIENT_ID` | Application (client) ID from step 5 |
   | `AZURE_CLIENT_SECRET` | Client secret value from step 5 |

   Environment variables:

   | Name | Value |
   | --- | --- |
   | `AZURE_SIGNING_ENDPOINT` | Account URI from step 2 |
   | `AZURE_SIGNING_ACCOUNT` | Account name from step 2 |
   | `AZURE_CERTIFICATE_PROFILE` | Certificate profile name from step 4 |

8. **Dry run.** Run Release manually once; the "Verify signatures" step of the "Sign Windows" job lists the signer for each exe.

Notes:

- Before the client secret expires (24 months as chosen in step 5), create a new one, update `AZURE_CLIENT_SECRET`, and delete the old one after a successful dry run. If it leaks, delete it immediately under Certificates & secrets.
- Artifact Signing certificates are rotated daily and valid for only 72 hours; timestamps keep old signatures valid long-term, and the workflow already includes a timestamp.
- Billing is monthly; partial months are billed as full months.

#### Option B: OV code signing certificate + cloud signing

Since June 2023, all publicly trusted code signing certificates must keep their private key in hardware (a USB token or the CA's cloud HSM), and `.pfx` files are no longer issued, so certificate files cannot be stored in GitHub. Signing in CI requires a CA's **cloud signing** service, such as DigiCert KeyLocker, SSL.com eSigner, GlobalSign, or Certum SimplySign.

1. Buy an **OV code signing certificate (Code Signing, Organization Validation)** from a CA (or its local reseller), choosing "cloud signing / cloud HSM" delivery. Prepare your business license, company phone number, and other materials, and complete organization validation as required by the CA; usually a few business days.
2. Set up cloud signing per the CA's documentation and obtain its API credentials (names vary by CA, e.g. username, password, TOTP secret, or API key); store them in the `release` environment's secrets.
3. Modify the `sign-windows` job in `.github/workflows/release.yml`: replace the variables checked in "Check the signing configuration" and the "Sign with Azure Artifact Signing" step with the CA-provided GitHub Actions step or CLI tool (signing `dist\*.exe`, digest algorithm SHA-256, with an RFC 3161 timestamp). Leave "Verify signatures" and the following steps unchanged.

This changes the workflow itself; dry-run it on a branch with **Run workflow** before committing.

## Local builds

Local builds are for development and self-testing only and must not be distributed as releases.

```bash
pnpm install
pnpm tauri build --no-bundle                                   # Windows: target/release/oneosx-print-agent.exe

rustup target add aarch64-apple-darwin x86_64-apple-darwin            # macOS universal, once only
pnpm tauri build --target universal-apple-darwin --bundles app,dmg     # target/universal-apple-darwin/release/bundle/{macos,dmg}/

pnpm tauri build --bundles appimage                            # Linux: target/release/bundle/appimage/
cargo build --release --bin oneosx-print-server                # Server: requires ui/dist first (the previous command builds it)
```

macOS local builds are ad-hoc signed by default (`signingIdentity` is `-` in `tauri.conf.json`). Set the 6 macOS environment variables above on your machine before building, and the build will be signed with your Developer ID and notarized; the workflow additionally notarizes and staples the outermost DMG separately.
