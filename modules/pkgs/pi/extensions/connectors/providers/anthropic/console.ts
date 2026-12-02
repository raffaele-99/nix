import { createHash, randomBytes } from "node:crypto";
import { createServer, type Server } from "node:http";
import type { AddressInfo } from "node:net";
import type { Api, Model, OAuthAuth, OAuthCredential, Provider, ProviderAuthInteraction, StreamOptions, Usage } from "@earendil-works/pi-ai";
import type { ExtensionAPI, ExtensionContext, SessionEntry } from "@earendil-works/pi-coding-agent";
import type { ProviderConnector } from "../../core/connector.ts";
import { piAIRequire } from "../../core/pi-module-loader.ts";

const PROVIDER_ID = "anthropic-console";
const PROVIDER_NAME = "Anthropic Console";
// Official Anthropic CLI (ant) Console OAuth client.
const CLIENT_ID = "41077d10-94b8-4194-be48-d251e9eb21b4";
const AUTHORIZE_URL = "https://platform.claude.com/oauth/authorize";
const TOKEN_URL = "https://api.anthropic.com/v1/oauth/token";
const COPY_CODE_REDIRECT_URI = "https://platform.claude.com/oauth/code/callback?app=anthropic-cli";
const CALLBACK_HOST = process.env.PI_OAUTH_CALLBACK_HOST || "127.0.0.1";
const CALLBACK_PATH = "/callback";
const SCOPES = "user:profile user:inference user:developer";
const OAUTH_BETA = "oauth-2025-04-20";
const BROWSER_METHOD = "browser";
const COPY_CODE_METHOD = "copy_code";

interface ConsoleTokenResponse {
	access_token: string;
	refresh_token?: string;
	expires_in: number;
	scope?: string;
	organization?: { uuid?: string; name?: string };
	account?: { uuid?: string; email_address?: string };
	workspace?: { id?: string; name?: string };
}

function randomBase64Url(bytes: number): string {
	return randomBytes(bytes).toString("base64url");
}

function pkceChallenge(verifier: string): string {
	return createHash("sha256").update(verifier).digest("base64url");
}

function parseAuthorizationInput(input: string): { code?: string; state?: string } {
	const value = input.trim();
	if (!value) return {};

	try {
		const url = new URL(value);
		return {
			code: url.searchParams.get("code") ?? undefined,
			state: url.searchParams.get("state") ?? undefined,
		};
	} catch {
		// Not a URL.
	}

	if (value.includes("#")) {
		const [code, state] = value.split("#", 2);
		return { code, state };
	}

	if (value.includes("code=")) {
		const params = new URLSearchParams(value);
		return {
			code: params.get("code") ?? undefined,
			state: params.get("state") ?? undefined,
		};
	}

	return { code: value };
}

function buildAuthorizeUrl(redirectUri: string, challenge: string, state: string): string {
	const params = new URLSearchParams({
		client_id: CLIENT_ID,
		redirect_uri: redirectUri,
		response_type: "code",
		scope: SCOPES,
		state,
		code_challenge: challenge,
		code_challenge_method: "S256",
	});
	return `${AUTHORIZE_URL}?${params.toString()}`;
}

function toCredential(data: ConsoleTokenResponse, previous?: OAuthCredential): OAuthCredential {
	if (!data.access_token) throw new Error("Anthropic Console token response contained an empty access_token");
	const refresh = data.refresh_token || previous?.refresh || "";
	return {
		...(previous ?? {}),
		type: "oauth",
		access: data.access_token,
		refresh,
		expires: Date.now() + data.expires_in * 1000 - 5 * 60 * 1000,
		...(data.scope ? { scope: data.scope } : {}),
		...(data.organization?.uuid ? { organizationId: data.organization.uuid, organizationName: data.organization.name } : {}),
		...(data.workspace?.id ? { workspaceId: data.workspace.id, workspaceName: data.workspace.name } : {}),
		...(data.account?.email_address ? { accountEmail: data.account.email_address } : {}),
	};
}

