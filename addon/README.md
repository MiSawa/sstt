# sstt-probe

A throwaway fcitx5 `Category=Module` addon for task 1 (per-app behaviour table).

Every key press and release, `InputContextReset`, focus-in and focus-out is logged as one `ProbeEvent` line (flat `key=value` record) in the `sstt-probe` log category.
Run fcitx5 with `--verbose=sstt-probe=5` to see them (`probe-run` in the dev shell does this).

Keys are never filtered, except these hotkeys, which are accepted and not passed to the input method.
The action runs on press; the release is swallowed.

| Key | Action |
| --- | --- |
| Super+F9 | `commitString("[sstt]")`, leaving any selection alone |
| Super+F10 | `deleteSurroundingText` over the current selection (if the surrounding text is valid and non-empty), then `commitString("[sstt]")` |
| Super+F11 | `commitString("[sstt-1]\n[sstt-2]")` |

Build and run from the repository root: `probe-build`, then `probe-run`.
