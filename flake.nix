{
  description = "flick-lua — Flick WebAssembly backend component and host packages for Lua 5.1, LuaJIT 2.1, LÖVE 2D, World of Warcraft, and embedded Lua hosts";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    {
      self,
      nixpkgs,
      rust-overlay,
    }:
    let
      lib = nixpkgs.lib;
      systems = [
        "x86_64-linux"
        "aarch64-linux"
        "aarch64-darwin"
      ];
      forAllSystems = lib.genAttrs systems;
      pkgsFor =
        system:
        import nixpkgs {
          inherit system;
          overlays = [ rust-overlay.overlays.default ];
        };
      rustToolchainFor = pkgs: pkgs.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml;
    in
    {
      packages = forAllSystems (
        system:
        let
          pkgs = pkgsFor system;
        in
        {
          inherit (pkgs) lua5_1 luajit love;
        }
      );

      devShells = forAllSystems (
        system:
        let
          pkgs = pkgsFor system;
          rustToolchain = rustToolchainFor pkgs;
        in
        {
          default = pkgs.mkShell {
            name = "flick-lua-dev";
            packages =
              with pkgs;
              [
                rustToolchain
                nodejs_24
                just
                lua5_1
                luajit
              ]
              ++ lib.optionals (!pkgs.stdenv.hostPlatform.isDarwin) [
                love
              ];

            shellHook = ''
              export LUA51="${pkgs.lua5_1}/bin/lua"
              export LUAC="${pkgs.lua5_1}/bin/luac"
              export LUAJIT="${pkgs.luajit}/bin/luajit"
              ${lib.optionalString (!pkgs.stdenv.hostPlatform.isDarwin) ''export LOVE="${pkgs.love}/bin/love"''}
            '';
          };
        }
      );
    };
}
