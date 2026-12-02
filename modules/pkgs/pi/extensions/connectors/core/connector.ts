import { randomUUID } from "node:crypto";
import type { Api, AssistantMessageEventStream, Model, SimpleStreamOptions, TranscriptContext, Usage } from "@earendil-works/pi-ai";
import type { SimpleStreamOptions as CompatSimpleStreamOptions } from "@earendil-works/pi-ai/compat";
import type { ExtensionAPI, ExtensionContext, ExtensionFactory, ModelRegistry } from "@earendil-works/pi-coding-agent";

// Request settings shared by stock and optional provider transports.
export interface ThreadConfig {
	threadId: string;
	effort: string | null;
	reasoningSummary: string | null;
	verbosity: string | null;
	serviceTier: string | null;
}

export type ServiceTier = "default" | "priority" | "ultrafast";

const fallbackSessionId = randomUUID();

export function requestConfig(options?: CompatSimpleStreamOptions & { serviceTier?: string }, state?: { ultrafast?: boolean }): ThreadConfig {
	return {
		threadId: options?.sessionId ?? fallbackSessionId,
		effort: options?.reasoning ?? null,
		reasoningSummary: "auto",
		verbosity: null,
		// Per-request worker settings must not be overridden by the main thread.
		serviceTier: options?.serviceTier ?? (state?.ultrafast ? "ultrafast" : null),
	};
}

export interface CachedUsageWindow {
	usedPercent: number;
	limitWindowSeconds: number;
	resetAt: number;
}
export interface ProviderUsageCache {
	observedAt: string;
	primary?: CachedUsageWindow;
	secondary?: CachedUsageWindow;
	credits?: { balance?: string; unlimited: boolean };
}
export type ProviderUsage = Omit<ProviderUsageCache, "observedAt">;
export interface UsageSnapshot { dateTime: string; usage: number }
export interface UsageChange {
	percentagePointsUsed: number;
	since: string;
	observedAt: string;
	elapsedSeconds?: number;
}

// A feature may replace a provider's stock transport for selected requests. The
// provider only asks whether an override applies; it never knows the feature.
export interface StreamOverrideOptions { streamOverride?: boolean }
export interface StreamOverrideSupport { label: string }
export interface ProviderStreamOverride {
	status?(model: Model<Api>): string[];
	streamSimple(model: Model<Api>, context: TranscriptContext, options: (SimpleStreamOptions & StreamOverrideOptions) | undefined, config: ThreadConfig): AssistantMessageEventStream;
}
export interface ProviderFeature {
	/** The override for one request, or undefined to use the stock transport. */
	override?(connector: string, model: Model<Api>, options?: StreamOverrideOptions | SimpleStreamOptions): ProviderStreamOverride | undefined;
	/** Whether this feature supports a per-request override for the connector. */
	support?(connector: string, model: Model<Api>): StreamOverrideSupport | undefined;
	register?(pi: ExtensionAPI): void;
}
export type StreamOverrideResolver = (model: Model<Api>, options?: StreamOverrideOptions | SimpleStreamOptions) => ProviderStreamOverride | undefined;
export interface StreamOverrides {
	support(model: Model<Api>): StreamOverrideSupport | undefined;
	resolve(model: Model<Api>, requested?: boolean): boolean | undefined;
}

// Account usage is separate from provider request settings and session history.
export interface ProviderState {
	readonly label: string;
	usageText: string;
	usageDeltaText?: string;
	usageCache?: ProviderUsageCache;
	snapshots: UsageSnapshot[];
	recentChange?: UsageChange;
}
export function createProviderState(label: string): ProviderState {
	return { label, usageText: `${label} usage…`, snapshots: [] };
}

export interface ProviderSessionOptions {
	/** The session's fixed model; child sessions receive only their provider's hooks. */
	model?: Model<Api>;
	registry?: (ctx: ExtensionContext) => ModelRegistry;
	onUsage?: (usage: Usage) => void;
}
export type SessionExtensions = (options: ProviderSessionOptions) => ExtensionFactory[];
export type ServiceTierResolver = (model: Model<Api>, requested?: ServiceTier) => ServiceTier | undefined;
/** Statuses about one thread's own session, from the connector for the provider of that thread's model. */
export type ThreadStatusResolver = (provider: string | undefined, session: ExtensionContext["sessionManager"]) => string[];
/** Optional provider-specific payload transform to disallow a set of tools without dropping declarations. */
export type ToolRestrictor = (payload: unknown, model: Model<Api>, disallowedTools: ReadonlySet<string>) => unknown;

export interface ProviderConnector {
	readonly id: string;
	readonly label: string;
	readonly providers: readonly string[];
	readUsage?(ctx: ExtensionContext): Promise<ProviderUsage>;
	snapshotPath?(): string;
	status?(model: Model<Api>): string[];
	/** Statuses about one thread's own session, e.g. what it has cost. Called on every render of its footer or view. */
	threadStatus?(session: ExtensionContext["sessionManager"]): string[];
	/** Footer label when the provider owns compaction; Pi's compaction shows as "default". */
	compactionLabel?(model: Model<Api>): string | undefined;
	resolveServiceTier?: ServiceTierResolver;
	restrictTools?: ToolRestrictor;
	/** Root-only commands, preferences and transport registration. */
	register?(pi: ExtensionAPI, resolveOverride?: StreamOverrideResolver): void;
	/** Session-local hooks; also installed in workers and side sessions. */
	registerSession?(pi: ExtensionAPI, options: ProviderSessionOptions, resolveOverride?: StreamOverrideResolver): void;
}
export interface ConnectedProvider {
	connector: ProviderConnector;
	state: ProviderState;
	/** Connector status with any feature-provided status in front. */
	status?(model: Model<Api>): string[];
}
export function connectProvider(connector: ProviderConnector, status?: (model: Model<Api>) => string[]): ConnectedProvider {
	return { connector, state: createProviderState(connector.label), ...(status ? { status } : {}) };
}
export function activeProvider(connected: readonly ConnectedProvider[], provider: string | undefined): ConnectedProvider | undefined {
	return provider === undefined ? undefined : connected.find((entry) => entry.connector.providers.includes(provider));
}
