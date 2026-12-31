{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.programs.mh;
  format = pkgs.formats.toml { };
  valid =
    name: name != "" && !lib.hasPrefix "." name && !(lib.hasInfix "/" name || lib.hasInfix "\\" name);
in
{
  options.programs.mh = {
    enable = lib.mkEnableOption "management of mh profiles";
    profiles = lib.mkOption {
      type = lib.types.attrsOf format.type;
      default = { };
      example = {
        desktop = {
          profile.extends = "desktop";
          plugin.llm-core.default_model = "openai/example";
        };
      };
      description = ''
        TOML settings keyed by profile name. These profiles are read-only in mh.
        Values enter the Nix store. Reference secret files instead of embedding keys.
      '';
    };
  };
  config = lib.mkIf cfg.enable {
    assertions = lib.mapAttrsToList (name: _: {
      assertion = valid name;
      message = "Invalid mh profile name `${name}`: use a plain name without the .toml extension.";
    }) cfg.profiles;
    xdg.configFile = lib.mapAttrs' (
      name: settings:
      lib.nameValuePair "mh/${name}.toml" {
        source = format.generate "mh-profile.toml" settings;
      }
    ) (lib.filterAttrs (name: _: valid name) cfg.profiles);
  };
}
