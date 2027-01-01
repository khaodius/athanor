# Releasing

Releases are built and published from a Windows PC by `scripts\release.ps1`. Nothing depends on
GitHub Actions.

## Once per PC

```powershell
powershell -ExecutionPolicy Bypass -File scripts\setup-release.ps1
```

It installs the GitHub CLI and Inno Setup when they are missing, signs in to GitHub in the browser,
makes the update key and pushes its public half to `main`. Running it again changes nothing.

## Publishing a version

```powershell
powershell -ExecutionPolicy Bypass -File scripts\release.ps1 0.1.0
```

On a clean `main` with everything pushed, the script:

1. sets the version in `Cargo.toml` and `Cargo.lock`, and gives the changelog's Unreleased section
   the version and date; that section becomes the release notes;
2. fetches the DLSS libraries and builds `athanor.exe` and `ath.exe`;
3. makes the setup program and the portable `.zip` in `dist`, with `SHA256SUMS.txt`;
4. writes `latest.json` with each package's size and SHA-256, signs it and verifies the signature
   against the committed public key;
5. lists the files and asks before anything leaves the PC;
6. commits and pushes the version, and creates the GitHub release with its tag.

Until the question is answered with `y`, nothing is committed or published, and the version files go
back as they were. `-BuildOnly` makes the packages of the current version and stops there.

Installed copies read GitHub's latest release, which is never one marked as a pre-release, so every
version is published as a normal release, alphas included.

## The update key

Installed copies trust one Ed25519 key. Its public half is `packaging/update-key.pub`, compiled into
every build; a build without it has updates off. The private half is in
`%APPDATA%\athanor-release\update-key.bin`, encrypted for the Windows account that made it, so the
file is useless on another PC. Back the key up in a password manager:

```powershell
cargo run -q -p athanor-updater --bin athanor-sign -- export
```

`import` in place of `export` restores it on a new PC. If the key is lost, or has leaked, make a new
one with `keygen --force`; every installed copy then has to be reinstalled once by hand, because it
trusts only the old key.

## How a copy updates itself

| Copy | Told by | Package | Put in place by |
| ---- | ------- | ------- | --------------- |
| Installed | `unins000.exe` beside the app | `-x64-setup.exe` | The setup program, silently, once Athanor has quit |
| Portable | Neither of the others | `-x64-windows.zip` | Athanor, replacing each file by rename |
| Built from source | cargo's `CACHEDIR.TAG` above it | None | Athanor only says that a version is out |

An update is taken only when the signature holds, the version is newer and the package matches its
size and hash. A second Athanor that is open is never closed: its files move aside and go at the
next start.

While the repository is private, its releases cannot be read without an account. Settings >
Updates > "Use the GitHub CLI sign-in" (`ath update --github-cli`) then reads them with the account
signed in to the GitHub CLI. The sign-in is asked from the GitHub CLI each time, sent to
`api.github.com` only, and not stored. `ATHANOR_UPDATE_URL` names another folder to read releases
from, for tests; its files must be signed with the same key.
