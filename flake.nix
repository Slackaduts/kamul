{
  description = "Kamul — Wayland-native radial audio visualizer";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  };

  outputs = { self, nixpkgs }:
  let
    system = "x86_64-linux";
    pkgs = nixpkgs.legacyPackages.${system};

    nativeBuildInputs = with pkgs; [
      pkg-config
      rustc
      cargo
      rustPlatform.bindgenHook
      makeWrapper
    ];

    buildInputs = with pkgs; [
      wayland
      wayland-protocols
      libxkbcommon
      pipewire
      libglvnd
    ];
  in
  {
    packages.${system}.default = pkgs.rustPlatform.buildRustPackage {
      pname = "kamul";
      version = "0.1.0";
      src = ./.;
      cargoLock.lockFile = ./Cargo.lock;
      inherit nativeBuildInputs buildInputs;
      postInstall = ''
        wrapProgram $out/bin/kamul \
          --prefix LD_LIBRARY_PATH : ${pkgs.lib.makeLibraryPath [ pkgs.libglvnd ]}
      '';
    };

    homeManagerModules.default = import ./module.nix;

    devShells.${system}.default = pkgs.mkShell {
      inherit nativeBuildInputs buildInputs;
      LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath buildInputs;
      RUST_SRC_PATH = "${pkgs.rustPlatform.rustLibSrc}";
    };
  };
}
