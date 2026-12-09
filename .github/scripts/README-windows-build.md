# Windows builds from BetterRustCord main

[Windows commit build](../workflows/windows-commit-build.yml) is held for a
source-only rollout: its package job starts with a literal `false &&` guard,
so neither packaging nor publication can run even if a repository variable is set.
After removing that guard, an unset `BETTERRUSTCORD_WINDOWS_RELEASES` still skips
both jobs. The package job also requires `github.repository == 'yrmdrtbck/BetterRustCord'`,
`github.event_name == 'push'`, `github.ref == 'refs/heads/main'`,
`!github.event.deleted`, `github.sha == github.event.after`, and
`vars.BETTERRUSTCORD_WINDOWS_RELEASES == 'true'`. There are no PR, tag, or manual
triggers. Publication requires a successful package job and its exact artifact ID.

For user-facing discovery and the one-time manual install from an older client,
see [BetterRustCord Windows commit builds](../../README.md#betterrustcord-windows-commit-builds).

## Release contract

- The package job checks out the exact push SHA and exposes it to Cargo as
  `BETTERRUSTCORD_BUILD_SHA` (40 lowercase hex characters). It runs the Rust
  tests before executing the existing `build-installer.cmd` on Windows x64 MSVC.
- `build-<full SHA>` points directly to that commit. The release is a prerelease,
  never marked latest. Its only uploaded assets are `RustCordSetup-<Cargo
  version>.exe` and `RustCordSetup-<Cargo version>.exe.sha256`. The sidecar is
  the lowercase SHA-256, two spaces, and the installer filename, then a newline.
- The publish job only accepts the checked bundle from the same workflow run.
  It checks the current `main` tip before creating a release and again immediately
  before publishing, verifies both assets on the draft, and reads back the
  published tag, checksums, and immutability. GitHub does not provide an atomic
  “publish if branch tip still matches” operation, so a push in the final API
  request window can still advance `main`; the resulting tag remains pinned.
- On interruption, rerun **failed jobs** within the artifact retention period.
  A matching draft from the same run is resumed; a partial `starter` upload
  can be removed and retried. Published assets are never replaced. Conflicting
  drafts or differing already-uploaded bytes fail closed. If the original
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
4. **Activate only after approval and verification.** Remove the literal
   `false &&` guard and set the repository Actions variable
   `BETTERRUSTCORD_WINDOWS_RELEASES` to `true` only with explicit rollout approval.
   A qualifying push to the fork's `main` is required. The optional
   `RUSTCORD_REGISTRY_URL` secret matches the existing build configuration. Monitor
   the first run for packaging success and exact tag, installer, checksum and
   immutability readback before directing users to the release. Do not offer a
   build that fails those checks. Unset the variable to gate future runs; this
   does not cancel jobs already running or withdraw existing releases.

The installer already contains compressed application and uninstaller payloads.
A compressed app-only update would need a consumer that verifies, stages and
replaces the app without bypassing installer responsibilities. Deltas also need
exact source and target identities, integrity checks, and a full-download
fallback. This workflow does not emit either format.
