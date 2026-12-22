---
id: "0013"
title: "Anchor worktree collect_diff() to merge-base(base_ref, HEAD) to eliminate upstream drift"
status: done
priority: P1
area: [relay-loop, worktree, diff]
created: 2026-12-22
target_gain: "Eliminate stale-base diff explosions (+299k / -52k lines) in warm/rebased task worktrees"
---

## Problem
In `#10599` (`+299,210 -6,329`), `#10693` (`-39,504`), `#10735` (`-42,880`), and `#10743` (`-52,013`), `worktree::collect_diff()` ran `git diff --numstat <wt.base_oid>`. After an agent rebased/pulled newer upstream commits in a reused task worktree, the stale `base_oid` polluted both report JSON size and the Code Diff drawer with unrelated upstream lines.

## Fix
- Added `diff_anchor(wt)` in `rs/relay-loop/src/worktree.rs`: prefer `git merge-base <base_ref> HEAD`, falling back to `git merge-base <base_oid> HEAD`, then `<base_oid>`.
- Wired `collect_diff()` to use `diff_anchor(wt)`.

## Verification
- `cargo test` in `rs/relay-loop` passed cleanly.
