{
  lib,
  stdenv,
  rustPlatform,
  installShellFiles,
  makeBinaryWrapper,
  pulseaudio,
  rev ? "dirty",
}:
let
  cargoToml = lib.importTOML ./Cargo.toml;
in
rustPlatform.buildRustPackage (finalAttrs: {
  pname = "wfas-server";
  version = cargoToml.package.version;
  name = "${finalAttrs.pname}-${finalAttrs.version}-${rev}";

  src = lib.fileset.toSource {
    root = ./.;
    fileset = lib.fileset.unions [
      ./.cargo
      ./src
      ./xtask
      ./Cargo.toml
      ./Cargo.lock
    ];
  };

  strictDeps = true;
  nativeBuildInputs = [
    installShellFiles
    makeBinaryWrapper
  ];

  cargoLock.lockFile = ./Cargo.lock;
  cargoBuildFlags = [ "--workspace" ];
  doCheck = false;

  postInstall =
    lib.optionalString (stdenv.buildPlatform.canExecute stdenv.hostPlatform) ''
      "$out/bin/xtask" dist --out-dir "$TMPDIR/wfas-dist"
      installShellCompletion --cmd ${finalAttrs.meta.mainProgram} "$TMPDIR/wfas-dist"/wfas-server.{bash,fish,zsh}
      installManPage "$TMPDIR/wfas-dist"/*.1
    ''
    + ''
      rm "$out/bin/xtask"
    '';

  postFixup = ''
    wrapProgram "$out/bin/${finalAttrs.meta.mainProgram}" \
      --prefix PATH : ${lib.makeBinPath [ pulseaudio ]}
  '';

  meta = {
    description = "Linux desktop audio streaming server";
    mainProgram = "wfas-server";
    platforms = lib.platforms.linux;
  };
})
