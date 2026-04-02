{ config, pkgs, lib, ... }:

let
  cfg = config.services.kamul;

  kamul = pkgs.rustPlatform.buildRustPackage {
    pname = "kamul";
    version = "0.1.0";
    src = ./.;
    cargoLock.lockFile = ./Cargo.lock;
    nativeBuildInputs = with pkgs; [ pkg-config rustPlatform.bindgenHook makeWrapper ];
    buildInputs = with pkgs; [ wayland wayland-protocols libxkbcommon pipewire vulkan-loader libGL ];
    postInstall = ''
      wrapProgram $out/bin/kamul \
        --prefix LD_LIBRARY_PATH : ${pkgs.lib.makeLibraryPath [ pkgs.vulkan-loader pkgs.libGL ]}
    '';
  };

  # Build the CLI arg list from options
  flagStr = name: val: "--${name} ${toString val}";
  commandLine = lib.concatStringsSep " " ([
    "${cfg.package}/bin/kamul"
    (flagStr "size" cfg.size)
    (flagStr "color" ''"${cfg.color}"'')
    (flagStr "filter" cfg.filter)
    (flagStr "view" cfg.view)
    (flagStr "line-width" cfg.lineWidth)
    (flagStr "offset-x" cfg.offsetX)
    (flagStr "offset-y" cfg.offsetY)
    (flagStr "rotation" cfg.rotation)
    (flagStr "radius" cfg.radius)
    (flagStr "bars" cfg.bars)
    (flagStr "bar-width" cfg.barWidth)
    (flagStr "amplify" cfg.amplify)
    (flagStr "max-bar" cfg.maxBar)
    (flagStr "framerate" cfg.framerate)
    (flagStr "gravity" cfg.gravity)
    (flagStr "attack" cfg.attack)
    (flagStr "fft-scale" cfg.fftScale)
    (flagStr "fft-cutoff" cfg.fftCutoff)
    (flagStr "volume-target" cfg.volumeTarget)
    (flagStr "low-cutoff" cfg.lowCutoff)
    (flagStr "depth-divisor" cfg.depthDivisor)
  ] ++ lib.optional (cfg.source != "") (flagStr "source" cfg.source)
    ++ lib.optional (cfg.output != "") (flagStr "output" cfg.output));

in {
  options.services.kamul = {
    enable = lib.mkEnableOption "Kamul radial audio visualizer";

    package = lib.mkOption {
      type = lib.types.package;
      default = kamul;
      description = "The kamul package to use.";
    };

    size = lib.mkOption {
      type = lib.types.int;
      default = 800;
      description = "Visualizer surface size in pixels (square).";
    };

    color = lib.mkOption {
      type = lib.types.str;
      default = "#d4bbfc";
      description = "Primary bar color as hex.";
    };

    filter = lib.mkOption {
      type = lib.types.enum [ "flat" "vocal-bass" ];
      default = "flat";
      description = "Frequency emphasis filter.";
    };

    view = lib.mkOption {
      type = lib.types.enum [ "bars" "curve" ];
      default = "bars";
      description = "View mode: individual bars or smooth bezier curve.";
    };

    lineWidth = lib.mkOption {
      type = lib.types.float;
      default = 2.5;
      description = "Line thickness for curve view mode.";
    };

    offsetX = lib.mkOption {
      type = lib.types.int;
      default = 0;
      description = "X offset from center of surface in pixels (positive = right).";
    };

    offsetY = lib.mkOption {
      type = lib.types.int;
      default = 0;
      description = "Y offset from center of surface in pixels (positive = down).";
    };

    rotation = lib.mkOption {
      type = lib.types.float;
      default = 0.0;
      description = "Rotation of the visualizer in degrees (clockwise).";
    };

    radius = lib.mkOption {
      type = lib.types.int;
      default = 231;
      description = "Center circle radius in pixels.";
    };

    bars = lib.mkOption {
      type = lib.types.int;
      default = 144;
      description = "Number of radial bars.";
    };

    barWidth = lib.mkOption {
      type = lib.types.float;
      default = 3.5;
      description = "Bar width in pixels.";
    };

    amplify = lib.mkOption {
      type = lib.types.float;
      default = 300.0;
      description = "Post-log amplitude scale.";
    };

    maxBar = lib.mkOption {
      type = lib.types.float;
      default = 1.125;
      description = "Maximum bar height (clamps loud transients).";
    };

    framerate = lib.mkOption {
      type = lib.types.int;
      default = 144;
      description = "Target framerate.";
    };

    gravity = lib.mkOption {
      type = lib.types.float;
      default = 4.2;
      description = "Gravity step for bar decay.";
    };

    attack = lib.mkOption {
      type = lib.types.float;
      default = 100.0;
      description = "Bar rise speed.";
    };

    fftScale = lib.mkOption {
      type = lib.types.float;
      default = 10.2;
      description = "FFT frequency-dependent scale (boosts high frequencies).";
    };

    fftCutoff = lib.mkOption {
      type = lib.types.float;
      default = 0.3;
      description = "FFT frequency-dependent cutoff.";
    };

    volumeTarget = lib.mkOption {
      type = lib.types.float;
      default = 0.3;
      description = "Volume normalization target RMS (higher = more active visualizer).";
    };

    lowCutoff = lib.mkOption {
      type = lib.types.float;
      default = 30.0;
      description = "Lowest displayed frequency in Hz (below this is sub-bass silence).";
    };

    depthDivisor = lib.mkOption {
      type = lib.types.float;
      default = 60.0;
      description = "Depth-based color intensity divisor.";
    };

    source = lib.mkOption {
      type = lib.types.str;
      default = "";
      description = "PipeWire source device name for audio capture.";
    };

    output = lib.mkOption {
      type = lib.types.str;
      default = "";
      description = "Wayland output name to render on.";
    };
  };

  config = lib.mkIf cfg.enable {
    home.packages = [ cfg.package ];
    # exec-once: start kamul on Hyprland launch
    wayland.windowManager.hyprland.settings.exec-once = [
      "sleep 0.5 && ${commandLine}"
    ];
    # exec: restart kamul on config reload (hyprctl reload / nixos-rebuild)
    wayland.windowManager.hyprland.settings.exec = [
      "pkill -x kamul; sleep 0.2; ${commandLine}"
    ];
  };
}
