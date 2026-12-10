{
  description = "sensei-core";

  inputs = {
    nixpkgs = {
      url = "github:nixos/nixpkgs?ref=26.05";
    };
    # dbd follows it.
    nixpkgs-unstable = {
      url = "github:nixos/nixpkgs/nixos-unstable";
    };
    # Schema deploy tool for `task db:setup`.
    dbd = {
      url = "github:sensei-hq/dbd";
      inputs.nixpkgs.follows = "nixpkgs-unstable";
    };
  };

  outputs =
    { self, nixpkgs, dbd, ... }:
    let
      system = "x86_64-linux";
      pkgs = import nixpkgs { inherit system; };
    in
    {
      formatter.${system} = pkgs.nixfmt;

      devShells.${system} = {

        default = pkgs.mkShell {
          name = "sensei-core";

          nativeBuildInputs = with pkgs; [
            pkg-config
            # libclang for bindgen (pg_query's build script)
            rustPlatform.bindgenHook
          ];

          buildInputs = with pkgs; [
            nixd
            nixfmt

            gnumake
            go-task
            git
            gh

            # Rust workspace (crates/)
            rustc
            cargo
            clippy
            rustfmt
            rust-analyzer

            # The indexer's TypeScript driver (crates/indexer/ts-driver)
            bun
            nodejs

            # psql / pg_dump for the DB tests and `make db-backup-essential`
            postgresql_18

            # Schema deploy (`task db:setup`)
            dbd.packages.${system}.dbd
          ];

          shellHook = ''
            export PROJECT_ROOT=$PWD
            export RUST_SRC_PATH=${pkgs.rustPlatform.rustLibSrc}
            # Linuxbrew (sensei's release install, postgresql@17). Appended so the
            # shell's Nix tools keep precedence over same-named brew binaries.
            if [ -d /home/linuxbrew/.linuxbrew/bin ]; then
              export PATH="$PATH:/home/linuxbrew/.linuxbrew/bin:/home/linuxbrew/.linuxbrew/sbin"
            fi
          '';
        };
      };
    };
}
