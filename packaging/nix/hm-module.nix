self:
{
  config,
  lib,
  pkgs,
  ...
}:

let
  cfg = config.programs.nytra;
  tomlFormat = pkgs.formats.toml { };

  nonNull = lib.filterAttrs (_: v: v != null);

  accountConfig = nonNull {
    server = cfg.settings.account.server;
    username = cfg.settings.account.username;
  };

  offlineConfig = nonNull {
    kbps = cfg.settings.offline.kbps;
    auto_sync = cfg.settings.offline.autoSync;
  };

  playbackConfig = nonNull {
    replay_gain = cfg.settings.playback.replayGain;
    replay_gain_preamp_db = cfg.settings.playback.replayGainPreampDb;
    replay_gain_prevent_clipping = cfg.settings.playback.replayGainPreventClipping;
  };

  configData =
    (lib.optionalAttrs (accountConfig != { }) { account = accountConfig; })
    // (lib.optionalAttrs (offlineConfig != { }) { offline = offlineConfig; })
    // (lib.optionalAttrs (playbackConfig != { }) { playback = playbackConfig; });
in
{
  options.programs.nytra = {
    enable = lib.mkEnableOption "Nytra desktop Navidrome client";

    package = lib.mkOption {
      type = lib.types.nullOr lib.types.package;
      default = self.packages.${pkgs.stdenv.hostPlatform.system}.nytra;
      defaultText = lib.literalExpression "nytra.packages.\${pkgs.stdenv.hostPlatform.system}.nytra";
      description = "The Nytra package to install. Set to null to manage only configuration.";
    };

    settings = {
      account = {
        server = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = null;
          example = "https://music.example.com";
          description = ''
            Navidrome/Subsonic server URL. Must be set together with
            `settings.account.username`. The login token itself is kept in the
            system keyring (Secret Service), never in `config.toml`.
          '';
        };

        username = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = null;
          example = "alice";
          description = ''
            Account username on `settings.account.server`. Must be set together
            with `settings.account.server`.
          '';
        };
      };

      offline = {
        kbps = lib.mkOption {
          type = lib.types.nullOr (
            lib.types.enum [
              96
              128
              160
              192
            ]
          );
          default = null;
          example = 128;
          description = "Bitrate (kbps) for Opus files downloaded to the offline library.";
        };

        autoSync = lib.mkOption {
          type = lib.types.nullOr lib.types.bool;
          default = null;
          example = false;
          description = ''
            Keep the offline library a mirror of the server's while Nytra is open,
            once something is downloaded: a sync shortly after start, every few
            hours, and when the server is reachable again. Downloads wait on
            metered connections and when the disk lacks room. Null keeps Nytra's
            default (on).
          '';
        };
      };

      playback = {
        replayGain = lib.mkOption {
          type = lib.types.nullOr (
            lib.types.enum [
              "auto"
              "album"
              "track"
              "off"
            ]
          );
          default = null;
          example = "auto";
          description = ''
            ReplayGain loudness normalization mode. Null keeps Nytra's default (`auto`).
          '';
        };

        replayGainPreampDb = lib.mkOption {
          type = lib.types.nullOr (lib.types.numbers.between (-12) 12);
          default = null;
          example = 0.0;
          description = ''
            Pre-amplification in dB applied on top of ReplayGain tags (-12 to 12).
            Null keeps Nytra's default (0.0).
          '';
        };

        replayGainPreventClipping = lib.mkOption {
          type = lib.types.nullOr lib.types.bool;
          default = null;
          example = true;
          description = ''
            Reduce ReplayGain amplification when peak metadata indicates clipping
            would occur. Null keeps Nytra's default (on).
          '';
        };
      };
    };
  };

  config = lib.mkIf cfg.enable {
    assertions = [
      {
        assertion = (cfg.settings.account.server == null) == (cfg.settings.account.username == null);
        message = "programs.nytra.settings.account.server and programs.nytra.settings.account.username must either both be set or both be null.";
      }
    ];

    home.packages = lib.optional (cfg.package != null) cfg.package;

    xdg.configFile."nytra/config.toml" = lib.mkIf (configData != { }) {
      source = tomlFormat.generate "nytra-config.toml" configData;
    };
  };
}
