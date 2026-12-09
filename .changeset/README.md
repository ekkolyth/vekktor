# Changesets

Every PR that changes what ships adds a changeset:

```sh
npx changeset
```

Pick `patch`, `minor` or `major` and write one line for the changelog. The
file lands here as `.changeset/<random-name>.md`; commit it with the PR.

Merging the PR releases it. The Release workflow consumes every pending
changeset (`npm run ci:version` bumps `package.json`, `Cargo.toml`,
`Cargo.lock` and writes `CHANGELOG.md`), pushes that as `[release] v<version>`
to main, then builds that commit and publishes `v<version>` with its changelog
section as the notes.

PRs that ship nothing (CI, docs, tests) skip the changeset and release nothing.
