import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { discoverConnectors } from "./core/connectors-bridge.ts";
import { registerHistoryProjector } from "./core/session-history.ts";
import { registerSubagents } from "./agents/index.ts";
import { registerBtw } from "./btw/index.ts";
import { registerGoal } from "./goal/index.ts";

export default function (pi: ExtensionAPI): void {
	// Publish `threads` capabilities so other extensions (e.g. `connectors`)
	// can register history projectors or display thread statuses without importing `threads` files.
	const threads = { footerStatusKeys: ["pi-goal"], registerHistoryProjector };
	pi.events.on("threads:discover", (reply) => {
		if (typeof reply === "function") reply(threads);
	});
	pi.events.emit("threads:ready", threads);

	// Initialize discovery eagerly so `connectors:ready` is captured regardless of load order.
	discoverConnectors(pi);

	const goal = registerGoal(pi, { liveWorkerUsage: true });
	registerSubagents(pi, undefined, { onWorkerUsage: goal.recordWorkerUsage });
	registerBtw(pi);
}
