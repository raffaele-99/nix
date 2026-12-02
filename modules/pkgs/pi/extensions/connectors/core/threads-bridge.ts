import type { AgentMessage } from "@earendil-works/pi-agent-core";
import type { ExtensionAPI, ExtensionContext, SessionEntry } from "@earendil-works/pi-coding-agent";

export type HistoryProjector = (messages: AgentMessage[], branch: SessionEntry[]) => AgentMessage[];

/** Optional runtime API published by the separate `threads` extension. */
export interface ThreadsExtension {
	readonly footerStatusKeys?: readonly string[];
	registerHistoryProjector(manager: ExtensionContext["sessionManager"], projector: HistoryProjector): () => void;
}

export interface ThreadsBridge {
	get(): ThreadsExtension | undefined;
	/** Register a history projector if/when the `threads` extension is loaded. */
	registerHistoryProjector(manager: ExtensionContext["sessionManager"], projector: HistoryProjector): () => void;
}

interface PendingProjector {
	manager: ExtensionContext["sessionManager"];
	projector: HistoryProjector;
	detach?: () => void;
}

const bridges = new WeakMap<ExtensionAPI["events"], ThreadsBridge>();

export function discoverThreads(pi: ExtensionAPI): ThreadsBridge {
	const existing = bridges.get(pi.events);
	if (existing) return existing;

	let threads: ThreadsExtension | undefined;
	const pending = new Set<PendingProjector>();

	const attach = (candidate: unknown) => {
		if (!candidate || typeof candidate !== "object" || typeof (candidate as ThreadsExtension).registerHistoryProjector !== "function") return;
		const found = candidate as ThreadsExtension;
		if (threads === found) return;
		threads = found;
		for (const entry of pending) {
			entry.detach?.();
			entry.detach = found.registerHistoryProjector(entry.manager, entry.projector);
		}
	};

	pi.events.on("threads:ready", attach);
	pi.events.emit("threads:discover", attach);

	const bridge: ThreadsBridge = {
		get: () => threads,
		registerHistoryProjector(manager, projector) {
			const entry: PendingProjector = { manager, projector };
			pending.add(entry);
			if (threads) entry.detach = threads.registerHistoryProjector(manager, projector);
			return () => {
				pending.delete(entry);
				entry.detach?.();
				entry.detach = undefined;
			};
		},
	};
	bridges.set(pi.events, bridge);
	return bridge;
}

/** Returns the loaded `threads` extension API, or `undefined` if `threads` is not loaded. */
export function getThreads(pi: ExtensionAPI): ThreadsExtension | undefined {
	return discoverThreads(pi).get();
}
