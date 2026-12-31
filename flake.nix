{
  description = "Rust + rquickjs development environment";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";

  outputs =
    { nixpkgs, ... }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
        "aarch64-darwin"
      ];
      forAllSystems = f: nixpkgs.lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});
    in
    {
      homeManagerModules.default = import ./packaging/home-manager.nix;

      devShells = forAllSystems (
        pkgs:
        let
          # What the window needs on Linux. It links xkbcommon, xcb and freetype, and it
          # opens Wayland, Vulkan and EGL while it runs.
          windowLibs = pkgs.lib.optionals pkgs.stdenv.hostPlatform.isLinux (
            with pkgs;
            [
              wayland
              libxkbcommon
              libxcb
              libx11
              fontconfig
              freetype
              vulkan-loader
              libglvnd
            ]
          );
        in
        {
          # mkShell already provides the C compiler that rquickjs-sys uses to build QuickJS.
          default = pkgs.mkShell (
            {
              nativeBuildInputs = with pkgs; [
                cargo
                rustc
                clippy
                rustfmt
                rust-analyzer

                # For ci/check.sh and ci/package-macos.sh.
                actionlint
                jq
                shellcheck

                # Sets LIBCLANG_PATH and the header search paths for the `bindgen` feature of
                # rquickjs, which is needed on targets that have no pre-generated bindings.
                rustPlatform.bindgenHook

                # Finds the libraries of the window.
                pkg-config
              ];

              buildInputs = windowLibs;

              # Lets rust-analyzer find the standard library sources.
              RUST_SRC_PATH = "${pkgs.rustPlatform.rustLibSrc}";
            }
            // pkgs.lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
              LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath windowLibs;
            }
          );
        }
      );

      formatter = forAllSystems (pkgs: pkgs.nixfmt);
    };
}
