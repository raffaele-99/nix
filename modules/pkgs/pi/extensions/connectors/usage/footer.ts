import type { ContextUsage, ExtensionAPI, ExtensionContext, Theme } from "@earendil-works/pi-coding-agent";
import { type TUI, truncateToWidth, visibleWidth } from "@earendil-works/pi-tui";
import { activeProvider, type ConnectedProvider } from "../core/connector.ts";
import { createUsageMonitor } from "./monitor.ts";

const REFRESH_INTERVAL_MS = 5 * 60_000;
const MODEL_GAP = 2;
const MIN_USAGE_WIDTH = 8;

function colorAccount(text: string, theme: Theme): string {
	return text.split(" · ").map((part, index) => {
		const color = index === 0 ? "muted"
			: part.startsWith("reset ") ? "warning"
			: part.endsWith(" left") ? "success"
			: part.includes("% used in last ") ? "error"
			: part.endsWith("credits") ? "borderAccent"
			: "muted";
		return `${index > 0 ? theme.fg("dim", " · ") : ""}${theme.fg(color, part)}`;
	}).join("");
}

/** Same token format as pi's built-in footer (e.g. 200k, 1.0M). */
function formatTokens(count: number): string {
	if (count < 1000) return count.toString();
	if (count < 10_000) return `${(count / 1000).toFixed(1)}k`;
	if (count < 1_000_000) return `${Math.round(count / 1000)}k`;
	if (count < 10_000_000) return `${(count / 1_000_000).toFixed(1)}M`;
	return `${Math.round(count / 1_000_000)}M`;
}

/** Context fill and the compaction in charge, e.g. `20.5%/1.0M (default)`. */
function contextText(usage: ContextUsage | undefined, contextWindow: number, compaction: string, theme: Theme): string {
	const percent = usage?.percent ?? 0;
	const fill = usage?.percent === null ? "?" : `${percent.toFixed(1)}%`;
	const text = `${fill}/${formatTokens(usage?.contextWindow ?? contextWindow)} (${compaction})`;
	return theme.fg(percent > 90 ? "error" : percent > 70 ? "warning" : "dim", text);
}

/** Mirrors the model label on the right of pi's built-in footer. */
function modelLabel(ctx: ExtensionContext): string {
	const model = ctx.model;
	if (!model) return "no-model";
	if (!model.reasoning) return model.id;
	const level = ctx.thinkingLevel || "off";
	return `${model.id} • ${level === "off" ? "thinking off" : level}`;
}

export interface ProviderFooterOptions {
	/** Independent features may add status rows without coupling the renderer to them. */
	statusKeys?: readonly string[] | (() => readonly string[]);
}

