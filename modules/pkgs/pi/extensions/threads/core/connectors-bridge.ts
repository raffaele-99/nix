import type { Api, Model, Usage } from "@earendil-works/pi-ai";
import type { ExtensionAPI, ExtensionContext, ExtensionFactory, ModelRegistry } from "@earendil-works/pi-coding-agent";

export type ServiceTier = "default" | "priority" | "ultrafast";

export interface ProviderSessionOptions {
	model?: Model<Api>;
	registry?: (ctx: ExtensionContext) => ModelRegistry;
	onUsage?: (usage: Usage) => void;
}
export type SessionExtensions = (options: ProviderSessionOptions) => ExtensionFactory[];
export type ServiceTierResolver = (model: Model<Api>, requested?: ServiceTier) => ServiceTier | undefined;
export type ThreadStatusResolver = (provider: string | undefined, session: ExtensionContext["sessionManager"]) => string[];
export type ToolRestrictor = (payload: unknown, model: Model<Api>, disallowedTools: ReadonlySet<string>) => unknown;

export interface StreamOverrideSupport {
	label: string;
}
export interface StreamOverrides {
	support(model: Model<Api>): StreamOverrideSupport | undefined;
	resolve(model: Model<Api>, requested?: boolean): boolean | undefined;
}

export interface OpenRouterCatalogModel {
	id: string;
	name: string;
	contextWindow: number;
	maxTokens: number;
	reasoning: boolean;
	input: ("text" | "image")[];
	cost: { input: number; output: number; cacheRead: number; cacheWrite: number };
}

/**
 * Optional runtime API published by the separate `connectors` extension.
 * Consumers call `getConnectors(pi)` and check its existence before accessing connector features.
 */
export interface ConnectorsExtension {
	readonly extensionPaths: readonly string[];
	readonly sessionExtensions: SessionExtensions;
	readonly resolveServiceTier: ServiceTierResolver;
	readonly restrictTools: ToolRestrictor;
	readonly streamOverrides: StreamOverrides;
	readonly threadStatus: ThreadStatusResolver;
	readonly openrouter?: {
		fetchModels(ctx: ExtensionContext): Promise<OpenRouterCatalogModel[]>;
		isModel(value: unknown): value is OpenRouterCatalogModel;
		toModel(entry: OpenRouterCatalogModel): Model<"openai-completions">;
		pickProvider(ctx: ExtensionContext, modelId: string, current?: string | null): Promise<string | null | undefined>;
	};
}

export interface ConnectorsBridge {
	get(): ConnectorsExtension | undefined;
}

const bridges = new WeakMap<ExtensionAPI["events"], ConnectorsBridge>();

export function discoverConnectors(pi: ExtensionAPI): ConnectorsBridge {
	const existing = bridges.get(pi.events);
	if (existing) return existing;

	let connectors: ConnectorsExtension | undefined;
	const attach = (candidate: unknown) => {
		if (!candidate || typeof candidate !== "object" || !Array.isArray((candidate as ConnectorsExtension).extensionPaths)) return;
		connectors = candidate as ConnectorsExtension;
	};
	pi.events.on("connectors:ready", attach);
	pi.events.emit("connectors:discover", attach);

	const bridge: ConnectorsBridge = { get: () => connectors };
	bridges.set(pi.events, bridge);
	return bridge;
}

/** Returns the loaded `connectors` extension API, or `undefined` if `connectors` is not loaded. */
export function getConnectors(pi: ExtensionAPI): ConnectorsExtension | undefined {
	return discoverConnectors(pi).get();
}
