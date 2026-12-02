import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import registerWebFetch from "./web-fetch.ts";
import registerWebSearch from "./web-search.ts";

export default function (pi: ExtensionAPI): void {
	registerWebFetch(pi);
	registerWebSearch(pi);
}
