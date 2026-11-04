/**
 * Produces a compact, platform-neutral workspace label while keeping the
 * canonical path available in the surrounding UI.
 */
export function workspacePathLabel(path: string): string {
  const normalized = path.trim().replace(/\\/g, "/").replace(/\/+$/, "");
  const segments = normalized.split("/").filter(Boolean);

  if (segments.length === 0) return path.trim() || ".";
  if (segments.length === 1) return segments[0];

  return `…/${segments.slice(-2).join("/")}`;
}

interface WorkspacePathProps {
  path: string;
}

/** Displays the exact canonical root without relying on platform select styling. */
export function WorkspacePath({ path }: WorkspacePathProps) {
  return (
    <p className="workspace-path-value" title={path}>
      {path}
    </p>
  );
}
