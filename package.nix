{
  lib,
  rustPlatform,
  makeWrapper,
  openssh,
  pkg-config,
  sqlite,
}:

rustPlatform.buildRustPackage {
  pname = "koreader-sync";
  version = "0.1.0";

  src = lib.fileset.toSource {
    root = ./.;
    fileset = lib.fileset.unions [
      ./Cargo.toml
      ./Cargo.lock
      ./src
    ];
  };

  cargoLock.lockFile = ./Cargo.lock;

  # nixpkgs' cargo setup hook sets LIBSQLITE3_SYS_USE_PKG_CONFIG=1, which
  # overrides rusqlite's `bundled` feature, so link against nixpkgs' sqlite.
  nativeBuildInputs = [
    makeWrapper
    pkg-config
  ];
  buildInputs = [ sqlite ];

  # The DB is fetched by shelling out to ssh, so it has to be on PATH even under
  # a systemd unit's bare environment.
  postInstall = ''
    wrapProgram $out/bin/koreader-sync --prefix PATH : ${lib.makeBinPath [ openssh ]}
  '';

  meta = {
    description = "Sync KOReader reading time into Obsidian daily notes";
    license = lib.licenses.mit;
    mainProgram = "koreader-sync";
  };
}
