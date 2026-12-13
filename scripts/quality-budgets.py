"""Shared capacity policy for local quality evidence and workspace hygiene."""

ROOT_HYGIENE_SCOPE_BUDGETS_MIB = (
    ("target", 7 * 1024),
    (".tmp", 3 * 512),
    ("crates/claw-gui/node_modules", 512),
    ("crates/claw-gui/dist", 64),
    (".sisyphus/evidence", 256),
)
ROOT_HYGIENE_TOTAL_BUDGET_MIB = 8 * 1024
EVIDENCE_BUDGET_MIB = 256
EVIDENCE_BUDGET_BYTES = EVIDENCE_BUDGET_MIB * 1024**2
