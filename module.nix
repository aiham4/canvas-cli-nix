# programs.canvas-cli: installs canvas-cli and, if you want, gives it your
# Canvas address, User-Agent and token every time it runs, so you never
# need `canvas-cli auth` (which saves the token in plain text).
#
# This one file is both the NixOS module (installs for every user) and the
# Home Manager module (installs for you); flake.nix says which.
{ homeManager }:
{ config, lib, pkgs, ... }:
let
  cfg = config.programs.canvas-cli;

  # The `canvas-cli` you run: sets the environment variables the program
  # reads (they win over what `canvas-cli auth` saved), then starts it.
  # With no options set it just starts it.
  wrapper = pkgs.writeShellScriptBin "canvas-cli" ''
    ${lib.optionalString (cfg.baseUrl != null) ''
      export CANVAS_BASE_URL=${lib.escapeShellArg cfg.baseUrl}
    ''}
    ${lib.optionalString (cfg.userAgent != null) ''
      export CANVAS_USER_AGENT=${lib.escapeShellArg cfg.userAgent}
    ''}
    ${lib.optionalString (cfg.tokenFile != null) ''
      # Help and completions work without a token.
      case "''${1:-}" in
        -h|--help|help|-V|--version|completions) ;;
        *)
          if [ ! -r "${cfg.tokenFile}" ]; then
            echo "canvas-cli: can't read your token file: ${cfg.tokenFile}" >&2
            echo "(programs.canvas-cli.tokenFile in your Nix config)" >&2
            exit 1
          fi
          CANVAS_ACCESS_TOKEN="$(cat "${cfg.tokenFile}")"
          export CANVAS_ACCESS_TOKEN ;;
      esac
    ''}
    exec ${lib.getExe cfg.package} "$@"
  '';

  # The wrapper first, so its `canvas-cli` wins; tab completion comes from
  # the package itself.
  finalPackage = pkgs.symlinkJoin {
    name = "canvas-cli";
    paths = [ wrapper cfg.package ];
  };
in
{
  options.programs.canvas-cli = {
    enable = lib.mkEnableOption "canvas-cli (Canvas LMS from the terminal)";

    package = lib.mkOption {
      type = lib.types.package;
      # Built with your own nixpkgs.
      default = pkgs.callPackage ./package.nix { };
      defaultText = lib.literalMD "canvas-cli built from this repository";
      description = "The canvas-cli package to use.";
    };

    baseUrl = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      example = "https://canvas.example.edu";
      description = ''
        Your school's Canvas address. `null`: the one you typed in
        `canvas-cli auth`.
      '';
    };

    userAgent = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      example = "candroid/8.12.0 (300)";
      description = ''
        How canvas-cli introduces itself to Canvas (User-Agent). `null`:
        the one `canvas-cli auth --browser` saved, otherwise
        "canvas-cli/0.1.0", right for a token you made in Canvas
        yourself. For a token that belongs to the Canvas Android app, use
        that app's User-Agent (example). When set, it's used instead of
        the one a browser sign-in saved.
      '';
    };

    tokenFile = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      example = lib.literalExpression "config.sops.secrets.canvas-token.path";
      description = ''
        File containing your Canvas access token, read every time
        canvas-cli runs: e.g. a sops-nix or agenix secret. `$HOME` works
        in the path, `~` doesn't. `null`: the sign-in from
        `canvas-cli auth` (saved in plain text in ~/.config/canvas-cli/,
        readable only by you). When set, a browser sign-in is not used.
      '';
    };
  };

  config = lib.mkIf cfg.enable (
    if homeManager
    then { home.packages = [ finalPackage ]; }
    else { environment.systemPackages = [ finalPackage ]; }
  );
}
