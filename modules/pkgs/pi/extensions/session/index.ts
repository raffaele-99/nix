import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import registerContextMessage from "./context-message.ts";
import registerSave from "./save.ts";

export default function (pi: ExtensionAPI): void {
	registerContextMessage(pi);
	registerSave(pi);
}
