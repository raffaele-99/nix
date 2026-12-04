{
  callPackage,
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

  piBridge = runCommand "rai-pi-bridge" { } ''
    mkdir -p $out/lib/node_modules/@earendil-works $out/bin
    cp ${./pi-bridge.mjs} $out/lib/pi-bridge.mjs
    ln -s ${pi-coding-agent}/lib/node_modules/pi-monorepo \
      $out/lib/node_modules/@earendil-works/pi-coding-agent
    ln -s ${pi-coding-agent}/lib/node_modules/pi-monorepo/node_modules/@earendil-works/pi-ai \
      $out/lib/node_modules/@earendil-works/pi-ai
    cat > $out/bin/rai-pi-bridge <<EOF
    #!${runtimeShell}
    exec ${nodejs_22}/bin/node $out/lib/pi-bridge.mjs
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