# Contributing to ratom

[简体中文](CONTRIBUTING.zh-CN.md)

Thanks for your interest in contributing to ratom. This guide explains how to open an issue, change code, and what a pull request needs to pass. By participating, you agree to follow our [Code of Conduct](CODE_OF_CONDUCT.md).

## Before you start

- Small fixes (typos in docs, comments, extra tests) can go straight to a pull request.
- For anything else, open an issue first to describe the problem and the expected behavior. It avoids rework caused by a mismatch in direction.
- Do not report security vulnerabilities through public issues. Follow the [Security Policy](SECURITY.md) instead.

## Local development

Rust 1.88 or later is required (the project MSRV; see `rust-version` in `Cargo.toml`).

```bash
git clone https://github.com/DotNetAge/ratom
cd ratom
cargo test
```

Before submitting, all of the following must pass (the same set as `.github/workflows/ci.yml`):

```bash
cargo fmt --check
cargo test --all-targets
cargo clippy --all-targets -- -D warnings
cargo check --target wasm32-unknown-unknown --lib
```

If your change touches feature gates, transports, or the dependency list, also run:

```bash
cargo clippy --all-targets --no-default-features -- -D warnings
cargo check --target wasm32-unknown-unknown --lib --no-default-features
```

Live-endpoint tests are opt-in via `RATOM_BASE_URL`; the default test suite does not touch the network.

## Coding conventions

`AGENTS.md` in the repository root is the authoritative source for all engineering conventions. Read it before changing code, especially:

- Kernel responsibilities and design red lines (section 2)
- Fixed copy and defaults (section 3)
- Tool and hook behavior contracts (sections 4 and 5)
- Gates that must run after every change (section 7)

A few high-frequency rules:

- Do not introduce `unwrap()`, out-of-bounds indexing, division by zero, or panics. Treat every argument coming from the model as untrusted input.
- Tool failures return `Err` with an actionable next step.
- When changing public APIs, copy, defaults, or event ordering, update in this order: `src/` → tests → `DESIGN.md` → the guides → skills → examples → README.
- Chinese is the working language of `docs/`, `CLI.md`, and commit messages. README is bilingual (`README.md` English, `README.zh-CN.md` Chinese); keep both in sync. New GitHub community files are English by default, with a `.zh-CN.md` translation alongside.

## Commit messages

Use Conventional Commits, written in Chinese:

```
feat(cli): 支持 -h/--help 与 -V/--version
fix(tools): 修正 grep 的行号偏移
docs(readme): 补充 APT 源说明
chore(release): v0.2.3
```

- Mark breaking changes with `!` after the type, for example `refactor!: 全品牌改名`.
- Explain *why* and how you verified the change in the body, not just which files changed.

## Pull requests

- One pull request, one concern. Keep the title in the same style as commit messages.
- Fill in the checklist in `.github/pull_request_template.md`: purpose, affected scope, and verification results.
- Link related issues with `Closes #123`.
- CI must be green before merge, and all review comments must be addressed or explained.

## Docs and skills

- When you edit guides under `docs/` or the `skills/ratom-*` skills, keep both in sync and update the related indexes and examples.
- The README follows the "first screen" rule: state capabilities and facts only; detailed reference tables belong in `docs/USAGE.md`.

## License

This project is licensed under the MIT License. Your contributions are released under the same license.
