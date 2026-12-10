import { homedir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { createInterface as createPrompt } from "node:readline/promises";
import { Writable } from "node:stream";
import { anthropicConsoleProvider } from "./anthropic-console.mjs";

const write = process.stdout.write.bind(process.stdout);
for (const level of ["log", "info", "warn", "debug"]) console[level] = console.error;

const OPENROUTER_API = "https://openrouter.ai/api/v1";
const HTTP_TIMEOUT_MS = 20_000;
const PERCENTILE = /^p\d+$/;

const price = (value) => {
	const n = Number(value ?? 0);
	return Number.isFinite(n) ? n * 1e6 : 0;
};

const DAYBREAK_PROGRAMS = new Set(["blue", "red"]);
const DAYBREAK_MODELS = [
	["openai-codex", "openai-codex-responses"],
	["openai", "openai-responses"],
];
const DAYBREAK_HINT = "If this account is not enrolled in Daybreak, run /daybreak off.";

const supportsDaybreak = (model) =>
	DAYBREAK_MODELS.some(([provider, api]) => model.provider === provider && model.api === api);

const PARTIAL_INTERVAL_MS = 16;
const SESSION_IDLE_MS = 30 * 60 * 1000;
const SESSION_SWEEP_MS = 60 * 1000;

const send = (msg) => write(`${JSON.stringify(msg)}\n`);
const message = (e) => (e instanceof Error ? e.message : String(e));

// Login runs in the foreground, never over the agent's JSON protocol.
async function login(runtime, provider) {
	if (!process.stdin.isTTY || !process.stderr.isTTY) throw new Error("Login requires an interactive terminal.");
	const cancel = new AbortController();
	let hidden = false;
	const output = new Writable({ write(chunk, _, done) {
		if (hidden) done(); else process.stderr.write(chunk, done);
	} });
	const terminal = createPrompt({ input: process.stdin, output, terminal: true, historySize: 0 });
	const abort = () => cancel.abort();
	terminal.on("SIGINT", abort);
	terminal.on("close", abort);
	try {
		await runtime.login(provider, "oauth", {
			signal: cancel.signal,
			notify(event) {
				if (event.type === "auth_url") console.error(`${event.instructions}\n${event.url}`);
				else if (event.message) console.error(event.message);
			},
			async prompt(p) {
				const signal = p.signal ? AbortSignal.any([cancel.signal, p.signal]) : cancel.signal;
				console.error(p.message);
				if (p.type === "select") {
					for (const [i, option] of p.options.entries()) console.error(`  ${i + 1}. ${option.label}`);
					for (;;) {
						const answer = (await terminal.question("Choice [1]: ", { signal })).trim();
						const option = p.options[Number(answer || "1") - 1];
						if (option) return option.id;
					}
				}
				hidden = true;
				try { return await terminal.question("", { signal }); }
				finally { hidden = false; console.error(); }
			},
		});
		console.error("Logged in to Anthropic Console. Restart any running rai workspace to refresh its model list.");
	} finally {
		terminal.close();
	}
}

const loggingIn = process.argv[2] === "login";
let runtime;
let ModelRuntime;
let cleanupSessionResources;
let getSupportedThinkingLevels;

try {
	({ ModelRuntime } = await import("@earendil-works/pi-coding-agent"));
	({ cleanupSessionResources, getSupportedThinkingLevels } = await import("@earendil-works/pi-ai"));

	const dir = join(homedir(), ".pi", "agent");
	runtime = await ModelRuntime.create({
		authPath: join(dir, "auth.json"),
		modelsPath: join(dir, "models.json"),
		modelsStorePath: join(dir, "models-store.json"),
	});
	const provider = anthropicConsoleProvider();
	runtime.registerNativeProvider(provider);
	if (loggingIn) {
		if (process.argv[3] !== provider.id) throw new Error("Unknown login provider.");
		await login(runtime, provider.id);
		process.exit(0);
	}
	const error = runtime.getError();
	if (error) console.error(`pi models: ${error}`);

	const models = (await runtime.getAvailable()).map((m) => ({
		provider: m.provider,
		api: m.api,
		model: m.id,
		context_window: m.contextWindow,
		thinking_levels: getSupportedThinkingLevels(m),
	}));
	send({ type: "ready", models });
} catch (e) {
	if (loggingIn) console.error(`Login failed: ${message(e).replace(/(HTTP \d+\)):.*$/s, "$1")}`);
	else send({ type: "fatal", error: message(e) });
	process.exit(1);
}

const controllers = new Map();
const sessions = new Map();

function useSession(id, delta) {
	if (!id) return;
	const session = sessions.get(id) ?? { active: 0, last: 0 };
	session.active += delta;
	session.last = Date.now();
	sessions.set(id, session);
}

setInterval(() => {
	const now = Date.now();
	for (const [id, session] of sessions) {
		if (session.active === 0 && now - session.last > SESSION_IDLE_MS) {
			cleanupSessionResources(id);
			sessions.delete(id);
		}
	}
}, SESSION_SWEEP_MS).unref();

function findModel(key) {
	const slash = key.indexOf("/");
	if (slash <= 0) return undefined;
	return runtime.getModel(key.slice(0, slash), key.slice(slash + 1));
}

async function authHeaders() {
	try {
		const auth = await runtime.getAuth("openrouter");
		const key = auth?.auth?.apiKey;
		if (key) return { Authorization: `Bearer ${key}` };
	} catch (e) {
		console.error(`openrouter auth: ${message(e)}`);
	}
	return {};
}

async function getJson(path) {
	const response = await fetch(`${OPENROUTER_API}${path}`, {
		headers: await authHeaders(),
		signal: AbortSignal.timeout(HTTP_TIMEOUT_MS),
	});
	if (!response.ok) throw new Error(`${path} returned ${response.status}`);
	return response.json();
}

let zdrList;

function zdrEndpoints() {
	zdrList ??= getJson("/endpoints/zdr")
		.then((body) => {
			if (!Array.isArray(body?.data)) throw new Error("unexpected ZDR endpoint list shape");
			return body.data;
		})
		.catch((e) => {
			zdrList = undefined;
			throw e;
		});
	return zdrList;
}

async function listEndpoints({ id, model: key }) {
	try {
		const model = findModel(key);
		if (!model) throw new Error(`Unknown model '${key}'`);
		const path = model.id.split("/").map(encodeURIComponent).join("/");
		const endpoints = (await getJson(`/models/${path}/endpoints`))?.data?.endpoints;
		if (!Array.isArray(endpoints)) throw new Error("unexpected endpoint list shape");

		let zdr;
		try {
			const list = await zdrEndpoints();
			const canonical = endpoints.find((e) => typeof e.model_id === "string")?.model_id;
			zdr = new Set(
				list
					.filter((e) => !canonical || e.model_id === canonical)
					.map((e) => String(e.tag)),
			);
		} catch {
			zdr = undefined;
		}

		const rows = [];
		for (const endpoint of endpoints) {
			const params = Array.isArray(endpoint.supported_parameters) ? endpoint.supported_parameters : [];
			const tag = typeof endpoint.tag === "string" ? endpoint.tag : "";
			if (!params.includes("tools") || !tag) continue;
			const pricing = endpoint.pricing ?? {};
			const throughput = Object.entries(endpoint.throughput_last_30m ?? {})
				.filter(([level]) => PERCENTILE.test(level))
				.map(([level, value]) => {
					const tps = Number(value);
					return { level, tps: Number.isFinite(tps) && tps > 0 ? tps : null };
				})
				.sort((a, b) => Number(a.level.slice(1)) - Number(b.level.slice(1)));
			rows.push({
				tag,
				provider: typeof endpoint.provider_name === "string" ? endpoint.provider_name : tag,
				quant: String(endpoint.quantization ?? "unknown").toLowerCase(),
				zdr: zdr ? zdr.has(tag) : null,
				context: typeof endpoint.context_length === "number" ? endpoint.context_length : null,
				prompt: price(pricing.prompt),
				completion: price(pricing.completion),
				cache_read: price(pricing.input_cache_read),
				throughput,
			});
		}
		send({ type: "endpoints", id, rows });
	} catch (e) {
		send({ type: "failed", id, error: message(e) });
	}
}

async function stream({ id, model: key, context, reasoning, sessionId, pin, daybreak }) {
	const model = findModel(key);
	if (!model) {
		send({ type: "failed", id, error: `Unknown model '${key}'` });
		return;
	}
	if (daybreak != null && !(DAYBREAK_PROGRAMS.has(daybreak) && supportsDaybreak(model))) {
		send({ type: "failed", id, error: `Daybreak '${daybreak}' is not available for '${key}'` });
		return;
	}

	const controller = new AbortController();
	controllers.set(id, controller);
	useSession(sessionId, 1);

	let latest;
	let timer;
	const flush = () => {
		timer = undefined;
		if (latest) send({ type: "partial", id, message: latest });
		latest = undefined;
	};

	const options = {
		reasoning: reasoning === "off" ? undefined : reasoning,
		sessionId,
		signal: controller.signal,
	};
	if (model.provider === "openrouter") {
		options.headers = { "x-openrouter-metadata": "enabled" };
	}
	const routed = pin && model.api === "openai-completions";
	if (routed || daybreak) {
		options.onPayload = (payload) => {
			if (payload && typeof payload === "object") {
				if (routed) payload.provider = { only: [pin], allow_fallbacks: false };
				if (daybreak) payload.access_programs = { cyber: `daybreak_${daybreak}` };
			}
			return payload;
		};
	}
	const withHint = (error) => (daybreak ? `${error} ${DAYBREAK_HINT}` : error);

	try {
		const events = runtime.streamSimple(model, context, options);
		for await (const event of events) {
			if (event.partial) {
				latest = event.partial;
				timer ??= setTimeout(flush, PARTIAL_INTERVAL_MS);
			}
		}
		clearTimeout(timer);
		const result = await events.result();
		if (daybreak && result.stopReason === "error") {
			result.errorMessage = withHint(result.errorMessage ?? "Request failed.");
		}
		send({ type: "done", id, message: { ...result, thinkingLevel: reasoning, ...(daybreak && { daybreak }) } });
	} catch (e) {
		clearTimeout(timer);
		send({ type: "failed", id, error: withHint(message(e)) });
	} finally {
		controllers.delete(id);
		useSession(sessionId, -1);
	}
}

const input = createInterface({ input: process.stdin, crlfDelay: Infinity });
input.on("line", (line) => {
	if (!line.trim()) return;
	let msg;
	try {
		msg = JSON.parse(line);
	} catch (e) {
		console.error(`pi bridge: invalid request: ${message(e)}`);
		return;
	}
	switch (msg.type) {
		case "stream":
			void stream(msg);
			break;
		case "abort":
			controllers.get(msg.id)?.abort();
			break;
		case "endpoints":
			void listEndpoints(msg);
			break;
		default:
			console.error(`pi bridge: unknown request type ${msg.type}`);
	}
});
input.on("close", () => process.exit(0));
