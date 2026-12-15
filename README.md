# wfas-server

`wfas-server` captures Linux desktop playback through PipeWire-Pulse or PulseAudio. It serves 48 kHz, stereo, signed 16-bit PCM over WFAS v2, RTP, and Snapcast. Each enabled output uses the same capture stream. Audio over all three protocols is unencrypted. Use the service on a trusted LAN.

## NixOS

Add this project as a flake input and include `wfas-server.nixosModules.default` in your NixOS modules.

```nix
services.wfas-server = {
  enable = true;
  args = [
    "server"
    "--wfas-mode" "multicast"
    "--interface" "wlan0"
  ];
};
```

The service starts with the systemd user manager’s `default.target`. Use `systemctl --user status wfas-server` and `journalctl --user -u wfas-server` to inspect it. The module uses the package from the flake by default. Set `services.wfas-server.package` to override it.

The default `args = [ "server" ]` selects WFAS v2 unicast and the default playback monitor. Use `--source` with a monitor from `pactl list short sources` to capture a different source. Configure `networking.firewall` for the protocols you enable. WFAS unicast listens on UDP 9090 by default. Snapcast uses TCP 1704 for playback and UDP 5353 for discovery. WFAS sends discovery to `239.255.0.1:9091` and multicast audio to `239.255.0.1:9090` by default.

## CLI

```fish
nix run . -- server
nix run . -- server --wfas-mode multicast
nix run . -- server --protocol rtp --rtp-to 192.0.2.12:9094 --rtp-sdp ./wfas.sdp
nix run . -- server --protocol snapcast
```

- **WFAS v2**. Use a compatible WiFi Audio Streaming receiver with v2 enabled, or the `wfascli` reference receiver. Unicast serves one receiver at a time. Multicast serves any receiver that joins the group. To release a unicast session, disconnect from the receiver so it sends `CLIENT_BYE`. Restart the server if a receiver crashes without sending that message.
- **RTP**. Open the generated SDP in VLC or FFplay. The address in `--rtp-to` is the receiver’s address for unicast and the group address for multicast.
- **Snapcast**. Use `snapclient` with discovery, or connect directly with `snapclient tcp://SERVER_ADDRESS:1704`. The service provides playback and clock synchronization.

Repeat `--protocol` to run several outputs together. The Nix package installs `wfas-server(1)` and `wfas-server-server(1)` and completions for Bash, Fish, and Zsh.

## Development

```fish
nix develop
just test
just dist
```

`just dist` generates the same man pages and completion files used by the Nix package under `target/dist`. Use `nix build` to build the package.

The [WFAS v2 reference](https://github.com/marcomorosi06/wfas-protocol), [WiFi Audio Streaming desktop server](https://github.com/marcomorosi06/WiFiAudioStreaming-Desktop), and [Snapcast](https://github.com/snapcast/snapcast) document the wire behavior. The [nh distribution tasks](https://github.com/nix-community/nh/tree/83dd54a7ca29ee8f3fe3076fe76fd3cb061bdcdf/crates/xtask) informed CLI packaging.
