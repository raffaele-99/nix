{
  config,
  lib,
  pkgs,
  sonic-the-hedgehog,
  ...
}:
{
  imports = [ ./personal.nix ];

  environment.systemPackages = [
    (pkgs.callPackage ../modules/pkgs/tart { })
    sonic-the-hedgehog
  ];

  security.pam.services.sudo_local.enable = true;
  security.pam.services.sudo_local.touchIdAuth = lib.mkForce false;

  home-manager.users.${config.shared.username} = {
    programs = {
      rectangle.enable = false;

      luca.settings.host = "mac-mini";
    };
  };
}
