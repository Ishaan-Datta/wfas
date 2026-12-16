{
  config,
  lib,
  utils,
  ...
}:

let
  cfg = config.services.wfas-server;
in
{
  options.services.wfas-server = {
    enable = lib.mkEnableOption "the WiFi Audio Streaming server";

    package = lib.mkOption {
      type = lib.types.package;
      description = "The wfas-server package to use.";
    };

    args = lib.mkOption {
      type = lib.types.listOf lib.types.str;
      default = [ "daemon" ];
      example = [
        "daemon"
        "--wfas-mode"
        "unicast"
      ];
      description = "Command-line arguments passed to wfas-server, including the subcommand.";
    };
  };

  config = lib.mkIf cfg.enable {
    environment.systemPackages = [ cfg.package ];

    systemd.user.services.wfas-server = {
      description = "WiFi Audio Streaming server";
      wantedBy = [ "default.target" ];
      after = [
        "pipewire-pulse.socket"
        "pulseaudio.socket"
      ];

      serviceConfig = {
        Type = "simple";
        ExecStart = utils.escapeSystemdExecArgs ([ (lib.getExe cfg.package) ] ++ cfg.args);
        Restart = "on-failure";
        RestartSec = "2s";
      };
    };
  };
}
