# Configuration

## Anthropic Console

Run `rai login anthropic-console` on the host and choose browser or copy-code login. `rai` uses the same `anthropic-console` credential in `~/.pi/agent/auth.json` as Pi: if you already signed in there, you don't need to log in again. This is separate from the `anthropic` subscription provider.

After login, restart any running `rai` workspace and select an `anthropic-console/…` model with `Ctrl+L`. Login does not change `defaultModel`.

## Sandbox mounts and environment

The global config (`~/.rai/config.json`) and a project's `rai-config.json` both accept a `sandbox` object. For example, add this field alongside `defaultModel` in the global config to provide Atom to every Docker sandbox:

```json
{
  "sandbox": {
    "mounts": [
      { "source": "/Users/luca/.local/share/rai/linux-arm64/atom", "target": "/opt/rai/bin/atom" }
    ],
    "env": { "ATOM_URL": "http://host.lima.internal:3000" }
  }
}
```

- `source` is an existing host file or directory accessible to the Docker daemon (on Colima, use a VM-shared path such as your home directory). Relative sources resolve against the directory containing the config that declares them. Paths and environment values are literal: no `~`, `$VAR`, or shell expansion.
- `target` is an absolute container path. Mounts are read-only unless you specify `"readOnly": false`. This applies independently of the CWD mode, including `rai --ro-cwd`. `/opt/rai/bin` is on the sandbox's default `PATH`; mounted commands must be executable and compatible with Linux ARM64.
- Project mounts override global mounts at the same target. Other mounts are kept. Environment entries merge by name, with the project value winning. Values must be strings and are visible inside the container; do not commit secrets to project config.
- `rai -c`, `rai --ro-cwd`, and `rai -g` discover project config in the current directory or its ancestors. Project mounts and environment variables apply automatically. Review `rai-config.json` before sharing a checkout you do not trust: even a read-only mount can expose private host files. Plain `rai` uses only global settings; `--bare` and `--search` do not create containers.
- To apply changes to shared sandboxes, exit all clients for that workspace and relaunch. Home Manager users should change the Nix definition of the managed global config, not its generated symlink.

## Terminal status

`rai` reports whether it is idle, working, done, or failed with the [Program Status Protocol](https://www.superlogical.com/rex/docs/build/program-status) (OSC 7501), so terminals such as Rex can mark the tab and notify you when a run finishes or fails. A run counts as this pane's when the pane submitted it or showed it while it ran, and a goal started from the pane counts as working until it ends. Aborting a run reports idle, and quitting `rai` removes the status.

At startup `rai` asks the terminal whether it supports the protocol and reports only if it does. Set `RAI_PROGRAM_STATUS=1` to report without asking, or `RAI_PROGRAM_STATUS=0` to turn reporting off.
