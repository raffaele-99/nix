# extensions/ 

These are my Pi extensions. Each top-level directory offers a standalone feature.

- **connectors/**: abstract model for registering "providers". allows cleaner implementation for provider-specific features
  - e.g. openAI compaction, "fast" mode, better model picker for openrouter, etc
- **threads/**: support for "threads" to enable other common harness features like subagents, side threads, and goals
  - while goals dont necessarily require a thread feature, having it integrated with threads allows subagents and side threads to inherit various goal tools which saves the main thread from having to pass it on
- **session/**: stuff that gives more control over the current session context (`context-message`, `/save`)
- **ui/**: makes my pi look a lot less busy by default. This stuff is very hacky though.
- **web/**: tools to give the agent basic web access.

Some of them register things from others to enable more functionality, but it's fully optional. For example, the `threads` extension gains some additional QoL features if you're also using `connectors`. 

## Design Patterns

### 1. Standalone extensions, no cross-dir imports
- `default.nix` loads every top-level `<dir>/index.ts` that has `export default` via `-e <dir>/index.ts`.
- Each top-level dir must work on its own (`pi -e <dir>` or dropped into `~/.pi/agent/extensions/`).
- Never import files across top-level extension dirs. Pi loads each `-e` extension in its own `jiti` module cache anyway, so module-level state is not shared across extensions.
- Keep extension roots clean: only `index.ts` at the root, with implementation grouped into subdirs by responsibility.

### 2. Optional cross-extension bridges (`pi.events`)
When two top-level extensions can enhance each other, connect them over `pi.events` — never via cross-dir imports or `globalThis`.

- **Publish (top-level `index.ts` only)**: expose one capability object representing the extension. Reply synchronously on `<name>:discover` (`if (typeof reply === "function") reply(api)`) and emit `<name>:ready` with `api` on init. Doing both makes load order irrelevant.
- **Consume (`core/<name>-bridge.ts`)**: memoize one listener per `pi.events` in a `WeakMap` (`discover<Name>(pi)` + `get<Name>(pi)`). Call `discover<Name>(pi)` eagerly in the consuming extension's `index.ts` so `<name>:ready` isn't missed if the other extension loads later. Declare the minimal interface types locally in the bridge module.
- **Guard at the call site, don't prop-drill**: any child module that uses optional hooks calls `get<Name>(pi)` directly and checks `if (ext)` / `ext?.…`. Don't thread bridge objects down through constructors or option bags — it should be obvious right where a hook is used that it comes from another extension.

Current bridges:
- `connectors` (`connectors:discover` / `connectors:ready`) → `threads/core/connectors-bridge.ts`
- `threads` (`threads:discover` / `threads:ready`) → `connectors/core/threads-bridge.ts`

### 3. Provider-specific logic lives under `connectors/providers/<provider>/`
- Auth flows, usage polling, compaction, transport overrides, and wire-level quirks (e.g. OpenAI's `allowed_tools` gating in `providers/openai/tool-restrictions.ts`) stay inside their provider subdir.
- Expose them through provider-agnostic methods on `ProviderConnector` / `ProviderRegistry` (`readUsage`, `resolveServiceTier`, `restrictTools`, `threadStatus`, `registerSession`). Other extensions call the generic capability through the bridge rather than branching on provider IDs.

### 4. Child-session boundaries (`threads`)
- Workers (`threads/agents/`) and side threads (`threads/btw/`) reload standalone tool extensions (like `web/`), but exclude main-thread UI/command extensions (`threads` itself, plus `connectors.extensionPaths` when `connectors` is loaded).
- Path exclusion (`threads/core/child-session.ts`) matches both `<dir>` and `<dir>/index.ts` against `extension.path`, `extension.resolvedPath`, and `tool.sourceInfo.path`, so it works whether Pi was given `-e <dir>` or `-e <dir>/index.ts`.
- Child sessions get session-local provider hooks (e.g. compaction) via `connectors.sessionExtensions(...)` rather than reloading `connectors/index.ts`.
