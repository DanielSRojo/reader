{
  lib,
  rustPlatform,
  makeWrapper,
  openssh,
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

  nativeBuildInputs = [ makeWrapper ];

  # The DB is fetched by shelling out to ssh, so it has to be on PATH even under
  # a systemd unit's bare environment.
  postInstall = ''
    wrapProgram $out/bin/koreader-sync --prefix PATH : ${lib.makeBinPath [ openssh ]}
  '';

  meta = {
    description = "Sync KOReader reading time into Obsidian daily notes";
    mainProgram = "koreader-sync";
  };
}
