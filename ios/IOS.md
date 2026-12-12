# ZephyrProxy for iOS

iOS counterpart of the Android version. A packet tunnel
(`NEPacketTunnelProvider`) captures the device's traffic as raw IP packets;
every packet passes through the UDP/TCP relays in the extension before it
is forwarded with `NWConnection`. That pass-through point is the
interception point, mirroring Android and the desktop ENet bridge.

```
iPhone traffic ──> Packet Tunnel (IP packets) ──forwarded──> real server
                        ├─ UDP relay   (ENet gameplay, logged per flow)
                        └─ TCP relay   (simplified seq-tracking relay)
```

## Important platform limitation

The packet-tunnel entitlement (`com.apple.developer.networking.networkextension`)
**requires a paid Apple Developer Program account** ($99/year). Apple does
not grant Network Extension entitlements to free provisioning. Consequences:

- The GitHub workflow builds an **unsigned IPA** — good for checking that
  everything compiles and for sideloading the app shell with
  SideStore/AltStore under a free Apple ID.
- Actually *running* the tunnel on a free-signed sideload will most likely
  fail entitlement checks. To use the tunnel you need a paid developer
  account and a properly signed build (set your team in XcodeGen /
  `project.yml` and sign in the workflow with your certificates).

This is an Apple platform restriction, not a code limitation.

## Status: first version (scaffold, first compile is the workflow)

Implemented:

- SwiftUI app: start/stop the tunnel, live VPN status
- Packet tunnel: TUN settings (10.111.222.1, default route, DNS 1.1.1.1, MTU 1500)
- IPv4 parsing (UDP/TCP), IP + TCP checksum crafting (`Shared/IpPacket.swift`)
- UDP relay via `NWConnection` — one connection per flow, replies written
  back into the tunnel
- Simplified TCP relay — SYN/ACK handling, payload forwarding both ways with
  explicit seq/ack tracking, payload buffered until the connection is ready
  (same limitations as Android: no retransmission queue, SACK, or window scaling)

Not yet:

- No HTTPS interception (`server_data.php` is only relayed, not terminated)
- No packet modification / in-game commands (desktop interceptor not ported)
- No per-app filtering — iOS tunnels capture all device traffic
- The app UI does not show the extension's packet log yet (extension logs
  go to the unified log, subsystem `com.zephyrproxy.tunnel`)
- IPv6 and fragmented packets are dropped; ICMP is dropped

The Swift code was written on a Windows machine without Xcode, so it has
**not been compiled yet** — the first compile is the GitHub workflow run.
Expect possible small compile fixes on the first run.

## Build (GitHub Actions)

Push to `main` (changes under `ios/`), or run the workflow manually from
the Actions tab. It generates the Xcode project with XcodeGen, builds
unsigned for a generic iOS device, packages `ZephyrProxy.ipa`, and uploads
it as a workflow artifact.

To sideload: download the artifact from the Actions run and install it
with SideStore or AltStore (re-signs with your Apple ID). Remember the
entitlement limitation above.

Two artifacts are produced:

- `ZephyrProxy-unsigned.ipa` — full build with the packet tunnel
  extension. For a paid developer signing identity only; with a free
  Apple ID, SideStore/AltStore typically fails with a generic
  "unable to install" because the packet-tunnel entitlement cannot be
  granted.
- `ZephyrProxy-app-only.ipa` — same app with the tunnel extension
  stripped out. This one installs under free sideloading; the app shell
  runs, but **Start VPN will fail** (there is no tunnel provider to
  start). Use it to verify the app itself, not the interception.

If sideloading still fails, delete any previous ZephyrProxy install
first (same bundle ID signed by a different team counts as a conflict),
and check SideStore's own error text — it is more specific than the
generic install dialog.

Local build on a Mac:

```bash
brew install xcodegen
cd ios
xcodegen generate
xcodebuild -scheme ZephyrProxy -destination 'generic/platform=iOS' build
```

## Layout

```
ios/
├── project.yml                  XcodeGen spec (generates ZephyrProxy.xcodeproj)
├── App/
│   ├── ZephyrProxyApp.swift     SwiftUI app: start/stop, tunnel status
│   ├── Info.plist
│   └── App.entitlements
├── PacketTunnel/
│   ├── PacketTunnelProvider.swift  packet loop + UDP/TCP relays (interception point)
│   ├── Info.plist
│   └── PacketTunnel.entitlements
└── Shared/
    └── IpPacket.swift           IPv4/UDP/TCP parsing + checksum crafting
```

## Roadmap

1. First successful workflow build; fix any Swift compile errors.
2. Test on device with a paid signing identity; verify UDP relay with Growtopia.
3. Surface the extension packet log in the app (shared container / Darwin notifications).
4. Port the desktop interceptor hooks (log/modify packets, in-game commands).
5. HTTPS `server_data.php` termination.
