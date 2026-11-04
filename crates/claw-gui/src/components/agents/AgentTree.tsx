import type { AgentState } from "@/store/appStore";
import { useI18n } from "@/i18n";

export function AgentTree({ agents, rootId }: { agents: AgentState[]; rootId: string }) {
  const { t } = useI18n();
  const root = agents.find((agent) => agent.id === rootId);
  if (!root) return null;

  return (
    <ul aria-label={t("panel.agentHierarchy")} className="space-y-2">
      <AgentTreeNode agent={root} agents={agents} depth={0} />
    </ul>
  );
}

function AgentTreeNode({
  agent,
  agents,
  depth,
}: {
  agent: AgentState;
  agents: AgentState[];
  depth: number;
}) {
  const children = agents.filter((candidate) => candidate.parentId === agent.id);

  return (
    <li>
      <div
        className="flex min-w-0 items-center gap-2 rounded-lg bg-surface-tertiary px-3 py-2 text-sm"
        style={{ marginLeft: depth * 16 }}
      >
        <span aria-hidden="true" className="h-2 w-2 shrink-0 rounded-full bg-text-muted" />
        <span className="min-w-0 flex-1 truncate font-medium">{agent.name}</span>
        <span className="shrink-0 text-xs capitalize text-text-muted">{agent.status}</span>
      </div>
      {children.length > 0 && (
        <ul className="mt-2 space-y-2">
          {children.map((child) => (
            <AgentTreeNode key={child.id} agent={child} agents={agents} depth={depth + 1} />
          ))}
        </ul>
      )}
    </li>
  );
}
