# Magnepad

Magnepad helps you land the pointer on buttons, links and text fields in
[niri](https://github.com/niri-wm/niri). Move toward a small control and the
pointer bends toward it, slows down over it and resists slipping off the edge.
Move quickly across a page and the assistance fades out. Hold **Mod** to
temporarily bypass it.

The default **Lift** effect turns the pointer into a highlight around the
control. A dot marks the actual click position. Touchpads and mice are enabled
by default, with a short glide after a touchpad flick.

## Install with Nix

This is experimental. It requires the **patched niri** in this flake, a Wayland
session and an AT-SPI accessibility bus. The flake targets x86_64 Linux and
pins niri 26.04. Target detection depends on what each application exposes
through AT-SPI. Custom-drawn controls can be missing or misplaced.

### Prebuilt packages

Each [release](https://github.com/zxsleebu/magnepad/releases) includes the
complete Nix runtime closure, including the patched compositor. To avoid
compiling it locally, download the archive, `roots.txt` and `SHA256SUMS` from
the same release into an empty directory. Only import a release you trust.
The checksums detect download errors. Importing an unsigned closure requires
a trusted Nix user and makes the paths available system-wide.

```sh
sha256sum --check SHA256SUMS &&
  zstd -dc magnepad-x86_64-linux.nar.zst | sudo nix-store --import
cat roots.txt
```

Importing the paths does not switch your current session. Use the matching
tag and its pinned nixpkgs for the same store paths. A different nixpkgs
revision can cause a rebuild.

The smaller `magnepad-runtime-x86_64-linux.tar.zst` is for packagers. It
contains the three native binaries and has its own `.sha256` file. Use the matching source tag for
the shaders and Python tools. Rebind the ELF interpreter and library paths
to your distribution before use.

### NixOS and Home Manager

1. Add the input to your flake.

   ```nix
   inputs.magnepad.url = "github:zxsleebu/magnepad/v0.1.0";
   ```

2. Pass the input to your NixOS module and select the patched compositor.
   Keep a working system generation available for rollback.

   ```nix
   { magnepad, pkgs, ... }:
   {
     programs.niri = {
       enable = true;
       package = magnepad.packages.${pkgs.stdenv.hostPlatform.system}.niri;
     };
   }
   ```

3. Pass the same input to your Home Manager module and enable the helper.

   ```nix
   { magnepad, ... }:
   {
     imports = [ magnepad.homeManagerModules.default ];
     services.magnepad.enable = true;
   }
   ```

4. Rebuild, then log out and start the new niri session. Verify the helper
   and open the tuning window.

   ```sh
   systemctl --user status magnepad
   magnetctl params
   magnepad-tune
   ```

The tuning window includes a playground. Try moving across a row of buttons.
The controls are currently in Russian. **По умолчанию** restores the default
profile for this session. **Сохранить** saves settings to
`$XDG_CONFIG_HOME/magnepad/params.json` (usually
`~/.config/magnepad/params.json`). Saved values override
`services.magnepad.settings` and the helper's `--params` at startup.

## Try changes live

```sh
magnetctl params --no-mouse        # keep the touchpad enabled
magnetctl params pull_radius=60    # reduce attraction range from 120 px
magnetctl effect none              # turn off the visual effect
magnetctl effect lift
magnetctl params --off             # disable assistance
magnetctl params --on --mouse
```

For missing targets, toggle `magnetctl debug` and focus the affected window.
Run the same command again to hide the overlay. Use `magnepad --scan` to
check whether the application exposes controls. If niri rejects the Magnet
request, check which compositor package your current session is running.

## Privacy and trust

The helper uses window metadata and the local accessibility tree to find
controls. It sends target rectangles to niri over its Unix socket. Lift
samples screen pixels in the compositor to draw the highlight. Review
diagnostic output before sharing it. The developer tool `tools/atspi_dump.py`
can print window titles and accessible names and save window screenshots.

Only load trusted models and shaders. A motion model is a native shared
library loaded **inside the compositor**. Processes with access to the niri
IPC socket can request a model load.

## Development

```sh
nix develop
cargo test --locked --manifest-path model/Cargo.toml
cargo test --locked --manifest-path helper/Cargo.toml
python3 -m py_compile *.py tools/*.py
nix build .#magnepad .#magnepad-tune .#magnetctl .#niri --no-link
```

The Rust helper discovers targets, the motion model reshapes pointer deltas,
and the niri patch implements IPC, input handling and rendering. Effects live
in `effects/`. The model and effects can be reloaded without rebuilding niri.

## License

Magnepad is licensed under the [GNU General Public License, version 3 or
later](LICENSE) (SPDX `GPL-3.0-or-later`). The patch targets
[niri](https://github.com/niri-wm/niri), also licensed under GPL-3.0-or-later.
