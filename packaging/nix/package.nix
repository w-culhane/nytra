{
  lib,
  stdenv,
  rustPlatform,
  pkg-config,
  cmake,
  cacert,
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
in
rustPlatform.buildRustPackage {
  pname = "nytra";
  version = (builtins.fromTOML (builtins.readFile (src + "/Cargo.toml"))).workspace.package.version;
  inherit src;
  cargoLock.lockFile = src + "/Cargo.lock";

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

  cargoBuildFlags = [ "--locked" "-p" "nytra" ];
  cargoTestFlags = [ "--locked" "--workspace" ];

  # Tests construct a reqwest client, which loads trust roots even offline.
  preCheck = ''
    export SSL_CERT_FILE="${cacert}/etc/ssl/certs/ca-bundle.crt"
  '';

  installPhase = ''
    runHook preInstall
    sh packaging/linux/install.sh \
      "target/${stdenv.hostPlatform.rust.cargoShortTarget}/release/nytra" \
      "$out/bin" "$out/share"
    runHook postInstall
  '';

  meta = {
    description = "Desktop Navidrome client with an offline library";
    mainProgram = "nytra";
    license = lib.licenses.mit;
    platforms = lib.platforms.linux;
  };
}
