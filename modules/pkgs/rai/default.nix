{
  callPackage,
  fetchurl,
  gnutar,
  esbuild,
  installShellFiles,
  runtimeShell,
  writeShellApplication,
  runCommand,
  docker,
  coreutils,
  nodejs_22,
  pi-coding-agent,
  bx,
  pi,
  nixpkgsRev,
}:
let
  wrapper = (callPackage ./wrapper/_Cargo.nix { }).rootCrate.build;
  agentWorkspace = (callPackage ./agent/_Cargo.nix { }).workspaceMembers;
  agent = agentWorkspace.rai-cli.build;

  # nixpkgs' pi-coding-agent omits the workspace's pi-schema package, but pi-ai
  # imports it. Vendor it and keep the bridge's module tree self-contained.
  piSchema = fetchurl {
    url = "https://registry.npmjs.org/@earendil-works/pi-schema/-/pi-schema-${pi-coding-agent.version}.tgz";
    # Must be refreshed whenever nixpkgs bumps pi-coding-agent (URL tracks its version).
    hash = "sha256-3tdyCiwo5rUe/pt1M/Xt+9/ttkNFm5IsPRT6yMVU+dg=";
  };

  piBridge = runCommand "rai-pi-bridge" { nativeBuildInputs = [ gnutar esbuild ]; } ''
    mkdir -p $out/lib/pi-monorepo $out/lib/node_modules/@earendil-works $out/bin

    (cd ${pi-coding-agent}/lib/node_modules/pi-monorepo && tar -cf - --exclude=./node_modules .) \
      | tar -xf - -C $out/lib/pi-monorepo
    chmod -R u+w $out/lib/pi-monorepo

    mkdir -p $out/lib/pi-monorepo/node_modules/@earendil-works
    cp -r ${pi-coding-agent}/lib/node_modules/pi-monorepo/node_modules/@earendil-works/. \
      $out/lib/pi-monorepo/node_modules/@earendil-works/
    chmod -R u+w $out/lib/pi-monorepo/node_modules/@earendil-works

    for entry in ${pi-coding-agent}/lib/node_modules/pi-monorepo/node_modules/*; do
      name=$(basename "$entry")
      if [ "$name" != "@earendil-works" ]; then
        ln -s "$entry" "$out/lib/pi-monorepo/node_modules/$name"
      fi
    done

    mkdir -p $out/lib/pi-monorepo/node_modules/@earendil-works/pi-schema
    tar -xzf ${piSchema} \
      -C $out/lib/pi-monorepo/node_modules/@earendil-works/pi-schema \
      --strip-components=1

    ln -s $out/lib/pi-monorepo \
      $out/lib/pi-monorepo/node_modules/@earendil-works/pi-coding-agent
    ln -s $out/lib/pi-monorepo $out/lib/node_modules/@earendil-works/pi-coding-agent
    ln -s $out/lib/pi-monorepo/node_modules/@earendil-works/pi-ai \
      $out/lib/node_modules/@earendil-works/pi-ai
    ln -s $out/lib/pi-monorepo/node_modules/@earendil-works/pi-schema \
      $out/lib/node_modules/@earendil-works/pi-schema

    # Use the same OAuth implementation and model catalog as the Pi extension.
    esbuild ${../pi/extensions/connectors}/providers/anthropic/console.ts \
      --bundle --platform=node --format=esm --outfile=$out/lib/anthropic-console.mjs
    cp ${./pi-bridge.mjs} $out/lib/pi-bridge.mjs
    cat > $out/bin/rai-pi-bridge <<EOF
    #!${runtimeShell}
    exec ${nodejs_22}/bin/node $out/lib/pi-bridge.mjs "\$@"
    EOF
    chmod +x $out/bin/rai-pi-bridge
  '';

  raiWrapper = writeShellApplication {
    name = "rai";
    runtimeInputs = [
      coreutils
      docker
    ];
    text = ''
      export SPRRW_RAI_AGENT="${agent}/bin/rai-agent"
      export SPRRW_RAI_PI_BRIDGE="${piBridge}/bin/rai-pi-bridge"
      export SPRRW_RAI_BX="${bx}/bin/bx"
      export SPRRW_RAI_IMAGE="${pi.imageRef}"
      export SPRRW_RAI_IMAGE_NIX="${pi.imageExpression}"
      export SPRRW_RAI_NIXPKGS_REV="${nixpkgsRev}"

      exec ${wrapper}/bin/rai "$@"
    '';
  };
in
runCommand "rai" { nativeBuildInputs = [ installShellFiles ]; } ''
  mkdir -p $out/bin
  ln -s ${raiWrapper}/bin/rai $out/bin/rai
  installShellCompletion --cmd rai \
    --bash <(${wrapper}/bin/rai --completions bash) \
    --zsh <(${wrapper}/bin/rai --completions zsh) \
    --fish <(${wrapper}/bin/rai --completions fish)
''