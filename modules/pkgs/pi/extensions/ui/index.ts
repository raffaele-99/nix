import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import registerBashCollapse from "./bash-collapse.ts";
import registerCompactTools from "./compact-tools.ts";
import registerGradientTools from "./gradient-tools.ts";

export default function (pi: ExtensionAPI): void {
	registerBashCollapse(pi);
	registerCompactTools(pi);
	registerGradientTools(pi);
}
