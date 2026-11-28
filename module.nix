self:
{
  config,
  lib,
  pkgs,
  ...
}:

let
  cfg = config.services.koreader-sync;
in
{
  options.services.koreader-sync = {
    enable = lib.mkEnableOption "syncing KOReader reading time into Obsidian daily notes";

    package = lib.mkOption {
      type = lib.types.package;
      default = self.packages.${pkgs.stdenv.hostPlatform.system}.default;
      defaultText = lib.literalExpression "reader.packages.\${system}.default";
    };

    host = lib.mkOption {
      type = lib.types.str;
      default = "192.168.0.17";
      description = "Address of the Kindle running KOReader's SSH server.";
    };

    port = lib.mkOption {
      type = lib.types.port;
      default = 2222;
    };

    vault = lib.mkOption {
      type = lib.types.str;
      default = "${config.home.homeDirectory}/.obsidian";
      defaultText = lib.literalExpression ''"''${config.home.homeDirectory}/.obsidian"'';
      description = "Obsidian vault holding the daily notes.";
    };

    noteFormat = lib.mkOption {
      type = lib.types.str;
      default = "Journal/%Y/%Y-%m-%d";
      description = "Daily note path inside the vault, as a chrono format string, without `.md`.";
    };

    days = lib.mkOption {
      type = lib.types.ints.positive;
      default = 60;
      description = "How many days back each run syncs. Longer than the schedule interval, so a run missed while the Kindle sleeps loses nothing.";
    };

    schedule = lib.mkOption {
      type = lib.types.str;
      default = "Sun 10:00";
      description = "systemd OnCalendar expression.";
    };
  };

  config = lib.mkIf cfg.enable {
    systemd.user.services.koreader-sync = {
      Unit = {
        Description = "Sync KOReader reading time into Obsidian daily notes";
        Wants = [ "network-online.target" ];
        After = [ "network-online.target" ];
      };
      Service = {
        Type = "oneshot";
        ExecStart = lib.escapeShellArgs [
          (lib.getExe cfg.package)
          "--host"
          cfg.host
          "--port"
          (toString cfg.port)
          "--vault"
          cfg.vault
          "--note-format"
          cfg.noteFormat
          "--days"
          (toString cfg.days)
        ];
      };
    };

    systemd.user.timers.koreader-sync = {
      Unit.Description = "Run koreader-sync on a schedule";
      Timer = {
        OnCalendar = cfg.schedule;
        Persistent = true;
      };
      Install.WantedBy = [ "timers.target" ];
    };
  };
}
