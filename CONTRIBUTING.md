# Contributing

## At a glance

- Open pull requests against **`dev`**. `dev` is where work lands.
- **`main` holds releases only.** The owner merges `dev` into `main` when a release is ready. Nobody else pushes to `main`.
- A pull request opened against `main` is moved to `dev` automatically (`.github/workflows/pr-base.yml`).

## Branches

| Branch | Use | Who writes to it |
|---|---|---|
| `dev` | Default branch. Pull requests and day-to-day work | Pull requests (merged by the owner) |
| `main` | Released code. Forks take updates from here (`scripts/merge-upstream.sh` merges `upstream/main`) | The owner, when releasing |

## Before you open a pull request

1. Branch from `dev`: `git switch -c my-change origin/dev`.
2. Run `yarn verify` (and `yarn verify:all-modules` if you touched a module).
3. Keep one subject per pull request.

By contributing you agree that your contribution is licensed under the terms in [LICENSE](LICENSE).
