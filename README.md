# wfas-server

`wfas-server` captures Linux desktop playback through PipeWire-Pulse or PulseAudio. It serves 48 kHz, stereo, signed 16-bit PCM over WFAS v2, RTP, and Snapcast. Each enabled output uses the same capture stream. Audio over all three protocols is unencrypted. Use the service on a trusted LAN.

## NixOS

Add this project as a flake input and include `wfas-server.nixosModules.default` in your NixOS modules.

```nix
services.wfas-server = {
  enable = true;
  args = [
    "daemon"
    "--wfas-mode" "multicast"
    "--interface" "wlan0"
  ];
};
```

The service starts with the systemd user manager’s `default.target`. Enabling the module also installs the CLI for control commands. Use `systemctl --user status wfas-server` and `journalctl --user -u wfas-server` to inspect the service. The module uses the package from the flake by default. Set `services.wfas-server.package` to override it.

The default `args = [ "daemon" ]` selects WFAS v2 unicast and the default playback monitor. Use `--source` with a monitor from `pactl list short sources` to capture a different source. Configure `networking.firewall` for the protocols you enable. WFAS unicast listens on UDP 9090 by default. Snapcast uses TCP 1704 for playback and UDP 5353 for discovery. WFAS sends discovery to `239.255.0.1:9091` and multicast audio to `239.255.0.1:9090` by default.

## CLI

```fish
nix run . -- daemon
nix run . -- daemon --wfas-mode multicast
nix run . -- daemon --protocol rtp --rtp-to 192.0.2.12:9094 --rtp-sdp ./wfas.sdp
nix run . -- daemon --protocol snapcast
```

- **WFAS v2**. Use a compatible WiFi Audio Streaming receiver with v2 enabled, or the `wfascli` reference receiver. Unicast serves one receiver at a time. A receiver that sends `CLIENT_BYE` releases its session and the daemon waits for the next receiver. Restart the daemon to clear a session after a receiver crashes without sending that message. Multicast serves any receiver that joins the group.
- **RTP**. Open the generated SDP in VLC or FFplay. The address in `--rtp-to` is the receiver’s address for unicast and the group address for multicast.
- **Snapcast**. Use `snapclient` with discovery, or connect directly with `snapclient tcp://SERVER_ADDRESS:1704`. The service provides playback and clock synchronization.

Repeat `--protocol` to run several outputs together. `server` is an alias for `daemon`. The Nix package installs man pages and completions for Bash, Fish, and Zsh.

## Control a running daemon

```fish
wfas-server control status
wfas-server control status --json
wfas-server control mute
wfas-server control volume 60
wfas-server control unmute
wfas-server control stop
```

Mute sends silence while keeping the stream and its sessions active. Volume is a percentage from 0 to 100 and applies to all outputs. Changing volume while muted sets the level for the next unmute. Status lists connected WFAS unicast and Snapcast clients. RTP and WFAS multicast report unknown receiver counts.

The daemon listens on `$XDG_RUNTIME_DIR/wfas-server.sock` for the same Linux user. Use `--socket` on both the daemon and control commands to select a different path in a directory owned and writable only by that user. `control stop` shuts down the daemon cleanly. Start a stopped systemd instance again with `systemctl --user start wfas-server`.

## Audio devices and diagnostics

```fish
wfas-server devices
wfas-server devices --json
wfas-server --monitor
wfas-server --monitor --source NAME
wfas-server --live
wfas-server daemon --debug
```

`devices` lists PulseAudio playback sinks and capture sources, including the exact names accepted by `--source`. It marks the default playback sink, input, and playback monitor separately.

`--monitor` opens the selected source and shows its frequency spectrum in the terminal. `monitor` is the subcommand form. `--live` shows the running daemon’s streaming status, client activity, send rates, and local errors. Both displays close with Ctrl-C. Use `--socket` with `--live` when the daemon uses a custom socket path.

Add `--debug` to the daemon’s startup arguments to log client connections and departures plus counter summaries every five seconds. For a systemd instance, add `"--debug"` to `services.wfas-server.args` and view the journal with `journalctl --user -u wfas-server -f`. Send counters count audio packets or per-client Snapcast chunks accepted by the local socket. Skip counters describe local capture blocks and Snapcast client chunks dropped from queues.

## Development

```fish
nix develop
just test
just dist
```

`just dist` generates the same man pages and completion files used by the Nix package under `target/dist`. Use `nix build` to build the package.

The [WFAS v2 reference](https://github.com/marcomorosi06/wfas-protocol), [WiFi Audio Streaming desktop server](https://github.com/marcomorosi06/WiFiAudioStreaming-Desktop), and [Snapcast](https://github.com/snapcast/snapcast) document the wire behavior. The [nh distribution tasks](https://github.com/nix-community/nh/tree/83dd54a7ca29ee8f3fe3076fe76fd3cb061bdcdf/crates/xtask) informed CLI packaging.
