{ pkgs ? import <nixpkgs> {} }:

pkgs.mkShell {
  nativeBuildInputs = with pkgs; [
    rustc
    cargo
    clippy
    rustfmt
    gcc
    pkg-config
  ];

  buildInputs = with pkgs; [
    fuse3
    gtk4
    libadwaita
    wayland
    libxkbcommon
    expat
    fontconfig
    freetype
  ];

  LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath (with pkgs; [
    wayland
    libxkbcommon
  ]);
}
