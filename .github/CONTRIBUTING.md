# Contributing & Pull Request Auto-Review Guide

`laoluandesk` uses a two-stage hardened GitHub PR Grading, Approval, and Squash-Merge pipeline ([`.github/workflows/pr-intake.yml`](workflows/pr-intake.yml) → [`.github/workflows/pr-auto-review.yml`](workflows/pr-auto-review.yml)), executing review policy strictly from `main` without running untrusted PR code.

## 1. Adding Team Colleagues

Only **trusted team authors** are eligible for automatic PR approval and automatic squash-merging (external public PRs are automatically graded and labeled, then held for maintainer review).

You can authorize a colleague in either of two ways:

1. **GitHub Collaborator (Recommended)**: Invite their GitHub account under **Settings → Collaborators → Add people** with `Write` (or higher) permission. All repository collaborators are automatically trusted without editing any config file.
2. **Policy Whitelist (Works even for Fork PRs)**: Add their GitHub username to `trusted_authors` in [`.github/pr-policy.json`](pr-policy.json) on `main`.

## 2. 100-Point Auto-Grading Rubric

Every Pull Request is scored out of **100 points** across 5 dimensions and tagged with `grade/*`, `risk/*`, and `size/*` labels:

| Dimension | Max Points | What It Checks |
| :--- | :---: | :--- |
| **Architecture & Security Redlines** | `35` | No leaked secrets/tokens, no merge conflict markers, zero upstream `rustdesk.com` / central server endpoints, Android JNI stays `Java_ffi_FFI_*`, no leftover `dbg!(...)` |
| **Blast Radius & Modularity** | `25` | Effective lines changed (excluding `Cargo.lock` / `pubspec.lock`) and file count (`size/XS` ≤50 lines up to `size/XL` >1200 lines) |
| **PR Context & Description** | `15` | Clear title (e.g. `feat: ...`, `fix: ...`) and filled Summary / Verification notes |
| **Verification & Test Signal** | `15` | Unit tests included (`#[test]`, `*_test.dart`) or verification results documented in the PR description |
| **Commit & Diff Hygiene** | `10` | No `.DS_Store` / `*.orig` / `*.rej` temp files and clean commit history |

### Grade Thresholds

- **Grade S (`90–100`)** / **Grade A (`80–89`)** / **Grade B (`70–79`)**: Eligible for **Auto-Approve + Auto-Squash-Merge** when `risk` is `low` or `medium`.
- **Grade C (`55–69`)**: Tagged `manual-review-required` for human review.
- **Grade D (`<55` or Redline Hit)**: Tagged `risk/high` + `Changes Requested`.

## 3. When Manual Review Is Forced (Even for Team Members)

To protect release integrity and CI security, auto-merge always pauses for human confirmation when a PR:
- Is marked as **Draft**;
- Modifies `.github/workflows/`, `.github/actions/`, `.github/scripts/`, or `.github/pr-policy.json`;
- Exceeds `1,200` effective changed lines or `35` changed files (`risk/high`);
- Triggers any serverless architecture or secret-scan redline.

> **Note on Release Builds**: Auto-merged PRs land cleanly on `main` without triggering immediate multi-platform build storms—`Build All Platforms` batches `main` commits on its 3-hour cooldown schedule (or anytime on demand via **Actions → Build All Platforms → Run workflow**).
