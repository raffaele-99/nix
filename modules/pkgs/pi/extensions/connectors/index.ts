import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { ProviderRegistry, type ProviderRegistryOptions } from "./core/registry.ts";
import type { ProviderFeature } from "./core/connector.ts";
import { discoverThreads, getThreads } from "./core/threads-bridge.ts";
import { anthropicConnector, anthropicConsoleConnector } from "./providers/anthropic/index.ts";
import { createOpenAIConnector } from "./providers/openai/index.ts";
import { createOpenAIState, type OpenAIState } from "./providers/openai/state.ts";
import { fetchOpenRouterModels, isOpenRouterModel, openRouterModel } from "./providers/openrouter/catalog.ts";
import { openRouterConnector } from "./providers/openrouter/index.ts";
import { pickOpenRouterProvider } from "./providers/openrouter/provider.ts";
import { createXaiConnector } from "./providers/xai/index.ts";

export function createDefaultProviders(
	state?: OpenAIState,
	options?: ProviderRegistryOptions,
	features: readonly ProviderFeature[] = [],
): ProviderRegistry {
	const settings = state ?? createOpenAIState();
	return new ProviderRegistry(
		[createOpenAIConnector(settings), anthropicConnector, anthropicConsoleConnector, openRouterConnector, createXaiConnector()],
		options,
		features,
	);
}

export default function (pi: ExtensionAPI, openAISettings?: OpenAIState, features: readonly ProviderFeature[] = []): void {
	discoverThreads(pi);
	const registry = createDefaultProviders(
		openAISettings,
		{ usageTools: process.env.PI_USAGE_TOOL === "1", footer: { statusKeys: () => getThreads(pi)?.footerStatusKeys ?? [] } },
		features,
	);
	registry.register(pi);

	// Publish a single explicit capability object so other extensions (e.g. `threads`)
	// can detect whether `connectors` is loaded without cross-importing its files.
	const here = dirname(fileURLToPath(import.meta.url));
	const connectors = {
		extensionPaths: [resolve(here), resolve(here, "index.ts")],
		sessionExtensions: registry.sessionExtensions,
		resolveServiceTier: registry.resolveServiceTier,
		restrictTools: registry.restrictTools,
		streamOverrides: registry.streamOverrides,
		threadStatus: registry.threadStatus,
		openrouter: {
			fetchModels: fetchOpenRouterModels,
			isModel: isOpenRouterModel,
			toModel: openRouterModel,
			pickProvider: pickOpenRouterProvider,
		},
	};
	pi.events.on("connectors:discover", (reply) => {
		if (typeof reply === "function") reply(connectors);
	});
	pi.events.emit("connectors:ready", connectors);
}
