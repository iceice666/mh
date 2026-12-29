# Build and run environment for this probe: the same nixpkgs revision as the
# repo's flake.lock, plus the native libraries gpui 0.3.0 needs on Linux.
#
#   nix-shell probes/gpui-tokio/shell.nix --run 'cargo run --manifest-path probes/gpui-tokio/Cargo.toml'
let
  lock = (builtins.fromJSON (builtins.readFile ../../flake.lock)).nodes.nixpkgs.locked;
  pkgs = import (builtins.fetchTarball {
    url = "https://github.com/NixOS/nixpkgs/archive/${lock.rev}.tar.gz";
    sha256 = lock.narHash;
  }) { };
  # The probe links xkbcommon, xcb and freetype, and opens wayland, vulkan
  # and EGL at run time with dlopen. fontconfig and libx11 were put here
  # before the first build and may not be needed.
  libs = with pkgs; [
    wayland
    libxkbcommon
    libxcb
    libx11
    fontconfig
    freetype
    vulkan-loader
    libglvnd
  ];
in
pkgs.mkShell {
  nativeBuildInputs = with pkgs; [
    cargo
    rustc
    pkg-config
    rustPlatform.bindgenHook
  ];
  buildInputs = libs;
  LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath libs;
}
