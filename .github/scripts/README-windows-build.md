# Windows and Linux builds from BetterRustCord main

[Windows and Linux commit build](../workflows/windows-commit-build.yml) keeps
publication disabled with a literal `false &&` guard on the `publish` job.
That job also requires a non-deleted push to `yrmdrtbck/BetterRustCord`'s `main`,
the event's exact `after` SHA, and the repository variable
`BETTERRUSTCORD_WINDOWS_RELEASES` set to `true`. The legacy variable name now
governs publication of the combined release, not packaging. Pushes to the
fork's `main` produce both packages even with publication disabled.

For artifact-only testing, use **Actions → Windows and Linux commit build → Run
workflow**, selecting a branch. GitHub requires the workflow on the default
branch before it can be manually dispatched. Manual runs do not need the
repository variable and cannot publish even after the literal guard is removed.
Download `commit-build-<full SHA>-<run attempt>` from the run's artifacts.
The zip contains the four verified release files; after extracting, restore the
Linux executable bit with `chmod +x BetterRustCord-linux-x86_64` if needed.
For a first Linux install, download `linux-bootstrap-<full SHA>-<run attempt>`,
check the tarball against the included SHA-256 sidecar, unpack it, and run
`./install.sh`. It installs the same SHA-stamped binary with the managed marker.

For user-facing discovery and the one-time manual install from an older client,
see [BetterRustCord Windows commit builds](../../README.md#betterrustcord-windows-commit-builds).

## Release contract

- Both build jobs check out the exact event SHA, pass it to Cargo as
  `BETTERRUSTCORD_BUILD_SHA` (40 lowercase hex characters), and run the publisher
  and Rust tests before packaging. Windows uses the existing `build-installer.cmd`
  on Windows x64 MSVC. Linux builds for `x86_64-unknown-linux-gnu` on Ubuntu 22.04,
  the same baseline as the separate Linux tarball workflow.
- `build-<full SHA>` points directly to that commit. The release is a prerelease,
  never marked latest. Its only uploaded assets are:
  - `RustCordSetup-<Cargo version>.exe`
  - `RustCordSetup-<Cargo version>.exe.sha256`
  - `BetterRustCord-linux-x86_64` (raw x86-64 ELF, not a tarball)
  - `BetterRustCord-linux-x86_64.sha256`

  Each sidecar is the lowercase SHA-256, two spaces, the exact executable
  filename, and a newline (LF or CRLF). The legacy Linux workflow will not
  attach tarballs to any `build-*` release.
- A read-only job verifies the exact two same-run artifact IDs and both pairs
  together. The publish job downloads only that job's verified bundle by ID.
  It checks the current `main` tip before creating a release and again immediately
  before publishing, verifies all four assets on the draft, and reads back the
  published tag, checksums, and immutability. GitHub does not provide an atomic
  “publish if branch tip still matches” operation, so a push in the final API
  request window can still advance `main`; the resulting tag remains pinned.
- On interruption, rerun **failed jobs** within the artifact retention period.
  A matching draft from the same run is resumed; a partial `starter` upload
  can be removed and retried. Published assets are never replaced. Published
  releases missing either platform, conflicting drafts, or differing
  already-uploaded draft bytes fail closed. If the original
  artifact is gone, inspect the draft manually before deleting it or retrying.

## Before enabling publication

Leave the opt-in unset until the checks below pass and the repository owner
explicitly authorizes activation and publication for this fork. Review, merge,
and local validation are not authorization to change settings or publish a release.

1. **Verify the trust boundary.** Restrict write access for releases and build tags,
   and access to change `main` and its workflows, to trusted maintainers and
   automation. The updater trusts this repository's release writers to supply
   the executable and its checksum. Immutability and checksums don't authenticate
   the publisher independently or replace code signing.
2. **Require immutable releases.** With approval, ensure Actions is allowed and
   [enable immutable releases](https://docs.github.com/en/code-security/how-tos/secure-your-supply-chain/establish-provenance-and-integrity/prevent-release-changes#enforcing-immutable-releases-for-your-repository)
   in the fork's repository settings before enabling the workflow. The setting
   applies to all new releases; other release procedures must also finish uploading
   assets while still in draft. The contents-only workflow token cannot inspect
   the setting (the [API requires Administration read](https://docs.github.com/en/rest/repos/repos#check-if-immutable-releases-are-enabled-for-a-repository)).
   The publisher checks `immutable: true` *after* publishing; a failed check fails
   the job but does not undo publication, so verify the setting first.
3. **Pass both smoke checks on real Windows x64** (a Windows VM or machine), using
   a disposable install and commit-identified test builds with a strict ancestor
   and descendant. Use isolated test fixtures for release discovery, not a live
   release or a change to the production opt-in. Use the actual Windows installer,
   updater, file swap and restart paths. Unit tests, Linux runs and merely compiling
   Windows binaries do not count.
   - **Success:** Start with the ancestor installed and running. Check that the
     newer build is offered without downloading anything. Choose **Download and
     Install**; verify the silent install and restart into the expected descendant
     (check the commit, not just the Cargo version), with settings and saved login
     preserved. Verify that an active call or stream prompts before restart.
   - **Forced late failure:** Restore the ancestor install and use a local test-only
     fault to fail the `rustcord-setup-<pid>.new` → `rustcord.exe` swap **after**
     the verified installer has moved the running `rustcord.exe` to `rustcord.old`.
     Verify a nonzero installer exit, a visible error and no updater-triggered
     restart. Verify that Setup restores the original executable at its normal
     path and that it relaunches with settings and saved login intact. A bad checksum
     or an installer that never starts does not exercise this recovery path.
   - Record the tested commits, Windows version, and evidence for both outcomes.
     Keep publication disabled if either check is missing or fails.
4. **Smoke test the Linux artifact on native Linux x86-64.** On Ubuntu 22.04,
   check the downloaded sidecar with `sha256sum -c BetterRustCord-linux-x86_64.sha256`,
   set the executable bit, and launch the verified raw binary with the normal
   runtime dependencies. Confirm it runs from a disposable install and record
   the tested commit and system. A fixture ELF or only inspecting the header
   does not verify launch compatibility.
5. **Activate only after approval and verification.** Remove the literal
   `false &&` guard from `publish` and set the repository Actions variable
   `BETTERRUSTCORD_WINDOWS_RELEASES` to `true` only with explicit rollout approval.
   A qualifying push to the fork's `main` is required. The optional
   `RUSTCORD_REGISTRY_URL` secret matches the existing build configuration. Monitor
   the first run for packaging success and exact tag, both executable/checksum pairs and
   immutability readback before directing users to the release. Do not offer a
   build that fails those checks. Unset the variable to gate future runs; this
   does not cancel jobs already running or withdraw existing releases.

The installer already contains compressed application and uninstaller payloads.
A compressed app-only update would need a consumer that verifies, stages and
replaces the app without bypassing installer responsibilities. Deltas also need
exact source and target identities, integrity checks, and a full-download
fallback. This workflow does not emit either format.
