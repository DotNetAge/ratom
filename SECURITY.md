# Security Policy

[简体中文](SECURITY.zh-CN.md)

## Supported Versions

Only the latest released version receives security fixes.

| Version | Supported |
|---|---|
| 0.2.x (current release) | Yes |
| Earlier versions | No |

## Reporting a Vulnerability

**Do not report security vulnerabilities through public issues, discussions, or pull requests.**

How to report (either option):

1. Email csharp2002@hotmail.com with `[SECURITY] ratom` in the subject.
2. Use GitHub's [private vulnerability reporting](https://github.com/DotNetAge/ratom/security/advisories/new) if enabled for this repository.

Please include as much of the following as you can:

- Affected version and commit
- Steps to reproduce, or a minimal reproduction
- Impact and possible ways the issue could be exploited
- Any known mitigations

## Process

- Reports are acknowledged and answered as soon as possible.
- Once confirmed, a fix is prepared and a public disclosure date is coordinated with the reporter.
- After the fix ships, the reporter is credited in the release notes or the Security Advisory (with their consent).

## Scope

This project is an Agent Harness kernel embedded in a host application. The following are generally **out of scope**:

- Vulnerabilities introduced by the host application itself
- Model (LLM) output itself, or model behavior caused by prompt injection
- Known vulnerabilities in dependencies that are already fixed upstream and can be resolved by upgrading

The following are **in scope** and welcome:

- Tool-layer bypasses of authorization or the read-before-write check
- Privilege escalation and injection in command execution or path handling
- Cancellation or timeout failures that leave child processes behind
- Issues affecting the integrity of `cargo install`, prebuilt release artifacts, or the APT source
