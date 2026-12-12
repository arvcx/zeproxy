# ZephyrProxy for Android

Android counterpart of the desktop proxy. Instead of editing the PC hosts
file, it uses Android's `VpnService`: a TUN interface captures the game's
traffic on the device itself, and every packet passes through the relay
before it is forwarded. That pass-through point is the interception point.

```
Growtopia (Android) ──traffic──> ZephyrProxy VPN (TUN) ──forwarded──> real server
                                      │
                                      ├─ UDP relay   (ENet gameplay, logged per flow)
                                      └─ TCP relay   (HTTPS login flows, simplified)
```

## Status: first version (builds)

`assembleDebug` builds successfully (verified with JDK 17 + SDK 35) and
produces `app/build/outputs/apk/debug/app-debug.apk`. Not yet run on a
physical device/emulator — the VPN runtime path still needs a device test.

Implemented:

- `VpnService` TUN setup, foreground notification, start/stop from the UI
- Optional per-app capture (defaults to Growtopia, `com.rtsoft.growtopia`)
- IPv4 packet parsing (UDP/TCP), IP + TCP checksum crafting
- UDP NAT relay — one protected socket per flow, replies written back to TUN
- Simplified TCP relay — SYN/ACK handling, payload forwarding both ways,
  FIN handling (no retransmission queue, no SACK/window scaling, 20-byte
  headers; fine for the game's short HTTPS requests)
- Live packet log in the app (the interception view)

Not yet:

- **No HTTPS interception.** On desktop, `server_data.php` is answered by
  the proxy (hosts redirect + local TLS server) so the game is pointed at
  us. On Android the login HTTPS flow is only relayed, not terminated —
  porting that needs a local TLS server plus a CA the game will trust.
- **No packet modification yet.** The desktop packet interceptor (in-game
  commands, ltoken login rewrite, etc.) is Rust; the Android port of it
  belongs behind the relay hooks in `UdpRelay`/`TcpRelay` (JNI to the Rust
  core, or a Kotlin reimplementation — decision still open).
- IPv6 and fragmented packets are dropped; ICMP is dropped.
- The packet log prints every UDP packet; sampling/throttling is TODO.

## Build

Requirements: **JDK 17** (Gradle 8.11 / AGP 8.7 do not run on JDK 25 — point
`JAVA_HOME` at a JDK 17), Android SDK 35 (min Android 8.0 / API 26). The
Gradle wrapper is committed, so no local Gradle installation is needed.

```bash
cd android
# point at your SDK: sdk.dir in local.properties, or ANDROID_HOME env var
./gradlew assembleDebug   # Windows: gradlew.bat assembleDebug
adb install app/build/outputs/apk/debug/app-debug.apk
```

You can also open the `android/` folder in Android Studio.

## Run

1. Install the APK, open ZephyrProxy.
2. Confirm the target package (`com.rtsoft.growtopia` by default; blank =
   capture all apps).
3. Tap **Start VPN**, approve the system VPN prompt.
4. Open Growtopia and log in. Flows and packets appear in the in-app log.

Stop the VPN from the app or by revoking it in system settings; the TUN is
torn down cleanly either way.

## Layout

```
android/app/src/main/java/com/zephyrproxy/android/
├── MainActivity.kt      start/stop UI + live packet log
├── ZephyrVpnService.kt  TUN setup, packet read loop, dispatch
├── UdpRelay.kt          UDP NAT relay (ENet interception point)
├── TcpRelay.kt          simplified TCP relay
├── IpPacket.kt          IPv4/UDP/TCP parsing + checksum crafting
└── PacketLog.kt         ring-buffer log shared service <-> UI
```

## Roadmap

1. Compile + test on a real device with Growtopia (login through the relay).
2. Sample/throttle the packet log; add per-flow filtering.
3. Port the desktop interceptor hooks (log/modify ENet packets; in-game commands).
4. HTTPS `server_data.php` termination (local TLS + CA trust story on Android).
5. SOCKS5 upstream option, mirroring desktop `upstream.socks5`.
