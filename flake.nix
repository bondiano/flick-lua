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
      rustDevToolchainFor =
        pkgs:
        (rustToolchainFor pkgs).override (toolchain: {
          extensions = toolchain.extensions ++ [
            "rust-analyzer"
            "rust-src"
          ];
        });
    in
    {
      packages = forAllSystems (
        system:
        let
          pkgs = pkgsFor system;
        in
        {
          inherit (pkgs) lua5_1 luajit;
        }
        // lib.optionalAttrs (!pkgs.stdenv.hostPlatform.isDarwin) {
          inherit (pkgs) love;
        }
      );

      checks = forAllSystems (
        system:
        let
          pkgs = pkgsFor system;
        in
        {
          toolchain = pkgs.runCommand "flick-lua-toolchain-check" { } ''
            test -f ${./rust-toolchain.toml}
            test -f ${./backends/lua/package/backend.json}
            touch "$out"
          '';
        }
      );

      devShells = forAllSystems (
        system:
        let
          pkgs = pkgsFor system;
          rustToolchain = rustDevToolchainFor pkgs;
        in
        {
          default = pkgs.mkShell {
            name = "flick-lua-dev";
            packages =
              with pkgs;
              [
                rustToolchain
                nodejs_24
                pnpm
                just
                cargo-machete
                cargo-nextest
                jq
                pkg-config
                icu
                openssl
                # Both Lua packages install `lua`; lua5_1 comes first so `lua` is PUC-Rio Lua 5.1.5.
                lua5_1
                luajit
              ]
              ++ lib.optionals (!pkgs.stdenv.hostPlatform.isDarwin) [
                love
              ];

            env.RUST_SRC_PATH = "${rustToolchain}/lib/rustlib/src/rust/library";

            shellHook = ''
              export LUA51="${pkgs.lua5_1}/bin/lua"
              export LUAC="${pkgs.lua5_1}/bin/luac"
              export LUAJIT="${pkgs.luajit}/bin/luajit"
              export PKG_CONFIG_PATH="${pkgs.icu.dev}/lib/pkgconfig:${pkgs.openssl.dev}/lib/pkgconfig''${PKG_CONFIG_PATH:+:$PKG_CONFIG_PATH}"
              ${lib.optionalString (!pkgs.stdenv.hostPlatform.isDarwin) ''export LOVE="${pkgs.love}/bin/love"''}
              echo "flick-lua dev shell: $(${rustToolchain}/bin/rustc --version), node $(node --version)"
            '';
          };
        }
      );

      formatter = forAllSystems (system: (pkgsFor system).nixfmt);
    };
}