async function exchangeAuthorizationCode(
	code: string,
	state: string,
	verifier: string,
	redirectUri: string,
	signal: AbortSignal,
): Promise<OAuthCredential> {
	// The Console authorization_code grant expects form encoding and no anthropic-beta header.
	const body = new URLSearchParams({
		grant_type: "authorization_code",
		code,
		code_verifier: verifier,
		client_id: CLIENT_ID,
		redirect_uri: redirectUri,
		state,
	});
	const response = await fetch(TOKEN_URL, {
		method: "POST",
		headers: {
			"Content-Type": "application/x-www-form-urlencoded",
			Accept: "application/json",
		},
		body: body.toString(),
		signal: AbortSignal.any([signal, AbortSignal.timeout(30_000)]),
	});
	const text = await response.text();
	if (!response.ok) {
		throw new Error(`Anthropic Console token exchange failed (HTTP ${response.status}): ${text}`);
	}
	return toCredential(JSON.parse(text) as ConsoleTokenResponse);
}

async function refreshConsoleToken(credential: OAuthCredential, signal: AbortSignal): Promise<OAuthCredential> {
	// The refresh_token grant requires JSON with the oauth-2025-04-20 beta header.
	const response = await fetch(TOKEN_URL, {
		method: "POST",
		headers: {
			"Content-Type": "application/json",
			Accept: "application/json",
			"anthropic-beta": OAUTH_BETA,
		},
		body: JSON.stringify({
			grant_type: "refresh_token",
			refresh_token: credential.refresh,
			client_id: CLIENT_ID,
		}),
		signal: AbortSignal.any([signal, AbortSignal.timeout(30_000)]),
	});
	const text = await response.text();
	if (!response.ok) {
		throw new Error(`Anthropic Console token refresh failed (HTTP ${response.status}): ${text}`);
	}
	return toCredential(JSON.parse(text) as ConsoleTokenResponse, credential);
}

interface CallbackServer {
	redirectUri: string;
	wait: Promise<string>;
	close(): void;
}

function callbackHtml(heading: string, body: string): string {
	return `<!doctype html><html><body style="font-family:system-ui;text-align:center;padding:4em"><h2>${heading}</h2><p>${body}</p></body></html>`;
}

function startCallbackServer(expectedState: string, signal: AbortSignal): Promise<CallbackServer> {
	return new Promise((resolveServer, rejectServer) => {
		let settleCode!: (code: string) => void;
		let failCode!: (error: Error) => void;
		let settled = false;
		const wait = new Promise<string>((resolve, reject) => {
			settleCode = (code) => {
				if (settled) return;
				settled = true;
				resolve(code);
			};
			failCode = (error) => {
				if (settled) return;
				settled = true;
				reject(error);
			};
		});
		// Prevent unhandled rejection if caller finishes via manual input before server closes.
		wait.catch(() => {});

		const server: Server = createServer((req, res) => {
			const url = new URL(req.url ?? "/", "http://localhost");
			if (url.pathname !== CALLBACK_PATH) {
				res.writeHead(404).end("Not found");
				return;
			}
			const oauthError = url.searchParams.get("error");
			if (oauthError) {
				const description = url.searchParams.get("error_description") ?? "";
				res.writeHead(400, { "Content-Type": "text/html; charset=utf-8" });
				res.end(callbackHtml("Authorization failed", "You can close this window and check your terminal."));
				failCode(new Error(`Authorization denied: ${oauthError}${description ? `: ${description}` : ""}`));
				return;
			}
			if (url.searchParams.get("state") !== expectedState) {
				res.writeHead(400, { "Content-Type": "text/html; charset=utf-8" });
				res.end(callbackHtml("State mismatch", "The callback state did not match. Please try logging in again."));
				failCode(new Error("OAuth state mismatch"));
				return;
			}
			const code = url.searchParams.get("code");
			if (!code) {
				res.writeHead(400, { "Content-Type": "text/html; charset=utf-8" });
				res.end(callbackHtml("Missing code", "No authorization code was returned."));
				failCode(new Error("Missing authorization code"));
				return;
			}
			res.writeHead(200, { "Content-Type": "text/html; charset=utf-8" });
			res.end(callbackHtml("Authorized", "You can close this window and return to Pi."));
			settleCode(code);
		});

		const onAbort = () => {
			server.close();
			failCode(new Error("Login cancelled"));
		};
		signal.addEventListener("abort", onAbort, { once: true });

		server.once("error", (error) => {
			signal.removeEventListener("abort", onAbort);
			rejectServer(error);
		});
		server.listen(0, CALLBACK_HOST, () => {
			const { port } = server.address() as AddressInfo;
			resolveServer({
				redirectUri: `http://localhost:${port}${CALLBACK_PATH}`,
				wait,
				close() {
					signal.removeEventListener("abort", onAbort);
					server.close();
				},
			});
		});
	});
}

