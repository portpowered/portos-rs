# Releasing the portos crate

Only the `portos` crate (`crates/portos`, the generated Port OS REST client) is published to crates.io. Its releases
are tagged `portos-vX.Y.Z` so they never touch the other crates in this workspace, which stay `publish = false`.
`portos` has no path dependencies, so it publishes alone.

## How a release happens

1. Contract updates arrive as pull requests from the daily **Contract update** workflow
   (`.github/workflows/contract-update.yml`). It reads `next` on `@portpowered/reference-data`; when that is newer
   than `crates/portos/contract.json`'s `referenceData`, it runs `scripts/generate.sh update`, then
   `cargo fmt --check`, `cargo clippy -p portos` and `cargo test -p portos`, pushes `contract/reference-data-<version>`
   and opens a pull request whose title starts with `feat!:`, `feat:` or `fix:` (from `portos-sdkgen diff`). Run it
   by hand from the Actions tab with any dist-tag or exact version.
   - A pull request opened with `GITHUB_TOKEN` does not start CI; the workflow already ran the checks for `portos`.
     Push an empty commit to the branch (or close and reopen) if you want the full workspace CI on it.
   - If the repository does not let GitHub Actions create pull requests, the workflow opens an issue linking the
     branch instead. To allow pull requests: Settings > Actions > General > Workflow permissions >
     "Allow GitHub Actions to create and approve pull requests".
2. Pick the version from the commits since the last `portos-v*` tag (while at 0.x: `feat!:` and `feat:` bump the
   minor, `fix:` the patch). The crate takes `version.workspace = true`; to move `portos` alone, give it its own
   `version = "X.Y.Z"` in `crates/portos/Cargo.toml`. Merge that in a pull request.
3. Tag `main` and push the tag:

   ```sh
   git tag portos-v0.1.0 && git push origin portos-v0.1.0
   ```

4. **Release portos** (`.github/workflows/release.yml`) runs CI on the tag (workspace fmt, clippy and tests,
   `cargo publish -p portos --dry-run`, generated-code check), checks the tag equals `portos-v` + the crate version,
   runs `cargo publish -p portos`, and creates the GitHub release.

Rollback is fix-forward: publish a patch, then `cargo yank --version <bad> portos`.

## One-time setup: crates.io

**Now (first publish): API token.** crates.io trusted publishing can only be configured for a crate that already
exists, so the first releases publish with a crates.io API token stored as the repository Actions secret
`CRATES_SECRET_KEY` (scope: `publish-new` and `publish-update`, limited to the crate `portos`). The workflow passes it
as `CARGO_REGISTRY_TOKEN` to the publish step only.

**Later: trusted publishing (OIDC), no token.** After `portos` exists on crates.io:

1. crates.io > `portos` > Settings > Trusted Publishing > Add GitHub publisher:

   | Field | Value |
   | --- | --- |
   | Repository owner | `portpowered` |
   | Repository name | `portos-rs` |
   | Workflow filename | `release.yml` |
   | Environment | (leave empty) |

2. In `.github/workflows/release.yml`, give the publish job `id-token: write` and replace the publish step with:

   ```yaml
   - uses: rust-lang/crates-io-auth-action@3268eb413133e2960fa4ae0e963ca76380c54cd9 # v1.0.6
     id: auth
   - run: cargo publish -p portos
     env:
       CARGO_REGISTRY_TOKEN: ${{ steps.auth.outputs.token }}
   ```

3. Delete the `CRATES_SECRET_KEY` secret and revoke the token on crates.io. Optionally enable "trusted publishing
   only" for the crate.

## Generator and contract pins

`crates/portos/contract.json` pins both inputs of `crates/portos/src/generated/`:

- `referenceData`: the `@portpowered/reference-data` version. The contract-update workflow moves it.
- `sdkgen`: the `portos-sdkgen` commit (or tag) to run. Move it by hand in a pull request, run
  `scripts/generate.sh`, and commit the result; CI fails if the generated code differs from what the pins produce.
