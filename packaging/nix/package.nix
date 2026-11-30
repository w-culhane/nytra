{
  lib,
  craneLib,
  pkg-config,
  cmake,
  cacert,
  desktop-file-utils,
  wrapGAppsHook3,
  gtk3,
  webkitgtk_4_1,
  libsoup_3,
  glib-networking,
  dbus,
  openssl,
  gst_all_1,
}:

let
  root = ../..;
  src = lib.fileset.toSource {
    inherit root;
    fileset = lib.fileset.unions [
      (root + "/Cargo.toml")
      (root + "/Cargo.lock")
      (root + "/app")
      (root + "/crates")
      (root + "/packaging/linux")
      (root + "/LICENSE")
    ];
  };

  commonArgs = {
    pname = "nytra";
    version = (builtins.fromTOML (builtins.readFile (src + "/Cargo.toml"))).workspace.package.version;
    inherit src;
    strictDeps = true;

    # wrapGAppsHook3 is only needed to install, but it adds librsvg and
    # dconf to the build environment (PKG_CONFIG_PATH, the C and linker
    # flags). Left out of cargoArtifacts, it makes every -sys crate's build
    # script, and all that depends on them, run again in the package.
    nativeBuildInputs = [
      pkg-config
      cmake
      wrapGAppsHook3
    ];
    dontUseCmakeConfigure = true;
    buildInputs = [
      gtk3
      webkitgtk_4_1
      libsoup_3
      glib-networking
      dbus
      openssl
    ]
    ++ (with gst_all_1; [
      gstreamer
      gst-plugins-base
      gst-plugins-good
      gst-libav
    ]);

    # The tests cover every crate, so build them all: building only the app
    # would resolve the dependencies' features differently from the tests,
    # and recompile some of them.
    cargoExtraArgs = "--locked --workspace";
  };

  # Only the dependencies, built from Cargo.toml and Cargo.lock alone. It's
  # reused until those change, so changing Nytra's own code doesn't rebuild them.
  cargoArtifacts = craneLib.buildDepsOnly commonArgs;

  # Tests construct a reqwest client, which loads trust roots even offline.
  testArgs = {
    preCheck = ''
      export SSL_CERT_FILE="${cacert}/etc/ssl/certs/ca-bundle.crt"
    '';
  };
in
craneLib.buildPackage (
  commonArgs
  // {
    inherit cargoArtifacts;
    nativeBuildInputs = commonArgs.nativeBuildInputs ++ [
      desktop-file-utils
    ];

    # The tests run in the flake's nytra-tests check instead: here they
    # compiled the workspace a second time on every machine that built it.
    doCheck = false;

    installPhase = ''
      runHook preInstall
      sh packaging/linux/install.sh target/release/nytra "$out/bin" "$out/share"
      desktop-file-validate "$out/share/applications/com.nytra.desktop.desktop"
      runHook postInstall
    '';

    passthru = {
      inherit commonArgs cargoArtifacts testArgs;
    };

    meta = {
      description = "Desktop Navidrome client with an offline library";
      mainProgram = "nytra";
      license = lib.licenses.mit;
      platforms = lib.platforms.linux;
    };
  }
)
