{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.programs.rai;
  json = pkgs.formats.json { };
in
{
  options.programs.rai = {
    settings = lib.mkOption {
      type = json.type;
      default = { };
      description = "Settings written to ~/.rai/config.json.";
    };
  };

  config = {
    programs.rai.settings.defaultModel = lib.mkDefault "anthropic/claude-opus-5-5";
    home.file.".rai/config.json".source = json.generate "rai-config.json" cfg.settings;
  };
}
