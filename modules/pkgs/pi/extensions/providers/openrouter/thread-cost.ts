import type { Usage } from "@earendil-works/pi-ai";
import type { ExtensionContext, SessionEntry } from "@earendil-works/pi-coding-agent";

type Manager = ExtensionContext["sessionManager"];

const PROVIDER = "openrouter";
const GENERATION_URL = "https://openrouter.ai/api/v1/generation";
const GENERATION_ID = /^gen-[0-9A-Za-z-]+$/;
const MAX_LOOKUPS = 5;
const RETRY_DELAY_MS = 3_000;
// Stats for a billed generation appear within seconds; one still missing after this was never billed.
const NOT_BILLED_AFTER_MS = 2 * 60_000;

// What OpenRouter actually billed for generations whose stream ended before it reported cost.
const billed = new Map<string, number>();
const missingSince = new Map<string, number>();

// Entries are append-only, so each session is scanned once and then only from where it left off.
interface Tally {
	sessionId: string;
	leafId: string | null;
	scanned: number;
	/** A fork copies its parent's entries with their original timestamps; those are the parent's spend. */
	forkedAt?: number;
	/** Provider in effect, for compactions and branch summaries, which run on the current model. */
	provider?: string;
	confirmed: number;
	/** Catalog estimates that can't be checked against OpenRouter. */
	estimated: number;
	/** Generation id -> catalog estimate, until OpenRouter says what it billed. */
	unconfirmed: Map<string, number>;
}
const tallies = new WeakMap<Manager, Tally>();

function add(tally: Tally, usage: Usage | undefined, generationId?: string): void {
	const cost = usage?.cost.total;
	if (cost === undefined || !Number.isFinite(cost) || cost < 0) return;
	if (usage!.cost.totalFromProvider) tally.confirmed += cost;
	else if (generationId && GENERATION_ID.test(generationId)) tally.unconfirmed.set(generationId, cost);
	else tally.estimated += cost;
}

function scan(tally: Tally, entry: SessionEntry): void {
	if (entry.type === "model_change") {
		tally.provider = entry.provider;
		return;
	}
	if (entry.type === "message" && entry.message.role === "assistant") tally.provider = entry.message.provider;
	if (tally.forkedAt !== undefined && !(Date.parse(entry.timestamp) >= tally.forkedAt)) return;
	if (entry.type === "message" && entry.message.role === "assistant") {
		if (entry.message.provider === PROVIDER) add(tally, entry.message.usage, entry.message.responseId);
	} else if (entry.type === "usage") {
		// Cache warming pings the model between turns; OpenRouter bills those too.
		if (entry.provider === PROVIDER) add(tally, entry.usage);
	} else if (entry.type === "compaction" || entry.type === "branch_summary") {
		if (tally.provider === PROVIDER) add(tally, entry.usage);
	}
	// Tool results don't say who billed their usage. Here only the subagent tools set it,
	// and that is other threads' spend rolled up across providers.
}

function tallyFor(manager: Manager): Tally {
	const sessionId = manager.getSessionId();
	const leafId = manager.getLeafId();
	let tally = tallies.get(manager);
	if (tally?.sessionId === sessionId && tally.leafId === leafId) return tally;
	const entries = manager.getEntries();
	if (!tally || tally.sessionId !== sessionId || entries.length < tally.scanned) {
		const header = manager.getHeader();
		const forkedAt = header?.parentSession ? Date.parse(header.timestamp) : NaN;
		tally = {
			sessionId, leafId, scanned: 0, confirmed: 0, estimated: 0, unconfirmed: new Map(),
			...(Number.isFinite(forkedAt) ? { forkedAt } : {}),
		};
		tallies.set(manager, tally);
	}
	for (let i = tally.scanned; i < entries.length; i++) scan(tally, entries[i]);
	tally.scanned = entries.length;
	tally.leafId = leafId;
	return tally;
}

/**
 * What the thread's own OpenRouter requests have cost, across every branch of the session,
 * e.g. `$0.840 thread`, or `~$0.940 thread` while part of it is still a catalog estimate.
 * Cheap enough for every footer render: the session is only re-read when it changes.
 */
export function threadCostStatus(manager: Manager): string[] {
	const tally = tallyFor(manager);
	let total = tally.confirmed + tally.estimated;
	let estimated = tally.estimated > 0;
	for (const [id, estimate] of tally.unconfirmed) {
		const actual = billed.get(id);
		total += actual ?? estimate;
		if (actual === undefined) estimated = true;
	}
	if (total <= 0 && !estimated) return [];
	const amount = total > 0 && total < 0.0005 ? "<$0.001" : `$${total.toFixed(total >= 1 ? 2 : 3)}`;
	return [`${estimated ? "~" : ""}${amount} thread`];
}

function isCost(value: unknown): value is number {
	return typeof value === "number" && Number.isFinite(value) && value >= 0;
}

interface GenerationResponse {
	data?: { total_cost?: number | null; is_byok?: boolean; upstream_inference_cost?: number | null } | null;
}

// Same rule as pi-ai's streamed accounting: BYOK adds the upstream provider's charge to OpenRouter's fee.
function generationCost(body: GenerationResponse | undefined): number | undefined {
	const data = body?.data;
	if (!isCost(data?.total_cost)) return undefined;
	if (data.is_byok !== true) return data.total_cost;
	return isCost(data.upstream_inference_cost) ? data.total_cost + data.upstream_inference_cost : undefined;
}

/** Returns the ids OpenRouter has no stats for yet. Network and server errors are retried on a later refresh. */
async function lookup(ids: readonly string[], apiKey: string): Promise<string[]> {
	const missing: string[] = [];
	for (const id of ids) {
		const response = await fetch(`${GENERATION_URL}?id=${encodeURIComponent(id)}`, {
			headers: { authorization: `Bearer ${apiKey}`, accept: "application/json", "user-agent": "pi-usage-footer/1" },
			signal: AbortSignal.timeout(15_000),
		}).catch(() => undefined);
		if (response?.status === 404) {
			const since = missingSince.get(id) ?? Date.now();
			missingSince.set(id, since);
			if (Date.now() - since >= NOT_BILLED_AFTER_MS) billed.set(id, 0);
			else missing.push(id);
			continue;
		}
		if (!response?.ok) continue;
		const cost = generationCost(await response.json().catch(() => undefined) as GenerationResponse | undefined);
		if (cost === undefined) continue;
		billed.set(id, cost);
		missingSince.delete(id);
	}
	return missing;
}

/**
 * A stream that is aborted or fails before its final chunk never reports what OpenRouter billed,
 * though the prompt was still processed. Ask OpenRouter for those generations instead of trusting
 * the catalog estimate, which is zero when no usage arrived at all.
 */
export async function reconcileThreadCost(manager: Manager, apiKey: string): Promise<void> {
	const pending = [...tallyFor(manager).unconfirmed.keys()].filter((id) => !billed.has(id)).slice(0, MAX_LOOKUPS);
	if (!pending.length) return;
	const missing = await lookup(pending, apiKey);
	if (!missing.length) return;
	await new Promise((resolve) => setTimeout(resolve, RETRY_DELAY_MS));
	await lookup(missing, apiKey);
}
