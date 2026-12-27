## What changed

<!-- What problem does this PR solve? Why this approach? -->

## Related issue

<!-- Closes #123 -->

## Type of change

- [ ] Bug fix
- [ ] New feature
- [ ] Documentation
- [ ] Refactor / performance
- [ ] Build / CI / release
- [ ] Breaking change (describe migration)

## Verification

<!-- Which checks did you run? How did you verify? -->

- [ ] `cargo fmt --check`
- [ ] `cargo test --all-targets`
- [ ] `cargo clippy --all-targets -- -D warnings`
- [ ] `cargo check --target wasm32-unknown-unknown --lib`
- [ ] For feature / transport / dependency changes: `--no-default-features` checks run

## Checklist

- [ ] I have read `AGENTS.md` and the change follows its conventions
- [ ] Public API / copy / defaults / event ordering changed: docs and examples updated as required
- [ ] New or edited docs match the language and tone of neighboring files
- [ ] No security vulnerabilities introduced (no `unwrap()`, out-of-bounds indexing, command injection, or path traversal)
