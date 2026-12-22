{
  lib,
  craneLib,
  pkg-config,
  cmake,
  cacert,
  desktop-file-utils,
  makeWrapper,
  fontconfig,
  libxkbcommon,
  wayland,
  libGL,
  libx11,
  libxcursor,
  libxi,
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
      (root + "/THIRD-PARTY-LICENSES.txt")
    ];
  };

  runtimeLibs = [
    wayland
    libxkbcommon
    libGL
    libx11
    libxcursor
    libxi
    fontconfig
  ];

  gstPluginPath = lib.makeSearchPathOutput "lib" "lib/gstreamer-1.0" (
    with gst_all_1;
    [
      gstreamer
      gst-plugins-base
      gst-plugins-good
      gst-libav
    ]
  );

  commonArgs = {
    pname = "nytra";
    version = (builtins.fromTOML (builtins.readFile (src + "/Cargo.toml"))).workspace.package.version;
    inherit src;
    strictDeps = true;

    nativeBuildInputs = [
      pkg-config
      cmake
      makeWrapper
    ];
    dontUseCmakeConfigure = true;
    buildInputs = [
      fontconfig
      libxkbcommon
      wayland
      libGL
      libx11
      libxcursor
      libxi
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
      install -Dpm0644 -t "$out/share/licenses/nytra" LICENSE THIRD-PARTY-LICENSES.txt
      wrapProgram "$out/bin/nytra" \
        --prefix LD_LIBRARY_PATH : "${lib.makeLibraryPath runtimeLibs}" \
        --prefix GST_PLUGIN_SYSTEM_PATH_1_0 : "${gstPluginPath}"
      desktop-file-validate "$out/share/applications/com.nytra.desktop.desktop"
      runHook postInstall
    '';

    passthru = {
      inherit
        commonArgs
        cargoArtifacts
        testArgs
        runtimeLibs
        gstPluginPath
        ;
    };

    meta = {
      description = "Desktop Navidrome client with an offline library";
      mainProgram = "nytra";
      license = lib.licenses.mit;
      platforms = lib.platforms.linux;
    };
  }
)
