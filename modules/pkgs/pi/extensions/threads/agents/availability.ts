import type { ExtensionContext } from "@earendil-works/pi-coding-agent";

export const AGENTS_STATE = "pi2-agents-state";
// These can start or queue work. Observation and cancellation remain available.
export const AGENT_WORK_TOOLS = new Set(["spawn_agent", "subagent", "followup_task", "send_input", "resume_agent"]);

export function agentsEnabled(ctx: ExtensionContext): boolean {
	for (const entry of ctx.sessionManager.getBranch().toReversed()) {
		if (entry.type !== "custom" || entry.customType !== AGENTS_STATE) continue;
		const data = entry.data as { enabled?: boolean } | undefined;
		if (typeof data?.enabled === "boolean") return data.enabled;
	}
	return false;
}

export function requireAgents(ctx: ExtensionContext): void {
	if (!agentsEnabled(ctx)) throw new Error("Subagents are disabled. Use /agents toggle to enable them.");
}
