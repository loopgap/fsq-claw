# Workspace inventory baseline — historical

This is the baseline procedure and classification policy captured on 2026-08-02.
It is historical evidence, not a claim that the worktree is clean.

The mixed worktree snapshot at capture time contained 191 status entries and 66
staged, 144 unstaged, 28 untracked, and 4 deletion state flags (a path can carry
more than one flag). Counts are intentionally not release metrics; regenerate
the inventory before each batch handoff.

Generate the full per-file table with:

```powershell
pwsh -NoProfile -File scripts/export-workspace-inventory.ps1 -OutputPath .tmp/workspace-inventory.csv
```

The CSV records `path`, staged/unstaged/untracked status, batch ownership,
handwritten/generated classification, proposed decision, and a mandatory reference
check. Files under runtime/API/memory/tools/device bridge and GUI source are retained
for adoption review. Caches, browser traces, temporary agent planning material and
build output are generated or temporary. No archive or deletion is valid until the
`reference_check` is resolved against build, test, CI and documentation references.
