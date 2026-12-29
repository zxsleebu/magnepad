{
  description = "Magnepad helps touchpad and mouse pointers land on buttons and links in niri";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-26.05";

  outputs =
    { self, nixpkgs }:
    let
      system = "x86_64-linux";
      pkgs = nixpkgs.legacyPackages.${system};

      # Pointer effects (shaders) niri can load; the helper loads one on start.
      effects = ./effects;

      magnetctl = pkgs: pkgs.writers.writePython3Bin "magnetctl" { doCheck = false; } (
        builtins.replaceStrings
          [ ''os.environ.get("MAGNEPAD_EFFECTS", "effects")'' ]
          [ ''os.environ.get("MAGNEPAD_EFFECTS", "${effects}")'' ]
          (builtins.readFile ./magnetctl.py)
      );

      # The motion model niri loads, so that changing it doesn't rebuild niri.
      magnepad-model =
        pkgs:
        pkgs.rustPlatform.buildRustPackage {
          pname = "magnepad-model";
          version = "0.1.0";
          src = ./model;
          cargoLock.lockFile = ./model/Cargo.lock;
        };

      # The AT-SPI helper. It loads the model and the effect into niri on start.
      magnepad =
        pkgs:
        pkgs.rustPlatform.buildRustPackage {
          pname = "magnepad";
          version = "0.1.0";
          src = ./helper;
          cargoLock.lockFile = ./helper/Cargo.lock;
          nativeBuildInputs = [ pkgs.makeWrapper ];
          postInstall = ''
            wrapProgram $out/bin/magnepad \
              --set-default MAGNEPAD_MODEL ${magnepad-model pkgs}/lib/libmagnepad_model.so \
              --set-default MAGNEPAD_EFFECTS ${effects}
          '';
        };

      # GTK4/libadwaita tuning window with a playground.
      magnepad-tune =
        pkgs:
        let
          python = pkgs.python3.withPackages (ps: [ ps.pygobject3 ]);
        in
        pkgs.stdenvNoCC.mkDerivation {
          name = "magnepad-tune";
          dontUnpack = true;
          nativeBuildInputs = [
            pkgs.wrapGAppsHook4
            pkgs.gobject-introspection
            pkgs.copyDesktopItems
          ];
          buildInputs = [
            pkgs.gtk4
            pkgs.libadwaita
          ];
          desktopItems = [
            (pkgs.makeDesktopItem {
              name = "magnepad-tune";
              desktopName = "Magnepad";
              comment = "Tune the touchpad pointer magnet";
              exec = "magnepad-tune";
              icon = "input-touchpad";
              categories = [ "Settings" ];
            })
          ];
          preFixup = ''
            gappsWrapperArgs+=(--set-default MAGNEPAD_EFFECTS ${effects})
          '';
          installPhase = ''
            runHook preInstall
            install -Dm755 ${./magnepad_tune.py} $out/bin/magnepad-tune
            sed -i '1i #!${python}/bin/python3' $out/bin/magnepad-tune
            runHook postInstall
          '';
        };
    in
    {
      # niri with the magnet IPC request and the slow-down in pointer motion,
      # as a separate attribute so nothing else that depends on niri rebuilds.
      # Tests are skipped: they take minutes and the patch doesn't touch layout.
      overlays.default = final: prev: {
        niri-magnet = prev.niri.overrideAttrs (old: {
          patches = (old.patches or [ ]) ++ [ ./niri/magnet.patch ];
          doCheck = false;
          # Starts from the crates niri-magnet-deps compiled. Its stubs are older
          # than these sources only if they are touched, else cargo takes them as
          # niri's crate and installs an empty niri (hence the size check). The
          # vendored crates are copied here with new times, which reran every
          # build script watching its files: they go back to before the build.
          preBuild = (old.preBuild or "") + ''
            ${final.zstd}/bin/zstd -d < ${final.niri-magnet-deps} | tar -x
            find . -path ./target -prune -o -type f -exec touch {} +
            # (where cargoSetupPostUnpackHook copies them; it unsets cargoDepsCopy)
            find "$NIX_BUILD_TOP/$(stripHash "$cargoDeps")" -exec touch -h -d @1 {} +
          '';
          preInstall = (old.preInstall or "") + ''
            if [ "$(stat -c %s target/*/release/niri)" -lt 10000000 ]; then
              echo "niri is too small to be the real one, the stub from niri-magnet-deps?" >&2
              exit 1
            fi
          '';
        });
        # Everything niri-magnet compiles but niri's own crates, as a tarball of
        # target/: niri as nixpkgs builds it, with its main.rs and lib.rs emptied.
        # It changes only with nixpkgs, so the CI keeps it in its cache and a
        # change to the patch rebuilds only niri's crates (~9 of ~20 minutes there).
        # Its build must look to cargo like niri-magnet's, or cargo recompiles
        # everything there: the same vendored crates (by default they follow
        # pname), the same inputs (doInstallCheck adds versionCheckHook).
        niri-magnet-deps = prev.niri.overrideAttrs (old: {
          pname = "niri-magnet-deps";
          inherit (prev.niri) cargoDeps;
          outputs = [ "out" ];
          doCheck = false;
          installCheckPhase = "true";
          dontFixup = true;
          postPatch = (old.postPatch or "") + ''
            echo 'fn main() {}' > src/main.rs
            echo > src/lib.rs
          '';
          installPhase = ''
            tar -c target | ${final.zstd}/bin/zstd -T0 > $out
          '';
        });
        magnetctl = magnetctl final;
        magnepad = magnepad final;
        magnepad-tune = magnepad-tune final;
        magnepad-model = magnepad-model final;
      };

      # User service running the helper. Needs niri from the overlay above.
      homeManagerModules.default =
        {
          config,
          lib,
          pkgs,
          ...
        }:
        let
          cfg = config.services.magnepad;
        in
        {
          options.services.magnepad = {
            enable = lib.mkEnableOption "the touchpad pointer magnet helper";
            package = lib.mkOption {
              type = lib.types.package;
              default = magnepad pkgs;
            };
            settings = lib.mkOption {
              type = lib.types.attrsOf (lib.types.either lib.types.bool lib.types.number);
              default = { };
              example = {
                factor = 0.5;
                pull = 0.4;
                pull_radius = 24;
              };
              description = ''
                Magnet parameters sent to niri on start; the rest keep the model's defaults.
                See `magnetctl params` for the names, ranges and current values.
              '';
            };
          };

          config = lib.mkIf cfg.enable {
            # For running it by hand: `systemctl --user stop magnepad; magnepad -v`;
            # magnepad-tune to tune the magnet.
            home.packages = [
              cfg.package
              (magnetctl pkgs)
              (magnepad-tune pkgs)
            ];

            systemd.user.services.magnepad = {
              Unit = {
                Description = "Touchpad pointer magnet (AT-SPI targets for niri)";
                After = [ "graphical-session.target" ];
                PartOf = [ "graphical-session.target" ];
              };
              Service = {
                ExecStart = lib.escapeShellArgs [
                  "${cfg.package}/bin/magnepad"
                  "--params"
                  (builtins.toJSON cfg.settings)
                ];
                Restart = "always";
                RestartSec = 2;
              };
              Install.WantedBy = [ "graphical-session.target" ];
            };
          };
        };

      packages.${system} = {
        niri = (pkgs.extend self.overlays.default).niri-magnet;
        magnetctl = magnetctl pkgs;
        magnepad = magnepad pkgs;
        magnepad-tune = magnepad-tune pkgs;
        magnepad-model = magnepad-model pkgs;
      };

      # Python with Atspi for tools/atspi_dump.py, Rust for the model and the helper.
      devShells.${system}.default = pkgs.mkShell {
        packages = [
          pkgs.cargo
          pkgs.rustc
          (pkgs.python3.withPackages (ps: [
            ps.pygobject3
            ps.pillow
          ]))
          pkgs.at-spi2-core
          pkgs.gobject-introspection
        ];
      };
    };
}
