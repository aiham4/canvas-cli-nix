# canvas-cli for NixOS

[canvas-cli](https://github.com/mbund/canvas-cli) (by Mark Bundschuh) lets
you use Canvas LMS from the terminal:

```sh
canvas-cli submit report.pdf      # pick the course and assignment, upload
canvas-cli submit -u <assignment URL> a.pdf b.zip
canvas-cli download [-d folder]   # files from a course's Files tab
canvas-cli <command> --help       # all options
```

**Why this repo:** since June 2026 Canvas refuses requests that don't
include a User-Agent header
([announcement](https://community.instructure.com/en/discussion/658205/enforcing-user-agent-header-for-canvas-api-requests)).
canvas-cli doesn't send one, so every command fails with
`error decoding response body`. This flake builds canvas-cli from one
fixed upstream commit plus a small patch that adds the header:
[user-agent.patch](user-agent.patch). Nothing is pre-built: your machine
builds it from the source, so you can read exactly what you run.

## Try it

```sh
nix run github:aiham4/canvas-cli-nix -- --help
```

## Install (NixOS with flakes)

In your `flake.nix`, add the input:

```nix
inputs.canvas-cli = {
  url = "github:aiham4/canvas-cli-nix";
  inputs.nixpkgs.follows = "nixpkgs"; # use your nixpkgs, no second copy
};
```

Pass `inputs` on to your modules if you don't already
(`nixpkgs.lib.nixosSystem { specialArgs = { inherit inputs; }; ... }`),
then in `configuration.nix`:

```nix
imports = [ inputs.canvas-cli.nixosModules.default ];
programs.canvas-cli.enable = true;
```

Rebuild, and `canvas-cli` is there (with tab completion).

Other ways:

- **Home Manager:** `inputs.canvas-cli.homeManagerModules.default`, with
  the same options.
- **Only the package:**
  `inputs.canvas-cli.packages.${pkgs.stdenv.hostPlatform.system}.default`,
  or the overlay `inputs.canvas-cli.overlays.default` for `pkgs.canvas-cli`.
- **Without flakes:**
  ```nix
  environment.systemPackages = [
    (pkgs.callPackage "${builtins.fetchTarball
      "https://github.com/aiham4/canvas-cli-nix/archive/main.tar.gz"}/package.nix" { })
  ];
  ```

Updates: `nix flake update canvas-cli`, then rebuild.

## Log in (once)

You need a Canvas access token of your own: in Canvas, **Account →
Settings → "+ New Access Token"** (if your school allows it). Then either:

- **Simple:** run `canvas-cli auth`. It asks for your school's Canvas
  address (like `https://canvas.example.edu`) and the token, and saves
  both in `~/.config/canvas-cli/`. The token is stored there in plain text.
- **Encrypted** (if you use sops-nix or agenix): keep the token in a
  secret and tell the module where it is:
  ```nix
  programs.canvas-cli = {
    enable = true;
    baseUrl = "https://canvas.example.edu";
    tokenFile = config.sops.secrets.canvas-token.path;
  };
  ```
  `canvas-cli` reads the file each time it runs; nothing is saved in plain
  text.

## Options

| Option | Default | What it does |
|---|---|---|
| `programs.canvas-cli.enable` | `false` | Install canvas-cli. |
| `programs.canvas-cli.baseUrl` | `null` | Your Canvas address. `null`: the one from `canvas-cli auth`. |
| `programs.canvas-cli.tokenFile` | `null` | File holding your token (`$HOME` works, `~` doesn't). `null`: the token from `canvas-cli auth`. |
| `programs.canvas-cli.userAgent` | `null` | How canvas-cli introduces itself. `null`: `canvas-cli/0.1.0`, right for your own token. A token that belongs to the Canvas Android app needs the app's, e.g. `"candroid/8.12.0 (300)"`. |
| `programs.canvas-cli.package` | this flake's build | The canvas-cli package to use. |

Without the module (plain package), the same settings work as environment
variables: `CANVAS_BASE_URL`, `CANVAS_ACCESS_TOKEN`, `CANVAS_USER_AGENT`.

## Files

- `package.nix`: the build (fixed upstream commit, the patch, nixpkgs'
  OpenSSL instead of a bundled copy, tab completion). How to update it is
  at the top.
- `user-agent.patch`: the fix.
- `module.nix`: the `programs.canvas-cli` options (NixOS and Home
  Manager).
- `flake.nix`: connects it all.

## License

canvas-cli is GPL-3.0-or-later. The patch is a change to it and this repo
is under the same license ([LICENSE](LICENSE)).
