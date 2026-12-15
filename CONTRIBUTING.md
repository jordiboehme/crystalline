# Contributing

Thank you for your interest in Crystalline. This page says how to report a problem, how to propose a change and what a change needs before it is merged.

## Report a problem or ask a question

- Open an issue at https://github.com/jordiboehme/crystalline/issues. Include the version (`crystalline --version`), the platform and the steps to reproduce.
- A security problem never goes into a public issue. See [SECURITY.md](SECURITY.md).

## Propose a change

1. For a larger change, open an issue first and describe what you want to change and why. Then we can agree on the approach before you write code.
2. Fork the repository and make your change on a branch.
3. Open a pull request against `main`. Describe what the change does and why.
4. CI must pass. The required check is `ci-passed`, and the branch must be up to date with `main` before it is merged.
5. The maintainer reviews the pull request and merges it.

## Test policy

- A new feature comes with tests that show it works.
- A bug fix comes with a test that fails without the fix and passes with it.
- A change to the web UI (Fluid) comes with unit tests. A change that adds, moves or renames a control also runs the browser smoke tests.

## Checks to run before you open a pull request

CI runs all of these, and every warning counts as an error.

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo nextest run --workspace   # or: cargo test --workspace
cargo test --workspace --doc
bash scripts/style-lint.sh
```

For a change in `fluid/`, run from that folder:

```sh
pnpm run format:check
pnpm lint
pnpm typecheck
pnpm test -- --run
pnpm build
```

[AGENTS.md](AGENTS.md) describes the workspace, the crates and the remaining project rules in detail.

## Style

- Commit messages are plain and short, in the conventional commit form (`fix(engine): ...`, `feat(fluid): ...`, `docs: ...`).
- Text uses short plain sentences and a plain hyphen "-", never an em or en dash.

## License

Crystalline is licensed under the Mozilla Public License 2.0. By contributing you agree that your contribution is licensed under the same license.
