import type { AgentState } from "@/store/appStore";
import { useAppStore } from "@/store/appStore";

const statusColors: Record<AgentState["status"], string> = {
  running: "bg-green-600 dark:bg-green-400",
  waiting: "bg-amber-600 dark:bg-amber-400",
  paused: "bg-text-muted",
  archived: "bg-text-muted",
  completed: "bg-claw-600 dark:bg-claw-400",
  failed: "bg-red-600 dark:bg-red-400",
  idle: "bg-text-muted",
};

export function AgentCard({ agent }: { agent: AgentState }) {
  const selectedAgentId = useAppStore((state) => state.selectedAgentId);
  const selected = selectedAgentId === agent.id;

  return (
    <button
      type="button"
      aria-pressed={selected}
      onClick={() => useAppStore.setState({ selectedAgentId: agent.id })}
      className={`mb-1 min-h-11 w-full min-w-0 rounded-lg px-3 py-2.5 text-left transition-colors ${
        selected
          ? "bg-claw-600/15 text-claw-700 glow-border dark:text-claw-300"
          : "hover:bg-surface-hover"
      }`}
    >
      <span className="flex min-w-0 items-center gap-2">
        <span
          aria-hidden="true"
          className={`h-2 w-2 shrink-0 rounded-full ${statusColors[agent.status]}`}
        />
        <span className="min-w-0 flex-1 truncate text-sm font-medium">{agent.name}</span>
        <span className="shrink-0 text-xs capitalize text-text-muted">{agent.status}</span>
      </span>
      <span className="mt-1 block truncate text-xs text-text-muted">
        {agent.currentTask || agent.model}
      </span>
    </button>
  );
}
