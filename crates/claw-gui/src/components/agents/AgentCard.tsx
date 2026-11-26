import type { AgentState } from "@/store/appStore";
import { useAppStore } from "@/store/appStore";

/** Status colour is carried by the dot only; the label always states the state in text. */
const statusDot: Record<AgentState["status"], string> = {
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
      className={`relative mb-1 flex min-h-11 w-full min-w-0 flex-col justify-center rounded-lg border px-3 py-2 text-left motion-press focus-visible:outline focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-claw-500 ${
        selected
          ? "border-border-secondary bg-surface-tertiary"
          : "border-transparent hover:border-border-subtle hover:bg-surface-hover"
      }`}
    >
      {selected && (
        <span
          aria-hidden="true"
          className="gate-ticks absolute left-0 top-1/2 -translate-y-1/2 text-claw-500"
        />
      )}
      <span className="flex min-w-0 items-center gap-2">
        <span
          aria-hidden="true"
          className={`h-1.5 w-1.5 shrink-0 rounded-full ${statusDot[agent.status]}`}
        />
        <span className="min-w-0 flex-1 truncate text-sm font-medium text-text-primary">{agent.name}</span>
        <span className="shrink-0 text-xs text-text-secondary capitalize">{agent.status}</span>
      </span>
      <span className="mt-0.5 block truncate pl-3.5 font-mono text-xs text-text-muted">
        {agent.currentTask || agent.model}
      </span>
    </button>
  );
}
