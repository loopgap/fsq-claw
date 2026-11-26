import type { AgentState } from "@/store/appStore";
import { useI18n } from "@/i18n";

export function AgentTree({ agents, rootId }: { agents: AgentState[]; rootId: string }) {
  const { t } = useI18n();
  const root = agents.find((agent) => agent.id === rootId);
  if (!root) return null;

  return (
    <div className="ledger max-w-xl">
      <ul aria-label={t("panel.agentHierarchy")} className="min-w-0">
        <AgentTreeNode agent={root} agents={agents} depth={0} />
      </ul>
    </div>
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
    <li className="min-w-0">
      <div
        className="flex min-w-0 items-center gap-2 border-b border-border-subtle py-2 pr-3 text-sm last:border-b-0"
        style={{ paddingLeft: 12 + depth * 16 }}
      >
        <span aria-hidden="true" className="h-1.5 w-1.5 shrink-0 rounded-full bg-text-muted" />
        <span className="min-w-0 flex-1 truncate font-medium text-text-primary">{agent.name}</span>
        <span className="shrink-0 text-xs text-text-muted capitalize">{agent.status}</span>
      </div>
      {children.length > 0 && (
        <ul className="min-w-0 border-l border-border-subtle" style={{ marginLeft: 15 + depth * 16 }}>
          {children.map((child) => (
            <AgentTreeNode key={child.id} agent={child} agents={agents} depth={depth + 1} />
          ))}
        </ul>
      )}
    </li>
  );
}