async function loginBrowser(interaction: ProviderAuthInteraction): Promise<OAuthCredential> {
	const verifier = randomBase64Url(64);
	const challenge = pkceChallenge(verifier);
	const state = randomBase64Url(32);

	const callback = await startCallbackServer(state, interaction.signal).catch(() => undefined);
	if (!callback) return loginCopyCode(interaction);

	try {
		interaction.notify({
			type: "auth_url",
			url: buildAuthorizeUrl(callback.redirectUri, challenge, state),
			instructions:
				"Sign in to Anthropic Console and pick your organization/workspace. If the browser is on another machine, paste the final redirect URL here.",
		});

		const promptAbort = new AbortController();
		const onCancel = () => promptAbort.abort();
		interaction.signal.addEventListener("abort", onCancel, { once: true });

		type Outcome = { kind: "callback"; code: string } | { kind: "manual"; input: string };
		const callbackOutcome: Promise<Outcome> = callback.wait.then((code) => ({ kind: "callback", code }));
		const manualOutcome: Promise<Outcome> = interaction
			.prompt({
				type: "manual_code",
				message: "Complete login in your browser, or paste the authorization code / redirect URL here:",
				placeholder: callback.redirectUri,
				signal: promptAbort.signal,
			})
			.then((input) => ({ kind: "manual", input }));
		// Avoid unhandled rejections on whichever branch loses the race.
		callbackOutcome.catch(() => {});
		manualOutcome.catch(() => {});

		let outcome: Outcome;
		try {
			outcome = await Promise.race([callbackOutcome, manualOutcome]);
		} finally {
			promptAbort.abort();
			interaction.signal.removeEventListener("abort", onCancel);
		}

		let code: string | undefined;
		let returnedState = state;
		if (outcome.kind === "callback") {
			code = outcome.code;
		} else {
			const parsed = parseAuthorizationInput(outcome.input);
			if (parsed.state && parsed.state !== state) throw new Error("OAuth state mismatch");
			code = parsed.code;
			returnedState = parsed.state ?? state;
		}
		if (!code) throw new Error("Missing authorization code");

		interaction.notify({ type: "progress", message: "Exchanging authorization code for tokens..." });
		return await exchangeAuthorizationCode(code, returnedState, verifier, callback.redirectUri, interaction.signal);
	} finally {
		callback.close();
	}
}

async function loginCopyCode(interaction: ProviderAuthInteraction): Promise<OAuthCredential> {
	const verifier = randomBase64Url(64);
	const challenge = pkceChallenge(verifier);
	const state = randomBase64Url(32);

	interaction.notify({
		type: "auth_url",
		url: buildAuthorizeUrl(COPY_CODE_REDIRECT_URI, challenge, state),
		instructions:
			"Sign in to Anthropic Console, pick your organization/workspace, then copy the code shown and paste it here.",
	});

	const input = await interaction.prompt({
		type: "manual_code",
		message: "Paste the code Anthropic Console shows after you sign in:",
		placeholder: "code#state",
		signal: interaction.signal,
	});
	const parsed = parseAuthorizationInput(input);
	if (parsed.state && parsed.state !== state) throw new Error("OAuth state mismatch");
	if (!parsed.code) throw new Error("Missing authorization code");

	interaction.notify({ type: "progress", message: "Exchanging authorization code for tokens..." });
	return await exchangeAuthorizationCode(
		parsed.code,
		parsed.state ?? state,
		verifier,
		COPY_CODE_REDIRECT_URI,
		interaction.signal,
	);
}

const anthropicConsoleOAuth: OAuthAuth = {
	name: PROVIDER_NAME,
	isSubscription: false,

	async login(interaction) {
		const method = await interaction.prompt({
			type: "select",
			message: "Select Anthropic Console login method:",
			options: [
				{ id: BROWSER_METHOD, label: "Browser login (default)" },
				{ id: COPY_CODE_METHOD, label: "Copy code login (headless)" },
			],
		});
		if (method === COPY_CODE_METHOD) return loginCopyCode(interaction);
		if (method !== BROWSER_METHOD) throw new Error(`Unknown login method: ${method}`);
		return loginBrowser(interaction);
	},

	refresh: (credential, signal) => refreshConsoleToken(credential, signal),

	// Header-owned Bearer auth avoids pi-ai's Claude Code subscription spoofing
	// (system prompt injection / tool name remapping) while onPayload below adds
	// oauth-2025-04-20 without clobbering pi-ai's auto-computed betas.
	async toAuth(credential) {
		return {
			headers: {
				Authorization: `Bearer ${credential.access}`,
			},
		};
	},
};

