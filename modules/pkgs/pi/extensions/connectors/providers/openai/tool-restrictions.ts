import type { Api, Model } from "@earendil-works/pi-ai";

type WireItem = Record<string, any>;
const nameOf = (tool: WireItem): string | undefined => tool.name ?? tool.function?.name ?? tool.custom?.name;

// Only OpenAI's own API implements allowed_tools. OpenRouter's upstreams reject it, and
// OpenRouter's Responses API emulates it by dropping tools, which invalidates the prompt
// cache. Elsewhere, callers keep tool declarations intact and guard execution directly.
export function supportsOpenAIAllowedTools(model: Model<Api> | undefined): model is Model<Api> {
	return model?.provider === "openai" && (model.api === "openai-responses" || model.api === "openai-completions");
}

// https://developers.openai.com/api/docs/guides/function-calling#tool-choice
// Keep declarations and conversation history unchanged; constrain the next response.
export function restrictOpenAITools(payload: unknown, model: Model<Api>, disallowedTools: ReadonlySet<string>): unknown {
	if (!supportsOpenAIAllowedTools(model) || !payload || typeof payload !== "object") return payload;
	const body = payload as WireItem;
	const choice = body.tool_choice;
	if (choice === "none") return body;
	const allowed = (tool: WireItem) => !disallowedTools.has(nameOf(tool) ?? "");
	if (choice && typeof choice === "object" && choice.type !== "allowed_tools") {
		return allowed(choice) ? body : { ...body, tool_choice: "none" };
	}
	const chat = model.api === "openai-completions";
	const previous = choice?.type === "allowed_tools" ? (chat ? choice.allowed_tools : choice) : undefined;
	// Native Responses builders can declare tools in input, including tool-search results.
	const declarations: WireItem[] = [...(body.tools ?? []), ...(chat || !Array.isArray(body.input) ? [] :
		body.input.flatMap((item: WireItem) => ["additional_tools", "tool_search_output"].includes(item.type) ? item.tools ?? [] : []))];
	if (!previous && declarations.every(allowed)) return body;
	const references = previous?.tools ?? declarations.map((tool) => {
		const name = nameOf(tool);
		if (tool.type === "function" || tool.type === "custom") return chat
			? { type: tool.type, [tool.type]: { name } } : { type: tool.type, name };
		if (tool.type === "mcp") return { type: "mcp", server_label: tool.server_label };
		return { type: tool.type };
	});
	const tools = [...new Map(references.filter(allowed).map((tool: WireItem) => [JSON.stringify(tool), tool])).values()];
	const mode = previous?.mode ?? (choice === "required" ? "required" : "auto");
	// Chat Completions nests the configuration; Responses places it beside `type`.
	return { ...body, tool_choice: tools.length === 0 ? "none" : chat
		? { type: "allowed_tools", allowed_tools: { mode, tools } }
		: { type: "allowed_tools", mode, tools } };
}