export default function providerFooter(
	pi: ExtensionAPI,
	connected: readonly ConnectedProvider[],
	onUsageCached: (entry: ConnectedProvider) => void,
	options: ProviderFooterOptions = {},
): void {
	let currentContext: ExtensionContext | undefined;
	let tui: TUI | undefined;
	let timer: ReturnType<typeof setInterval> | undefined;
	let disposeFooter: (() => void) | undefined;
	let stopped = false;
	// getContextUsage projects the whole session; renders happen every frame. Every
	// append moves the leaf, so the result only changes with the session, leaf or model.
	let contextCache: { key: unknown[]; usage: ContextUsage | undefined } | undefined;
	const contextUsage = (ctx: ExtensionContext): ContextUsage | undefined => {
		const manager = ctx.sessionManager;
		const key = [manager, manager.getSessionId(), manager.getLeafId(), ctx.model];
		if (contextCache?.key.every((value, index) => value === key[index])) return contextCache.usage;
		contextCache = { key, usage: ctx.getContextUsage() };
		return contextCache.usage;
	};
	const monitors = connected.filter((entry) => entry.connector.readUsage).map((entry) => createUsageMonitor(
		entry,
		() => tui?.requestRender(),
		() => onUsageCached(entry),
	));

	const refresh = (ctx: ExtensionContext): void => {
		if (stopped || ctx.mode !== "tui") return;
		currentContext = ctx;
		for (const monitor of monitors) void monitor.refresh(ctx);
	};

	pi.on("session_start", (_event, ctx) => {
		if (stopped || ctx.mode !== "tui") return;
		currentContext = ctx;
		timer ??= setInterval(() => {
			if (currentContext) refresh(currentContext);
		}, REFRESH_INTERVAL_MS);
		timer.unref();
		ctx.ui.setFooter((footerTui, theme, footerData) => {
			disposeFooter?.();
			tui = footerTui;
			const unsubscribe = footerData.onBranchChange(() => footerTui.requestRender());
			const dispose = (): void => {
				if (disposeFooter !== dispose) return;
				disposeFooter = undefined;
				unsubscribe();
				tui = undefined;
			};
			disposeFooter = dispose;
			return {
				render(width: number): string[] {
					if (!currentContext) return [];
					const separator = theme.fg("dim", " · ");
					const home = process.env.HOME || process.env.USERPROFILE;
					const cwd = currentContext.sessionManager.getCwd();
					let directory = cwd === home ? "~" : home && cwd.startsWith(`${home}/`) ? `~${cwd.slice(home.length)}` : cwd;
					const branch = footerData.getGitBranch();
					if (branch) directory += ` (${branch})`;
					directory = theme.fg("dim", truncateToWidth(directory, Math.max(8, Math.floor(width * 0.3)), "..."));
					const model = currentContext.model;
					const active = activeProvider(connected, model?.provider);
					const statuses = active && model ? [
						...(active.status?.(model) ?? active.connector.status?.(model) ?? []),
						...(active.connector.threadStatus?.(currentContext.sessionManager) ?? []),
					] : [];
					const context = model ? separator + contextText(contextUsage(currentContext), model.contextWindow ?? 0,
						active?.connector.compactionLabel?.(model) ?? "default", theme) : "";
					const statusText = context
						+ statuses.map((status) => separator + theme.fg("accent", status)).join("");
					const modelText = modelLabel(currentContext);
					const providerModelText = model && footerData.getAvailableProviderCount() > 1 ? `(${model.provider}) ${modelText}` : modelText;
					const usageText = active?.connector.readUsage
						? [active.state.usageText, active.state.usageDeltaText].filter(Boolean).join(" · ") : "";
					const usageWidth = width - visibleWidth(directory) - visibleWidth(separator) - visibleWidth(statusText)
						- MODEL_GAP - visibleWidth(modelText);
					const usage = usageText && usageWidth >= MIN_USAGE_WIDTH
						? separator + colorAccount(truncateToWidth(usageText, usageWidth, "..."), theme) : "";
					const left = directory + usage + statusText;
					const leftWidth = visibleWidth(left);
					const rightWidth = width - leftWidth - MODEL_GAP;
					const right = visibleWidth(providerModelText) <= rightWidth ? providerModelText
						: rightWidth > 0 ? truncateToWidth(modelText, rightWidth, "") : "";
					const line = right ? left + " ".repeat(width - leftWidth - visibleWidth(right)) + theme.fg("dim", right) : left;
					const extensionStatuses = footerData.getExtensionStatuses();
					const keys = typeof options.statusKeys === "function" ? options.statusKeys() : (options.statusKeys ?? []);
					const extra = keys.flatMap((key) => {
						const status = extensionStatuses.get(key);
						if (!status) return [];
						const text = truncateToWidth(status, width, "...");
						return [theme.fg("dim", " ".repeat(Math.max(0, width - visibleWidth(text))) + text)];
					});
					return [truncateToWidth(line, width, "..."), ...extra];
				},
				invalidate: () => {},
				dispose,
			};
		});
		refresh(ctx);
	});
	pi.on("model_select", (_event, ctx) => {
		if (stopped || ctx.mode !== "tui") return;
		currentContext = ctx;
		tui?.requestRender();
	});
	pi.on("agent_end", (_event, ctx) => {
		refresh(ctx);
	});
	pi.on("session_shutdown", () => {
		stopped = true;
		clearInterval(timer);
		timer = undefined;
		for (const monitor of monitors) monitor.dispose();
		disposeFooter?.();
		currentContext = undefined;
		tui = undefined;
	});
}
