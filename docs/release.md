# Free pool Linux prerelease

The release workflow builds native Linux x86_64 and ARM64 in the official Rust 1.100.1 Debian
Bookworm images, each pinned by its architecture-specific manifest digest. Packaging inspects the ELF
and rejects GLIBC requirements above 2.36 or runtime libraries outside libc6 and
libgcc-s1. Install those packages and ca-certificates in the runtime container.

## Trigger and names

The workflow runs only in `todaysday/gottem`, on
`refs/heads/codex/gottem-free-quota-pool`, after either:

- A push whose final commit message contains the literal `[release-free-pool]`.
  The checked-out commit is checked again before building. Ordinary edits do
  not publish releases.
- An explicit `workflow_dispatch` for that same branch. GitHub offers manual
  dispatch once the workflow exists on the default branch; the marked push is
  the initial release path.

No source ref, tag or shell command is accepted as workflow input. The workflow
pins a literal `SOURCE_COMMIT` containing the Rust code, docs and scripts but
no changes under `.github/workflows`. A separate automation commit adds the
workflows and that pinned source hash. This follows GitHub's release permission
requirements without granting the workflow permission to modify workflows.
`SHA` below means the full tested source commit; `SHORT` is its first twelve
characters. `GITHUB_SHA` identifies the separate automation commit.

| Item | Name |
| --- | --- |
| Tag | `free-pool-SHA` |
| Title | `Gottem free pool (SHORT)` |
| Archive | `gottem-free-pool-SHORT-{x86_64,aarch64}-unknown-linux-gnu.tar.gz` |
| Other assets | `SHA256SUMS`, architecture-specific provenance and README files |
| Status | Prerelease, explicitly not Latest |

The tag targets that exact commit. Existing tags must already point directly to
it; existing releases are never overwritten, including on reruns.

## Build and publication

The build job has read-only repository access with no persisted credentials or
restored build cache. It runs formatting, selected Rust tests with Cargo.lock,
the release build without default features, and the real CLI smoke test. The
smoke test uses simulated DNS and loopback-only sockets without provider keys
or live provider calls.

The package has an explicit member allowlist: binary, project MIT/Apache
licenses, Cargo.lock, setup documentation, disabled quota/credential examples,
README, build record and checksums. Dirty tracked source, symlink inputs,
enabled examples, preset balances and mismatched CLI versions are rejected.
Archive timestamps and ownership are normalized. Build records include the run
identity, so different runs are not claimed to produce identical archives.

Only the separate publish job receives `contents: write`. It downloads the
successful build's artifact ID, validates the exact regular-file allowlist,
checksums and commit/run provenance, and never executes or extracts artifact
contents. It creates a draft, uploads four assets, verifies their server-side
digests and the tag, then publishes the prerelease. Failed verification leaves
an unpublished draft. A maintainer can inspect and remove an incomplete draft
before retrying; the workflow never deletes releases or moves tags.

Repository settings must permit Actions and token-based release writes. A
branch/tag rule or organization policy can reject publication; the workflow
does not bypass such restrictions.

## Verify and install

Download all assets from one release. Replace SHORT with its hash and TARGET with `x86_64-unknown-linux-gnu` or `aarch64-unknown-linux-gnu`:

```sh
sha256sum --check SHA256SUMS
tar -xzf gottem-free-pool-SHORT-TARGET.tar.gz
cd gottem-free-pool-SHORT-TARGET
sha256sum --check SHA256SUMS
install -m 0755 gottem /usr/local/bin/gottem
gottem --version
```

For TravelMCP, copy this executable into its Bookworm image and mount persistent
quota/domain files: [travelmcp-integration.md](travelmcp-integration.md).
Every example account and route remains disabled. Verify account limits and
hard caps before activation: [free-only.md](free-only.md).

`provenance.json` is an unsigned build record, not a signed attestation. It
contains both source and automation commits, compiler versions, immutable image, target, ABI
requirements, Cargo.lock and binary hashes, and workflow run URL.

## Official inputs

Verified on 2026-12-09 and pinned in the workflow:

- [Official Rust image](https://hub.docker.com/_/rust/tags):
  `rust:1.100.1-bookworm@sha256:544d4010f765adba2f996d292a7c7e17ba6e980e9e55752568d861fa292bd601` (x86_64) and `rust:1.100.1-bookworm@sha256:6757e19ce30d85d3a0bcbdcbdd629812e31e1ccc6e19a996e04a30777df51a8a` (ARM64).
- [Checkout v6.1.0](https://github.com/actions/checkout/releases/tag/v6.1.0):
  `d23441a48e516b6c34aea4fa41551a30e30af803`.
- [Upload artifact v7.0.2](https://github.com/actions/upload-artifact/releases/tag/v7.0.2):
  `cf430e030ddbb5b0abf93d22962f4752f3646cd9`.
- [Download artifact v8.0.2](https://github.com/actions/download-artifact/releases/tag/v8.0.2):
  `9000827ccba6bdab643e8b6fd33ac0654aef8333`.
- [GitHub CLI release creation](https://cli.github.com/manual/gh_release_create)
  documents explicit target commits and draft asset uploads.
- [GitHub release immutability](https://docs.github.com/en/repositories/releasing-projects-on-github/managing-releases-in-a-repository)
  explains attaching assets before publication.

To check a local binary without packaging or publishing:

```sh
python3 scripts/package-release.py --binary target/release/gottem --check-binary
```

A binary built on a newer distribution can correctly fail this ABI check. The
final Bookworm build and release publication run in GitHub Actions.