function withOAuthBeta<TOptions extends StreamOptions | undefined>(options: TOptions): TOptions {
	const existing = options?.onPayload;
	return {
		...options,
		onPayload: async (payload: unknown, model: Model<Api>) => {
			const next = (await existing?.(payload, model)) ?? payload;
			if (!next || typeof next !== "object") return next;
			const record = next as Record<string, unknown>;
			const betas = Array.isArray(record.betas) ? [...record.betas] : [];
			if (!betas.includes(OAUTH_BETA)) betas.push(OAUTH_BETA);
			return { ...record, betas };
		},
	} as TOptions;
}

const { anthropicProvider } = piAIRequire("providers/anthropic") as typeof import("@earendil-works/pi-ai/providers/anthropic");

export function anthropicConsoleProvider(): Provider<"anthropic-messages"> {
	const base = anthropicProvider();
	const allModels = (base.getAllModels?.() ?? base.getModels()).map((model) => ({
		...model,
		provider: PROVIDER_ID,
	}));
	const chatModels = base.getModels().map((model) => ({
		...model,
		provider: PROVIDER_ID,
	}));

	return {
		...base,
		id: PROVIDER_ID,
		name: PROVIDER_NAME,
		auth: { oauth: anthropicConsoleOAuth },
		getModels: () => chatModels,
		getAllModels: () => allModels,
		stream: (model, context, options) => base.stream(model, context, withOAuthBeta(options)),
		streamSimple: (model, context, options) => base.streamSimple(model, context, withOAuthBeta(options)),
	};
}

type Session = ExtensionContext["sessionManager"];

interface Tally {
	sessionId: string;
	leafId: string | null;
	scanned: number;
	provider?: string;
	total: number;
}
const tallies = new WeakMap<Session, Tally>();

function addCost(tally: Tally, usage: Usage | undefined): void {
	const cost = usage?.cost.total;
	if (cost !== undefined && Number.isFinite(cost) && cost >= 0) tally.total += cost;
}

function scanEntry(tally: Tally, entry: SessionEntry): void {
	if (entry.type === "model_change") tally.provider = entry.provider;
	else if (entry.type === "message" && entry.message.role === "assistant") {
		tally.provider = entry.message.provider;
		if (entry.message.provider === PROVIDER_ID) addCost(tally, entry.message.usage);
	} else if (entry.type === "usage") {
		if (entry.provider === PROVIDER_ID) addCost(tally, entry.usage);
	} else if (entry.type === "compaction" || entry.type === "branch_summary") {
		if (tally.provider === PROVIDER_ID) addCost(tally, entry.usage);
	}
}

function tallyFor(session: Session): Tally {
	const sessionId = session.getSessionId();
	const leafId = session.getLeafId();
	let tally = tallies.get(session);
	if (tally?.sessionId === sessionId && tally.leafId === leafId) return tally;
	const entries = session.getEntries();
	if (!tally || tally.sessionId !== sessionId || entries.length < tally.scanned) {
		tally = { sessionId, leafId, scanned: 0, total: 0 };
		tallies.set(session, tally);
	}
	for (let i = tally.scanned; i < entries.length; i++) scanEntry(tally, entries[i]);
	tally.scanned = entries.length;
	tally.leafId = leafId;
	return tally;
}

export function consoleThreadCostStatus(session: Session): string[] {
	const { total } = tallyFor(session);
	if (total <= 0) return [];
	const amount = total < 0.0005 ? "<$0.001" : `$${total.toFixed(total >= 1 ? 2 : 3)}`;
	return [`${amount} thread`];
}

export const anthropicConsoleConnector: ProviderConnector = {
	id: PROVIDER_ID,
	label: PROVIDER_NAME,
	providers: [PROVIDER_ID],
	threadStatus: consoleThreadCostStatus,
	register(pi: ExtensionAPI) {
		pi.registerProvider(anthropicConsoleProvider());
	},
};
