import { isModelType, type Model } from "@earendil-works/pi-ai";
import type { ExtensionAPI, ExtensionContext } from "@earendil-works/pi-coding-agent";
import { openRouterModel, requestOpenRouterModels } from "./catalog.ts";
import { piAIRequire } from "../../pi-runtime.ts";
import type { ProviderConnector, ProviderUsage } from "../state.ts";
import { reconcileThreadCost, threadCostStatus } from "./thread-cost.ts";

const KEY_URL = "https://openrouter.ai/api/v1/key";
const CREDITS_URL = "https://openrouter.ai/api/v1/credits";

interface OpenRouterKeyResponse {
	data?: {
		limit?: number | null;
		limit_remaining?: number | null;
		effective_budget?: { remaining_usd?: number | null } | null;
	} | null;
}

interface OpenRouterCreditsResponse {
	data?: {
		total_credits?: number | null;
		total_usage?: number | null;
	} | null;
}

function formatDollars(amount: number): string {
	return `${amount < 0 ? "-" : ""}$${Math.abs(amount).toFixed(2)}`;
}

async function readAccountCredits(token: string): Promise<number | undefined> {
	const response = await fetch(CREDITS_URL, {
		headers: {
			authorization: `Bearer ${token}`,
			accept: "application/json",
			"user-agent": "pi-usage-footer/1",
		},
		signal: AbortSignal.timeout(15_000),
	});
	if (!response.ok) return undefined;
	const { data } = (await response.json()) as OpenRouterCreditsResponse;
	if (typeof data?.total_credits === "number" && Number.isFinite(data.total_credits)
		&& typeof data?.total_usage === "number" && Number.isFinite(data.total_usage)) {
		return data.total_credits - data.total_usage;
	}
	return undefined;
}

export async function readOpenRouterUsage(ctx: ExtensionContext): Promise<ProviderUsage> {
	const token = await ctx.modelRegistry.getApiKeyForProvider("openrouter");
	if (!token) throw new Error("An OpenRouter API key is required for OpenRouter usage");
	// The footer re-renders when this resolves, so reconciled thread cost shows with the new balance.
	const [usage] = await Promise.all([readKeyBalance(token), reconcileThreadCost(ctx.sessionManager, token).catch(() => {})]);
	return usage;
}

async function readKeyBalance(token: string): Promise<ProviderUsage> {
	const response = await fetch(KEY_URL, {
		headers: {
			authorization: `Bearer ${token}`,
			accept: "application/json",
			"user-agent": "pi-usage-footer/1",
		},
		signal: AbortSignal.timeout(15_000),
	});
	if (!response.ok) throw new Error(`OpenRouter usage returned HTTP ${response.status}`);
	const { data } = (await response.json()) as OpenRouterKeyResponse;
	if (typeof data?.limit_remaining === "number" && Number.isFinite(data.limit_remaining)) {
		return { credits: { balance: formatDollars(data.limit_remaining), unlimited: false } };
	}
	if (typeof data?.effective_budget?.remaining_usd === "number" && Number.isFinite(data.effective_budget.remaining_usd)) {
		return { credits: { balance: formatDollars(data.effective_budget.remaining_usd), unlimited: false } };
	}
	if (data?.limit === null && data?.limit_remaining === null) {
		const remaining = await readAccountCredits(token).catch(() => undefined);
		if (remaining !== undefined) return { credits: { balance: formatDollars(remaining), unlimited: false } };
		return { credits: { unlimited: true } };
	}
	throw new Error("OpenRouter key balance unavailable");
}

const { openrouterProvider } = piAIRequire("providers/openrouter") as typeof import("@earendil-works/pi-ai/providers/openrouter");

// Keep Pi's catalog, auth and request implementations. Live entries only fill
// in models released since that catalog was generated.
export function liveOpenRouterProvider(): ReturnType<typeof openrouterProvider> {
	const base = openrouterProvider();
	let latest: Model<"openai-completions">[] = [];
	const getAllModels = () => {
		const models = base.getAllModels?.() ?? base.getModels();
		const known = new Set(models.filter((model) => isModelType(model, "chat")).map((model) => model.id));
		return [...models, ...latest.filter((model) => !known.has(model.id))];
	};
	return {
		...base,
		getModels: () => getAllModels().filter((model) => isModelType(model, "chat")),
		getAllModels,
		refreshModels: async (context) => {
			if (!context.allowNetwork || context.signal.aborted) return;
			const models = (await requestOpenRouterModels(context.signal)).map(openRouterModel);
			await context.publish({ update: () => { latest = models; } });
		},
	};
}

export function createOpenRouterConnector(): ProviderConnector {
	// Only the main thread runs register, so this is always the main thread's session.
	let session: ExtensionContext["sessionManager"] | undefined;
	return {
		id: "openrouter",
		label: "OpenRouter",
		providers: ["openrouter"],
		readUsage: readOpenRouterUsage,
		status: () => session ? threadCostStatus(session) : [],
		register(pi: ExtensionAPI) {
			pi.registerProvider(liveOpenRouterProvider());
			pi.on("session_start", (_event, ctx) => { session = ctx.sessionManager; });
			pi.on("session_shutdown", () => { session = undefined; });
		},
	};
}
